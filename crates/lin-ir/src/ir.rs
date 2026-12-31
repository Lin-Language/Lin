//! Flat 3-address IR for Lin, between TypedExpr and LLVM codegen.
//!
//! Design principles:
//! - No nested expressions: every sub-expression result is named as a Temp.
//! - No phi nodes: merge-points use explicit Copy instructions to pre-allocated temps.
//! - RC operations are explicit: Retain/Release instructions for strings, arrays, objects.
//! - Liveness analysis and RC elision operate on this representation before LLVM codegen.

use std::collections::HashMap;
use lin_check::types::Type;
use lin_parse::ast::BinOp;

/// Identity for temporaries (SSA values within a function).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Temp(pub u32);

/// Identity for basic blocks within a function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

/// Identity for functions within a module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FuncId(pub u32);

/// Compile-time constant values.
#[derive(Debug, Clone)]
pub enum Const {
    Int(i64, Type),
    Float(f64, Type),
    Bool(bool),
    Null,
    /// String literal: pointer to a heap-allocated LinString.
    Str(String),
}

/// How an operand of [`Intrinsic::ListJoined`] is cut from its list. The discriminants are the
/// runtime's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListRange {
    Whole = 0,
    Take = 1,
    Drop = 2,
    Slice = 3,
    /// There is no such operand.
    Absent = 4,
}

/// Known runtime operations that map 1:1 to lin-runtime functions.
// Note: not `Eq` — `FromJson(Box<Type>)` carries a `Type`, which is only `PartialEq`.
/// What a `FromJson` argument is (`json_source_fuse`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JsonSource {
    /// A parsed value.
    Value,
    /// The path of a JSON file: `lin_read_json_typed`.
    File,
    /// JSON text: `lin_parse_json_typed`.
    Text,
    /// The result of a `JsonHold`: `lin_json_held_decode`.
    Held,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Intrinsic {
    Print,
    /// A boxed union with some of its numbers held as another type, as a new box; the value is
    /// `lin_check::compat::number_retags`.
    Retag(u64),
    /// A new list of `args[0]`'s items, each retagged as [`Intrinsic::Retag`] does.
    RetagList(u64),
    ToString,
    Length,
    Push,
    Concat,
    /// The return of a record the function may hold on its own stack: a heap copy of a stack record,
    /// otherwise the record, retained (`escape::analyze`).
    ReturnRecord,
    /// `readJson` (`file`) or the parse of a string, keeping the checked text in place of the tree
    /// (`lin_json_hold_file`, `lin_json_hold_text`). `names` are the fields its tests ask for.
    JsonHold { file: bool, names: Vec<String> },
    /// Turns a held value into the parsed tree, in place (`lin_json_unhold`).
    JsonUnhold,
    /// `append(list, item)`: a new list, or `list` extended (`codegen/spread_reuse.rs`).
    ArrayAppend,
    /// `prepend(list, item)`, with the ownership of `ArrayAppend`.
    ArrayPrepend,
    /// `concat(a, b)` of two lists, boxed: a new list, or `a` extended.
    ArrayConcat,
    StringConcat,
    /// Single-allocation multi-part string build: `lin_string_build_n(parts_ptr, n)`.
    /// All `n` input parts are BORROWED (read-only). Returns a fresh +1 string.
    StringBuildN,
    StringLength,
    StringEq,
    StringRelease,
    ArrayAlloc,
    ArrayPush,
    ArrayGet,
    ArrayLength,
    ArrayRelease,
    FlatArrayAlloc(FlatElemKind),
    FlatArrayPush(FlatElemKind),
    /// `(arr, i, val)`: store slot `i` of a flat array below its capacity, leaving the length alone.
    FlatArrayWrite(FlatElemKind),
    /// `(arr, len)`: publish the slots `FlatArrayWrite` filled.
    FlatArraySetLen,
    /// `(arr) -> Bool`: whether the buffer is packed with this element kind.
    FlatArrayIsPacked(FlatElemKind),
    /// Whether a list holds packed records, rather than tagged values.
    ArrayIsRecords,
    /// `(arr) -> Bool`: whether a list holds its packed records by pointer.
    ArrayHoldsRecordPointers,
    /// `(arr, start, end) -> T[]`: a fresh list of `arr[start..end]`, bounds clamped, sharing the elements.
    ListCopy,
    /// The overlapping windows of width `args[1]` (at least 1) of the list `args[0]`, each a copy.
    ListWindows,
    /// `(arr) -> T[]`: a fresh list of `arr`'s elements last to first.
    ListReversed,
    /// `(a, n, m, b, n2, m2)`: a fresh list of a range of `a` followed by one of `b`, optionally reversed.
    ListJoined { first: ListRange, second: ListRange, reversed: bool },
    /// `(map, keys) -> map`: the map without the entries under `keys`. The first map itself, with the
    /// keys removed, when nothing else holds it.
    MapOmit,
    /// `take`, `drop` or `slice` as a view of the source's elements, for a list that is only read and
    /// outlives no write (`lin_list_view`). Arguments: the list and two `Int32` bounds.
    ListView { range: ListRange },
    /// `(arr, i)`: element `i` unboxed, whether or not the buffer is packed with this kind.
    FlatArrayGetChecked(FlatElemKind),
    /// Fault as an out-of-range list index does unless `args[0]` is a position in a list of length
    /// `args[1]` (both `Int64`).
    CheckIndex,
    FlatArrayGet(FlatElemKind),
    ObjectAlloc,
    ObjectSet,
    ObjectGet,
    ObjectHas,
    ObjectEq,
    BoxNull,
    BoxBool,
    BoxInt32,
    BoxInt64,
    BoxFloat64,
    BoxStr,
    BoxObject,
    BoxArray,
    BoxFunction,
    GetTag,
    UnboxInt32,
    UnboxInt64,
    UnboxFloat64,
    UnboxBool,
    UnboxPtr,
    TaggedToString,
    IntToString,
    FloatToString,
    BoolToString,
    NullToString,
    Alloc,
    Panic,
    // Object/array mutation + dynamic helpers exposed to stdlib as `lin_*` builtins.
    // These dispatch on argument runtime types (flat/tagged, boxed/concrete) and box
    // value arguments to TaggedVal* where the runtime expects AnyVal, mirroring the AST
    // path's special-case handlers. Used by std/array, std/object, std/hash.
    ObjectSetDyn,
    ArraySetDyn,
    /// `removeAt`/`pop`: release the element at a position (from the end when negative) and close the
    /// gap; nothing when out of range.
    ListRemoveAt,
    /// The position an `insertAt` index names; a fault outside the list.
    ListInsertIndex,
    /// Move a list's last element to a position, moving those from there up one.
    ListMoveLast,
    Keys,
    ValueKey,
    ToJson,
    ArrayAllocate,
    ArrayAllocateFilled,
    // Concurrency / process intrinsics (see std/async). In this runtime async is
    // effectively synchronous: a thunk runs immediately and its result is wrapped in a
    // promise; await unwraps it.
    Async,
    /// `Async` of a thunk that is released by the next instruction.
    AsyncLast,
    Await,
    /// `Await` of a promise that is released by the next instruction.
    AwaitLast,
    Exit,
    // Remaining async/worker family (value-input ports of compile_async_intrinsic). Used by
    // std/async. In this synchronous runtime: parallel runs each thunk and collects results;
    // race/timeout/retry are simplified (return/await the given promise); the worker family
    // maps to lin_worker_* runtime calls.
    Parallel,
    Race,
    Timeout,
    Retry,
    ThreadPool,
    Worker,
    /// HTTP server (`serve`, spec §25.5). `serve(handler, port)` → `lin_serve(h_fn, h_env,
    /// h_has, port)`. Blocks forever; the handler is invoked once per request.
    Serve,
    /// `deepClone(v)`: a copy sharing nothing that can change.
    DeepClone,
    /// `shallowClone(v)` of a value whose kind is known only at run time.
    ShallowClone,
    // Shared<T> — opt-in shared mutable state (ADR-043 §2.3.1). shared(v) boxes a private copy;
    // get/set/withLock are the only accessors (copy out / copy in / locked in-place mutate).
    SharedNew,
    SharedGet,
    SharedSet,
    SharedWithLock,
    // Frozen<T> — opt-in shared read-only state (ADR-044 §2.3.2): deep immortal seal of a graph.
    Freeze,
    Request,
    /// `Request` of a message that is released by the next instruction.
    RequestLast,
    Message,
    /// `Message`, likewise.
    MessageLast,
    Close,
    // Stream<T> — opaque, effectful, fallible pull-source owning an OS resource (streams brief,
    // ADR-046). `StreamOpen` opens a file source → `Stream<UInt8[]> | Error`; `StreamRead` pulls
    // the next chunk → `UInt8[] | Null | Error` (Null = EOF); `StreamClose` closes the resource
    // (idempotent). Dispatch is modelled on the `Shared*` family.
    StreamOpen,
    StreamRead,
    StreamClose,
    // Lazy adapters (Stage 4): each builds a new Stream node over an upstream Stream. map/filter
    // carry a transform closure (called boxed-in/boxed-out); take/chunks carry an Int count.
    StreamMap,
    StreamFilter,
    StreamTake,
    StreamLines,
    StreamChunks,
    // Net-new lazy adapters (std/iter unification Stage 3): drop/takeWhile/dropWhile/flatMap/
    // flatten/concat. drop carries an Int count; takeWhile/dropWhile/flatMap carry a closure;
    // flatten takes only the stream; concat takes TWO streams (both retained, both closed).
    StreamDrop,
    StreamTakeWhile,
    StreamDropWhile,
    StreamFlatMap,
    StreamFlatten,
    StreamConcat,
    // Enrichment lazy adapters + infinite sources (iter-combinators proposal). sliding carries an
    // Int width; pairwise/dedup take only the stream; intersperse carries a boxed separator value;
    // zipWith carries a boxed `b` array + a closure. count/repeat/cycle are SOURCES (no upstream):
    // count takes two i64s, repeat a boxed value + i64 count, cycle a boxed array.
    StreamSliding,
    StreamPairwise,
    StreamIntersperse,
    StreamDedup,
    StreamZipWith,
    StreamCount,
    StreamRepeat,
    StreamCycle,
    // Streaming compression byte-adapters (std/compress): each takes ONE Stream<UInt8[]> and
    // returns a new Stream<UInt8[]> that (de)compresses bytes incrementally. gunzip/gzip use the
    // gzip container; inflate/deflate use raw DEFLATE.
    StreamGunzip,
    StreamGzip,
    StreamInflate,
    StreamDeflate,
    // tar splitting (std/archive). `untar(s, body)` is a TERMINAL driver (stream + 2-arg closure →
    // Null | Error), modelled on StreamFor's dispatch. `manifest(s)`/`files(s)` are single-stream-arg
    // ADAPTERS returning a Stream<Object>, modelled on StreamFlatten. All three CONSUME the parent.
    StreamUntar,
    StreamManifest,
    StreamFiles,
    // Composable tar entries adapter (std/archive): `entries(s)` splits a byte stream into a
    // Stream<TarEntry>. `header(e)` and `body(e)` extract metadata/body from a TarEntry handle.
    StreamTarEntries,
    TarHeader,
    TarBody,
    // Sink + terminal drivers (Stage 4). writeStream builds a RAW sink (item bytes verbatim, no
    // separator); writeLines builds a line-oriented sink (each item + '\n'); drain drives on the
    // calling thread; collect/readText pull-all-into-one-value. All terminals close the stream.
    StreamWrite,
    StreamWriteLines,
    StreamDrain,
    StreamCollect,
    StreamReadText,
    // Unified OS sources (Stage 5): TCP socket / process stdout / stdin → Stream<UInt8[]>.
    StreamTcp,
    StreamStdout,
    StreamStdin,
    // `.for(fn)` over a Stream (Stage 5): drive each item through `fn` on the calling thread →
    // Null | Error (EOF → Null; a read error → the Error value). Closes the stream at the end.
    StreamFor,
    // Net-new stream terminals (std/iter unification Stage 4). Each drives the stream on the
    // calling thread, returns a boxed `X | Error`, and closes the stream:
    //   StreamReduce  → U | Error        (fold with init + (acc,item)=>acc)
    //   StreamFind    → T | Null | Error (first truthy predicate match; Null if none)
    //   StreamSome    → Boolean | Error  (true on first truthy, short-circuit)
    //   StreamEvery   → Boolean | Error  (false on first falsy, short-circuit)
    //   StreamWhile   → Null | Error     (drive until predicate false or EOF)
    StreamReduce,
    StreamFind,
    StreamSome,
    StreamEvery,
    StreamWhile,
    // `.promise()` (Stage 8): MOVE the pipeline onto a worker thread that drives it to EOF →
    // Promise<Null | Error>. The stream arg is moved (caller release suppressed).
    StreamPromise,
    /// `fromJson` type-directed decode (ADR-028). Carries the resolved target `Type` T and the
    /// resolved bodies of every reachable `Named` type (so codegen can build a recursive schema
    /// descriptor with no type environment). Runtime: `lin_from_json(value, descriptor) -> ptr`
    /// returns the input value retained (+1) on success, or a fresh `Error` object on the first
    /// structural mismatch.
    FromJson {
        target: Box<Type>,
        named_defs: Vec<(String, Type)>,
        /// Run `lin_view_as` instead: convert nothing but storage, and only where `target` needs
        /// other storage than the value has (`lower::narrowed_chain`).
        view: bool,
        /// The view is of a name an `is` test narrowed: what it cannot share is made read-only.
        tested: bool,
        source: JsonSource,
    },
    /// A new box owning a reference to the sum node argument (null for a null node), so that a tuple
    /// slot holds the value itself and not a copy of it.
    BoxSum,
    /// The `AnyVal` argument converted to the tuple or list `target`: itself where what it was
    /// declared with fits, otherwise a copy. Returns an owned reference.
    ConvertContainer {
        target: Box<Type>,
    },
    /// The list argument, or a read-only copy of it when it was declared with wider elements than
    /// `target` allows. Returns an owned reference.
    Narrow {
        /// The argument is a boxed value, not a list held as itself.
        boxed: bool,
        target: Box<Type>,
    },
    /// With `[copy, source]`: mark the record `copy`, converted to `target` from `source` for a call
    /// through a function value, so that a write to it faults. With no arguments: only that the
    /// program converts to `target` this way, which a function value's wrapper does.
    MarkCallCopy { target: Box<Type> },
    /// Fault unless the `AnyVal` argument has the shape of `target`. Changes nothing.
    CheckShape {
        target: Box<Type>,
        named_defs: Vec<(String, Type)>,
    },
    /// The address of the codegen-emitted static descriptor of the sealed record `record`, as an
    /// `Int64` (no args, no ownership: the global lives for the whole process). `heap == false` is
    /// the NAMED full-field descriptor, `heap == true` the heap-field-only descriptor (null when the
    /// record has no heap fields). Only emitted as the hidden trailing arguments of a call to a
    /// `lin-runtime` FFI decl whose declared return type carries a sealed record
    /// (`lower::runtime_ffi::record_return_target`, PERFORMANCE.md § Runtime-built records), so the runtime can build the record in
    /// the exact layout codegen reads.
    SealedDesc {
        record: Box<Type>,
        heap: bool,
    },
}

