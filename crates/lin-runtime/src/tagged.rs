/// Tagged union representation for Lin Union-typed values.
///
/// Layout: heap-allocated { u8 tag, [8]u8 payload }
/// Tags:
///   0 = Null   (represented as null pointer — no heap alloc needed)
///   1 = Bool   (payload: u8, 0=false, 1=true)
///   2 = Int32  (payload: i32 little-endian)
///   3 = Int64  (payload: i64 little-endian)
///   4 = Float32 (payload: f32)
///   5 = Float64 (payload: f64)
///   6 = Str    (payload: *mut LinString as pointer)
///   7 = Object (payload: opaque pointer)
///   8 = Array  (payload: *mut LinArray)
///   9 = Function (payload: closure pointer)

use std::alloc::{Layout, alloc};

// The canonical tag values live in `lin_common::tags` — the SINGLE source of truth shared
// with the compiler backend (`lin-codegen`) so a tag byte can never drift from how the
// runtime reads it. Re-exported here so existing `crate::tagged::TAG_*` references keep
// working. Semantic notes on the non-obvious tags:
//   TAG_UINT64 — payload read as `u64` (unsigned). For *boxed scalars* the other unsigned
//     widths (UInt8/16/32) are zero-extended and boxed as TAG_INT64 (always-positive i64),
//     so for boxed scalars this is the only tag whose payload must be read unsigned. (As a
//     *flat array elem_tag* it likewise marks unsigned-64-bit storage.)
//   TAG_UINT32 — only ever a flat-array elem_tag (raw u32 elements, read unsigned for
//     display/JSON). Boxed UInt32 *scalars* still use TAG_INT64-positive.
//   TAG_FLOAT32 — a Float32: the flat-array elem_tag (dense f32 storage) AND the tag of a boxed
//     Float32 scalar (payload = the f32 bits in the low 32 bits, exact — no rounding). Boxed
//     Float64 scalars are TAG_FLOAT64 with an f64-bits payload. Display formats a TAG_FLOAT32 at
//     f32 precision (`0.1`); every numeric consumer widens it exactly via `tagged_as_f64`.
//   TAG_PROMISE — `*LinPromise`, ATOMIC refcount (ADR-041); the last release frees it and its result.
//   TAG_HANDLE — opaque runtime handle (header `{ kind, rc }`): a thread pool is atomically refcounted
//     (the last release shuts its queue down); a worker is refcounted too (the last release closes it without joining, then frees it);
//     a compiled regex likewise (the last release frees the pattern).
//   TAG_SHARED — `*const SharedBox`, ATOMIC refcount via lin_shared_retain/release.
//   TAG_STREAM — `*const StreamBox`, refcount inside the box; final drop runs auto-close.
pub use lin_common::tags::{
    TAG_NULL, TAG_BOOL, TAG_INT32, TAG_INT64, TAG_FLOAT32, TAG_FLOAT64, TAG_STR, TAG_OBJECT,
    TAG_ARRAY, TAG_FUNCTION, TAG_UINT8, TAG_INT8, TAG_UINT16, TAG_INT16, TAG_UINT64, TAG_UINT32,
    TAG_PROMISE, TAG_HANDLE, TAG_SHARED, TAG_STREAM, TAG_MAP, TAG_SUMNODE,
    TAG_BIGNUM, TAG_DECIMAL, TAG_TAR_ENTRY, TAG_RECORD,
};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TaggedVal {
    pub tag: u8,
    pub _pad: [u8; 7],
    pub payload: u64,
}

// Codegen and the runtime hard-code this layout: `lin_box_*`/`build_tagged_val_alloca`
// write `tag` at offset 0 and `payload` at offset 8, and several hot paths
// `copy_nonoverlapping(.., 16)` between a TaggedVal and a LinArrayElem (which must be the
// same shape — see array.rs). A field reorder or size change would silently corrupt every
// boxed value, so pin the layout at compile time.
const _: () = {
    assert!(core::mem::size_of::<TaggedVal>() == 16);
    assert!(core::mem::offset_of!(TaggedVal, tag) == 0);
    assert!(core::mem::offset_of!(TaggedVal, payload) == 8);
};

// ---------------------------------------------------------------------------
// Cached scalar boxes (CPython-style small-value interning).
//
// Boxing a scalar (`lin_box_int32`/`_int64`/`_bool`) is on the hot path of every
// map/filter/reduce callback — `(acc, x) => acc + x` heap-allocates a TaggedVal per
// element. The vast majority of those scalars are small integers (loop indices, counts) and
// booleans. We pre-allocate immutable TaggedVals for those and return pointers into the
// table instead of calling the allocator, eliminating ~one malloc per element.
//
// SAFETY CONTRACT: cached boxes are immutable and must never be freed. The pointer is only
// ever read, copied wholesale (e.g. lin_array_push_tagged copies the 16 bytes), or released
// — and `lin_tagged_release` skips any pointer that lies inside `CACHE` (see is_cached_box).
// Scalar TaggedVals carry no heap payload, so skipping their free leaks nothing.
//
// The table is a compile-time-initialized `static` (TaggedVal is plain data), so it needs no
// runtime/lazy init and is trivially shared across threads (workers/async).

/// Cached integer range `[SMALL_INT_MIN, SMALL_INT_MAX)`. Boxing an int in this range returns
/// an immutable static box instead of allocating — the dominant cost of map/filter/reduce
/// callbacks, whose results (loop indices, counts, byte values, small sums) are usually small.
/// `[-128, 65536)` (65664 entries × 16 B × 2 int caches ≈ 2.0 MB of static data) covers byte
/// values, common loop bounds, UInt16 values, and small arithmetic results; values outside fall
/// back to a fresh heap box. (Measured: widening 256→1024 on the map/filter/reduce benchmark cut
/// mallocs ~24% and runtime ~16%.)
pub const SMALL_INT_MIN: i64 = -128;
/// One past the largest cached integer.
pub const SMALL_INT_MAX: i64 = 65536;
const SMALL_INT_LEN: usize = (SMALL_INT_MAX - SMALL_INT_MIN) as usize;

const fn tv(tag: u8, payload: u64) -> TaggedVal {
    TaggedVal { tag, _pad: [0; 7], payload }
}

const fn build_int_cache() -> [TaggedVal; SMALL_INT_LEN] {
    let mut arr = [tv(TAG_INT32, 0); SMALL_INT_LEN];
    let mut i = 0;
    while i < SMALL_INT_LEN {
        arr[i] = tv(TAG_INT32, (SMALL_INT_MIN + i as i64) as u64);
        i += 1;
    }
    arr
}

// Int32 cache for [SMALL_INT_MIN, SMALL_INT_MAX).
static INT32_CACHE: [TaggedVal; SMALL_INT_LEN] = build_int_cache();
// Int64 cache (separate so the tag is TAG_INT64).
static INT64_CACHE: [TaggedVal; SMALL_INT_LEN] = {
    let mut arr = [tv(TAG_INT64, 0); SMALL_INT_LEN];
    let mut i = 0;
    while i < SMALL_INT_LEN {
        arr[i] = tv(TAG_INT64, (SMALL_INT_MIN + i as i64) as u64);
        i += 1;
    }
    arr
};
// Bool cache: [false, true].
static BOOL_CACHE: [TaggedVal; 2] = [tv(TAG_BOOL, 0), tv(TAG_BOOL, 1)];
// Null is represented as a null pointer, so no cache entry is needed.

/// True if `p` points into one of the immutable cached-box tables and therefore must not be
/// freed. Checked by `lin_tagged_release`.
#[inline]
unsafe fn is_cached_box(p: *const u8) -> bool {
    let in_range = |base: *const TaggedVal, len: usize| {
        let lo = base as usize;
        let hi = lo + len * core::mem::size_of::<TaggedVal>();
        let q = p as usize;
        q >= lo && q < hi
    };
    in_range(INT32_CACHE.as_ptr(), SMALL_INT_LEN)
        || in_range(INT64_CACHE.as_ptr(), SMALL_INT_LEN)
        || in_range(BOOL_CACHE.as_ptr(), 2)
}

/// Public wrapper for `is_cached_box`, used by `lin_tagged_clone` to alias immutable cached
/// scalar boxes instead of allocating a fresh box for them.
#[inline]
pub unsafe fn is_cached_box_pub(p: *const u8) -> bool {
    is_cached_box(p)
}

pub unsafe fn alloc_tagged(tag: u8, payload: u64) -> *mut u8 {
    let layout = Layout::new::<TaggedVal>();
    let ptr = crate::alloc_object(layout);
    if ptr.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    let tv = ptr as *mut TaggedVal;
    (*tv).tag = tag;
    // Zero the padding so the full leading u64 equals `tag` with no garbage in the pad
    // bytes. resolve_lin_str (and similar) discriminate boxed-vs-raw by reading the first
    // 8 bytes as a u64 and comparing to a tag constant; uninitialised pad made that check
    // unreliable (it only worked when the allocator happened to return zeroed memory).
    (*tv)._pad = [0; 7];
    (*tv).payload = payload;
    ptr
}

/// Whether a string argument is a box. A box's first word is its tag alone and a string's holds
/// its reference count and length, so only an empty string with `TAG_STR` references reads alike.
/// Its second word is its hash: 0, or with the ASCII state set above bit 47, which no pointer has.
pub(crate) unsafe fn is_boxed_str(p: *const u8) -> bool {
    let words = p as *const u64;
    words.read_unaligned() == TAG_STR as u64 && {
        let payload = words.add(1).read_unaligned();
        payload != 0 && payload < 1 << 48
    }
}

/// The list an argument is, or boxes. The first word of a box is its tag alone; that of a list
/// holds its reference count and, above it, an element tag, which is never 0.
pub(crate) unsafe fn list_arg(p: *const u8) -> *const crate::array::LinArray {
    if !p.is_null() && (p as *const u64).read_unaligned() == TAG_ARRAY as u64 {
        (*(p as *const TaggedVal)).payload as *const crate::array::LinArray
    } else {
        p as *const crate::array::LinArray
    }
}

/// The address of the string in a boxed value, for appending to it in place; null when it holds
/// something else.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_string_slot(value: *mut TaggedVal) -> *mut *mut crate::string::LinString {
    if value.is_null() || (*value).tag != TAG_STR {
        return std::ptr::null_mut();
    }
    value.cast::<u8>().add(std::mem::offset_of!(TaggedVal, payload)).cast()
}

#[no_mangle]
pub unsafe extern "C" fn lin_box_null() -> *mut u8 {
    std::ptr::null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn lin_box_bool(v: u8) -> *mut u8 {
    // Always cached: only two possible values.
    &BOOL_CACHE[(v != 0) as usize] as *const TaggedVal as *mut u8
}

#[no_mangle]
pub unsafe extern "C" fn lin_box_int32(v: i32) -> *mut u8 {
    let n = v as i64;
    if n >= SMALL_INT_MIN && n < SMALL_INT_MAX {
        return &INT32_CACHE[(n - SMALL_INT_MIN) as usize] as *const TaggedVal as *mut u8;
    }
    alloc_tagged(TAG_INT32, v as i64 as u64)
}

#[no_mangle]
pub unsafe extern "C" fn lin_box_int64(v: i64) -> *mut u8 {
    if v >= SMALL_INT_MIN && v < SMALL_INT_MAX {
        return &INT64_CACHE[(v - SMALL_INT_MIN) as usize] as *const TaggedVal as *mut u8;
    }
    alloc_tagged(TAG_INT64, v as u64)
}

/// Box a UInt64 value. Tagged TAG_UINT64 so the payload is read back unsigned.
/// Always heap-allocates: the small-int caches are tagged TAG_INT64, so reusing them
/// would lose the unsigned tag. (UInt64 values are rare on the hot path.)
#[no_mangle]
pub unsafe extern "C" fn lin_box_uint64(v: u64) -> *mut u8 {
    alloc_tagged(TAG_UINT64, v)
}

#[no_mangle]
pub unsafe extern "C" fn lin_box_float64(v: f64) -> *mut u8 {
    alloc_tagged(TAG_FLOAT64, v.to_bits())
}

/// Box a Float32 exactly: TAG_FLOAT32, payload = the f32 bits (low 32 bits).
#[no_mangle]
pub unsafe extern "C" fn lin_box_float32(v: f32) -> *mut u8 {
    alloc_tagged(TAG_FLOAT32, v.to_bits() as u64)
}

#[no_mangle]
pub unsafe extern "C" fn lin_box_str(p: *mut u8) -> *mut u8 {
    alloc_tagged(TAG_STR, p as u64)
}

#[no_mangle]
pub unsafe extern "C" fn lin_box_array(p: *mut u8) -> *mut u8 {
    alloc_tagged(TAG_ARRAY, p as u64)
}

#[no_mangle]
pub unsafe extern "C" fn lin_box_function(p: *mut u8) -> *mut u8 {
    alloc_tagged(TAG_FUNCTION, p as u64)
}

/// Box a `LinMap*` (the typed index-signature container, ADR-026) as a TaggedVal(TAG_MAP).
#[no_mangle]
pub unsafe extern "C" fn lin_box_map(p: *mut u8) -> *mut u8 {
    alloc_tagged(TAG_MAP, p as u64)
}

/// Box a `*SumNode` (unboxed sum value) by-pointer as a TaggedVal(TAG_SUMNODE) — the
/// keep-packed-through-record-fields store. The SumNode is BORROWED here (the shell is the only
/// fresh +1); the slot's owning reference is supplied by the surrounding container transfer
/// (identical contract to `lin_box_object` for a sealed record). The distinct tag routes the slot's
/// release to `lin_sumnode_release_self`, NOT `lin_object_release` (which would type-confuse the
/// SumNode's offset-4 size as a LinObject len).
#[no_mangle]
pub unsafe extern "C" fn lin_box_sumnode(p: *mut u8) -> *mut u8 {
    alloc_tagged(TAG_SUMNODE, p as u64)
}

/// Box a `*sealed-struct` by-pointer as a TaggedVal(TAG_RECORD) — Stage 6a dynamic-slot widening.
/// The sealed struct carries its own descriptor at offset 8 (`[u32 rc | u32 size | u64 desc_ptr | ...]`),
/// so no separate descriptor argument is needed. The distinct TAG_RECORD tag routes the slot's release
/// to `lin_sealed_release_self` (reads the size from offset 4), NOT `lin_object_release` (which would
/// misinterpret the sealed header).
///
/// RC contract — this RETAINS (+1), and that is DELIBERATELY DIFFERENT from `lin_box_sumnode` (which
/// does NOT retain). The two boxers are used in different ownership contexts:
///   * `lin_box_record` is called only on the COERCE/escape paths (`val j: AnyVal = rec`, NullableRecord
///     coercion — codegen `match.rs`), where the SOURCE struct stays a live owner in its own scope and
///     the box is an ADDITIONAL independent owner → it must take its own +1.
///   * `lin_box_sumnode` is called only on the keep-packed MOVE-into-a-container path
///     (`compile_ir_box_keep_sumnode`), where `rc_insert`'s consume at the store MOVES the single +1
///     into the slot and suppresses the source release → the box must NOT add a second +1.
/// (The keep-packed record-into-container MOVE goes through `lin_box_map`/`lin_box_array`, not this
/// function — see `compile_ir_box_keep_packed` — so `lin_box_record` never participates in a move.)
#[no_mangle]
pub unsafe extern "C" fn lin_box_record(p: *mut u8) -> *mut u8 {
    // Retain the sealed struct: the new TaggedVal shell is an additional owner (+1). See the contract
    // note above for why this differs from lin_box_sumnode.
    if !p.is_null() {
        crate::memory::lin_rc_retain(p as *mut u32);
    }
    alloc_tagged(TAG_RECORD, p as u64)
}

/// Stage 6a: read one field from a union-typed TaggedVal box by name, returning an OWNED +1
/// `TaggedVal*` (null = field missing or null source). Handles TAG_MAP and TAG_RECORD:
///   - TAG_MAP → `lin_map_get_into` (borrowed interior) → `lin_tagged_clone` → owned +1.
///   - TAG_RECORD → `lin_record_get_field` (already owned +1).
///   - anything else (null, scalar, array, …) → null.
///
/// Used by `sealed_project_from` in codegen when the source is a union-typed box — the
/// generated code calls this once per field and then unboxes + releases the returned owned box.
/// Ownership contract: the returned box is always OWNED by the caller (call `lin_tagged_release`
/// when done). The source box `tv` is BORROWED and untouched (the caller releases it via its own
/// scope).
#[no_mangle]
pub unsafe extern "C" fn lin_union_get_field(tv: *const u8, key: *const crate::string::LinString) -> *mut u8 {
    if tv.is_null() || key.is_null() {
        return std::ptr::null_mut();
    }
    let tag = (*(tv as *const TaggedVal)).tag;
    let payload = (*(tv as *const TaggedVal)).payload;
    match tag {
        TAG_MAP => {
            let map = payload as *const crate::map::LinMap;
            if map.is_null() {
                return std::ptr::null_mut();
            }
            // The value is BORROWED; clone it into an OWNED box.
            let borrowed = crate::map::map_value(map, key);
            lin_tagged_clone(borrowed.as_ref().map_or(std::ptr::null(), |v| v as *const TaggedVal as *const u8))
        }
        TAG_RECORD => {
            let sealed = payload as *const u8;
            if sealed.is_null() {
                return std::ptr::null_mut();
            }
            // lin_record_get_field returns OWNED +1 directly.
            crate::sealed::lin_record_get_field(sealed, key)
        }
        // A keep-packed sum node escaping into dynamic code: materialize, then read as a map.
        TAG_SUMNODE => crate::sumnode::lin_sumnode_get_field(payload as *mut u8, key),
        _ => std::ptr::null_mut(),
    }
}

/// Get the type tag of a boxed value. Returns TAG_NULL (0) for null pointer.
#[no_mangle]
pub unsafe extern "C" fn lin_get_tag(p: *const u8) -> u8 {
    if p.is_null() {
        return TAG_NULL;
    }
    (*(p as *const TaggedVal)).tag
}

/// Unbox an Int32 value (assumes tag is TAG_INT32).
#[no_mangle]
pub unsafe extern "C" fn lin_unbox_int32(p: *const u8) -> i32 {
    (*(p as *const TaggedVal)).payload as i32
}

/// Unbox an Int64 value (assumes tag is TAG_INT64).
#[no_mangle]
pub unsafe extern "C" fn lin_unbox_int64(p: *const u8) -> i64 {
    (*(p as *const TaggedVal)).payload as i64
}

/// Is `tag` one of the integer tags (the ones `crate::decode::num_as_i128` decodes exactly)?
#[inline]
fn is_int_tag(tag: u8) -> bool {
    matches!(
        tag,
        TAG_INT8 | TAG_INT16 | TAG_INT32 | TAG_INT64 | TAG_UINT8 | TAG_UINT16 | TAG_UINT32 | TAG_UINT64
    )
}

pub(crate) fn is_number_tag(tag: u8) -> bool {
    is_int_tag(tag) || matches!(tag, TAG_FLOAT32 | TAG_FLOAT64)
}

/// Does the integer boxed in `p` (any integer tag) fit the target integer type `kind`?
/// `kind`: 0=Int8 1=Int16 2=Int32 3=Int64 4=UInt8 5=UInt16 6=UInt32 7=UInt64. Used by the AnyVal->sum
/// projector so a payload is range-checked instead of silently truncated to the field width (#429).
/// The value is decoded by `crate::decode::num_as_i128` (narrow tags truncated to their own width,
/// unsigned zero-extended). A null pointer or non-integer tag returns 0. The generated code handles
/// the common cases inline by tag and only calls this when the tag does not decide it (#440).
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_int_fits(p: *const u8, kind: u32) -> u8 {
    if p.is_null() {
        return 0;
    }
    let tv = &*(p as *const TaggedVal);
    if !is_int_tag(tv.tag) {
        return 0;
    }
    let v = crate::decode::num_as_i128(tv.tag, tv.payload);
    let (lo, hi): (i128, i128) = match kind {
        0 => (i8::MIN as i128, i8::MAX as i128),
        1 => (i16::MIN as i128, i16::MAX as i128),
        2 => (i32::MIN as i128, i32::MAX as i128),
        3 => (i64::MIN as i128, i64::MAX as i128),
        4 => (0, u8::MAX as i128),
        5 => (0, u16::MAX as i128),
        6 => (0, u32::MAX as i128),
        7 => (0, u64::MAX as i128),
        other => {
            debug_assert!(false, "lin_tagged_int_fits: unknown kind {other}");
            return 0;
        }
    };
    (v >= lo && v <= hi) as u8
}

/// What an `AnyVal` value must be to cross into a concretely typed slot (ADR-009, #536). The
/// generated code tests the target's primary tag inline and only calls [`lin_anyval_expect`] when
/// that test fails, so these codes name the slow-path rule, not the tag.
pub const ANYVAL_EXPECT_INT8: u32 = 0;
pub const ANYVAL_EXPECT_INT16: u32 = 1;
pub const ANYVAL_EXPECT_INT32: u32 = 2;
pub const ANYVAL_EXPECT_INT64: u32 = 3;
pub const ANYVAL_EXPECT_UINT8: u32 = 4;
pub const ANYVAL_EXPECT_UINT16: u32 = 5;
pub const ANYVAL_EXPECT_UINT32: u32 = 6;
pub const ANYVAL_EXPECT_UINT64: u32 = 7;
pub const ANYVAL_EXPECT_INT_LIT: u32 = 8;
pub const ANYVAL_EXPECT_FLOAT: u32 = 9;
pub const ANYVAL_EXPECT_BOOL: u32 = 10;
pub const ANYVAL_EXPECT_STRING: u32 = 11;
pub const ANYVAL_EXPECT_ARRAY: u32 = 12;
pub const ANYVAL_EXPECT_OBJECT: u32 = 13;
pub const ANYVAL_EXPECT_FUNCTION: u32 = 14;
/// A union target: `lit` is a bit set of the kinds its members accept (`ANYVAL_KIND_*`).
pub const ANYVAL_EXPECT_KINDS: u32 = 15;
/// A string-literal (or literal-union) target: the generated code already compared the value against
/// the literals inline and found no match, so this only raises the fault.
pub const ANYVAL_EXPECT_MISMATCH: u32 = 16;
pub const ANYVAL_KIND_NULL: i64 = 1;
pub const ANYVAL_KIND_BOOL: i64 = 2;
pub const ANYVAL_KIND_INT: i64 = 4;
pub const ANYVAL_KIND_FLOAT: i64 = 8;
pub const ANYVAL_KIND_STRING: i64 = 16;
pub const ANYVAL_KIND_ARRAY: i64 = 32;
pub const ANYVAL_KIND_OBJECT: i64 = 64;
pub const ANYVAL_KIND_FUNCTION: i64 = 128;

/// Does a box tagged `tag` fit a union target accepting the kinds in `mask`? A tag with no kind of
/// its own (a handle, promise or stream) is not judged here.
fn anyval_kinds_accept(tag: u8, mask: i64) -> bool {
    let kinds = match tag {
        TAG_NULL => ANYVAL_KIND_NULL,
        TAG_BOOL => ANYVAL_KIND_BOOL,
        TAG_FLOAT32 | TAG_FLOAT64 => ANYVAL_KIND_FLOAT,
        TAG_STR => ANYVAL_KIND_STRING,
        TAG_ARRAY => ANYVAL_KIND_ARRAY,
        TAG_OBJECT | TAG_MAP | TAG_RECORD | TAG_SUMNODE => ANYVAL_KIND_OBJECT,
        TAG_FUNCTION => ANYVAL_KIND_FUNCTION,
        t if is_int_tag(t) => ANYVAL_KIND_INT | ANYVAL_KIND_FLOAT,
        _ => return true,
    };
    kinds & mask != 0
}

/// The Lin kind of a boxed value, for the `AnyVal` boundary fault message.
fn anyval_kind_name(tag: u8) -> &'static str {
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
        TAG_ARRAY => "an array",
        TAG_OBJECT | TAG_MAP | TAG_RECORD | TAG_SUMNODE => "an object",
        TAG_FUNCTION => "a function",
        TAG_PROMISE => "a Promise",
        TAG_STREAM => "a Stream",
        TAG_SHARED => "a Shared value",
        TAG_BIGNUM => "a BigInt",
        TAG_DECIMAL => "a Decimal",
        _ => "an opaque value",
    }
}

