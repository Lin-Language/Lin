//! Canonical runtime value tags — the SINGLE source of truth shared by the runtime
//! (`lin-runtime`, which stores/reads tagged values) and the compiler backend
//! (`lin-codegen`, which emits the tag bytes). Re-encoding these as magic integers in
//! codegen is what allowed the Float32/Float64 tag disagreement bug; both sides must
//! reference these constants so a tag can never drift from how the runtime reads it.
//!
//! Layout of a boxed TaggedVal: heap-allocated `{ u8 tag, [7]u8 pad, u64 payload }`.
//!
//! Note on float boxing: a boxed Float64 scalar is `TAG_FLOAT64` with an f64-bits payload; a
//! boxed Float32 scalar is `TAG_FLOAT32` with the exact f32 bits in the low 32 bits (also the
//! flat-array elem_tag for dense f32 storage). Keeping Float32 distinct lets display format it
//! at f32 precision (`0.1`) while every numeric consumer widens it exactly. Likewise UInt8/16/32 boxed scalars use `TAG_INT64` (zero-extended,
//! always-positive); `TAG_UINT32` is only a flat-array elem_tag, and `TAG_UINT64` is the
//! one unsigned tag that appears on boxed scalars.

pub const TAG_NULL: u8 = 0;
pub const TAG_BOOL: u8 = 1;
pub const TAG_INT32: u8 = 2;
pub const TAG_INT64: u8 = 3;
pub const TAG_FLOAT32: u8 = 4;
pub const TAG_FLOAT64: u8 = 5;
pub const TAG_STR: u8 = 6;
/// RETIRED — no producers; reserved tag value 7. Kept so defensive match arms compile.
pub const TAG_OBJECT: u8 = 7;
pub const TAG_ARRAY: u8 = 8;
pub const TAG_FUNCTION: u8 = 9;
pub const TAG_UINT8: u8 = 10;
pub const TAG_INT8: u8 = 11;
pub const TAG_UINT16: u8 = 12;
pub const TAG_INT16: u8 = 13;
pub const TAG_UINT64: u8 = 14;
pub const TAG_UINT32: u8 = 15;
pub const TAG_PROMISE: u8 = 16;
pub const TAG_HANDLE: u8 = 17;
pub const TAG_SHARED: u8 = 18;
pub const TAG_STREAM: u8 = 19;
/// Typed index-signature map `{ String: T }` — the hashed `LinMap` container (ADR-026).
pub const TAG_MAP: u8 = 20;
/// KEEP-PACKED unboxed sum node (`*SumNode`, `crate::sumnode`) wrapped by-pointer in a 16-byte
/// `TaggedVal` so an unboxed sum value can live in a BOXED record/object FIELD slot WITHOUT
/// materializing to a `LinMap` (the keep-packed-through-record-fields optimization, PERFORMANCE.md § Representation is determined by the type
/// Stage 4 follow-up). A SumNode has the SEALED header shape (`[rc|size|desc|tag|pad|payload]`), NOT
/// the `LinMap` shape, so the slot MUST carry this distinct tag — dispatching its release/retain
/// to `lin_sumnode_*` and its display/equality/serialization/transfer to a MATERIALIZE-on-demand
/// boundary. Using TAG_MAP here would type-confuse `lin_map_release` (offset-4 reads size, not rc).
pub const TAG_SUMNODE: u8 = 21;
/// Arbitrary-precision integer (`std/bignum`, `crate::bignum`). An opaque, immutable, refcounted
/// heap handle wrapping a `num_bigint::BigInt`, in the `TAG_STREAM`/`TAG_SHARED` opaque-handle
/// family. The payload is a `*const BigNumBox`; its RC dispatches through the tag-aware
/// retain/release (the `TAG_BIGNUM` arm calls `lin_bignum_retain_box`/`lin_bignum_release_box`,
/// the final drop freeing the boxed Rust value). The Lin surface aliases `BigInt = AnyVal`, so the
/// handle flows through the universal boxed-TaggedVal* representation like any opaque value.
pub const TAG_BIGNUM: u8 = 22;
/// Exact base-10 fixed-point decimal (`std/decimal`, `crate::decimal`). Same opaque-handle shape
/// as `TAG_BIGNUM`: a `*const DecimalBox` wrapping a `rust_decimal::Decimal`, refcounted via the
/// `TAG_DECIMAL` arm of the tag-aware retain/release.
pub const TAG_DECIMAL: u8 = 23;
/// `TarEntry` — an opaque, generation-stamped handle to a single tar archive entry. Carries a
/// copy of the header metadata (always valid) and a shared cursor into the parent byte stream
/// (valid only while this entry is current). RC-managed like `TAG_STREAM`/`TAG_BIGNUM`: the
/// payload is a `*const TarEntryBox` whose refcount is decremented by `lin_tar_entry_release_box`
/// (the TAG_TAR_ENTRY arm of tag-aware release). Non-transferable across worker threads (shares a
/// live cursor; the checker + transfer path both reject it).
pub const TAG_TAR_ENTRY: u8 = 24;
/// STAGE 6a — sealed-record pointer wrapped in a TaggedVal for `AnyVal` slots. The payload is
/// a `*sealed-struct` (same shape as a `lin_sealed_alloc` allocation: `[u32 rc | u32 size |
/// u64 desc_ptr | payload...]`). The descriptor pointer is recoverable from the struct at offset 8
/// (`SealedDesc`), which also provides field names+kinds for display/equality/field-access. This
/// avoids materialising a `LinMap` on widening (O(1) wrap vs O(n) copy). All dynamic consumers
/// (`lin_tagged_eq` / `lin_tagged_to_string` / `push_json_value` / worker transfer / field-access)
/// read fields via the named descriptor exactly as `TAG_SUMNODE` does via `lin_sumnode_materialize`.
/// A `TAG_RECORD` and a `TAG_MAP` with identical fields compare EQUAL (`lin_tagged_eq`).
pub const TAG_RECORD: u8 = 25;