impl Intrinsic {
    /// The intrinsic runs a thunk under an async boundary (a thread, a worker or a request handler) that
    /// catches a runtime fault.
    pub fn spawns_threads(&self) -> bool {
        matches!(
            self,
            Intrinsic::Async
                | Intrinsic::Parallel
                | Intrinsic::Race
                | Intrinsic::Timeout
                | Intrinsic::Retry
                | Intrinsic::ThreadPool
                | Intrinsic::Worker
                | Intrinsic::Serve
                | Intrinsic::StreamPromise
        )
    }
}

/// How a closure env releases one captured slot when the closure is freed (PERFORMANCE.md § Closure captures: owning
/// captures). The env owns one reference per owning capture; `lin_closure_release` walks the
/// emitted capture descriptor and applies the matching release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureRelease {
    /// Borrow-only: scalar, or a mutably-captured `var` cell pointer (the cell has its own
    /// MakeCell/FreeCell lifecycle). Nothing to release.
    None,
    /// Concrete refcounted heap pointer: String/Array/Object → `lin_*_release`.
    Str,
    Array,
    Object,
    /// Captured closure value (Function) → `lin_closure_release`.
    Closure,
    /// Boxed `TaggedVal*` (union/AnyVal) → `lin_tagged_release` (drops inner payload + frees box).
    Tagged,
    /// Captured SEALED scalar record (sealed-records Stage 1): a packed `[u32 rc | u32 size |
    /// scalars]` struct, NOT a `LinObject`. Retained on capture via `lin_rc_retain` (offset-0 rc),
    /// released by `lin_closure_release` via `lin_sealed_release_self` (which reads the byte size
    /// from the struct's offset-4 header) — NOT `lin_object_release`, which would mis-walk the
    /// struct as object entries (a heap-buffer-overflow). Deep-copied across threads by a flat
    /// byte copy (`transfer::CAP_SEALED`).
    Sealed,
    /// PERFORMANCE.md § Nullable sums: a captured `S | Null` sum value — a raw nullable `*SumNode`. Retained on capture
    /// (`lin_rc_retain`, null-safe), released by `lin_closure_release` via the null-safe
    /// `lin_sumnode_release_self`, and DEEP-copied across a thread boundary (`clone_sumnode`, so
    /// the worker never shares the non-atomic refcounts). Mirrors `transfer::CAP_SUMNODE`.
    SumNode,
    /// MOVED resource capture (streams brief §9, ADR-045): a `Stream` (or `Stream | Error`) crosses
    /// the thread boundary by MOVE, not copy. The pointer is handed off verbatim — NO clone on
    /// capture, NO retain — and the SOURCE must not release it (the affine check guarantees it is
    /// never touched again). The WORKER owns it and releases it (`lin_tagged_release`, whose
    /// TAG_STREAM arm runs the auto-close finalizer) when the closure env is torn down. This yields
    /// a disjoint object graph on the worker, so the non-atomic RC of the rest of the graph stays
    /// sound. The release action is the SAME as `Tagged` (`lin_tagged_release`); `Move` differs
    /// only in the CAPTURE side (no clone/retain) and in suppressing the source's scope release.
    Move,
    /// A mutably-captured `var`'s shared heap cell. The env owns one reference (taken by codegen
    /// at closure construction via `lin_cell_retain`, dropped by `lin_closure_release`), so the
    /// cell outlives its creating function when a closure escapes (#290). Mirrors
    /// `transfer::CAP_CELL_BASE`. The payload is the `code()` of the cell's CONTENT kind (what the
    /// cell's value word is: Str/Array/…/Tagged), so `worker(...)` can deep-copy the cell into a
    /// private one for the worker thread (#403). Not transferable by `async` thunks.
    Cell(u8),
}

impl CaptureRelease {
    /// Whether the env takes over a reference to the captured word. A shared `var` cell is not one:
    /// codegen retains the cell itself, and the word is no value of the cell's content type.
    pub fn takes_value(self) -> bool {
        !matches!(self, CaptureRelease::None | CaptureRelease::Cell(_))
    }

    /// The on-disk byte code stored in the capture descriptor for `lin_closure_release`.
    pub fn code(self) -> u8 {
        match self {
            CaptureRelease::None => 0,
            CaptureRelease::Str => 1,
            CaptureRelease::Array => 2,
            CaptureRelease::Object => 3,
            CaptureRelease::Closure => 4,
            CaptureRelease::Tagged => 5,
            CaptureRelease::Sealed => 7,
            CaptureRelease::SumNode => 8,
            // Cell kinds are `16 + content code` (see `transfer::CAP_CELL_BASE`).
            CaptureRelease::Cell(content) => 16 + content,
            // CAP_MOVE: the worker releases a moved resource the same way it releases a Tagged
            // capture (`lin_tagged_release` → TAG_STREAM finalizer). The distinction is on the
            // capture/source side, not the release side. Mirrors `transfer::CAP_MOVE`.
            CaptureRelease::Move => 6,
        }
    }
}

