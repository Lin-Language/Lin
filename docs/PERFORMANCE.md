# Lin performance

How Lin's performance is measured, the optimisations and representation techniques the compiler and
runtime use, the approaches that were measured and rejected, and where Lin stands against other
languages. Performance-motivated ADRs live here under their stable numbers; the index of all ADRs is at
the top of [`DECISIONS.md`](DECISIONS.md). The pass mechanics are in [`COMPILER.md`](COMPILER.md) and
the heap layouts in [`MEMORY_MANAGEMENT.md`](MEMORY_MANAGEMENT.md).

The one-line summary: typed, statically shaped Lin compiles to code at or near Rust and Go speed;
`AnyVal`-typed data is a tag dispatch plus a hash probe per access and an optimisation barrier, so it is
the slow path by design.

---

## 1. Benchmarking process

### 1.1 The suites

**Lin-only benchmarks** (`benchmarks/*.lin`, `benchmarks/run.sh`). Compiled Lin against compiled Lin
across compiler changes. Most target 0.5–2 s; the `micro_*.lin` files isolate one code shape each and are
deliberately small. When an optimisation lands, a benchmark that targets it lands with it.

**Cross-language suite** (`benchmarks/compare/`, `compare.sh`; details in its `README.md`). Seventeen
workloads in Lin, Rust, Go, Node and Python (Python opt-in, `async_io` run directly): dijkstra, interp,
parallel, recursion, pipeline, records, async_io, nbody, knucleotide, binarytrees, revcomp, closures,
optres, bytecode, analytics, csvparse, hashjoin.
- **Correctness gate.** Every implementation prints exactly one `RESULT=<int>`. The first language's value
  is the reference; any other value marks the cell `MISMATCH`. A timing is meaningful only when all agree.
- **The 500 ms rule.** Each workload is sized so the fastest compiled language runs for at least ~500 ms
  and Lin for roughly 1–2 s, so process start-up and scheduler noise are a small fraction and a 10% change
  is visible. Smaller sizes collapsed real gaps towards 1x. `pipeline` is the exception (Lin fuses it to
  tens of ms; scaling it for Lin would make the other languages take minutes).
- **Fairness rules.** Matched algorithm over matched idiom; identical data structures and sizes (e.g.
  dijkstra uses a linear-scan priority queue and integer-indexed arrays everywhere, and generates its
  graph in code so no language pays a parse cost); default optimised builds (`rustc -O`, `go build`,
  Lin O2); single-threaded workloads use no threads; parallel uses each language's native parallelism
  with 8 workers (Python `multiprocessing`); async uses bounded concurrency 50 everywhere; one warm-up run;
  same machine and session only. Whole-process wall-clock, start-up included, min of `RUNS` (default 5).
- `compare.sh` rebuilds the release runtime archive before timing (unless `FAST_BUILD=1`) and records its
  md5 in the results header, because cargo's staleness detection cannot be trusted across worktrees.

**RAPTOR** (`benchmarks/compare/raptor/`, `bench.sh`). A port of the planarnetwork RAPTOR journey planner
over the full UK rail GTFS feed, in five languages; the Lin version is `lin-manually-typed/`. Phases are
reported separately: LOAD (parse the feed), PREP (build indexes), GROUP (24 group-station queries), RANGE
(next 20 journeys for 5 pairs). The digest gate requires `group=26203913 range=773022892 journeys=139` in
every language. Run Lin with `LANGS=lin` (it is skipped by default); `bench.sh` builds a release compiler
and runtime. The Lin unit suite (`lin test benchmarks/compare/raptor/lin-manually-typed/`) checks leg
contents, which the digest does not; run it as well.

### 1.2 How to measure

- **Release only.** Release compiler *and* release runtime, including the shared-refcount flavour:
  `cargo build --release -p lin-runtime -p lin-runtime-shared -p lin`. The debug runtime makes every
  runtime call several times more expensive, which inverts the result of anything that inlines or removes
  a runtime call (a debug-measured −18% on RAPTOR was a +2.5% release regression).
- **Interleaved, min of N.** Build every variant first, then time them interleaved (A/B/A/B), at least 7
  runs, and compare minima. Cross-batch comparisons pick up machine drift.
- **Quiet machine.** Hold the exclusive benchmark lock where one exists (`perf-lock`, or the
  `lin-orch/bench` wrapper used by `scripts/bench_ab.sh`), and discard runs taken at load average ≥ 16.
  Thread-heavy programs are bimodal when the scheduler places threads freely; pin them
  (`taskset -c 2,3`) and compare the 25th percentile.