/// The slow path of the checked `AnyVal` -> concrete boundary (ADR-009, #536). Returns when the
/// boxed value `p` is a valid `expect` value even though its tag is not the target's primary tag
/// (an integer of another width that fits, any number for a float, a packed record for an
/// object); otherwise raises a runtime fault naming the target type `expected` and the value's
/// actual kind. It never reinterprets the payload. `lit` is the value an `IntLit` target accepts.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_anyval_expect(p: *const u8, expect: u32, lit: i64, expected: *const crate::string::LinString) {
    let tag = if p.is_null() { TAG_NULL } else { (*(p as *const TaggedVal)).tag };
    let ok = match expect {
        ANYVAL_EXPECT_INT8..=ANYVAL_EXPECT_UINT64 => lin_tagged_int_fits(p, expect) != 0,
        ANYVAL_EXPECT_INT_LIT => lin_tagged_int_is(p, lit) != 0,
        ANYVAL_EXPECT_FLOAT => is_int_tag(tag) || tag == TAG_FLOAT32 || tag == TAG_FLOAT64,
        ANYVAL_EXPECT_BOOL => tag == TAG_BOOL,
        ANYVAL_EXPECT_STRING => tag == TAG_STR,
        ANYVAL_EXPECT_ARRAY => tag == TAG_ARRAY,
        ANYVAL_EXPECT_OBJECT => matches!(tag, TAG_OBJECT | TAG_MAP | TAG_RECORD | TAG_SUMNODE),
        ANYVAL_EXPECT_FUNCTION => tag == TAG_FUNCTION,
        ANYVAL_EXPECT_KINDS => anyval_kinds_accept(tag, lit),
        ANYVAL_EXPECT_MISMATCH => false,
        _ => true,
    };
    if ok {
        return;
    }
    let name = if expected.is_null() {
        "the expected type"
    } else {
        let s = std::slice::from_raw_parts((*expected).data.as_ptr(), (*expected).len as usize);
        std::str::from_utf8_unchecked(s)
    };
    let actual = if is_int_tag(tag) && !matches!(expect, ANYVAL_EXPECT_FLOAT | ANYVAL_EXPECT_BOOL | ANYVAL_EXPECT_STRING
        | ANYVAL_EXPECT_ARRAY | ANYVAL_EXPECT_OBJECT | ANYVAL_EXPECT_FUNCTION | ANYVAL_EXPECT_KINDS | ANYVAL_EXPECT_MISMATCH)
    {
        format!("the integer {}", crate::decode::num_as_i128(tag, (*(p as *const TaggedVal)).payload))
    } else if expect == ANYVAL_EXPECT_MISMATCH && tag == TAG_STR {
        let ls = (*(p as *const TaggedVal)).payload as *const crate::string::LinString;
        let bytes = std::slice::from_raw_parts((*ls).data.as_ptr(), (*ls).len as usize);
        format!("the string {:?}", String::from_utf8_lossy(bytes))
    } else {
        anyval_kind_name(tag).to_string()
    };
    crate::fault::runtime_fault(&format!(
        "Runtime error: an AnyVal value used as {name} is {actual} (check it with `match v is {name}` first)"
    ));
}

/// The integer of an `AnyVal` passed as an integer type: an integer that fits, or a float holding a
/// whole number in range. Anything else is the fault [`lin_anyval_expect`] raises.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_anyval_whole_int(p: *const u8, kind: u32, expected: *const crate::string::LinString) -> i64 {
    if !p.is_null() {
        let tv = &*(p as *const TaggedVal);
        if is_int_tag(tv.tag) {
            if lin_tagged_int_fits(p, kind) != 0 {
                return crate::decode::num_as_i128(tv.tag, tv.payload) as i64;
            }
        } else if matches!(tv.tag, TAG_FLOAT32 | TAG_FLOAT64) {
            let v = lin_unbox_float64(p);
            let (lo, above): (f64, f64) = match kind {
                ANYVAL_EXPECT_INT8 => (-128.0, 128.0),
                ANYVAL_EXPECT_INT16 => (-32768.0, 32768.0),
                ANYVAL_EXPECT_INT32 => (i32::MIN as f64, -(i32::MIN as f64)),
                ANYVAL_EXPECT_INT64 => (i64::MIN as f64, -(i64::MIN as f64)),
                ANYVAL_EXPECT_UINT8 => (0.0, 256.0),
                ANYVAL_EXPECT_UINT16 => (0.0, 65536.0),
                ANYVAL_EXPECT_UINT32 => (0.0, 4294967296.0),
                _ => (0.0, 18446744073709551616.0),
            };
            if v.fract() == 0.0 && v >= lo && v < above {
                return v as i128 as i64;
            }
        }
    }
    lin_anyval_expect(p, kind, 0, expected);
    unreachable!("an AnyVal that is no whole number in range is a fault")
}

/// Is the value boxed in `p` the integer `lit`? For an integer-literal field type (`IntLit(n)`),
/// which accepts only that value.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_int_is(p: *const u8, lit: i64) -> u8 {
    if p.is_null() {
        return 0;
    }
    let tv = &*(p as *const TaggedVal);
    if !is_int_tag(tv.tag) {
        return 0;
    }
    (crate::decode::num_as_i128(tv.tag, tv.payload) == lit as i128) as u8
}

/// Unbox a UInt64 value (assumes tag is TAG_UINT64).
#[no_mangle]
pub unsafe extern "C" fn lin_unbox_uint64(p: *const u8) -> u64 {
    (*(p as *const TaggedVal)).payload
}

/// Unbox a number as f64. Tag-aware: a TAG_FLOAT32 box (exact f32 bits) is widened exactly; an
/// INTEGER box (a whole-number JSON value such as `3` arrives as TAG_INT32) is converted to f64
/// (unsigned tags zero-extended, signed tags sign-extended); anything else is read as f64 bits
/// (TAG_FLOAT64). A Float32 consumer then fptruncs, which is exact for a TAG_FLOAT32 box.
#[no_mangle]
pub unsafe extern "C" fn lin_unbox_float64(p: *const u8) -> f64 {
    let tv = p as *const TaggedVal;
    match (*tv).tag {
        TAG_FLOAT64 => f64::from_bits((*tv).payload),
        TAG_FLOAT32 => f32::from_bits((*tv).payload as u32) as f64,
        TAG_INT8 | TAG_INT16 | TAG_INT32 | TAG_INT64 => (*tv).payload as i64 as f64,
        TAG_UINT8 | TAG_UINT16 | TAG_UINT32 | TAG_UINT64 => (*tv).payload as f64,
        _ => f64::from_bits((*tv).payload),
    }
}

/// Unbox a Bool value (assumes tag is TAG_BOOL). Returns i8 (0=false, 1=true).
#[no_mangle]
pub unsafe extern "C" fn lin_unbox_bool(p: *const u8) -> u8 {
    if p.is_null() { return 0; }
    (*(p as *const TaggedVal)).payload as u8
}

/// Unbox a pointer payload (Str, Object, Array, Function). A null TaggedVal* is the AnyVal
/// null value — unboxing it yields a null container pointer (safe-access: indexing null
/// propagates null rather than dereferencing).
#[no_mangle]
pub unsafe extern "C" fn lin_unbox_ptr(p: *const u8) -> *mut u8 {
    if p.is_null() { return std::ptr::null_mut(); }
    (*(p as *const TaggedVal)).payload as *mut u8
}

/// Deep equality for two TaggedVal* values. Returns 1 if equal, 0 if not.
/// Handles null (TAG_NULL), scalars (bool/int/float), strings, objects, and arrays.
/// Either pointer may be null (treated as TAG_NULL).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_tagged_eq(a: *const u8, b: *const u8) -> u8 {
    let av = a as *const TaggedVal;
    let bv = b as *const TaggedVal;
    let at = if av.is_null() { TAG_NULL } else { (*av).tag };
    let bt = if bv.is_null() { TAG_NULL } else { (*bv).tag };
    if at == TAG_NULL && bt == TAG_NULL { return 1; }
    if at == TAG_NULL || bt == TAG_NULL { return 0; }
    // Dynamic-object equality: if EITHER side is a map and both sides are dynamic-object-shaped,
    // normalize both to a `LinMap` and compare structurally (order-independent). Covers map==map
    // and the kept-packed cases map==record / map==sumnode.
    let a_dynobj = at == TAG_MAP || at == TAG_RECORD || at == TAG_SUMNODE;
    let b_dynobj = bt == TAG_MAP || bt == TAG_RECORD || bt == TAG_SUMNODE;
    if (at == TAG_MAP || bt == TAG_MAP) && a_dynobj && b_dynobj {
        return copies_eq(av, bv);
    }
    // Two packed records of one layout compare slot by slot with no map or box (`None` = a slot kind or a
    // layout this cannot decide, which takes the materialising path below).
    if at == TAG_RECORD && bt == TAG_RECORD {
        if let Some(eq) = crate::sealed::records_eq_same_layout((*av).payload as *const u8, (*bv).payload as *const u8) {
            return eq as u8;
        }
    }
    // KEEP-PACKED-THROUGH-RECORD-FIELDS boundary: a kept-packed `*SumNode` (TAG_SUMNODE) or a
    // sealed-record pointer (TAG_RECORD) escaped into a dynamic equality. Normalize both operands
    // to LinMap and compare structurally (order-independent). Transient maps released.
    if at == TAG_SUMNODE || bt == TAG_SUMNODE || at == TAG_RECORD || bt == TAG_RECORD {
        let a_dynobj = at == TAG_MAP || at == TAG_RECORD || at == TAG_SUMNODE;
        let b_dynobj = bt == TAG_MAP || bt == TAG_RECORD || bt == TAG_SUMNODE;
        if !a_dynobj || !b_dynobj { return 0; }
        return copies_eq(av, bv);
    }
    let ap = (*av).payload;
    let bp = (*bv).payload;
    // Cross-numeric equality: compare numeric types by value (Int32 == Int64 if same numeric value).
    let at_is_num = (at >= TAG_INT32 && at <= TAG_FLOAT64) || at == TAG_UINT64;
    let bt_is_num = (bt >= TAG_INT32 && bt <= TAG_FLOAT64) || bt == TAG_UINT64;
    if at_is_num && bt_is_num && at != bt {
        return (tagged_as_f64(at, ap) == tagged_as_f64(bt, bp)) as u8;
    }
    if at != bt { return 0; }
    match at {
        TAG_BOOL => (ap == bp) as u8,
        TAG_INT32 => ((ap as i32) == (bp as i32)) as u8,
        TAG_INT64 => ((ap as i64) == (bp as i64)) as u8,
        TAG_UINT64 => (ap == bp) as u8,
        TAG_FLOAT32 => (f32::from_bits(ap as u32) == f32::from_bits(bp as u32)) as u8,
        TAG_FLOAT64 => (f64::from_bits(ap) == f64::from_bits(bp)) as u8,
        TAG_STR => {
            let as_ptr = ap as *const crate::string::LinString;
            let bs_ptr = bp as *const crate::string::LinString;
            crate::string::lin_string_eq(as_ptr, bs_ptr) as u8
        }
        TAG_ARRAY => {
            let aa = ap as *const crate::array::LinArray;
            let ba = bp as *const crate::array::LinArray;
            crate::array::lin_array_eq(aa, ba)
        }
        _ => (ap == bp) as u8,
    }
}

/// Equality of two objects held in different forms, read from the map each is copied to.
unsafe fn copies_eq(a: *const TaggedVal, b: *const TaggedVal) -> u8 {
    let (x, y) = ((*a).payload as usize, (*b).payload as usize);
    crate::deep::walk_into(x, y | crate::deep::BY_COPY, || {
        let am = crate::map::dynamic_to_map(a);
        let bm = crate::map::dynamic_to_map(b);
        let eq = crate::map::lin_map_eq(am, bm);
        crate::map::lin_map_release(am);
        crate::map::lin_map_release(bm);
        eq
    })
}

/// Ordering comparison for two TaggedVal* values. Returns -1, 0, or 1.
/// Compares strings lexicographically; numeric types by value; other types by tag then payload.
/// Either pointer may be null (treated as TAG_NULL, which compares less than everything else).
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_cmp(a: *const u8, b: *const u8) -> i32 {
    let av = a as *const TaggedVal;
    let bv = b as *const TaggedVal;
    let at = if av.is_null() { TAG_NULL } else { (*av).tag };
    let bt = if bv.is_null() { TAG_NULL } else { (*bv).tag };
    let ap = if av.is_null() { 0u64 } else { (*av).payload };
    let bp = if bv.is_null() { 0u64 } else { (*bv).payload };
    match (at, bt) {
        (TAG_STR, TAG_STR) => {
            let as_ptr = ap as *const crate::string::LinString;
            let bs_ptr = bp as *const crate::string::LinString;
            crate::string::lin_string_cmp(as_ptr, bs_ptr)
        }
        (TAG_INT32, TAG_INT32) => (ap as i32).cmp(&(bp as i32)) as i32,
        (TAG_INT64, TAG_INT64) => (ap as i64).cmp(&(bp as i64)) as i32,
        (TAG_UINT64, TAG_UINT64) => ap.cmp(&bp) as i32,
        (TAG_FLOAT32, TAG_FLOAT32) => {
            let af = f32::from_bits(ap as u32);
            let bf = f32::from_bits(bp as u32);
            af.partial_cmp(&bf).map(|o| o as i32).unwrap_or(0)
        }
        (TAG_FLOAT64, TAG_FLOAT64) => {
            let af = f64::from_bits(ap);
            let bf = f64::from_bits(bp);
            af.partial_cmp(&bf).map(|o| o as i32).unwrap_or(0)
        }
        // Mixed numeric: widen to f64
        (a_tag, b_tag)
            if ((a_tag >= TAG_INT32 && a_tag <= TAG_FLOAT64) || a_tag == TAG_UINT64)
                && ((b_tag >= TAG_INT32 && b_tag <= TAG_FLOAT64) || b_tag == TAG_UINT64) =>
        {
            let af = tagged_as_f64(at, ap);
            let bf = tagged_as_f64(bt, bp);
            af.partial_cmp(&bf).map(|o| o as i32).unwrap_or(0)
        }
        _ => at.cmp(&bt) as i32,
    }
}