/// Ownership convention of a function parameter or return value (Path-10/11 Leg 1).
///
/// This makes ownership a *verified IR fact* rather than an emergent property of scattered
/// retain/release emission. It is declared on every `LinFunction` signature and on every
/// runtime intrinsic (the hand-audited table in `RuntimeFns`). In SHADOW MODE (this round) the
/// convention is *inferred and verified* but NEVER consumed by codegen — every signature defaults
/// to `Own`, which is exactly today's behaviour, so emitting it changes no output. A later wave
/// can consume the conventions to delete the per-site RC heuristics.
///
/// Semantics (Swift SIL / Lean "Counting Immutable Beans" model):
/// - `Own`    — the value is TRANSFERRED to the callee/return. The caller hands over one owned
///   reference (+1) and must not release it afterward; the callee (or the returned-to context)
///   is responsible for releasing it. This is the conservative default — today's behaviour, where
///   every boundary materializes/clones defensively.
/// - `Borrow` — the callee only READS the value and does not extend its lifetime: it does not
///   store it in a container, capture it in a closure, return it, or otherwise let it (or an alias)
///   outlive the call. Ownership stays with the caller, who must keep the value alive across the
///   call and release it afterward. No +1 is transferred.
/// - `Inout`  — the value is passed by mutable reference (a `var`-slot/cell or an in-place
///   container mutation): the callee may mutate it in place, ownership stays with the caller.
///   Used conservatively — only when clearly an in-place mutation, else `Own`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Convention {
    Borrow,
    Own,
    Inout,
}

impl Convention {
    /// The single-letter mnemonic used in IR dumps / shadow reports.
    pub fn mnemonic(self) -> &'static str {
        match self {
            Convention::Borrow => "borrow",
            Convention::Own => "own",
            Convention::Inout => "inout",
        }
    }
}

/// Element kinds for unboxed (flat) scalar arrays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FlatElemKind {
    U8,
    I8,
    U16,
    I16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
}

impl FlatElemKind {
    pub fn suffix(self) -> &'static str {
        match self {
            FlatElemKind::U8 => "u8",
            FlatElemKind::I8 => "i8",
            FlatElemKind::U16 => "u16",
            FlatElemKind::I16 => "i16",
            FlatElemKind::I32 => "i32",
            FlatElemKind::U32 => "u32",
            FlatElemKind::I64 => "i64",
            FlatElemKind::U64 => "u64",
            FlatElemKind::F32 => "f32",
            FlatElemKind::F64 => "f64",
        }
    }

    pub fn from_type(ty: &Type) -> Option<Self> {
        match ty {
            Type::UInt8 => Some(FlatElemKind::U8),
            Type::Int8 => Some(FlatElemKind::I8),
            Type::UInt16 => Some(FlatElemKind::U16),
            Type::Int16 => Some(FlatElemKind::I16),
            Type::Int32 => Some(FlatElemKind::I32),
            Type::UInt32 => Some(FlatElemKind::U32),
            Type::Int64 => Some(FlatElemKind::I64),
            Type::UInt64 => Some(FlatElemKind::U64),
            Type::Float32 => Some(FlatElemKind::F32),
            Type::Float64 => Some(FlatElemKind::F64),
            _ => None,
        }
    }

    /// The Lin element type this flat kind corresponds to (for unboxing pushed values).
    pub fn elem_type(self) -> Type {
        match self {
            FlatElemKind::U8 => Type::UInt8,
            FlatElemKind::I8 => Type::Int8,
            FlatElemKind::U16 => Type::UInt16,
            FlatElemKind::I16 => Type::Int16,
            FlatElemKind::I32 => Type::Int32,
            FlatElemKind::U32 => Type::UInt32,
            FlatElemKind::I64 => Type::Int64,
            FlatElemKind::U64 => Type::UInt64,
            FlatElemKind::F32 => Type::Float32,
            FlatElemKind::F64 => Type::Float64,
        }
    }
}

/// A lookup a walked list's elements make: in `map`, keyed by their `key_field`.
#[derive(Debug, Clone)]
pub struct LookupHint {
    pub map: HintMap,
    pub map_ty: Type,
    pub key_field: String,
    /// The pointer fields read from the value found.
    pub value_fields: Vec<String>,
}

/// One step of a [`Instruction::PrefetchChain`], naming earlier steps by their position.
#[derive(Debug, Clone, PartialEq)]
pub enum HintNode {
    /// A temp the instruction's position has.
    Value(Temp),
    Int(i64, Type),
    Global(usize, Type),
    Cell(Temp, Type),
    Binary { op: BinOp, lhs: usize, rhs: usize, ty: Type },
    Coerce { src: usize, from: Type, to: Type },
    /// A field of a sealed record.
    Field { object: usize, field: String, obj_ty: Type, result_ty: Type },
    /// An element of a flat list.
    Load { list: usize, index: usize, list_ty: Type },
    /// A field of an element of a record list.
    ElemField { list: usize, index: usize, field: String, list_ty: Type, result_ty: Type },
}

impl HintNode {
    /// The temp this step reads.
    pub fn temp(&self) -> Option<Temp> {
        match self {
            HintNode::Value(t) | HintNode::Cell(t, _) => Some(*t),
            _ => None,
        }
    }
}

/// Where a [`LookupHint`] finds its map in front of the element read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintMap {
    /// A temp whose definition dominates the read.
    Temp(Temp),
    /// A top-level binding, read from its global: null before the binding is initialised.
    Global(usize),
}

impl LookupHint {
    pub fn map_temp(&self) -> Option<Temp> {
        match self.map {
            HintMap::Temp(t) => Some(t),
            HintMap::Global(_) => None,
        }
    }
}

