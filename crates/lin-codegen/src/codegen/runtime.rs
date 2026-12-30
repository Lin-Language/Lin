//! Process-wide `lin-runtime` C-ABI function declarations.
//!
//! These `FunctionValue`s are `declare`d once per LLVM module and never change during
//! compilation — separating them from `Codegen`'s per-module mutable state (slot maps,
//! closure counter, import maps) keeps the struct's two lifetimes from interleaving.

use inkwell::attributes::AttributeLoc;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::values::FunctionValue;
use inkwell::AddressSpace;

// ---------------------------------------------------------------------------
// Memory-effect classification and attribute helpers.
//
// LLVM 16+ uses the `memory(...)` attribute to describe function memory effects.
// LLVM 22 (this toolchain) supports it via `Attribute::get_named_enum_kind_id("memory")` = 95.
// The attribute value is a 6-bit packed integer:
//   bits [1:0] = ArgMem modref     (0=none, 1=read, 2=write, 3=readwrite)
//   bits [3:2] = InaccessibleMem modref
//   bits [5:4] = Other (global/static/thread-local) modref
//
// Pre-computed values for the classes below are verified to produce the correct LLVM IR
// textual form (e.g., "memory(argmem: read)") when dumped with module.print_to_string().
//
// SAFETY RULE: when in doubt, use `Opaque` (no attribute). A wrong attribute is a miscompile.
// ---------------------------------------------------------------------------

/// Memory-effect classification for a runtime function. Every function not explicitly
/// classified defaults to `Opaque` (no attribute emitted — conservative, always safe).
#[derive(Copy, Clone)]
#[allow(dead_code)]
enum MemClass {
    /// No memory access at all (result depends only on scalar args). Pure arithmetic / null-return.
    /// Emits: `memory(none)` = value 0. Also adds `willreturn` + `nounwind`.
    Pure,
    /// Reads only through its pointer arguments; no writes anywhere.
    /// Emits: `memory(argmem: read)` = value 1. Also adds `willreturn` + `nounwind`.
    ///
    /// AUDIT REQUIREMENT: confirmed no writes to argmem, inaccessiblemem, globals, or
    /// thread-locals. Any global/TLS write (even a profiling counter or hash cache) disqualifies.
    Reader,
    /// Reads pointer args + may write allocator-internal (inaccessible) state; returns fresh alloc.
    /// Does NOT write through its pointer args. Emits: `memory(argmem: read, inaccessiblemem: readwrite)` = 13.
    Allocator,
    /// No pointer args to read; only writes allocator-internal state.
    /// Emits: `memory(inaccessiblemem: readwrite)` = 12.
    AllocatorNoRead,
    /// Reads and writes through its pointer arguments (mutation). No IO.
    /// Emits: `memory(argmem: readwrite)` = 3.
    Writer,
    /// Retain/release: mutates refcount in argmem AND may free (inaccessible) memory.
    /// Emits: `memory(argmem: readwrite, inaccessiblemem: readwrite)` = 15.
    RC,
    /// Full effects (IO, arbitrary memory, may panic/unwind). No attribute emitted.
    Opaque,
    /// Raw allocator of the `lin_obj` allocation family: `noalias nonnull` result,
    /// `allockind("alloc,uninitialized")`, `allocsize(0)`. LLVM may delete an allocation whose only
    /// uses are stores and the matching free.
    ObjAlloc,
    /// The matching deallocator of the `lin_obj` family (`allockind("free")`, arg 0 `allocptr`).
    ObjFree,
}

// LLVM 22 `memory` attribute kind ID (verified by probe: Attribute::get_named_enum_kind_id("memory") = 95).
const MEMORY_KIND_ID: u32 = 95;

impl<'ctx> RuntimeFns<'ctx> {
    /// [`RuntimeFns::check_map_writes`] for the writers of `String` keys only, which a program that
    /// freezes maps uses: the test is within the measure there, and not on an `Int`-keyed store.
    pub(crate) fn check_string_map_writes(&mut self, module: &Module<'ctx>) {
        if self.map_writes_checked {
            return;
        }
        let checked = |f: FunctionValue<'ctx>| {
            let name = format!("{}_checked", f.get_name().to_string_lossy());
            module.get_function(&name).unwrap_or_else(|| module.add_function(&name, f.get_type(), None))
        };
        self.map_set = checked(self.map_set);
        self.map_set_bytes = checked(self.map_set_bytes);
        self.map_upsert_slot = checked(self.map_upsert_slot);
        self.map_upsert_slot_bytes = checked(self.map_upsert_slot_bytes);
    }

    /// Replace the map writers with the ones that look for a read-only copy (`lin_view_as`).
    pub(crate) fn check_map_writes(&mut self, module: &Module<'ctx>) {
        if std::mem::replace(&mut self.map_writes_checked, true) {
            return;
        }
        let checked = |f: FunctionValue<'ctx>| {
            let name = format!("{}_checked", f.get_name().to_string_lossy());
            module.get_function(&name).unwrap_or_else(|| module.add_function(&name, f.get_type(), None))
        };
        self.map_set = checked(self.map_set);
        self.map_set_int = checked(self.map_set_int);
        self.map_set_bytes = checked(self.map_set_bytes);
        self.map_upsert_slot = checked(self.map_upsert_slot);
        self.map_upsert_slot_int = checked(self.map_upsert_slot_int);
        self.map_upsert_slot_bytes = checked(self.map_upsert_slot_bytes);
        self.map_upsert_value_i32 = checked(self.map_upsert_value_i32);
    }
}

fn apply_mem_class(ctx: &Context, f: FunctionValue<'_>, class: MemClass) {
    let add_enum = |name: &str, value: u64| {
        let kind_id = inkwell::attributes::Attribute::get_named_enum_kind_id(name);
        if kind_id != 0 {
            f.add_attribute(AttributeLoc::Function, ctx.create_enum_attribute(kind_id, value));
        }
    };
    let add_memory = |value: u64| {
        if MEMORY_KIND_ID != 0 {
            f.add_attribute(AttributeLoc::Function, ctx.create_enum_attribute(MEMORY_KIND_ID, value));
        }
    };

    match class {
        MemClass::Pure => {
            add_memory(0);          // memory(none)
            add_enum("willreturn", 0);
            add_enum("nounwind", 0);
        }
        MemClass::Reader => {
            add_memory(1);          // memory(argmem: read)
            add_enum("willreturn", 0);
            add_enum("nounwind", 0);
        }
        MemClass::Allocator => {
            add_memory(13);         // memory(argmem: read, inaccessiblemem: readwrite)
        }
        MemClass::AllocatorNoRead => {
            add_memory(12);         // memory(inaccessiblemem: readwrite)
        }
        MemClass::Writer => {
            add_memory(3);          // memory(argmem: readwrite)
        }
        MemClass::RC => {
            add_memory(15);         // memory(argmem: readwrite, inaccessiblemem: readwrite)
        }
        MemClass::Opaque => {
            // No attribute — conservative default.
        }
        MemClass::ObjAlloc => {
            add_memory(12);         // memory(inaccessiblemem: readwrite)
            add_enum("nounwind", 0);
            f.add_attribute(AttributeLoc::Return, ctx.create_enum_attribute(
                inkwell::attributes::Attribute::get_named_enum_kind_id("noalias"), 0));
            f.add_attribute(AttributeLoc::Return, ctx.create_enum_attribute(
                inkwell::attributes::Attribute::get_named_enum_kind_id("nonnull"), 0));
            add_enum("allockind", ALLOCKIND_ALLOC | ALLOCKIND_UNINITIALIZED);
            // allocsize(0): size argument index 0, no element-count argument (~0u).
            add_enum("allocsize", 0xFFFF_FFFF);
            f.add_attribute(AttributeLoc::Function, ctx.create_string_attribute("alloc-family", OBJ_ALLOC_FAMILY));
        }
        MemClass::ObjFree => {
            add_memory(15);         // memory(argmem: readwrite, inaccessiblemem: readwrite)
            add_enum("nounwind", 0);
            add_enum("willreturn", 0);
            add_enum("allockind", ALLOCKIND_FREE);
            f.add_attribute(AttributeLoc::Function, ctx.create_string_attribute("alloc-family", OBJ_ALLOC_FAMILY));
            f.add_attribute(AttributeLoc::Param(0), ctx.create_enum_attribute(
                inkwell::attributes::Attribute::get_named_enum_kind_id("allocptr"), 0));
        }
    }
}