- **Instruction counts.** `valgrind --tool=callgrind` on a binary built with `LIN_NO_AVX512=1` (valgrind
  cannot decode AVX-512; `LIN_NO_OPT=1` would change what is measured). Ir is deterministic and is the
  right signal on a loaded machine, but it cannot see branch mispredictions or cache misses, so a change
  justified by Ir must also be confirmed on wall time.
- **Code layout.** A few-percent change on a call-bound program with identical IR is usually function
  placement. `benchmarks/layout-check.sh` re-links a program with 0–112 bytes of padding to measure the
  spread; release builds align functions to 64 bytes by default (`LIN_LAYOUT_FLAGS`).

Tools:

| Tool | Use |
|---|---|
| `benchmarks/ab.sh <lin> <out.tsv> [filter]` | Build every benchmark with one compiler, then time it: min ms, max RSS, binary size. Run once per compiler and compare. `SRCS=` overrides the list. |
| `scripts/bench_ab.sh <base-ref> <new-ref>` | Ref-vs-ref regression gate: builds both refs in worktrees, times everything (incl. a RAPTOR load) interleaved, flags programs ≥ 30 ms that got more than 3% slower and re-times suspects. |
| `scripts/ir_snapshot.py --check` / `--update` | Counts `@lin_*` runtime call sites per benchmark function at `LIN_NO_OPT=1` (`benchmarks/ir-snapshots/`). A rise fails CI (more boxing, allocation, RC or hashing in a hot path); a drop is reported and banked with `--update` in the PR that causes it. A claimed byte-identical refactor shows no diff. |
| `scripts/ir_compare.py` | Full LLVM IR comparison of all benchmark builds between two compilers, for "identical code" claims. |
| `LIN_EMIT_IR=1` | Write the `.ll` next to the binary to read what a loop actually does. |

Pitfalls that have cost real time:
- **Self-time is not wall time.** Removing *serialising* work on the hot path (a string `memcmp` per probe,
  an owning clone, an allocation the loop waits on) moves the clock. Removing *overlapped* work (a
  well-predicted indirect call, header reloads stalled on element loads) does not, whatever its share of
  samples. RAPTOR's boxed-closure dispatch was 40% of self time and worth −1%; its string-key hashing was
  30% and worth −25%.
- A crude probe that deletes work (skip a bounds branch) is a ceiling for deletion, not for a sound pass
  that lets LLVM re-schedule; the crude bounds probe was slower, the sound pass faster.
- A parked negative result may be an implementation artefact: string interning measured 3–4% behind a
  global mutex and −22% with a thread-local table.
- Re-profile on the current head; with many concurrent branches a profile goes stale quickly.

### 1.3 Verification modes

Every representation or RC change is checked for correctness as well as speed. Green unit tests are
necessary, not sufficient: a wrong-representation read is often invisible to ASan, so the real workload
shapes (build in a function and return, store in a container and read back) and the RAPTOR build and
digest are part of the gate.

| Switch / tool | What it checks |
|---|---|
| `LIN_VERIFY_RC=strict` | Static RC-balance verifier (`rc_verify.rs`), conservative. |
| `LIN_VERIFY_RC=exact` | Exact per-class reference counting model (`rc_exact.rs`, ADR-116); fails the build. CI runs it over stdlib, examples, tests and RAPTOR. |
| `LIN_VERIFY_IMMUT=1` | Every record field write checks at run time that its layout is not one the immutability analysis called immutable (`=force` claims all immutable, to test the check). |
| `LIN_VERIFY_ARRAY_FORM=1` | Compiles the form checks back into trusted sum-array reads and aborts on a miss. |
| `LIN_VERIFY_STATIC_IS=1` | Compiles each statically decided `is` test with the structural probe beside it and aborts on disagreement. |
| `LIN_CONV_DRIFT=1` | Codegen performs no conversion the conversion table (ADR-110) does not name. |
| `LIN_SANITIZE=address` | AddressSanitizer on the generated code, linked against the mimalloc-free ASan runtime (`scripts/build-asan-runtime.sh`). Use `ASAN_OPTIONS=detect_leaks=1` for leak checks. |
| Leak-count runtime | `scripts/build-leakcount-runtime.sh`; programs print `LEAK_COUNT: live_allocs=… live_bytes=…`. The boundary fuzzer's oracle compares growth between 1 and 4 repetitions. |
| Same-binary A/B switches | `LIN_NO_IMMUT`, `LIN_NO_COPY`, `LIN_NO_DPS`, `LIN_NO_OPT`: turn one optimisation off to bisect or measure it. |

Differential stdout probes (same program, two compilers, diff the output) catch `is`/narrowing fast-path
bugs that suites miss; keep one for any change to `is` on `T | Null`.

---

## 2. Optimisation catalogue

Entries without an ADR are short; "where" is the crate and file. Effects are the durable headline
figures, measured as in §1.2.

### 2.1 Representation

#### ADR-015: Unboxed scalar representation