/// A single 3-address instruction. Each instruction produces at most one result.
#[derive(Debug, Clone)]
pub enum Instruction {
    /// result = constant
    Const { dst: Temp, val: Const },
    /// result = src (copy / rename)
    Copy { dst: Temp, src: Temp },
    /// SSA merge: result takes the value of `incomings[i].0` when control arrives from
    /// predecessor block `incomings[i].1`. Must appear at the start of a merge block.
    /// This is the only correct way to merge a value computed differently per branch in
    /// the single-pass codegen (a plain Copy into a shared temp is overwritten per block).
    Phi { dst: Temp, ty: Type, incomings: Vec<(Temp, BlockId)> },
    /// result = unary op applied to operand
    Unary { dst: Temp, op: UnaryOp, operand: Temp, ty: Type },
    /// result = lhs op rhs. `operand_ty` is the type of the operands (needed for
    /// equality/comparison dispatch, e.g. object/array deep equality); `ty` is the
    /// result type.
    Binary { dst: Temp, op: BinOp, lhs: Temp, rhs: Temp, operand_ty: Type, ty: Type },
    /// result = coerce(src, from_ty, to_ty)
    Coerce { dst: Temp, src: Temp, from_ty: Type, to_ty: Type },
    /// result = callee(args...)
    Call { dst: Temp, callee: CallTarget, args: Vec<Temp>, ret_ty: Type },
    /// result = intrinsic(args...)
    CallIntrinsic { dst: Temp, intrinsic: Intrinsic, args: Vec<Temp>, ret_ty: Type },
    /// result = closure(func_id, env_temps[...]) — allocates the closure struct + env.
    /// `capture_kinds[i]` is the release kind of `captures[i]` (see `CaptureRelease`): the env
    /// OWNS one reference per owning capture, so `lin_closure_release` drops it on free. The
    /// lowerer fills these (it knows `is_mutable` + the capture type); cell-pointer captures are
    /// `CaptureRelease::None` (borrow-only — the cell has its own lifecycle).
    MakeClosure { dst: Temp, func: FuncId, captures: Vec<Temp>, capture_kinds: Vec<CaptureRelease>, ret_ty: Type, thread_bound: bool },
    /// result = closure value wrapping an EXTERNAL named function symbol (an imported
    /// top-level function or FFI symbol) referenced as a value rather than called. `sym`
    /// is the mangled/foreign symbol; `ty` is the function's full Lin type (params + ret)
    /// so codegen can build the capture-less boxed-ABI wrapper. Mirrors `MakeClosure` for a
    /// local function, but the callee is resolved by symbol name, not FuncId.
    MakeNamedClosure { dst: Temp, sym: String, ty: Type, thread_bound: bool },
    /// result = { fields... }  — allocates object on heap.
    ///
    /// `stack` (sealed-records Stage 4): when `true`, this constructs an all-scalar SEALED record
    /// that the escape analysis (`escape.rs`) PROVED non-escaping, so codegen allocates it in a
    /// REUSED function-entry-block `alloca` (no `lin_sealed_alloc`, no heap, no per-iteration stack
    /// growth). With RC-emission suppression (this milestone) the lowerer ALSO omits the
    /// Retain/Release instructions on the value entirely (so the alloca SROA-promotes to registers);
    /// the immortal-sentinel header refcount remains as defense-in-depth for any RC that slips
    /// through. ALWAYS `false` for any heap-field record, any non-sealed/anonymous object, or any
    /// construction whose value can reach a Return / container store / closure capture / async
    /// boundary / unknown-retaining call — those stay heap. A wrong `true` is a use-after-return;
    /// the analysis fails safe to `false` (heap) on any doubt.
    MakeObject {
        dst: Temp,
        fields: Vec<(String, Temp)>,
        spreads: Vec<Temp>,
        /// Runtime-computed key–value pairs; only present when `ty` is a `Type::Map`.
        computed_fields: Vec<(Temp, Temp)>,
        /// Source order of all entries (ADR-027); codegen inserts in this order so later entries
        /// override earlier ones. Empty ⇒ `default_obj_entry_order` (spreads, fields, computed).
        order: Vec<lin_check::typed_ir::ObjEntry>,
        ty: Type,
        stack: bool,
    },
    /// result = [ elements... ]  — allocates array on heap.
    MakeArray { dst: Temp, elements: Vec<Temp>, spreads: Vec<(usize, Temp)>, elem_ty: Type },
    /// result = object[key]  — safe field access (missing key → null temp).
    /// `nonneg`: the key is provably >= 0 (e.g. a fused range-for IV starting at 0). Array reads
    /// are positive-only (spec §7.1) whatever its value, so codegen does not consult it.
    /// `proven_inbounds`: the bounds-elide pass has proved BOTH `key >= 0` AND
    /// `key < len` for this specific array.  When true, codegen skips the OOB
    /// dispatch entirely.  Set ONLY when the analysis is certain; `false` keeps the
    /// normal checked path (always safe to be conservative).
    Index { dst: Temp, object: Temp, key: Temp, obj_ty: Type, key_ty: Type, result_ty: Type, nonneg: bool, proven_inbounds: bool },
    /// object[key] = value  — in-place array/object element assignment (no result).
    /// `nonneg`: the key is provably >= 0 (same contract as `Index::nonneg`): the flat-array write
    /// needs no negative-index fault test on its out-of-bounds path. A write is positive-only either
    /// way (a negative index on an array is out of bounds).
    /// `proven_inbounds`: the bounds-elide pass has proved BOTH `key >= 0` AND `key < len`
    /// for this specific write site.  When true, codegen skips the OOB branch and emits a
    /// direct GEP+store.  OOB-write semantics (silent no-op) are preserved on all non-proven
    /// sites.  Set ONLY when the analysis is certain; `false` keeps the normal checked path.
    IndexSet { object: Temp, key: Temp, value: Temp, obj_ty: Type, key_ty: Type, val_ty: Type, nonneg: bool, proven_inbounds: bool },
    /// result = object.field  — known-shape field access
    FieldGet { dst: Temp, object: Temp, field: String, obj_ty: Type, result_ty: Type },
    /// object.field = value  — known-shape (literal-key) field WRITE into a PACKED SEALED RECORD.
    /// The write counterpart of `FieldGet`: codegen stores `value` at the field's constant struct
    /// offset (a scalar field is a direct store; a heap field releases the old pointer and retains
    /// the new). Only emitted when `object` is a sealed-scalar-record and `field` is a statically
    /// present field; a runtime key, an absent field, or a boxed object stay as `IndexSet`.
    FieldSet { object: Temp, field: String, value: Temp, obj_ty: Type, val_ty: Type },
    /// result = array[index].field — FUSED constant-offset read of a SCALAR field of element
    /// `index` of a sealed-record array (sealed-records Stage 3). Avoids materializing a standalone
    /// sealed struct for the element: codegen GEPs `data + index*stride + (field_off - HEADER)` and
    /// loads the scalar directly. `arr_ty` is the `Array(elem)` type (so codegen recovers the
    /// element fields/stride); `result_ty` is the field's type. Sound only for SCALAR fields (no RC).
    SealedArrayFieldGet {
        dst: Temp,
        array: Temp,
        index: Temp,
        field: String,
        arr_ty: Type,
        result_ty: Type,
        /// The element's address from `SealedElemBase`, taken while the index was in range.
        base: Option<Temp>,
    },
    /// The address of element `index` of a record array, for field reads while the element stays in
    /// its place: its fields start here, inline or behind a record header.
    SealedElemBase {
        dst: Temp,
        array: Temp,
        index: Temp,
        arr_ty: Type,
    },
    /// Cache hint in front of an element read in a loop over a record list: fetch the record some elements ahead of
    /// `index`. `fields` are the element's pointer fields the loop reads; what they point at is fetched
    /// ahead too, and the lookups in `lookups` that later elements will make are started. Reads inside
    /// the list's bounds, writes nothing and cannot fault.
    PrefetchElem { array: Temp, index: Temp, arr_ty: Type, fields: Vec<String>, lookups: Vec<LookupHint> },
    /// Whether every index `k + add - sub`, for `first <= k < bound`, is in `list`, and, with `write`,
    /// whether the list takes element writes. Worked out without overflow.
    RangeInBounds { dst: Temp, list: Temp, elem_ty: Type, first: Temp, bound: Temp, add: Vec<Temp>, sub: Vec<Temp>, write: bool },
    /// Cache hint for a read a later turn of a loop makes at an address it loads: `nodes` compute that
    /// address ahead of time, and element `nodes[index]` of the flat list `nodes[list]` is fetched.
    /// Every load is bounds checked and a failed check drops the hint, so it writes nothing and cannot
    /// fault.
    /// `entry` is the only block the loop is entered from, if there is one, and `body` the loop's
    /// blocks: a list from outside the loop may have its header read once, on the way in.
    PrefetchChain { nodes: Vec<HintNode>, list: usize, index: usize, entry: Option<BlockId>, body: Vec<BlockId> },
    /// result = (BOXED `Object[]` array)[index][field] — a single field read of one element of a
    /// BOXED array whose element is a sealed/typed record stored as a heap `LinObject` (the boxed
    /// `Token[]` representation: a record with heap fields, NOT a packed sealed-scalar array).
    /// Codegen reads the BORROWED element box via `lin_array_get` (no fresh box, no per-element
    /// sealed materialization), unboxes to the raw `LinObject`, does the single `lin_object_get` for
    /// `field`, then unboxes/coerces to `result_ty`. The lowerer registers `dst` owned (a `Retain`
    /// follows for an RC `result_ty`), matching the materialize-then-read path it replaces. Avoids
    /// the alloc + 2-field read + 2 retains + reload + release the generic `arr[i]` sealed projection
    /// pays per access in a hot parser loop. `arr_ty` is the `Array(elem)` type; `result_ty` is the
    /// field's type.
    BoxedArrayFieldGet { dst: Temp, array: Temp, index: Temp, field: String, arr_ty: Type, result_ty: Type },
    /// result = env[index]  — load a captured value from a closure's environment struct
    /// (raw pointer load at byte offset 8 + index*8), NOT a Lin object field access.
    EnvCapture { dst: Temp, env: Temp, index: u32, ty: Type },
    /// result = (val is an array) && (len(val) == n)  [exact], or `>= n` when `at_least`.
    /// Used to test array patterns in match (`is [a, b]`). `val` is a boxed TaggedVal*.
    ArrayLenCheck { dst: Temp, val: Temp, n: u64, at_least: bool },
    /// result = a new (boxed) object containing all of `src`'s fields except `exclude`.
    /// Used by object rest destructuring (`val { a, ...rest } = obj`).
    ObjectRest { dst: Temp, src: Temp, src_ty: Type, exclude: Vec<String> },
    /// Store a top-level (module-level) non-function `val` into a per-slot LLVM global so
    /// closures can read it (they can't see `main`'s SSA temps). Emitted in `main`.
    ///
    /// `immutable` is true for a top-level `val` (single static store) and false for a
    /// top-level `var` (mutable, multiple stores). Codegen uses it to give an immutable
    /// global's backing `_ir_gv_{slot}` LLVM `Internal` linkage, which lets LLVM GlobalOpt
    /// prove a single-store-of-a-constant global is itself constant and fold reads of it
    /// (e.g. a literal divisor `val MOD = …` becomes a magic multiply-shift instead of a
    /// per-iteration `idiv`). See codegen `GlobalValSet`/`GlobalValGet`.
    GlobalValSet { slot: usize, value: Temp, ty: Type, immutable: bool },
    /// dst = the module-global val for `slot` (load from its LLVM global). Used when a
    /// closure references a top-level val that is neither a parameter nor a capture.
    /// `immutable`: see `GlobalValSet`.
    GlobalValGet { dst: Temp, slot: usize, ty: Type, immutable: bool },
    /// dst = heap cell holding `init` (a `var` mutably captured by a closure). The cell
    /// pointer is shared by reference: closures capture it and read/write the live value
    /// through CellGet/CellSet (ADR-024). `ty` is the stored value's type.
    ///
    /// `stack`: when true, the escape pass (`escape::analyze_cells`) has PROVEN this cell never
    /// escapes its creating frame (it has a matching `FreeCell` AND its pointer is used ONLY by
    /// local `CellGet`/`CellSet`/`FreeCell` — never captured by a closure, returned, or stored).
    /// Codegen then emits an entry-block `alloca` instead of `lin_alloc`, so mem2reg/SROA can
    /// promote the cell to an SSA register and LICM/bounds_elide stop being defeated by the opaque
    /// heap pointer. Default `false` (heap) at all construction sites; on ANY doubt the pass leaves
    /// it `false`. See `escape.rs` for the soundness argument.
    MakeCell { dst: Temp, init: Temp, ty: Type, stack: bool },
    /// result = *cell  (load the current value of a captured `var` cell).
    CellGet { dst: Temp, cell: Temp, ty: Type },
    /// *cell = value  (update a captured `var` cell in place). `ty` is the type of the cell's SLOT, which `value` has
    /// already been converted to.
    CellSet { cell: Temp, value: Temp, ty: Type },
    /// Release the cell's owned VALUE (`*cell`, tag-aware/concrete per `ty`), then free the
    /// cell allocation itself (`lin_cell_free`). Emitted ONCE at the creating function's scope
    /// exit, ONLY for cells the lowerer has PROVEN non-escaping: every closure that captured
    /// the cell was lowered as a synchronous, non-retained argument to a known consuming
    /// combinator (for/while/map/filter/reduce). Reclaims the per-call cell + its current value
    /// (fixing the captured-cell leak). Never emitted for an escaping cell (would be a
    /// use-after-free when a surviving closure later reads it).
    ///
    /// `stack`: mirrors the matching `MakeCell.stack` (set by `escape::analyze_cells`). When true the
    /// cell lives in an entry-block `alloca`, so codegen KEEPS the contents-release (the cell still
    /// owns one reference to its current value) but SKIPS the `lin_cell_free` call — there is no heap
    /// allocation to reclaim. Default `false`.
    FreeCell { cell: Temp, ty: Type, stack: bool },
    /// Increment refcount of a heap value (string, array, object, closure env).
    Retain { val: Temp, ty: Type },
    /// Decrement refcount; free if zero. Only emitted for owned values.
    Release { val: Temp, ty: Type },
    /// Clone a boxed AnyVal/union value (`TaggedVal*`): allocate a fresh, independently-owned
    /// box copying the tag+payload and retaining the inner heap payload. Used by the owning
    /// model for union var-cells/globals so the cell and each reader hold their OWN box rather
    /// than an alias of a borrowed box (whose free would be a double-free). Maps to
    /// `lin_tagged_clone`. For non-union `ty` this degrades to a plain Retain of `src` into
    /// `dst` (dst == src), so the lowerer can use it uniformly.
    CloneBox { dst: Temp, src: Temp, ty: Type },
    /// Free ONLY the `TaggedVal*` box shell of `val` (not its inner heap payload). Emitted for
    /// a transient box (e.g. a freshly-boxed concrete value coerced into a union cell/global)
    /// whose inner payload's ownership is held elsewhere — typically the raw value's own
    /// scope-exit release. A full `Release` would double-free the inner; this reclaims only the
    /// 16-byte box. Maps to `lin_tagged_free_box`. Null/cached-box safe.
    FreeBoxShell { val: Temp },
    /// Free ONLY the `TaggedVal*` box shell of `val`, but ONLY when `val` is a distinct pointer
    /// from `other`. Used by `for`/`while` to reclaim the per-iteration element box shell without
    /// double-freeing when the callback returned (an alias of) that box — whose separate full
    /// release already reclaimed it. Maps to `lin_tagged_free_box_if_distinct`. Null/cached-safe.
    FreeBoxShellIfDistinct { val: Temp, other: Temp },
    /// FULLY release a `TaggedVal*` element box (inner heap payload + shell), but ONLY when `val` is
    /// a distinct pointer from `other`. The full-release counterpart of `FreeBoxShellIfDistinct`,
    /// used by `for`/`while` to reclaim the per-iteration element box that `lin_array_get_tagged`
    /// returned as a fresh +1 WITH the inner heap payload RETAINED. A side-effecting `for`/`while`
    /// body never MOVES that inner anywhere, so it must be fully reclaimed — freeing only the shell
    /// (the old `FreeBoxShellIfDistinct`) leaked the retained inner of every heap-bearing element.
    /// The `if distinct` guard avoids a double-free when the callback returned (an alias of) the box,
    /// whose separate full release already reclaimed it. Maps to `lin_tagged_release_if_distinct`.
    /// Null/cached-box safe. A flat-scalar element box has no inner, so this degrades to a shell free.
    ReleaseIfDistinct { val: Temp, other: Temp },
    /// Release a RAW (non-tagged) heap value `val` with type `ty`, but ONLY when `val` and `other`
    /// are different pointers. Used by the heap-accumulator reduce inline path to release the old
    /// accumulator when the body produces a new one, without double-freeing for identity reducers
    /// (where body returns the same pointer). Dispatches `emit_release(val, ty)` — the correct
    /// type-aware release fn (lin_map_release, lin_sealed_release, etc.) — guarded by a raw pointer
    /// comparison (icmp eq). NOT safe for `TaggedVal*` — use `ReleaseIfDistinct` for those.
    ReleaseRawIfDistinct { val: Temp, other: Temp, ty: Type },
    /// result = val is type_tag? (returns bool)
    IsType { dst: Temp, val: Temp, ty: Type },
    /// UNBOXED SUM TYPE (unboxed-sumtype Stage 1): `result = (val's inline tag == the tag of the
    /// variant whose discriminant value is `disc_value`)` — the O(1) match/`is` dispatch over a
    /// packed `SumNode` scrutinee. Emitted by `emit_discriminator` when the scrutinee's repr is
    /// `Packed(SumNode)`, REPLACING the boxed `Index(scrut, disc) == StrLit` (materialize + object_get
    /// + string-eq) with a single tag load + integer compare. `val` MUST be a SumNode (the lowerer
    /// only emits this when the discriminator's scrutinee is sum-eligible; codegen reads `func.repr`
    /// to confirm and falls back to the boxed compare otherwise — soundness).
    SumTagEq { dst: Temp, val: Temp, sum_ty: Type, disc_value: String },
    /// result = val has pattern? (returns bool)
    HasPattern { dst: Temp, val: Temp, pattern: HasDesc },
    /// result = `val` deeply conforms to `target`? (returns bool) — `is <ObjectType>` deep
    /// type validation (ADR-029). Reuses the `fromJson` structural walker via
    /// `lin_matches_schema(value, descriptor)`: codegen emits the same schema descriptor it
    /// builds for `Intrinsic::FromJson` (from `target` + the resolved `named_defs` bodies of
    /// reachable Named types) and calls the runtime to recursively validate field TYPES, not
    /// just presence. `val` is a boxed `TaggedVal*` (borrowed, no ownership change).
    MatchesSchema {
        dst: Temp,
        val: Temp,
        target: Type,
        named_defs: Vec<(String, Type)>,
        /// A part of a compound pattern: any repacking waits for `lin_narrow_settle`.
        deferred: bool,
    },
    /// result = box(val, ty) — wrap a scalar as a tagged union value
    Box { dst: Temp, val: Temp, ty: Type },
    /// result = unbox(val, ty) — extract scalar from tagged union
    Unbox { dst: Temp, val: Temp, result_ty: Type },
    /// Bind a pattern variable: dst = source val.
    Bind { dst: Temp, src: Temp, ty: Type },
    /// dst = a by-value snapshot of the packed record or sum node `src` (`copy`, PERFORMANCE.md § Copy records): the payload
    /// is copied out of the heap object into storage private to `dst` (`Repr::Copy`). `src` is only read.
    CopyOut { dst: Temp, src: Temp, ty: Type },
    /// Write the payload of `src` (a packed heap object or a by-value temp) into the by-value storage
    /// `dest` names: how a `$copy` entry (`copy`) hands its result to the storage its caller passed.
    CopyInto { dest: Temp, src: Temp, ty: Type },
    /// Panic with a message string.
    Panic { msg: Temp },
    /// DEBUG-ONLY metadata (Phase 3 of the Lin debugger): associate the SSA temp holding a Lin
    /// `val`/`var`/parameter binding with its SOURCE name and type, so the codegen DWARF pass can
    /// emit a `DILocalVariable` + `DIType` for it (and `llvm.dbg.declare` over a stack home) under
    /// `--debug`. `param_no` is `Some(n)` (1-based) for a function parameter — emitted as a
    /// `DW_TAG_formal_parameter` with that argument ordinal (each parameter MUST have a distinct
    /// index or LLVM rejects the debug info) — and `None` for a `val`/`var` local (a
    /// `DW_TAG_variable`). `span` is the binding-site source span (for the declared line/col).
    /// Purely additive: it produces NO machine instructions and is IGNORED by non-debug codegen (the
    /// debug_info state is `None`), so it never changes program semantics or non-debug output. The
    /// lowerer emits it at binding sites; the liveness/RC passes treat it as a pure metadata marker
    /// (it neither defines nor uses `temp` for ownership purposes — `temp` is already defined by the
    /// preceding binding instruction). See `crates/lin-codegen/src/codegen/debug_info.rs`.
    DebugDeclare { temp: Temp, name: String, ty: Type, param_no: Option<u32>, span: lin_common::Span },
}