const ALLOCKIND_ALLOC: u64 = 1;
const ALLOCKIND_FREE: u64 = 4;
const ALLOCKIND_UNINITIALIZED: u64 = 8;
const OBJ_ALLOC_FAMILY: &str = "lin_obj";

// ---------------------------------------------------------------------------
// Ownership conventions of the runtime intrinsics (Path-10/11 Leg 1) — CROSS-CHECK ANCHOR.
//
// The load-bearing hand-audited table lives in `lin_ir::ownership_verify::intrinsic_conventions`
// (it must sit in `lin-ir`, which `lin-codegen` depends on, not the other way round). It is
// documented HERE next to the matching LLVM `declare`s so the two stay in sync by eye, and so a
// future Wave-2 consumer reads the conventions right where the C-ABI signatures are emitted.
//
// SHADOW MODE (this round): the table is only inferred + verified, NEVER consumed by codegen — no
// declaration or call below changes based on it. The convention summary, grounded in the runtime
// semantics in `lin-runtime/src/`:
//
//   lin_map_get_into(borrow map, borrow key, out) -> borrow   (interior pointer or `out`; caller
//                                                              must clone before it escapes)
//   lin_map_set(inout map, own key, own val)       -> own/void (map mutated in place; key+val stored)
//   lin_map_has / lin_map_eq / lin_string_eq(borrow, borrow) -> scalar
//   lin_array_get(borrow arr, own i)              -> borrow   (borrowed element; the `_tagged`
//                                                              variant returns a fresh +1 instead)
//   lin_push / lin_array_push(inout arr, own v)   -> void     (canonical (inout, own))
//   lin_*_length / lin_string_length(borrow)      -> scalar
//   lin_string_concat(borrow, borrow)             -> own      (fresh string; inputs copied)
//   lin_array_alloc / lin_map_alloc(own cap)      -> own (fresh +1)
//   lin_keys(borrow obj)                          -> own      (fresh String[])
//   lin_print(borrow s)                           -> void     (reads only — today's lowering
//                                                              over-owns this; a Wave-2 win)
//   lin_box_*(borrow inner)                        -> own      (fresh shell; inner borrowed)
//   lin_int_to_string / float / bool / tagged_to_string(borrow) -> own (fresh string)
//
// Entries not confirmed against their runtime definitions: lin_array_allocate_filled fill-value
// (borrow vs own per-slot retain), lin_value_key, lin_to_json. The async/worker/stream/compress/
// archive families and lin_from_json are NOT audited this round (the verifier flags them as
// `unaudited-intrinsic` gaps) — they are off the RAPTOR/interp hot paths Leg 1 targets.
// ---------------------------------------------------------------------------

