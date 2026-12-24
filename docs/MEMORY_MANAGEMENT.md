# Memory Management in Lin

Lin uses **deterministic reference counting (RC)** for all heap-allocated values. There are no GC pauses, no background threads, and no programmer annotations required for the common case. Ordinary refcounts are **non-atomic**; thread safety comes from sharing nothing across threads by default, plus atomic counts for the values reachable from module globals in a program that spawns threads (see "Reference counting under threads"). This document describes the runtime layout, the compiler RC strategy, cycle handling, and the deferred work — as it exists today, not as a roadmap.

The runtime lives in `crates/lin-runtime/src/`; the compiler RC passes live in `crates/lin-ir/src/` and `crates/lin-codegen/src/codegen/rc.rs`.

---

## Heap-allocated representations

Every heap value carries a `u32` refcount as its **first field** (offset 0), so the generic `lin_rc_retain` can bump any of them. Scalars (every `Int*`/`UInt*`/`Float*` family, `Bool`, `Null`) are stored unboxed as LLVM primitives and carry no refcount. Some values of heap types are not on the heap at all (see "Values held outside the heap").

| Representation | Runtime struct | Tag | Releaser |
|---|---|---|---|
| `String` | `LinString` (`string.rs`) | `TAG_STR` (6) | `lin_string_release` |
| array / `T[]` | `LinArray` (`array.rs`) | `TAG_ARRAY` (8) | `lin_array_release` |
| open object / index-map | `LinMap` (`map.rs`) | `TAG_MAP` (20) | `lin_map_release` |
| closure | 56-byte struct (`memory.rs`) | `TAG_FUNCTION` (9) | `lin_closure_release` |
| sealed record (packed) | header + inline fields (`sealed.rs`) | `TAG_RECORD` (25) | `lin_sealed_release{,_self}` |
| unboxed sum node | header + inline payload (`sumnode.rs`) | `TAG_SUMNODE` (21) | `lin_sumnode_release{,_self}` |
| boxed union value | `TaggedVal` (`tagged.rs`) | wraps any tag | `lin_tagged_release` |
| captured `var` cell | header + value (`memory.rs`) | — | `lin_cell_release` |

> **There is no `LinObject`.** Open objects (and typed index-signature containers, ADR-026) are backed by `LinMap`, a SwissTable. Any older reference to a `LinObject` struct or `lin_object_release` is obsolete — the equivalents are `LinMap` / `lin_map_release`. `TAG_OBJECT` (7) is **retired** (no producers; reserved).

### `LinString` (`string.rs`)

```rust
#[repr(C)]
pub struct LinString {
    pub refcount: u32,   // +0
    pub len: u32,        // +4
    pub hash: u64,       // +8   cached `lin_common::hash::hash_word` of data bytes (multiply-fold, ASCII state in bits 48-49); 0 = not yet computed
    pub data: [u8; 0],   // +16  inline UTF-8 bytes
}
```

The 16-byte header (refcount, len, **cached hash**, then inline data) is one allocation. The cached hash makes string-keyed map lookups cheap (compute once, reuse).

### `LinArray` (`array.rs`)

The header is fixed; the meaning of `elem_tag` selects the element storage:

```rust
#[repr(C)]
pub struct LinArray {
    pub refcount: u32,              // +0
    pub elem_tag: u8,              // +4   storage discriminant (see below)
    _pad3: [u8; 3],                // +5
    pub len: u64,                  // +8
    pub cap: u64,                  // +16
    pub data: *mut LinArrayElem,   // +24
    pub elem_stride: u64,          // +32
    pub elem_desc: *const u8,      // +40
    pub elem_named_desc: *const u8,// +48
    pub elem_drop: *const u8,      // +56  generated element-drop loop of a 0xFD record array, or null
}
```

`elem_tag` values:

| `elem_tag` | Storage | Element release |
|---|---|---|
| `0xFF` | **tagged** elements — each a 16-byte `LinArrayElem { tag:u8, _pad:[u8;7], payload:u64 }` (byte-identical to `TaggedVal`) | recurse per element on heap tags |
| a scalar tag (`TAG_INT32`, `TAG_FLOAT64`, `TAG_UINT8`, …) | **flat scalar** — raw `T` elements, no per-element box | none (no pointers) |
| `0xFE` (`SEALED_ARRAY_TAG`) | inline contiguous **sealed-record payloads** (header-less, `elem_stride` apart) | descriptor-walk each slot |
| `0xFD` (`SEALED_PTR_ARRAY_TAG`) | pointer-backed sealed-record elements | the generated `elem_drop` loop (`__dropA_*`) when set, else release each pointer |

Compiled code allocates record arrays as `0xFD` (the compile-time inline form is gone; PERFORMANCE.md § Record arrays); a `0xFE` array is only ever produced by the runtime (the `frozen()` repack, a thread-transfer copy, a detached projection copy), and reads dispatch on the runtime `elem_tag`. An array of a sum type (`S[]`) is a `0xFF` array whose elements are usually `TAG_SUMNODE` node pointers; one that came from `fromJson`, a thread transfer, `Shared`, `groupBy` or `entries` holds them as maps, so a read tests the element's form unless `lin_ir::array_form` proved the array holds only packed nodes (`LIN_VERIFY_ARRAY_FORM=1` compiles the checks back in and aborts when a trusted read misses). All variants share `lin_array_release`, which dispatches on `elem_tag` at drop time. Flat scalar arrays skip element recursion entirely.

### `LinMap` (`map.rs`)