/// Description of what a `has` pattern checks (for pattern-match compilation).
#[derive(Debug, Clone)]
pub struct HasDesc {
    pub required_fields: Vec<String>,
    /// An object pattern: the value must be an object even when no field is required (`has {}`, or
    /// `is { "f": f }` over nullable fields only), so a `String` does not match it (#571).
    pub require_object: bool,
    /// `(key, literal)` string-valued discriminants (`{ "type": "error" }`): the field must be present and
    /// equal to the literal. Folded into the object test so no boxed literal or field read is built.
    pub str_fields: Vec<(String, String)>,
    /// Fields that must hold a String. Read only once the rest of the pattern matches.
    pub string_fields: Vec<String>,
    /// The scrutinee's static union type decides the test: every object member of the union
    /// satisfies the pattern by its declared fields, and no other member is an object at runtime.
    /// The test is then the value's object tag alone, with no field probe.
    pub by_type: bool,
    /// The record types among the scrutinee's static union members: a record laid out as one of them
    /// is answered from its layout where the field names decide the test, with no lookup.
    pub layouts: Vec<Type>,
}

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
}

/// Where to call for a `Call` instruction.
#[derive(Debug, Clone)]
pub enum CallTarget {
    /// Direct call to a known function.
    Direct(FuncId),
    /// Indirect call via a closure value in a temp.
    Indirect(Temp),
    /// Call to a globally-named (imported) function.
    Named(String),
}

/// Terminator for a basic block. Exactly one per block.
#[derive(Debug, Clone)]
pub enum Terminator {
    /// Function return: return value temp, or None for void (Null).
    Return(Option<Temp>),
    /// Unconditional branch.
    Jump(BlockId),
    /// Conditional branch: if cond is truthy, jump to then_block, else else_block.
    CondJump { cond: Temp, then_block: BlockId, else_block: BlockId },
    /// Switch on integer tag — for match on tagged unions.
    Switch { val: Temp, cases: Vec<(u8, BlockId)>, default: BlockId },
    /// Tail-call optimization: re-enter function with new args.
    ///
    /// `fresh` lists the arg positions whose value carries its OWN +1 into the parameter slot. Set by
    /// `rc_insert` for the slots in `LinFunction::tco_exact_slots`; the lowerer leaves it empty.
    TailCall { args: Vec<Temp>, fresh: Vec<usize> },
    /// Control flow never reaches here (after a Panic, etc.)
    Unreachable,
}

/// A single basic block: a list of instructions ending with a terminator.
#[derive(Debug, Clone)]
pub struct BasicBlock {
    pub id: BlockId,
    /// Optional human-readable label (for debugging / IR dumps).
    pub label: Option<String>,
    pub instructions: Vec<Instruction>,
    pub terminator: Terminator,
    /// Source span this block corresponds to, used for coverage region emission.
    /// Only populated for blocks that map to a user-meaningful source region
    /// (function bodies, if/match arms, loop bodies); `None` for synthetic blocks.
    pub span: Option<lin_common::Span>,
    /// Per-instruction source spans, PARALLEL to `instructions` (`instr_spans[i]` is the source
    /// span of `instructions[i]`, or `None` for synthetic instructions with no source location).
    /// Populated by the lowerer (`emit`) so the codegen DWARF pass can attach statement-granularity
    /// `DILocation`s in `--debug` builds. Purely additive debug metadata: it MUST be kept in lockstep
    /// with `instructions` whenever an instruction is inserted/removed (use `insert_instruction` and
    /// its siblings); fault messages take their file:line:col from it. It never affects IR
    /// semantics. It is either empty or as long as `instructions`, which `LIN_VERIFY_RC` checks.
    pub instr_spans: Vec<Option<lin_common::Span>>,
}

impl BasicBlock {
    fn align_spans(&mut self) {
        self.instr_spans.resize(self.instructions.len(), None);
    }

    pub fn insert_instruction(&mut self, at: usize, instr: Instruction, span: Option<lin_common::Span>) {
        self.align_spans();
        self.instructions.insert(at, instr);
        self.instr_spans.insert(at, span);
    }

    pub fn remove_instruction(&mut self, at: usize) -> Instruction {
        self.align_spans();
        self.instr_spans.remove(at);
        self.instructions.remove(at)
    }

    pub fn retain_instructions(&mut self, mut keep: impl FnMut(&Instruction) -> bool) {
        self.align_spans();
        let kept: Vec<bool> = self.instructions.iter().map(&mut keep).collect();
        let mut flags = kept.iter();
        self.instructions.retain(|_| *flags.next().unwrap());
        let mut flags = kept.iter();
        self.instr_spans.retain(|_| *flags.next().unwrap());
    }