/// The full set of `lin-runtime` symbols the codegen calls into. Constructed once via
/// [`RuntimeFns::new`], which emits the matching `declare` directives into `module`.
pub(crate) struct RuntimeFns<'ctx> {
    pub string_length: FunctionValue<'ctx>,
    pub string_eq: FunctionValue<'ctx>,
    pub print: FunctionValue<'ctx>,
    pub panic: FunctionValue<'ctx>,
    pub type_fault: FunctionValue<'ctx>,
    pub array_alloc: FunctionValue<'ctx>,
    pub array_push: FunctionValue<'ctx>,
    /// `lin_rc_shared_retain(ptr)`: out-of-line atomic retain for a count at or above `SHARED_FLAG`.
    pub rc_shared_retain: FunctionValue<'ctx>,
    pub array_get: FunctionValue<'ctx>,
    pub int_to_string: FunctionValue<'ctx>,
    pub int_format: FunctionValue<'ctx>,
    pub uint_to_string: FunctionValue<'ctx>,
    pub float_to_string: FunctionValue<'ctx>,
    pub float32_to_string: FunctionValue<'ctx>,
    pub bool_to_string: FunctionValue<'ctx>,
    pub null_to_string: FunctionValue<'ctx>,
    pub alloc: FunctionValue<'ctx>,
    pub box_null: FunctionValue<'ctx>,
    pub box_bool: FunctionValue<'ctx>,
    pub box_int32: FunctionValue<'ctx>,
    pub box_int64: FunctionValue<'ctx>,
    pub box_uint64: FunctionValue<'ctx>,
    pub box_float64: FunctionValue<'ctx>,
    pub box_float32: FunctionValue<'ctx>,
    pub box_str: FunctionValue<'ctx>,
    pub box_map: FunctionValue<'ctx>,
    pub box_array: FunctionValue<'ctx>,
    pub box_sumnode: FunctionValue<'ctx>,
    /// Stage 6a: `lin_box_record(sealed_ptr: ptr) -> ptr` — wraps a typed sealed-struct pointer into
    /// a TAG_RECORD shell (a fresh +1 TaggedVal*). RETAINS the sealed struct (increments its RC).
    /// Used when a typed record is widened into an `AnyVal` dynamic slot.
    pub box_record: FunctionValue<'ctx>,
    pub box_function: FunctionValue<'ctx>,
    pub get_tag: FunctionValue<'ctx>,
    pub unbox_int32: FunctionValue<'ctx>,
    pub unbox_int64: FunctionValue<'ctx>,
    pub unbox_uint64: FunctionValue<'ctx>,
    pub unbox_float64: FunctionValue<'ctx>,
    pub unbox_bool: FunctionValue<'ctx>,
    pub unbox_ptr: FunctionValue<'ctx>,
    pub tagged_to_string: FunctionValue<'ctx>,
    pub string_release: FunctionValue<'ctx>,
    pub string_build_parts: FunctionValue<'ctx>,
    pub array_release: FunctionValue<'ctx>,
    /// `lin_array_adopt_contents(src, fresh) -> src|fresh`: convert `src` in place to `fresh`'s
    /// representation (aliases keep one buffer) and return it +1; a frozen `src` returns `fresh`.
    pub array_adopt_contents: FunctionValue<'ctx>,
    pub closure_release: FunctionValue<'ctx>,
    pub tagged_release: FunctionValue<'ctx>,
    /// `lin_sealed_array_elem_fault(partial_out, elem_box)`: cold, diverging fault for an element that
    /// cannot be converted into a record array (releases the element box and the partial output).
    pub sealed_array_elem_fault: FunctionValue<'ctx>,
    /// `lin_tagged_payload_release(tag: u64, payload: u64)`: release the heap payload an inline tagged-slot store overwrote.
    pub tagged_payload_release: FunctionValue<'ctx>,
    /// `lin_sealed_release(ptr, size: i64)` decrements a sealed record's refcount and, on zero, releases each HEAP
    /// field per the descriptor then frees the struct. Compiled construction uses `obj_alloc` (below), not
    /// `lin_sealed_alloc`/`lin_sumnode_alloc`, which only runtime-side constructors call.
    /// `lin_obj_alloc(size: i64) -> ptr`: raw UNINITIALISED block of the `lin_obj` allocation family;
    /// the caller initialises every byte inline. Paired by LLVM with `lin_sealed_free` / `lin_sumnode_free`.
    pub obj_alloc: FunctionValue<'ctx>,
    /// `lin_sealed_ptr_array_alloc_d(cap: i64, named_desc: ptr, heap_desc: ptr, elem_drop: ptr) -> ptr`: pointer-backed record array with a static heap descriptor (NULL for scalar-only records).
    pub sealed_ptr_array_alloc_d: FunctionValue<'ctx>,
    /// `lin_sumnode_release(ptr, size: i64)` decrements a `SumNode`'s refcount and frees on zero.
    pub sumnode_release: FunctionValue<'ctx>,
    /// Typed index-signature map `{ K: V }` (ADR-026 + numeric-key): the hashed `LinMap` container.
    pub map_alloc: FunctionValue<'ctx>,
    pub map_set: FunctionValue<'ctx>,
    /// Whether `check_map_writes` has replaced the map writers.
    map_writes_checked: bool,
    pub map_get_into: FunctionValue<'ctx>,
    pub map_release: FunctionValue<'ctx>,
    /// `lin_union_force_to_map(tv: ptr) -> *LinMap` — normalise a union/AnyVal boxed source to a
    /// fresh owned +1 `LinMap` (handles TAG_MAP/TAG_RECORD/TAG_SUMNODE). Caller releases.
    pub map_force: FunctionValue<'ctx>,
    /// `lin_map_eq(a: ptr, b: ptr) -> i8` — structural, order-independent equality for two maps.
    pub map_eq: FunctionValue<'ctx>,
    /// Int-keyed map entry points (key_kind = 1).
    pub map_get_int_into: FunctionValue<'ctx>,
    pub map_set_int: FunctionValue<'ctx>,
    /// Byte-slice keyed map ops for substring-key fusion: avoids heap-allocating a temporary
    /// `LinString` when the substring is used only as a map key.
    /// `lin_map_get_bytes_into(map, key_ptr, key_len, out)` / `lin_map_set_bytes(map, key_ptr, key_len, val)`
    pub map_get_bytes_into: FunctionValue<'ctx>,
    pub map_set_bytes: FunctionValue<'ctx>,
    /// `lin_map_upsert_slot_bytes(map, key_ptr, key_len, value_tag) -> *mut u8`
    /// Get-or-insert slot, return raw pointer to the slot (`key@+0, value@+8`).
    pub map_upsert_slot_bytes: FunctionValue<'ctx>,
    /// `lin_map_upsert_slot(map, key: LinString*, value_tag, is_new_out) -> *mut u8`: the plain-key twin.
    pub map_upsert_slot: FunctionValue<'ctx>,
    /// `lin_map_upsert_slot_int(map, key: i64, value_tag, is_new_out) -> *mut u8`: the integer-key twin.
    pub map_upsert_slot_int: FunctionValue<'ctx>,
    /// `lin_map_upsert_value_i32(map, key: i64, out: *mut [u8; 2]) -> *mut u8`: the value word of an entry of a
    /// `{ Int32: Int32 }` map; `out` receives whether it is new and whether the word is 4 bytes.
    pub map_upsert_value_i32: FunctionValue<'ctx>,
    /// `lin_fault_catchable() -> u8`: whether a fault raised now would be caught by a fault boundary.
    pub fault_catchable: FunctionValue<'ctx>,
    /// Cold path for the inline sealed-release when rc hits zero: walks heap fields and frees.
    /// `lin_sealed_drop_at_zero(ptr, size)`. Called after the inline dec reaches zero.
    pub sealed_drop_at_zero: FunctionValue<'ctx>,
    /// `lin_sealed_free(ptr, size)`: deallocate a sealed block whose fields are already released.
    pub sealed_free: FunctionValue<'ctx>,
    /// `lin_sealed_drop_at_zero_depth(ptr, size, depth)`: `lin_sealed_drop_at_zero` continuing a drop at `depth`.
    pub sealed_drop_at_zero_depth: FunctionValue<'ctx>,
    /// `lin_sealed_release_deep(ptr)`: iteratively finish a sealed child whose rc just hit zero.
    pub sealed_release_deep: FunctionValue<'ctx>,
    /// `lin_tagged_slot_release(slot)`: release the payload of an inline `TaggedVal` record slot.
    pub tagged_slot_release: FunctionValue<'ctx>,
    /// `lin_sumnode_free(ptr, size)`: deallocate a sum node whose fields are already released.
    pub sumnode_free: FunctionValue<'ctx>,
    /// `lin_sumnode_release_deep(ptr)`: iteratively finish a sum node whose rc just hit zero.
    pub sumnode_release_deep: FunctionValue<'ctx>,
    /// `lin_sumnode_release_depth(ptr, depth)`: release one reference to a sum node at drop depth `depth`.
    pub sumnode_release_depth: FunctionValue<'ctx>,
    /// `lin_sealed_release_depth(ptr, depth)`: release one reference to a sealed record at drop depth `depth`.
    pub sealed_release_depth: FunctionValue<'ctx>,
    /// Stage 2: `lin_record_get_field(sealed_ptr: ptr, key: ptr) -> ptr`
    /// Read one field by name from a TAG_RECORD sealed struct. Returns an OWNED +1 TaggedVal*
    /// (heap box; caller must `lin_tagged_release` it). Null when field absent or ptr is null.
    pub record_get_field: FunctionValue<'ctx>,
    /// `lin_record_read_i64(sealed_ptr: ptr, key: ptr) -> i64`
    /// Unboxed scalar read: descriptor walk, converts the slot to an integer. No heap allocation.
    /// Use for Int*/UInt*/Bool fields.
    pub record_read_i64: FunctionValue<'ctx>,
    /// `lin_record_read_f64(sealed_ptr: ptr, key: ptr) -> f64`
    /// The same for Float32/Float64 fields.
    pub record_read_f64: FunctionValue<'ctx>,
    /// `lin_record_read_ptr_retain(sealed_ptr: ptr, key: ptr) -> ptr`
    /// Unboxed pointer read: descriptor walk, retains inner ptr (+1 rc), returns raw pointer.
    /// No TaggedVal box allocated. Use for String/Array/Map/Sealed fields.
    pub record_read_ptr_retain: FunctionValue<'ctx>,
}