A SwissTable-backed map; the runtime representation behind open objects and `TAG_MAP` containers.

```rust
#[repr(C)]
pub struct LinMap {
    pub refcount: u32,   // +0
    pub len: u32,        // +4   occupied slots
    pub cap: u32,        // +8   table size (power of two)
    pub key_kind: u32,   // +12  KEY_KIND_STRING (0) or KEY_KIND_INT (1)
    pub slots: *mut u8,  // +16  `cap` slots of slot_stride(value_kind) bytes
    pub order: *mut u64, // +24  insertion-order key list (preserves iteration order)
    pub cap_order: u32,  // +32  capacity of `order`
    pub value_kind: u32, // +36  VKIND_UNINIT / VKIND_MIXED / a real value tag (codegen-visible)
    pub ctrl: *mut u8,   // +40  `cap` SwissTable control bytes
    pub key_unsigned: u32, // +48 1 for an unsigned-keyed map (keys display as u64); runtime-only
}
```

`key_kind` may also be `KEY_KIND_DENSE` (2): an integer-keyed map with non-negative keys whose `slots` is a flat value array indexed by the key and whose `ctrl` is a presence bitmap. It spills to a SwissTable (`KEY_KIND_INT`) when a key would grow it past `MAX_DENSE_CAP` (2^20).

`lin_map_release` at rc==0 releases all string keys (when `key_kind == KEY_KIND_STRING`) and all heap-typed values, then frees the `ctrl`, `slots`, and `order` allocations and the header.

### Closure (56 bytes, `memory.rs`)

There is no named `LinClosure` Rust struct; the layout is written by codegen (`make_closure_struct_desc_caps`) and documented in `lin_closure_release`:

```
Offset  Field               Type   Notes
0       refcount            u32    bumped on retain, freed at 0
4       signature id        u32    typed-entry signature (0 = none); see below
8       fn_ptr              ptr    LLVM function: (env_ptr, args...) -> ret
16      env_ptr             ptr    heap env struct, or null for non-capturing
24      env_size            u64    byte-size of env allocation; 0 when env_ptr is null
32      default_descriptor  ptr    static global (default-arg desc), or null; never freed here
40      capture_descriptor  ptr    static global (capture desc, PERFORMANCE.md § Closure captures), or null; never freed here
48      typed_fn            ptr    (env_ptr, T...) -> R, valid when the signature id is non-zero
```