    /// Replace the instructions in `range`; the replacements take the span of its first one.
    pub fn splice_instructions(&mut self, range: std::ops::RangeInclusive<usize>, with: Vec<Instruction>) {
        self.align_spans();
        let span = self.instr_spans[*range.start()];
        let spans = vec![span; with.len()];
        self.instr_spans.splice(range.clone(), spans);
        self.instructions.splice(range, with);
    }
}

/// A compiled Lin function in flat IR form.
#[derive(Debug, Clone)]
pub struct LinFunction {
    pub id: FuncId,
    pub name: Option<String>,
    /// Parameter temps (index matches Lin parameter slots).
    pub params: Vec<(Temp, Type)>,
    /// Whether this is a closure (first param is an implicit env pointer).
    pub is_closure: bool,
    pub ret_ty: Type,
    /// Whether a union of heap types is returned as a box instead of the pair its type would give.
    pub boxed_return: bool,
    /// Ownership convention of each parameter, PARALLEL to `params` (Path-10/11 Leg 1).
    /// Inferred at lowering (`infer_conventions`): `Borrow` for a read-only-never-escaping
    /// param, `Own` (today's behaviour) when it is stored/captured/returned or on any doubt,
    /// `Inout` for an in-place-mutated cell. SHADOW MODE: populated + verified, never consumed by
    /// codegen. Empty until the inference pass runs (a function with no params has an empty vec
    /// either way); `param_convention(i)` fails safe to `Own` if absent.
    pub param_conventions: Vec<Convention>,
    /// Ownership convention of the return value (Path-10/11 Leg 1): `Own` (the caller receives a
    /// +1 it must release — today's behaviour) or `Borrow` (the function returns a value it does
    /// not own, e.g. a bare-param pass-through; the caller must not release it). `Inout` is never
    /// a return convention. SHADOW MODE: inferred + verified, never consumed.
    pub ret_convention: Convention,
    pub blocks: Vec<BasicBlock>,
    /// Type of every temp in this function.
    pub temp_types: HashMap<Temp, Type>,
    /// Total number of temps allocated (0..temp_count-1 are valid).
    pub temp_count: u32,
    /// Intrinsic slot index → intrinsic name (inherited from TypedModule).
    pub intrinsic_slots: HashMap<usize, String>,
    /// Per-temp physical representation table, indexed by `Temp.0` (`repr[t.0]` is temp `t`'s repr).
    /// Empty until the representation-inference pass (`repr::run`) populates it; codegen reads it at
    /// every packed-vs-boxed DECIDE / ASSUME site instead of re-deriving from the static `Type`.
    /// See PERFORMANCE.md § Representation is determined by the type.
    pub repr: Vec<crate::repr::Repr>,
    /// Coverage attribution origin. `Some(path)` for a CROSS-MODULE monomorphized specialization
    /// (`name$Int32`) whose body was cloned from another module's generic definition: its block
    /// spans index into THAT module's source, not the importer being compiled here. Codegen uses
    /// this to attribute the specialization's coverage regions to the generic definition's file
    /// (so an imported generic exercised by tests reports real coverage instead of 0%). `None` for
    /// ordinary functions, whose spans belong to the module currently being compiled.
    pub coverage_origin: Option<String>,
    /// Substring-key fusion map (populated by `substr_map_fuse::run`). Maps a temp `t` that was
    /// produced by a `Call { Named("lin_string_byte_slice"), args: [src, start, end] }` — and whose
    /// ONLY uses are as map-key operands (Index/IndexSet on `{String:_}`) — to `[src, start, end]`.
    /// Codegen skips the `lin_string_byte_slice` call for such temps and emits byte-keyed map ops
    /// (`lin_map_get_bytes` / `lin_map_set_bytes`) directly, eliminating the per-iteration alloc.
    /// Empty by default; the pass is a no-op when the pattern is absent.
    pub substr_fuse: HashMap<Temp, [Temp; 3]>,
    /// Get-set fusion set (populated by `getset_map_fuse::run`). Keyed by the `dst` temp of an
    /// `Index` on a flat-scalar `{ String: T }` or `{ Int: T }` map whose key temp is written back by an
    /// `IndexSet` on EVERY path before the function exits, with nothing else touching a map in
    /// between (see the pass header for the full contract). Codegen emits ONE find-or-insert probe
    /// (`lin_map_upsert_slot` / `_bytes` / `_int`) at the `Index` and writes the new value
    /// through the returned slot at each such `IndexSet`, falling back to the plain get/set when the
    /// runtime declines the slot. The value says whether the pair's window can fault.
    pub getset_fuse: std::collections::HashMap<Temp, bool>,
    /// Set by `rc_insert` when it took at least one class of this function: its retains and releases
    /// are then placed by liveness (a parent can be released at its last use), and `rc_elide` must not
    /// pair a retain with a release across a release of another value.
    pub rc_inserted: bool,
    /// Set by `rc_insert`: a borrowed read of an unmanaged value (a boxed union element), or a clone of
    /// one, mapped to the managed container it points into, which the pass keeps alive until the temp's
    /// last use. `rc_elide` uses it to tell which writes can invalidate such a read.
    pub read_parent: HashMap<Temp, Temp>,
    /// Set by `rc_insert`: the user-parameter slots (indices into `user_params()`) of a self-tail-calling
    /// function whose parameter class the pass takes. Only these slots carry TCO ownership in codegen: an
    /// argument that is the slot's own parameter temp is passed through (nothing happens), an argument listed
    /// in `TailCall::fresh` carries its own +1 (the slot's previous loop-owned value is released, the slot
    /// becomes loop-owned), any other argument is not owned (the previous value is released, the slot becomes
    /// borrowed). At loop exit a loop-owned slot is released. Any other slot (a scalar, an immortal value)
    /// has no TCO ownership at all.
    pub tco_exact_slots: Vec<usize>,
    /// Set by `rc_insert`: the module-global slots whose (immutable) store this function's pass-taken class
    /// CONSUMES, i.e. moves its reference into the global. Keyed by slot, not by the stored temp, so that the exact
    /// verifier still finds it after a later pass has renamed the operand.
    pub consumed_global_slots: Vec<usize>,
    /// Set by `rc_insert`: boxes of a string / array / map taken as classes of their own, `box -> payload`. Such a
    /// box holds the 16-byte shell only (`lin_box_str` and friends take no reference to the payload, which stays
    /// the function's own class); consuming it whole first takes the payload reference with a `Retain` of the box.
    /// The exact verifier follows this model instead of the lowerer's "the box owns its payload".
    pub alias_boxes: HashMap<Temp, Temp>,
    /// Temps holding a record list known to keep its records by pointer: an `Index` of one borrows the record.
    pub borrowed_record_lists: std::collections::HashSet<Temp>,
    /// Set by `box_shell`: a `Return` operand of this function may be (an alias of) one of its union parameters, so
    /// a caller must not assume the result is a box distinct from its arguments.
    pub ret_may_alias: bool,
    /// Set by `rc_insert`: every temp of an alias class the pass took (the releases it placed are on these). `rc_elide`'s strict view
    /// rule treats a release of ANOTHER value as interference only for these; a hand-placed release of an untaken class sits at scope
    /// exit, after its children, as it always did.
    pub rc_taken: std::collections::HashSet<Temp>,
    /// The temps which never hold a frozen value (`frozen_flow`): a write through one need not look.
    pub never_frozen: std::collections::HashSet<Temp>,
    /// The `(list, index)` of each `IndexSet` behind a [`Instruction::RangeInBounds`] which found
    /// that the list takes writes.
    pub checked_writes: std::collections::HashSet<(Temp, Temp)>,
    /// The latch blocks of the loops to run two vector iterations at a time.
    pub interleaved_loops: std::collections::HashSet<BlockId>,
}

impl LinFunction {
    /// The parameters a CALLER supplies, i.e. `params` without a closure's implicit env pointer
    /// (`params[0]`, `Temp(0)`). A self-`TailCall`'s `args[i]` flows into `user_params()[i]`, NOT
    /// `params[i]`; codegen's TCO back-edge applies the same offset (`env_offset`).
    pub fn user_params(&self) -> &[(Temp, Type)] {
        if self.is_closure && !self.params.is_empty() { &self.params[1..] } else { &self.params }
    }

    pub fn entry_block(&self) -> &BasicBlock {
        &self.blocks[0]
    }

    pub fn block(&self, id: BlockId) -> Option<&BasicBlock> {
        self.blocks.iter().find(|b| b.id == id)
    }

    /// The ownership convention of parameter `i` (Path-10/11 Leg 1). Fails safe to `Own` (today's
    /// behaviour) when the inference pass has not populated the table or `i` is out of range —
    /// exactly mirroring the conservative default so an un-inferred param is never treated as a
    /// borrow (which would be unsound for a consumer).
    pub fn param_convention(&self, i: usize) -> Convention {
        self.param_conventions.get(i).copied().unwrap_or(Convention::Own)
    }

    /// The physical representation of temp `t` (Stage 3: codegen's single source of truth at every
    /// packed-vs-boxed DECIDE / ASSUME site). Fails safe to `Boxed(Opaque)` if the table is empty
    /// (pass not run / synthetic function) or `t` is out of range, exactly mirroring the analysis's
    /// own fail-safe so an un-analyzed temp is never mistakenly treated as packed.
    /// Whether `t` is held by value (`Repr::Copy`): it has no reference count.
    pub fn is_copy_temp(&self, t: Temp) -> bool {
        matches!(self.repr.get(t.0 as usize), Some(crate::repr::Repr::Copy(_)))
    }

    pub fn repr_of(&self, t: Temp) -> crate::repr::Repr {
        self.repr
            .get(t.0 as usize)
            .cloned()
            .unwrap_or_else(crate::repr::Repr::boxed_opaque)
    }
}

/// Default-argument dispatch info for one function with optional parameters.
/// Used to build the runtime closure descriptor so an INDIRECT call through a
/// function value (`val g = f; g(x)`) can fill omitted trailing defaults.
#[derive(Debug, Clone)]
pub struct DefaultDescriptor {
    /// Minimum (non-partial) call arity.
    pub required: usize,
    /// Total declared parameter count.
    pub total: usize,
    /// Entry function per arity: `entries[k - required]` is the FuncId to call when
    /// `k` arguments are supplied (`required <= k <= total`). The last entry
    /// (`k == total`) is the real function; the rest are default-fill adapters.
    pub entries: Vec<FuncId>,
}