impl<'ctx> RuntimeFns<'ctx> {
    /// Declare every `lin-runtime` symbol into `module` (C ABI, defined in lin-runtime).
    ///
    /// Each function is annotated with the most precise LLVM memory-effect class supported by its
    /// actual Rust implementation (audited in `lin-runtime/src/`). The default for any function
    /// that touches IO, global state, or cannot be proven safe is `Opaque` (no attribute).
    ///
    /// # Per-function memory-effect audit (impl evidence in lin-runtime/src/)
    ///
    /// | Function                | Class          | Evidence |
    /// |-------------------------|----------------|---------|
    /// | lin_string_length       | Reader         | reads the string only; its writes are invisible caches (hash word, thread-local cursor) |
    /// | lin_string_eq           | Reader         | pointer/null/len checks + slice compare over the two strings' inline bytes; writes nothing — string.rs `lin_string_eq` |
    /// | lin_print               | Opaque         | stdout I/O |
    /// | lin_panic               | Opaque         | exits/panics |
    /// | lin_array_alloc         | AllocatorNoRead| heap alloc, reads only scalar arg — array.rs:103 |
    /// | lin_array_push          | Opaque         | writes the header and, through `arr->data`, memory that is not argmem |
    /// | lin_array_get           | Opaque         | extern "C-unwind", calls runtime_fault — array.rs:1001 |
    /// | lin_alloc               | AllocatorNoRead| raw heap alloc, no arg reads — memory.rs:45 |
    /// | lin_int_to_string       | Opaque         | OnceLock global init (INT_STR_CACHE) on first call — string.rs:519 |
    /// | lin_uint_to_string      | AllocatorNoRead| alloc+format, no special global — string.rs:552 |
    /// | lin_float_to_string     | AllocatorNoRead| stack buf + alloc, no global — string.rs:597 |
    /// | lin_bool_to_string      | AllocatorNoRead| alloc+copy, no global — string.rs:610 |
    /// | lin_null_to_string      | AllocatorNoRead| alloc+copy, no global — string.rs:616 |
    /// | lin_box_null            | Pure           | returns null_mut(), zero memory access — tagged.rs:158 |
    /// | lin_box_bool            | Opaque         | reads BOOL_CACHE static (other: read) + returns ptr into static |
    /// | lin_box_int32           | Opaque         | reads INT32_CACHE static (other: read) + may alloc |
    /// | lin_box_int64           | Opaque         | reads INT64_CACHE static (other: read) + may alloc |
    /// | lin_box_uint64          | AllocatorNoRead| always allocs, no cache — tagged.rs:189 |
    /// | lin_box_float64         | AllocatorNoRead| always allocs, no arg read — tagged.rs:194 |
    /// | lin_box_str             | AllocatorNoRead| alloc_tagged: no pointer-arg read — tagged.rs:199 |
    /// | lin_box_map             | AllocatorNoRead| alloc_tagged — tagged.rs:215 |
    /// | lin_box_array           | AllocatorNoRead| alloc_tagged — tagged.rs:204 |
    /// | lin_box_sumnode         | AllocatorNoRead| alloc_tagged — tagged.rs:226 |
    /// | lin_box_record          | RC             | retains sealed struct via lin_rc_retain (argmem write) + alloc_tagged — tagged.rs:247 |
    /// | lin_box_function        | AllocatorNoRead| alloc_tagged — tagged.rs:209 |
    /// | lin_get_tag             | Reader         | reads (*p).tag (1 byte), null-safe early return — tagged.rs:298 |
    /// | lin_unbox_int32         | Reader         | reads payload field — tagged.rs:307 |
    /// | lin_unbox_int64         | Reader         | reads payload field — tagged.rs:313 |
    /// | lin_unbox_uint64        | Reader         | reads payload field — tagged.rs:319 |
    /// | lin_unbox_float64       | Reader         | reads payload field — tagged.rs:325 |
    /// | lin_unbox_bool          | Reader         | reads payload field — tagged.rs:331 |
    /// | lin_unbox_ptr           | Reader         | reads payload field — tagged.rs:339 |
    /// | lin_tagged_to_string    | Opaque         | allocates + may recurse into map/array stringification |
    /// | lin_string_release      | RC             | dec refcount in argmem, may free (inaccessible) — string.rs:319 |
    /// | lin_array_release       | RC             | dec refcount + recursive element releases — array.rs:219 |
    /// | lin_closure_release     | Opaque          | dec refcount + env walk + free — memory.rs:95 |
    /// | lin_tagged_release      | RC             | dec inner refcount + free TaggedVal box — tagged.rs:644 |
    /// | lin_obj_alloc           | ObjAlloc       | raw uninitialised block, `lin_obj` alloc family; header written inline by codegen |
    /// | lin_sealed_free / lin_sumnode_free | ObjFree | free member of the `lin_obj` family |
    /// | lin_sumnode_release     | RC             | dec refcount + field walk + free — sumnode.rs:242 |
    /// | lin_map_alloc           | AllocatorNoRead| alloc map header, no meaningful arg ptr read — map.rs:631 |
    /// | lin_map_set             | Opaque         | counts and releases values reached through its arguments |
    /// | lin_map_get_into        | Opaque         | writes the caller's `out` TaggedVal on homogeneous maps |
    /// | lin_map_release         | RC             | dec refcount + key/value release + free — map.rs:900 |
    /// | lin_union_force_to_map  | Opaque         | may allocate new LinMap, touches multiple arg types |
    /// | lin_map_eq              | Opaque         | walks both maps |
    /// | lin_map_get_int_into    | Opaque         | writes the caller's `out` TaggedVal on homogeneous maps |
    /// | lin_map_set_int         | Opaque         | counts and releases values reached through its arguments |
    /// | lin_sealed_drop_at_zero | RC             | field walk + free (called from inline dec-to-zero path) — sealed.rs:275 |
    pub(crate) fn new(context: &'ctx Context, module: &Module<'ctx>) -> Self {
        let string_ptr_type = context.ptr_type(AddressSpace::default());
        let ptr_type = context.ptr_type(AddressSpace::default());

        let i32_type = context.i32_type();
        let i64_type = context.i64_type();
        let void_type = context.void_type();
        let bool_type = context.bool_type();

        let decl = |_name: &str, class: MemClass, fv: FunctionValue<'ctx>| {
            apply_mem_class(context, fv, class);
            fv
        };