/// An operand of an ordering comparison: the kinds that have an order (§28.10), or anything else.
enum Ordered {
    Int(i128),
    Float(f64),
    Str(*const crate::string::LinString),
    Unordered,
}

unsafe fn ordered_operand(v: *const TaggedVal) -> (u8, Ordered) {
    if v.is_null() {
        return (TAG_NULL, Ordered::Unordered);
    }
    let (tag, p) = ((*v).tag, (*v).payload);
    let kind = match tag {
        TAG_INT8 => Ordered::Int((p as i8) as i128),
        TAG_INT16 => Ordered::Int((p as i16) as i128),
        TAG_INT32 => Ordered::Int((p as i32) as i128),
        TAG_INT64 => Ordered::Int((p as i64) as i128),
        TAG_UINT8 => Ordered::Int((p as u8) as i128),
        TAG_UINT16 => Ordered::Int((p as u16) as i128),
        TAG_UINT32 => Ordered::Int((p as u32) as i128),
        TAG_UINT64 => Ordered::Int(p as i128),
        TAG_FLOAT32 => Ordered::Float(f32::from_bits(p as u32) as f64),
        TAG_FLOAT64 => Ordered::Float(f64::from_bits(p)),
        TAG_STR => Ordered::Str(p as *const crate::string::LinString),
        _ => Ordered::Unordered,
    };
    (tag, kind)
}

/// `a < b`, `a <= b`, `a > b` or `a >= b` (`op` 0 to 3) where an operand is an `AnyVal`. Faults
/// unless both are numbers or both are strings. A comparison with NaN is false. Only READS its
/// operands.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_anyval_order(a: *const u8, b: *const u8, op: u8) -> u8 {
    use std::cmp::Ordering as O;
    let (at, av) = ordered_operand(a as *const TaggedVal);
    let (bt, bv) = ordered_operand(b as *const TaggedVal);
    let order = match (av, bv) {
        (Ordered::Int(x), Ordered::Int(y)) => Some(x.cmp(&y)),
        (Ordered::Int(x), Ordered::Float(y)) => (x as f64).partial_cmp(&y),
        (Ordered::Float(x), Ordered::Int(y)) => x.partial_cmp(&(y as f64)),
        (Ordered::Float(x), Ordered::Float(y)) => x.partial_cmp(&y),
        (Ordered::Str(x), Ordered::Str(y)) => Some(crate::string::lin_string_cmp(x, y).cmp(&0)),
        _ => anyval_order_fault(at, bt, op),
    };
    order.is_some_and(|o| satisfies(o, op)) as u8
}

fn satisfies(order: std::cmp::Ordering, op: u8) -> bool {
    use std::cmp::Ordering as O;
    match op {
        0 => order == O::Less,
        1 => order != O::Greater,
        2 => order == O::Greater,
        _ => order != O::Less,
    }
}

/// `lin_tagged_cmp` as `a < b`, `a <= b`, `a > b` or `a >= b` (`op` 0 to 3), for unions with a float
/// member: a NaN is unordered against any number. Only READS its operands.
#[no_mangle]
pub unsafe extern "C" fn lin_union_float_order(a: *const u8, b: *const u8, op: u8) -> u8 {
    let (at, av) = ordered_operand(a as *const TaggedVal);
    let (bt, bv) = ordered_operand(b as *const TaggedVal);
    let nan = |v: &Ordered| matches!(v, Ordered::Float(x) if x.is_nan());
    if (nan(&av) && bt != TAG_NULL) || (nan(&bv) && at != TAG_NULL) {
        return 0;
    }
    satisfies(lin_tagged_cmp(a, b).cmp(&0), op) as u8
}

#[cold]
fn anyval_order_fault(a: u8, b: u8, op: u8) -> ! {
    let (op, named) = [("<", "lt"), ("<=", "lte"), (">", "gt"), (">=", "gte")][(op & 3) as usize];
    let library = [(TAG_BIGNUM, "BigInt", "std/bignum"), (TAG_DECIMAL, "Decimal", "std/decimal")]
        .into_iter()
        .find(|(tag, ..)| *tag == a || *tag == b);
    let advice = match library {
        Some((_, ty, module)) => format!("the operators do not order a {ty}; compare two with `{named}` from {module}"),
        None => "only two numbers or two strings have an order (check an AnyVal value with `match v is X` first)".to_string(),
    };
    crate::fault::runtime_fault(&format!(
        "Runtime error: cannot order {} against {} with `{op}`: {advice}",
        anyval_kind_name(a),
        anyval_kind_name(b),
    ))
}

/// Rank of a runtime tag in the `sortBy` key order (`lin_tagged_sort_cmp`): keys of different
/// kinds order by rank, so the comparison is a total order even across kinds. Every primitive
/// numeric tag shares one rank (numbers compare exactly by value with each other); `BigInt` and
/// `Decimal` handles each have their own rank right after it (ordered by value only among their own
/// kind: the runtime has no exact cross-kind comparison for them); every object representation
/// (map / sealed record / kept-packed sum node) shares one rank and compares equal.
fn sort_rank(tag: u8) -> u32 {
    match tag {
        TAG_NULL => 0,
        TAG_BOOL => 1,
        TAG_INT32 | TAG_INT64 | TAG_FLOAT32 | TAG_FLOAT64 | TAG_UINT64 => 2,
        TAG_BIGNUM => 3,
        TAG_DECIMAL => 4,
        TAG_STR => 5,
        TAG_ARRAY => 6,
        TAG_MAP | TAG_RECORD | TAG_SUMNODE | TAG_OBJECT => 7,
        // Opaque values (functions, handles, streams, ...): grouped by tag, equal within a tag.
        t => 8 + t as u32,
    }
}

/// A primitive numeric key, read exactly: every integer tag fits an `i128`; floats widen to `f64`
/// exactly (Float32 → Float64 is lossless).
enum SortNum {
    Int(i128),
    Float(f64),
}

unsafe fn sort_num(tag: u8, payload: u64) -> SortNum {
    match tag {
        TAG_INT32 => SortNum::Int((payload as i32) as i128),
        TAG_INT64 => SortNum::Int((payload as i64) as i128),
        TAG_UINT64 => SortNum::Int(payload as i128),
        TAG_FLOAT32 => SortNum::Float(f32::from_bits(payload as u32) as f64),
        _ => SortNum::Float(f64::from_bits(payload)),
    }
}

/// Exact comparison of an integer with a non-NaN float (no `i128 → f64` rounding).
fn cmp_int_float(i: i128, f: f64) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    // 2^127: every |f| at or above it is beyond any i128 (and covers ±inf).
    const LIMIT: f64 = 170141183460469231731687303715884105728.0;
    if f >= LIMIT {
        return Less;
    }
    if f < -LIMIT {
        return Greater;
    }
    let t = f.trunc();
    match i.cmp(&(t as i128)) {
        Equal => {
            if f > t { Less } else if f < t { Greater } else { Equal }
        }
        o => o,
    }
}

/// Total order on two floats: NaN after every number (all NaNs equal), `-0.0 == 0.0`.
fn sort_cmp_floats(x: f64, y: f64) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match (x.is_nan(), y.is_nan()) {
        (true, true) => Equal,
        (true, false) => Greater,
        (false, true) => Less,
        (false, false) => x.partial_cmp(&y).unwrap_or(Equal),
    }
}

/// Exact total order on primitive numbers for `sortBy` keys: integers and floats compare by
/// mathematical value with no lossy conversion (so `2^53 + 1` sorts after the float `2^53`), and
/// NaN sorts after every other number (all NaNs equal). `-0.0` equals `0.0`.
unsafe fn sort_cmp_numbers(at: u8, ap: u64, bt: u8, bp: u64) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match (sort_num(at, ap), sort_num(bt, bp)) {
        (SortNum::Int(x), SortNum::Int(y)) => x.cmp(&y),
        (SortNum::Float(x), SortNum::Float(y)) => sort_cmp_floats(x, y),
        (SortNum::Int(x), SortNum::Float(y)) => {
            if y.is_nan() { Less } else { cmp_int_float(x, y) }
        }
        (SortNum::Float(x), SortNum::Int(y)) => {
            if x.is_nan() { Greater } else { cmp_int_float(y, x).reverse() }
        }
    }
}

/// Element `i` of `arr` as a borrowed TaggedVal view for `lin_tagged_sort_cmp`. A sealed-record
/// array's elements are objects, which only ever compare equal, so they are reported as a
/// payload-less TAG_RECORD (never dereferenced) rather than materialised.
unsafe fn sort_elem(arr: *const crate::array::LinArray, i: usize) -> TaggedVal {
    let et = (*arr).elem_tag;
    if et == crate::array::SEALED_ARRAY_TAG || et == crate::array::SEALED_PTR_ARRAY_TAG {
        return TaggedVal { tag: TAG_RECORD, _pad: [0; 7], payload: 0 };
    }
    crate::array::array_elem_as_tagged(arr, i)
}

/// The `sortBy` key comparison (std/array, via a `lin-runtime` FFI import). Returns -1, 0 or 1.
/// Only READS its operands (no retain/release; both are borrowed). A consistent total order over
/// every runtime value (ADR-031):
///   - primitive numbers exactly by value (Int/Float mix with no f64 rounding); NaN after every
///     other number,
///   - `BigInt`s by value among themselves, `Decimal`s by value among themselves,
///   - strings by byte (`lin_tagged_cmp`),
///   - booleans `false` < `true`,
///   - arrays lexicographically, element by element with this same comparison; a proper prefix
///     sorts first (`[] < [1] < [1, 0] < [2]`),
///   - objects all compare equal (statically rejected as a `sortBy` key; reachable only via `AnyVal`),
///   - different kinds by `sort_rank`: null < bool < number < BigInt < Decimal < string < array
///     < object < other.
/// Deliberately SEPARATE from `lin_tagged_cmp`, which backs `<`/`>` on boxed operands: the
/// spec (§28.10) only defines ordering operators on numbers and strings, so this order is scoped
/// to sorting and does not leak into the operators.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_sort_cmp(a: *const u8, b: *const u8) -> i32 {
    let av = a as *const TaggedVal;
    let bv = b as *const TaggedVal;
    let at = if av.is_null() { TAG_NULL } else { (*av).tag };
    let bt = if bv.is_null() { TAG_NULL } else { (*bv).tag };
    if at == TAG_STR && bt == TAG_STR {
        return crate::string::lin_string_cmp((*av).payload as *const _, (*bv).payload as *const _);
    }
    let (ar, br) = (sort_rank(at), sort_rank(bt));
    if ar != br {
        return ar.cmp(&br) as i32;
    }
    match ar {
        2 => sort_cmp_numbers(at, (*av).payload, bt, (*bv).payload) as i32,
        3 => crate::bignum::lin_bignum_cmp(a, b),
        4 => crate::decimal::lin_decimal_cmp(a, b),
        5 => lin_tagged_cmp(a, b),
        1 => (((*av).payload & 0xFF) != 0).cmp(&(((*bv).payload & 0xFF) != 0)) as i32,
        6 => {
            let aa = (*av).payload as *const crate::array::LinArray;
            let ba = (*bv).payload as *const crate::array::LinArray;
            if aa == ba {
                return 0;
            }
            let alen = if aa.is_null() { 0 } else { (*aa).len as usize };
            let blen = if ba.is_null() { 0 } else { (*ba).len as usize };
            for i in 0..alen.min(blen) {
                let ae = sort_elem(aa, i);
                let be = sort_elem(ba, i);
                let c = lin_tagged_sort_cmp(
                    &ae as *const TaggedVal as *const u8,
                    &be as *const TaggedVal as *const u8,
                );
                if c != 0 {
                    return c;
                }
            }
            alen.cmp(&blen) as i32
        }
        _ => 0,
    }
}

/// Stable permutation for keys that are all `Int32`, all `Int64` or all `Float64`: sorts `(key, index)`
/// pairs with a direct comparison (same order as `lin_tagged_sort_cmp`: NaN after every number, all NaNs
/// equal, `-0.0 == 0.0`). `None` for any other key mix.
unsafe fn sort_perm_uniform_numeric(views: &[TaggedVal]) -> Option<Vec<u32>> {
    let first = views.first()?.tag;
    if !views.iter().all(|v| v.tag == first) {
        return None;
    }
    match first {
        TAG_INT32 | TAG_INT64 => {
            let mut keyed: Vec<(i64, u32)> = views
                .iter()
                .enumerate()
                .map(|(i, v)| match sort_num(v.tag, v.payload) {
                    SortNum::Int(k) => (k as i64, i as u32),
                    SortNum::Float(_) => unreachable!("integer tag decoded as float"),
                })
                .collect();
            keyed.sort_by_key(|&(k, _)| k);
            Some(keyed.into_iter().map(|(_, i)| i).collect())
        }
        TAG_FLOAT64 => {
            let mut keyed: Vec<(f64, u32)> = views
                .iter()
                .enumerate()
                .map(|(i, v)| match sort_num(v.tag, v.payload) {
                    SortNum::Float(k) => (k, i as u32),
                    SortNum::Int(_) => unreachable!("float tag decoded as integer"),
                })
                .collect();
            keyed.sort_by(|a, b| sort_cmp_floats(a.0, b.0));
            Some(keyed.into_iter().map(|(_, i)| i).collect())
        }
        _ => None,
    }
}

/// The bytes of each key where every one is a string.
unsafe fn text_keys(views: &[TaggedVal]) -> Option<Vec<TextKey<'_>>> {
    if !views.iter().all(|v| v.tag == TAG_STR) {
        return None;
    }
    Some(views.iter().map(|v| TextKey::new(&*(v.payload as *const crate::string::LinString))).collect())
}

/// A text sort key, ordered as `lin_string_cmp` orders its string: by byte. The first eight bytes,
/// held big-endian and padded with zeros, decide most comparisons without reading the string.
struct TextKey<'a> {
    head: u64,
    text: &'a crate::string::LinString,
}

impl<'a> TextKey<'a> {
    unsafe fn new(s: &'a crate::string::LinString) -> Self {
        let bytes = std::slice::from_raw_parts(s.data.as_ptr(), s.len as usize);
        let mut head = [0; 8];
        let n = bytes.len().min(8);
        head[..n].copy_from_slice(&bytes[..n]);
        TextKey { head: u64::from_be_bytes(head), text: s }
    }

    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.head.cmp(&other.head).then_with(|| unsafe { self.bytes().cmp(other.bytes()) })
    }

    unsafe fn bytes(&self) -> &'a [u8] {
        std::slice::from_raw_parts(self.text.data.as_ptr(), self.text.len as usize)
    }
}