/// A full Lin module in flat IR form.
#[derive(Debug, Clone)]
pub struct LinModule {
    pub functions: Vec<LinFunction>,
    /// Maps Lin slot index → FuncId for top-level named functions.
    pub global_fn_slots: HashMap<usize, FuncId>,
    /// Maps slot index → intrinsic name for intrinsic slots.
    pub intrinsics: HashMap<usize, String>,
    /// Real FuncId → default-argument descriptor, for functions with optional params.
    /// Codegen builds a static descriptor global per entry and attaches it to closure
    /// values so indirect under-arity calls dispatch to the right default-fill adapter.
    pub default_descriptors: HashMap<FuncId, DefaultDescriptor>,
    /// An imported module: other modules call its functions.
    pub imported: bool,
    /// Per once-guarded initialiser function, the slots its `val` or `var` definition binds.
    pub initialises: HashMap<FuncId, Vec<usize>>,
    /// The whole-program effect facts (`box_shell::whole_program_alias_facts`) `rc_insert::run` was given for a closed
    /// world, kept so the passes after it (`rc_elide`, the exact verifier) judge a call's heap effects the same way.
    pub heap_facts: Option<std::sync::Arc<HashMap<String, bool>>>,
    /// The whole-program immutability facts (`immut::analyze`), set before the pass pipeline runs. `None` (a module
    /// lowered on its own, `LIN_NO_IMMUT`) means no layout is known immutable.
    /// The parameters that only read a converted copy (`monomorphize::reading_params`), by function
    /// and position.
    pub reading_params: Vec<(FuncId, usize)>,
    /// The symbols this module declares with `import foreign`, which a `Named` call may mean
    /// although a Lin function has the name too.
    pub foreign_symbols: std::collections::HashSet<String>,
    pub immutable: Option<std::sync::Arc<crate::immut::Facts>>,
}

impl LinModule {
    /// The functions this module makes a function value of: a closure, a named closure, a default-argument
    /// descriptor, an under-applied call.
    pub(crate) fn function_values(&self) -> std::collections::HashSet<FuncId> {
        let mut out = self.partially_applied();
        let mut named: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for instr in self.functions.iter().flat_map(|f| &f.blocks).flat_map(|b| &b.instructions) {
            match instr {
                Instruction::MakeClosure { func, .. } => {
                    out.insert(*func);
                }
                Instruction::MakeNamedClosure { sym, .. } => {
                    named.insert(sym);
                }
                _ => {}
            }
        }
        for (id, desc) in &self.default_descriptors {
            out.insert(*id);
            out.extend(desc.entries.iter().copied());
        }
        out.extend(self.functions.iter().filter(|f| f.name.as_deref().is_some_and(|n| named.contains(n))).map(|f| f.id));
        out
    }

    /// Functions with callers no `Call` instruction of this module shows: [`Self::function_values`], and in an
    /// imported module every named function, which any module may call. A pass that concludes something from the
    /// calls it can see must not conclude it of these.
    pub(crate) fn callers_unseen(&self) -> std::collections::HashSet<FuncId> {
        let mut out = self.function_values();
        if self.imported {
            out.extend(self.functions.iter().filter(|f| f.name.is_some()).map(|f| f.id));
        }
        out
    }

    /// The functions some call leaves under-applied: such a call makes a function value of its callee.
    pub(crate) fn partially_applied(&self) -> std::collections::HashSet<FuncId> {
        let mut out = std::collections::HashSet::new();
        for instr in self.functions.iter().flat_map(|f| &f.blocks).flat_map(|b| &b.instructions) {
            let Instruction::Call { callee, args, ret_ty: Type::Function { .. }, .. } = instr else { continue };
            let under = |f: &&LinFunction| args.len() < f.params.len();
            match callee {
                CallTarget::Direct(id) => out.extend(self.functions.iter().filter(|f| f.id == *id).filter(under).map(|f| f.id)),
                CallTarget::Named(n) => out.extend(self.functions.iter().filter(|f| f.name.as_ref() == Some(n)).filter(under).map(|f| f.id)),
                CallTarget::Indirect(_) => {}
            }
        }
        out
    }

    /// Whether a value of static type `ty` is a record or sum node whose fields never change after construction.
    pub fn immutable_value(&self, ty: &Type) -> bool {
        self.immutable.as_ref().is_some_and(|f| f.immutable_value(ty))
    }

    pub fn function(&self, id: FuncId) -> Option<&LinFunction> {
        self.functions.iter().find(|f| f.id == id)
    }

    pub fn function_mut(&mut self, id: FuncId) -> Option<&mut LinFunction> {
        self.functions.iter_mut().find(|f| f.id == id)
    }
}

/// Concrete refcounted heap value types: the set for which `lin_rc_retain`/typed-release
/// manages ownership. Includes Stage-3 NullableRecord (`T|Null` where T is a sealed record) —
/// a raw nullable `*sealed_T` pointer whose RC lives at offset 0, managed via
/// `lin_rc_retain`/`lin_sealed_release` exactly like a sealed struct.
///
/// This is the single authority shared by `lower`, `rc_elide`, and `ownership_verify`.
/// Sum types (`sum_type_eligible`) are intentionally excluded: a SumNode's ownership is
/// a class of `rc_insert`'s of its own (`managed_ty`) + the runtime KIND_SUMNODE drop walk, not
/// via this predicate (adding them would double-retain match scrutinees and leak the tree).
pub fn is_concrete_rc_ty(ty: &Type) -> bool {
    lin_check::classify::classify(ty).is_concrete_rc()
}

/// Whether the program can copy a record it shares into a map: a value has a union that shares a
/// record although a member reads it as a map ([`Type::shares_a_record_beside_a_map`]), or a dynamic
/// value, which may be such a record, is tested for or converted to a type holding a map.
pub fn program_copies_shared_records(modules: &[&LinModule]) -> bool {
    modules.iter().flat_map(|m| &m.functions).any(|f| {
        f.temp_types.values().any(Type::shares_a_record_beside_a_map)
            || f.blocks.iter().flat_map(|b| &b.instructions).any(|inst| match inst {
                // A record widened into a union is still a record, and a union's own map member taken out
                // of it is that map.
                Instruction::Coerce { from_ty, to_ty, .. } => {
                    !matches!(from_ty, Type::Object { .. }) && may_hold_record(from_ty) && holds_map(to_ty) && !has_member(from_ty, to_ty)
                }
                Instruction::IsType { val, ty, .. } | Instruction::MatchesSchema { val, target: ty, .. } => {
                    f.temp_types.get(val).is_some_and(may_hold_record) && holds_map(ty)
                }
                _ => false,
            })
    })
}

/// The static types of the values the program may freeze: what `frozen` is called with, and what is
/// converted to a part of one of those, since the value keeps what the wider type does not show.
fn frozen_types(modules: &[&LinModule]) -> Vec<Type> {
    let mut found: Vec<Type> = Vec::new();
    for func in modules.iter().flat_map(|m| &m.functions) {
        for instr in func.blocks.iter().flat_map(|b| &b.instructions) {
            let Instruction::CallIntrinsic { intrinsic: Intrinsic::Freeze, args, .. } = instr else { continue };
            let ty = args.first().and_then(|a| func.temp_types.get(a)).cloned().unwrap_or(Type::TypeVar(u32::MAX));
            if !found.contains(&ty) {
                found.push(ty);
            }
        }
    }
    if found.is_empty() {
        return found;
    }
    loop {
        let mut parts = Vec::new();
        for ty in &found {
            type_parts(ty, &mut parts);
        }
        let mut more: Vec<Type> = Vec::new();
        for instr in modules.iter().flat_map(|m| &m.functions).flat_map(|f| &f.blocks).flat_map(|b| &b.instructions) {
            let Instruction::Coerce { from_ty, to_ty, .. } = instr else { continue };
            if from_ty != to_ty && parts.contains(&to_ty) && !parts.contains(&from_ty) && !more.contains(from_ty) {
                more.push(from_ty.clone());
            }
        }
        if more.is_empty() {
            return found;
        }
        found.extend(more);
    }
}

fn type_parts<'a>(ty: &'a Type, out: &mut Vec<&'a Type>) {
    if out.contains(&ty) {
        return;
    }
    out.push(ty);
    match ty {
        Type::Object { fields, .. } => fields.values().for_each(|t| type_parts(t, out)),
        Type::Array(t) | Type::Map { value: t, .. } => type_parts(t, out),
        Type::FixedArray(ts) | Type::Union(ts) => ts.iter().for_each(|t| type_parts(t, out)),
        _ => {}
    }
}

/// Whether a value of type `ty` may hold a map. A named type is not looked into.
fn may_reach_map(ty: &Type) -> bool {
    match ty {
        Type::Object { fields, .. } => fields.values().any(may_reach_map),
        Type::Array(t) => may_reach_map(t),
        // A value of a union of records is turned into a map where it is stored as a wider type.
        Type::Union(ts) if ts.iter().filter(|t| matches!(t, Type::Object { .. })).count() > 1 => true,
        Type::FixedArray(ts) | Type::Union(ts) => ts.iter().any(may_reach_map),
        Type::Null | Type::Bool | Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8
        | Type::UInt16 | Type::UInt32 | Type::UInt64 | Type::Float32 | Type::Float64 | Type::Str
        | Type::StrLit(_) | Type::IntLit(_) => false,
        _ => true,
    }
}

fn has_member(ty: &Type, member: &Type) -> bool {
    matches!(ty, Type::Union(members) if members.contains(member))
}

fn may_hold_record(ty: &Type) -> bool {
    match ty {
        Type::Union(members) => members.iter().any(may_hold_record),
        Type::Object { .. } | Type::Named(_) => true,
        _ => ty.is_any_val(),
    }
}

/// Whether this is a string-keyed map, or a list or map of them. A record with a map field is not one.
fn holds_map(ty: &Type) -> bool {
    match ty {
        Type::Union(members) | Type::FixedArray(members) => members.iter().any(holds_map),
        Type::Array(element) => holds_map(element),
        Type::Map { key, value, .. } => !key.is_integer() || holds_map(value),
        _ => false,
    }
}

/// Whether any module reads a value through `lin_view_as`.
pub fn program_reads_views(modules: &[&LinModule]) -> bool {
    view_targets(modules).next().is_some()
}

type ViewTarget<'a> = (&'a Type, &'a [(String, Type)]);