        let string_length = decl("lin_string_length", MemClass::Reader, module.add_function(
            "lin_string_length",
            i32_type.fn_type(&[string_ptr_type.into()], false),
            None,
        ));
        let rc_shared_retain = decl("lin_rc_shared_retain", MemClass::Writer, module.add_function(
            "lin_rc_shared_retain",
            void_type.fn_type(&[ptr_type.into()], false),
            None,
        ));
        let string_eq = decl("lin_string_eq", MemClass::Reader, module.add_function(
            "lin_string_eq",
            bool_type.fn_type(&[string_ptr_type.into(), string_ptr_type.into()], false),
            None,
        ));
        decl("lin_string_cmp", MemClass::Reader, module.add_function(
            "lin_string_cmp",
            i32_type.fn_type(&[string_ptr_type.into(), string_ptr_type.into()], false),
            None,
        ));
        let print = module.add_function(
            "lin_print",
            void_type.fn_type(&[string_ptr_type.into()], false),
            None,
        );
        let panic = module.add_function(
            "lin_panic",
            void_type.fn_type(&[string_ptr_type.into(), string_ptr_type.into()], false),
            None,
        );
        // lin_type_fault(msg): like lin_panic but with no source location (sum projector faults).
        let type_fault = module.add_function(
            "lin_type_fault",
            void_type.fn_type(&[string_ptr_type.into()], false),
            None,
        );
        // lin_array_alloc(initial_capacity: i64) -> ptr
        let array_alloc = decl("lin_array_alloc", MemClass::AllocatorNoRead, module.add_function(
            "lin_array_alloc",
            ptr_type.fn_type(&[i64_type.into()], false),
            None,
        ));
        // lin_array_push(arr: ptr, elem: ptr, tag: i8) -> void
        // Writes through `arr->data`, which is not argument memory → Opaque.
        let array_push = decl("lin_array_push", MemClass::Opaque, module.add_function(
            "lin_array_push",
            void_type.fn_type(&[ptr_type.into(), ptr_type.into(), context.i8_type().into()], false),
            None,
        ));
        // lin_array_get: extern "C-unwind", can call runtime_fault → Opaque
        let array_get = module.add_function(
            "lin_array_get",
            ptr_type.fn_type(&[ptr_type.into(), i64_type.into()], false),
            None,
        );
        // lin_alloc(size: i64) -> ptr — general heap allocation for closures/envs
        let alloc = decl("lin_alloc", MemClass::AllocatorNoRead, module.add_function(
            "lin_alloc",
            ptr_type.fn_type(&[i64_type.into()], false),
            None,
        ));
        // lin_int_to_string: OnceLock global init on first call → Opaque
        let int_to_string = module.add_function(
            "lin_int_to_string",
            string_ptr_type.fn_type(&[i64_type.into()], false),
            None,
        );
        let int_format = decl("lin_int_format", MemClass::AllocatorNoRead, module.add_function(
            "lin_int_format",
            string_ptr_type.fn_type(&[i64_type.into()], false),
            None,
        ));
        // Unsigned 64-bit → string (the payload bits are interpreted as u64). Used for UInt64
        // values, which lin_int_to_string would print as a negative number when >= 2^63.
        let uint_to_string = decl("lin_uint_to_string", MemClass::AllocatorNoRead, module.add_function(
            "lin_uint_to_string",
            string_ptr_type.fn_type(&[i64_type.into()], false),
            None,
        ));
        let float32_to_string = decl("lin_float32_to_string", MemClass::AllocatorNoRead, module.add_function(
            "lin_float32_to_string",
            string_ptr_type.fn_type(&[context.f32_type().into()], false),
            None,
        ));
        let float_to_string = decl("lin_float_to_string", MemClass::AllocatorNoRead, module.add_function(
            "lin_float_to_string",
            string_ptr_type.fn_type(&[context.f64_type().into()], false),
            None,
        ));
        let bool_to_string = decl("lin_bool_to_string", MemClass::AllocatorNoRead, module.add_function(
            "lin_bool_to_string",
            string_ptr_type.fn_type(&[bool_type.into()], false),
            None,
        ));
        let null_to_string = decl("lin_null_to_string", MemClass::AllocatorNoRead, module.add_function(
            "lin_null_to_string",
            string_ptr_type.fn_type(&[], false),
            None,
        ));
        // Tagged union boxing/unboxing
        let i8_type = context.i8_type();
        // lin_box_null: returns null_mut() — no memory access
        let box_null = decl("lin_box_null", MemClass::Pure, module.add_function(
            "lin_box_null", ptr_type.fn_type(&[], false), None));
        // lin_box_bool/int32/int64: read static BOOL_CACHE/INT32_CACHE/INT64_CACHE → Opaque
        let box_bool = module.add_function("lin_box_bool", ptr_type.fn_type(&[i8_type.into()], false), None);
        let box_int32 = module.add_function("lin_box_int32", ptr_type.fn_type(&[i32_type.into()], false), None);
        let box_int64 = module.add_function("lin_box_int64", ptr_type.fn_type(&[i64_type.into()], false), None);
        // lin_box_uint64: always allocs (no cache), reads only scalar arg → AllocatorNoRead
        let box_uint64 = decl("lin_box_uint64", MemClass::AllocatorNoRead, module.add_function(
            "lin_box_uint64", ptr_type.fn_type(&[i64_type.into()], false), None));
        // lin_box_float64: always allocs, reads no arg memory → AllocatorNoRead
        let box_float32 = decl("lin_box_float32", MemClass::AllocatorNoRead, module.add_function(
            "lin_box_float32", ptr_type.fn_type(&[context.f32_type().into()], false), None));
        let box_float64 = decl("lin_box_float64", MemClass::AllocatorNoRead, module.add_function(
            "lin_box_float64", ptr_type.fn_type(&[context.f64_type().into()], false), None));
        // lin_box_str/map/array/sumnode: alloc_tagged reads no pointer args → AllocatorNoRead
        let box_str = decl("lin_box_str", MemClass::AllocatorNoRead, module.add_function(
            "lin_box_str", ptr_type.fn_type(&[ptr_type.into()], false), None));
        let box_map = decl("lin_box_map", MemClass::AllocatorNoRead, module.add_function(
            "lin_box_map", ptr_type.fn_type(&[ptr_type.into()], false), None));
        let box_array = decl("lin_box_array", MemClass::AllocatorNoRead, module.add_function(
            "lin_box_array", ptr_type.fn_type(&[ptr_type.into()], false), None));
        let box_sumnode = decl("lin_box_sumnode", MemClass::AllocatorNoRead, module.add_function(
            "lin_box_sumnode", ptr_type.fn_type(&[ptr_type.into()], false), None));
        // Stage 6a: lin_box_record retains the sealed struct (writes argmem refcount) → RC
        let box_record = decl("lin_box_record", MemClass::RC, module.add_function(
            "lin_box_record", ptr_type.fn_type(&[ptr_type.into()], false), None));
        // lin_box_function: alloc_tagged, no arg pointer read → AllocatorNoRead
        let box_function = decl("lin_box_function", MemClass::AllocatorNoRead, module.add_function(
            "lin_box_function", ptr_type.fn_type(&[ptr_type.into()], false), None));
        // lin_get_tag: reads (*p).tag (1 byte), null-safe → Reader
        let get_tag = decl("lin_get_tag", MemClass::Reader, module.add_function(
            "lin_get_tag", i8_type.fn_type(&[ptr_type.into()], false), None));
        // lin_unbox_*: pure payload reads, no writes anywhere → Reader
        let unbox_int32 = decl("lin_unbox_int32", MemClass::Reader, module.add_function(
            "lin_unbox_int32", i32_type.fn_type(&[ptr_type.into()], false), None));
        let unbox_int64 = decl("lin_unbox_int64", MemClass::Reader, module.add_function(
            "lin_unbox_int64", i64_type.fn_type(&[ptr_type.into()], false), None));
        let unbox_uint64 = decl("lin_unbox_uint64", MemClass::Reader, module.add_function(
            "lin_unbox_uint64", i64_type.fn_type(&[ptr_type.into()], false), None));
        let unbox_float64 = decl("lin_unbox_float64", MemClass::Reader, module.add_function(
            "lin_unbox_float64", context.f64_type().fn_type(&[ptr_type.into()], false), None));
        let unbox_bool = decl("lin_unbox_bool", MemClass::Reader, module.add_function(
            "lin_unbox_bool", i8_type.fn_type(&[ptr_type.into()], false), None));
        let unbox_ptr = decl("lin_unbox_ptr", MemClass::Reader, module.add_function(
            "lin_unbox_ptr", ptr_type.fn_type(&[ptr_type.into()], false), None));
        // lin_tagged_to_string: allocates + may recurse into complex stringification → Opaque
        let tagged_to_string = module.add_function(
            "lin_tagged_to_string", string_ptr_type.fn_type(&[ptr_type.into()], false), None);
        // Retain / release: adjust refcount, free if zero.
        let string_release = decl("lin_string_release", MemClass::RC, module.add_function(
            "lin_string_release", void_type.fn_type(&[ptr_type.into()], false), None));
        // Reads its kind/value arrays and part strings, allocates, and may fault on overflow → Opaque.
        let string_build_parts = module.add_function(
            "lin_string_build_parts",
            string_ptr_type.fn_type(&[ptr_type.into(), ptr_type.into(), context.i32_type().into()], false), None);
        let array_release = decl("lin_array_release", MemClass::RC, module.add_function(
            "lin_array_release", void_type.fn_type(&[ptr_type.into()], false), None));
        // Writes through both args and frees `fresh`'s old contents → Opaque.
        let array_adopt_contents = decl("lin_array_adopt_contents", MemClass::Opaque, module.add_function(
            "lin_array_adopt_contents", ptr_type.fn_type(&[ptr_type.into(), ptr_type.into()], false), None));
        // Drops the captures, which are memory reachable through the closure but not the closure itself, so `RC`
        // (argument and inaccessible memory only) would let LLVM keep a captured value's count across the call.
        let closure_release = decl("lin_closure_release", MemClass::Opaque, module.add_function(
            "lin_closure_release", void_type.fn_type(&[ptr_type.into()], false), None));
        let tagged_release = decl("lin_tagged_release", MemClass::RC, module.add_function(
            "lin_tagged_release", void_type.fn_type(&[ptr_type.into()], false), None));
        let sealed_array_elem_fault = decl("lin_sealed_array_elem_fault", MemClass::Opaque, module.add_function(
            "lin_sealed_array_elem_fault", void_type.fn_type(&[ptr_type.into(), ptr_type.into()], false), None));
        let tagged_payload_release = module.add_function(
            "lin_tagged_payload_release", void_type.fn_type(&[i64_type.into(), i64_type.into()], false), None);
        let obj_alloc = decl("lin_obj_alloc", MemClass::ObjAlloc, module.add_function(
            "lin_obj_alloc", ptr_type.fn_type(&[i64_type.into()], false), None));
        let sealed_ptr_array_alloc_d = decl("lin_sealed_ptr_array_alloc_d", MemClass::Opaque, module.add_function(
            "lin_sealed_ptr_array_alloc_d", ptr_type.fn_type(&[i64_type.into(), ptr_type.into(), ptr_type.into(), ptr_type.into()], false), None));
        let sumnode_release = decl("lin_sumnode_release", MemClass::Opaque, module.add_function(
            "lin_sumnode_release", void_type.fn_type(&[ptr_type.into(), i64_type.into()], false), None));
        // Typed index-signature map (ADR-026 + numeric-key).
        // lin_map_alloc(hint: i32, key_kind: i32) -> *LinMap — allocs header + order array
        let map_alloc = decl("lin_map_alloc", MemClass::AllocatorNoRead, module.add_function(
            "lin_map_alloc", ptr_type.fn_type(&[i32_type.into(), i32_type.into()], false), None));
        // lin_map_set and the other map stores count what the stored value points at, and release what
        // the slot held: memory no argument points to, so no memory attribute describes them.
        let map_set = decl("lin_map_set", MemClass::Opaque, module.add_function(
            "lin_map_set", void_type.fn_type(&[ptr_type.into(), ptr_type.into(), ptr_type.into()], false), None));
        // lin_map_get_into(map, key, out): rebuilds a homogeneous value into `out` → Opaque
        let map_get_into = module.add_function(
            "lin_map_get_into", ptr_type.fn_type(&[ptr_type.into(), ptr_type.into(), ptr_type.into()], false), None);
        let map_release = decl("lin_map_release", MemClass::RC, module.add_function(
            "lin_map_release", void_type.fn_type(&[ptr_type.into()], false), None));
        // lin_union_force_to_map: may allocate new LinMap, touches TAG_RECORD/MAP/SUMNODE → Opaque
        let map_force = module.add_function(
            "lin_union_force_to_map", ptr_type.fn_type(&[ptr_type.into()], false), None);
        // lin_map_eq: walks both maps → Opaque
        let map_eq = module.add_function(
            "lin_map_eq", i8_type.fn_type(&[ptr_type.into(), ptr_type.into()], false), None);
        // Int-keyed map entry points
        // lin_map_get_int_into(map, key, out): rebuilds a homogeneous value into `out` → Opaque
        let map_get_int_into = module.add_function(
            "lin_map_get_int_into", ptr_type.fn_type(&[ptr_type.into(), i64_type.into(), ptr_type.into()], false), None);
        let map_set_int = decl("lin_map_set_int", MemClass::Opaque, module.add_function(
            "lin_map_set_int", void_type.fn_type(&[ptr_type.into(), i64_type.into(), ptr_type.into()], false), None));
        // lin_map_get_bytes_into / lin_map_set_bytes: byte-slice keyed variants for substring-fusion.
        // get_bytes: writes the caller's `out` → Opaque.
        let map_get_bytes_into = module.add_function(
            "lin_map_get_bytes_into",
            ptr_type.fn_type(&[ptr_type.into(), ptr_type.into(), i32_type.into(), ptr_type.into()], false), None);
        // set_bytes: Writer (mutates map slots; may alloc new LinString on insert).
        let map_set_bytes = decl("lin_map_set_bytes", MemClass::Opaque, module.add_function(
            "lin_map_set_bytes",
            void_type.fn_type(&[ptr_type.into(), ptr_type.into(), i32_type.into(), ptr_type.into()], false), None));
        // upsert_slot_bytes: get-or-insert slot, return raw slot pointer (key@+0, value@+8).
        // Writer: mutates map slots (may alloc new LinString + grow table on first insert).
        // Signature: (map: ptr, key_ptr: ptr, key_len: i32, value_tag: i8, is_new_out: ptr) -> ptr
        let map_upsert_slot_bytes = decl("lin_map_upsert_slot_bytes", MemClass::Opaque, module.add_function(
            "lin_map_upsert_slot_bytes",
            ptr_type.fn_type(&[ptr_type.into(), ptr_type.into(), i32_type.into(), i8_type.into(), ptr_type.into()], false), None));
        let map_upsert_slot = decl("lin_map_upsert_slot", MemClass::Opaque, module.add_function(
            "lin_map_upsert_slot",
            ptr_type.fn_type(&[ptr_type.into(), ptr_type.into(), i8_type.into(), ptr_type.into()], false), None));
        let map_upsert_slot_int = decl("lin_map_upsert_slot_int", MemClass::Opaque, module.add_function(
            "lin_map_upsert_slot_int",
            ptr_type.fn_type(&[ptr_type.into(), i64_type.into(), i8_type.into(), ptr_type.into()], false), None));