Numeric and boolean types are bare LLVM scalars (`Int32` → `i32`, `Float64` → `double`, `Boolean` → `i1`);
arithmetic, comparisons and calls on them involve no boxing. Strings, arrays, records and closures are
pointers to refcounted heap objects. Only union-, `AnyVal`- and generically typed values use a
`TaggedVal*` box (16 bytes: tag + payload). This is what the type checker buys: a tree-walking interpreter
boxes everything and is typically 50–200x slower.

#### ADR-040: Flat scalar arrays

An array whose element type is a fixed-width scalar (`Int8`…`UInt64`, `Float32`, `Float64`) is a packed
buffer of element-width slots with no per-element tag; `UInt8[]` is a byte buffer. The representation is
chosen statically (`is_flat_scalar` in codegen, which must match the runtime's family set). Conversions to
the tagged form happen only where a flat array meets a dynamic context (`lin_flat_to_tagged_*`), and
`concat`/`slice`/`append` preserve the flat form. In-place iteration over packed arrays without
materialising them measured about 4.5x.

#### ADR-057: Sealed records: packed struct layout

A record is a packed struct `[u32 rc | u32 size | heap_desc | named_desc | fields…]`: scalars inline at
natural alignment, heap fields as 8-byte owned pointers, other fields as 16-byte tagged slots (ADR-118).
The heap descriptor drives retain/release/freeze/transfer without static types; the named descriptor gives
field access by name for dynamic consumers. A field read is a constant-offset load. Compatibility stays
structural; a value of another layout is projected by a non-mutating copy at the boundary, so a layout is
never reinterpreted.

Measured against the same code typed `AnyVal`: about 83x on an access-bound scalar-record loop, about 4x
on the `records` workload. At first only named records were sealed; the representation reset made every
record packed (ADR-069, ADR-118, ADR-121 in `DECISIONS.md`).

**Rejected.** Sealing by shape regardless of naming (later done, once boxed fallbacks were removed);
an opt-in `sealed` keyword; reinterpreting a wider value in place (unsound under width subtyping).

#### ADR-105: Record arrays are pointer-backed; the inline form is produced only by `frozen()`

`R[]` is a pointer-backed array (`elem_tag` 0xFD): elements are shared records, so `rows[i]["f"] = v`
reaches the element. `frozen()` repacks such arrays into the contiguous inline form (0xFE), which otherwise
exists only for detached read-only copies; every compiled read dispatches on the runtime `elem_tag`, and
an array built from a frozen source for further writes is 0xFD again.

The columnar (0xFC) layout and the compile-time decision to build 0xFE arrays were deleted: neither fired on
any benchmark (programs build arrays store-then-push), the compile-time inline flag gave arrays value
semantics contrary to the spec, and every array consumer carried an arm for each. Columnar may return as an
explicit opt-in; inline arrays of immutable records were re-measured since and parked (§3).

#### ADR-064: Unboxed sum types (`SumNode`)

A union of at least two packed records sharing a distinct string-literal discriminant is a heap `SumNode`
`[rc | size | desc | tag | pad | payload]` (the header mirrors a record's, so RC works unchanged). Dispatch is
an O(1) tag switch; fields are constant-offset reads; recursive children are owned pointer slots released by
a descriptor walk. Variants may carry heap fields (folded from ADR-067).

In a boxed slot (a record field of union type, a map value, an `AnyVal`) a node stays packed inside a
`TAG_SUMNODE` box; readers dispatch on the tag, so store and read need no static agreement. Genuinely
dynamic consumers (printing, `==`, JSON, spread, transfer) materialise through a per-type materialiser.
Sum arrays store packed nodes and read them without allocating (380 → 41 ms on 10^7 element reads; the
`bytecode` VM 1.37 → 0.15 s at the time).

**Lesson.** ASan-green is not correct for representation changes: two of the bug classes found here were
logic errors visible only on build-and-return and store-and-read-back shapes.

#### ADR-095: Nullable records are one raw pointer

`R | Null` for a packed record `R` (including the self-recursive form `Tree | Null`) is a raw nullable
pointer to `R`'s struct, never a box. It is boxed (`TAG_RECORD` / `TAG_NULL`) only at dynamic boundaries.
A recursive child read is unrolled one level in the checker so recursive and non-recursive forms take the
same paths, a literal checked against `R | Null` is built packed, `match` over `is Null` / `is R` tests the
pointer (a recursive traversal is O(n)), and equality against `null` is a pointer test. Folded from
ADR-067: an *untagged* raw pointer escaping to dynamic consumers was unsound; the rule that made it sound is
that every crossing to a `TaggedVal*` converts, keyed on the proven representation.

#### ADR-099: `S | Null` is a nullable `*SumNode`

A value of type `S | Null` (`S` an eligible sum) is a raw `*SumNode` or null (`Layout::NullableSumNode`):
no conversion between `S`, `S | Null`, `Null` and other spellings of the same sum with the same node layout
(`Type::same_sum_tags` compares tags and payload layout); everything else converts explicitly. RC is the
concrete pointer model (null-safe retain/release). `match` is a null test then the tag switch. A recursive
sub-union narrowed out of a match is kept on the boxed path; a call or nested match on the narrowed value
reads it at its stored sum type, so hot recursive walks stay free. Before this, every `Expr | Null` call
materialised the child subtree (O(n·depth)); after, the nullable walk costs the same as the non-nullable
one. (Folded from ADR-098: a slot-only stage was not viable, and the ASan CI leg had to instrument
generated code with the mimalloc-free runtime to see heap misuse.)

#### ADR-100: Nullable sum children are inline slots

A variant field `E | Null` naming the sum itself is an 8-byte nullable `*SumNode` slot: constructed by
storing the pointer, read as a borrowed load, materialised and projected with null arms. A sum-alias
registry (persisted in `TypedModule.sum_aliases`, restored on cache hits) tells a sum self-reference apart
from a variant record's own alias. Drops recurse directly to depth 64 and hand deeper subtrees to an
iterative loop, so deep trees drop in constant stack without slowing shallow ones. A depth-22 tree with
nullable children went from about 10x the time and 8x the memory of the non-nullable tree to parity.

#### ADR-101: Nullable record fields in sums; un-narrowed sum reads

A `P | Null` record field inside a variant is a nullable record slot, including a variant's own
`B | Null` (told apart from a sum child by a layout-keyed record-alias registry). A field read on an
un-narrowed sum value is a tag test plus a constant-offset load (a `SumTagEq` chain over the variants that
have the field), not a materialisation of the receiver. Un-narrowed reads over a depth-16 tree went from
seconds to milliseconds.

#### Other representation techniques

| Technique | Where | Effect |
|---|---|---|
| Keep-packed boxes: a record or sum node in a union/`AnyVal` slot is boxed by pointer (`TAG_RECORD`, `TAG_SUMNODE`), same-layout records alias instead of copying | codegen `boxing.rs`, `Type::union_keep_packed_record_safe` | removed a whole-graph materialisation per iteration in RAPTOR's hottest loop |
| Flat nullable scalars: `Scalar \| Null` held as `{ i1, i64 }` when every def and use allows it | `lin-ir/src/repr.rs` (`mark_flat_nullable`) | no box per optional scalar |
| Register pair for `Scalar \| Object` (`Int64 \| Error`): `{ i8 tag, i64 payload }`, owning only when it holds the object | `lin-ir/src/flat_box.rs` | the scalar case allocates nothing |
| Integer-literal unions as 4-byte `i32` record slots (`Type::is_pure_int_lit_union`) | codegen `types.rs` | let RAPTOR's `RouteScanner` pack; −12% GROUP |
| Typed maps: SwissTable `LinMap`; integer keys stored raw (dense layout for unsigned keys); flat-scalar values stored inline in the slot, no box | `lin-runtime/src/map.rs`, codegen | O(1) vs the deleted O(n) association list (100–490x at 10k–80k keys); no value RC for scalar maps |
| Immortal constants: string literals as rodata `LinString`s, read-only scalar tables and empty array literals as constants, static closures, cached small-int and one-character strings | codegen `literals.rs`, runtime | no runtime call or allocation per literal use |
| Copy records (ADR-147) and literal-union erasure (ADR-148) | §2.5 | |

### 2.2 Ownership and reference counting

Reference counts are placed by the ownership insertion pass (ADR-126 in `DECISIONS.md`), Perceus-style:
a value holds a token while live, the last use moves it, borrow-only uses need no count. The passes
below remove or avoid what remains.

| Technique | Where | Effect |
|---|---|---|
| RC elision: drop Retain/Release pairs with no interfering instruction between them; parameter conventions (`Borrow`, `Inout`) are threaded across modules so calls into imports do not block elision | `lin-ir/src/rc_elide.rs` | −5% GROUP from cross-module conventions alone |
| Borrowed reads: a field, element or map-get result used read-only and not escaping is a borrowed view, no clone | `rc_insert`, `rc_elide` | RAPTOR clones −53%, −8–12% |
| Immutable globals and immutable pinned records: reads need no reference across calls and stores | `rc_insert::immutable_pinned`, ADR-146 | nbody 1319 → 779 ms (globals) |
| Escape analysis: non-escaping all-scalar records live in an entry-block alloca with their RC deleted; non-escaping scalar `var` cells are stack slots promoted to registers | `lin-ir/src/escape.rs` | `records` 3.5 s → 0.58 s; RAPTOR GROUP −31% (loop-captured cells) |
| Destination passing: a function returning a record it just built gets an `f$dps(dest, …)` entry writing into the caller's stack storage | `lin-ir/src/dps.rs` | interp −8% Ir |
| Moves at last use: a last-use field value moves into a record literal; `push` of a last-use record takes over its reference | `rc_insert`, lowering | |
| `frozen()`: immortal graphs make RC a read-only check; deep RC walks skip frozen graphs | `lin-runtime/src/frozen.rs` | |
| Generated per-type drop and element-drop functions instead of the runtime's descriptor walk (guarded by a descriptor compare) | codegen | binarytrees −22% Ir, interp −8% |
| LLVM-visible, non-zeroing allocation: records and sum nodes are allocated with `lin_obj_alloc` (an LLVM allocation family) and their headers written inline, so LLVM can delete dead constructions | codegen, `lin-runtime` | binarytrees −17.5% Ir |
| Two runtime flavours: atomic counts only in programs that spawn threads; `nounwind` user functions unless they do | ADR-022, ADR-028 | plain RC on the single-threaded hot path (~4% saved) |

### 2.3 Calls, closures and control flow

#### ADR-016: Tail calls by loop transform

A direct self tail call stores its arguments into the parameter slots and branches back to a `tco_loop`
header; `mem2reg` turns the slots into phis, giving a native loop in constant stack (the guarantee of spec
§28.3). Mutual tail recursion is not optimised. The tail position is marked by the checker (`is_tail`).

**Rejected.** A trampoline: a heap allocation per call and more call-site machinery.

#### ADR-019: Iterators and inline `for` loops

`for` over an array is an inline index loop; `range(a, b).for(f)` fuses into an `i32` counter loop
(`lower_range_for`) with no iterator allocated; a literal lambda body is spliced into the loop rather than
called. A general `Iterator` is a runtime struct driven through its protocol functions.

#### ADR-044: Generic combinators and literal-lambda inlining

`map`/`filter`/`reduce` are generic (`map<T, U>(arr: T[], f: (T) => U): U[]`), so a monomorphic call site
specialises at the concrete element type. When the callback is a literal lambda (capturing or not), the
call is rewritten to the intrinsic with the lambda visible and its body is inlined into the loop: no
closure, no per-element box, unbox or indirect call; a scalar `reduce` accumulator is carried unboxed in
the loop phi. Chains fuse into one counted loop with no intermediate arrays. A stored or passed `Function`
value takes the boxed closure path. `filter` retains the elements it keeps (they are borrowed from the
source); `map` moves its fresh results.

Measured about 10x at `-O2` on `array_pipeline`; the `pipeline` workload runs in tens of ms where Rust,
Go and Node materialise every stage. The win comes from removing the closure call: LLVM cannot elide the
boxed closure ABI's per-element allocation and indirect call.

#### ADR-065: One combinator loop emitter, flatMap fusion, lambda-set devirtualisation

- `emit_combinator_loop` (`lin-ir/src/lower/combinator.rs`) is the single counted-loop scaffold for every
  combinator and `while`, parameterised by element access and early exit, with a latch block for the
  back edge.
- `flatMap` fuses as a push-model inner loop over each produced array instead of splitting the chain.
- A combinator called with a named top-level function as its callback is specialised per callback
  identity, turning the per-element boxed indirect call into a direct call (2.5x on a `find`/`some`
  microbenchmark). Higher-order functions are specialised per known callback in general, not by a name
  list.

The ownership-convention part of this ADR (`Convention` facts consumed site by site) is superseded by the
ownership insertion pass (ADR-126); `LIN_OWNERSHIP_SHADOW` remains as a report-only check.

#### Other call and control-flow techniques

| Technique | Where | Effect |
|---|---|---|
| Monomorphisation of generics, including `Number` (ADR-014) and imported generics (ADR-043) | `lin-ir/src/monomorphize.rs` | native code per type, no boxing |
| Typed closure entry: closures over scalar, `String` and packed-record signatures carry a second entry taking raw arguments; anonymous closures return raw scalars or owned strings | codegen `call.rs`, `lin-ir/src/unbox_closure_ret.rs` | 2 → 0 allocations per call for `(Int64) => Int64` |
| A capture-free local function is called by name, not through a closure | lowering | |
| Native specialisations of `sortBy`/`minBy`/`maxBy`/`partition`/`sort`/`groupBy`/… over record arrays; `sortBy` as a runtime index sort | stdlib + lowering | |
| Bounds-check elision: forward dataflow proves `0 <= i < len` and emits a plain load | `lin-ir/src/bounds_elide.rs` | nbody −10% |
| Positive-only indexing: a negative index is out of bounds (`arr[-1]` faults; use `.at(-1)`), so a check is one unsigned compare | codegen, runtime | |
| Unchecked sum-array reads where the array provably holds only packed nodes | `lin-ir/src/array_form.rs` | bytecode 35 → 25 ms |
| Module `var`s kept in registers across loops that only call the runtime | codegen | |
| Redundant-read elimination, box/unbox cancellation, narrow-then-rebox cancellation, dead boxed-union results, pure-value sinking | `redundant_read.rs`, `box_unbox_elide.rs`, `union_roundtrip.rs`, `dead_union_result.rs`, `sink_pure_val.rs` | |
| One pass pipeline for the entry module and every import (stdlib included) | `lin-ir/src/pipeline.rs` | a hot loop in an imported module −63% Ir |
| Static `is` on unions; `is Error` as one fused inline test; typed structural equality per layout; inline compares against literals | codegen `match.rs`, `arith.rs` | `micro_record_eq` −85% Ir; optres −56% Ir |
| Math intrinsics: `sqrt`/`abs`/`floor`/`ceil` lower to LLVM intrinsics | codegen | |

### 2.4 Runtime and strings

| Technique | Where | Effect |
|---|---|---|
| mimalloc is the default allocator (`mimalloc-allocator` feature) | `lin-runtime` | RAPTOR LOAD −49% |
| SwissTable `LinMap` with control-byte probes, inline capacity check, scalar fast paths | `lin-runtime/src/map.rs` | ~17% on hot small maps |
| The string hash is cached in the `LinString` header and checked before `memcmp` | runtime, codegen | RAPTOR −25% |
| Strings parsed from CSV are interned in a thread-local table, so equal keys are the same object and compare by pointer | `lin-runtime` | RAPTOR GROUP −22% |
| Cached ASCII state makes `charCode`/`at`/`length` O(1) on ASCII strings | runtime | |
| Map-key fusion: a substring used only as a map key is looked up from the source bytes; `m[k] = f(m[k])` is one upsert probe (string and integer keys) | `lin-ir/src/substr_map_fuse.rs`, `getset_map_fuse.rs` | knucleotide 216 → 115 ms |
| Single-allocation typed interpolation; digit writes straight into the buffer | runtime `strbuf` | |
| Open-coded array length, flat push and tagged-slot stores | codegen | |

### 2.5 Whole-program facts

#### ADR-146: Record immutability is inferred whole-program

**Context.** Records are reference types, so every pass had to assume a call or store could change any
field. Almost no Lin program writes a record field: 935 of 949 layouts across the examples, benchmarks,
stdlib tests and RAPTOR are never written, and every stdlib layout is immutable. Counting writes per static
type is unsound, because a record can be written through `AnyVal`, a boxed union, a generic or an alias.

**Decision.** `lin_ir::immut` computes, over the lowered IR of the entry module and every import, the record
layouts no instruction can write after construction; a field of such a layout may be treated as a constant
of the object. This is a compiler invariant: any new way of writing a record field must be a write the
analysis sees, and `LIN_VERIFY_IMMUT=1` checks it.
- The unit is the physical layout, keyed by the same descriptor rows codegen emits
  (`Codegen::record_layout_key`), never finer than the runtime's alias test.
- Conversions between layouts copy, so only identity conversions alias layouts.
- Dynamic values are tracked by value flow, each dynamically typed temp its own class; only what reaches a
  dynamic heap slot, a capture or unseen code joins the global class.
- The fact belongs to the program, not the type: one write anywhere, including a dependency, makes the
  layout mutable (`LIN_IMMUT_REPORT=1` names it). Behaviour never depends on it.

**Consumers.** Borrowed reads of immutable pinned records need no reference across calls; redundant-read
elimination keeps them across calls; Copy records (ADR-147). On its own the analysis measured no change:
hot field reads were already constant-offset loads. Marking loads `!invariant.load` was tried and removed:
no gain, and unsound once a callee is inlined into a loop that rebuilds the record in a reused stack slot.

**Open.** Making mutation opt-in on the type (`mut`) is undecided, and must be decided before a layout's
*representation* depends on the fact (see the inline-array result in §3).

#### ADR-147: Immutable all-scalar records are held by value

**Context.** A small all-scalar record (an instruction, a point, a `{ found, index }` result) was always a
counted heap object. With ADR-146, value and reference semantics cannot be told apart for immutable layouts.

**Decision.** A value of an immutable, all-scalar layout of at most 8 fields is held by value
(`Repr::Copy`, `lin_ir::copy`) in every function where it is only read, and stays a counted heap reference
wherever it is kept (stored into an array, record, closure or box).
- *Per value, not per type.* Copy-on-store for the whole type loses on partition/filter/groupBy shapes;
  stored values keep sharing one object.
- *One representation.* A by-value temp is entry-block storage shaped like the packed object, so reads and
  conversions are unchanged; phis, tail-call arguments and returns copy the payload.
- *The ABI stays a pointer.* A by-value parameter is a pointer the callee reads and never keeps; a by-value
  result is written through a destination by a second entry `f$copy`. Indirect callers simply receive a
  heap record.
- *Width.* Eight fields (one cache line) bounds the cost of a snapshot; by value was faster than by
  reference at every measured width from 2 to 16 words.
- *A tail call is a copy.* By-value arguments are snapshotted into storage owned by the parameter slots,
  all read before any is written.

**Effect.** `bytecode` −15% wall (no count per fetched instruction); a two-field record returned through a
recursive function 5.6x with no allocation; other workloads generate identical IR. `LIN_COPY_REPORT=1`
names the use that keeps a value a reference.

#### ADR-148: Literal unions are held as `Int32` / `String`

**Decision.** After type checking, a union made only of integer literals (each fitting `Int32`) becomes
`Int32` and a union made only of string literals becomes `String`, everywhere in the typed IR the
monomorphizer and lowerer see (`lin_ir::lit_erase`, run on the entry module and every import before
monomorphization, so both sides of a call agree). It is a representation choice, not a language change:
the checker still enforces membership at every assignment, call and return.

**Why.** Such a value was a heap `TaggedVal*` (a 16-byte tagged slot as a record field) although it is one
of a fixed set of scalars or strings. As the carrier type it is unboxed and uncounted, equality and `match`
are plain integer or string compares, record fields are plain slots and arrays are flat. Every boundary
(printing, `AnyVal`, mixed unions, JSON, thread transfer) is the existing `Int32` / `String` crossing.

**Invariants.**
- Positions that validate at run time keep the declared type: the `fromJson` target and its definitions,
  and `is`/`has` pattern types.
- `Map` key types are not erased (a closed non-negative integer-literal key selects the dense layout).
- A read through a union-typed receiver (a sum discriminant, a field present in every variant) keeps its
  union type and is converted by an explicit `Coerce`.
- `LIN_NO_LIT_ERASE=1` restores the boxed form; `crates/lin/tests/literal_unions.rs` requires both builds
  to print the same output.

**Effect.** It removes the cost of writing the idiomatic type rather than beating the carrier: RAPTOR's
phases are unchanged within noise, and an interp variant typing `Token.kind` as a string-literal union
drops from 1404M to 933M Ir, the same as `String`. 82 of 83 benchmark programs emit identical IR.

**Not done.** A small-integer index for string-literal unions (integer compare, no string at all) needs a
new carrier type and table-driven printing, JSON and equality in the runtime (#933).

#### Other whole-program facts

- **Return aliasing** (`lin-ir/src/box_shell.rs`): whether any function of the program may return an alias
  of its union parameter, computed over all modules before any is finished; when none can, an indirect
  call's union result is known fresh and guarded shell frees disappear.
- **Callers visible** (`PassSet::callers_visible`): in the entry module every call is visible, so argument
  facts (non-negative indexes for bounds elision) can be derived from call sites.
- **Array form** (`array_form.rs`, §2.3) and **destination passing** (`dps.rs`, §2.2) are proved over the
  module from what it shows.

---

## 3. Measured-negative results

Tried, measured, and not adopted. Re-open one only with new evidence.

| Approach | Result | Why |
|---|---|---|
| Tracing GC instead of RC | No speedup: making the whole allocator and RC no-ops (`LIN_NO_RC` ceiling) left RAPTOR unchanged | No workload is allocation-bound; the cost is work per operation. |
| Flow-sensitive packed-vs-boxed representation (ADR-062/063) | Typed RAPTOR 1.8–3.5x slower; each fix created another boundary bug | Boundary materialisation, not field reads, was the cost. Replaced by type-determined representation (ADR-069). |
| Value semantics for all records | Premise falsified: records are observably mutable references | Value semantics would be a breaking change; Copy records (ADR-147) get the benefit only where it is unobservable. |
| Inline caches / hidden classes for `AnyVal` field access | 99.6% hit rate, net −3% to +4% | Offset resolution was the cheap part; key handling, unbox and dispatch remained. Type the data instead. |
| Bitcode runtime + `alwaysinline` | < 2% | Box/unbox pairs do not cancel while their consumer (indirect call, tagged arithmetic) stays opaque. |
| Inlining cheap runtime calls (`map_get`, RC ops) | Neutral to slightly worse in release | Removed the call, not the work. |
| Named-call devirtualisation | Nothing to devirtualise | Named calls were already direct; the lever was callbacks inside combinators (ADR-065). |
| Full region / arena inference | Not built; borrow prototype gave wrong values | High use-after-free risk; `frozen()` covers program-lifetime data. |
| Pointer-tagged small integers (SMI) | Fired zero times on the real workload; guard bugs on every consumer | Typed code never boxes those integers; scattered consumer guards are fragile by construction. Inline small-string optimisation is deferred for the same reason. |
| Tagged-box pool | 3–4% slower | The allocator was not the cost. |
| Perceus reuse (FBIP) | Ceiling under 1.5x on the target shapes | Not worth the complexity. |
| Frozen-borrow reads | +8–13% | |
| Stack records keeping no-op RC calls | 12% slower | Calls across the runtime boundary cost more than the allocation; shipped later once escape analysis deleted the RC instructions (§2.2). |
| LTO / cross-module inlining of RAPTOR | No speedup | The calls were already direct; the cost was value work inside the loop. |
| Compile-time inline (0xFE) and columnar (0xFC) record arrays | Fired on no benchmark (ADR-105) | Arrays are built store-then-push; deleted for simplicity. |
| Inline arrays of immutable records (#886) | interp −9.7% Ir / −5.5% wall at best; RAPTOR nothing (hot arrays already repacked by `frozen()`) | Below the 10% gate; parked. |
| `!invariant.load` on record fields | No gain, unsound under inlining (ADR-146) | |
| Header-load hoists, TBAA, hand unrolling (nbody) | Neutral or slower | The remaining time is memory latency on heap arrays. |
| Union-narrow project-once; immortality-gated element drop walk | Flat | The copy itself was the cost, not its release walk. |
| Frozen value-layout for RAPTOR (`Frozen<T>` type) | +12% | |
| Service/route split of the RAPTOR timetable | Net loss | |
| Lazy materialise-at-escape of array elements | Unsound in practice (use-after-free) | Needs records stored inline, not a borrow-across-escape pass. |
| Thread-local string pool | Broke a use-after-free test | The pool mutex is real churn, but a per-thread pool is unsound for strings that cross threads. |
| Multi-core RAPTOR queries | 3x faster but intermittently racy | Declined: breaks like-for-like comparison and needs the whole graph frozen. |

---

## 4. Current standing

Cross-language suite, `benchmarks/compare/compare.sh` at master `dec47a55`, 2026-12-14, `RUNS=5`, min
wall-clock ms (lower is faster), all languages agreed on every `RESULT`:

| Workload | Lin | Rust | Go | Node | Lin / Rust |
|---|---:|---:|---:|---:|---:|
| dijkstra | 1195 | 1000 | 1458 | 1222 | 1.20 |
| interp | 1178 | 821 | 2972 | 1101 | 1.43 |
| parallel | 512 | 534 | 877 | 22773 | 0.96 |
| recursion | 1163 | 1399 | 2111 | 4100 | 0.83 |
| pipeline | 43 | 3504 | 1773 | 8997 | 0.01 |
| records | 1421 | 1571 | 4081 | 8703 | 0.90 |
| nbody | 1385 | 769 | 1230 | 1570 | 1.80 |
| knucleotide | 728 | 1082 | 673 | 5913 | 0.67 |
| binarytrees | 1138 | 1293 | 2739 | 1883 | 0.88 |
| revcomp | 654 | 630 | 629 | 3407 | 1.04 |
| closures | 669 | 643 | 671 | 3274 | 1.04 |
| optres | 644 | 602 | 1444 | 7745 | 1.07 |
| bytecode | 1322 | 837 | 1299 | 4310 | 1.58 |
| analytics | 1146 | 839 | 2918 | 4956 | 1.37 |
| csvparse | 1033 | 1050 | 1882 | 2481 | 0.98 |
| hashjoin | 1065 | 1163 | 1389 | 3146 | 0.92 |

---

## 5. Writing fast Lin

1. **Type your data.** A typed record field read is a constant-offset load; an `AnyVal` field read is a
   tag dispatch plus a hash probe and blocks optimisation. Use generics and named or `&`-composed records;
   keep `AnyVal` for genuinely unknown shapes.
2. **Use `{ K: V }` for dictionaries**, and integer keys where the ids are integers.
3. **Write combinator chains with literal lambdas.** They inline and fuse into one loop; a named
   top-level callback is specialised. A stored `Function` value goes through the boxed closure ABI.
4. **Use concrete scalar arrays** (`Int32[]`, `UInt8[]`, `Float64[]`): packed and unboxed.
5. **Keep self-recursion in tail position**: it compiles to a loop.
6. **Prefer small immutable records for values that are passed and returned**: they are held by value.
7. **`frozen()` load-once data**: reads stop counting and record arrays repack inline. Frozen values are
   never freed. Use `Shared<T>` only for state that threads genuinely mutate.
8. **Break reference cycles** by nulling a field; there is no cycle collector.