/// [`sort_perm_uniform_numeric`] for keys that are all strings.
unsafe fn sort_perm_text(views: &[TaggedVal]) -> Option<Vec<u32>> {
    let mut keyed: Vec<(TextKey<'_>, u32)> = text_keys(views)?.into_iter().zip(0..).collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    Some(keyed.into_iter().map(|(_, i)| i).collect())
}

/// Below this many keys `sort_unstable` on the packed words beats the radix passes.
const RADIX_MIN_LEN: usize = 1500;
const RADIX_BITS: u32 = 11;
const RADIX_BUCKETS: usize = 1 << RADIX_BITS;

/// Writes the stable ascending permutation of the integer `keys` (at most `i32::MAX` of them) to
/// `out`. Returns false, having written nothing, when the keys are unordered and `(key - min, index)`
/// does not fit in 64 bits.
///
/// # Safety
/// `out` must be valid for `keys.len()` writes.
unsafe fn sort_perm_int_keys<K: Copy + Into<i64>>(keys: &[K], out: *mut i32) -> bool {
    let n = keys.len();
    let Some(&first) = keys.first() else {
        return true;
    };
    let mut prev: i64 = first.into();
    let (mut lo, mut hi) = (prev, prev);
    let (mut ascending, mut descending) = (true, true);
    for &k in &keys[1..] {
        let k: i64 = k.into();
        ascending &= prev <= k;
        descending &= prev > k;
        lo = lo.min(k);
        hi = hi.max(k);
        prev = k;
    }
    if ascending {
        for i in 0..n {
            *out.add(i) = i as i32;
        }
        return true;
    }
    // Only strictly: reversing equal keys would reorder ties.
    if descending {
        for i in 0..n {
            *out.add(i) = (n - 1 - i) as i32;
        }
        return true;
    }
    let range = hi.wrapping_sub(lo) as u64;
    let key_bits = u64::BITS - range.leading_zeros();
    let index_bits = u64::BITS - (n as u64 - 1).leading_zeros();
    if key_bits + index_bits > u64::BITS {
        return false;
    }
    let mut words: Vec<u64> = keys
        .iter()
        .enumerate()
        .map(|(i, &k)| ((k.into().wrapping_sub(lo) as u64) << index_bits) | i as u64)
        .collect();
    if n < RADIX_MIN_LEN {
        words.sort_unstable();
    } else {
        radix_sort_high_bits(&mut words, index_bits, key_bits);
    }
    let mask = (1u64 << index_bits) - 1;
    for (j, &w) in words.iter().enumerate() {
        *out.add(j) = (w & mask) as i32;
    }
    true
}

/// Stable LSD radix sort of `words` by the `bits` bits starting at bit `low`.
fn radix_sort_high_bits(words: &mut Vec<u64>, low: u32, bits: u32) {
    radix_sort(words, bits, |w, shift| w >> (low + shift));
}

/// Stable LSD radix sort of `items` by a key of `bits` bits; `key(item, shift)` is that key shifted
/// down by `shift`, any higher bits ignored.
fn radix_sort<T: Copy + Default>(items: &mut Vec<T>, bits: u32, key: impl Fn(T, u32) -> u64) {
    let n = items.len();
    let passes = bits.div_ceil(RADIX_BITS) as usize;
    let digit = |w: T, pass: usize| key(w, RADIX_BITS * pass as u32) as usize & (RADIX_BUCKETS - 1);
    let mut counts = vec![[0u32; RADIX_BUCKETS]; passes];
    for &w in items.iter() {
        for (pass, count) in counts.iter_mut().enumerate() {
            count[digit(w, pass)] += 1;
        }
    }
    let mut scratch = vec![T::default(); n];
    for (pass, next) in counts.iter_mut().enumerate() {
        if next[digit(items[0], pass)] as usize == n {
            continue;
        }
        let mut start = 0;
        for slot in next.iter_mut() {
            start += std::mem::replace(slot, start);
        }
        for &w in items.iter() {
            let slot = &mut next[digit(w, pass)];
            scratch[*slot as usize] = w;
            *slot += 1;
        }
        std::mem::swap(items, &mut scratch);
    }
}

/// `lin_sort_perm` for a flat `Int32`/`Int64`/`Float64` key array: reads the keys straight from the flat
/// buffer (no per-key `TaggedVal` view) and writes the permutation into the output array's buffer in
/// place. Same order as `sort_perm_uniform_numeric`: ascending, ties by original index, NaN after every
/// number. `None` for any other element form.
unsafe fn sort_perm_flat_numeric(arr: *const crate::array::LinArray, et: u8, n: usize) -> Option<*mut crate::array::LinArray> {
    let out = match et {
        TAG_INT32 | TAG_INT64 | TAG_FLOAT64 => crate::array::lin_flat_array_alloc_i32(n as u64),
        _ => return None,
    };
    let od = (*out).data as *mut i32;
    match et {
        TAG_INT32 => {
            // An `Int32` key range and an index below 2^31 always pack into one word.
            let packed = sort_perm_int_keys(std::slice::from_raw_parts((*arr).data as *const i32, n), od);
            debug_assert!(packed);
        }
        TAG_INT64 if sort_perm_int_keys(std::slice::from_raw_parts((*arr).data as *const i64, n), od) => {}
        TAG_INT64 => {
            let d = (*arr).data as *const i64;
            let mut keyed: Vec<(i64, u32)> = (0..n).map(|i| (*d.add(i), i as u32)).collect();
            keyed.sort_unstable();
            for (j, &(_, i)) in keyed.iter().enumerate() {
                *od.add(j) = i as i32;
            }
        }
        _ => {
            let d = (*arr).data as *const f64;
            let mut keyed: Vec<(f64, u32)> = (0..n).map(|i| (*d.add(i), i as u32)).collect();
            keyed.sort_unstable_by(|a, b| sort_cmp_floats(a.0, b.0).then(a.1.cmp(&b.1)));
            for (j, &(_, i)) in keyed.iter().enumerate() {
                *od.add(j) = i as i32;
            }
        }
    }
    (*out).len = n as _;
    Some(out)
}

/// The keys of a comparator sort that is a difference of `Int32` keys, or `None` where two of them
/// differ by more than an `Int32` holds: the comparator then wraps, and only it gives its order.
unsafe fn difference_keys<'a>(arr: *const crate::array::LinArray) -> Option<&'a [i32]> {
    if (*arr).elem_tag != TAG_INT32 {
        return None;
    }
    let keys = std::slice::from_raw_parts((*arr).data as *const i32, (*arr).len as usize);
    let (min, max) = keys.iter().fold((i32::MAX, i32::MIN), |(lo, hi), &k| (lo.min(k), hi.max(k)));
    (keys.is_empty() || max as i64 - min as i64 <= i32::MAX as i64).then_some(keys)
}

/// A comparator sort by `a - b` (`b - a` when `descending`) of a flat `Int32` list, in place. Returns
/// 0 and leaves the list alone where the comparator would overflow.
#[no_mangle]
pub unsafe extern "C" fn lin_sort_by_difference(arr: *mut crate::array::LinArray, descending: i32) -> i32 {
    if difference_keys(arr).is_none() {
        return 0;
    }
    let keys = std::slice::from_raw_parts_mut((*arr).data as *mut i32, (*arr).len as usize);
    if descending != 0 {
        keys.sort_unstable_by(|a, b| b.cmp(a));
    } else {
        keys.sort_unstable();
    }
    1
}

fn sort_in_order<T>(items: &mut [T], descending: i32, cmp: impl Fn(&T, &T) -> std::cmp::Ordering) {
    if descending != 0 {
        items.sort_unstable_by(|a, b| cmp(b, a));
    } else {
        items.sort_unstable_by(cmp);
    }
}

/// Sort a `String[]` in place in natural order (byte order, as `<` compares). Equal strings cannot be
/// told apart, so the sort need not be stable.
#[no_mangle]
pub unsafe extern "C" fn lin_sort_natural_strings(arr: *mut crate::array::LinArray, descending: i32) -> i32 {
    let items = std::slice::from_raw_parts_mut((*arr).data, (*arr).len as usize);
    sort_in_order(items, descending, |a, b| {
        let [a, b] = [a, b].map(|e| (*(e.payload as *const crate::string::LinString)).as_str());
        a.as_bytes().cmp(b.as_bytes())
    });
    1
}

/// [`lin_sort_natural_strings`] for a flat list of integers of any width.
#[no_mangle]
pub unsafe extern "C" fn lin_sort_natural_ints(arr: *mut crate::array::LinArray, descending: i32) -> i32 {
    unsafe fn sort<T: Ord>(arr: *mut crate::array::LinArray, descending: i32) {
        let items = std::slice::from_raw_parts_mut((*arr).data as *mut T, (*arr).len as usize);
        sort_in_order(items, descending, T::cmp);
    }
    match (*arr).elem_tag {
        TAG_INT8 => sort::<i8>(arr, descending),
        TAG_UINT8 => sort::<u8>(arr, descending),
        TAG_INT16 => sort::<i16>(arr, descending),
        TAG_UINT16 => sort::<u16>(arr, descending),
        TAG_INT32 => sort::<i32>(arr, descending),
        TAG_UINT32 => sort::<u32>(arr, descending),
        TAG_INT64 => sort::<i64>(arr, descending),
        TAG_UINT64 => sort::<u64>(arr, descending),
        _ => return 0,
    }
    1
}

/// [`lin_sort_by_difference`] for elements ordered by a key each: writes into `order`, a flat `Int32`
/// list as long as `keys`, the positions in stable key order.
#[no_mangle]
pub unsafe extern "C" fn lin_order_by_difference(
    keys: *const crate::array::LinArray,
    order: *mut crate::array::LinArray,
    descending: i32,
) -> i32 {
    let Some(keys) = difference_keys(keys) else { return 0 };
    let out = (*order).data as *mut i32;
    // `!k` reverses the order of every `Int32` and keeps equal keys equal.
    let packed = if descending != 0 {
        sort_perm_int_keys(&keys.iter().map(|&k| !k).collect::<Vec<i32>>(), out)
    } else {
        sort_perm_int_keys(keys, out)
    };
    packed as i32
}

/// `sortBy` permutation (std/array, via a `lin-runtime` FFI import): the stable ascending order of the
/// indices `0..keys.len()` by `keys[i]`, as a fresh flat `Int32[]`. Orders with `lin_tagged_sort_cmp`
/// (ADR-031) over borrowed views of the keys, so there is no closure call or allocation per comparison.
/// `keys` is the raw key array (the stdlib declares the parameter as `AnyVal[]`, so the caller creates no
/// union box that it would have to release); it is only read. Faults on a null array and on a packed
/// record-element key array, which has no key order (object keys are rejected at the `sortBy` call site; reaching one here must not
/// silently compare equal).
// `extern "C-unwind"`: `runtime_fault` panics inside an async boundary and must unwind through this
// frame to the boundary's catch_unwind (see `lin_tagged_arith`).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sort_perm(arr: *const crate::array::LinArray) -> *mut crate::array::LinArray {
    if arr.is_null() {
        crate::fault::runtime_fault("sortBy: key array is null");
    }
    let et = (*arr).elem_tag;
    if et == crate::array::SEALED_ARRAY_TAG || et == crate::array::SEALED_PTR_ARRAY_TAG {
        crate::fault::runtime_fault("sortBy: record keys cannot be ordered");
    }
    let n = (*arr).len as usize;
    if n > i32::MAX as usize {
        crate::fault::runtime_fault("sortBy: too many elements to sort");
    }
    if let Some(out) = sort_perm_flat_numeric(arr, et, n) {
        return out;
    }
    let views: Vec<TaggedVal> = (0..n).map(|i| sort_elem(arr, i)).collect();
    if let Some(order) = sort_perm_uniform_numeric(&views).or_else(|| sort_perm_text(&views)) {
        let out = crate::array::lin_flat_array_alloc_i32(n as u64);
        for i in order {
            crate::array::lin_flat_array_push_i32(out, i as i32);
        }
        return out;
    }
    let mut order: Vec<u32> = (0..n as u32).collect();
    // `sort_by` may panic on a comparator that is not a total order; a panic must not cross the C ABI.
    let sorted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        order.sort_by(|&a, &b| {
            let c = lin_tagged_sort_cmp(
                &views[a as usize] as *const TaggedVal as *const u8,
                &views[b as usize] as *const TaggedVal as *const u8,
            );
            c.cmp(&0)
        });
    }));
    if sorted.is_err() {
        crate::fault::runtime_fault("sortBy: keys are not totally ordered");
    }
    let out = crate::array::lin_flat_array_alloc_i32(n as u64);
    for i in order {
        crate::array::lin_flat_array_push_i32(out, i as i32);
    }
    out
}

/// One part of every element's sort key.
struct Column<'a> {
    parts: Parts<'a>,
    descending: bool,
}