        let map_upsert_value_i32 = decl("lin_map_upsert_value_i32", MemClass::Opaque, module.add_function(
            "lin_map_upsert_value_i32",
            ptr_type.fn_type(&[ptr_type.into(), i64_type.into(), ptr_type.into()], false), None));

        let fault_catchable = decl("lin_fault_catchable", MemClass::AllocatorNoRead, module.add_function(
            "lin_fault_catchable", i8_type.fn_type(&[], false), None));

        // lin_sealed_drop_at_zero(ptr, size: i64) -> void — heap-field walk + free after dec→0
        let sealed_drop_at_zero = decl("lin_sealed_drop_at_zero", MemClass::Opaque, module.add_function(
            "lin_sealed_drop_at_zero",
            void_type.fn_type(&[ptr_type.into(), i64_type.into()], false),
            None,
        ));

        let sealed_free = decl("lin_sealed_free", MemClass::ObjFree, module.add_function(
            "lin_sealed_free",
            void_type.fn_type(&[ptr_type.into(), i64_type.into()], false),
            None,
        ));
        let sealed_drop_at_zero_depth = decl("lin_sealed_drop_at_zero_depth", MemClass::Opaque, module.add_function(
            "lin_sealed_drop_at_zero_depth",
            void_type.fn_type(&[ptr_type.into(), i64_type.into(), i32_type.into()], false),
            None,
        ));
        let sealed_release_deep = decl("lin_sealed_release_deep", MemClass::Opaque, module.add_function(
            "lin_sealed_release_deep",
            void_type.fn_type(&[ptr_type.into()], false),
            None,
        ));
        let tagged_slot_release = decl("lin_tagged_slot_release", MemClass::Opaque, module.add_function(
            "lin_tagged_slot_release",
            void_type.fn_type(&[ptr_type.into()], false),
            None,
        ));