// ── Named-descriptor field kind codes (NKIND_*) ───────────────────────────────────────────────────
// Shared by `lin-runtime` (sealed.rs) and `lin-codegen` (types.rs). Both crates MUST reference
// these constants and call `nkind_size_align` for field-size derivation — never re-derive locally.
pub const NKIND_INT32: u32 = 1; // Int32/IntLit → 4 bytes
pub const NKIND_INT64: u32 = 2; // Int64 → 8 bytes
pub const NKIND_UINT64: u32 = 3; // UInt64 → 8 bytes
pub const NKIND_FLOAT64: u32 = 4; // Float64 → 8 bytes
pub const NKIND_BOOL: u32 = 5; // Bool → 1 byte
pub const NKIND_STRING: u32 = 6; // *LinString heap field → 8-byte pointer
pub const NKIND_ARRAY: u32 = 7; // *LinArray heap field → 8-byte pointer
pub const NKIND_SEALED: u32 = 8; // *sealed-struct heap field → 8-byte pointer
pub const NKIND_MAP: u32 = 9; // *LinMap heap field → 8-byte pointer
/// Set in a descriptor row's kind word over [`NKIND_SEALED`] where the field's type has no `null`.
/// It is not part of the layout: readers of the kind strip it.
pub const NKIND_NOT_NULL: u32 = 0x100;
/// Set in a named-descriptor row whose field name is written to JSON as it stands.
pub const NKIND_PLAIN_NAME: u32 = 0x200;
/// Float32 field stored as 4 bytes in-struct (physical f32), boxed as TAG_FLOAT32 (exact f32 bits).
/// Distinct from NKIND_FLOAT64 so `nkind_size_align` returns (4,4) and `struct_size_from_named_desc`
/// reconstructs the correct 4-byte slot size instead of over-sizing to 8 bytes.
pub const NKIND_FLOAT32: u32 = 10; // Float32 → 4 bytes (fpext to f64 on dynamic read)
/// Unboxed sum-type (`*SumNode`) heap field stored in a sealed record. The slot is an 8-byte
/// owned pointer to a `SumNode` heap allocation (header `[rc|size|desc|tag|pad]`). On drop:
/// `lin_sumnode_release_self`. On materialize: `lin_sumnode_materialize` → TAG_MAP. On transfer:
/// `clone_sumnode`. Distinct from `NKIND_SEALED` (nested sealed struct) and `NKIND_MAP`.
pub const NKIND_SUMNODE: u32 = 11; // *SumNode heap field → 8-byte pointer
/// UInt32 field stored as 4 bytes in-struct (physical u32), zero-extended to i64 on materialize.
/// Distinct from NKIND_INT64 so `nkind_size_align` returns (4,4) — correcting the old mapping
/// that incorrectly treated UInt32 as an 8-byte slot, causing misaligned reads for fields that
/// follow a UInt32 field at a 4-aligned (not 8-aligned) offset.
pub const NKIND_UINT32: u32 = 12; // UInt32 → 4 bytes (zero-extend to i64 on materialize)
/// UInt16 field stored as 2 bytes in-struct (physical u16), zero-extended to i64 on materialize.
pub const NKIND_UINT16: u32 = 13; // UInt16 → 2 bytes
/// UInt8 field stored as 1 byte in-struct (physical u8), zero-extended to i64 on materialize.
pub const NKIND_UINT8:  u32 = 14; // UInt8 → 1 byte
/// Narrow signed integer fields stored at their native widths in the packed struct.
/// Each is sign-extended and boxed as TAG_INT32 on dynamic read (matching `box_value` for Int8/16).
/// Distinct from NKIND_INT32 so `nkind_size_align` returns (2,2)/(1,1) and offsets are correct.
pub const NKIND_INT16: u32 = 15; // Int16 → 2-byte slot, sign-extended → TAG_INT32 on dynamic read
pub const NKIND_INT8:  u32 = 16; // Int8  → 1-byte slot, sign-extended → TAG_INT32 on dynamic read
/// A TAGGED field (stage 7 / D2, total sealing): a 16-byte INLINE `TaggedVal { tag, pad, payload }`
/// slot (8-aligned) holding any value that is not a scalar or a plain pointer field — `Scalar | Null`,
/// `String | Null`, `T[] | Null`, heterogeneous unions, `AnyVal`, function types, iterators, handles,
/// an anonymous nested record (`TAG_MAP`). A zeroed slot is `TAG_NULL` (a valid Null). Dynamic reads
/// hand out a fresh box (`lin_tagged_slot_read`); the heap payload is released/retained by tag.
pub const NKIND_TAGGED: u32 = 17;