enum Parts<'a> {
    Int32(&'a [i32]),
    Int64(&'a [i64]),
    UInt64(&'a [u64]),
    Int16(&'a [i16]),
    Int8(&'a [i8]),
    UInt32(&'a [u32]),
    UInt16(&'a [u16]),
    UInt8(&'a [u8]),
    Float64(&'a [f64]),
    Float32(&'a [f32]),
    Text(Vec<TextKey<'a>>),
    Tagged(Vec<TaggedVal>),
}

const SIGN: u64 = 1 << 63;

/// Heads are read this many at a time, so that the match on the element type is compiled once.
const HEADS: usize = 256;

impl<'a> Column<'a> {
    unsafe fn new(arr: *const crate::array::LinArray, n: usize, descending: bool) -> Self {
        unsafe fn flat<'a, T>(arr: *const crate::array::LinArray, n: usize) -> &'a [T] {
            std::slice::from_raw_parts((*arr).data as *const T, n)
        }
        let parts = match (*arr).elem_tag {
            _ if n == 0 => Parts::Int32(&[]),
            TAG_INT32 => Parts::Int32(flat(arr, n)),
            TAG_INT64 => Parts::Int64(flat(arr, n)),
            TAG_UINT64 => Parts::UInt64(flat(arr, n)),
            TAG_INT16 => Parts::Int16(flat(arr, n)),
            TAG_INT8 => Parts::Int8(flat(arr, n)),
            TAG_UINT32 => Parts::UInt32(flat(arr, n)),
            TAG_UINT16 => Parts::UInt16(flat(arr, n)),
            TAG_UINT8 => Parts::UInt8(flat(arr, n)),
            TAG_FLOAT64 => Parts::Float64(flat(arr, n)),
            TAG_FLOAT32 => Parts::Float32(flat(arr, n)),
            _ => {
                let views: Vec<TaggedVal> = (0..n).map(|i| sort_elem(arr, i)).collect();
                if views.iter().all(|v| v.tag == TAG_STR) {
                    let text = |v: &TaggedVal| TextKey::new(&*(v.payload as *const crate::string::LinString));
                    Parts::Text(views.iter().map(text).collect())
                } else {
                    Parts::Tagged(views)
                }
            }
        };
        Column { parts, descending }
    }

    /// Whether equal heads mean equal parts.
    fn exact(&self) -> bool {
        !matches!(self.parts, Parts::Text(_))
    }

    /// Whether each part has a head: a number that orders as the parts do.
    fn has_heads(&self) -> bool {
        match &self.parts {
            Parts::Tagged(k) => k.iter().all(|v| v.tag == TAG_BOOL),
            _ => true,
        }
    }

    /// The heads of the parts from `from`, as many as `out` holds. Only where `has_heads`.
    fn heads(&self, from: usize, out: &mut [u64]) {
        fn fill<T: Copy>(k: &[T], from: usize, out: &mut [u64], head: impl Fn(T) -> u64) {
            for (slot, &v) in out.iter_mut().zip(&k[from..]) {
                *slot = head(v);
            }
        }
        match &self.parts {
            Parts::Int32(k) => fill(k, from, out, |v| v as i64 as u64 ^ SIGN),
            Parts::Int64(k) => fill(k, from, out, |v| v as u64 ^ SIGN),
            Parts::UInt64(k) => fill(k, from, out, |v| v),
            Parts::Int16(k) => fill(k, from, out, |v| v as i64 as u64 ^ SIGN),
            Parts::Int8(k) => fill(k, from, out, |v| v as i64 as u64 ^ SIGN),
            Parts::UInt32(k) => fill(k, from, out, u64::from),
            Parts::UInt16(k) => fill(k, from, out, u64::from),
            Parts::UInt8(k) => fill(k, from, out, u64::from),
            Parts::Float64(k) => fill(k, from, out, float_head),
            Parts::Float32(k) => fill(k, from, out, |v| float_head(f64::from(v))),
            Parts::Text(k) => {
                for (slot, text) in out.iter_mut().zip(&k[from..]) {
                    *slot = text.head;
                }
            }
            Parts::Tagged(k) => {
                for (slot, v) in out.iter_mut().zip(&k[from..]) {
                    *slot = u64::from(v.payload & 0xFF != 0);
                }
            }
        }
    }

    /// Calls `each` with every position and its head.
    fn for_heads(&self, n: usize, mut each: impl FnMut(usize, u64)) {
        let mut chunk = [0u64; HEADS];
        for from in (0..n).step_by(HEADS) {
            let chunk = &mut chunk[..HEADS.min(n - from)];
            self.heads(from, chunk);
            for (i, &head) in chunk.iter().enumerate() {
                each(from + i, head);
            }
        }
    }

    /// The least and greatest head, `None` where the parts have no head.
    fn bounds(&self, n: usize) -> Option<(u64, u64)> {
        if n == 0 || !self.has_heads() {
            return None;
        }
        let (mut lo, mut hi) = (u64::MAX, 0);
        self.for_heads(n, |_, head| (lo, hi) = (lo.min(head), hi.max(head)));
        Some((lo, hi))
    }

    /// As `lin_tagged_sort_cmp` orders the two parts, the other way about when descending.
    #[inline(always)]
    fn cmp(&self, a: usize, b: usize) -> std::cmp::Ordering {
        let order = match &self.parts {
            Parts::Int32(k) => k[a].cmp(&k[b]),
            Parts::Int64(k) => k[a].cmp(&k[b]),
            Parts::UInt64(k) => k[a].cmp(&k[b]),
            Parts::Int16(k) => k[a].cmp(&k[b]),
            Parts::Int8(k) => k[a].cmp(&k[b]),
            Parts::UInt32(k) => k[a].cmp(&k[b]),
            Parts::UInt16(k) => k[a].cmp(&k[b]),
            Parts::UInt8(k) => k[a].cmp(&k[b]),
            Parts::Float64(k) => sort_cmp_floats(k[a], k[b]),
            Parts::Float32(k) => sort_cmp_floats(f64::from(k[a]), f64::from(k[b])),
            Parts::Text(k) => k[a].cmp(&k[b]),
            Parts::Tagged(k) => unsafe {
                lin_tagged_sort_cmp(
                    &k[a] as *const TaggedVal as *const u8,
                    &k[b] as *const TaggedVal as *const u8,
                )
                .cmp(&0)
            },
        };
        if self.descending {
            order.reverse()
        } else {
            order
        }
    }
}

/// A float's bits, ordered as `sort_cmp_floats` orders the floats.
fn float_head(v: f64) -> u64 {
    if v.is_nan() {
        return u64::MAX;
    }
    let bits = if v == 0.0 { 0 } else { v.to_bits() };
    if bits >> 63 == 0 {
        bits | 1 << 63
    } else {
        !bits
    }
}

/// How a column's heads go into a packed key: `(head ^ flip) - base`, `width` bits, at `shift`.
struct Field<'a, 'c> {
    column: &'c Column<'a>,
    base: u64,
    flip: u64,
    width: u32,
    shift: u32,
}

/// The leading columns that fit into a key of `room` bits, each in as few bits as its values span,
/// and the key's width. Every column must have a head and be exact.
fn layout<'a, 'c>(columns: &'c [Column<'a>], n: usize, room: u32) -> (Vec<Field<'a, 'c>>, u32) {
    let mut fields = Vec::new();
    let mut used = 0;
    for column in columns.iter().take_while(|c| c.exact()) {
        let Some((lo, hi)) = column.bounds(n) else { break };
        let width = u64::BITS - (hi - lo).leading_zeros();
        if used + width > room {
            break;
        }
        // `!head` reverses the order.
        let (base, flip) = if column.descending { (!hi, u64::MAX) } else { (lo, 0) };
        fields.push(Field { column, base, flip, width, shift: 0 });
        used += width;
    }
    let mut below = used;
    for field in &mut fields {
        below -= field.width;
        field.shift = below;
    }
    (fields, used)
}

/// ORs each field of each element into `keys`, `put` taking a field's value to its place.
fn pack<T>(keys: &mut [T], fields: &[Field], put: impl Fn(&mut T, u64, u32)) {
    for field in fields {
        let Field { column, base, flip, shift, width } = *field;
        if width == 0 {
            continue;
        }
        column.for_heads(keys.len(), |i, head| put(&mut keys[i], (head ^ flip) - base, shift));
    }
}

/// The positions of `words`, each `(key << index_bits) | position` with `key_bits` of key, in order
/// of key and then position.
fn order_words(mut words: Vec<u64>, index_bits: u32, key_bits: u32) -> Vec<u32> {
    let mask = (1u64 << index_bits) - 1;
    if !words.is_sorted() {
        // Keys strictly the other way about: no ties to keep in order.
        if words.windows(2).all(|w| w[0] >> index_bits > w[1] >> index_bits) {
            words.reverse();
        } else if words.len() < RADIX_MIN_LEN {
            words.sort_unstable();
        } else {
            radix_sort_high_bits(&mut words, index_bits, key_bits);
        }
    }
    words.into_iter().map(|w| (w & mask) as u32).collect()
}

/// [`order_columns`] where every column is exact and the values fit one or two words, `None` otherwise.
fn order_packed(columns: &[Column], n: usize) -> Option<Vec<u32>> {
    if n < 2 || !columns.iter().all(Column::exact) {
        return None;
    }
    let (fields, bits) = layout(columns, n, u64::BITS);
    let index_bits = u64::BITS - (n as u64 - 1).leading_zeros();
    if fields.len() == columns.len() && bits + index_bits <= u64::BITS {
        let mut words: Vec<u64> = (0..n as u64).collect();
        pack(&mut words, &fields, |word, v, shift| *word |= v << (shift + index_bits));
        return Some(order_words(words, index_bits, bits));
    }
    if fields.len() == columns.len() {
        // One word, the position beside it.
        let mut keyed: Vec<(u64, u32)> = (0..n as u32).map(|i| (0, i)).collect();
        pack(&mut keyed, &fields, |k, v, shift| k.0 |= v << shift);
        return Some(order_keyed(keyed, |keyed| radix_sort(keyed, bits, |k, shift| k.0 >> shift)));
    }
    // Two words and the position. The first word holds the leading columns that fit it.
    let low = &columns[fields.len()..];
    let (low_fields, low_bits) = layout(low, n, u64::BITS);
    if low_fields.len() != low.len() {
        return None;
    }
    let mut keyed: Vec<([u64; 2], u32)> = (0..n as u32).map(|i| ([0; 2], i)).collect();
    pack(&mut keyed, &fields, |k, v, shift| k.0[0] |= v << shift);
    pack(&mut keyed, &low_fields, |k, v, shift| k.0[1] |= v << shift);
    Some(order_keyed(keyed, |keyed| {
        if low_bits > 0 {
            radix_sort(keyed, low_bits, |k, shift| k.0[1] >> shift);
        }
        radix_sort(keyed, bits, |k, shift| k.0[0] >> shift);
    }))
}

/// The positions of `keyed`, which is in position order, in order of key and then position; `radix`
/// is the stable sort by key.
fn order_keyed<K: Ord + Copy>(mut keyed: Vec<(K, u32)>, radix: impl FnOnce(&mut Vec<(K, u32)>)) -> Vec<u32> {
    if !keyed.is_sorted() {
        if keyed.windows(2).all(|w| w[0].0 > w[1].0) {
            keyed.reverse();
        } else if keyed.len() < RADIX_MIN_LEN {
            keyed.sort_unstable();
        } else {
            radix(&mut keyed);
        }
    }
    keyed.into_iter().map(|(_, i)| i).collect()
}

/// Fewer elements than this are not worth measuring the columns' value spans for.
const PACK_MIN_LEN: usize = 64;

/// The positions `0..n` in key order, ties by position, all of them or the first `part`. Each position
/// is sorted beside a number from its leading columns, which decides most comparisons.
unsafe fn order_columns(columns: &[Column], n: usize, part: usize) -> Vec<u32> {
    let small = n < PACK_MIN_LEN;
    if part >= n && !small {
        if let Some(order) = order_packed(columns, n) {
            return order;
        }
    }
    // The leading exact columns, then as much of the next column's head as there is room for.
    let (fields, used) = if small { (Vec::new(), 0) } else { layout(columns, n, u64::BITS) };
    let mut exact = fields.len();
    let mut heads = vec![0u64; n];
    if let Some(next) = columns.get(exact).filter(|c| used < u64::BITS && c.has_heads()) {
        let flip = if next.descending { u64::MAX } else { 0 };
        if used == 0 {
            next.heads(0, &mut heads);
            if next.descending {
                heads.iter_mut().for_each(|head| *head = !*head);
            }
            // A whole exact head leaves nothing to compare in its column.
            exact += usize::from(next.exact());
        } else {
            pack(&mut heads, &fields, |head, v, shift| *head |= v << (shift + u64::BITS - used));
            next.for_heads(n, |i, head| heads[i] |= (head ^ flip) >> used);
        }
    } else if used > 0 {
        pack(&mut heads, &fields, |head, v, shift| *head |= v << (shift + u64::BITS - used));
    }
    let rest = &columns[exact..];
    let cmp = |a: &(u64, u32), b: &(u64, u32)| {
        if a.0 != b.0 {
            return a.0.cmp(&b.0);
        }
        for column in rest {
            let order = column.cmp(a.1 as usize, b.1 as usize);
            if order.is_ne() {
                return order;
            }
        }
        std::cmp::Ordering::Equal
    };
    let mut keyed: Vec<(u64, u32)> = heads.into_iter().zip(0..n as u32).collect();
    if part < n {
        let total = |a: &(u64, u32), b: &(u64, u32)| cmp(a, b).then(a.1.cmp(&b.1));
        keyed.select_nth_unstable_by(part, total);
        keyed.truncate(part);
        keyed.sort_unstable_by(total);
    } else {
        keyed.sort_by(cmp);
    }
    keyed.into_iter().map(|(_, i)| i).collect()
}

/// A comparator sort by `count` keys, one list each, most significant first: writes into `order`, a
/// flat `Int32` list as long as they are, the positions in stable key order. Bit `i` of `descending`
/// reverses key `i`; bit `i` of `difference` says the comparator subtracts two of them. Returns 0 and
/// writes nothing where the keys do not give the comparator's order: a subtraction that wraps, or a
/// NaN, which is neither before nor after any number.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_order_by_keys(
    order: *mut crate::array::LinArray,
    k0: *const crate::array::LinArray,
    k1: *const crate::array::LinArray,
    k2: *const crate::array::LinArray,
    k3: *const crate::array::LinArray,
    count: i32,
    descending: i32,
    difference: i32,
) -> i32 {
    let n = (*order).len as usize;
    let keys = [k0, k1, k2, k3];
    for (i, &key) in keys.iter().take(count as usize).enumerate() {
        if difference & (1 << i) != 0 && difference_keys(key).is_none() {
            return 0;
        }
        let nan = match (*key).elem_tag {
            TAG_FLOAT64 => std::slice::from_raw_parts((*key).data as *const f64, n).iter().any(|v| v.is_nan()),
            TAG_FLOAT32 => std::slice::from_raw_parts((*key).data as *const f32, n).iter().any(|v| v.is_nan()),
            _ => false,
        };
        if nan {
            return 0;
        }
    }
    let columns: Vec<Column> = keys
        .iter()
        .take(count as usize)
        .enumerate()
        .map(|(i, &key)| Column::new(key, n, descending & (1 << i) != 0))
        .collect();
    let out = (*order).data as *mut i32;
    for (j, i) in order_columns(&columns, n, n).into_iter().enumerate() {
        *out.add(j) = i as i32;
    }
    1
}

/// `lin_sort_perm_first` of keys held as one list per part. `elements` is the length of the list being
/// sorted: a key function that removed elements leaves indexes that must still fault.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sort_columns(
    columns: *const crate::array::LinArray,
    count: i32,
    elements: i32,
) -> *mut crate::array::LinArray {
    let parts: Vec<*const crate::array::LinArray> = (0..(*columns).len as usize)
        .map(|i| sort_elem(columns, i).payload as *const crate::array::LinArray)
        .collect();
    let n = parts.first().map_or(0, |&p| (*p).len as usize);
    if n > i32::MAX as usize {
        crate::fault::runtime_fault("sortBy: too many elements to sort");
    }
    let parts: Vec<Column> = parts.into_iter().map(|p| Column::new(p, n, false)).collect();
    let part = if count >= 0 && (count as usize) < n / 4 && (elements as usize) >= n { count as usize } else { n };
    // `sort_by` may panic on a comparator that is not a total order; a panic must not cross the C ABI.
    let order = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| order_columns(&parts, n, part)));
    let Ok(order) = order else { crate::fault::runtime_fault("sortBy: keys are not totally ordered") };
    let out = crate::array::lin_flat_array_alloc_i32(order.len() as u64);
    for i in order {
        crate::array::lin_flat_array_push_i32(out, i as i32);
    }
    out
}

/// `lin_sort_perm` for a reader of the first `count` indices: those, in the same order. A negative
/// `count`, or one near the length, gives the whole permutation.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sort_perm_first(
    arr: *const crate::array::LinArray,
    count: i32,
) -> *mut crate::array::LinArray {
    // Selecting is only worth it for a small part, a smaller one for numbers: their full sort is fast.
    let part = |et: u8| if matches!(et, TAG_INT32 | TAG_INT64 | TAG_FLOAT64) { 16 } else { 4 };
    if arr.is_null() || count < 0 || count as u64 >= (*arr).len / part((*arr).elem_tag) {
        return lin_sort_perm(arr);
    }
    let et = (*arr).elem_tag;
    let n = (*arr).len as usize;
    if et == crate::array::SEALED_ARRAY_TAG || et == crate::array::SEALED_PTR_ARRAY_TAG || n > i32::MAX as usize {
        return lin_sort_perm(arr);
    }
    let count = count as usize;
    let order = match et {
        TAG_INT32 => {
            let keys = std::slice::from_raw_parts((*arr).data as *const i32, n);
            first_in_order(n, count, &|a, b| keys[a].cmp(&keys[b]))
        }
        TAG_INT64 => {
            let keys = std::slice::from_raw_parts((*arr).data as *const i64, n);
            first_in_order(n, count, &|a, b| keys[a].cmp(&keys[b]))
        }
        TAG_FLOAT64 => {
            let keys = std::slice::from_raw_parts((*arr).data as *const f64, n);
            first_in_order(n, count, &|a, b| sort_cmp_floats(keys[a], keys[b]))
        }
        _ => {
            let views: Vec<TaggedVal> = (0..n).map(|i| sort_elem(arr, i)).collect();
            match text_keys(&views) {
                Some(keys) => first_in_order(n, count, &|a, b| keys[a].cmp(&keys[b])),
                None => first_in_order(n, count, &|a, b| {
                    lin_tagged_sort_cmp(
                        &views[a] as *const TaggedVal as *const u8,
                        &views[b] as *const TaggedVal as *const u8,
                    )
                    .cmp(&0)
                }),
            }
        }
    };
    let out = crate::array::lin_flat_array_alloc_i32(count as u64);
    for i in order {
        crate::array::lin_flat_array_push_i32(out, i as i32);
    }
    out
}

/// The first `count` of the indices `0..n` (`count < n`) in the stable order `by`, which is dynamic
/// so that there is one copy of the selection and sort in every binary, not one per key type.
unsafe fn first_in_order(n: usize, count: usize, by: &dyn Fn(usize, usize) -> std::cmp::Ordering) -> Vec<u32> {
    let total = |a: &u32, b: &u32| by(*a as usize, *b as usize).then(a.cmp(b));
    let mut order: Vec<u32> = (0..n as u32).collect();
    let sorted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        order.select_nth_unstable_by(count, total);
        order.truncate(count);
        order.sort_unstable_by(total);
    }));
    if sorted.is_err() {
        crate::fault::runtime_fault("sortBy: keys are not totally ordered");
    }
    order
}

pub(crate) unsafe fn tagged_as_f64(tag: u8, payload: u64) -> f64 {
    match tag {
        TAG_INT32 => (payload as i32) as f64,
        TAG_INT64 => (payload as i64) as f64,
        TAG_UINT64 => payload as f64,
        TAG_FLOAT32 => f32::from_bits(payload as u32) as f64,
        TAG_FLOAT64 => f64::from_bits(payload),
        _ => 0.0,
    }
}

/// Arithmetic on two boxed numeric TaggedVal*, dispatching on the runtime tags.
/// `op`: 0=Add 1=Sub 2=Mul 3=Div 4=Mod. Returns a freshly boxed numeric TaggedVal*.
///
/// Codegen uses this for `a OP b` when both operands are boxed union/AnyVal values
/// (e.g. fields destructured from an object by a `has` pattern): their concrete
/// numeric type is only known at runtime, so unboxing to a fixed type in codegen
/// would reinterpret a float's bits as an integer. If either operand is a float,
/// the result is Float64; otherwise the widest integer tag present is preserved.
// `extern "C-unwind"`: a non-numeric operand raises `runtime_fault`, which PANICS inside an
// async boundary and must unwind THROUGH this C-ABI frame to the boundary's catch_unwind (a
// plain `extern "C"` fn aborts the process on unwind since Rust 1.81). Outside a boundary it
// `process::exit`s and never unwinds, so the ABI change is invisible there. Mirrors `lin_panic`
// and the array-bounds accessors (`lin_array_get`).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_tagged_arith(a: *const u8, b: *const u8, op: i32) -> *mut u8 {
    let av = a as *const TaggedVal;
    let bv = b as *const TaggedVal;
    let at = if av.is_null() { TAG_NULL } else { (*av).tag };
    let bt = if bv.is_null() { TAG_NULL } else { (*bv).tag };
    let ap = if av.is_null() { 0u64 } else { (*av).payload };
    let bp = if bv.is_null() { 0u64 } else { (*bv).payload };

    // Dynamic `AnyVal`/union arithmetic must FAULT on a non-numeric operand instead of silently
    // coercing it to 0. The motivating case is a missing object key: `obj["absent"]` reads as
    // `Null` (TAG_NULL), and `obj["present"] + obj["absent"]` previously read the null payload
    // as `0`, so `5 + null` produced `5` and `5 * null` produced `0` — silent wrong results.
    // The static path already rejects `Int32 + Null`; this brings the dynamic-AnyVal path in line
    // (a clear runtime error, NOT JS-style NaN), mirroring array OOB faulting (spec §6.1 / §20.1).
    // (#5: dynamic AnyVal arithmetic with a missing key.)
    let tag_is_numeric =
        |t: u8| (t >= TAG_INT32 && t <= TAG_FLOAT64) || t == TAG_UINT64;
    if !tag_is_numeric(at) || !tag_is_numeric(bt) {
        let describe = |t: u8| match t {
            TAG_NULL => "Null",
            TAG_BOOL => "Bool",
            TAG_INT32 | TAG_INT64 | TAG_UINT64 => "Int",
            TAG_FLOAT32 | TAG_FLOAT64 => "Float",
            TAG_STR => "String",
            TAG_OBJECT => "Object",
            TAG_ARRAY => "Array",
            TAG_FUNCTION => "Function",
            _ => "non-numeric value",
        };
        let op_name = match op {
            0 => "+", 1 => "-", 2 => "*", 3 => "/", 4 => "%", _ => "arithmetic",
        };
        crate::fault::runtime_fault(&format!(
            "Runtime error: cannot apply operator '{}' to dynamic AnyVal operands of kind {} and {} \
             (a missing object key reads as Null — guard with `is`/`!= null` or `has` before arithmetic)",
            op_name, describe(at), describe(bt),
        ));
    }

    let a_is_float = at == TAG_FLOAT32 || at == TAG_FLOAT64;
    let b_is_float = bt == TAG_FLOAT32 || bt == TAG_FLOAT64;

    if a_is_float || b_is_float {
        let af = tagged_as_f64(at, ap);
        let bf = tagged_as_f64(bt, bp);
        let r = match op {
            0 => af + bf,
            1 => af - bf,
            2 => af * bf,
            3 => af / bf,
            4 => af % bf,
            _ => 0.0,
        };
        return lin_box_float64(r);
    }

    // Integer path. Read both payloads as i64 (a UInt64 read as i64 matches the
    // existing two's-complement wrap behaviour) and preserve the widest tag seen.
    let ai = ap as i64;
    let bi = bp as i64;
    // Integer division/modulo by zero must FAULT, exactly like the native (statically-typed) int
    // path (codegen's `emit_int_zero_check`). Routing dynamic-`AnyVal` arithmetic through this helper
    // (#5) must not silently turn `n / 0` into `0` — that would, e.g., swallow a worker-handler
    // div-by-zero that the boundary is supposed to surface as an Error (§24.6.5). Float div-by-zero
    // is left to IEEE (inf/NaN), matching the native float path which has no zero check.
    if (op == 3 || op == 4) && bi == 0 {
        let op_name = if op == 3 { "division" } else { "modulo" };
        crate::fault::runtime_fault(&format!("Runtime error: {} by zero", op_name));
    }
    let r = match op {
        0 => ai.wrapping_add(bi),
        1 => ai.wrapping_sub(bi),
        2 => ai.wrapping_mul(bi),
        3 => ai.wrapping_div(bi),
        4 => ai.wrapping_rem(bi),
        _ => 0,
    };
    if at == TAG_UINT64 || bt == TAG_UINT64 {
        lin_box_uint64(r as u64)
    } else if at == TAG_INT64 || bt == TAG_INT64 {
        lin_box_int64(r)
    } else {
        lin_box_int32(r as i32)
    }
}

/// Dynamic length dispatch: returns length of string, array, or object TaggedVal*.
/// Returns 0 for null/bool/numeric types (no meaningful length).
#[no_mangle]
pub unsafe extern "C" fn lin_length_dyn(p: *const u8) -> i32 {
    if p.is_null() {
        return 0;
    }
    let tv = p as *const TaggedVal;
    let tag = (*tv).tag;
    let payload = (*tv).payload as *mut u8;
    match tag {
        TAG_STR => crate::string::lin_string_length(payload as *const crate::string::LinString),
        TAG_ARRAY => {
            let n = crate::array::lin_array_length(payload as *const crate::array::LinArray);
            n as i32
        }
        TAG_MAP => {
            let n = crate::map::lin_map_length(payload as *const crate::map::LinMap);
            n as i32
        }
        TAG_SUMNODE => {
            let m = crate::map::dynamic_to_map(tv);
            let n = crate::map::lin_map_length(m as *const crate::map::LinMap);
            crate::map::lin_map_release(m);
            n as i32
        }
        // A packed record: its length is its field count (the named descriptor's first u32).
        TAG_RECORD => {
            if payload.is_null() {
                return 0;
            }
            let named_desc = *((payload.add(16)) as *const *const u8);
            if named_desc.is_null() {
                return 0;
            }
            u32::from_le_bytes([*named_desc, *named_desc.add(1), *named_desc.add(2), *named_desc.add(3)]) as i32
        }
        _ => 0,
    }
}

/// Free ONLY the TaggedVal box allocation, WITHOUT touching its inner heap payload.
///
/// Used by the owning var-cell/global model when a transient box (e.g. the result of boxing
/// a freshly-allocated array/object via Coerce on the way into a union cell) has had its
/// inner payload's ownership transferred elsewhere (the cell clones the box, retaining the
/// inner; the inner's original +1 is released separately via the raw value's scope-exit
/// release). Calling `lin_tagged_release` on such a box would double-free the inner, so we
/// reclaim only the 16-byte box shell here.
///
/// Null-safe, cached-box-safe (immutable static scalar boxes are never freed).
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_free_box(p: *mut u8) {
    if p.is_null() {
        return;
    }
    if is_cached_box(p) {
        return;
    }
    std::alloc::dealloc(p, std::alloc::Layout::new::<TaggedVal>());
}

/// Release the heap payload a box owns (one reference), leaving the 16-byte shell allocated for the
/// caller's own `lin_tagged_free_box`. Null-safe.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_release_payload(p: *const u8) {
    if p.is_null() {
        return;
    }
    release_tagged_payload_pub(&*(p as *const TaggedVal));
}

/// Free the `TaggedVal*` box shell of `p`, but ONLY if `p` is a DIFFERENT pointer than `other`.
/// Used by `for`/`while` to reclaim a per-iteration element box shell while avoiding a
/// double-free when the callback returned (an alias of) that very box: in that case the loop's
/// separate full release of the return box already reclaimed it, so freeing the shell again here
/// would double-free. Frees only the shell (never the inner payload); null/cached-box safe.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_free_box_if_distinct(p: *mut u8, other: *mut u8) {
    if p == other {
        return;
    }
    lin_tagged_free_box(p);
}

/// FULLY release a `TaggedVal*` box (inner heap payload + shell), but ONLY when `p` is a DISTINCT
/// pointer from `other`. The full-release counterpart of `lin_tagged_free_box_if_distinct`: used by
/// `for`/`while` to reclaim a per-iteration element box that `lin_array_get_tagged` returned as a
/// fresh +1 (with the inner heap payload RETAINED), while avoiding a double-free when the callback
/// returned (an alias of) that very box — in which case the loop's separate full release of the
/// return box already reclaimed it. Releasing only the shell here (the old behaviour) leaked the
/// retained inner heap value of every heap-bearing element (Object/String/Array) — the
/// String-packed-sealed `for` leak AND the pre-existing genuine `AnyVal[]`-of-objects `for` leak.
/// Null/cached-box safe (via `lin_tagged_release`).
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_release_if_distinct(p: *mut u8, other: *mut u8) {
    if p == other {
        return;
    }
    lin_tagged_release(p);
}