        let sumnode_free = decl("lin_sumnode_free", MemClass::ObjFree, module.add_function(
            "lin_sumnode_free",
            void_type.fn_type(&[ptr_type.into(), i64_type.into()], false),
            None,
        ));
        let sumnode_release_depth = decl("lin_sumnode_release_depth", MemClass::Opaque, module.add_function(
            "lin_sumnode_release_depth",
            void_type.fn_type(&[ptr_type.into(), i32_type.into()], false),
            None,
        ));
        let sealed_release_depth = decl("lin_sealed_release_depth", MemClass::Opaque, module.add_function(
            "lin_sealed_release_depth",
            void_type.fn_type(&[ptr_type.into(), i32_type.into()], false),
            None,
        ));
        let sumnode_release_deep = decl("lin_sumnode_release_deep", MemClass::Opaque, module.add_function(
            "lin_sumnode_release_deep",
            void_type.fn_type(&[ptr_type.into()], false),
            None,
        ));

        // lin_record_get_field(sealed_ptr: ptr, key: ptr) -> ptr — owned +1 TaggedVal* for one field
        let record_get_field = module.add_function(
            "lin_record_get_field",
            ptr_type.fn_type(&[ptr_type.into(), ptr_type.into()], false),
            None,
        );

        // lin_record_read_i64(sealed_ptr: ptr, key: ptr) -> i64 — unboxed scalar read, no alloc
        let record_read_i64 = module.add_function(
            "lin_record_read_i64",
            i64_type.fn_type(&[ptr_type.into(), ptr_type.into()], false),
            None,
        );

        let record_read_f64 = module.add_function(
            "lin_record_read_f64",
            context.f64_type().fn_type(&[ptr_type.into(), ptr_type.into()], false),
            None,
        );

        // lin_record_read_ptr_retain(sealed_ptr: ptr, key: ptr) -> ptr — unboxed ptr read, retains
        let record_read_ptr_retain = module.add_function(
            "lin_record_read_ptr_retain",
            ptr_type.fn_type(&[ptr_type.into(), ptr_type.into()], false),
            None,
        );

        define_inline_unbox_bodies(
            context,
            get_tag,
            unbox_int32,
            unbox_int64,
            unbox_uint64,
            unbox_float64,
            unbox_bool,
            unbox_ptr,
        );

        Self {
            map_writes_checked: false,
            string_length,
            string_eq,
            print,
            panic,
            type_fault,
            array_alloc,
            array_push,
            rc_shared_retain,
            array_get,
            int_to_string,
            int_format,
            uint_to_string,
            float_to_string,
            float32_to_string,
            bool_to_string,
            null_to_string,
            alloc,
            box_null,
            box_bool,
            box_int32,
            box_int64,
            box_uint64,
            box_float64,
            box_float32,
            box_str,
            box_map,
            box_array,
            box_sumnode,
            box_record,
            box_function,
            get_tag,
            unbox_int32,
            unbox_int64,
            unbox_uint64,
            unbox_float64,
            unbox_bool,
            unbox_ptr,
            tagged_to_string,
            string_release,
            string_build_parts,
            array_release,
            array_adopt_contents,
            closure_release,
            tagged_release,
            sealed_array_elem_fault,
            tagged_payload_release,
            obj_alloc,
            sealed_ptr_array_alloc_d,
            sumnode_release,
            map_alloc,
            map_set,
            map_get_into,
            map_release,
            map_force,
            map_eq,
            map_get_int_into,
            map_set_int,
            map_get_bytes_into,
            map_set_bytes,
            map_upsert_slot_bytes,
            map_upsert_slot,
            map_upsert_slot_int,
            map_upsert_value_i32,
            fault_catchable,
            sealed_drop_at_zero,
            sealed_free,
            sealed_drop_at_zero_depth,
            sealed_release_deep,
            tagged_slot_release,
            sumnode_free,
            sumnode_release_deep,
            sumnode_release_depth,
            sealed_release_depth,
            record_get_field,
            record_read_i64,
            record_read_f64,
            record_read_ptr_retain,
        }
    }
}