/// Returns `(byte_size, alignment)` for a named-descriptor field kind code.
/// This is the SINGLE SOURCE OF TRUTH for the nkind → layout mapping shared by the
/// runtime (`lin_runtime::sealed`) and the codegen (`lin_codegen::codegen::types`).
/// Heap-pointer field kinds (String/Array/Sealed/Map) all occupy an 8-byte pointer slot.
/// Scalar kinds use their natural width (which equals their natural alignment for all cases here).
/// Returns `(8, 8)` for any unknown code as a safe fail-open (pointer-sized slot).
#[inline]
pub const fn nkind_size_align(nkind: u32) -> (u32, u32) {
    match nkind {
        NKIND_INT32   => (4, 4),
        NKIND_INT64   => (8, 8),
        NKIND_UINT64  => (8, 8),
        NKIND_FLOAT64 => (8, 8),
        NKIND_FLOAT32 => (4, 4),
        NKIND_BOOL    => (1, 1),
        // Narrow unsigned ints — native width, zero-extended to i64 on dynamic read.
        NKIND_UINT32  => (4, 4),
        NKIND_UINT16  => (2, 2),
        NKIND_UINT8   => (1, 1),
        // Narrow signed ints — native width, sign-extended to i32 on dynamic read.
        NKIND_INT16   => (2, 2),
        NKIND_INT8    => (1, 1),
        NKIND_TAGGED  => (16, 8),
        // All heap-pointer kinds: String, Array, Sealed, Map — and any future additions.
        _ => (8, 8),
    }
}

/// `lin-runtime` functions declared to return a flat scalar array (`Int32[]`, `UInt8[]`, ...) whose runtime
/// implementation always builds the result with a flat allocator (`lin_flat_array_alloc_*`), never a
/// tagged array. Lowering reads such a result with a typed flat load; a function may be listed only when
/// that holds on every return path.
pub const RUNTIME_FLAT_ARRAY_RETURNS: &[&str] = &["lin_sort_perm", "lin_sort_perm_first", "lin_sort_columns"];

/// Every `import foreign "lin-runtime"` decl that returns a runtime-built sealed record (PERFORMANCE.md § Runtime-built records),
/// with its DECLARED argument count. Codegen appends two hidden descriptor args to each call, so
/// the Rust symbol takes `declared + 2` arguments. Both sides check against this list: lin-runtime
/// asserts each symbol's real signature at compile time (`sealed::runtime_record_ffi!`), and
/// lowering rejects a stdlib decl whose record return and this list disagree.
pub const RUNTIME_RECORD_FFI: &[(&str, usize)] = &[
    ("lin_regex_find", 2),
    ("lin_regex_find_all", 2),
    ("lin_fs_stat", 1),
    ("lin_fs_lstat", 1),
    ("lin_http_fetch", 1),
    ("lin_http_fetch_with", 2),
    ("lin_url_parse", 1),
    ("lin_udp_recv_from", 2),
    ("lin_tcp_accept", 1),
    ("lin_process_exec", 2),
    ("lin_process_shell", 1),
    ("lin_os_mem_info", 0),
];

/// Maximum direct-recursion depth of a recursive-child drop (sum nodes and sealed records), shared by
/// the runtime's drop walks and the generated per-type drop functions.
pub const MAX_DROP_DEPTH: u32 = 64;

/// Part kinds of `lin_string_build_parts`: how the runtime reads each raw 64-bit part value.
pub const PART_STR: u8 = 0;
pub const PART_I64: u8 = 1;
pub const PART_U64: u8 = 2;
pub const PART_F64: u8 = 3;
pub const PART_F32: u8 = 4;
pub const PART_BOOL: u8 = 5;

/// Set in the tag word of a value read without a reference of its own, when the read built the value and
/// so the reader releases it.
pub const OWNED_WORD: u64 = 1 << 8;

/// Set in a closure capture descriptor's count when the function reaches a module-level `var`: the
/// closure cannot be copied for another thread, whatever it captures.
pub const CAPDESC_THREAD_BOUND: u32 = 1 << 31;