/// Release a TaggedVal*: release the pointed-to heap value (if pointer type), then free the box.
/// Safe to call with null (treated as null — no-op).
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_release(p: *mut u8) {
    if p.is_null() {
        return;
    }
    let tv = p as *mut TaggedVal;
    // Scalar tags (null/bool/int/float) have no heap payload; cached scalar boxes are immutable
    // statics. Only the uncached scalar box needs freeing; keep that a prologue-free leaf and move
    // everything that dispatches into releasers out of line.
    if (*tv).tag > TAG_FLOAT64 {
        return lin_tagged_release_slow(p);
    }
    if is_cached_box(p) {
        return;
    }
    std::alloc::dealloc(p, std::alloc::Layout::new::<TaggedVal>());
}

#[inline(never)]
unsafe fn lin_tagged_release_slow(p: *mut u8) {
    release_payload(p as *const TaggedVal);
    if is_cached_box(p) {
        return;
    }
    std::alloc::dealloc(p, std::alloc::Layout::new::<TaggedVal>());
}

/// A `TaggedVal` as the two words a function returns in registers (tag in the low byte of the first).
#[repr(C)]
pub struct TaggedWords {
    pub tag: u64,
    pub payload: u64,
}

/// `lin_tagged_drop_payload` for a value held in registers (see `lin_array_get_value`).
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_drop_value(tag: u64, payload: u64) {
    if tag as u8 > TAG_FLOAT64 {
        let tv = TaggedVal { tag: tag as u8, _pad: [0; 7], payload };
        release_payload(&tv);
    }
}

pub use lin_common::tags::OWNED_WORD;

/// `lin_tagged_drop_value` for a borrowing read: only a value marked [`OWNED_WORD`] is released.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_drop_borrowed(tag: u64, payload: u64) {
    if tag & OWNED_WORD != 0 {
        lin_tagged_drop_value(tag, payload);
    }
}

/// [`lin_tagged_drop_borrowed`] for words in storage (an unwind cleanup).
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_drop_borrowed_payload(p: *const u8) {
    let words = p as *const TaggedWords;
    lin_tagged_drop_borrowed((*words).tag, (*words).payload);
}

/// Release the payload of a box whose 16 bytes the caller owns as storage (a list element read into
/// the reader's stack).
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_drop_payload(p: *const u8) {
    let tv = p as *const TaggedVal;
    if !tv.is_null() && (*tv).tag > TAG_FLOAT64 {
        release_payload(tv);
    }
}

#[inline(always)]
unsafe fn release_payload(tv: *const TaggedVal) {
    let tag = (*tv).tag;
    let payload = (*tv).payload;
    match tag {
        TAG_STR => crate::string::lin_string_release(payload as *mut crate::string::LinString),
        TAG_ARRAY => crate::array::lin_array_release(payload as *mut crate::array::LinArray),
        TAG_MAP => crate::map::lin_map_release(payload as *mut crate::map::LinMap),
        // KEEP-PACKED sum node in a record-field slot: dispatch to the SumNode self-release (reads
        // its own size from the header), NOT lin_object_release (which would read the SumNode's
        // offset-4 size as a LinObject len → type-confusion). The matching retain bumps offset-0 RC.
        TAG_SUMNODE => crate::deep::release(crate::deep::Release::SumNode(payload as *mut u8)),
        // Stage 6a: TAG_RECORD wraps a sealed-struct by-pointer (same header shape as a SumNode).
        TAG_RECORD => crate::deep::release(crate::deep::Release::Record(payload as *mut u8)),
        // A boxed function OWNS its closure reference, like a boxed string/array: `lin_tagged_clone`
        // retains it, so the owning release must drop it (#422). An alias box (`lin_box_function`
        // over a borrowed closure) is freed shell-only with `lin_tagged_free_box`, never here.
        TAG_FUNCTION => crate::memory::lin_closure_release(payload as *mut u8),
        TAG_SHARED => crate::shared::lin_shared_release_box(payload as *const u8),
        TAG_PROMISE => crate::async_rt::lin_promise_release(payload as *const u8),
        TAG_HANDLE => crate::async_rt::handle_release(payload as *const u8),
        TAG_STREAM => crate::stream::lin_stream_release_box(payload as *const u8),
        // Opaque arbitrary-precision/decimal handles (std/bignum, std/decimal).
        TAG_BIGNUM => crate::bignum::lin_bignum_release_box(payload as *const u8),
        TAG_DECIMAL => crate::decimal::lin_decimal_release_box(payload as *const u8),
        TAG_TAR_ENTRY => crate::stream::lin_tar_entry_release_box(payload as *const u8),
        _ => {}
    }
}

/// Retain the heap-allocated payload of a TaggedVal (increment refcount). Used when copying a
/// TaggedVal into a map/array slot so the new owner has a reference. Moved from object.rs
/// in Cluster D: TAG_OBJECT arm dropped (no producers after Phase 3).
pub(crate) unsafe fn retain_tagged_payload(tv: &TaggedVal) {
    let payload = tv.payload;
    match tv.tag {
        TAG_STR => {
            crate::string::lin_string_inc_ref(payload as *mut crate::string::LinString);
        }
        TAG_ARRAY => {
            let a = payload as *mut crate::array::LinArray;
            if !a.is_null() { crate::string::rc_inc!(a as *mut u32); }
        }
        TAG_MAP => {
            let m = payload as *mut crate::map::LinMap;
            if !m.is_null() { crate::string::rc_inc!(m as *mut u32); }
        }
        TAG_SUMNODE => {
            let s = payload as *mut u32;
            if !s.is_null() { crate::string::rc_inc!(s); }
        }
        TAG_RECORD => {
            let s = payload as *mut u32;
            if !s.is_null() { crate::string::rc_inc!(s); }
        }
        TAG_FUNCTION => {
            let c = payload as *mut u32;
            if !c.is_null() {
                crate::memory::lin_rc_retain(c);
            }
        }
        TAG_SHARED => {
            crate::shared::lin_shared_retain_box(payload as *const u8);
        }
        TAG_PROMISE => {
            crate::async_rt::lin_promise_retain(payload as *const u8);
        }
        TAG_HANDLE => crate::async_rt::handle_retain(payload as *const u8),
        TAG_STREAM => {
            crate::stream::lin_stream_retain_box(payload as *const u8);
        }
        TAG_BIGNUM => {
            crate::bignum::lin_bignum_retain_box(payload as *const u8);
        }
        TAG_DECIMAL => {
            crate::decimal::lin_decimal_retain_box(payload as *const u8);
        }
        TAG_TAR_ENTRY => {
            crate::stream::lin_tar_entry_retain_box(payload as *const u8);
        }
        _ => {} // scalars (and retired TAG_OBJECT = 7): no heap payload to retain
    }
}

/// Public wrapper for retain_tagged_payload, used by array.rs and map.rs.
#[inline(always)]
pub unsafe fn retain_tagged_payload_pub(tv: &TaggedVal) {
    if !is_scalar_tag(tv.tag) {
        retain_tagged_payload_cold(tv);
    }
}

/// True for a tag that never owns a heap payload (null, bool, every int and float width, and the
/// retired `TAG_OBJECT`).
#[inline(always)]
pub(crate) fn is_scalar_tag(tag: u8) -> bool {
    const SCALARS: u32 = (1 << TAG_NULL) | (1 << TAG_BOOL) | (1 << TAG_INT32) | (1 << TAG_INT64)
        | (1 << TAG_FLOAT32) | (1 << TAG_FLOAT64) | (1 << TAG_OBJECT) | (1 << TAG_UINT8)
        | (1 << TAG_INT8) | (1 << TAG_UINT16) | (1 << TAG_INT16) | (1 << TAG_UINT64)
        | (1 << TAG_UINT32);
    tag < 32 && (SCALARS >> tag) & 1 != 0
}

/// Public wrapper for release_tagged_payload, used by map.rs (the typed-map container reuses the
/// exact object value RC discipline; see ADR-026).
#[inline(always)]
pub unsafe fn release_tagged_payload_pub(tv: &TaggedVal) {
    if !is_scalar_tag(tv.tag) {
        release_tagged_payload_cold(tv);
    }
}

#[inline(never)]
unsafe fn release_tagged_payload_cold(tv: &TaggedVal) {
    // release_tagged_payload is the body of lin_tagged_release (without the shell free).
    // For simplicity, box the value, release it (which frees the payload), then rebuild — but
    // this would double-free the shell. Instead: inline the payload-only release here.
    let payload = tv.payload;
    match tv.tag {
        TAG_STR => crate::string::lin_string_release(payload as *mut crate::string::LinString),
        TAG_ARRAY => crate::array::lin_array_release(payload as *mut crate::array::LinArray),
        TAG_MAP => crate::map::lin_map_release(payload as *mut crate::map::LinMap),
        TAG_SUMNODE => crate::deep::release(crate::deep::Release::SumNode(payload as *mut u8)),
        TAG_RECORD => crate::deep::release(crate::deep::Release::Record(payload as *mut u8)),
        TAG_FUNCTION => crate::memory::lin_closure_release(payload as *mut u8),
        TAG_SHARED => crate::shared::lin_shared_release_box(payload as *const u8),
        TAG_PROMISE => crate::async_rt::lin_promise_release(payload as *const u8),
        TAG_HANDLE => crate::async_rt::handle_release(payload as *const u8),
        TAG_STREAM => crate::stream::lin_stream_release_box(payload as *const u8),
        TAG_BIGNUM => crate::bignum::lin_bignum_release_box(payload as *const u8),
        TAG_DECIMAL => crate::decimal::lin_decimal_release_box(payload as *const u8),
        TAG_TAR_ENTRY => crate::stream::lin_tar_entry_release_box(payload as *const u8),
        _ => {} // scalars (and retired TAG_OBJECT = 7): no heap payload
    }
}

/// Retain the heap payload of a boxed TaggedVal* (tag-aware). Null-safe.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_retain(p: *const u8) {
    if p.is_null() {
        return;
    }
    retain_tagged_payload(&*(p as *const TaggedVal));
}

/// Copy the box `p` into `out` (16 bytes) and retain its payload: a value that stays valid while the
/// container `p` may point into is extended. Null stays null.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_pin(p: *const u8, out: *mut u8) -> *const u8 {
    if p.is_null() {
        return p;
    }
    std::ptr::copy_nonoverlapping(p, out, std::mem::size_of::<TaggedVal>());
    retain_tagged_payload(&*(out as *const TaggedVal));
    out
}

/// Clone a boxed TaggedVal*: allocate a FRESH TaggedVal box copying the tag+payload and retain
/// the inner heap payload (if any). Returns an independently-owned box.
/// Null-safe. Cached scalar boxes are returned as-is (immutable statics).
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_clone(p: *const u8) -> *mut u8 {
    if p.is_null() {
        return std::ptr::null_mut();
    }
    if is_cached_box_pub(p) {
        return p as *mut u8;
    }
    let src = &*(p as *const TaggedVal);
    // Scalar boxes (tag <= FLOAT64) need no retain: keep the common case free of the retain
    // dispatch (and its register spills); the heap-payload case is out of line.
    if src.tag > TAG_FLOAT64 {
        retain_tagged_payload_cold(src);
    }
    alloc_tagged(src.tag, src.payload)
}

#[inline(never)]
unsafe fn retain_tagged_payload_cold(src: &TaggedVal) {
    retain_tagged_payload(src);
}

// ── Cluster D: dispatch helpers moved from object.rs ─────────────────────────────────────────────
// TAG_OBJECT (= 7) has no producers after Phase 3; all arms below dispatch TAG_MAP/TAG_RECORD.

/// Return a `String[]` of the keys of a boxed object/map/record value.
/// Dispatches on the runtime tag: TAG_MAP → `lin_map_keys` (O(1)), TAG_RECORD → materialize to
/// LinMap then return its keys, else return an empty array.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_keys(tv: *const u8) -> *mut crate::array::LinArray {
    if tv.is_null() {
        return crate::array::lin_array_alloc(0);
    }
    let src = &*(tv as *const TaggedVal);
    match src.tag {
        TAG_MAP => {
            crate::map::lin_map_keys(src.payload as *const crate::map::LinMap)
        }
        TAG_RECORD => {
            let sealed = src.payload as *mut u8;
            if sealed.is_null() {
                return crate::array::lin_array_alloc(0);
            }
            let named_desc = *((sealed.add(16)) as *const *const u8);
            if named_desc.is_null() {
                return crate::array::lin_array_alloc(0);
            }
            let field_count = u32::from_le_bytes([
                *named_desc, *named_desc.add(1), *named_desc.add(2), *named_desc.add(3),
            ]) as u64;
            let arr = crate::array::lin_array_alloc(field_count);
            (*arr).len = field_count;
            let mut i = 0usize;
            crate::sealed::record_walk_fields(named_desc, |name_bytes, _offset, _nkind, _nested| {
                let ls = crate::string::lin_string_from_bytes(name_bytes.as_ptr(), name_bytes.len());
                let dst = (*arr).data.add(i) as *mut TaggedVal;
                (*dst).tag = TAG_STR;
                (*dst).payload = ls as u64;
                i += 1;
            });
            arr
        }
        TAG_SUMNODE => {
            let m = crate::map::dynamic_to_map(src as *const TaggedVal);
            let arr = crate::map::lin_map_keys(m as *const crate::map::LinMap);
            crate::map::lin_map_release(m);
            arr
        }
        _ => crate::array::lin_array_alloc(0),
    }
}

/// A fresh box shell holding `tag` and `payload`; the caller's reference to the payload (if any) moves
/// into the box.
#[no_mangle]
pub unsafe extern "C" fn lin_box_tagged(tag: u8, payload: u64) -> *mut u8 {
    alloc_tagged(tag, payload)
}

/// Check if a boxed value (TaggedVal*) has a given string key. Returns 0/1.
/// Dispatches: TAG_MAP → `lin_map_has`, TAG_RECORD → walk descriptor, else 0.
#[no_mangle]
pub unsafe extern "C" fn lin_value_has_field(tagged: *const u8, key: *const crate::string::LinString) -> u8 {
    if tagged.is_null() { return 0; }
    let tv = tagged as *const TaggedVal;
    match (*tv).tag {
        TAG_MAP => {
            let map = (*tv).payload as *const crate::map::LinMap;
            // An int-keyed map has no string fields (and string-hashing its slots would misread them).
            if map.is_null() || (*map).key_kind != crate::map::KEY_KIND_STRING { 0 } else { crate::map::lin_map_has(map, key) }
        }
        TAG_RECORD => {
            let sealed = (*tv).payload as *mut u8;
            if sealed.is_null() { return 0; }
            let named_desc = *((sealed.add(16)) as *const *const u8);
            if named_desc.is_null() { return 0; }
            if key.is_null() { return 0; }
            let key_bytes = std::slice::from_raw_parts((*key).data.as_ptr(), (*key).len as usize);
            crate::sealed::record_find_field(named_desc, key_bytes).is_some() as u8
        }
        TAG_SUMNODE => {
            let m = crate::map::dynamic_to_map(tv);
            let r = crate::map::lin_map_has(m as *const crate::map::LinMap, key);
            crate::map::lin_map_release(m);
            r
        }
        _ => 0,
    }
}

/// 1 iff the boxed object `tagged` has the string field `key` equal to the string `lit`. Allocation-free
/// for a sealed record's string field and a map; 0 for null, non-objects and absent or non-string fields.
#[no_mangle]
pub unsafe extern "C" fn lin_value_field_is_str(
    tagged: *const u8,
    key: *const crate::string::LinString,
    lit: *const crate::string::LinString,
) -> u8 {
    if tagged.is_null() || key.is_null() || lit.is_null() { return 0; }
    let lit_bytes = std::slice::from_raw_parts((*lit).data.as_ptr(), (*lit).len as usize);
    field_str_is(tagged, key, |text| text == lit_bytes) as u8
}

/// Whether `tagged` is an object holding a String at `key`.
#[no_mangle]
pub unsafe extern "C" fn lin_value_field_is_string(tagged: *const u8, key: *const crate::string::LinString) -> u8 {
    if tagged.is_null() || key.is_null() { return 0; }
    field_str_is(tagged, key, |_| true) as u8
}

unsafe fn field_str_is(tagged: *const u8, key: *const crate::string::LinString, accept: impl Fn(&[u8]) -> bool) -> bool {
    let owned_is_lit = |boxed: *mut u8| -> bool {
        if boxed.is_null() { return false; }
        let tv = boxed as *const TaggedVal;
        let hit = (*tv).tag == TAG_STR && {
            let s = (*tv).payload as *const crate::string::LinString;
            !s.is_null() && accept(std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize))
        };
        lin_tagged_release(boxed);
        hit
    };
    let tv = tagged as *const TaggedVal;
    match (*tv).tag {
        TAG_MAP => {
            let map = (*tv).payload as *const crate::map::LinMap;
            let Some(v) = crate::map::map_value(map, key).filter(|v| v.tag == TAG_STR) else { return false };
            let s = v.payload as *const crate::string::LinString;
            !s.is_null() && accept(std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize))
        }
        TAG_RECORD => {
            let sealed = (*tv).payload as *const u8;
            if sealed.is_null() { return false; }
            let named_desc = *((sealed.add(16)) as *const *const u8);
            let key_bytes = std::slice::from_raw_parts((*key).data.as_ptr(), (*key).len as usize);
            match crate::sealed::record_find_field(named_desc, key_bytes) {
                Some((offset, nkind, _)) if nkind == lin_common::tags::NKIND_STRING => {
                    let s = *(sealed.add(offset as usize) as *const *const crate::string::LinString);
                    !s.is_null() && accept(std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize))
                }
                Some(_) => owned_is_lit(crate::sealed::record_get_field_bytes(sealed, key_bytes)),
                None => false,
            }
        }
        TAG_SUMNODE => owned_is_lit(crate::sumnode::lin_sumnode_get_field((*tv).payload as *mut u8, key)),
        _ => false,
    }
}