All closures use this uniform 56-byte layout. `fn_ptr` is the boxed entry (`(env_ptr, boxed args...) -> boxed result`), which runtime callers use. A closure whose signature is over scalars and `String` also carries a typed entry at offset 48 and a signature id at offset 4 (a nibble encoding of return then parameter types, `Codegen::closure_sig_id`); a call site whose static function type has that signature compares the id and calls the typed entry with raw arguments, and any other closure takes the boxed entry. A capture-less function value is an immortal read-only global closure (`rc >= IMMORTAL_RC`, null env): building it allocates nothing and retain, release and cross-thread clone are no-ops. An anonymous closure body whose every return boxes one plain scalar returns the scalar itself (`lin_ir::unbox_closure_ret`), so its typed entry is the body. A capturing closure built by `MakeClosure` carries its env in the same allocation, right after the 56-byte header (`env_ptr = closure + 56`, `env_size = 0`); `lin_closure_release` recognises that shape and frees `56 + env bytes` (the env's offset-0 word) in one block, while partial applications and runtime-built closures keep a separate env. The **env struct** is `{ u64 size @0, cap0 @8, cap1 @16, … }` — captured values sit at 8-byte slots starting at offset 8. The **capture descriptor** (a static global pointed to from closure offset 40) is `{ u32 count, u8 kinds[count] }` with one `CAP_*` byte per captured slot; when non-null, the closure *owns* one reference per owning capture, so `lin_closure_release` releases each before freeing the env and the 56-byte struct. The kind bytes are the `CAP_*` codes (`transfer.rs`: string, array, map, closure, tagged box, moved stream, sealed record, sum node); a byte `>= CAP_CELL_BASE` (16) is the env's reference on a captured `var` cell.

### Captured `var` cells (`memory.rs`)

A `var` captured by a closure lives in a refcounted heap cell (PERFORMANCE.md § Captured var cells): `[ u32 refcount | u32 size | u64 kind | value… ]`, allocated by `lin_cell_alloc`; compiled code holds a pointer to the value, 16 bytes in. `kind` is the cell's content kind (`lin_ir::cell_content_kind`), which says how the value is released and how a worker deep-copies it. The creating function owns one reference (dropped by `FreeCell` at scope exit) and each capturing closure env owns another; whoever drops the last one releases the value and frees the cell (`lin_cell_release`). A cell that provably never leaves its function is an `alloca` instead (see below).

### Sealed records and sum nodes

Both are unboxed, descriptor-driven, refcount-first headers of **24 bytes** (`SEALED_HEADER` / `SUMNODE_HEADER`):

- **Sealed record** (`sealed.rs`, `TAG_RECORD`): `[ u32 refcount | u32 size | u64 desc_ptr | inline fields… ]`. `desc_ptr` is a static, codegen-emitted field descriptor (a count plus `KIND_*` codes: `KIND_STRING` 1, `KIND_ARRAY` 2, `KIND_SEALED` 3, `KIND_MAP` 4, `KIND_SUMNODE_FIELD` 5, `KIND_TAGGED` 6; `KIND_SCALAR` 0 is reserved and never appears), or null for a scalar-only record. A `KIND_TAGGED` slot (stage 7, ADR-025) is NOT a pointer: it is a 16-byte inline `TaggedVal { tag, pad, payload }` (8-aligned) holding any `Scalar | Null`, `T | Null`, other union, `AnyVal`, function or opaque-handle field; the descriptor walk releases, retains, freezes and thread-transfers its payload by tag, and a zeroed slot is `TAG_NULL`, so a fresh record starts with every such field `null`. `lin_tagged_slot_read` hands out a fresh +1 box of a slot, `lin_tagged_slot_set` stores a borrowed box (retain new, release old); a concrete scalar, string, array or map is stored inline instead, releasing a heap old payload via `lin_tagged_payload_release`. Compiled construction allocates with the non-zeroing `lin_obj_alloc` and initialises every byte inline (header, field stores, explicit zero for any byte no plain store covers); nothing may read or release the block between the allocation and the last field store. `lin_sealed_release(ptr, size)` walks the descriptor, releases each heap field, then frees; `lin_sealed_release_self(ptr)` reads `size` from the header first.
- **Sum node** (`sumnode.rs`, `TAG_SUMNODE`): `[ u32 refcount | u32 size | u64 desc_ptr | u32 tag | u32 _pad | inline payload… ]` — an inline discriminant `tag` at offset 16. `lin_sumnode_release(ptr, size)` / `lin_sumnode_release_self(ptr)` release the active variant's heap fields via the descriptor, then free. A variant descriptor uses the same codes, with `KIND_SUMNODE` (= 4) for a recursive child node and `KIND_VARIANT_MAP` (7) for a `{ String: T }` map field.

**Generated drop functions.** Where the release site knows the static type, codegen inlines the null/zero/immortal guards and the decrement, and on zero calls an internal `__drop_*` (records) or `__dropS_*` (sum nodes) function generated from the same slot list as the descriptor (`sealed_heap_slots`, `sumnode_variant_heap_slots`). Records release heap fields in descriptor order, sum nodes in reverse; both recurse directly below `MAX_DROP_DEPTH` and hand deeper children to `lin_sealed_release_deep` / `lin_sumnode_release_deep`, so native stack stays bounded. Each generated function first compares the block's header descriptor with the static type's and falls back to the runtime descriptor walk on mismatch, so a value allocated with a different layout than its static type is still dropped by its own descriptor. Values released without a static type (array elements, closure captures, `AnyVal` payloads, thread transfer) use the descriptor walk. The generated path does not feed the `RC_COUNT_ENABLED` release counters; only the runtime walk does.

### `TaggedVal` box (`tagged.rs`)

Union-typed values (`AnyVal`, unresolved `TypeVar`, and any value flowing through a union-shaped slot) are heap-boxed:

```rust
#[repr(C)]
pub struct TaggedVal { pub tag: u8, pub _pad: [u8; 7], pub payload: u64 }  // 16 bytes
```

`payload` is either an inline scalar or a pointer to one of the heap representations above. `lin_tagged_release` releases the inner payload by tag, then frees the 16-byte box.

### Opaque handles

Some tags name opaque runtime handles, not ordinary RC graphs. Every one carries its own refcount: `TAG_PROMISE` (16), `TAG_HANDLE` (17: a thread pool, a worker or a compiled regex, told apart by the handle's first word `HANDLE_KIND_*`) and `TAG_SHARED` (18) are **atomically** refcounted, since they can be reached from several threads; `TAG_STREAM` (19), `TAG_BIGNUM` (22), `TAG_DECIMAL` (23), `TAG_TAR_ENTRY` (24) carry their own box refcounts. Compiled code holds each as a `TaggedVal` box; retain and release go through `lin_tagged_retain` / `lin_tagged_release`, whose tag-specific arms call the handle's own retain/release (`lin_promise_retain`/`_release`, `handle_retain`/`handle_release`, …).

**Promises** (`async_rt.rs`, ADR-041). A `LinPromise` is `{ rc: AtomicU32, inner: Arc<(Mutex<PromiseState>, Condvar)>, handle: Mutex<Option<JoinHandle>> }`, created with `rc = 1` (the creator's reference) by every spawn and combinator (`lin_async_spawn`, `lin_pool_async_one`, `lin_race`, `lin_timeout`, `lin_retry`, a stream's `promise`) and boxed by `lin_box_promise`. The rules:

- **Spawn.** The thunk is borrowed: its env is deep-copied for the worker thread (`transfer_clone_env`), and the caller keeps and releases its own closure. The worker thread holds its own `Arc` on the shared state, not a reference on the `LinPromise`.
- **Await borrows.** `await` (`lin_await_promise`) takes the promise borrowed (`Await => [Borrow] -> Own` in `ownership_verify::intrinsic_conventions`) and returns an independently owned deep copy of the result (`transfer_clone_checked`), so the promise keeps its value and awaiting it again returns the same result. The first awaiter takes the join handle and joins the thread. A thunk that returned a promise is flattened: the inner promise is awaited and the outer box released. A fault becomes a fresh `Error` value.
- **Combinators borrow.** `race`, `timeout` and `parallel` borrow their promise (or array) arguments and return a fresh promise or array; the winning or settled value is deep-copied out.
- **Crossing threads shares.** A promise inside a value that crosses a thread boundary (a thunk's or worker handler's captured env, a `message`/`request` payload, a result) is not copied: `transfer_payload` takes an atomic +1 and the receiving side's copy releases it through the `TAG_PROMISE` arm. Pool and worker handles (`TAG_HANDLE`) cross the same way.
- **Last release.** When the count reaches zero, `lin_promise_release` joins the worker if it has already finished, otherwise detaches it, then frees the `LinPromise`. The resolved value is owned by `PromiseState` and freed when the last holder of the shared state goes, the promise or the worker thread, so a promise dropped unawaited frees its value as soon as the worker publishes it.
- **Pools and workers.** The last release of a pool or worker handle never blocks: a pool sets its queue's shutdown flag and detaches its threads, and a worker is closed without joining (the thread drains its queue, runs the shutdown handler and exits).


### Values held outside the heap

The representation of each IR temp is fixed before ownership insertion (`lin_ir::repr`, `Repr` in `repr.rs`), and several forms of a heap-typed value need no allocation:

| Form | What it is | Decided by |
|---|---|---|
| **Copy record** (`Repr::Copy`) | An all-scalar record or sum (at most 8 fields, `LIN_COPY_MAX_FIELDS`) whose layout no instruction of the program writes, held by value (in storage private to the function) wherever every use only reads it: no header, no refcount, copied (`CopyOut`/`CopyInto`) when it flows on. A function that builds and returns one also gets a `$copy` entry that writes into the caller's storage. | `lin_ir::immut` (whole-program immutability, PERFORMANCE.md § Immutability inference) then `lin_ir::copy` (PERFORMANCE.md § Copy records); `LIN_NO_IMMUT=1` / `LIN_NO_COPY=1` turn them off |
| **Stack record** | A non-escaping all-scalar sealed record built in a reused entry-block `alloca` with an immortal refcount, so any surviving retain/release is a no-op | `lin_ir::escape::analyze` (`MakeObject { stack: true }`) |
| **Stack `var` cell** | A cell whose pointer is only read, written and freed locally | `lin_ir::escape::analyze_cells` |
| **Destination-passed record** | A fresh record with heap fields returned by `f` is built by `f$dps(dest, …)` into the caller's entry-block storage when the caller's result does not outlive the call; its heap fields are still counted | `lin_ir::dps` |
| **Flat nullable** (`Repr::FlatNullable`) | A `Scalar \| Null` temp held as `{ i1 is_null, i64 bits }` | `repr::mark_flat_nullable` |
| **Flat-box pair** (`Repr::FlatBox`) | A union of one fixed-width scalar and one object type (`Int64 \| Error`) held as `{ i8 tag, i64 payload }`; it owns a +1 on the payload only when the tag is not the scalar's. Every function whose parameter or return has such a type uses the pair ABI. | `lin_ir::flat_box` |
| **Immortal static** | String literals, capture-less function values (a read-only global closure, null env), and read-only constant scalar tables (`val t = [31, 28, …]` that is only indexed) emitted as rodata with `refcount >= IMMORTAL_RC` | codegen |

Module globals always hold the uniform boxed representation; a flat temp is boxed when it is stored into one.

---

## Reference counting mechanics

| Function | Behaviour |
|---|---|
| `lin_rc_retain(ptr)` | Increments `*(ptr as *u32)` — generic, works on any RC representation. No-op when the count is `>= IMMORTAL_RC`. |
| `lin_rc_release(ptr)` | Generic decrement (guarded by `IMMORTAL_RC`). |
| `lin_string_release(s)` | Decrements; frees the single allocation at zero. |
| `lin_array_release(arr)` | Decrements; at zero, **recursively releases** heap-typed elements (tags `TAG_STR`, `TAG_ARRAY`, `TAG_MAP`, `TAG_RECORD`, `TAG_SUMNODE`, `TAG_FUNCTION`), or descriptor-walks sealed layouts, then frees header + data. Flat scalar arrays skip recursion. |
| `lin_map_release(map)` | Decrements; at zero, releases string keys and heap-typed values, then frees `ctrl`/`slots`/`order` + header. |
| `lin_closure_release(ptr)` | Decrements; at zero, releases owning captures via the capture descriptor (offset 40), then frees the env (size at offset 24) and the 56-byte struct. |
| `lin_sealed_release{,_self}` / `lin_sumnode_release{,_self}` | Decrement; at zero, descriptor-walk the heap fields of the (active variant of the) record, then free. |
| `lin_tagged_release(p)` | Releases the inner heap value by tag, then frees the 16-byte `TaggedVal` box. |

The recursive release in arrays, maps, sealed records, and sum nodes means **nested structures are freed correctly without compiler assistance** — the compiler only has to balance the *root* reference.

### `IMMORTAL_RC` — the immortality sentinel

```rust
pub const IMMORTAL_RC: u32 = 0x8000_0000;   // string.rs
```

A node whose refcount is `>= IMMORTAL_RC` is **immortal**: every retain and release path (`lin_rc_retain`/`lin_rc_release`, `lin_string_release`, `lin_array_release`, `lin_map_release`, `lin_sealed_release`, `lin_sumnode_release`, and the direct bumps in `retain_tagged_payload`) checks the sentinel first and becomes a no-op. This is used for interned string literals, the immortal statics above, and `frozen` graphs (see threads section) — the count is never written, so concurrent reads of it are race-free.

Every refcount word with the sign bit set is non-plain: exactly `IMMORTAL_RC` is frozen, and `SHARED_FLAG | count` (`SHARED_FLAG = 0xC000_0000`) is a value reachable from a module global in a thread-spawning program, whose count changes atomically (threads section). A plain count is positive, so the fast path of every retain and release is a single signed test; inline sequences emitted by codegen branch to the out-of-line runtime path only for a non-plain word.

---

## Compiler RC strategy

RC is inserted, optimised, and lowered entirely through the **LinIR pipeline**, the sole lowering path. The driver is `compile_once` in `lin-compile/src/lib.rs`; the post-lowering pass list is `lin_ir::pipeline::run` (`lin-ir/src/pipeline.rs`), which runs on the entry module and on every imported module (stdlib included) in the same order.

```
TypedModule (per module)
  → lit_erase::erase_int_lit_unions            : integer-literal unions become Int32 (PERFORMANCE.md § Literal-union erasure; LIN_NO_LIT_ERASE=1 skips)
  → monomorphize + sink_pure_val + lower       : flat IR with no RC instructions (lower_entry_module_with_imports,
                                                 lower_import_module_with_imports)
  → union_roundtrip, dead_union_result         : cancel narrow-then-rebox pairs, drop unused boxed join results
  → ownership_verify::infer_conventions        : per-param / per-return ownership conventions
  → repr::run, repr::mark_flat_nullable,       : representation of every temp, settled before any ownership pass
    flat_box::mark_flat_box
whole program, once every module is lowered:
  → immut (immutability_facts)                 : record layouts no instruction writes (PERFORMANCE.md § Immutability inference)
  → copy::run over all modules                 : by-value Copy records (PERFORMANCE.md § Copy records)
  → box_shell::whole_program_alias_facts       : which functions may return an alias of a union parameter
then lin_ir::pipeline::run, per module:
  → box_shell::resolve_guarded_shell_frees     : guarded box-shell frees that provably cannot alias become plain frees
  → rc_insert::run                             : derives every Retain/Release/CloneBox/shell free (sole RC source)
  → rc_elide::elide_rc                         : liveness-driven removal of redundant pairs
  → dps::run                                   : destination-passing entries for fresh records
  → escape::analyze, escape::analyze_cells     : stack records and stack var cells
  → redundant_read                             : reuse a repeated Index/FieldGet within a block
  → box_unbox_elide                            : cancel a scalar boxed into a union and unboxed again
  → unbox_closure_ret                          : scalar-returning closures return the raw scalar
  → bounds_elide                               : proven-in-bounds flat array reads
  → substr_map_fuse, getset_map_fuse           : fused map probes
  → repr::assert_flat_nullable
  → rc_verify::verify_if_enabled               : LIN_VERIFY_RC only; never mutates the IR
  → compile_module_from_ir / finish_import_from_ir (lin-codegen) : each Retain/Release → a repr-dispatched release
```

Every stage runs on every build; the only switches are the debugging ones named here (`LIN_NO_LIT_ERASE`, `LIN_NO_IMMUT`, `LIN_NO_COPY`) and the verification gates (`LIN_VERIFY_RC`, `LIN_VERIFY_IMMUT`, `LIN_VERIFY_ARRAY_FORM`). `PassSet::IMPORTED` differs from `PassSet::ENTRY` only in `callers_visible: false`: an import's exported functions are also called from other modules, so `bounds_elide` does not derive argument facts from the calls it can see. Codegen consults `lin_ir::array_form` to skip the form check on sum-array reads it proved safe. A module that `rc_insert` cannot fully model (an *untaken* obligation) stops the build with an internal compiler error.

### Lowering (`lin-ir/src/lower`) and the ownership pass (`lin-ir/src/rc_insert.rs`)

The lowerer emits no reference counting (PERFORMANCE.md § Ownership insertion; a `debug_assert` in `FuncBuilder::emit` enforces it). The scope-frame model it used to run (`scope_owned`, `register_owned`, `pop_scope_releasing_keep`, `transfer_into_container`, `release_owned_for_tail_call`, `retain_borrowed_tail_args`) is deleted. `rc_insert` derives every RC instruction from what each definition gives the function and what each use does with its operand. It works per alias class, Perceus style. A value it does not model (an *untaken* class) is an internal compiler error that names the function, the type and the reason. There is no fallback, and `scripts/rc-untaken-check.sh` keeps the corpus at zero. See `docs/COMPILER.md` (Ownership insertion pass) for the model.

Self tail calls follow the same protocol. `rc_insert` lists the parameter slots whose class it takes (`tco_exact_slots`) and the tail arguments that carry their own +1 (`TailCall::fresh`). Codegen keeps an ownership flag only for those slots. The flag says whether the loop owns the slot's current value, which is released on the next back-edge or at loop exit.

**RC-related IR instructions** (`lin-ir/src/ir.rs`):

| Instruction | Meaning |
|---|---|
| `Retain { val, ty }` | increment refcount |
| `Release { val, ty }` | decrement; free at zero |
| `CloneBox { dst, src, ty }` | clone a boxed `TaggedVal*` (fresh +1 box copying tag+payload, retaining the inner heap value) |
| `FreeBoxShell { val }` | free *only* the 16-byte box shell, not the inner payload (transient boxes) |
| `FreeBoxShellIfDistinct { val, other }` | free the box shell only if `val != other` (loop element box that may alias a callback return) |
| `ReleaseIfDistinct { val, other }` | full release of a `TaggedVal*` only if distinct from `other` |
| `ReleaseRawIfDistinct { val, other, ty }` | type-aware raw (non-tagged) release guarded by pointer inequality (e.g. a `reduce` accumulator identity guard) |

### Codegen (`lin-codegen/src/codegen/rc.rs`)

`Retain`/`Release` are lowered to runtime calls dispatched on the value's **physical representation** (`emit_release_repr`), not just its static type — so a sealed packed record, a packed sealed array (`0xFD`, or a runtime-produced `0xFE`), a `SumNode`, a nullable `SumNode` (`S | Null`, PERFORMANCE.md § Nullable sums: `lin_sumnode_release`, null-safe), a nullable-record, a plain map, and a boxed union each get the correct releaser. Non-packed reprs fall back to the type-based `emit_release` (string → `lin_string_release`, array → `lin_array_release`, sealed-scalar object → sealed releaser, other object/map → `lin_map_release`, closure → `lin_closure_release`, union/TypeVar/stream/promise/opaque → `lin_tagged_release`).

---

## Perceus elision (RC elision pass)

`lin-ir/src/rc_elide.rs` implements a conservative approximation of the Perceus algorithm (Reinking et al., PLDI 2021), backed by the backward-dataflow liveness in `lin-ir/src/liveness.rs` (`Liveness::compute`, per-instruction live sets — actively used, not dead code).

For each `Retain { val }` the pass searches for a matching `Release { val }` and removes both when the value is provably never shared between them:

1. **Same-block.** Pair a `Retain` with the first unclaimed `Release` of the same temp later in the block; require `path_has_no_interference` between them (no calls, heap allocations, aliasing releases, or escapes) and that the Release is the temp's **last use** (`release_is_last_use` — the temp is not in `live_out` after it).
2. **Cross-block.** When no same-block release exists, `find_paired_release_cross_block` walks the **immediate post-dominator (idom) chain** from the retain block to fixpoint (every block on the chain post-dominates the origin by construction; there is no fixed block cap). It then verifies the path is clean in all three segments — the retain-block tail after the `Retain`, every intermediate block (`block_is_clean_for`), and the release-block prefix before the `Release` — checks `post_dominates(release_block, retain_block)` (the Release is reached on every path), and applies the same last-use liveness gate.

**Deferred (not implemented):**
- **Uniqueness / direct-free** (a `FreeDirect` instruction that skips the decrement check when a value is proven uniquely owned) — the core Perceus optimisation, not yet present.
- **Perceus reuse / FBIP** (`MakeReuse`/`AllocReuse` IR + `lin_reuse_token`/`lin_alloc_with_reuse` runtime, reusing a uniquely-owned destroyed value's memory for a same-shaped allocation — e.g. `map`/`filter` chains).

---

## Cycle handling

Lin uses **pure reference counting with no cycle detection**. Reference cycles between heap objects leak memory. This is a documented design decision (ADR-023). Records, arrays and maps are mutable reference values, so a field or element write can close a cycle (`a["next"] = a`, or two records pointing at each other); `Shared<T>` boxes can also reference each other. A value only ever built bottom-up and never written afterwards cannot be part of a cycle.

**Recommended practice:** avoid long-lived cycles; if unavoidable (e.g. a graph), break them explicitly before the data becomes unreachable (set the back-edge field to `Null`).

**Future options (not implemented):**
- **Weak references** — a `Weak<T>` type that does not increment the count and reads as `Null` once the last strong reference is gone (needs a tombstone flag in the header and a new type in `lin-check`).
- **ORC-style trial deletion** — track potential cycle roots and periodically trial-delete (à la Nim ORC), gated behind a flag.

---

## Reference counting under threads (async / concurrency)

Ordinary refcounts are **non-atomic** — plain `u32` words, and retain/release are plain `+= 1` / `-= 1` (the `rc_inc!` / `rc_dec_then!` macros in `string.rs`). Real OS-thread concurrency (spec §24, ADR-041/043/044/030) keeps that hot path free by **never sharing ordinary mutable heap values across threads**. Four mechanisms cover every cross-thread case:

1. **Transfer by deep copy (Option C) — the default.** When a value crosses a thread boundary (a thunk's captured `val`s, or a transferable result handed back through a promise) it is **deep-copied** so each thread owns a private, disjoint object graph (`lin_transfer_clone`, `transfer_clone_env` in `transfer.rs`). Nothing is shared, so non-atomic RC stays sound; the boundary-crossing set is exactly the transferable types (JSON-shaped, acyclic — enforced by the checker), so the copy is total and bounded. The closure env carries a codegen-emitted **capture descriptor** (one `CAP_*` byte per slot — `CAP_NONE`/`CAP_STR`/`CAP_ARRAY`/`CAP_OBJECT`/`CAP_CLOSURE`/`CAP_TAGGED`/`CAP_MOVE`/`CAP_SEALED`/`CAP_SUMNODE`, and `CAP_CELL_BASE + kind` for a captured `var` cell) so the runtime knows which env words are heap pointers to deep-copy. A thunk whose env transitively captures a non-transferable value (a `CAP_CLOSURE` whose own env is not transferable, or a moved resource) fails the `env_is_transferable` check and runs **inline** on the calling thread — a sound, no-parallelism fallback (still inside the fault boundary).

2. **`Shared<T>` — opt-in shared *mutable* state (ADR-043).** A `SharedBox` (`shared.rs`) of `{ rc: AtomicU32, inner: RwLock<…> }`: only the box's refcount is **atomic**, and the inner graph keeps ordinary non-atomic RC because it is only ever reachable while a lock is held. Every value enters by deep copy (`shared`/`set`) and leaves by deep copy (`get`/`withLock`), so no live reference escapes the lock. The transfer copy path **shares** a `Shared` box by an atomic refcount bump (the nesting rule), never copies through it.

3. **`Frozen` — opt-in shared *read-only* state (ADR-044).** `lin_freeze(v)` (`frozen.rs`) deep-seals the graph **immortal** (saturates every node's refcount to `IMMORTAL_RC`, recursively over strings/arrays/maps/sealed records/sum nodes), reusing the interned-string immortality trick generalised to a whole graph, and returns `v` with its plain type. The `IMMORTAL_RC` guard makes retain/release no-ops on frozen nodes, so a read-only function's existing non-atomic RC runs correctly on a value shared by N threads — no recompilation, no lock, no atomics. The transfer path shares frozen nodes **by reference** (zero-copy). Immortal ⇒ never freed: `frozen` is for load-once, program-lifetime data; freezing in a loop leaks. (Compile-time read-only enforcement — the `Frozen<T>` type + mutation-inference coercion — is deferred. A statically typed write into a frozen value is performed in place, and a value stored into a frozen container is immortalised on the way in; only a runtime-keyed field write on a frozen record or sum node faults: `cannot assign a field of a frozen value`.)

4. **Module globals — atomic counts in a second runtime flavour (#673).** A top-level `val` is read by every thread. `lin build` links `liblin_runtime_shared.a` (crate `lin-runtime-shared`: the same sources built with feature `shared-rc`) instead of `liblin_runtime.a` when any module of the program contains a thread-spawning intrinsic call (`Intrinsic::spawns_threads`: `async`, `parallel`, `race`, `timeout`, `retry`, `threadPool`, `worker`, `serve`, a stream `promise`), and fails to link rather than fall back when that archive is missing (`LIN_RUNTIME_LIB_SHARED` overrides it). In such a program codegen calls `lin_enable_store_sealing` at the start of `main` and `lin_immortalize` after storing each top-level `val`, and every inline retain/release tests for `SHARED_FLAG`. `lin_immortalize` promotes the graph to shared counts (`SHARED_FLAG | count`, changed with atomic add/sub, freed when the count reaches zero), and a value stored later into a shared map, array or record is promoted on the way in (`lin_seal_stored`, `immortalize_stored`). The plain flavour has none of these paths (its `lin_immortalize` saturates the graph to `IMMORTAL_RC`), so a program that never spawns a thread pays nothing; the shared paths cost about 4% on refcount-heavy single-threaded code. Worker transfer deep-copies a shared graph like any other writable one; only frozen values are shared by reference. See `docs/COMPILER.md` ("Runtime flavours").

**Catchable faults.** A runtime fault (`runtime_fault` in `fault.rs`) branches on a thread-local async-boundary depth (`ASYNC_DEPTH`): inside an async boundary it `panic!`s and unwinds to the boundary's `catch_unwind` (`with_async_boundary`), becoming an `Error` at `await` (spec §24.2.2); outside, it keeps the top-level `process::exit(1)` (spec §20.1). Worker message handlers and the `serve` handler run inside the same kind of boundary. The faulting runtime functions and the thunk-call transmutes are `extern "C-unwind"`, and codegen drops `nounwind` from user functions whenever any module of the program references a concurrency intrinsic (`Codegen::set_uses_async`) so the unwind can cross back through Lin frames. See ADR-041.

**A caught fault releases what the unwound frames own (#439).** The unwind is a Rust panic travelling through compiled Lin frames. In a program that can reach a boundary which catches faults (`lin_ir::ir::program_catches_faults`: a thread-spawning intrinsic is reachable from the entry module's top level, or, when built with `LIN_SANITIZE`, the guard `std/test` puts around each test body; merely importing a library that has one does not count), every instruction that can reach a runtime fault emits its calls as an LLVM `invoke` whose unwind edge goes to a cleanup block, and the block releases the references the frame still holds at that point (then `resume`s the unwind to the boundary's `catch_unwind`, using the runtime's `rust_eh_personality`). The set of references comes from the exact ownership model (`rc_exact::unwind_cleanup_sets`): the held counts of each alias class around the instruction (the smaller of the counts before and after it, so a consumed or newly retained reference is never over-released), plus a box shell the frame still owns; borrowed parameters are the caller's and are not released. The exact model gives a sum node no count, so the references to sum nodes, and to a box a node was converted into, come from a second pass over the same IR (`lin_ir::sum_unwind`, #1016): it counts them with the ownership insertion pass's own tables (an owned definition and a `Retain` add one, a `Release` and a consuming use take one), and names a class only when its count is never negative, agrees on every path into a block and is zero at every exit. Any other class is left out and leaks on unwind, so the failure mode of the pass is a leak, never a double free. A function with a self tail call that stores a fresh argument has a cleanup block at every instruction that can fault, because the block also releases the parameter slots the loop owns (the same release its exits perform). Only calls to functions that can unwind get an `invoke`: the runtime functions declared `extern "C-unwind"` (listed by `lin-codegen`'s `build.rs`, which the `unwind_abi` test keeps complete) and Lin functions; other runtime calls stay plain calls. Cleanup blocks are shared between instructions that hold the same references and are removed when no `invoke` reaches them. The boxed-ABI wrapper of a closure body (`__cls_wrapb_*`) and the wrapper of a partial application (`__papp_ir_*`) own the arguments they project out of their boxes, and release them when the body unwinds (`Codegen::with_unwind_cleanup`). An element store consumes the value it stores, so its own cleanup set leaves the value out; the bounds check that runs ahead of the store releases it (`UnwindRelease::before_consume`, `Codegen::with_unwind_before_consume`), since a store past the end faults before taking anything. An indirect closure call releases the argument boxes it made (`with_arg_boxes_unwind`). The other frames codegen emits by hand rather than lowering from IR (the sum projectors) have no cleanup. A program with no such boundary has no cleanup blocks. A test build without a sanitiser is one: what a test held when it faulted is released when the test process ends. Values a callee owns when it faults are the callee's cleanup (a runtime function that takes ownership releases its argument before faulting, e.g. `lin_array_set_owned`). `LIN_UNWIND_PADS=1` emits the cleanup for every program so the whole test corpus exercises it.

Atomic-RC-everywhere (Option A) and copy-on-write were rejected (ADR-041) — they tax the non-threaded hot path; the shared flag of mechanism 4 is confined to module-global values and to the second runtime flavour for the same reason. **TSan** is the right tool for the RC-race class (CI runs the runtime unit tests of both flavours under it); **ASan** covers leaks/use-after-free across the transfer + box machinery (see "Testing approach").

---

## Testing approach

- Run `cargo build --workspace && cargo test --workspace` after changes (build first — the integration tests invoke `target/debug/lin` as a subprocess, so a stale binary causes spurious failures).
- **Static ownership verifiers** (compile time, no instrumentation). `LIN_VERIFY_RC=1` runs the RC-balance verifier (`rc_verify.rs`) over the final IR and reports; `LIN_VERIFY_RC=strict` fails the build on an imbalance. `LIN_VERIFY_RC=exact` adds the exact ownership verifier (`rc_exact.rs`, PERFORMANCE.md § Exact ownership verifier), which counts the references each function holds per temp and path and fails on a leak, an over-release, a consume of a borrowed reference or a use after release (`exact-report` only reports; triaged findings are listed in `rc_exact::KNOWN_FINDINGS`). CI runs both over the stdlib, example and test corpus, and `scripts/rc-untaken-check.sh` keeps the count of classes `rc_insert` cannot model at zero.
- **AddressSanitizer with leak detection.** Build the instrumented runtime once with `scripts/build-asan-runtime.sh` (it builds both runtime flavours), then compile with `LIN_SANITIZE=address`: every generated function gets `sanitize_address`, the LLVM asan pass runs, and the link uses clang `-fsanitize=address` against that runtime (a missing ASan runtime fails the build). Run with `ASAN_OPTIONS=detect_leaks=1` to fail on any value the generated code never releases. CI runs the integration suite, the adversarial suite and the stdlib/example suites this way, plus the `lin-runtime` / `lin-runtime-shared` unit tests under `-Zsanitizer=address`.
- **Leak-count runtime.** `scripts/build-leakcount-runtime.sh` builds a runtime (`--features leak-count`) whose counting allocator prints `LEAK_COUNT: live_allocs=… live_bytes=… total_allocs=…` at exit; select it with `LIN_RUNTIME_LIB=<that .a>`. Tests compare two runs (for example 600 vs 1200 iterations) so program-lifetime allocations cancel out. The leak-oracle tests skip when the archive is missing unless `LIN_REQUIRE_LEAKCOUNT_RUNTIME=1` is set, as it is in CI; the harness rebuilds a stale archive (its stamp covers the runtime sources).
- **Immutability check.** `LIN_VERIFY_IMMUT=1` makes every field write check at run time that its record layout is not one `lin_ir::immut` declared immutable; `=force` claims every layout immutable, to show the check fires.
- **Unwind cleanup.** `LIN_UNWIND_PADS=1` emits the fault-unwind cleanup blocks for every program, so the whole corpus exercises them.
- Use `LIN_EMIT_IR=1` to inspect the emitted LLVM IR, and `LIN_DUMP_FINAL_IR=<name substring>` to print the final lowered IR of matching functions, to confirm retain/release placement.
- Ownership unit tests live in `rc_insert_tests.rs` and `rc_elide.rs`; end-to-end RC and leak tests in `crates/lin/tests/integration_topics/`.

---

## Reading list

- Reinking et al., "Perceus: Garbage Free Reference Counting with Reuse", PLDI 2021 — foundation for the elision (and the deferred reuse) pass.
- Nim ARC/ORC documentation — model for destructor injection and trial-deletion cycle collection.
- `docs/DECISIONS.md` — ADR-023 (RC over tracing GC), ADR-041/043/044 (threads: copy-by-default and promises, `Shared<T>`, `frozen`), ADR-026 (typed index-signature maps).
- `docs/PERFORMANCE.md` — § Closure captures (closures own their captures; capture descriptors), § Record arrays (no compile-time inline record arrays), § Captured var cells, § Ownership insertion, § Exact ownership verifier, § Immutability inference, § Copy records, § Literal-union erasure.
- `docs/COMPILER.md` — the ownership insertion pass, and the plain / shared-refcount runtime flavours.
- `lin-ir/src/pipeline.rs` — the pass list; `rc_insert.rs`, `rc_elide.rs` / `liveness.rs`, `rc_exact.rs`, `rc_verify.rs`, `escape.rs`, `dps.rs`, `immut.rs`, `copy.rs`, `flat_box.rs`, `repr.rs`.
- `crates/lin-runtime/src/` — `string.rs`, `array.rs`, `map.rs`, `sealed.rs`, `sumnode.rs`, `tagged.rs`, `memory.rs`, `transfer.rs`, `shared.rs`, `frozen.rs`, `fault.rs`; `crates/lin-runtime-shared` builds the same sources with `shared-rc`.