/// Give the trivial `lin_get_tag` / `lin_unbox_*` accessors a module-local body.
///
/// They are one-load functions living in the runtime staticlib, which is linked without LTO, so
/// every boxed read in generated code was a real call that LLVM could neither inline nor see
/// through. Defining them here (internal linkage, `alwaysinline`, so no symbol clashes with the
/// runtime's own export) lets the optimiser fold the loads into the surrounding code. The layouts
/// mirror `TaggedVal` (`#[repr(C)] { tag: u8, payload: u64 }` -> tag @ 0, payload @ 8) and the
/// matching functions in `lin-runtime/src/tagged.rs`; keep them in sync.
#[allow(clippy::too_many_arguments)]
fn define_inline_unbox_bodies<'ctx>(
    context: &'ctx Context,
    get_tag: FunctionValue<'ctx>,
    unbox_int32: FunctionValue<'ctx>,
    unbox_int64: FunctionValue<'ctx>,
    unbox_uint64: FunctionValue<'ctx>,
    unbox_float64: FunctionValue<'ctx>,
    unbox_bool: FunctionValue<'ctx>,
    unbox_ptr: FunctionValue<'ctx>,
) {
    use inkwell::module::Linkage;
    use inkwell::IntPredicate;
    const PAYLOAD_OFF: u64 = 8;
    let b = context.create_builder();
    let ptr_ty = context.ptr_type(AddressSpace::default());
    let i8_ty = context.i8_type();
    let i32_ty = context.i32_type();
    let i64_ty = context.i64_type();
    let always_inline = inkwell::attributes::Attribute::get_named_enum_kind_id("alwaysinline");

    let start = |f: FunctionValue<'ctx>| {
        f.set_linkage(Linkage::Internal);
        if always_inline != 0 {
            f.add_attribute(AttributeLoc::Function, context.create_enum_attribute(always_inline, 0));
        }
        let entry = context.append_basic_block(f, "entry");
        b.position_at_end(entry);
        f.get_nth_param(0).unwrap().into_pointer_value()
    };
    let payload_ptr = |p: inkwell::values::PointerValue<'ctx>| unsafe {
        b.build_gep(i8_ty, p, &[i64_ty.const_int(PAYLOAD_OFF, false)], "payload_p").unwrap()
    };

    // lin_get_tag: null -> TAG_NULL (0), else the tag byte.
    {
        let p = start(get_tag);
        let is_null = b.build_is_null(p, "isnull").unwrap();
        let notnull = context.append_basic_block(get_tag, "notnull");
        let done = context.append_basic_block(get_tag, "done");
        let entry = b.get_insert_block().unwrap();
        b.build_conditional_branch(is_null, done, notnull).unwrap();
        b.position_at_end(notnull);
        let t = b.build_load(i8_ty, p, "tag").unwrap();
        b.build_unconditional_branch(done).unwrap();
        b.position_at_end(done);
        let phi = b.build_phi(i8_ty, "tagphi").unwrap();
        phi.add_incoming(&[(&i8_ty.const_zero(), entry), (&t, notnull)]);
        b.build_return(Some(&phi.as_basic_value())).unwrap();
    }
    // lin_unbox_int32: low 32 bits of the payload word.
    {
        let p = start(unbox_int32);
        let v = b.build_load(i32_ty, payload_ptr(p), "v").unwrap();
        b.build_return(Some(&v)).unwrap();
    }
    // lin_unbox_int64 / lin_unbox_uint64: the payload word.
    for f in [unbox_int64, unbox_uint64] {
        let p = start(f);
        let v = b.build_load(i64_ty, payload_ptr(p), "v").unwrap();
        b.build_return(Some(&v)).unwrap();
    }
    // lin_unbox_bool: null (the `Boolean | Null` null) -> false, else the low byte of the payload word.
    {
        let p = start(unbox_bool);
        let is_null = b.build_is_null(p, "isnull").unwrap();
        let notnull = context.append_basic_block(unbox_bool, "notnull");
        let done = context.append_basic_block(unbox_bool, "done");
        let entry = b.get_insert_block().unwrap();
        b.build_conditional_branch(is_null, done, notnull).unwrap();
        b.position_at_end(notnull);
        let v = b.build_load(i8_ty, payload_ptr(p), "v").unwrap();
        b.build_unconditional_branch(done).unwrap();
        b.position_at_end(done);
        let phi = b.build_phi(i8_ty, "bphi").unwrap();
        phi.add_incoming(&[(&i8_ty.const_zero(), entry), (&v, notnull)]);
        b.build_return(Some(&phi.as_basic_value())).unwrap();
    }
    // lin_unbox_ptr: null -> null, else the payload word as a pointer.
    {
        let p = start(unbox_ptr);
        let is_null = b.build_is_null(p, "isnull").unwrap();
        let notnull = context.append_basic_block(unbox_ptr, "notnull");
        let done = context.append_basic_block(unbox_ptr, "done");
        let entry = b.get_insert_block().unwrap();
        b.build_conditional_branch(is_null, done, notnull).unwrap();
        b.position_at_end(notnull);
        let v = b.build_load(ptr_ty, payload_ptr(p), "v").unwrap();
        b.build_unconditional_branch(done).unwrap();
        b.position_at_end(done);
        let phi = b.build_phi(ptr_ty, "pphi").unwrap();
        phi.add_incoming(&[(&ptr_ty.const_null(), entry), (&v, notnull)]);
        b.build_return(Some(&phi.as_basic_value())).unwrap();
    }
    // lin_unbox_float64: TAG_FLOAT64 (the hot case) reads the f64 bits directly; otherwise
    // TAG_FLOAT32 boxes hold f32 bits (widened exactly) and INTEGER boxes (a whole-number JSON value
    // such as `3`) are converted (signed tags sitofp, unsigned uitofp). Mirrors `tagged.rs`.
    {
        let f64_ty = context.f64_type();
        let f32_ty = context.f32_type();
        let p = start(unbox_float64);
        let func = unbox_float64;
        let tag = b.build_load(i8_ty, p, "tag").unwrap().into_int_value();
        let tag_const = |t: u8| i8_ty.const_int(t as u64, false);
        let pp = payload_ptr(p);
        let bits64 = b.build_load(i64_ty, pp, "bits64").unwrap().into_int_value();
        let d = b.build_bit_cast(bits64, f64_ty, "f64").unwrap().into_float_value();
        let is_f64 = b.build_int_compare(IntPredicate::EQ, tag, tag_const(lin_common::tags::TAG_FLOAT64), "isf64").unwrap();
        let fast_bb = func.get_last_basic_block().unwrap();
        let slow_bb = context.append_basic_block(func, "slow");
        let ret_fast = context.append_basic_block(func, "fast");
        b.build_conditional_branch(is_f64, ret_fast, slow_bb).unwrap();
        let _ = fast_bb;
        b.position_at_end(ret_fast);
        b.build_return(Some(&d)).unwrap();
        b.position_at_end(slow_bb);
        let is_f32 = b.build_int_compare(IntPredicate::EQ, tag, tag_const(lin_common::tags::TAG_FLOAT32), "isf32").unwrap();
        let bits32 = b.build_load(i32_ty, pp, "bits32").unwrap();
        let wide = b
            .build_float_ext(b.build_bit_cast(bits32, f32_ty, "f32").unwrap().into_float_value(), f64_ty, "wide")
            .unwrap();
        let eq_any = |tags: &[u8]| {
            let mut acc = b.build_int_compare(IntPredicate::EQ, tag, tag_const(tags[0]), "e").unwrap();
            for t in &tags[1..] {
                let e = b.build_int_compare(IntPredicate::EQ, tag, tag_const(*t), "e").unwrap();
                acc = b.build_or(acc, e, "or").unwrap();
            }
            acc
        };
        use lin_common::tags::*;
        let is_signed = eq_any(&[TAG_INT8, TAG_INT16, TAG_INT32, TAG_INT64]);
        let is_unsigned = eq_any(&[TAG_UINT8, TAG_UINT16, TAG_UINT32, TAG_UINT64]);
        let from_s = b.build_signed_int_to_float(bits64, f64_ty, "sitofp").unwrap();
        let from_u = b.build_unsigned_int_to_float(bits64, f64_ty, "uitofp").unwrap();
        let r1 = b.build_select(is_unsigned, from_u, d, "r1").unwrap().into_float_value();
        let r2 = b.build_select(is_signed, from_s, r1, "r2").unwrap().into_float_value();
        let r = b.build_select(is_f32, wide, r2, "r").unwrap();
        b.build_return(Some(&r)).unwrap();
    }
}

#[cfg(test)]
mod exported_tests {
    use super::*;

    fn runtime_sources(dir: &std::path::Path, out: &mut String) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                runtime_sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push_str(&std::fs::read_to_string(path).unwrap());
            }
        }
    }

    #[test]
    fn every_declared_runtime_function_is_defined_by_the_runtime() {
        let context = Context::create();
        let module = context.create_module("t");
        let mut runtime = RuntimeFns::new(&context, &module);
        runtime.check_map_writes(&module);
        runtime.check_map_writes(&module);
        let mut sources = String::new();
        runtime_sources(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../lin-runtime/src")), &mut sources);
        let missing: Vec<String> = module
            .get_functions()
            .map(|f| f.get_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("lin_") && !sources.contains(&format!("fn {n}(")) && !sources.contains(&format!("fn {n}<")))
            .collect();
        assert!(missing.is_empty(), "{missing:?}");
    }
}