/// Check if a boxed value (TaggedVal*) is an array of length `n` (exact) or `>= n` when
/// `at_least != 0`. Returns 0 for null/non-array values. Branchless helper for the IR
/// array-pattern lowering.
#[no_mangle]
pub unsafe extern "C" fn lin_value_array_len_check(tagged: *const u8, n: u64, at_least: u8) -> u8 {
    if tagged.is_null() { return 0; }
    let tv = &*(tagged as *const TaggedVal);
    if tv.tag != TAG_ARRAY { return 0; }
    let arr = tv.payload as *const crate::array::LinArray;
    if arr.is_null() { return 0; }
    let len = (*arr).len as u64;
    let ok = if at_least != 0 { len >= n } else { len == n };
    ok as u8
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn small_ints_are_cached_and_roundtrip() {
        unsafe {
            for v in [SMALL_INT_MIN as i32, -1, 0, 1, 42, (SMALL_INT_MAX - 1) as i32] {
                let p = lin_box_int32(v);
                assert_eq!(lin_get_tag(p), TAG_INT32);
                assert_eq!(lin_unbox_int32(p), v);
                assert!(is_cached_box(p), "in-range int {v} should be cached");
                assert_eq!(p, lin_box_int32(v), "same value should return same cached pointer");
                lin_tagged_release(p);
                // After release, boxing the same value again must still work.
                let p2 = lin_box_int32(v);
                assert_eq!(lin_unbox_int32(p2), v, "int {v} must still unbox correctly after release");
                lin_tagged_release(p2);
            }
        }
    }

    #[test]
    fn out_of_range_ints_allocate_fresh() {
        unsafe {
            let v = SMALL_INT_MAX as i32; // one past the cache
            let p = lin_box_int32(v);
            assert_eq!(lin_unbox_int32(p), v);
            assert!(!is_cached_box(p), "out-of-range int should be heap-allocated");
            lin_tagged_release(p); // frees the heap box
        }
    }

    // Regression: the combinator element-reclaim leak (PERFORMANCE.md § Representation is determined by the type). `for`/`while`/
    // `reduce` over a heap-bearing tagged array read each element via `lin_array_get_tagged`, which
    // returns a fresh box WITH its inner heap payload RETAINED (+1). The old reclaim freed only the
    // box SHELL (`lin_tagged_free_box_if_distinct`), leaking the retained inner of every heap element
    // — the String-packed-sealed `for` leak AND the pre-existing genuine `AnyVal[]`-of-objects leak.
    // `lin_tagged_release_if_distinct` is the full-release fix: it releases inner + shell, but only
    // when the box is DISTINCT from the loop's discarded callback-return box (else that box's own
    // release already reclaimed it — guarding the double-free).
    #[test]
    fn release_if_distinct_reclaims_inner_when_distinct() {
        unsafe {
            // A heap String with rc bumped to 2 so we can observe the inner decrement without freeing.
            let s = crate::string::lin_string_from_bytes(b"hello".as_ptr(), 5);
            assert_eq!((*s).refcount, 1);
            crate::memory::lin_rc_retain(s as *mut u32); // rc = 2
            assert_eq!((*s).refcount, 2);
            // Box it TAG_STR (the box does not retain — it owns the existing +1).
            let elem = lin_box_str(s as *mut u8);
            // Some OTHER distinct pointer standing in for the callback-return box.
            let other = lin_box_float64(3.14);
            assert_ne!(elem, other);
            // Full release of the DISTINCT element box: frees the shell AND releases the inner String
            // (rc 2 → 1). A shell-only free would have left rc at 2 (the leak).
            lin_tagged_release_if_distinct(elem, other);
            assert_eq!((*s).refcount, 1, "inner String must be released (was the shell-only leak)");
            // Clean up the standins.
            lin_tagged_release(other);
            crate::string::lin_string_release(s); // rc 1 → 0, frees
        }
    }

    #[test]
    fn release_if_distinct_is_noop_when_aliased() {
        unsafe {
            // When the element box ALIASES the (already-released) return box, releasing it again would
            // double-free. The guard makes it a no-op.
            let s = crate::string::lin_string_from_bytes(b"world".as_ptr(), 5);
            let elem = lin_box_str(s as *mut u8);
            // p == other → no-op: neither the shell nor the inner are touched.
            lin_tagged_release_if_distinct(elem, elem);
            assert_eq!((*s).refcount, 1, "aliased release must be a no-op (no double-free)");
            // Now reclaim for real.
            lin_tagged_release(elem); // releases inner (rc 1 → 0) + shell
        }
    }

    #[test]
    fn release_if_distinct_scalar_box_degrades_to_shell_free() {
        unsafe {
            // A flat-scalar element box has no heap inner, so a full release just frees the shell.
            // Use out-of-range ints that heap-allocate.
            let elem = lin_box_int64(SMALL_INT_MAX);
            let other = lin_box_int64(SMALL_INT_MAX + 1);
            assert!(!is_cached_box(elem) && !is_cached_box(other));
            lin_tagged_release_if_distinct(elem, other); // frees elem's shell (no inner)
            lin_tagged_release(other);
        }
    }

    #[test]
    fn bools_are_cached() {
        unsafe {
            let t = lin_box_bool(1);
            let f = lin_box_bool(0);
            assert!(is_cached_box(t) && is_cached_box(f));
            assert_ne!(t, f);
            assert_eq!(lin_get_tag(t), TAG_BOOL);
            assert_eq!(t, lin_box_bool(7)); // any non-zero → the `true` cache entry
            lin_tagged_release(t);
            lin_tagged_release(f);
        }
    }

    #[test]
    fn int64_cache_uses_int64_tag() {
        unsafe {
            let p = lin_box_int64(5);
            assert_eq!(lin_get_tag(p), TAG_INT64);
            assert_eq!(lin_unbox_int64(p), 5);
            assert!(is_cached_box(p));
            lin_tagged_release(p);
        }
    }

    #[test]
    fn uint64_box_tag_and_roundtrip() {
        unsafe {
            for v in [0u64, 1, 42, i64::MAX as u64, (i64::MAX as u64) + 1, u64::MAX] {
                let p = lin_box_uint64(v);
                assert_eq!(lin_get_tag(p), TAG_UINT64, "uint64 box must carry TAG_UINT64");
                assert_eq!(lin_unbox_uint64(p), v, "uint64 unbox round-trip");
                // Never cached — always heap-allocated; release frees it (no double-free panic).
                assert!(!is_cached_box(p));
                lin_tagged_release(p);
            }
        }
    }

    #[test]
    fn uint64_max_displays_unsigned() {
        unsafe {
            let p = lin_box_uint64(u64::MAX) as *const crate::tagged::TaggedVal;
            let s = crate::string::lin_tagged_to_string(p);
            assert_eq!((*s).as_str(), "18446744073709551615");
            crate::string::lin_string_release(s);
            // Release the box.
            lin_tagged_release(lin_box_uint64(u64::MAX));
        }
    }

    #[test]
    fn uint64_eq_and_cmp_high_bit() {
        unsafe {
            // u64 >= 2^63 must compare as a large positive number, not negative.
            let big = lin_box_uint64(u64::MAX);
            let small = lin_box_uint64(1);
            assert_eq!(lin_tagged_eq(big, big), 1);
            assert_eq!(lin_tagged_eq(big, small), 0);
            assert_eq!(lin_tagged_cmp(big, small), 1, "u64::MAX > 1");
            assert_eq!(lin_tagged_cmp(small, big), -1, "1 < u64::MAX");
            // Cross-type: a UInt64 small value equals an Int32 of the same value.
            let i = lin_box_int32(1);
            assert_eq!(lin_tagged_eq(small, i), 1, "UInt64(1) == Int32(1)");
            lin_tagged_release(big);
            lin_tagged_release(small);
        }
    }

    /// A flat Int32 array boxed as a TAG_ARRAY TaggedVal (the shape a typed `Int32[]` key has).
    unsafe fn flat_i32(vals: &[i32]) -> *mut u8 {
        let arr = crate::array::lin_flat_array_alloc_i32(4);
        for v in vals {
            crate::array::lin_flat_array_push_i32(arr, *v);
        }
        lin_box_array(arr as *mut u8)
    }

    /// A tagged (0xFF) array of the given boxed values; takes ownership of each box's payload.
    unsafe fn tagged_arr(elems: &[*mut u8]) -> *mut u8 {
        let arr = crate::array::lin_array_alloc(4);
        for e in elems {
            let tv = *(*e as *const TaggedVal);
            crate::array::lin_array_push(arr, &tv.payload as *const u64 as *const u8, tv.tag);
        }
        lin_box_array(arr as *mut u8)
    }

    #[test]
    fn sort_cmp_orders_booleans_false_first() {
        unsafe {
            let (f, t) = (lin_box_bool(0), lin_box_bool(1));
            assert_eq!(lin_tagged_sort_cmp(f, t), -1);
            assert_eq!(lin_tagged_sort_cmp(t, f), 1);
            assert_eq!(lin_tagged_sort_cmp(t, t), 0);
            assert_eq!(lin_tagged_sort_cmp(f, f), 0);
            // The operator comparison is unchanged: it still sees two booleans as equal.
            assert_eq!(lin_tagged_cmp(f, t), 0);
        }
    }

    #[test]
    fn sort_cmp_numbers_and_strings_match_operator_cmp() {
        unsafe {
            let vals = [
                lin_box_int32(-3), lin_box_int32(7), lin_box_int64(1 << 40), lin_box_float64(2.5),
                lin_box_float32(-0.5), lin_box_uint64(1 << 63),
            ];
            for a in vals {
                for b in vals {
                    assert_eq!(lin_tagged_sort_cmp(a, b), lin_tagged_cmp(a, b));
                }
            }
            let s1 = lin_box_str(crate::string::lin_string_from_bytes(b"Z".as_ptr(), 1) as *mut u8);
            let s2 = lin_box_str(crate::string::lin_string_from_bytes(b"a".as_ptr(), 1) as *mut u8);
            assert_eq!(lin_tagged_sort_cmp(s1, s2), -1, "byte order: Z < a");
            assert_eq!(lin_tagged_sort_cmp(s2, s1), 1);
            assert_eq!(lin_tagged_sort_cmp(s1, s1), 0);
        }
    }

    #[test]
    fn sort_cmp_mixed_numbers_are_exact_beyond_2_pow_53() {
        unsafe {
            let p53 = 1i64 << 53;
            let f = lin_box_float64(p53 as f64);
            let i_eq = lin_box_int64(p53);
            let i_next = lin_box_int64(p53 + 1);
            let u_next = lin_box_uint64(p53 as u64 + 1);
            // The lossy f64 widening in lin_tagged_cmp sees 2^53 + 1 == 2^53.
            assert_eq!(lin_tagged_cmp(i_next, f), 0);
            assert_eq!(lin_tagged_sort_cmp(i_next, f), 1, "2^53 + 1 > 2^53 (float)");
            assert_eq!(lin_tagged_sort_cmp(f, i_next), -1);
            assert_eq!(lin_tagged_sort_cmp(u_next, f), 1);
            assert_eq!(lin_tagged_sort_cmp(i_eq, f), 0);
            // Fractions and large magnitudes against integers.
            let half = lin_box_float64(2.5);
            assert_eq!(lin_tagged_sort_cmp(lin_box_int32(2), half), -1);
            assert_eq!(lin_tagged_sort_cmp(lin_box_int32(3), half), 1);
            let neg_half = lin_box_float64(-2.5);
            assert_eq!(lin_tagged_sort_cmp(lin_box_int32(-2), neg_half), 1);
            assert_eq!(lin_tagged_sort_cmp(lin_box_int32(-3), neg_half), -1);
            let huge = lin_box_float64(1e300);
            assert_eq!(lin_tagged_sort_cmp(lin_box_uint64(u64::MAX), huge), -1);
            assert_eq!(lin_tagged_sort_cmp(lin_box_int64(i64::MIN), lin_box_float64(f64::NEG_INFINITY)), 1);
            // UInt64 above i64::MAX vs Int64: exact.
            assert_eq!(lin_tagged_sort_cmp(lin_box_uint64(u64::MAX), lin_box_int64(i64::MAX)), 1);
            for p in [f, i_eq, i_next, u_next, half, neg_half, huge] {
                lin_tagged_release(p);
            }
        }
    }

    #[test]
    fn sort_cmp_nan_sorts_after_every_number() {
        unsafe {
            let nan = lin_box_float64(f64::NAN);
            let nan32 = lin_box_float32(f32::NAN);
            let inf = lin_box_float64(f64::INFINITY);
            let big = lin_box_uint64(u64::MAX);
            let s = lin_box_str(crate::string::lin_string_from_bytes(b"".as_ptr(), 0) as *mut u8);
            for n in [inf, big, lin_box_int32(0), lin_box_float32(1.0)] {
                assert_eq!(lin_tagged_sort_cmp(n, nan), -1);
                assert_eq!(lin_tagged_sort_cmp(nan, n), 1);
            }
            assert_eq!(lin_tagged_sort_cmp(nan, nan32), 0, "NaNs are equal");
            assert_eq!(lin_tagged_sort_cmp(nan, s), -1, "NaN is still a number: before strings");
            for p in [nan, nan32, inf, big, s] {
                lin_tagged_release(p);
            }
        }
    }

    #[test]
    fn sort_cmp_arrays_are_lexicographic_with_prefix_first() {
        unsafe {
            let empty = flat_i32(&[]);
            let one = flat_i32(&[1]);
            let one_zero = flat_i32(&[1, 0]);
            let two = flat_i32(&[2]);
            let ordered = [empty, one, one_zero, two];
            for (i, a) in ordered.iter().enumerate() {
                for (j, b) in ordered.iter().enumerate() {
                    assert_eq!(lin_tagged_sort_cmp(*a, *b), (i.cmp(&j)) as i32, "{} vs {}", i, j);
                }
            }
            // Flat and tagged representations of the same values compare equal; mixed numerics by value.
            let tagged_one_zero = tagged_arr(&[lin_box_int64(1), lin_box_float64(0.0)]);
            assert_eq!(lin_tagged_sort_cmp(one_zero, tagged_one_zero), 0);
            // Nested arrays recurse: [[1], true] < [[1, 0], false].
            let nested_a = tagged_arr(&[flat_i32(&[1]), lin_box_bool(1)]);
            let nested_b = tagged_arr(&[flat_i32(&[1, 0]), lin_box_bool(0)]);
            assert_eq!(lin_tagged_sort_cmp(nested_a, nested_b), -1);
            assert_eq!(lin_tagged_sort_cmp(nested_b, nested_a), 1);
            // Tuple keys: ["b", "a"] > ["a", "z"].
            let s = |x: &[u8]| lin_box_str(crate::string::lin_string_from_bytes(x.as_ptr(), x.len()) as *mut u8);
            let ba = tagged_arr(&[s(b"b"), s(b"a")]);
            let az = tagged_arr(&[s(b"a"), s(b"z")]);
            assert_eq!(lin_tagged_sort_cmp(ba, az), 1);
            for p in [empty, one, one_zero, two, tagged_one_zero, nested_a, nested_b, ba, az] {
                lin_tagged_release(p);
            }
        }
    }

    #[test]
    fn sort_cmp_orders_kinds_by_rank_and_objects_equal() {
        unsafe {
            let null = lin_box_null();
            let b = lin_box_bool(1);
            let n = lin_box_int32(-100);
            let big = lin_box_uint64(u64::MAX);
            let s = lin_box_str(crate::string::lin_string_from_bytes(b"".as_ptr(), 0) as *mut u8);
            let arr = flat_i32(&[]);
            let m1 = alloc_tagged(TAG_MAP, crate::map::lin_map_alloc(4, crate::map::KEY_KIND_STRING) as u64);
            let m2 = alloc_tagged(TAG_MAP, crate::map::lin_map_alloc(4, crate::map::KEY_KIND_STRING) as u64);
            let ordered = [null, b, n, s, arr, m1];
            for (i, x) in ordered.iter().enumerate() {
                for (j, y) in ordered.iter().enumerate() {
                    assert_eq!(lin_tagged_sort_cmp(*x, *y), i.cmp(&j) as i32, "rank {} vs {}", i, j);
                }
            }
            // UInt64 ranks with the other numbers (lin_tagged_cmp orders it after strings by tag).
            assert_eq!(lin_tagged_sort_cmp(big, s), -1);
            assert_eq!(lin_tagged_sort_cmp(n, big), -1);
            // Null pointers read as Null.
            assert_eq!(lin_tagged_sort_cmp(std::ptr::null(), null), 0);
            assert_eq!(lin_tagged_sort_cmp(m1, m2), 0, "objects compare equal");
            for p in [big, s, arr, m1, m2] {
                lin_tagged_release(p);
            }
        }
    }
}

/// What a fault calls a value of tag `tag`.
fn kind_name(tag: u8) -> &'static str {
    match tag {
        TAG_NULL => "Null",
        TAG_BOOL => "a Boolean",
        TAG_STR => "a String",
        TAG_FUNCTION => "a Function",
        TAG_INT8 | TAG_INT16 | TAG_INT32 | TAG_INT64 | TAG_UINT8 | TAG_UINT16 | TAG_UINT32 | TAG_UINT64 | TAG_FLOAT32
        | TAG_FLOAT64 => "a number",
        _ => "a value without fields",
    }
}

/// `tv[idx] = value` for an `AnyVal` that is not a list: the write `lin_union_get_int` reads back.
/// Consumes the box `value`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_union_set_int(tv: *const u8, idx: i64, value: *mut u8) {
    struct Consume(*mut u8);
    impl Drop for Consume {
        fn drop(&mut self) {
            unsafe { lin_tagged_release(self.0) }
        }
    }
    let value = Consume(value);
    let (tag, payload) = if tv.is_null() {
        (TAG_NULL, 0)
    } else {
        let tv = &*(tv as *const TaggedVal);
        (tv.tag, tv.payload)
    };
    let tagged = value.0 as *const TaggedVal;
    match tag {
        TAG_MAP if payload != 0 => {
            let map = payload as *mut crate::map::LinMap;
            if (*map).read_only & crate::map::MAP_READ_ONLY != 0 {
                crate::view::fault_read_only_map(map);
            }
            if crate::shape::record_store_int(map, idx, tagged) {
                return;
            }
            if (*map).key_kind == crate::map::KEY_KIND_STRING {
                let s = idx.to_string();
                crate::map::lin_map_set_bytes(map, s.as_ptr(), s.len() as u32, tagged);
            } else {
                if (*map).key_unsigned() && idx < 0 {
                    crate::fault::runtime_fault(&format!(
                        "Runtime error: cannot write key {idx} into a map with unsigned keys"
                    ));
                }
                crate::map::lin_map_set_int(map, idx, tagged);
            }
        }
        TAG_RECORD | TAG_SUMNODE if payload != 0 => {
            let s = idx.to_string();
            struct Key(*mut crate::string::LinString);
            impl Drop for Key {
                fn drop(&mut self) {
                    unsafe { crate::string::lin_string_release(self.0) }
                }
            }
            let key = Key(crate::string::lin_string_from_bytes(s.as_ptr(), s.len()));
            if tag == TAG_RECORD {
                crate::sealed::lin_record_set_field(payload as *mut u8, key.0, value.0);
            } else {
                crate::sumnode::lin_sumnode_set_field(payload as *mut u8, key.0, value.0);
            }
        }
        _ => crate::fault::runtime_fault(&format!(
            "Runtime error: cannot write index {idx} into {}",
            kind_name(tag)
        )),
    }
}

/// Fault a write through a key that is neither a whole number nor a String.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_union_set_bad_key(key: *const u8) {
    let tag = if key.is_null() { TAG_NULL } else { (*(key as *const TaggedVal)).tag };
    let kind = if matches!(tag, TAG_FLOAT32 | TAG_FLOAT64) { "a fractional number" } else { kind_name(tag) };
    crate::fault::runtime_fault(&format!("Runtime error: cannot write with {kind} as the key"))
}