fn view_targets<'a>(modules: &'a [&'a LinModule]) -> impl Iterator<Item = ViewTarget<'a>> {
    modules.iter().flat_map(|m| &m.functions).flat_map(|f| &f.blocks).flat_map(|b| &b.instructions).filter_map(|i| match i {
        Instruction::CallIntrinsic { intrinsic: Intrinsic::FromJson { view: true, target, named_defs, .. }, .. } => {
            Some((&**target, named_defs.as_slice()))
        }
        Instruction::CallIntrinsic { intrinsic: Intrinsic::Narrow { target, .. } | Intrinsic::ConvertContainer { target }, .. } => Some((&**target, &[][..])),
        _ => None,
    })
}

/// The records a view may have to copy, and so make read-only: every record type that a view's target
/// holds, known by its field names.
#[derive(Clone, Default)]
pub struct CopiedRecords {
    fields: std::collections::HashSet<Vec<String>>,
    /// A target holds a type whose records cannot be listed.
    any: bool,
    /// A target holds a list of numbers or booleans, which a view may copy too.
    flat_lists: bool,
    /// The records a call through a function value may copy.
    call_copies: std::collections::HashSet<Vec<String>>,
    /// A call through a function value may copy a record into a sum's node.
    sum_call_copies: bool,
    /// The program calls `frozen`, whose values are marked read-only as copies are.
    freezes: bool,
    /// A frozen value may hold a map.
    frozen_maps: bool,
    /// The records a frozen value may hold, listed apart from `fields`: only some of their writes look
    /// for the mark, so that the rest cost nothing (PERFORMANCE.md § `frozen()`).
    frozen_fields: std::collections::HashSet<Vec<String>>,
    frozen_any: bool,
    /// A frozen value may hold a list of numbers or booleans.
    frozen_flat_lists: bool,
}

fn sorted_names<'a>(fields: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut names: Vec<String> = fields.cloned().collect();
    names.sort_unstable();
    names
}

impl CopiedRecords {
    pub fn of(modules: &[&LinModule]) -> Self {
        let mut found = CopiedRecords::default();
        for (target, named) in view_targets(modules) {
            found.add_target(target, named);
        }
        for i in modules.iter().flat_map(|m| &m.functions).flat_map(|f| &f.blocks).flat_map(|b| &b.instructions) {
            let Instruction::CallIntrinsic { intrinsic: Intrinsic::MarkCallCopy { target }, .. } = i else { continue };
            found.add_call_copy(target);
        }
        let mut frozen = CopiedRecords::default();
        for ty in frozen_types(modules) {
            found.freezes = true;
            frozen.add_target(&ty, &[]);
            found.frozen_maps |= may_reach_map(&ty);
        }
        found.frozen_fields = frozen.fields;
        found.frozen_any = frozen.any;
        found.frozen_flat_lists = frozen.flat_lists || frozen.any;
        found
    }

    pub fn freezes(&self) -> bool {
        self.freezes
    }

    pub fn freezes_maps(&self) -> bool {
        self.frozen_maps
    }

    /// Record that the program converts to `target` by copying.
    pub fn add_target(&mut self, target: &Type, named: &[(String, Type)]) {
        self.add(target, named, &mut Vec::new());
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && !self.any && !self.flat_lists
            && self.frozen_fields.is_empty() && !self.frozen_any && !self.frozen_flat_lists
    }

    /// Record that a function value converts wider records to `target` by copying.
    pub fn add_call_copy(&mut self, target: &Type) {
        self.add_target(target, &[]);
        match crate::anon_safety::param_copy_target(target) {
            Some(Type::Object { fields, .. }) => {
                self.call_copies.insert(sorted_names(fields.keys()));
            }
            Some(_) => self.sum_call_copies = true,
            None => {}
        }
    }

    /// Whether a function value's wrapper must mark the copy it converts to a record of these fields.
    pub fn marks_call_copies<'a>(&self, fields: impl Iterator<Item = &'a String>) -> bool {
        !self.call_copies.is_empty() && self.call_copies.contains(&sorted_names(fields))
    }

    /// Whether a function value's wrapper must mark the sum node it converts its argument to.
    pub fn marks_sum_call_copies(&self) -> bool {
        self.sum_call_copies
    }

    pub fn may_copy_flat_lists(&self) -> bool {
        self.flat_lists || self.any
    }

    pub fn may_freeze_number_lists(&self) -> bool {
        self.frozen_flat_lists
    }

    pub fn may_freeze_record<'a>(&self, fields: impl Iterator<Item = &'a String>) -> bool {
        self.frozen_any || (!self.frozen_fields.is_empty() && self.frozen_fields.contains(&sorted_names(fields)))
    }

    pub fn may_hold<'a>(&self, fields: impl Iterator<Item = &'a String>) -> bool {
        if self.any {
            return true;
        }
        if self.fields.is_empty() {
            return false;
        }
        let mut names: Vec<String> = fields.cloned().collect();
        names.sort_unstable();
        self.fields.contains(&names)
    }

    fn add<'a>(&mut self, ty: &'a Type, named: &'a [(String, Type)], seen: &mut Vec<&'a str>) {
        match ty {
            Type::Object { fields, .. } => {
                let mut names: Vec<String> = fields.keys().cloned().collect();
                names.sort_unstable();
                self.fields.insert(names);
                fields.values().for_each(|t| self.add(t, named, seen));
            }
            Type::Array(t) => {
                self.flat_lists |= t.is_flat_scalar() || matches!(**t, Type::Bool);
                self.add(t, named, seen)
            }
            Type::Map { value: t, .. } => self.add(t, named, seen),
            Type::FixedArray(ts) | Type::Union(ts) => ts.iter().for_each(|t| self.add(t, named, seen)),
            Type::Named(name) => {
                if !seen.contains(&name.as_str()) {
                    seen.push(name);
                    match named.iter().find(|(n, _)| n == name) {
                        Some((_, t)) => self.add(t, named, seen),
                        None => self.any = true,
                    }
                }
            }
            Type::Null | Type::Bool | Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8
            | Type::UInt16 | Type::UInt32 | Type::UInt64 | Type::Float32 | Type::Float64 | Type::Str
            | Type::StrLit(_) | Type::IntLit(_) => {}
            _ => self.any = true,
        }
    }
}

/// The functions, as (module, index), reachable from the entry module's top level through direct calls,
/// closures, default-argument entries, named imports and the init of every module whose code is reached.
/// `modules` is the entry module first, then the imports; `roots` are further functions that are reached.
fn reachable_functions(modules: &[&LinModule], roots: impl IntoIterator<Item = (usize, usize)>) -> std::collections::HashSet<(usize, usize)> {
    use std::collections::{HashSet, VecDeque};
    let mut by_name: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
    for (m, module) in modules.iter().enumerate() {
        for (f, func) in module.functions.iter().enumerate() {
            if let Some(n) = &func.name {
                by_name.entry(n.as_str()).or_default().push((m, f));
            }
        }
    }
    let by_id: Vec<HashMap<FuncId, usize>> =
        modules.iter().map(|m| m.functions.iter().enumerate().map(|(f, func)| (func.id, f)).collect()).collect();
    let mut seen: HashSet<(usize, usize)> = HashSet::new();
    let mut reached_modules: HashSet<usize> = HashSet::new();
    let mut work: VecDeque<(usize, usize)> = roots.into_iter().collect();
    work.extend(by_id.first().and_then(|ids| ids.get(&FuncId(0))).map(|&f| (0, f)));
    while let Some((m, f)) = work.pop_front() {
        if !seen.insert((m, f)) {
            continue;
        }
        if reached_modules.insert(m) {
            if let Some(&init) = by_id[m].get(&FuncId(0)) {
                work.push_back((m, init));
            }
        }
        let local = |id: FuncId| by_id[m].get(&id).map(|&g| (m, g));
        if let Some(desc) = modules[m].default_descriptors.get(&modules[m].functions[f].id) {
            work.extend(desc.entries.iter().copied().filter_map(local));
        }
        for instr in modules[m].functions[f].blocks.iter().flat_map(|b| b.instructions.iter()) {
            match instr {
                Instruction::Call { callee: CallTarget::Direct(id), .. } | Instruction::MakeClosure { func: id, .. } => {
                    work.extend(local(*id));
                }
                Instruction::Call { callee: CallTarget::Named(n), .. } | Instruction::MakeNamedClosure { sym: n, .. } => {
                    work.extend(by_name.get(n.as_str()).into_iter().flatten().copied());
                }
                _ => {}
            }
        }
    }
    seen
}

/// Removes from every imported module the functions the program cannot reach, so that no later pass and
/// no part of code generation works on them. The entry module keeps all of its own.
pub fn prune_unreachable(entry: &LinModule, imports: &mut [&mut LinModule]) {
    let reached = {
        let modules: Vec<&LinModule> = std::iter::once(entry).chain(imports.iter().map(|m| &**m)).collect();
        reachable_functions(&modules, (0..entry.functions.len()).map(|f| (0, f)))
    };
    for (m, module) in imports.iter_mut().enumerate() {
        let mut index = 0;
        let mut removed = std::collections::HashSet::new();
        module.functions.retain(|func| {
            let keep = reached.contains(&(m + 1, index));
            index += 1;
            if !keep {
                removed.insert(func.id);
            }
            keep
        });
        module.global_fn_slots.retain(|_, id| !removed.contains(id));
        module.default_descriptors.retain(|id, _| !removed.contains(id));
        module.initialises.retain(|id, _| !removed.contains(id));
    }
}

/// Whether the program can reach a boundary that catches a fault and carries on: an intrinsic that spawns a
/// thread or, with `test_guards`, `std/test`'s guard around a test body. Merely importing a library that has one
/// does not count. `modules` is the entry module first, then the imports.
pub fn program_catches_faults(modules: &[&LinModule], test_guards: bool) -> bool {
    reachable_functions(modules, []).into_iter().any(|(m, f)| {
        modules[m].functions[f].blocks.iter().flat_map(|b| &b.instructions).any(|instr| match instr {
            Instruction::CallIntrinsic { intrinsic, .. } => intrinsic.spawns_threads(),
            Instruction::Call { callee: CallTarget::Named(n), .. } => test_guards && n == "lin_test_guard",
            _ => false,
        })
    })
}

impl LinFunction {
    /// Whether this `Index` reads a record pointer out of the list, taking no reference.
    pub fn borrows_record(&self, object: Temp, key_ty: &Type, result_ty: &Type) -> bool {
        key_ty.is_integer() && self.borrowed_record_lists.contains(&object) && crate::lower::is_sealed_scalar_repr(result_ty)
    }
}