/// Integer index `v[i]` on a dynamically-typed (`AnyVal`/union) boxed value `tv`, dispatching on the
/// RUNTIME tag (spec §7.1). Returns an OWNED +1 `TaggedVal*` (null = `Null`); `tv` is borrowed.
///   - TAG_ARRAY  → the element (negative / out-of-range index is a runtime error, as for typed arrays).
///   - TAG_MAP    → integer-keyed map: lookup by `i`; string-keyed map: lookup of the decimal string
///                  key (`j[1]` reads key `"1"`); a missing key is `Null`.
///   - TAG_RECORD → field named by the decimal string of `i`, or `Null`.
///   - anything else (null, scalars, strings, …) → `Null`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_union_get_int(tv: *const u8, idx: i64) -> *mut u8 {
    if tv.is_null() {
        return std::ptr::null_mut();
    }
    let tag = (*(tv as *const TaggedVal)).tag;
    let payload = (*(tv as *const TaggedVal)).payload;
    match tag {
        TAG_ARRAY => {
            // Array indexing is positive-only (spec §7.1): a negative index is out of bounds, not a
            // wrap-around (`lin_array_get_tagged` itself wraps negatives for `at`-style callers).
            if idx < 0 {
                let len = (*(payload as *const crate::array::LinArray)).len;
                crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
            }
            crate::array::lin_array_get_tagged(payload as *const crate::array::LinArray, idx) as *mut u8
        }
        TAG_MAP => {
            let map = payload as *const crate::map::LinMap;
            if map.is_null() {
                return std::ptr::null_mut();
            }
            let borrowed = if (*map).key_kind == crate::map::KEY_KIND_STRING {
                let s = idx.to_string();
                crate::map::map_value_bytes(map, s.as_ptr(), s.len() as u32)
            } else {
                crate::map::map_value_int(map, idx)
            };
            lin_tagged_clone(borrowed.as_ref().map_or(std::ptr::null(), |v| v as *const TaggedVal as *const u8))
        }
        TAG_RECORD => {
            let sealed = payload as *const u8;
            if sealed.is_null() {
                return std::ptr::null_mut();
            }
            let s = idx.to_string();
            let key = crate::string::lin_string_from_bytes(s.as_ptr(), s.len());
            let r = crate::sealed::lin_record_get_field(sealed, key);
            crate::string::lin_string_release(key);
            r
        }
        TAG_SUMNODE => {
            let s = idx.to_string();
            let key = crate::string::lin_string_from_bytes(s.as_ptr(), s.len());
            let r = crate::sumnode::lin_sumnode_get_field(payload as *mut u8, key);
            crate::string::lin_string_release(key);
            r
        }
        _ => std::ptr::null_mut(),
    }
}

/// Cheap structural test for `is <MapAlias>` on a string-keyed `{ String: T }` (#143): `1` iff the
/// boxed value is an object-shaped value (a string-keyed `LinMap`, a sealed record, or a keep-packed
/// sum node) that is NOT the decode `Error` shape (`"type": "error"` + `"message"`, the same
/// discriminant `is Error` uses). Values are NOT validated against `T`. Borrows `tagged`.
#[no_mangle]
pub unsafe extern "C" fn lin_is_string_map(tagged: *const u8) -> u8 {
    string_map_shape(tagged, true) as u8
}

/// Shape test shared by `lin_is_string_map` and the `fromJson` map validator: object-shaped with
/// string keys. `exclude_error` additionally rejects the decode `Error` object; `fromJson` passes
/// `false` so a legitimate JSON object of that shape still decodes.
pub(crate) unsafe fn string_map_shape(tagged: *const u8, exclude_error: bool) -> bool {
    if tagged.is_null() {
        return false;
    }
    let tv = tagged as *const TaggedVal;
    match (*tv).tag {
        TAG_MAP => {
            let map = (*tv).payload as *const crate::map::LinMap;
            if map.is_null() {
                return true;
            }
            if (*map).len != 0 && (*map).key_kind != crate::map::KEY_KIND_STRING {
                return false;
            }
            if !exclude_error {
                return true;
            }
            let t = crate::map::map_value_bytes(map, b"type".as_ptr(), 4).filter(|t| t.tag == TAG_STR);
            let Some(t) = t else {
                return true;
            };
            let s = &*(t.payload as *const crate::string::LinString);
            let m = crate::map::map_value_bytes(map, b"message".as_ptr(), 7);
            !(s.as_str() == "error" && m.is_some())
        }
        TAG_RECORD => {
            if !exclude_error {
                return true;
            }
            let sealed = (*tv).payload as *const u8;
            if sealed.is_null() {
                return true;
            }
            let kt = crate::string::StackStr::new(b"type");
            let t = crate::sealed::lin_record_get_field(sealed, kt.as_ptr());
            if t.is_null() {
                return true;
            }
            let ttv = &*(t as *const TaggedVal);
            let is_err_type = ttv.tag == TAG_STR
                && (*(ttv.payload as *const crate::string::LinString)).as_str() == "error";
            lin_tagged_release(t);
            if !is_err_type {
                return true;
            }
            let km = crate::string::StackStr::new(b"message");
            let m = crate::sealed::lin_record_get_field(sealed, km.as_ptr());
            let has_msg = !m.is_null();
            if has_msg {
                lin_tagged_release(m);
            }
            !has_msg
        }
        TAG_SUMNODE => true,
        _ => false,
    }
}

#[cfg(test)]
mod int_range_tests {
    use super::*;

    /// Integer-range rule independent of `lin_tagged_int_fits`: the box's value as i128 against the
    /// kind's bounds. The generated inline check (always-fits tag mask + TAG_INT32/INT64 bounds compare)
    /// must agree with this for every tag the compiler can produce, and so must the slow-path function.
    fn bounds(kind: u32) -> (i128, i128) {
        match kind {
            0 => (i8::MIN as i128, i8::MAX as i128),
            1 => (i16::MIN as i128, i16::MAX as i128),
            2 => (i32::MIN as i128, i32::MAX as i128),
            3 => (i64::MIN as i128, i64::MAX as i128),
            4 => (0, u8::MAX as i128),
            5 => (0, u16::MAX as i128),
            6 => (0, u32::MAX as i128),
            _ => (0, u64::MAX as i128),
        }
    }

    #[test]
    fn fits_agrees_with_the_value_for_every_scalar_boxer_and_kind() {
        let samples: [i128; 15] = [
            0, 1, -1, 127, 128, -128, -129, 255, 256, 32767, 65536, 2147483647, 2147483648, -2147483649, 4294967296,
        ];
        unsafe {
            for kind in 0..8u32 {
                let (lo, hi) = bounds(kind);
                for &v in &samples {
                    // The boxers the compiler uses: Int8/16/32 -> TAG_INT32 (sign-extended),
                    // UInt8/16/32 and Int64 -> TAG_INT64, UInt64 -> TAG_UINT64.
                    if v >= i32::MIN as i128 && v <= i32::MAX as i128 {
                        let p = lin_box_int32(v as i32);
                        assert_eq!(lin_tagged_int_fits(p, kind) != 0, v >= lo && v <= hi, "int32 {v} kind {kind}");
                    }
                    if v >= i64::MIN as i128 && v <= i64::MAX as i128 {
                        let p = lin_box_int64(v as i64);
                        assert_eq!(lin_tagged_int_fits(p, kind) != 0, v >= lo && v <= hi, "int64 {v} kind {kind}");
                    }
                    if v >= 0 {
                        let p = lin_box_uint64(v as u64);
                        assert_eq!(lin_tagged_int_fits(p, kind) != 0, v >= lo && v <= hi, "uint64 {v} kind {kind}");
                    }
                }
                // A UInt64 above i64::MAX fits only UInt64.
                let big = lin_box_uint64(u64::MAX);
                assert_eq!(lin_tagged_int_fits(big, kind) != 0, kind == 7, "u64::MAX kind {kind}");
            }
            // A null pointer never fits.
            assert_eq!(lin_tagged_int_fits(std::ptr::null(), 2), 0);
        }
    }

    #[test]
    fn narrow_tags_are_read_at_their_own_width() {
        // Flat-array element tags (no scalar boxer produces them): the value is the payload truncated
        // to the tag's width, sign-extended for the signed tags.
        unsafe {
            let i8_m1 = alloc_tagged(TAG_INT8, 0xFF);
            assert_eq!(lin_tagged_int_fits(i8_m1, 0), 1);
            assert_eq!(lin_tagged_int_fits(i8_m1, 4), 0, "Int8 -1 does not fit UInt8");
            let u32_big = alloc_tagged(TAG_UINT32, 70000);
            assert_eq!(lin_tagged_int_fits(u32_big, 1), 0, "UInt32 70000 does not fit Int16");
            assert_eq!(lin_tagged_int_fits(u32_big, 6), 1);
            assert_eq!(lin_tagged_int_fits(u32_big, 2), 1);
        }
    }

    #[test]
    fn int_is_handles_negative_literals_and_uint64() {
        unsafe {
            assert_eq!(lin_tagged_int_is(lin_box_int32(-5), -5), 1);
            assert_eq!(lin_tagged_int_is(lin_box_int32(-5), 5), 0);
            assert_eq!(lin_tagged_int_is(lin_box_int64(-5_000_000_000), -5_000_000_000), 1);
            assert_eq!(lin_tagged_int_is(lin_box_int64(i64::MIN), i64::MIN), 1);
            assert_eq!(lin_tagged_int_is(lin_box_uint64(5), 5), 1);
            // u64::MAX is not -1: no wraparound.
            assert_eq!(lin_tagged_int_is(lin_box_uint64(u64::MAX), -1), 0);
            assert_eq!(lin_tagged_int_is(lin_box_uint64(1u64 << 63), i64::MIN), 0);
            assert_eq!(lin_tagged_int_is(std::ptr::null(), 0), 0);
        }
    }
}

#[cfg(test)]
mod sort_order_tests {
    use super::*;

    unsafe fn tagged_arr(elems: &[*mut u8]) -> *mut u8 {
        let arr = crate::array::lin_array_alloc(4);
        for e in elems {
            let tv = *(*e as *const TaggedVal);
            crate::array::lin_array_push(arr, &tv.payload as *const u64 as *const u8, tv.tag);
        }
        lin_box_array(arr as *mut u8)
    }

    #[test]
    fn sort_cmp_is_a_total_order_over_mixed_keys() {
        unsafe {
            let long_str = |t: &str| {
                let p = crate::string::lin_string_from_bytes(t.as_ptr(), t.len());
                alloc_tagged(TAG_STR, p as u64)
            };
            let keys: Vec<*mut u8> = vec![
                alloc_tagged(TAG_NULL, 0),
                lin_box_bool(0),
                lin_box_bool(1),
                lin_box_int32(-3),
                lin_box_int32(7),
                lin_box_int64(7),
                lin_box_int64(i64::MAX),
                lin_box_uint64(u64::MAX),
                lin_box_float64(f64::NAN),
                lin_box_float64(-0.0),
                lin_box_float64(0.0),
                lin_box_float64(7.0),
                lin_box_float64(9007199254740992.0),
                lin_box_float64(f64::INFINITY),
                crate::bignum::lin_bignum_from_int64(5),
                crate::bignum::lin_bignum_from_int64(-5),
                long_str("a"),
                long_str("b"),
                long_str(""),
            ];
            let cmp = |a: *mut u8, b: *mut u8| lin_tagged_sort_cmp(a, b).signum();
            for &a in &keys {
                assert_eq!(cmp(a, a), 0, "reflexive");
                for &b in &keys {
                    assert_eq!(cmp(a, b), -cmp(b, a), "antisymmetric");
                    for &c in &keys {
                        if cmp(a, b) <= 0 && cmp(b, c) <= 0 {
                            assert!(cmp(a, c) <= 0, "transitive");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn sort_perm_flat_numeric_keys_are_stable_and_in_place() {
        use crate::array::*;
        unsafe fn perm(keys: *mut LinArray) -> Vec<i32> {
            let out = lin_sort_perm(keys);
            assert_eq!((*out).elem_tag, TAG_INT32);
            let v = (0..(*out).len as usize).map(|i| *((*out).data as *const i32).add(i)).collect();
            lin_array_release(out);
            lin_array_release(keys);
            v
        }
        unsafe {
            let a = lin_flat_array_alloc_i32(0);
            assert_eq!(perm(a), Vec::<i32>::new());

            let a = lin_flat_array_alloc_i32(4);
            for k in [3, -1, 3, -7, 0, 3] {
                lin_flat_array_push_i32(a, k);
            }
            assert_eq!(perm(a), vec![3, 1, 4, 0, 2, 5]);

            let a = lin_flat_array_alloc_i64(4);
            for k in [5i64, 1 << 40, 5, -(1 << 40)] {
                lin_flat_array_push_i64(a, k);
            }
            assert_eq!(perm(a), vec![3, 0, 2, 1]);

            let a = lin_flat_array_alloc_f64(4);
            for k in [1.5, f64::NAN, -0.0, 0.0, 1.5, f64::NAN, -3.5] {
                lin_flat_array_push_f64(a, k);
            }
            assert_eq!(perm(a), vec![6, 2, 3, 0, 4, 1, 5]);
        }
    }

    #[test]
    fn float_heads_order_as_the_floats() {
        let floats = [f64::NEG_INFINITY, -1.5, -0.0, 0.0, f64::MIN_POSITIVE, 1.5, f64::INFINITY, f64::NAN, -f64::NAN];
        for a in floats {
            for b in floats {
                assert_eq!(float_head(a).cmp(&float_head(b)), sort_cmp_floats(a, b), "{a} {b}");
            }
        }
    }

    #[test]
    fn sort_perm_first_is_the_front_of_sort_perm() {
        use crate::array::*;
        unsafe fn check(keys: *mut LinArray) {
            let n = (*keys).len as i32;
            let whole = lin_sort_perm(keys);
            for count in [-1, 0, 1, 2, n / 16 - 1, n / 16, n / 5, n / 4, n, n + 1] {
                let first = lin_sort_perm_first(keys, count);
                let got = std::slice::from_raw_parts((*first).data as *const i32, (*first).len as usize);
                let want = if count < 0 { n } else { count.min(n) } as usize;
                assert!(got.len() >= want, "{count} of {n}");
                assert_eq!(&got[..want], &std::slice::from_raw_parts((*whole).data as *const i32, n as usize)[..want]);
                lin_array_release(first);
            }
            lin_array_release(whole);
            lin_array_release(keys);
        }
        unsafe {
            for n in [0, 1, 7, 64, 1000] {
                let narrow = lin_flat_array_alloc_i32(n);
                let wide = lin_flat_array_alloc_i64(n);
                let floats = lin_flat_array_alloc_f64(n);
                for i in 0..n as i64 {
                    let k = (i * 7919) % 13 - 6;
                    lin_flat_array_push_i32(narrow, k as i32);
                    lin_flat_array_push_i64(wide, k << 40);
                    lin_flat_array_push_f64(floats, if k == 0 { f64::NAN } else { k as f64 / 2.0 });
                }
                check(narrow);
                check(wide);
                check(floats);
            }
        }
    }

    /// Every integer-key shape `lin_sort_perm` treats differently must agree with a stable sort.
    #[test]
    fn sort_perm_integer_keys_match_a_stable_sort() {
        use crate::array::*;
        unsafe fn check<K: Copy + Ord + std::fmt::Debug>(keys: &[K], arr: *mut LinArray) {
            let mut expected: Vec<i32> = (0..keys.len() as i32).collect();
            expected.sort_by_key(|&i| keys[i as usize]);
            let out = lin_sort_perm(arr);
            assert_eq!((*out).len as usize, keys.len());
            let got = std::slice::from_raw_parts((*out).data as *const i32, keys.len());
            assert_eq!(got, &expected[..], "{} keys, first {:?}", keys.len(), &keys[..keys.len().min(8)]);
            lin_array_release(out);
            lin_array_release(arr);
        }
        unsafe fn check_i64(keys: &[i64]) {
            let arr = lin_flat_array_alloc_i64(keys.len() as u64);
            keys.iter().for_each(|&k| lin_flat_array_push_i64(arr, k));
            check(keys, arr);
        }
        unsafe fn check_i32(keys: &[i32]) {
            let arr = lin_flat_array_alloc_i32(keys.len() as u64);
            keys.iter().for_each(|&k| lin_flat_array_push_i32(arr, k));
            check(keys, arr);
        }
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let t = RADIX_MIN_LEN;
        for n in [0, 1, 2, 3, 17, 100, t - 1, t, t + 1, 5000] {
            // The index takes `index_bits`, so key ranges of `64 - index_bits` bits just fit and one
            // more bit does not.
            let index_bits = u64::BITS - (n.max(2) as u64 - 1).leading_zeros();
            for range_bits in [0, 1, 7, 11, 12, 23, 40, 63 - index_bits, 64 - index_bits, 65 - index_bits, 64] {
                let mask = u64::MAX.checked_shr(64 - range_bits).unwrap_or(0);
                let mut keys: Vec<i64> = (0..n).map(|_| (next() & mask).wrapping_sub(mask / 2) as i64).collect();
                // Pin the range to exactly `range_bits`.
                if n >= 3 {
                    keys[n / 3] = (mask / 2).wrapping_neg() as i64;
                    keys[n / 2] = mask.wrapping_sub(mask / 2) as i64;
                }
                unsafe { check_i64(&keys) };
                let narrow: Vec<i32> = keys.iter().map(|&k| k as i32).collect();
                unsafe { check_i32(&narrow) };
                keys.sort();
                unsafe { check_i64(&keys) };
                keys.reverse();
                unsafe { check_i64(&keys) };
                if n >= 2 {
                    keys.swap(0, n - 1);
                    unsafe { check_i64(&keys) };
                }
            }
            let extremes: Vec<i64> = (0..n).map(|_| [i64::MIN, i64::MAX, -1, 0, 1][(next() % 5) as usize]).collect();
            unsafe { check_i64(&extremes) };
            let narrow: Vec<i32> = (0..n).map(|_| [i32::MIN, i32::MAX, -1, 0, 1][(next() % 5) as usize]).collect();
            unsafe { check_i32(&narrow) };
            let few: Vec<i64> = (0..n).map(|_| (next() % 3) as i64 - 1).collect();
            unsafe { check_i64(&few) };
            // Strictly descending, and descending with ties (which must not be simply reversed).
            let strict: Vec<i64> = (0..n as i64).rev().collect();
            unsafe { check_i64(&strict) };
            let tied: Vec<i64> = (0..n as i64).rev().map(|k| k / 4).collect();
            unsafe { check_i64(&tied) };
            unsafe { check_i64(&vec![-5; n]) };
        }
    }

    #[test]
    fn sort_perm_is_stable_and_total_over_mixed_keys() {
        unsafe {
            let elems: Vec<*mut u8> = vec![
                lin_box_float64(f64::NAN),
                lin_box_int32(2),
                lin_box_float64(2.0),
                lin_box_int32(-1),
                lin_box_float64(f64::NAN),
            ];
            let keys = tagged_arr(&elems);
            let perm = lin_sort_perm((*(keys as *const TaggedVal)).payload as *const crate::array::LinArray);
            let got: Vec<i32> = (0..(*perm).len as usize)
                .map(|i| *((*perm).data as *const i32).add(i))
                .collect();
            assert_eq!(got, vec![3, 1, 2, 0, 4]);
        }
    }
}
