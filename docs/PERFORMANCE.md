# Lin performance

How Lin's performance is measured, the optimisations and representation techniques the compiler and
runtime use, the approaches that were measured and rejected, and where Lin stands against other
languages. Language-design decisions are the ADRs in [`DECISIONS.md`](DECISIONS.md); this document holds no ADRs.
The pass mechanics are in [`COMPILER.md`](COMPILER.md) and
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

**Cross-language suite** (`benchmarks/compare/`, `compare.sh`; details in its `README.md`). Eighteen
workloads in Lin, Rust, Go, Node, Java, C# and Nim, plus Python (Python opt-in, `async_io` run directly): dijkstra, interp,
parallel, recursion, pipeline, records, async_io, nbody, knucleotide, binarytrees, revcomp, closures,
optres, bytecode, analytics, csvparse, hashjoin, lists.
- **Correctness gate.** Every implementation prints exactly one `RESULT=<int>`. The first language's value
  is the reference; any other value marks the cell `MISMATCH`. A timing is meaningful only when all agree.
- **The 500 ms rule.** Each workload is sized so the fastest compiled language runs for at least ~500 ms
  and Lin for roughly 1–2 s, so process start-up and scheduler noise are a small fraction and a 10% change
  is visible. Smaller sizes collapsed real gaps towards 1x. `pipeline` and `recursion` are the exceptions
  (Lin fuses the first and merges the repeated calls of the second, finishing both in tens of ms; scaling
  them for Lin would make the other languages take minutes), and are left out of the means.
- **Fairness rules.** Matched algorithm over matched idiom; identical data structures and sizes (e.g.
  dijkstra uses a linear-scan priority queue and integer-indexed arrays everywhere, and generates its
  graph in code so no language pays a parse cost); default optimised builds (`rustc -O -C target-cpu=native`, `go build`,
  Lin O2); single-threaded workloads use no threads; parallel uses each language's native parallelism
  with 8 workers (Python `multiprocessing`); async uses bounded concurrency 50 everywhere; one warm-up run;
  same machine and session only. Whole-process wall-clock, start-up included, min of `RUNS` (default 5).
- `compare.sh` rebuilds the release runtime archive before timing (unless `FAST_BUILD=1`) and records its
  md5 in the results header, because cargo's staleness detection cannot be trusted across worktrees.

**RAPTOR** (`benchmarks/compare/raptor/`, `bench.sh`). A port of the planarnetwork RAPTOR journey planner
over the full UK rail GTFS feed, in four languages; the Lin version is `lin-manually-typed/`. Phases are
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
- **Huge-page stalls.** The allocator asks for transparent huge pages; where
  `/sys/kernel/mm/transparent_hugepage/defrag` is `madvise`, a program with large buffers can stall in
  memory compaction when memory is fragmented, and Rust or Go beside it does not (#1345). A run that was hit
  has a `sys` time many times that of the program's other runs (`/usr/bin/time`, or `ru_stime`), and
  `compact_stall` in `/proc/vmstat` rises across it. Record both with the timings, and discard such runs.
  Threads pay for them too: each thread's first touch of a page commits a whole 2 MB, about 2 to 4 MB a
  thread (64 file-counting tasks: 230 MB at the peak, 20 MB with `MIMALLOC_ALLOW_THP=0`).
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
- Re-profile on the current head; with many concurrent branches a profile goes stale quickly. A pausing
  sampler (the `gdb` stack sampler) inflates per-phase times 2–3x: use its sample distribution, not its timings.
- Baseline correctness with a debug build: `debug_assert`s do not exist in release.
- Two programs are named `recursion` (`benchmarks/recursion.lin` and `benchmarks/compare/recursion/recursion.lin`);
  build them into separate output paths when scripting `ab.sh` by hand.
- Switching cargo features (or ASan builds) in one worktree can leave stale artefacts that give phantom failures;
  `cargo clean` between feature states.

### 1.3 Verification modes

Every representation or RC change is checked for correctness as well as speed. Green unit tests are
necessary, not sufficient: a wrong-representation read is often invisible to ASan, so the real workload
shapes (build in a function and return, store in a container and read back) and the RAPTOR build and
digest are part of the gate.

| Switch / tool | What it checks |
|---|---|
| `LIN_VERIFY_RC=strict` | Static RC-balance verifier (`rc_verify.rs`), conservative. |
| `LIN_VERIFY_RC=exact` | Exact per-class reference counting model (`rc_exact.rs`, § Exact ownership verifier); fails the build. CI runs it over stdlib, examples, tests and RAPTOR. |
| `LIN_VERIFY_IMMUT=1` | Every record field write checks at run time that its layout is not one the immutability analysis called immutable (`=force` claims all immutable, to test the check). |
| `LIN_VERIFY_ARRAY_FORM=1` | Compiles the form checks back into trusted sum-array reads and aborts on a miss. |
| `LIN_VERIFY_STATIC_IS=1` | Compiles each statically decided `is` test with the structural probe beside it and aborts on disagreement. |
| `LIN_CONV_DRIFT=1` | Codegen performs no conversion the conversion table (§ Conversion table) does not name. |
| `LIN_SANITIZE=address` | AddressSanitizer on the generated code, linked against the mimalloc-free ASan runtime (`scripts/build-asan-runtime.sh`). Use `ASAN_OPTIONS=detect_leaks=1` for leak checks. |
| Leak-count runtime | `scripts/build-leakcount-runtime.sh`; programs print `LEAK_COUNT: live_allocs=… live_bytes=…`. The boundary fuzzer's oracle compares growth between 1 and 4 repetitions. |
| Same-binary A/B switches | `LIN_NO_IMMUT`, `LIN_NO_COPY`, `LIN_NO_DPS`, `LIN_NO_OPT`: turn one optimisation off to bisect or measure it. |

Differential stdout probes (same program, two compilers, diff the output) catch `is`/narrowing fast-path
bugs that suites miss; keep one for any change to `is` on `T | Null`.

---

## 2. Optimisation catalogue

Every distinct technique the compiler and runtime apply, grouped by area. The larger techniques have
a heading; the others are table rows giving what the technique does, where it lives, the PR (`#NNN`) or
commit that introduced it, and the headline effect where one is durable. Follow-up and fix commits are folded
into the technique they belong to. Pass mechanics are in `COMPILER.md`.

### 2.1 Representation of values

#### Representation is determined by the type

**Context.** Representation used to be a flow-sensitive fact: packed where provably safe, a boxed
string-keyed object elsewhere, reconciled per occurrence. Every boundary between the two produced another
reconciliation bug and the work never converged (an end-to-end variant measured 1.8–3.5x slower).

**Decision.**
1. A record is always a packed struct (§ Packed records) with constant-offset fields; it keeps reference semantics.
2. In a dynamic or union slot a record is boxed by pointer as `TAG_RECORD` and dispatched on the runtime tag;
   `match … is T` narrows to the typed pointer. It is never converted to a map on the way.
3. Unions of records have physical forms: `R | Null` a nullable pointer (§ Nullable records), tagged unions `SumNode`s
   (§ Sum nodes).
4. `AnyVal` (formerly `Json`) cannot hold a handle or function, so no handle ever needs a dynamic encoding.
5. Genuinely dynamic string-keyed objects are hashed `LinMap`s (`TAG_MAP`); the association-list `LinObject` is
   gone.
6. A parsed object is a record. A lookup by name reads its descriptor's rows in order, or, for a descriptor built at
   run time with more than 16 fields, a hashed index appended to it (`index_named_rows`).

**Consequences.** The reconciliation problem was deleted rather than patched; `repr.rs` keeps a small carry-class
analysis for sum nodes, nullable forms and tail-call coercions, checked by § Declared representations. Measured on RAPTOR the reset
was at parity: representation was a small share of the time; the value is architectural.

**Rejected.** Hardening the flow inference; a top type that can hold handles (unsound for RC, identity and
serialisation); a tracing GC to absorb the allocation traffic.

#### Records are never string-keyed maps

No path turns a packed record into a `LinMap`. A record in any dynamic slot is `TAG_RECORD`; consumers that need
field names (printing, JSON, equality, transfer, HTTP) walk the record's named descriptor. `TAG_MAP` always means a
real dictionary or dynamic JSON object. Enforced by debug assertions in the array converters and by
`sealed::repr_invariant_tests`.

#### Unboxed scalars

Numeric and boolean types are bare LLVM scalars (`Int32` → `i32`, `Float64` → `double`, `Boolean` → `i1`);
arithmetic, comparisons and calls on them involve no boxing. Strings, arrays, records and closures are
pointers to refcounted heap objects. Only union-, `AnyVal`- and generically typed values use a
`TaggedVal*` box (16 bytes: tag + payload). This is what the type checker buys: a tree-walking interpreter
boxes everything and is typically 50–200x slower.

#### Flat scalar arrays

An array whose element type is a fixed-width scalar (`Int8`…`UInt64`, `Float32`, `Float64`) is a packed
buffer of element-width slots with no per-element tag; `UInt8[]` is a byte buffer. The representation is
chosen statically (`is_flat_scalar` in codegen, which must match the runtime's family set). Conversions to
the tagged form happen only where a flat array meets a dynamic context (`lin_flat_to_tagged_*`), and
`concat`/`slice`/`append` preserve the flat form. In-place iteration over packed arrays without
materialising them measured about 4.5x.

**Static numeric arrays.** A module-level array literal of flat scalars (at most 4096) that nothing resizes,
reassigns or lets escape (only element reads and writes, `length`, retain/release, and passes to parameters used
only that way) becomes a constant immortal `LinArray` header over a private `[N x T]` buffer. It is still a
`LinArray`, so runtime calls work, but LLVM folds its length and data pointer, drops the bounds checks and knows
two such arrays are distinct objects. Entry module only; `lin-ir/src/static_array.rs`, `LIN_STATIC_ARRAY_REPORT=1`
names the use that kept an array on the heap, `LIN_NO_STATIC_ARRAY=1` turns it off (#961). Alone it moves nbody
1278 -> 1210 ms; the unroll hint below is what realises the gain (nbody 1418 -> 832 ms, Rust 821 ms).

**Header hoisting.** Element loads and stores carry a TBAA tag per storage class (`ElemClass`: 1, 2, 4 and 8
byte integers, `Float32`, `Float64`; signed and unsigned of one width share a class) that is disjoint from the
header tag, so a store to an element cannot make LLVM reload `len` or `data`. Every flat scalar type must have a
class (a debug assertion and a unit test enforce it); an untagged element store
makes a loop reload the header on every iteration. Tags alone do not hoist the loads of a
second or later access in a loop body, which sit behind the earlier bounds checks and are not speculatable. The
call that allocates a flat array therefore carries `nonnull dereferenceable(32) align(8)` (a call-site fact, not an
allocator attribute: the array is live at every access), LICM hoists `len` and `data`, IRCE then removes the
bounds checks and the loop vectorises. Struct-of-arrays update of six `Float32[]` (`particles soa`, load average
about 10, medians of 7): 4096 x 48828 frames 601 -> 32 ms, 1M x 200 frames 599 -> 47 ms (Rust with `target-cpu=native`: 51 and 69 ms).
A two-array `Float32[]` update loop (300k passes over 4096 elements) went 608 -> 28 ms, and the same loop over
`Float64[]` 504 -> 96 ms.

**Headers kept across calls.** A call in a loop otherwise makes LLVM read every list's `len` and `data` again,
since it sees only that the callee may write memory. `lin_ir::list_headers` finds the functions which write no
header: they and what they call only read, write record fields, `var` cells and elements of number and `Boolean`
lists, and retain and release. Anything else, an indirect call or a runtime call counts as writing. Calls of those
functions are marked `!noalias` against the header loads. The marks are applied after the main pipeline, followed
by `licm,gvn` on the functions concerned, because inlining into a caller which unwinds rebuilds a call as an
`invoke` and drops its metadata. T-REX range queries (`small` feed, instructions): 7 to 11% fewer; on `de`, 2% less
time. No check is removed. What a loop still reads again are headers LLVM may not load early, not knowing the
pointer is dereferenceable.

#### Packed records

A record is a packed struct `[u32 rc | u32 size | heap_desc | named_desc | fields…]`: scalars inline at
natural alignment, heap fields as 8-byte owned pointers, other fields as 16-byte tagged slots (ADR-025).
The heap descriptor drives retain/release/freeze/transfer without static types; the named descriptor gives
field access by name for dynamic consumers. A field read is a constant-offset load. Compatibility stays
structural; a value of another layout is projected by a non-mutating copy at the boundary, so a layout is
never reinterpreted.

Measured against the same code typed `AnyVal`: about 83x on an access-bound scalar-record loop, about 4x
on the `records` workload. At first only named records were sealed; the representation reset made every
record packed (§ Representation is determined by the type; the user-visible rules are ADR-025 in `DECISIONS.md`).

**Rejected.** Sealing by shape regardless of naming (later done, once boxed fallbacks were removed);
an opt-in `sealed` keyword; reinterpreting a wider value in place (unsound under width subtyping).

#### Record arrays

`R[]` is a pointer-backed array (`elem_tag` 0xFD): elements are shared records, so `rows[i]["f"] = v`
reaches the element. `frozen()` repacks such arrays into the contiguous inline form (0xFE) when the array is the
only holder of its records; the form otherwise exists only for detached read-only copies. Every compiled read
dispatches on the runtime `elem_tag`, and an array made from a frozen one is 0xFD again, its records still
marked frozen.

The columnar (0xFC) layout and the compile-time decision to build 0xFE arrays were deleted: neither fired on
any benchmark (programs build arrays store-then-push), the compile-time inline flag gave arrays value
semantics contrary to the spec, and every array consumer carried an arm for each. Columnar may return as an
explicit opt-in; inline arrays of immutable records were re-measured since and parked (§3).

For large, mutable `R[]` data the big loss comes when the traversal order differs from the allocation order: a
shuffle makes an in-place pass over 1M particles about 9x slower, and Rust's `Vec<Box<Particle>>` about 8x, so the
cliff is pointer chasing, not a Lin cost. Inline records are faster even in allocation order (numbers and the
struct-of-arrays alternative: § Writing fast Lin; `benchmarks/compare/particles/`).

#### Sum nodes

A union of at least two packed records sharing a distinct string-literal discriminant is a heap `SumNode`
`[rc | size | desc | tag | pad | payload]` (the header mirrors a record's, so RC works unchanged). Dispatch is
an O(1) tag switch; fields are constant-offset reads; recursive children are owned pointer slots released by
a descriptor walk. Variants may carry heap fields.

In a boxed slot (a record field of union type, a map value, an `AnyVal`) a node stays packed inside a
`TAG_SUMNODE` box; readers dispatch on the tag, so store and read need no static agreement. Genuinely
dynamic consumers (printing, `==`, JSON, spread, transfer) materialise through a per-type materialiser.
Sum arrays store packed nodes and read them without allocating (380 → 41 ms on 10^7 element reads; the
`bytecode` VM 1.37 → 0.15 s at the time).

**Lesson.** ASan-green is not correct for representation changes: two of the bug classes found here were
logic errors visible only on build-and-return and store-and-read-back shapes.

#### Nullable records

`R | Null` for a packed record `R` (including the self-recursive form `Tree | Null`) is a raw nullable
pointer to `R`'s struct, never a box. It is boxed (`TAG_RECORD` / `TAG_NULL`) only at dynamic boundaries.
A recursive child read is unrolled one level in the checker so recursive and non-recursive forms take the
same paths, a literal checked against `R | Null` is built packed, `match` over `is Null` / `is R` tests the
pointer (a recursive traversal is O(n)), and equality against `null` is a pointer test. An earlier
*untagged* raw pointer that escaped to dynamic consumers was unsound; the rule that made it sound is
that every crossing to a `TaggedVal*` converts, keyed on the proven representation.

A list or map field that may be absent (`D[] | Null`, `{ String: D } | Null`) is a tagged slot, recursive
or not: the container is one object whatever it holds. The exception is a list or map that holds anything but
records by name, such as a recursive union (`E[] | Null`), whose record stays a map, as do records in a sum type with such a field. A recursive record
with a field no packed record can hold (`D[] | D`) is a map, and so is every record with a `D | Null` field. The checker finds them all before it registers any record layout
(`register_boxed_records`), so it does not matter which type is declared first.

#### Nullable sums

A value of type `S | Null` (`S` an eligible sum) is a raw `*SumNode` or null (`Layout::NullableSumNode`):
no conversion between `S`, `S | Null`, `Null` and other spellings of the same sum with the same node layout
(`Type::same_sum_tags` compares tags and payload layout); everything else converts explicitly. RC is the
concrete pointer model (null-safe retain/release). `match` is a null test then the tag switch. A recursive
sub-union narrowed out of a match shares its parent sum's node layout, so the narrowing is an alias (#805) and a
call or nested match on the narrowed value is free. Before this, every `Expr | Null` call
materialised the child subtree (O(n·depth)); after, the nullable walk costs the same as the non-nullable
one. (A slot-only stage was not viable, and the ASan CI leg had to instrument
generated code with the mimalloc-free runtime to see heap misuse.)

#### Nullable sum children

A variant field `E | Null` naming the sum itself is an 8-byte nullable `*SumNode` slot: constructed by
storing the pointer, read as a borrowed load, materialised and projected with null arms. A sum-alias
registry (persisted in `TypedModule.sum_aliases`, restored on cache hits) tells a sum self-reference apart
from a variant record's own alias. Drops recurse directly to depth 64 and hand deeper subtrees to an
iterative loop, so deep trees drop in constant stack without slowing shallow ones. A depth-22 tree with
nullable children went from about 10x the time and 8x the memory of the non-nullable tree to parity.

#### Nullable record fields in sums

A `P | Null` record field inside a variant is a nullable record slot, including a variant's own
`B | Null` (told apart from a sum child by a layout-keyed record-alias registry). A field read on an
un-narrowed sum value is a tag test plus a constant-offset load (a `SumTagEq` chain over the variants that
have the field), not a materialisation of the receiver. Un-narrowed reads over a depth-16 tree went from
seconds to milliseconds.

#### Runtime-built records

A call to an `import foreign "lin-runtime"` declaration whose return type is `R`, `R[]`, `R | Null`, `R | Error` or
`R | Null | Error` (R a packed record) passes two hidden trailing arguments, the record's named and heap
descriptors, so the runtime builds the record in codegen's layout (`regex` matches, `fs.stat`, HTTP responses)
instead of returning a map. The runtime builder faults on a field mismatch, so the Lin and Rust definitions cannot
drift silently.

**Deep re-projection of recursive records.** Converting a recursive record between two layouts uses one generated
helper per layout pair: it copies records whose layout differs and shares from where layouts agree, keeps a
source-to-copy pointer map so cycles are preserved, and loops along the tail field (other recursive fields recurse,
so a tree very deep along a non-tail field can still exhaust the stack). The top-level test stays the shallow
`same_layout`, because the conversion table relies on it to classify the result as a fresh +1.

#### Representation techniques

| Technique | Where | Introduced | Effect |
|---|---|---|---|
| **Keep-packed boxes.** A record or sum node in a union or `AnyVal` slot is boxed by pointer (`TAG_RECORD`, `TAG_SUMNODE`) instead of materialised as a map; readers dispatch on the tag. A union does this for a record laid out as one of its record members when no other member can see it as a map (not a string-keyed map, nor an open record the record could be taken for): a call returning `R \| Error` went from about 120 to 22 ns | codegen `boxing.rs`, `Type::union_keeps_record_packed` | `81052a96`, `9b722eb1` | removed a whole-record materialisation per iteration in RAPTOR's hottest loop |
| **Reads of a boxed union in place.** A variant of a union that is not a sum node is held as a map. A field read through the narrowed name converted the whole map to a record to read one field, and the tag test copied the tag into a box; a number, boolean or string is now read from the map or record itself, and the tag is compared where it is. A record going into a map slot of its own type is no longer boxed on the heap for the store, and a `match` whose value is discarded boxes nothing | `lin-ir` `narrowed_read.rs`, `lower/match_.rs` `emit_discriminator`, `lower/stmt.rs` `discarded_union_branches`; codegen `data/index.rs` `boxed_record_field`, `record_slot_view` | | a rule interpreter 322 → 155 ms; event replay over a map of records 198 → 153 ms |
| **Same-layout records alias.** A boxed record whose named descriptor is the target's is retained, not projected; across the closure ABI and in partial application too. Records that differ only in a tagged field's type are copied, never aliased (`named_desc_same` never proves two tagged rows equal) | codegen `sealed_project_from_hint` | #628, `a5bee534` | |
| **Tagged slots.** Fields of any union, `AnyVal`, function or handle type are 16-byte inline `TaggedVal`s (not pointers to boxes, so payload copies stay bitwise and a write allocates nothing), so every named record packs; concrete scalars, strings, arrays and maps are stored into them inline | codegen `store_field_slot` | #622, ADR-025 | `record_nullable_fields` −41%, dijkstra −17% |
| **Integer-literal unions as `i32` slots** (`DayOfWeek`), and direct GEP indexing of `{ IntLitUnion: V }` records | codegen `types.rs` | `43eec071`, `7edf9d5e` | RAPTOR GROUP −12% |
| **Literal-union erasure** (§ Literal-union erasure) | `lin-ir/src/lit_erase.rs` | #934 | |
| **Flat nullable scalars.** `Scalar \| Null` held as `{ i1, i64 }` when every def and use allows it; a scalar-or-null function returns the pair; `Scalar \| Null` map entries are read without a box | `lin-ir/src/repr.rs` (`mark_flat_nullable`), codegen | `f45d1660`, `cc5b868d` | no box per optional scalar |
| **Runtime results in registers.** A `lin-runtime` function declared `Scalar \| Null` or `Scalar \| Error` returns the pair a Lin function would, so `tryParseInt32(s) ?? 0` allocates no box | lowerer names it `lin_pair_*` (`runtime_symbol`), `lin-runtime/src/pair.rs` | | `tryParseInt32` 224 to 124 instructions a call (Rust 82) |
| **Register pairs for `Scalar \| Object`** (`Int64 \| Error`): `{ i8 tag, i64 payload }`, owning only when it holds the object; pairs merge as scalars and records enter a pair without a box | `lin-ir/src/flat_box.rs` | #850, #911 | the scalar case allocates nothing |
| **Register pairs for unions of heap types** (`Acc \| Error`, record and map, list or string): a function returning two or more of them returns the same `{ i8 tag, i64 payload }` pair when every value it returns is one it builds, is passed or is handed as a pair, so a record returned by pointer allocates no box; a value that is stored, passed on as a parameter or called through a function value is boxed once, as before. A function that returns a box it already holds (read from a map, list, field or global, or given back by a function value) keeps returning boxes, since emptying one into a pair would have its caller allocate another; this is decided over the whole program, so callers and imported modules agree. Parameters stay boxed | `lin-ir/src/flat_box.rs` `mark_flat_box`, `returns_built_values` | | a bank ledger returning `Account \| Error` 18% fewer instructions; a returning call that never fails 169 to 63 instructions |
| **Self-recursive named records pack** (`Tree = { …, "l": Tree \| Null }`) | `lin-check`, codegen | `64119622` | |
| **Recursive sum descriptors.** A field typed as a recursive sum uses the sum's own descriptor; the two spellings of a recursive sum share one; a recursive sub-union shares its parent's node layout, so narrowing to it is an alias | codegen | `ec4e94d3`, #830, #805 | |
| **Tagged-slot fields in sum variants** | codegen, runtime `sumnode.rs` | #738 | |
| **Sum children stay packed** when a record holding them is materialised, and only into the sum's own recursive slot | codegen | #815, `37fff2f7` | |
| **Sum literals built as nodes directly** when assigned to a sum-typed `var` or returned for a sum accumulator; sum-list chains build in O(1) per step | lowering `try_lower_sum_literal` | #795, #694, #217 | a 12000-node tail-call list build 20 s → 2 ms |
| **Narrowing a sum node to a variant record copies only its own fields**; a variant record projects into a node without materialising its sum fields | codegen | `4ee67568`, `3e3cd7bc` | |
| **Small-value caches.** Boxes of small integers (`[-128, 65536)`) and booleans are immortal and shared; `toString` of a small int returns a cached immortal string | runtime `tagged.rs`, `string.rs` | `d08e2ce5`, `bd3db6e2`, `50f40992` | ~33% fewer allocations on `map_flat_scalar` |
| **New heap objects from the small-block path.** Records, sum nodes, strings, boxes, captured cells and lists are taken from `mi_malloc_small`/`mi_zalloc_small` when 1 KB or less, without `std::alloc` in between (the leak-count and ASan runtimes keep their own allocator) | runtime `lib.rs` `alloc_object` | | interp −4% instructions |
| **One-byte ASCII test.** The ASCII state of a string's hash word is bits 48-49, one byte, so the inline `charCode` and `length` load that byte instead of the word and two 64-bit constants | `lin-common/hash.rs`, codegen `string_is_ascii` | | interp −1.2% instructions |
| **Immortal constants.** String literals are rodata `LinString`s (no runtime call); read-only constant scalar tables and empty array literals are immortal rodata keyed by their bytes, and so are literals of constant strings or of such lists when nothing can write to them or to a list inside them; a large literal of constants that may be written is one runtime copy of such data, not an allocation and stores per row (LLVM's register allocator is far from linear in them); any other list literal of over 2,048 written values is built a part at a time, each part in its own unoptimised, never-inlined function (`lin-ir/src/split_literals.rs`); capture-free function values are static immortal closures | codegen `literals.rs`, `data/const_data.rs` | `be8dc80d`, #769, #731, #733 | |
| **Record field names are compile-time constants** in the descriptors | codegen | #945 | |
| **`frozen()` repacks** pointer-backed record arrays whose records nothing else holds to the inline 0xFE form, and makes the graph immortal and read-only | runtime `frozen.rs` | `46cc61f7` | RAPTOR PREP ~1.7 s → ~0.96 s when the port freezes its load-once data |

### 2.2 Ownership and reference counting

#### Ownership insertion

**Context.** Retains and releases used to be placed by hand at about 200 lowering sites, and the recurring bug was a
hand-placed decision disagreeing with codegen or the conversion table.

**Decision.** `lin_ir::rc_insert` (after `repr::run`, before `rc_elide`) derives all reference counting from two
facts per instruction: what each definition gives (owned +1, a view of a parent, stable, immortal, a phi) and what
each use does (borrow or consume). Placement is Perceus-style: an owning alias class holds a token while live; a
non-last consuming use retains first; the last use moves the token; a borrow-only last use is followed by a
release; a class that dies on one branch is released on that edge. A view live across a call or store pins its
own reference unless the record is immutable (§ Immutability inference) or the callee cannot free it. Boxed unions are modelled as
shell plus payload, self tail calls as back edges into owned parameter slots, and function-typed parameters are
always borrowed. A partial application owns its bound arguments (through the capture descriptor), which is what
makes borrowing function-typed parameters sound. A `__valref` read of an imported module's value is borrowed, and a
store into a module global consumes. A class the pass cannot model is a compile error, so there is no hand-placed
fallback. The rule for when a borrowed view stays valid is in `COMPILER.md` § Ownership insertion pass.

**Constants through merges.** A literal is immortal, and so is a temp that holds one on every path: a copy of it, a
conversion between the string types, or a merge of only constants and `null` (`rc_exact::constant_strings`). No
retain or release is placed for them, so reading the tag of a union as a string (`s["kind"]`) costs no call. A state
machine comparing tags: 270 to 242 ms.

**Ownership conventions the pass relies on.**
- Boxing: `lin_box_str`/`_array`/`_map`/`_function` alias their payload (the box holds no reference of its own),
  `lin_box_record` retains the record, and `lin_box_sumnode` takes over the node's reference.
- Retaining a box adds a payload reference, not a second shell, so a function returning a union must return a box
  it owns (the exact verifier checks this).
- A sum-node literal consumes its children; record and map literals retain theirs.
- A `LinPromise` has an atomic count. The worker holds its own reference until it publishes; releasing a promise
  that was never awaited detaches the worker; `parallel`/`retry` move out the results of the thunks they spawn; a
  promise captured by another thread's thunk is shared with an atomic +1, not copied.
- `await` copies the result, except where the next instruction releases the promise (`await_last`): then, if the
  runtime finds that to be the only reference and every object in the result is held by the result alone or is
  frozen, the value itself is handed over. A walk that meets anything else (a second holder, a function, a stream,
  a read-only copy, a packed sum value) stops and copies as before. The release right after is what makes a count
  of one enough: a later use of the promise would already be a use after free. A promise that is a top-level
  `val`, a capture or a list element is not released there, and is copied. On 100,000 four-field records an await
  and the releases around it went from 2.9 ms to 1.7 ms, on 100,000 strings from 2.6 to 1.7, on a map of 100,000
  entries from 10 to 4; most of what is left is freeing the graph.
- The same holds for what is sent. Where the next instruction releases the thunk given to `async` or `poolAsync`
  (`async_last`), and the thunk has no other reference, a capture that nothing else holds any part of is moved out
  of its env; where it releases the list or map given to `request` or `message`, the contents move to a new one and
  the one about to be released is left empty. Anything else is copied: a value used again, a parameter, a module
  `val`, an element of another value, a thunk run again (a loop, `retry`, `parallel`), a lone record. The gain is
  less than the copy, because the other thread then frees the sender's graph, which costs more than freeing a copy
  made a moment before. Hand-over cost (the program less the same one run on one thread), per 100 sends of 100,000
  rows with a string: `request` 530 to 430 ms, `async` one at a time 480 to 475 ms; rows of four `Int32`: 244 to
  210; eight lots of 25,000 rows in flight at once: 513 to 292.

**Rejected.** Per-parameter borrow inference for function-typed parameters (built and deleted: the uniform
convention needs nothing in signatures, indirect calls or boxed-ABI wrappers). A uniform fallback for values the
pass cannot model (an unknown definition may be +1 or borrowed, and a box-shell hand-off is wrong either way).
Dedicated IR instructions for box states (the conversion table already names the state).

#### Closure captures

A closure environment holds one reference per heap or union capture and releases them when the closure is freed,
driven by a static capture descriptor in the closure (also read by thread transfer). Borrowed captures dangled as
soon as a closure outlived its scope. Copying elements out of a live array retains them; moving out of a temp
being freed does not.

#### RC follows representation

A value whose proven representation is a packed pointer (record, packed array, sum node, nullable record or sum) is
retained and released through its own header, null-guarded, whatever the static type of the instruction
(`Repr::is_packed_pointer()`). A packed `T` stored in a `T | Null` slot is the same pointer with a union type; the
tagged-box path would read its refcount word as a tag.

#### Captured var cells

A heap `var` cell is `[rc | size | drop_fn | value]`. Its creator and every closure that may outlive it hold a
reference; the last one runs a generated per-type drop. A closure capturing a cell is not thread-transferable.
Known leaks: a closure stored in the `var` it captures is a cycle; a heap cell created in a block that does not
dominate the function's exits (a loop or branch body) is never freed by its creator.

#### Elision and avoidance

| Technique | Where | Introduced | Effect |
|---|---|---|---|
| **RC elision.** Retain/Release pairs with no interfering instruction between them are removed; interference uses a post-dominator walk, any other release counts as interference, and writes are judged per container (`read_parent`; treating every write as interference cost ~9% on dijkstra) | `lin-ir/src/rc_elide.rs` | `c5901a59` | |
| **Convention-aware elision.** `Borrow`/`Inout` parameters (non-escaping array arguments, e.g. `set(arr, i, v)`) are not interference, including calls into imports (conventions threaded across modules) | `rc_elide.rs` | `a8a2b23a`, `ef05dede` | nbody 779 → 358 ms; RAPTOR GROUP −5% |
| **Borrowed container bases.** The container of an `Index`/`IndexSet` is borrowed | lowering | `d4d0123e` | |
| **Read-only borrowed results.** A field, element or map-get result used only for reads is a borrowed view (no clone or retain), for unions too | `rc_elide.rs`, `rc_insert` | `e97c95d0`, `a99da7de`, `049df279` | RAPTOR clones −53%, −8–12% |
| **A list element is borrowed across calls that write nothing.** An element of a union list held on the stack takes no reference while it is handed to a function the module's write analysis shows cannot change the heap | `elem_scratch::borrowed_elem_temps`, `Writes::call_leaves_heap` | | a loop testing each element of a union list with a function: instructions 263M to 118M; the transfer-pattern planner's queries −3% |
| **An `AnyVal` read makes no box.** `v[key]` and `v[i]` on an `AnyVal`, when the result is only tested, compared, indexed again, passed on or converted, is held on the stack as a list element is, with a reference of its own; where the function writes nothing while it holds it, with none. A value that is returned, stored or joined with another still gets its box | `elem_scratch`, codegen `any_key_into_stack`, runtime `elem_read.rs` | | a schema validator over parsed JSON: instructions 8.76G to 6.36G (−27%) |
| **A record read out of a list takes no reference** while it is only read and handed to functions, and nothing is written from the read to its last use (the same test as for a union list element). A record the read has to build (inline storage) is still released | `elem_scratch::borrowed_record_reads` | | a binary heap of records: instructions 2.89G to 2.44G (−15%); the analytics benchmark −3% |
| **An element kept on only some paths is borrowed.** The read takes no reference and the keep site does. Besides what writes no heap, the borrow lasts past a scalar variable write, a store or push into a container the function allocated that is not, and does not hold, the list (`out.push(x)`), and a local variable write when a parameter, module `val` or allocation holds the list. In a program that spawns threads this also needs that no instruction overwrites or removes a list element (`immut::Facts::elements_kept`); otherwise the retain stays. `lengthBytes`, `byteAt` and `at` on a string are known to write nothing, and `lengthBytes` is an inline load | `append_borrow`, `elem_scratch`, `rc_insert` | | 8 threads keeping 1% of a shared record list: 0.31 s to 0.02 s (Go 0.034 s) |
| **Reading runtime calls do not count as writes.** A borrowed field, element or map value is passed by address only to a callee that cannot write the heap. The `Decimal` and `BigInt` operators, `toString` and `toJson` were counted as writers, so a function using any of them took a copy of a `Decimal` or union field on every call | `rc_insert.rs` `READ_ONLY_OPERATORS`, `clobbers` | | instructions: decimal ledger program -9.5%, 153 -> 138 ms |
| **Small `BigInt` values have no digit storage.** A value that fits `Int64` is held in its box and computed with checked machine arithmetic, promoting on overflow; only a larger one holds a `num_bigint::BigInt`. An `i128` form was measured and not taken: its larger box made a program of mostly small values 14% slower than `i64` does (it is 22% faster for values between 64 and 128 bits) | `bignum.rs` `Num` | | invoices 170 -> 120 ms, instructions -30% |
| **`BigInt` operators build fewer `BigInt`s.** A `bigInt(n)` used only as an operand is passed as `n`; an operand whose reference ends at the call gives its box to the result; a `var` updated from its own value is written in place when nothing else holds it. The IR is unchanged: codegen applies the plan, so ownership and unwind analyses see plain calls. Freeing the last reference to a box takes no atomic write | `lin-ir/src/bignum_fuse.rs`, `bignum.rs` `store` | `BigInt` held inline in the slot and shared static small values were not taken: `==` compares two `BigInt`s by identity, which both would change | invoices 1,190 -> 600 ms |
| **A union field read through a nullable record is a view.** `u?["f"]` of any `T \| U` field takes no reference when it is only compared, matched, measured, interpolated or passed on to `??` | rc insertion `only_passed_through` | | a loop over such reads 3.64G to 1.77G instructions, 0.15 to 0.08 s |
| **Two list elements change places in their slots.** `val t = a[i]; a[i] = a[j]; a[j] = t` (`var` too, and the form with a second temporary), where nothing else uses the temporaries, checks both indices and exchanges the two slots: no element is read, boxed, copied or counted. It may end an `if` or a callback whose value nobody reads. A list of record pointers or of tagged values is swapped inline; one that is read-only or stored inline takes the runtime call. Lists of numbers are not recognised: reading and writing them in place is faster. The inline moves are unordered atomics so that LLVM does not merge two neighbouring slots into one 16-byte access, which stalls on the pair the previous swap of a sort stored | `lin-ir/src/lower/swap.rs`, codegen `emit_list_swap`, runtime `lin_list_swap` | | a heap of records (`scheduler`) 2.44G to 1.78G instructions; bubble sort of 8,000 records inline 58 to 49 ms, of 20,000 `Int32`s without the call 231 to 97 ms |
| **Record elements read in place.** An `Index` of a packed record array whose result is only read for its fields becomes one `SealedArrayFieldGet` per field, before ownership insertion: the element takes no reference (an inline element is not copied out), and each field is a view of the array, retained only across something that may change it (a called closure field keeps its own retain) | `lin-ir/src/elem_field_fuse.rs` | | closures 634 → 597 ms |
| **Union list elements read into the stack.** An `Index` of a list of a union type whose box is only tested, unboxed, passed to a call or cloned, and released on every path, is read as two words, held in an entry-block `TaggedVal` with its own reference, so no box is allocated and a write to the list in between does not matter; a value that is kept is cloned as before. A record element of a union list (`(R \| Null)[]`) is read the same way | `lin-ir/src/elem_scratch.rs`, `lin_array_get_value` | | instructions per element: `(R \| String)[]` 216 → 119, `(Int32 \| String)[]` 183 → 87, `(Float64 \| Null)[]` 221 → 128, `(R \| Null)[]` 420 → 328, `map`/`some`/`reduce` over `(R \| String)[]` ~205 → ~110 |
| **A list held in a `val` past writes of its record's numbers.** A write of a record field declared as a number or a Boolean releases no reference, so a field read out of the record (or an element of it) is not counted on its account, through whichever name the write is made. A write of any other field, or of a union field, still counts it | `rc_insert::writes_scalar_field` | | raptor-lin `earliestTrip`: one retain and release per call gone |
| **Stores into a list of a union taken as they are.** A scalar of a kind the list's shape takes without conversion, or a record carrying the descriptor of a member (the one record of the union, or a member of several whose fields are all numbers, Booleans or strings), is stored without walking it against the shape | `lin-runtime/src/shape.rs` (`taken_as_is`), `lin-codegen` `scalar_members` | | the check of a record stored into `(R \| Int32 \| Null)[]` |
| **The tag of an element is read in place.** A union list element used only in `is` tests the tag decides and comparisons with `null` is not read at all: a tagged list's slot tag is copied out, with no reference to take or release. Other list forms and an index out of bounds go to the runtime | `elem_scratch::tag_only_elem_temps`, `array_get_tag_only` | | RAPTOR transfer patterns: instructions 41.7G to 39.0G (−6.5%), this and the row below together |
| **A record just built is stored into a union list unchecked.** A record literal that is one of the element union's members goes into a list whose recorded element type is that union without the runtime shape check | `built_member`, `tagged_array_set` | | |
| **A module value's initialiser is out of line.** The guard inlined into each reader is the flag test and a call, so a small function reading a computed module value still inlines into its caller | `lower::emit_entry_init_fn` | | connection-scan transfer patterns: instructions −3.9% |
| **`keys(m)` and `values(m)` loops read the map.** `for`/`map`/`filter`/`reduce`/`some`/`every`/`find`/`while` chains over `keys(m)` (string or integer keys) or `values(m)` (union, numeric or string values) walk the map's slots, so no list is built. Only when no callback can write a map that may be the walked one: the list is what the map held when it was made. A write is left out of that test when its target is a `val` or `var` of a function or block that only ever holds a literal or the result of a function that always returns one, and is only read and written entry by entry, listed, measured or returned (`lower/private_maps.rs`); `entries(m)` loops follow the same rule. `length` of `keys(m)`, `values(m)` or `entries(m)` is the map's length, with no list whatever the types. Record and list values still build the list: the walk was no cheaper for them. A lone `values(m)` of union values is copied by the runtime (`lin_map_values`), with no box per value. An integer key or a scalar value is read at its own type, with no box or check per element, and `keys` of an integer-keyed map is read as the flat list it is (`keys(m).for` over 1,000 `Int32` keys: 6.1 to 0.9 ns a key). Union values read by these loops and by `entries(m)` loops, and union elements of tuples, go into stack storage like list elements (row above) | `lin-ir/src/lower/zip.rs` (`mark_map_walk`), `LoopSource::MapWalk`, `lin_map_raw_value_words` | | instructions per element: `values().for` 614 → 209, `values().map` 601 → 196, `entries().for` 330 → 237, tuple element 205 → 111; `values().for` of strings 266 → 161, `keys().for` 72 → 50, `keys().for` with `m[k]` 150 → 120 |
| **`at` is a plain read.** `at(list, i)` and `at(list, i, default)` are lowered as the bounds test and the `Index`; where the `T \| Null` result is a box (a union of several types, a string or a list), `lin_array_at` reads it as one value, into stack storage when the box is not kept | `lin-ir/src/lower/zip.rs` (`rewrite_at`, `lower_boxed_at`), `lin_array_at_value` | | instructions per read: `Int32[]` 90 → 20, `(R \| String)[]` 230 → 138, `String[]` 240 → 162, `R[]` 208 → 197 |
| **Immutable globals are borrowed.** Reads of a top-level `val` take no reference | lowering | `fab1fd9f` | nbody 1319 → 779 ms |
| **Immutable pinned records** (§ Immutability inference): borrowed reads need no reference across calls | `rc_insert::immutable_pinned` | #906 | |
| **A field of an unwritten record takes no reference.** `val xs = t["xs"]`, where `t` is a parameter or an immutable module value of a record type no instruction writes, is borrowed even across calls which write other things | `rc_insert::pinned_field_read` | | |
| **A sealed array passed through as `AnyVal[]`** is an alias, not a retain/release pair | `rc_insert` | `131a9f0e` | |
| **Moves at last use.** A packed-record literal takes over last-use field values; `push` of a last-use record takes over its reference | `rc_insert`, lowering | #794, #814 | |
| **Escape analysis: stack records.** A non-escaping all-scalar record lives in an entry-block alloca and its RC instructions are deleted | `lin-ir/src/escape.rs` | `escape::analyze` | `records` 3.5 s → 0.58 s |
| **Escape analysis: stack cells.** A non-escaping `var` cell, and a loop-captured scalar cell on the local-use signal alone, is an alloca promoted to a register | `escape::analyze_cells` | `e448ecb0`, `320f21cc` | RAPTOR GROUP −31% |
| **Destination passing.** A function returning a record it just built gets an `f$dps(dest, …)` entry writing into the caller's stack storage, used only for a result that is never returned, stored, captured, passed on or sent to a thread. The stack record's header `size` is 0, which the generated drop reads as "stack-resident": it releases the fields and skips the free | `lin-ir/src/dps.rs` | #806 | interp −8% Ir |
| **Record shells without header traffic.** The destination entry writes only the fields, over the header its caller wrote, and a shell that is never retained releases its heap fields (`__dropf_*`) without testing its count, descriptor or size. The caller still writes the header: it is what a fault-cleanup block reads, and dropping that too is worth only 1% more on interp | `lin-ir/src/dps.rs` (`exclusive_shells`), `codegen/rc.rs` | batch 29 | interp −5.5% Ir |
| **Copy records** (§ Copy records) | `lin-ir/src/copy.rs` | #906 | |
| **`frozen()` is immortal**: retain/release become reads; deep RC walks skip frozen graphs, and a thread is handed a frozen string, list, map or record as it is, so no count it writes sits beside another thread's | runtime | `fd549282` | |
| **A write to a frozen value is looked for only where it costs nothing to speak of.** A write the compiler can see is to a frozen value is a compile error (`program_check/frozen_writes.rs`). The rest test a mark where the write tested it already (push, record-list and tagged-list stores, runtime writers) or where the test is hoisted out of the loop (flat number lists), and in the `String`-keyed map writers, only in a program which freezes a value of such a type. A program without `frozen` compiles to the same code as before. In a program with it, a whole-program points-to analysis (`lin-ir` `frozen_flow`) drops the check from stores to values which no `frozen` argument can reach: what is frozen, or handed to code the analysis does not model (foreign and most runtime calls, threads), keeps it. It is flow-insensitive, so a builder which fills a list and then freezes it keeps its checks. `LIN_VERIFY_FROZEN=1` keeps the dropped checks as traps. Before a flat number list write, the mark is part of the bounds check where the loop runs over a counter (a frozen list has no index in bounds), so such a loop is vectorised as before: a copy loop of a program which freezes numbers, 0.48 to 0.05 s. | `lin-ir` `CopiedRecords`, runtime `refuse_write`, `view.rs` | | `String`-keyed store −11% instructions, frozen or not: its fast path lost its stack frame |
| **Inline RC.** Retain/release are inlined with a non-atomic hot path; inline retain of keep-packed sum elements; a closure with a plain count above one is released inline; one runtime release call per pair release site | codegen `rc.rs` | `60cdef6a`, #832, `8a632d10`, `73196ccf` | |
| **Leaf release fast paths** for arrays and maps, with the drop out of line; split fast paths for tagged release and clone | runtime | #362, #421 | |
| **A counted value is stored inline.** A map committed to a value kind fills an empty slot with a string, list, map or record taking one reference, as it does a scalar, and overwrites one by storing the new pointer and then releasing the old (nothing when they are the same); a growth and an immortal map take the full path | `lin-runtime/src/map.rs`, `map_store` | | 1000-entry fill of record and list values: 13% fewer instructions, 10.9ms to 9.3ms |
| **Two runtime flavours.** In a program that spawns threads, each top-level value's graph is promoted once to *shared* (an atomic count word) and `lin-runtime-shared` is linked; every other program links the plain archive, which has no shared paths | `lin-runtime` feature `shared-rc` | #673 | about 4% on RC-heavy single-threaded code |
| **Dead boxed-union results.** A statement-position `match`/`if` no longer boxes arm values nobody reads | `lin-ir/src/dead_union_result.rs` | `10307620` | |
| **Unread results are not built.** A call whose result nothing reads calls a copy of the function without the reads (`lin_array_at`) and boxing that only fed the returned value. Only instructions that cannot fault and change nothing are dropped, and only a copy that saves an allocation is made | `lin-ir/src/unused_result.rs` | | a discarded `pop` of a `String[]`: 52.8M instructions to 26.0M over a bracket-matching loop (the `slice` idiom takes 31.4M) |
| **`pop` of a number or record list is inline.** The removal is the length less one, where the list holds its type flat (or as record pointers, releasing the slot's reference), is not empty and may be shortened; anything else calls the runtime | codegen `pop_slot` | | the same interpreter: 8.7G instructions to 5.7G. Records: a stack of 20,000 short walks 49 to 37 ms, a grid A* with a binary heap of records 3.11G instructions to 2.80G and about 6% less time |
| **A `Boolean[]` holds one byte a value** where typed code made it (a literal, `push`, `arrayAllocateFilled`, `map` and `filter` results, slices and copies of those). Parsed and `AnyVal` data stays in tagged slots, so nothing is copied or converted when such a list is typed: typed code tests the element tag at each access, and the two forms share every runtime operation. An empty flat list asked whether it is another list type becomes a tagged one, so the answer is that of any empty list. A scalar pushed into a tagged list of a union of scalars is stored inline | `lin-codegen` `bool_array_get`/`_push`/`_set`, `lin-runtime` `flat_small_int` | | against tagged slots: 1M sieve 180 to 75 ms, 50M sieve 600 to 124 ms and 770 to 54 MB, queue BFS 97 to 72 ms, flags through `map`/`filter` 32 to 18 ms, subset sum 65 to 40 ms. Against `UInt8[]`: BFS 72 to 69 ms, life 29 to 23, subset sum 40 to 26, flags 18 to 2 (the byte program's chain is fused and vectorised, a `map` of flags is pushed one at a time) |
| **A freed list of scalars releases nothing.** Each slot's tag is tested rather than released (the leading scalars eight at a time), since a list's static type does not prove what its slots hold | `lin-runtime` `release_elements` | | 1M sieve 192 to 184 ms, flag lists 39 to 33 ms; the 50M sieve is bound by its 770 MB and does not move (a byte per flag: 54 MB, 690 to 140 ms) |
| **Read and remove moves the element.** `lin_array_at` followed by the removal of the same position is one `lin_list_take`: the list's reference moves to the result, with no retain and release | `lin-ir/src/list_take.rs` | | a used `pop`, same loop: 53.7M to 41.5M (`at` with `slice`: 48.0M) |

### 2.3 Allocation and memory layout

| Technique | Where | Introduced | Effect |
|---|---|---|---|
| **mimalloc** is the default allocator; ≤ 8-byte-aligned layouts call `mi_malloc`/`mi_zalloc` directly | `lin-runtime` | `8baa04ca`, #361 | RAPTOR LOAD −42% |
| **`filter` reserves for a large source**: from 262,144 elements the result is given room for the whole source and, if less than half was used, shrunk after the loop, so keeping most never copies a doubling buffer. Not for a counted `range`, which takes no memory to begin with; a refused allocation leaves the result to grow | `lin-ir` `combinator.rs`, `lin-runtime` | | Peak, 1M `Int32` kept: 24 to 14 MB and 9% less CPU; 400k Strings 45 to 31 MB, 12% less. Keeping little costs about the same instructions |
| **LLVM-visible raw allocator.** Records and sum nodes are allocated by `lin_obj_alloc` (an LLVM allocation family) with the header written inline, so LLVM forwards the count store and deletes dead constructions | codegen, runtime `sealed.rs` | #734 | binarytrees −17.5% Ir |
| **No zeroing.** Construction writes every byte itself; map slot tables and slice storage are not zeroed; runtime-built blocks use `alloc_zeroed` | codegen, runtime | #734, `2da467fb`, `73dcc5ca`, #364 | |
| **Closure and environment in one block** | codegen `call.rs` | `fd9a96c9` | |
| **Static heap descriptors** passed to record-array allocation | codegen | #619 | |
| **Generated drop functions** per record layout and sum type, and per-layout element-drop loops for record arrays, instead of the runtime's descriptor walk | codegen | #632, #798 | binarytrees −22% Ir |
| **Bounded-recursion drops.** Children are released recursively to depth 64, deeper subtrees by a cold iterative loop. `drop_rec` must stay `#[inline(never)]` (inlining it cost binarytrees 8%); an always-iterative drop stack cost interp 8%, and a depth-threaded stack was 10–20% slower despite fewer instructions | runtime | #278 | constant stack without the iterative cost on shallow trees |
| **Map value unboxing.** Homogeneous `LinMap`s store 8-byte payloads; mixed maps keep 16-byte `TaggedVal`s | runtime `map.rs` | `e0f76ff3`, `c4a19fc8` | no value RC for scalar maps |
| **Narrow `{ Int32: Int32 }` maps.** 8-byte slots and 4-byte order entries (key kind 3). A write the layout cannot hold widens the map in place to the ordinary integer map. Inline code needs no test: only the fused read-modify-write of this type writes a value word, 4 or 8 bytes wide | runtime `map.rs`, `lin_map_upsert_value_i32` | | about 9 bytes an entry, from 20; 250,000 entries: 12.5 MB to 6.5 MB |
| **Array length preallocation**: `reduce`/`map` over range sources count and preallocate | lowering | #793 | |
| **A free takes over an abandoned page.** `page_reclaim_on_free=1` (mimalloc's default, 0, lets only the page's own thread take back a full page it gave up): a thread that frees what another made adopts the page, up to 16 a size class, and the later frees in it need no atomic operation. Set by `lin_args_init`; `MIMALLOC_PAGE_RECLAIM_ON_FREE` wins | `lin-runtime` `configure_allocator` | | 8 threads: a parallel map returning records 257 to 204 ms, over a frozen list 140 to 79 ms, parsing 800k JSON lines 119 to 92 ms; 600k records returned by pool tasks on 4 threads 42 to 27 ms. Single-threaded programs, a worker pipeline, a server, request and reply with a worker, and producer/consumer: no change. Peak memory up to about 20 MB higher where one thread frees what others make |

**Open campaign, list elements:** a list of strings, lists or maps holds 16-byte tagged slots; 8-byte pointer elements would halve them (estimated on a word-grouping program: 40 MB peak to about 31 MB).

#### Bytes per kept object

Bytes of one object, not counting the slot that holds it (Lin: peak RSS over 1,000,000 objects; Node 26: `heapUsed`).

| Shape | Lin | Node |
|---|---|---|
| record of 2 / 4 / 8 `Int32` | 32 / 48 / 64 | 40 / 56 / 88 |
| list: empty / 1 / 3 / 10 `Int32` | 80 / 80 / 80 / 112 | 32 / 56 / 72 / 128 |
| short string | 32 | 24 |
| map of 3 | 260 | 184 |
| slot in a list, holding a record | 8 | 8 |
| slot in a list, holding a list, string or map | 16 | 8 |

Ways to shrink them, none built because nothing measured shows a speed gain: a list header of 40-48 bytes instead of 64 (the record-list fields out of line) and exact-size buffers for literals (`[x]` about 56, empty 48); one descriptor pointer in a record header instead of two (16 bytes instead of 24: -8 for 2 fields, -16 for 4 and 8 after size-class rounding); 8-byte typed pointer slots for lists of lists, strings and maps; a small-map form.

### 2.4 Calls, closures and combinators

#### Tail calls

A direct self tail call stores its arguments into the parameter slots and branches back to a `tco_loop`
header; `mem2reg` turns the slots into phis, giving a native loop in constant stack (the guarantee of spec
§28.3). Mutual tail recursion is not optimised, and neither is a self tail call that relies on default arguments
(it goes through the default-fill adapter as an ordinary call): pass every argument explicitly in a recursive tail
call. The tail position is marked by the checker (`is_tail`). `return f(x)` is a tail call: `return` is eliminated
before checking (COMPILER.md § `return` elimination), so a `return` in tail position is the tail value of an `if`/`match`
chain and the passes that reason about a function's result (tail calls, destination passing, Copy records, flat pairs,
escape analysis) see the same IR as the equivalent nested `if`/`else` without `return`. Duplicating the statements
that follow a branch into every branch that falls through is the only cost, and it is bounded by the number of such
branches (an `if … then return` guard has one fall-through path, so nothing is duplicated).

**Constant-trip loops.** A small (at most 160 IR instructions) self-tail-recursive function whose integer counter is
compared with a constant and advanced by a constant, called from at most three sites that each pass a constant start
within 16 of the bound, is marked `alwaysinline` with `llvm.loop.unroll.full` on its back edge, so a nest of fixed
loops over a few elements is unrolled into registers as a constant-bound `for` would be. Thin drivers that only call
such functions are inlined with them; a hinted function may call only leaves, imported functions and other hinted
functions, with no cycle and an expanded size within 4096 IR instructions. `lin-ir/src/unroll_hint.rs`,
`LIN_NO_UNROLL_HINT=1` (#961). Needs the static arrays above to pay on nbody: raising the global inliner and
unroller thresholds instead reaches 1.23x on nbody and regresses dijkstra by 24%.

`range(a, b).for` and `.reduce` loops are unrolled fully too when both bounds are constants, or counters of an enclosing
such loop plus a constant (`range(0, 4)` around `range(i + 1, 5)`), each runs at most 16 times, and the bodies are
arithmetic, flat scalar array reads and writes, and calls to leaves. A function made only of such loops, called from at
most three sites, is inlined with them. nbody's pair loops written with `range.for` and `range.reduce`: 1358 -> 802 ms
(the tail-recursive form: 784 ms).

**Scan loops.** A flat scalar array read is emitted with its data-pointer load *before* the bounds check
(`flat_array_get`/`flat_array_set`), so the load sits in a block every iteration runs and LICM hoists it whenever
nothing in the loop can write a header field (a push, any call) and the array is the same loaded value. The header is
always a live array, so the early load cannot fault; a loop that pushes or reassigns keeps reloading, as before.

**Vectorised element loops.** The vectoriser needs the data pointer hoisted before it runs, or the addresses have no
fixed base: it emits scatters and gathers, or nothing. Two things get in the way. InstCombine sinks a load whose uses are
all behind the bounds check, so the cold `lin_flat_array_oob_at` call takes the data pointer as a second use
(`llvm.assume` in every access made nbody 3.5% slower, `llvm.fake.use` stops the vectoriser). And a second list's
loads are behind the first list's check, so at the first flat index of a block the headers of the other lists it indexes
are read early and held with `llvm.assume` (`read_later_array_headers`). 81,920 `Int32` elements, 20,000 times: fill
393 -> 29 ms, `d[i] = s[i]` 487 -> 46 ms, `d[i] = d[i] + s[i]` 491 -> 47 ms (AVX2: 351 -> 29, 500 -> 47, 493 -> 55).
The loops must have `Int32[]`-like operands and nothing that calls; record lists are not covered.

A
small (at most 40 IR instructions) self-tail-recursive function made only of arithmetic, comparisons, global reads and
flat scalar array reads (no call, store or allocation, so nothing in it can change an array) gets
`llvm.loop.unroll.count 4` on its back edge, since LLVM unrolls no runtime-trip loop on this target by default. The
unrolled body keeps its branches (no cmov chain: `minFrom`'s select stays a `jl` over a `mov`) and its per-element
bounds checks, so an out-of-bounds read faults with the same index. `lin-ir/src/unroll_hint.rs` (`scan_tail_loops`),
`LIN_NO_SCAN_UNROLL=1`. dijkstra (typed graph) min over 8 layout shifts 857 -> 763 ms (-11%); no other benchmark's
binary changed. Unroll factors 2/8/16 measured no better than 4.

**Position of the minimum or maximum.** A loop over a flat integer array that does nothing but
`if a[base + j] R a[best] then best = base + j`, with `R` one of `<`, `<=`, `>`, `>=`, gets a check in front of it
(`lin-ir/src/arg_extreme.rs`, codegen `arg_extreme.rs`, `LIN_NO_ARGMIN=1`). When at least 16 elements remain and the
whole range and the starting `best` are in bounds, a search returns the index and the loop state moves to the end, so
only the loop's exit test runs; otherwise the loop runs unchanged and faults as before. The search takes the extreme
with 16-element vector operations, four accumulators at a time from 64 elements, and then finds its first (`<`, `>`) or
last (`<=`, `>=`) occurrence.

Measured (Threadripper 9980X, pinned, interleaved; each build linked with its own runtime):

| | before | after | `LIN_NO_AVX512=1` before / after |
|---|---:|---:|---:|
| dijkstra, min / median of 15, ms | 887 / 919 | 117 / 121 | 898 / 922 to 133 / 138 |
| dijkstra, Rust `-C target-cpu=native` | 813 / 845 | | |

A search of 16 to 64 elements called in a loop is 2 to 6 times faster; 2 to 15 elements are unchanged. No other
program under `benchmarks/`, RAPTOR included, compiles differently.

Details that are load-bearing:
- Short ranges stay on the loop: its predicted branches beat a scalar search holding the extreme in a register (8
  elements: 3.3 ns a call against 5.6).
- The search is `noinline` and holds the bounds checks, and a searched tail-recursive function is `inlinehint`. With
  the search inlined into it, or without the hint, the function stopped being inlined into its caller (8 elements: 80
  to 111 ms).
- The four accumulators and a find loop whose index advances by a constant (the overlapping last block is a separate
  exit, not a clamp) are both needed: with either one missing, dijkstra was about a third slower.
- It is emitted into the program's module so it is compiled for the host CPU (a baseline x86-64 build of the same code
  was only 696 vs 947 ms on dijkstra).

It matches a self-tail-recursive function (not a closure) and the inline loop of `range(a, b).reduce(...)`, with
either operand and branch order, a counter test of `<`, `<=` or `!=`, and a limit that is a parameter, a global, a
constant or the array's `length`. It does not match floats (NaN), record arrays, steps other than 1, `.for` or
`while` loops that update a `var`, `reduce` over the array itself, a body with any call, store or other read, a tail
loop short and constant enough to be unrolled whole, or `--debug` and `--coverage` builds.

**Rejected.** A trampoline: a heap allocation per call and more call-site machinery.

#### Callback specialisation

The monomorphiser lifts capture-free callbacks only. After lowering, a direct call that passes a lambda literal to a
function parameter the callee only calls, or forwards to functions that only call it (itself included), is pointed at
a clone of the callee: each call through the parameter is a direct call of the lambda's body and the captured values
are parameters of the clone, so no closure is allocated and LLVM can inline the body into the callee's loop. A captured
`var` passes its cell pointer, so the variable stays shared. A callee that stores, returns, captures, compares or hands
the parameter to the runtime keeps a real closure, as does a call whose argument or result types differ from the
lambda's. Imported functions that read no module global are copied into the caller's module first; their fault
locations still name their own source. At most 8 clones of a callee and 256 per module, callees of at most 600 IR
instructions. `lin-ir/src/closure_spec.rs`, `LIN_NO_CLOSURE_SPEC=1`; off under `--debug` and `--coverage`. A
1,000-element helper with a capturing callback: 29 ms -> the hand-written loop's time; analytics -11%; no binary in the
corpus grew.

#### Recursion unrolling

A function of at most 40 IR instructions that calls itself (and has no self tail call) has those calls pointed at a
copy of itself, whose calls go to a further copy, which calls the original; the copies are `alwaysinline`. Two copies
for one or two call sites, one for three. LLVM then merges identical calls that meet (`fib(n - 3)` from two branches),
and frames cover several levels, so the deepest recursion an 8 MB stack holds grew by half or more. The calls made,
their order and their faults are unchanged. `lin-ir/src/self_unroll.rs`, `LIN_NO_SELF_UNROLL=1`; off under `--debug`
and `--coverage`. `fib(44)` 1275 -> 62 ms, binarytrees -17%, a two-walk tree loop -15%. The `fib` figure comes from
merging pure calls and says little about other code: without calls to merge the gain is call overhead only.

#### Inline for loops

`for` over an array is an inline index loop; `range(a, b).for(f)` fuses into an `i32` counter loop
(`lower_range_for`) with no iterator allocated; a literal lambda body is spliced into the loop rather than
called. A general `Iterator` is a runtime struct driven through its protocol functions.

#### Cross-module generic specialisation

A call to a generic function from another module clones the generic body out of that module's typed IR,
substitutes the concrete types, re-homes it into the caller's module (body slots remapped, free references
rewritten to imports, intrinsics or foreign bindings of the source module) and emits a native local
specialisation. Only the importer has both the body and the concrete types; the imported module's compilation and
cache entry are untouched. Imported modules keep their generic originals as a boxed fallback. Each generic has a
specialisation budget; calls beyond it, polymorphic recursion and bodies that reference the origin module's globals
use the boxed original. A function generic only in its return type (the intrinsic wrappers) is inlined to the
intrinsic rather than specialised. The exception to the fallback is `std/object`'s `keys`/`values`/`entries`/
`fromEntries`, which always specialise (`object_never_boxed`): their boxed body returns a layout the result type
would misread.

#### Combinator inlining and fusion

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

#### Combinator loop emitter, flatMap fusion and devirtualisation

- `emit_combinator_loop` (`lin-ir/src/lower/combinator.rs`) is the single counted-loop scaffold for every
  combinator and `while`, parameterised by element access and early exit, with a latch block for the
  back edge.
- `flatMap` fuses as a push-model inner loop over each produced array instead of splitting the chain. A
  chain that ends in the list, with a callback that returns a list literal, appends the elements straight to
  the result (all are evaluated before the first is appended) and builds no inner list. The same holds for
  an `if` between literals and for a block ending in one with no early `return`: the block's statements
  run for each element before any of its elements is passed on (a block form went from 74 to 14
  instructions per element).
  `xs.map(f).flatten()` is `xs.flatMap(f)` where `f` returns a list made in its body (a literal, or the
  result of `map`, `filter` or `flatMap`), which no later call can change, and `flatten` is not mocked
  (a literal body went from 98 to 14 instructions per element).
  A callback whose list is only appended to the result also writes to it directly where the list is a
  `map` or `filter` chain, or a literal with spreads, of numbers, booleans or strings: no inner list is
  built.
- A combinator called with a named top-level function as its callback is specialised per callback
  identity, turning the per-element boxed indirect call into a direct call (2.5x on a `find`/`some`
  microbenchmark). Higher-order functions are specialised per known callback in general, not by a name
  list.

Per-site ownership conventions (`Convention` facts consumed site by site) were superseded by the
ownership insertion pass (§ Ownership insertion); `LIN_OWNERSHIP_SHADOW` remains as a report-only check.

#### Call and combinator techniques

| Technique | Where | Introduced | Effect |
|---|---|---|---|
| **Monomorphisation** of generics (incl. `Number`, ADR-008), and specialisation of imported generics in the importer (§ Cross-module generic specialisation) | `lin-ir/src/monomorphize.rs` | | native code per type |
| **Typed closure entries.** A closure carries a second entry taking its arguments as a direct call does, matched by a signature id over their representations: scalars, `String`, `Null`, boxed unions, closures, arrays, maps, open objects and packed-record parameters, and any of these (or nothing) as the result. Sum, nullable-record and record results, and sum and nullable-record arguments, stay boxed: the lowering converts them at the call | codegen `call.rs` | #683, #925 | 2 → 0 allocations per call for `(Int64) => Int64` |
| **Boxed path out of line.** Where a call has a typed entry, the boxed call it falls back to (boxing the arguments, unboxing the result) is a cold function of its own, so it takes no registers from the typed call. Not in programs with unwind cleanup, `--debug` or coverage builds | codegen `call.rs` | | `closures` 8.71 to 7.41 billion instructions, about 1% of time |
| **Rare push and pop paths through stubs which keep the registers.** Growing a list, the dynamic fallback of a push and the slow path of a pop go through a `preserve_mostcc` cold stub, so the function around them saves no registers for them. Growth of a list of sum nodes is called directly: such lists are built a few values at a time, so it is no rare path, and the stub's saves cost a parser 4% in time | codegen `call_cold`, `call_cold_stub` | | a leaf function which pushes −39% instructions |
| **Guards inlined first.** A small function which tests something and either returns at once or calls a large function with a loop that nothing else calls is inlined into its callers, where it has more than one, before the main pipeline. LLVM inlines bottom-up, so it otherwise puts the single-caller worker into the guard first, finds the guard too big, and every early return pays for saving the worker's registers. The worker gets no attribute and is inlined wherever its own cost allows | `lin-ir/src/guard_inline.rs`, `codegen` `inline_guards` | | trip-based routing queries -36 to -38% instructions. Marking the worker `noinline` instead gave the same there but made loops of one or two rounds up to 3x slower |
| **Raw closure returns.** Anonymous closures return raw scalars or owned strings instead of a box; a local function that captures returns a raw scalar too: one declared to return a scalar is compiled that way, so it can call itself and its siblings by name, and one that only its closure value reaches is rewritten after lowering | `lin-ir/src/unbox_closure_ret.rs`, `lower/func.rs` | #733, #825 | a bytecode interpreter whose stack helper is such a function: 12.2G instructions to 8.7G; a recursive tree walk adding to a captured `var`: 852M to 426M |
| **Callbacks that name their function.** Inside a local recursive function, a callback that calls it or a sibling of its group is inlined like any other, so the locals it writes stay on the stack; its calls are ordinary calls, never the function's own tail jump | lower `capture_resolvable`, `call.rs` | | backtracking with a captured board: 29.8M instructions to 14.5M, the same function at top level |
| **Spliced helpers.** A local function `val` that is only ever called (never a value), not recursive and without defaults is not built: each call, in the body or in the callbacks of inlined combinators, is its body with the parameters bound as `val`s. What it captures stays the enclosing function's own variables, so they live in registers. A body called from several places is copied only while small. Not under `--debug` or coverage, which keep each function | `lower/splice.rs` | | loops calling a captured-`var` helper: 0.21 s to 0.00-0.08 s; a bytecode interpreter's stack helper: 5.65G instructions to 5.00G |
| **Callback devirtualisation.** A named no-capture callback to any generic higher-order function is substituted into a specialisation; non-generic higher-order functions are cloned per known callback; capture-free lambdas passed to repeatedly called callbacks are lifted; specs are shared by lambda identity and capped in size | monomorphizer | `8eba5dc6`, `1adae2e4`, #627 | `find`/`some` 2.5x |
| **Literal lambdas inline** at combinator call sites, capturing ones included; bare named callbacks are eta-expanded so they take the same path; stored capturing lambdas inline too | lowering `combinator.rs` | `991859b5`, `1a69b175`, `79cb0bbd`, `4a06cab0` | |
| **Combinator fusion.** `range().map().filter().reduce()` and record-array sources fuse into one counted loop with no intermediates; `flatMap` fuses as a nested loop. Only where step-by-step order cannot be told apart (ADR-051, `lower/effects.rs`): a chain splits between two steps with side effects, a step that reads what another writes, or a last step that may write the list being read | lowering `combinator.rs` | `e4f020e8`, `e3c7cebd`, `a261568b`, `599dfe20` | `array_pipeline` ~10x; `pipeline` 43 ms vs Rust 3.5 s |
| **Range loops.** `range(a, b[, step]).for(f)` is an `i32` counter loop, also after monomorphisation | lowering `lower_range_for` | `08caa622`, `32576991`, `95bc6e24` | |
| **Range sources.** `range(a, b)` followed by `map`, `filter`, `some`, `every`, `find`, `reduce` or a `map().join()` is counted, never built; `some`/`every`/`find` stop at the first answer. The step form still builds its array | lowering `LoopSource` | | 97 → 9 ms upper bound on a `map` over `range` |
| **Pairs never built.** `zip(a, b)` consumed by `map`, `for` or `reduce` walks both lists to the shorter length and binds `p[0]`, `p[1]` (or `val [x, y] = p`) to the two elements. Applies when the callback is a literal lambda that only reads the pair's two positions and calls nothing but `std/` functions on scalars and strings | lowering `lower/zip.rs` | | 1000 short lists and one of 5000, zipped and mapped: 212 -> 38 ms |
| **A chain over `zip` walks positions.** Any other chain over `zip(a, b)`, whatever its stages and ending, and `zipWith`, is rewritten to the same chain over `range` of the shorter length, each callback reading `a[i]` and `b[i]`, so it fuses as a `range` chain does. A side that is `reverse(list)` is read from the end of the list, when both sides are names or reversed names. The pairs are built where one is used as a value, or a callback can write a list | lowering `lower/zip.rs` | | `zip(a, b).map(f).sum()` on 5000 items, 1000 times: 85 -> 1.4 ms; a million on 5 items with `b = a.reverse()`: 106 -> 8.6 ms |
| **In-place `map` results.** A flat scalar `map` allocates for every iteration, writes each slot directly and publishes the length after the loop, so there is no per-element capacity check and a fault leaves an empty array. A `map` over `range` with a simple body vectorises | lowering `store_output` | | |
| **Direct reads of number lists.** A combinator over a `T[]` of numbers whose storage the type does not prove (a parameter, field or nested row) tests the buffer's `elem_tag` once and is emitted twice: a direct loop, which vectorises, and the tag-checking loop for a tagged buffer (narrowed `AnyVal`, `[]` + `push`). A callback too large to copy is emitted once, with the test on each element. A step over `sliding` or `chunk` of such a list is versioned on the list itself, so the window reads are direct too | lowering `lower/packed_source.rs` | | a packed buffer never becomes tagged, so one test holds for the direct loop; the tagged loop must keep testing |
| **Array forms of iterable generics.** A `std/iter` combinator declared over `T[] \| Iterator \| Stream` and called with an array is specialised again with the receiver typed `T[]`, so elements are read and passed to the callback in their own representation and results keep it. `some`, `every` and `find` inline like `map` and `filter`. A record list can be stored tagged under its type (#1064), so the array form over records tests the storage once and otherwise runs the union-receiver form. A `filter` of records, or of a type holding them, with a literal predicate is lowered at the call site, so the predicate is spliced into the loop; a list of packed records is tested there and lowered twice (`version_over_record_source`). Inside a chain (`rows.filter(p).map(f).sum()`) the `filter` is a stage like any other and builds no list: the stages read the list's own records, however it is stored | monomorphizer `array_receiver_variant` | | on 1000 elements, `some`/`every`/`find`/`take`/`takeWhile`/`dropWhile`/`flatMap`/`flatten` within 1.2x of a hand loop (from 3x to 25x); `drop`, `zipWith` 1.4x; record `filter` 1.7x (from 10x) before the predicate was spliced, which takes another 10% to 25% off the `lists` record filters; a `filter(..).map(..).sum()` chain over 100k records runs in a third of the time fused |
| **`while` loops.** `while(() => Boolean)` and `.while(…)` inline into direct loops; bodies capturing a packed-array element view inline | lowering | `7d8da9fb`, `d7b341cf`, `20b2155b` | |
| **Element address for inner loops.** A callback over a list of packed records whose function literals read the element (a nested loop) takes the element's address once per pass, and those reads are plain loads with no layout test or bounds check. Only where the body moves no records (`Effects::moves_records`): no write to a list that may hold them by any name, no assignment to its slots, no call whose effects are unknown. Not taken for reads outside an inner loop, where it stops LLVM unswitching the layout test (17% more instructions on one benchmark) | lowering `inline_lambda_body_packed_view`, `SealedElemBase` | | packing 292 -> 200 ms, records used as a matrix 156 -> 116 ms, nested-loop join 63 -> 57 ms |
| **`for`/`.for()` through the `lin_for` intrinsic** for inline dispatch | lowering | `4a7b7f59` | |
| **Inline `entries` slot walk** for typed maps. `map`, `filter`, `for`, `reduce` and chains of them over `entries(m)` read each entry from the map's slots and build no pair; only the parts the callback names are read, and the two-argument `entries(m, f)` is the same loop. This holds for a callback that reads only the pair's two positions, calls nothing but `std/` functions on scalars and strings, and writes no map that may be `m` (`entries` is a snapshot). Any other callback gets the pair list, or, for a `[k, v]` destructuring `for`, the slot walk | lowering `lower/zip.rs`, `lower_entries_inline` | `db405f77`, `cfa3d5fd` | `map`/`for`/`reduce` over a 1000-entry map about 700 to 157 instructions an entry (hand loop 150). `entries(m, f)` of record values 413 to 163 and of union values 318 to 105; `some` on the key alone 87-164 to 44; `filter` then `map` 172-366 to 112-214. The string keys and values these loops and the `keys`/`values` walks read stay the map's (`lin_map_key_str_borrow`, a `Def::View` of the map), taking a reference only where stored: both used 85 to 63 an entry (`Int32` values), 116 to 70 (`String` values) |
| **`some`/`every`/`find` as intrinsics** (no `while` thunk) | stdlib, lowering | `46527cf5` | RAPTOR PREP 41 s → 10 s at the time |
| **Heap-accumulator `reduce` inlined.** A record, array, map, object or string accumulator stays in its own representation through a phi loop, and a `range` source is counted. Nullable and union accumulators stay boxed | lowering `lower_reduce` | `af08bb7e` | RAPTOR −3.5%; 10M-step record accumulator 217 ms / 117 MB -> 49 ms / 6 MB |
| **Packed-array views.** `for`/`length`/`map`/`reduce`/`some`/`every`/`find`/`join` read fields in place from packed record arrays; `arr[i]["f"]` is one fused read for packed and boxed arrays. A union field held as a boxed value (`String \| Null`, `AnyVal`) is read from its slot like any other, so reading it does not copy the element out. `find` takes a reference to the matching record only, and reads in place only when its predicate writes no list or record. A record bound by a callback or a `val` is read in place only while its list slot cannot change: no write to a list that may hold records, through any name or call, is followed by another read of it (`view_survives` in `lower/effects.rs`); otherwise it takes a reference (#1212) | lowering, codegen `SealedArrayFieldGet`, `BoxedArrayFieldGet` | `a28c1097`, `ca5832ea`, `a7ea9daa`, `0c914f93`, `f93ebd0e`, `4de24771` | in-place iteration ~4.5x |
| **Native record-array specialisations** of `sortBy`, `minBy`, `maxBy`, `partition`, `sort`, `reverse`, `unique`, `take`, `drop`, `filter`, `slice`, `chunk`, `groupBy`; pointer-copy slice/copy | stdlib + lowering | #838, #927, #926, #625 | |
| **Bulk list copies.** `take`, `drop`, `slice`, `reverse` and each window of `sliding` over a list are one runtime copy of exact size (`lin_list_copy`, `lin_list_windows`, `lin_list_reversed`): elements are copied as a block and counted once, with no growth and no boxed receiver or result. The result never shares the source's storage. `concat` of number lists copies each operand as a block | stdlib, runtime `array.rs` | | on `Int32[]`: `drop`, `take`, `concat`, `reverse` in a short-list loop 68 to 48 ms; `concat`, `reverse`, `slice` of long lists 6 to 1 ms; `sliding` and `chunk` 28 to 19 ms |
| **Strings copied from tagged lists without a call.** Copying string slots retains each string inline; only other payloads call the retain dispatch | runtime `append_tagged_slots` | | `concat` and spread of 32 to 1000 strings: about 2 to 1 ns a string |
| **Append loops copied in one go.** `xs.for(x => dst.push(x))`, `range(a, b).for(i => dst.push(xs[i]))` and the inner lists of `flatMap` and `flatten`, where both lists hold the same number, `Boolean`, string or record type, are offered to `lin_list_append_range` for runs of 9 or more: it grows the list once, as pushes would, and copies the slots, taking one reference each. It does nothing, and the loop runs as before, when the lists store elements differently, a tagged slot holds anything but a string, the target is frozen or a view, or the range leaves the list. A loop of no turns reads neither list | lowering `lower/bulk_append.rs`, runtime `lin_list_append_range` | | 32 elements and more: numbers and `Boolean` 0.4-0.7 to under 0.2 ns an element, strings about 2 to 1 ns, records 1.5-2.7 to 1-2 ns; `flatten` of numbers 1.3 to 0.06 ns at 1000. Up to 8 elements unchanged |
| **`concat` of record lists copies the pointers.** A `concat` of two lists of one record type, converted to a list of that type, allocates the list and calls `lin_record_list_concat`, which retains the records in one run. It used to box each record into a tagged list and then convert that list back. Where a record has another type, or a slot is empty, the old path runs. | 10-14 ns per element before. |
| **CSV writing in one buffer.** `std/csv` `stringify` hands the rows to the runtime (`lin_csv_write`), which scans each field once and appends to one string, in place of an array and a `join` per row (10,000 quoted rows: 3.3 ms to 0.55 ms) | `lin-runtime/src/csv.rs` |
| **JSON writing without intermediates.** `writeJson` serialises the value itself (no `serde_json::Value` tree); `toJson` reads record scalars from their slots and scans for escapes eight bytes a step (1,000 records, compact write 441 to 135 µs, `toJson` 194 to 139 µs) | `lin-runtime/src/json_serialize.rs`, `string.rs` |
| **Sorting.** `sortBy` sorts a key array by a runtime index sort (no closure call per comparison; direct compare for uniform numeric keys, `i64` keys kept); `minBy`/`maxBy` are typed folds; literal comparators get an inline unboxed merge sort. Over records it merges `Int32` positions into a snapshot of the list, so no element is retained or released per move | runtime, lowering | #678, #720, #629, #732, `7d47ec83`, `98df4f97` | 1000 records sorted 1000 times: 81 -> 17 ms (`sortBy` 11 ms). At 100,000 records, memory latency of the record reads dominates and `sort` stays about 4x `sortBy` |
| **A record sort borrows its snapshot.** The comparator reads the snapshot's records by pointer, with no reference count and no storage test at each read, and positions the merge makes are not bounds checked | lowering `lower_sort` | | 1000 records by two fields, instructions per element: 482 to 329 (Rust `sort_by` over `Rc<RefCell<_>>` 323) |
| **Sort, then read the front.** A `sortBy` whose result is only read by `.take(n)`, `.slice(0, n)` or `[i]` (directly, or through a binding with no other use) calls `_sortByFirst`, which computes every key and then selects and orders only the first `n` indexes, ties by input order. Above a sixteenth of the length (numeric keys) or a quarter (others) it sorts everything. `LIN_NO_SORT_FIRST=1` turns it off | `sort_first.rs`, runtime | #1139 | 50 of 50,000 records: 1.29 ms to 0.24 ms (int key), 37 ms to 7 ms (string-tuple key); `analytics` 1.45 s to 0.85 s |
| **`sort` with any comparator.** A comparator that is not a literal (named, capturing, stored, from a factory) over numbers or records is called from the same inline merge, which moves positions rather than records; over other element types `std/array` `sort` merges positions too | monomorphizer `try_inline_scalar_sort`, lowering `comparator_as_lambda` | | 100,000 records, named comparator 16.5 to 9.4 ms; 100,000 strings 41 to 35 ms |
| **Difference comparators.** `sort` by `a - b`, `b - a`, or the same over one field, over `Int32`s or records, or over `Int64`s under `toInt32`, sorts by the key (stable, ties in input order) and calls no comparator. A list whose keys are further apart than `Int32` holds, or whose elements are not stored at the key's type, takes the comparator merge. A `Float64` difference is not recognised: `toInt32` truncates it | lowering `combinator.rs` `difference_key`, runtime `lin_sort_by_difference` | | 1000 numbers 340 to 183 instructions an element, records 563 to 333; 2M records by an `Int64` field under `toInt32`, 501 to 108 ms |
| **No positions for a sort of nothing.** A comparator sort of fewer than two strings or records returns its copy of the list without the two index buffers | lowering `lower_sort` | | a trie walk sorting the keys of each node spends about 10% less time |
| **`sort` merges in its own body.** The merge passes are loops inside `sort`, so they are specialised with it; as separate generic helpers they ran their boxed originals and allocated a box per element read | `std/array` | | string sort about 2x; `micro_sort_strings` |
| **Second read of a record in a map.** In one block, `m[k]` read again with nothing written in between, and only inspected, is the first read with another reference, not a second lookup | `lin-ir/src/redundant_read.rs` | | `m[k]["n"] = m[k]["n"] + 1` 20 to 12 ns; `micro_map_record_update` |
| **Integer sort keys.** A flat `Int32`/`Int64` key array is sorted as packed `(key - min, index)` words: `sort_unstable` below 1500 keys, 11-bit LSD radix passes above (constant digits skipped); already ascending or strictly descending keys are answered in one scan. Keys too wide to pack keep the pair sort | runtime | | analytics 749 → 536 ms |
| **Float and narrow sort keys.** A flat float key array is sorted as one `u128` per element, the key's bits in float order above the position, so no comparison branches on the keys; flat integer keys of every width up to `Int64` take the packed path | `sort_perm_heads`, `sort_perm_flat_numeric` | | `sortBy(v => v)` over 300k random `Float64`, six times: 155 to 45 ms, peak memory unchanged |
| **Typed `sum`/`product`** overloads | stdlib | #732 | |
| **`some`/`every` leave at the answer.** The loop branches out on the predicate instead of carrying a flag to its header, so the flag is gone and the length test covers the element read: no second bounds check | lowering `combinator.rs` | | `xs.some(v => v == w)` over strings 23 to 15 instructions an element, `every` 20 to 14 (`find` and a hand loop take 14) |
| **Block search.** `some`, `every` and `find` over a packed number list, with a spliced predicate that has no effects and cannot fault, first test whole blocks of 64 elements with no exit inside the block, which vectorises; the ordinary loop starts at the first block holding the deciding element and reads without a bounds check | lowering `lower/block_search.rs` | | a miss in 5,000 `Int32`: 0.48 to 0.024 ns an element; a hit at the first element costs about 0.6 ns more; `lists` `search` 12 to 6 ms |
| **No list per window.** A `map`, `for`, `reduce`, `some` or `every` written over `sliding` or `chunk`, with a literal callback that only reads its window and writes no list, is one walk of the source. The window is a start and a width: `w[k]` reads the source and faults as the window would (no check for a literal `k` inside a literal `sliding` width), `length` is the width, `sum`/`product` and a `for`/`reduce`/`some`/`every` over `w` loop the range, and any other reader gets a view of it. A window that is kept, returned, captured, written or passed on is a list of its own, as before. The step is not fused with what follows it | lowering `lower/windows.rs` | | instructions per element against a hand loop: `sliding(3).map(w => w[0] + w[2])` 77 to 3 (3), records 882 to 35 (24), strings 1243 to 42 (30); `chunk(4).map(sum)` 33 to 25 (23), records `map(reduce)` 174 to 31 (22); `sliding(3).for` 427 to 3 |
| **No list for a walked literal.** `[a, b, c, d].for(f)` (also `map`, `filter`, `reduce`, `some`, `every`, `find` and chains of them), and `val ns = [..]` whose only use is the next statement's loop, compute the elements in order and then walk those values; no list is made. Numbers only, at most 8 elements; the body is lowered once and each element read picks among the values. A literal of constants is already static | `lin-ir/src/lower/combinator.rs` `literal_source`, `literal_into_loop` | | a grid search visiting four neighbours per node: 290 to 228 ms |
| **Joined ranges.** `concat` and `reverse` written over `take`, `drop` and `slice` of number or string lists copy the ranges straight into one list, when the operands after the first only read. A `concat` whose first operand is a plain list is left alone, so that it still extends it in place | lowering `lower/joined_ranges.rs`, runtime `lin_list_joined` | | `lists` `shortRotate` 45 to 19 ms (Rust 16) |
| **`flatMap` over part of a list.** A callback that returns `take`, `drop` or `slice` of a list, or maps or filters one, builds no list for each input: the steps after the `flatMap` run over that part where it is, under the same ordering rule as other fused chains. | lowering `lower/joined_ranges.rs` | | `flatMap(xs => xs.take(3)).map(..).sum()` over lists of 6: 144M to 37M instructions; with `filter` inside, 227M to 69M |
| **Block search for `indexOf`.** `indexOf` of a number in a packed list of them tests 64 elements at a time and then finds the position in the block that holds it. A list stored tagged goes to the function | lowering `lower/block_search.rs` | | `lists` `lookup` 8.1 to 0.6 ms (Rust 7.4) |
| **No reference for a string test.** The runtime functions behind `length`, `charCode`, `indexOf`, `lastIndexOf`, `contains`, `startsWith` and `endsWith` only read their arguments, so an element read out of a list is handed to them without a retain and release | `lin-ir/src/rc_insert.rs` `LEAF_RUNTIME_SYMBOLS` | | `lists` `searchWords` 16.6 to 13.7G instructions |
| **String sort keys compared directly.** `sortBy` over two string keys goes straight to the string comparison, without ranking their kinds first | runtime `lin_tagged_sort_cmp` | | `lists` `sortWords` 5.7 to 5.0G instructions, 26 to 24 ms |
| **A list sort key is kept as columns.** `sortBy(x => [a, b])`, written as a literal key function, pushes each part to a list of that part's type and orders the positions column by column, so no list is built per element and no comparison walks two boxed lists. A key function passed by name, or with a `return` before the end, builds the lists | `sort_columns.rs`, runtime `lin_sort_columns` | | 1000 records by `[age, name]`, instructions per element: 3844 to 1090 (Rust 530; a single `Int32` key is 197) |
| **Comparators over several keys sort by the keys.** A record or tuple comparator, written at the call or bound to a `val`, that is positive exactly where the first argument comes after the second in the order of up to four fields (tested by evaluating the body for every way the fields can stand: `!=`/`<` chains, differences, early returns, `val`s, descending and nested fields, integer, float, `String` and `Boolean` keys) reads each key into a list and orders the positions in the runtime. Kept on the comparator: under 512 elements (4096 with a float key), a subtraction whose key span would overflow, a NaN, equal keys that do not compare as equal, calls | `lin-ir/src/lower/sort_keys.rs`, runtime `lin_order_by_keys` | | 10M records by two `Int32` fields 5.4 to 1.0 s (Rust `sort_by` over inline records 1.8 s), 10,000 records 5x; peak memory +18% (two `Int32` keys), up to +50% (`String`, float or three keys) |
| **Integer, float and `Boolean` key columns are packed.** Where the value spans of all parts (and the position) fit one or two words, a list sort key is radix sorted as packed words; sorted and strictly reversed input is answered in one scan | runtime `order_packed` | | `sortBy(p => [p["group"], p["score"]])`, 10M records 3.4 to 0.68 s; a program that uses either grows by up to 90 KB |
| **Lines of a stream.** An ASCII line is checked a word at a time instead of going through the lossy UTF-8 decoder, and a stream callback is lent its index from the caller's stack instead of a heap box per call | runtime `stream.rs` | | `for` plus `map`/`filter`/`reduce` over 1M lines of a file: 115 to 85 ms (Rust 49) |
| **Chains ending in a fold or a search.** `sum`, `product` and `length` fold inside the chain's loop, and so does a `reduce` with any accumulator after `map`/`filter`. `some`, `every`, `find` and `while` also leave the loop at the deciding element, only when the stage callbacks have no effects and cannot fault (ADR-051). A float fold (`sum`, `product`, a record accumulator holding a float) stays out of a loop whose stages can give nothing for an element: every element would wait on the previous addition (10,000 `Float64` with few kept, 1.5x) | lowering `lower/fused_ends.rs` | | nullable `reduce` 88 to 34 ms; `map().filter().sum()` 26 to 9 MB; searches 2 to 11x |
| **Written-out `flatMap` lists.** A callback that is a list literal, or an `if` between literals, feeds its elements straight to the next step, so no inner list exists. At most 8 copies of the later steps per chain. A fold or search after any other `flatMap` is left to the plain `flatMap` followed by the ending | lowering `fm_splice` | | `flatMap().reduce()` 78 to 2 ms; `flatMap(if).sum()` 66 to 3 ms |
| **Capture-free local functions are called by name**, with their declared return | lowering | #869 | |
| **Named `flatMap` callbacks.** `flatMap(f)`, `flatMap(x => f(x, ..))` and `map(f).flatten()` are lowered as the body of `f` standing at the call, where `f` makes its list (a literal, or `map`, `filter`, `flatMap`), has no early `return` or default, does not reach itself and is at most 60 expression nodes: a function of the module, or a local one behind a lambda. Arguments are bound as `val`s. Imported functions, mocking, coverage and debug builds keep the call. A callback block's own bindings are lowered before its list is written to the result. A fault keeps its file and line | `lin-ir/src/lower/named_callback.rs` | | 3.3-4.5 to 0.3-0.4 ns an element, 74-104 to 15 instructions, as written in place; `.text` over benchmarks/compare and examples unchanged |
| **Direct dispatch of `find`/`some`/`every` with bare-function predicates** | lowering | `c6146e27` | |

### 2.5 Indexing, bounds and loops

| Technique | Where | Introduced | Effect |
|---|---|---|---|
| **Inline flat-array reads** instead of runtime accessor calls; the bounds check is one unsigned compare | codegen `data/index.rs` | `4905054c`, `b9829914` | |
| **Inline tagged-array reads.** The slot of a `String` (or other tagged) list is addressed inline after the same bounds check | codegen `tagged_array_slot` | | |
| **Inline flat-array push and set**, guarded on a non-null array of the exact width | codegen `data/array.rs` | `bf31df1f`, #623 | |
| **Inline record stores.** `xs[i] = record` on an `R[]` retains, stores and releases in place; an immortal, shared or read-only list goes to the runtime | codegen `sealed_ptr_array_set` | | a binary heap of records (2M pops and pushes) 248 to 180 ms |
| **Inline tagged-list stores.** `xs[i] = v` with `v` a string, a list or a boxed value writes the slot and releases what it held in place, a replaced string by decrementing its count there (the free is a call); a list with an element shape, an immortal or read-only one, packed storage and a bad index go to `lin_array_set` | codegen `tagged_array_set` | | 50M stores into a `String[]` 332 to 169 ms; GTFS feed load -16% with the row below |
| **Open-coded array length** as a TBAA-tagged header load | codegen | #616 | |
| **Bounds-check elision.** A forward dataflow proves `0 <= i < len` (also for `arrayAllocateFilled` lengths and range-for reads, with IRCE) and emits a plain load; this lets LLVM vectorise flat loops | `lin-ir/src/bounds_elide.rs` | `7bc94d4e`, `7dd2883f`, `bb36459b`, `ef1ce4ac` | nbody −10% |
| **Loop range checks.** An innermost counted loop (`i < end`, step one) whose unproven reads and writes of number lists are at the counter plus or minus values fixed in the loop, with one exit and nothing in it which can change a list's length, storage or marks, is copied. Before it, one test per list: the whole range is in bounds, computed in 128 bits, and a written list is neither frozen nor read-only. The copy has no checks, so it vectorises with a short vector remainder; one-byte elements run 2 vectors at a time, not 4, which halves the rows too short for it. Otherwise the loop as written runs, so faults keep their index, place and earlier writes. Bodies over 80 instructions and functions past 16 copies are left. `LIN_NO_RANGE_COPY=1` turns it off | `lin-ir/src/range_copy.rs`, codegen `emit_range_in_bounds` | | rows of 8 to 32 elements: `min`, copy and fill of 4 to 17 ns to 2 to 4.5 ns; `.text` of `benchmarks/compare` +0.03% |
| **Cold out-of-bounds paths** are `noreturn` and TBAA-tagged so LICM hoists around them | codegen | `ede1f22a` | |
| **A loop over a table row is not split.** `range(starts[k], starts[k + 1])` usually runs a few times, and entering the loops IRCE makes costs more than the checks it removes, so the loop is kept whole and checks every read | lowering `ROW_LOOP_HEADER`, codegen `exempt_short_loops_from_irce` | | a transfer generator −10% time on one thread |
| **The inliner is not charged for what rarely runs.** A call which only faults, and a call to a cold stub, count for nothing, so a small function which reads several lists or pushes is still inlined | codegen `discount_cold_calls` | | a transfer generator −13% time on one thread; text of 334 programs +0.001% |
| **Prefetch in record-list walks.** A `R[]` holds pointers to records, so a list in another order than allocation (after `sortBy`, a shuffle, churn) takes a miss per element. Where an element is read at a counter stepping by one (combinator loops, `range` index loops, `while`) and the loop holds one list, the record 16 elements ahead is prefetched, from 128K records up. Below that the hint only costs time, and where the list is re-read each iteration (`rows[i]` of a top-level binding) its checks cannot leave the loop | `lin-ir/src/record_prefetch.rs`, codegen `compile_ir_prefetch_elem` | | sorted list of 1M records: 16.8 to 11.4 ns per element, with `String` fields 52 to 29; `particles` shuffled (1M) frame loop halved; 2 to 4 more instructions per element on walks of shorter lists |
| **Lookups and fields started early in record-list walks.** A lookup keyed by an element's field is a chain of dependent misses (record, table, value, the value's fields and what they point at) that the processor cannot overlap between iterations. In the walks above: from 512K records, the targets of the pointer fields the loop reads are prefetched 12 elements ahead, where the same field of the current element and the next point more than 4 KB apart; where a map of 1M slots or more (about 460K entries) is read by an element's `Int32`, `UInt32`, 64-bit integer or `String` field, from 128K records the table entry is prefetched 16 ahead (12 for a String), the value 8 ahead and the fields read from a record value 4 ahead. The later steps follow the first control byte that matches without comparing keys. Freeing a record list of 512K or more prefetches the blocks its records hold the same way. All of it lies behind the walk's test of the list's length, so a list under 128K runs nothing more, and a longer one with a smaller map runs one test of `LinMap` capacity (1 instruction in 100 in a loop that is only a lookup). The calls go through cold `preserve_most` stubs, so the loop keeps its registers, and record-list drop functions test the length once and have a loop of their own for long lists. A map in a `var` cell read in the loop gets no hint | `lin-ir/src/record_prefetch.rs`, codegen `index.rs`, `rc.rs`, runtime `map.rs` | | Join of 5M orders with 1M customers 1.34 s to 0.74 s (Rust 0.47); the same join on a String key 1.43 to 0.88 s (Rust 0.79); join and sum 0.80 to 0.45 s (Rust 0.30); group join 1.13 to 0.97 s (Rust 0.67); a `group` program (`surv6`) 2.70 to 1.77 s. A loop whose lookups all hit a hot corner of a large map pays about 3 ns an iteration (20M lookups of 100 keys in 1M: 55 to 109 ms); loops that are one lookup in maps of 200 to 300K entries are within 1% in instructions and time |
| **Reads at loaded addresses started early.** `ys[xs[i]]`, `edges[first[queue[h]]]`, `lists[level[i]].start[from[i]]`: the address is loaded, so the hardware prefetcher cannot follow it. In a loop whose turns are long (at least half run a loop, taking each way of a branch as equally likely; the loop and the reads may be in the loop body or in functions of the module it calls, two calls deep; a loop in a called function counts only when it runs a length known on the way in, as one which stops at what it finds often takes no turn: counting T-REX’s covering loop made its ranking stage 30% slower on one feed and 2.3 times on another), the address is computed for a turn up to 16 ahead, from its own bounds-checked loads, and that line prefetched; a failed check drops the hint. A list under 256 KB costs one length test. Where no turn of the loop can move or replace a list's storage (`list_headers`), the header of a list from outside is read once, on the way in, and the hint tests only its index. Any other loop gets none: its later turns are already in the processor window, and `sum + table[at[i]]` over a 100 MB table ran 10% slower with a hint. Scalar lists only, at indices made with `+ - *`, from record fields and record-list elements which the loop gets from outside | `lin-ir/src/record_prefetch/indirect.rs`, codegen `hint_chain.rs` | | Breadth-first search of 4M vertices 280 to 105 ms. T-REX range queries written with a shared helper for the transfer loop, or with a helper's loop written into it, run as the other form does (they ran 30 to 36% slower when only the loops written in a body counted) |
| **Positive-only indexing.** A negative index is out of bounds for reads and writes (`arr[-1]` faults; `.at(-1)` counts from the end), so a check is one unsigned compare | codegen, runtime | `65d951ec`, #909 | |
| **A reloaded length compared with a sign-extended index.** An `Int32` index is compared zero-extended with the length clamped to 2^31, one clamp shared by its compares and free where it is computed once, outside every loop around them. Where a loop computes it again on every turn (a list reached through a record field, or a list another function may resize), a pass over the optimised module compares the sign-extended index with the length instead, at one extension each. A compare no loop goes round takes the extended index too where at most three compares share its clamp (a function called once per element: T-REX `de` range queries -2.2% instructions, `compare/interp` -0.3%, time unchanged within noise). With more sharing it and no loop to compute it again (an unrolled one) the shared clamp stays: rewriting it cost such a check 8% of wall time. Using the extension for the address as well saved nothing. Keeping it inside a loop because more than three compares shared it, or something else used it, cost `compare/sudoku` 15% of wall time while running 6% fewer instructions, so judge a change to this rule by wall time. Sign-extending everywhere cost `compare/bytecode` 3% of wall time, a `movslq` per index | codegen `reloaded_bounds.rs` | | instructions: raptor port -9%, connection scan -9%; connection scan queries -6% wall |
| **Unchecked sum-array reads** where the array provably holds only packed nodes (literals, `map`/`push` builds, locals, module literals read by index, arrays handed only to read-only callees) | `lin-ir/src/array_form.rs` | #918 | bytecode 35 → 25 ms |
| **Keep-packed sum arrays.** Sum array elements are stored as packed nodes, read zero-copy and inline, retained inline; assigning a node into a sum array keeps it packed | codegen, runtime | #680, #849, #832, #823 | `Shape[]` read+match 380 → 41 ms |
| **Box-free sum-array stores.** Pushing, index-assigning or building a literal of a sum node into a `Sum[]` stores `{TAG_SUMNODE, node}` directly and moves the caller's reference into the slot (a retain first when the pass kept the operand), instead of boxing the node, calling `lin_push_dyn`, retaining and freeing the box. Inline when the array is a plain tagged array with room; growth, other element tags, immortal arrays and null go to `lin_array_push_sumnode_owned` / `lin_array_set_sumnode_owned` | codegen `data/array.rs` `sum_array_push_owned_inline`, `data/index.rs`, runtime `array.rs` | #1015 | interp (union tokens) −25% Ir |
| **Generated sum-array element drop.** An array of a static sum type is allocated with `elem_drop` set to a generated loop that releases `TAG_SUMNODE` slots inline (the sum's own drop function at zero) and hands any other tag, such as a value pushed through an `AnyVal` view, to `lin_array_release_elem`; slice, concat, map and filter results carry it | codegen `rc.rs` `sum_array_drop_fn`, runtime `array.rs` | #1015 | interp −5% Ir |
| **Immortal payload-less sum nodes.** A variant with no field but its discriminant, of a sum no instruction of the program writes (`lin-ir/src/immut.rs`), is one constant node with an immortal count per variant, not an allocation per literal | codegen `data/object.rs` `static_sum_node` | #1015 | interp −3% Ir |
| **In-place substring parsing.** `substring(s, i, j).parseInt32()` (and the other `std/number` `parse*` and `tryParse*` functions) parses the codepoint range without building the substring when it has no other use | `lin-ir/src/parse_range_fuse.rs`, runtime `number.rs` `lin_parse_*_range`, `lin_pair_try_parse_*_range` | #1015 | interp −3% Ir |
| **A known-ASCII string is cut at its indices.** Where the string is already known to be ASCII and both indices are in range, the byte range is the index range, with no call | runtime `string.rs` `codepoint_slice_range` | | `interp` −6% instructions, −4% time (a number parsed out of the source per literal) |
| **A union member told by its fields.** `v is T`, with `v` a union and `T` a record, answers from which fields `v` carries: `false` without one `T` requires, `true` when it cannot be any member outside `T`, the schema walk only for a value that could be both. A `T` holding a literal is never answered `true` this way (#1290, #1310). The walk also shapes and marks the lists and maps it visits, so a value takes it until none is left to write: each list and map recorded as holding only scalars, lists of numbers packed, records looked into (at most 64 containers, else the walk runs). That is read off the value on every test; nothing is remembered | `lin-ir/src/lower/member_test.rs` | | A test over a record with a list no longer grows with the list: 100,000 tests of 100 elements 1,583 ms to under 2 ms |
| **A record told by its layout.** Where a test on a union asks only which fields a value has, the record's descriptor is compared with those the union's record members are built with, and a match is the answer: no lookup by name. Any other layout, a map or a sum node is looked into as before. The test depends on the descriptor alone, which is a static constant, so there is nothing to cache or share. A lookup that remains stops at the field | codegen `known_layouts`, `emit_layout_test`; runtime `lin_value_has_field`, `lin_value_field_settled` | | instructions per element, a two-record union with a list field: `v is T` 511 to 55, `match` 523 to 67, `is` the member with the list 863 to 294 |
| **A union field loaded from its slot.** `u["f"]`, where every record member of `u`'s type declares `f` at one type, compares the record's descriptor the same way and loads the slot, taking the reference the lookup by name would have handed back. Scalars, strings, lists, maps and records; up to 8 layouts, and each read costs about 20 to 170 bytes of code. A field the members declare differently, an optional one, a wider layout, a map or a sum node is looked up by name | codegen `union_field_layouts`, `union_field_read` | | instructions per element over a plain loop: `Int32` 201 to 15, a list 314 to 38, a field of a record 328 to 26, `String` 289 to 46 |
| **Inline array case of an `AnyVal` integer index** | codegen | `56e4ded2` | |
| **Module `var`s in registers.** Module vars are internal globals and `main` is `norecurse`, so LLVM localises vars only `main` touches and keeps them in registers across loops that only call the runtime | codegen | `4dd2bfce`, #863 | |
| **Redundant-read elimination** for `Index`/`FieldGet` (escape-gated CSE; scalar-nullable map reads included) | `lin-ir/src/redundant_read.rs` | `e29e288c`, #193 | |
| **Box/unbox cancellation** peephole | `lin-ir/src/box_unbox_elide.rs` | `a92c31a6` | |
| **Pure-value sinking** into the one branch that uses it | `lin-ir/src/sink_pure_val.rs` | `02b58f1a` | |
| **One pass pipeline** for the entry module and every import, stdlib included | `lin-ir/src/pipeline.rs` | #827 | a hot loop in an imported module −63% Ir |
| **A minimum of three is two choices.** `if a <= b && a <= c then a else <min of b and c>` (and the maximum, with any of `<`, `<=`, `>`, `>=`) over integer names and literals is rewritten to choose between `a` and the result for `b` and `c`. Both are then selects; written as it stands the `&&` leaves a branch. A plain `if a < b then a else b` needs nothing | `lin-ir/src/lower/extreme.rs` | | an edit distance 355 to 184 ms (Rust 203), an unpredictable three-way minimum 387 to 82 ms; with the first value always the smallest, 84 to 94 ms |

### 2.6 Strings

| Technique | Where | Introduced | Effect |
|---|---|---|---|
| **A split read only by field.** `val f = line.split(",")` measured and read only at constant indexes (also `val [a, b] = ...`) builds no list and only the fields read; a field only parsed (`parse*` or `tryParse*`) is parsed in place. Kept as a list where a read can run again without the split, or where the searches (index + 1 each) add up to more than twice the furthest | `lin-ir/src/split_fields.rs` | | 4 fields, 2 parsed: 1216 to 622 instructions a line (Rust 704) |
| **Cached string hash.** The FNV-1a hash lives in the `LinString` header (shared between runtime and literal emitter); codegen loads it and hash-gates `memcmp` | runtime, codegen, `lin-common` | `94b3ca7b`, `9ddcf6b6` | RAPTOR −25% |
| **A substring search without a searcher.** In a text of 33 to 512 bytes, `contains`, `indexOf` and the like look for a needle of 2 to 8 bytes by scanning for two of its bytes (SSE2/NEON) and comparing each hit; `memmem` built and hashed for every call. Longer texts and needles keep `memmem` | runtime `string.rs` `find_pair` | #1139 | 100,000 `contains` plus `indexOf` of a 40-byte text 68 to 41 ms. A short alternating text with a needle that nearly matches everywhere is 22% slower; texts over 512 bytes are unchanged |
| **One test for a loop of string reads.** A `for`, `reduce`, `some`, `every` or `find` over a `range` whose callback reads `s.charCode(i)` or `s.at(i)`, with `s` unable to change and `i` the range element, is lowered twice: where the range is inside an all-ASCII string the reads load the byte and nothing else, so the loop can vectorise | `lin-ir/src/lower/string_reads.rs` | #1139 | `find` over 2M characters 26 to 8 instructions a character; instructions for 59,000 characters: `charCode` 898k to 187k (Rust 144k), `at(i) == "a"` 920k to 211k (Rust 558k); `micro_string_index` 14.5M to 2.4M |
| **A request body parsed straight into its type.** `T.fromJson(parseBody(req))` reads `req["body"]` and parses into `T`, as `fromJson(readJson(path))` does; the rule matches any function that only reads a string out of its argument and parses it | `lin-ir/src/json_source_fuse.rs` | #1139 | 1,000 records: 16.9M to 4.5M instructions (Rust `serde_json` 2.5M). Not covered: `fetchJson`; a parsed value that is also used otherwise (returned by a helper, or a module-level `val`) |
| **A tested value decoded from its text.** For `val data = readJson(p); if data is Error then ..; T.fromJson(data)`, the parse checks the text and keeps it, holding only the fields the tests name; the decode parses the text straight into `T`. Taken only for tests of field presence, string fields and scalar types; a use reached only when a test is true is given the parsed tree | `lin-ir/src/json_source_fuse.rs`, runtime `json_held.rs` | #1139 | 240,000 lines parsed, tested and decoded: 5.78G to 4.39G instructions, 340 to 245 ms. Never decoded: 2.79G to 2.00G |
| **Integral floats written without the general formatter.** `toJson` and `toString` of records and lists wrote `250.0` through `{:.1}`, which formats an exact decimal expansion; they now use `lin_float_to_string`'s integer path | runtime `string.rs` `fmt_f64_into` | | Reading, filtering and writing 240,000 JSON lines: 3.72G to 3.42G instructions, 200 to 190 ms |
| **Cached ASCII state** in the hash word makes `charCode`/`at`/`length`/`slice` O(1) on ASCII strings (amortised, tracked for several strings) | runtime `string.rs` | #620, `b61d8c79`, `92c0f79e` | |
| **Position cache for non-ASCII strings.** A string over 64 bytes keeps, per thread, its codepoint count and the last index looked up, so `length` is O(1) after the first call and `charCode`/`at`/`substring` cost the distance moved: an indexing loop is linear (590 ns to 15 ns a character at 11,000 characters). | runtime `string.rs` | | |
| **Short non-ASCII strings are indexed by counting.** A string already known not to be ASCII skips the prefix scan, and the byte offset of character `i` is found by counting character starts eight bytes at a time (`at`, `charCode`, `substring`, `indexOf`'s start, `pad`, a cursor's forward steps). A short string's state is recorded at the first read that needs it. Nothing is kept between reads | runtime `string.rs` `byte_of_char` | | instructions a `charCode` loop of 32 characters 245 to 135 a character, `at` 401 to 169, `substring` 863 to 388; a money and cipher program with one `£` a line 300 to 160 ms (ASCII 100), a loop over an accented line 620 to 160 ms |
| **Open-coded length of an ASCII string**, and the state cached for short strings on first use | codegen, runtime | | |
| **Object patterns on a sum test the tag.** `has`/`is { "kind": "rect", .. }` over a sum node is a tag compare instead of building the node as a map for each arm | `match_.rs` `object_pattern_variant` | #1139 | about 3,700 instructions a match to 31 |
| **One string search.** `contains`, `indexOf`, `lastIndexOf`, `split` and `replace`/`replaceAll` use `memchr` for a one-byte needle. For a longer one, `contains`/`indexOf` scan haystacks of up to 32 bytes (16 for a one-byte needle) in place (no searcher to set up) and use `memchr::memmem` above that | runtime `string.rs` | #1139 | long one-byte miss 2.5 us to 0.35 us; long word miss 3.9 us to 0.9 us |
| **`replace`/`replaceAll` build the result once.** Matches are found first, then the string is written at its exact size, with no intermediate Rust `String`; a short string with no match no longer walks a byte-by-byte loop | runtime `string.rs` `replace_matches` | | no match in 4 / 10 / 53 bytes: 162 / 234 / 185 instructions a call to 97 / 133 / 160; HTML escaping program -26%, 97 -> 72 ms |
| **An unchanged string is not copied.** `trim`, `trimStart`, `trimEnd`, `replace`, `replaceAll`, `toUpper` and `toLower` give the source back with one more reference when the result equals it, and `replace`/`replaceAll` use `memchr` for a one-byte needle in a string over 16 bytes | runtime `string.rs` | | instructions: HTML escaping and building program -28%, INI parser -6% |
| **`matchPath` allocates on a match only.** The segments are compared as they are split, with no list of them, and the map of params is built when all match | runtime `server.rs` | | instructions of a URL routing program -26% |
| **`unique` without key strings.** Elements are hashed and compared where they are (cached string hash, record and map entries in any order), with no formatted string per element; flat integer and packed record lists keep their own paths | runtime `keyset.rs` | | |
| **`minBy`/`maxBy` over records.** With a literal key function that writes no list or record, the loop reads each record in place and remembers the winner's position, so only the record returned takes a reference | lowering `lower/arg_by.rs` | | 10,000 records: 40 to 24 instructions a record |
| **Slice views.** A `take`, `drop` or `slice` whose result is only indexed, passed to a stdlib function that reads it, or given to a function that does no more with it (not as a tail call), including inside a callback that a stdlib function runs before it returns, while no list that existed before is written (writes to a list allocated meanwhile don't count), is a header on the stack over the source's elements: no allocation and no element copy | lowering `lower/slice_view.rs`, runtime `lin_list_view` | | `slice` then `min`, `max` and `sum` of a short list: 327M to 245M instructions; a slice summed by a function it is passed to, 735M to 337M; a poker hand evaluator counting ranks inside a callback, 3.59G to 2.75G |
| **One string search.** `contains`, `indexOf`, `lastIndexOf`, `split` and `replace`/`replaceAll` use `memchr` for a one-byte needle. For a longer one, `contains`/`indexOf` scan haystacks of up to 32 bytes (16 for a one-byte needle) in place (no searcher to set up) and use `memchr::memmem` above that. The long-string searchers are out of line, so the one-byte scan of a short string has no large frame to set up (`contains` over 6-byte words: 76 to 57 instructions a call, `lists` `searchWords` 43 to 32 ms) | runtime `string.rs` | #1139 | long one-byte miss 2.5 us to 0.35 us; long word miss 3.9 us to 0.9 us |
| **Character compares without a string.** `at(s, i) == "x"`, `!=`, a `match` on literal arms and a compare of two `at` results read code points, when nothing else uses the one-character string. `LIN_NO_CHAR_FUSE=1` turns it off | `lin-ir/src/char_fuse.rs` | #1139 | 10,000 characters 47 us to 4 us (ASCII), 160 us to 55 us (non-ASCII) |
| **Stepping a non-ASCII string.** `charCode`/`at` of the character the last cursor stands on, or the next one, is answered in one step | runtime `string.rs` `cursor_step` | #1139 | `charCode` loop over 10,000 characters 94 us to 55 us |
| **Regex subject borrowed.** A call no longer copies the subject, and a known-ASCII one is not validated again or counted up to the match | runtime `regex.rs` | #1139 | on 11 KB `isMatch` 328 ns to 61 ns, `find` 854 ns to 251 ns |
| **ASCII form of a pattern.** A pattern that has searched 8 KB of ASCII text is compiled a second time with Unicode off, which matches ASCII text the same in a far smaller program (`\w` otherwise needs a table cleared on every search). Patterns with non-ASCII text, `\p`, `\x` or `\u` keep the one form | runtime `regex.rs` | | 360,000 log lines 240 to 160 ms; 3,000 patterns used twice on 14 KB each, the worst case, 0.56 to 0.59 s |
| **Prefix and suffix tests in line.** `startsWith`/`endsWith` are a length test and a `memcmp` in the caller, which LLVM expands into loads for a literal affix | codegen `emit_string_affix_test` | #1139 | about 46 instructions a test to 17 |
| **Copying a record list.** With room for every slot, `append`, `prepend`, `concat`, a spread and a slice copy of a record list take each record's reference in one inline loop up to the first empty slot, instead of a call per element | runtime `copy_all_retaining` | | An undo history that copies its record list on every change: 7.29G to 6.32G instructions, the copy itself 2.02G to 40M |
| **Cursor step in line.** The sequential step of a non-ASCII indexing loop takes only the slot address inside the thread-local access and decodes the character itself | `string.rs` `cursor_step` | #1139 | about 108 instructions a character to 71 |
| **Client connections kept open.** `fetch` and body-less `GET`/`HEAD`/`OPTIONS` share one agent; other requests, which could not be sent again, still open their own | `lin-runtime` `http.rs` `request` | | 9600 fetches, 32 at a time: 0.27-0.79 s to 0.12 s |
| **`join` in two passes.** One to size the result, one to copy into an unzeroed buffer; no list of slices | runtime `string.rs` | #1139 | 20,000 parts 58 us to 45 us |
| **Word-at-a-time hashing and ASCII scans**; `length` counts codepoints eight bytes per step | runtime | #745, #824 | |
| **Interning.** String literals are immortal; CSV field strings are interned in a thread-local table so equal keys compare by pointer; one-character and ASCII `charAt`/`at` strings are shared immortals | runtime | `42da6a14`, `9ab457a6`, #837, #421 | RAPTOR GROUP −22% |
| **Inline compares against literals**; `lin_string_eq` marked read-only | codegen | #618 | |
| **A scalar sort copies its input in bulk.** The list to sort and the merge's scratch are `lin_array_slice_as` of the input, a `memcpy` for a flat list, not a read, a tag test and two pushes an element | `lin-ir` `lower_sort` | | `sort` of 1000 `Int32` by difference 157 to 103 instructions an element (Rust 119) |
| **Natural-order comparators sort in the runtime.** A comparator, written at the call or bound to a `val`, that evaluates to a positive result exactly when `a > b` (or exactly when `a < b`, descending) over strings or integers is not called: the copy is sorted in place, with no position lists. Recognised by evaluating the body for `a < b`, `a == b` and `a > b`, so operand order, `<=`/`>=`, a missing equal arm and early returns are covered. Floats are in the next row | `lin-ir/src/lower/natural_order.rs`, runtime `lin_sort_natural_*` | | `anagrams` 2.24G to 1.30G instructions with the three rows below, 146 to 90 ms; `micro_sort_strings` 25 to 20 ms. `.text` of a program that sorts this way grows by up to 12 KB (corpus +0.29%) |
| **Float lists too.** Where the comparator's result for equal elements is not positive, a `Float32`/`Float64` list is sorted by the runtime's stable sort (`-0.0` and `0.0` keep their order) without the merge's scratch copy. The merge still runs for a list holding a NaN, which only it orders, and for one with at most a sixteenth of its neighbours out of order, which it passes over faster | `lin_sort_natural_floats` | | ns an element, random: 100 elements 28 to 10, 100,000 76 to 15; four distinct values 25 to 2; sorted 10 to 1 |
| **Characters, short joins and string lists.** `split(s, "")` sizes its list first and writes it directly; `join` copies pieces of up to 16 bytes with two overlapping loads instead of `memcpy`; freeing a list of strings releases string elements in the loop, without a call and tag dispatch each | runtime `string.rs` `split_chars` `copy_piece`, `array.rs` `release_elements` | | |
| **Inline test before a string compare.** `==`/`!=` of two strings answers in the caller when the pointers are the same or the lengths or last bytes differ, with one branch per question so each constant answer threads into the caller's branch | codegen `emit_string_eq` | | `indexOf` of a string 55 to 24 instructions an element; `find` of a record by name 26 to 19, `some` over strings 25 to 23 |
| **`toJson` writes from the slots.** A record's list, map and record fields are written from where they are, with no box around each; a string of up to 16 bytes (most keys) is checked and copied by two overlapping loads | runtime `string.rs` (`push_json_field`, `push_json_short`) | | 1000 records of a name, a number and two tags: 1584 to 1117 instructions a record (Rust serde 717); two allocations a record gone |
| **Record keys and long strings in `toJson`.** A descriptor row says at compile time that its name needs no escape, so the key is copied with no scan and no byte is added to the binary; the scan for escapes takes sixteen bytes a step (SSE2, NEON). Copying each key with `memcpy` gave only 2% of the gain | runtime `string.rs` (`push_json_plain_key`, `json_escape_in_block`), codegen `sealed_named_descriptor_of` | | 1000 records 1180 to 1007 instructions a record (Rust serde 717); a plain string of 200 bytes 22 to 9 ns, 2000 bytes 212 to 63 ns |
| **`map(..).fromEntries()` stores as it goes.** A `map` callback that returns `[key, value]` written out stores the entry in the new map itself, so no pair or pair list is built; nothing else can reach that map, so the order of stores cannot be told from storing afterwards | lowering `lower/from_entries.rs` | | 1000 records 1572 to 685 instructions an element (hand loop 685) |
| **A lambda applied where it is written** is its body with the parameters bound, and an unannotated parameter has its argument's type | checker `infer_call`, lowering `lower_applied_lambda` | | `((r) => r["k"])(x)` about 370 to 17 instructions |
| **A `val` that names a function is called as that function.** `val s = step`, and `export val step = step0` through any number of modules, call `step` directly, so it can be inlined; the value itself is unchanged. Not for generic or standard-library functions, nor past a `replace`d name | checker `fn_alias.rs`, lowering `register_call_aliases` | | a call through a re-export 213 to 1 instructions |
| **A union against a scalar or a string.** `==`/`!=` tests the kind and compares the payload in the caller, without boxing the other side; a number of another kind goes to the runtime with a box on the stack | codegen `emit_tagged_eq_value` | | `dedupBy` 779 to 582 instructions an element |
| **`findIndex`/`findLastIndex` with a predicate at the call** walk in the caller, so a record is read in place | lowering `lower/find_position.rs` | | 1000 records 35 to 21 and 31 to 15 instructions an element |
| **`findMap`, `tryMap` and `findLast` with a lambda at the call** take the library body in the caller, the lambda in place of the calls to it | lowering `lower/inline_spec.rs` | a list | 8 records, lambda writing a captured var: `findMap` 225M to 82M instructions, `tryMap` 981M to 237M, `findLast` 120M to 93M; the planner queries -11% 
| **`reverse()` then an early exit** (`findMap`, `tryMap`; `find`, `some`, `every` and `findIndex` over records and strings) reads the list backwards and makes no copy, when the callback writes no list. A number list is still copied for these searches: in order, they skip whole blocks of it | lowering `lower/zip.rs`, `lower/packed_source.rs` | a literal lambda | planner queries 1.86G to 1.76G instructions |
| **`match` on a `String` without a box.** When every arm is a string literal, a binding or a catch-all, the scrutinee stays a raw string and each arm is the same inline compare as `==`. The same for a record field that can only hold a string: read by a written name from a record, or a union of records, and compared (`==`, `!=`) or matched on string literals, `x["kind"]` is read as a `String`, not boxed. | `lin-ir/src/lower/match_.rs`, `lower/expr.rs` (`as_string_read`) | #1139 | an eight-arm dispatch 13 ns to 4 ns; a state machine testing `state["kind"] == "done"` 3.71G to 2.37G instructions |
| **Literal fields of a typed record.** An object pattern (`match` arm, `has`, `is { .. }`) whose keys are all declared fields and whose literals compare natively reads the field slots and compares, with no box and no lookup by name | `lin-ir/src/lower/match_.rs` | #1139 | an event dispatch on a `kind` field 485M instructions to 51M |
| **Compiled patterns are kept.** `std/regex` and `std/jq` keep the compiled form of the last 32 pattern texts per thread, so a literal pattern in a loop is compiled once | runtime `compiled_cache.rs` | #1139 | `matches` 28 µs to 0.11 µs; `jq` 150 µs to 1.3 µs |
| **Interpolation in one allocation.** The result is measured and allocated once; typed parts are sized by digit count and formatted straight into it; `xs.map(f).join(sep)` fuses into one buffer | lowering, runtime `strbuf` | `25dadf10`, #735, `3d43340a`, `b33dcd1a`, `27550dba` | |
| **Direct digit writes** (`lin_strbuf_push_i64`), float formatting through a stack buffer, a display stringifier into one buffer | runtime | #868, `e14223a7`, `8834758a` | |
| **A string or list stored as a map value without a box.** The box of either is only a tag and the pointer, so the map copies it from a view on the stack and takes its own reference | codegen `map_store_wrapped` | | string and list stores 23% fewer instructions, 20-27% less time |
| **One-pass intrinsics** for `utf8Bytes`, `fromCodePoints`, `tryParseInt32`/`Float64`; O(1) `byteAt`; `split` without a boxed iterator | runtime | `10b2339e`, `bb365056`, `6a506cf5`, `b8be27f1`, `f628bb20` | |
| **`hexEncode` in the runtime**, and `fromCodePoints` writes ASCII straight into the string | runtime `crypto.rs`, `string.rs` | | 100,000 base64/hex/SHA-256 records 140 to 60 ms |
| **Appending to a string in place.** An interpolation whose first part is dropped by the same step (a `var`, a `String \| Null` variable, a sealed record field or a map entry being overwritten, a `reduce` accumulator, a tail-call argument) calls `lin_string_append`, which extends the string when its runtime count is exactly the references about to go, growing by half again into the allocator's usable size. Aliased, literal, shared and frozen strings are copied as before. When no part is a float and the result fits the allocator's size class for the current length (a lower bound on its usable size, so no header field is needed; runtime flag `lin_string_room_is_class`), generated code appends itself, calling only the digit writer for an integer part, and drops the old references the same way | codegen `string_append.rs`, runtime `string.rs`, lowering (`String` `reduce` inlined) | #1076 | 160,000 appended lines 1.8 s to under 10 ms; inline path 173 to 61 instructions a one-character append, `"${s}${i}"` 282 to 137; `micro_string_append` |
| **Growing a list or map in place.** `[...acc, x]`, `{ ...acc, [k]: v }`, `acc.append(x)`, `concat(acc, ys)` and `merge(acc, m)` whose first part is dropped by the same step (a `reduce` accumulator, a `var` or record field or map entry being overwritten, a tail-call argument) extend that list or map when its runtime count is exactly the references about to go, and build a new one otherwise. `[x, ...acc]` and `acc.prepend(x)` do the same and then move the new items to the front, which still moves every element but copies and retains none. A `take`, `drop` or `slice` applied to the new list before it is stored (`[x, ...h].take(50)`) does not stop this. Later parts that borrow from the old value are retained first, so reading the accumulator stays correct. Not covered: a reducer that is not inlined, an accumulator spread a second time inside a later part, and lists of records built with `concat` | codegen `spread_reuse.rs`, runtime `array.rs`/`map.rs` | | quadratic to linear: 20,000 `reduce` steps into a 5,000-key map 2,258 to 5 ms, into a list 210 to 4 ms; short lists (8 items) 51 to 9 ms; a 50-item history built at the front 58.1M to 25.1M instructions, a 100-item path built with `prepend` 183M to 16M; 32,000 `merge` steps 23,400 to 5 ms. A `merge` or map spread that must copy takes the first map's tables as they are, so no key is hashed again: merging 5 keys into 100,000, 55 to 15ns a key |
| **Cutting a list in place.** `take`, `drop` and `slice` of a list whose source is dropped by the same step (the variable or field being overwritten, a temporary) release the elements outside the range and hand the same list back, when its runtime count allows. Both ends cost the elements removed: `slice(0, n - 1)` shortens the list, and `drop(1)` advances its start past the freed slots, moving what stays back only once at least as many slots are free as elements remain, so `q = q.drop(1)` is amortised constant and a list pushed and dropped forever stays bounded. A buffer left more than three quarters empty is shrunk | codegen `spread_reuse.rs`, runtime `lin_list_range` | #1139 | a stack pop on 100,000 numbers 12 µs to 0.1 µs; `drop(1)` on 100,000 strings 1.4 ms to 26 µs |
| **A part of a list nothing else can reach is a view.** A list made where it is bound and only ever read through its own name cannot be written by any function a callback calls, so `take`, `drop` or `slice` of it read by a loop is not copied | lowering `slice_view::note_private_list` | | the transfer-pattern planner's `sorted.drop(i + 1).some(..)`: instructions 5.2G to 2.15G |
| **A spread literal is allocated at full length.** `[...legs, leg]` sums the lengths of its spread lists before allocating, so appending them never grows the list. Stamping a list's elements passes over records and scalars, which take no shape | codegen `literal_capacity`, runtime `shape.rs` | | spreading a list of 5 to 40 items plus one: instructions down 40 to 80% (numbers) and 24 to 42% (union records); under 4 items unchanged |
| **Updating a record in place.** `{ ...acc, n: acc["n"] + 1 }` writes into `acc` when `acc` is dropped by the same step (a `reduce` accumulator, a `var`, a record field or list element being overwritten) and its count at run time is exactly the references about to go, its layout is the literal's and it is a heap record that may be written. Every old value is taken before the first write and released after the last; fields given the value they already hold are not touched. Otherwise a new record is built as before. A function passed to `reduce` by name is spliced into the loop when it returns the record type it takes first and does not call itself, so its spreads are covered too. Not covered: nested and nullable records, map entries, a parameter of a function that is not inlined (a direct call, a reducer from another module) | codegen `spread_reuse.rs` | | Loop doing only the spread: 227M to 113M instructions, 0.09s to 0.04s at 20M steps. A reducer passed by name with several branches: 316M to 156M. particles, nbody, lists, records, interp and the planner unchanged |
| **Removing keys from a map in place.** `m = m.omit(ks)` removes the keys from `m` itself when `m` is dropped by the same step (as above) and nothing else holds it; otherwise it copies. The hash table has no tombstones (entries probing past the freed slot move back), and removing the first or last key moves nothing in the insertion order; a key in the middle moves the shorter side of the order list, 8 bytes a key, in maps under 2,048 entries and for the first removals in larger ones (next row). The key is found in the order list by testing 16 at a time (AVX2 where the CPU has it), and a list of one key written out, `omit([k])`, is not built. `keys(m)[i]` reads the key from the map without building the list | runtime `lin_map_omit`, codegen `spread_reuse.rs` | | An LRU evicting the oldest of 1000: 3.2s to 0.02s (Node 0.03s); one that finds the oldest by a stamp: 0.93s to 0.13s (Node 0.11s). knucleotide, hashjoin, analytics and lists unchanged |
| **Removal from a large map in constant time.** Once removals from the middle of a map of 2,048 entries or more have moved 64 entries for each one it holds, an index from table slot to list position is built (4 bytes a slot and a bit a position) and a removal leaves a hole instead of moving the list. A read past the first hole closes the holes, under a lock since threads may read a map at once, and drops the index; if few holes had been made the next one is built twice as late, so alternating a removal with a full walk comes to cost what it did. The first key is never a hole, and reading the keys below the first hole changes nothing, so `keys(m)[0]` and early-exit walks stay constant. A map that never removes a key pays nothing but a flag test on an indexed key read | runtime `map_order.rs` | | a 1M-entry LRU evicting by linked list: 35 s to 2.6 s of work (Rust 2.3 s); recency kept by reinsertion, 100,000 operations 3.2 s to 0.08 s. Worst cases: a removal and a full walk alternating on 100,000 entries 111 to 115 ms, 500 removals from 1M entries 22 to 40 ms (the index is built once) |
| **`unique` of an integer list sizes its set by what is in it.** A set of the integers alone (4 or 8 bytes a slot) instead of a map. Up to 512k elements it is sized for the list; past that it starts at 8,192 slots and grows at half full (seven tenths past a million slots), by 8 while nearly every value is new and by 2 otherwise. Doubling from 8,192 at every size made all-distinct lists of 50k to 3M up to 75% slower than the map | runtime `for_each_distinct` | | 20M `Int64` with 4.9M distinct: 801 to 307 MB peak, 0.9 s to 0.5 s (Rust `HashSet`: 297 MB); 20M all distinct 1.1 s to 0.6 s; 1,000 elements 5x faster |
| **Compression by zlib-rs at level 7**, in place of miniz_oxide at level 6: output of the same size, in other bytes than before | runtime `stream.rs` `COMPRESSION_LEVEL` | | compressing 78MB 2070 to 1550 ms; `gzip` then `gunzip` of 21MB 310 to 200 ms |
| **Short strings hashed when first scanned.** Up to 256 bytes, the first scan long enough to need the ASCII state computes and keeps it; only longer strings count their scans first | runtime `string.rs` `ascii_known` | | `indexOf`, `length` and `substring` on each line of a stream: 2.02G to 1.68G instructions, 98 to 80 ms |
| **`split` without a two-way searcher per call.** A delimiter longer than one byte is searched as `indexOf` searches; `lastIndexOf` scans a short string in place | runtime `string.rs` `each_match` | | counting 1.5M log lines 4.00G to 3.64G instructions, 200 to 167 ms |
| **Searching from a position in non-ASCII text.** `indexOf`/`lastIndexOf` with a position use the string's cursor both ways, so a search loop costs the distance it moves and not a count from the start at each step | runtime `string.rs` `cursor_index_of`, `cursor_last_index_of` | | a loop finding every match in a 2,000-character text 1.9 us to 25 ns a match (Rust 15) |
| **Results written once.** `repeat` doubles inside the result, `replace` copies the three pieces into it, `toUpper`/`toLower` of ASCII map into it; `toUpper`/`toLower` test for a letter to change 32 bytes at a time, with no exit inside a block; `lastIndexOf` in a short text looks for the needle's first byte before comparing | runtime `string.rs` | | `repeat` of 10 KB 540 to 240 ns (Rust 243), `replace` 200 to 97 ns (Rust 110), `toUpper` 535 to 400 ns (Rust 310), `lastIndexOf` in 15 characters 24 to 10 ns (Rust 10); block test: `toLower` of 10 KB already in lower case 2.2 us to 0.17 |
| **A `substringBytes` map key is checked only when its lookup misses.** A map's keys are UTF-8, so a non-empty slice that is found has both ends between characters; the boundary test runs on a miss and for an empty slice. A write with no read first tests before the value is worked out | codegen `read_at_once`, `check_slice_unless_found`, runtime `lin_map_upsert_slot_bytes` | | knucleotide: a test on every key cost 4.6% more instructions, on the miss path 0.1% |
| **A number's text is trimmed only when an end can be whitespace**, and parsed once | runtime `number.rs` `parse_trimmed` | | `tryParse*` of bad input 8-11 to 5-6 ns (Rust 1.3-3.6) |
| **Spreading a record builds the record.** `{ ...p, "x": v }` over records writes each field of the result directly, reading a spread's fields where the spread is written; only a spread whose fields are known at run time (a map, `AnyVal`, an open parameter) still merges through a map | lowering `spread_as_fields` | | 1M updates of a 5-field record 450 to 10 ms; of a 24-field record 710 to 10 ms; 3M list elements 1.13 to 0.02 s |
| **A literal bound for a sum type is built as the node.** The literal that a `return` hands back, that ends a block, `if` or `match` arm, or that sits in a list, a map value or a variant's field is written straight into the node; a spread of a known variant or record reads its fields into the node. Elsewhere it was built as a map and converted. Not covered: unions held as maps, and a spread whose fields are known only at run time | lowering `try_lower_node_literal`, `spread_as_fields` | | 3M Result-like calls 525 to 2 ms; a recursive-descent parser 389 to 45 ms; a 5M-event reducer 866 to 117 ms; 5M account transitions 451 to 138 ms |
| **Replacing a node in a list.** A writable list of nodes with no record layout to check swaps the pointer and releases the old node, without the general store path | runtime `lin_array_set_sumnode_owned` | | 5M account transitions 1.84G to 1.53G instructions, 136 to 122 ms |
| **Padding in one allocation.** `padStart`/`padEnd` call one runtime function instead of building the fill with `repeat` and `substring` and interpolating it | runtime `string.rs`, `std/string` | | a padded short string 45 to 18 ns; `micro_string_pad` |
| **Integers formatted in place**, two digits at a time, into the new string. `std/string` `toString` of a number, boolean or string compiles like `"${n}"`, also as a callback, so nothing is boxed (`xs.map(toString).join(",")` over a million integers 29 to 15 ms) | runtime `string.rs` | | |
| **Interpolation written in place.** For up to 32 parts that are literals, strings, integers or booleans, generated code adds up the lengths, calls `lin_string_alloc_parts` once and copies or formats each part into it: no kind table, slot array or second pass, and only the digit length and writer are calls for an integer. A float part or a longer interpolation goes through `lin_string_build_parts` / `lin_string_build_n` | codegen `string_append.rs` `compile_direct_build`, runtime `string.rs` | | instructions: 1 to 16 dynamic parts, integers 30-43% fewer, strings 21-38%; `bank` -19%, `ratelimit` -14%, `csvparse` -15% (859 to 744 ms), `hashjoin` -8% (1451 to 1334 ms), `string_build` -15% (481 to 403 ms), `template` -1%; the other 15 benchmarks unchanged. `.text` over 300 programs -0.07% (largest growth 3 KB) |

### 2.7 Maps

| Technique | Where | Introduced | Effect |
|---|---|---|---|
| **SwissTable `LinMap`** with control-byte probes, hash-filtered key compares, `INITIAL_CAP` 8 | runtime `map.rs` | `5a7632a0`, `819a7e1b` | ~17% on hot small maps |
| **Integer keys** stored raw; dense array representation for unsigned keys; folded-multiply int hash; int get without thread-local access | runtime | `cf213742`, #745 | |
| **Fast paths**: inline first-probe get for string keys with an inline literal/pointer-equal key check, inline capacity check with a cold grow path, scalar set fast path, string values taking the set fast path | codegen, runtime | `6a056526`, `ce7e5169`, #617, #745, #867 | |
| **Map-key fusion.** A substring used only as a map key is looked up from the source bytes | `lin-ir/src/substr_map_fuse.rs` | `76bb5cff` | knucleotide 216 → 159 ms |
| **Get-then-set fusion.** `m[k] = f(m[k])` is one upsert probe for string and integer keys, on a map that is a module global, a parameter, a local or a capture. The window between the read and the write may hold no call, no write to anything that might be a map and no read of any map; where it can fault, no slot is taken inside a fault boundary | `lin-ir/src/getset_map_fuse.rs` | `cb878d6d`, #755, #787 | knucleotide 159 → 115 ms; knucleotide with its loop in a function 1.06 s → 0.67 s |
| **A lookup reused.** `m[k] = m[k] ?? []` then `m[k].push(x)`, `val xs = m[k] ?? []` then `m[k] = xs`, and `if m[k] == null then m[k] = []` then `m[k].push(x)` look the key up once when it is present: a later read of the entry is a copy of the earlier one, a write of the value the entry already holds is skipped, and where one path wrote the entry the read is made on that path only. For maps of lists, maps and strings. Anything that may change the map ends it: a store into a map that may be the same one, a call not proven to leave maps alone. A value of record type is left alone, as reading it may copy it. `LIN_NO_MAP_REUSE=1` turns it off | `lin-ir/src/map_reuse.rs`, runtime `lin_map_plain` | | 20M appends into 1M lists: instructions for the loop down 39% (2M appends into 100k lists, 875M to 532M) |
| **String probes 16 slots at a time.** After 4 slots, a String-keyed probe compares 16 control bytes at once (SSE2) for the key's byte or an empty slot: the same linear probe, so placement, layout, order and memory are unchanged. Keys of 1 to 3 bytes are compared without a `memcmp` call, and `==` on strings of up to 16 bytes likewise. Integer keys and other targets than x86-64 are unchanged | runtime `map.rs` `probe_ctrl`, `next_candidate`, `bytes_eq` | | TF-IDF -15% time (210 to 180 ms), `lin_map_get_into` -27% instructions; `orders` -7 to -9%, `topo` -8%, `ladder` -5%. Building a map key by key -15% instructions, a miss in 100,000 keys 180 to 134 instructions |
| **Key kinds.** An empty map commits to the kind of its first key; a key of another kind on a non-empty map faults. An integer-keyed spread into a String-keyed map stringifies its keys; the reverse faults | runtime `map.rs` | | |

### 2.8 Records and sums: operations

| Technique | Where | Introduced | Effect |
|---|---|---|---|
| **A `Boolean[]` loop holds the list header.** An element write of a byte list is a flat store, whose faults do not return; the store into a tagged slot and the runtime call that stands in for it (`lin_flag_slot_set`, which writes no list header and checks that) carry the slot tag. Without the tag on the call the 1M sieve runs 1.99G instructions against 1.63G and subset sum 1.65G against 1.43G. LLVM then loads the data pointer, length and element tag once before a loop that only reads and writes flags | codegen `bool_array_set`, `bool_array_get` | | subset sum 1.70G to 1.43G instructions, BFS 97 to 72 ms. Left against `UInt8[]`: the form test per access, which `-O2` does not move out of the loop (subset sum 40 against 26 ms). Computing the address from the tag without a branch was measured and dropped: gathers where the byte loop vectorises |
| **No reference held across a write into the list just read.** `r["list"].push(x)` and `m[i][j] = v` borrow the list from the record or outer list. The borrow takes no reference where the write stores into that list and nothing else: a store instruction, or a call of a function that only stores into its arguments. A store into anything else as well (the outer list, a second view), a boxed union view, or anything that may run user code still takes one. The exact verifier works the rule out separately | `rc_insert` (`written_container`), `rc_elide::Writes::stored_containers`, `rc_exact::Stores` | | class counter: 17% of its instructions were the release |
| **Constant-offset field reads** everywhere a record is statically typed, including `TAG_RECORD` projections and nested reads | codegen | `57dacb04`, `79c5e0c5`, `fbcb35c9`, `151aef51` | RAPTOR PREP −42% (`151aef51`) |
| **By-name field access** on records and sum nodes through descriptors, for dynamic consumers, without materialising | runtime `sealed.rs`, `sumnode.rs` | `f1a05e8a`, `2de32d2c` | |
| **Typed structural equality.** One generated compare per record layout and sum type (scalars first, recursion bounded), same-layout packed records compared in place in `lin_tagged_eq`, union-vs-literal as a tag test plus inline compare. Open or width-subtyped operands, differently ordered layouts with heap fields and records with uncovered slots (a `Named` self-reference, a pure integer-literal field) take the materialising runtime path | codegen | #675, #818 | `micro_record_eq` −85% Ir |
| **Static `is`.** Tests decided by the static type emit no runtime probe, deciding by exact type membership, never assignability (`(x: Int32) is Int64` is false); `is T` on `R \| Null` is a pointer test only when `T` is `R` or `Null`; redundant `is`/null checks are elided; scalar-scrutinee literal matches compare natively; pattern literal constraints compare inline | codegen `match.rs`, lowering | #911, `2be0b77c`, `f12e4a56`, `6420c5ed`, #679 | |
| **A record test the static type answers.** `is R` and `has R` on a value held as the record type `R` (as an `if`, a `match` arm or an expression) do no work at run time where `R`'s fields are numbers, `Boolean`, `String`, `Null` or records of those; `has` needs only the fields' presence. Literal, list and map fields can hold more than the type says (#1290, #1310) and are still walked, as is a value held boxed | `lin-ir` `record_test_is_known` | | `x is R` 190 ns to none, `x has R` 22 ns to none |
| **Fused `is Error`.** A discriminant object test is one inline tag test plus one compare per discriminant; narrow-then-rebox of a union member cancels | codegen, `lin-ir/src/union_roundtrip.rs` | #821 | optres −56% Ir |
| **Checked `AnyVal` unboxing kept cheap.** The primary tag is tested inline (Float32 too); a match arm whose `is` test already proved the kind skips the check; `lin_anyval_expect` is marked as not clobbering memory | codegen | `048cac4e`, `9e5a5ad3`, `63cdce05` | |
| **Whole-value check of an `AnyVal` conversion.** Converting to a list, tuple or sum type walks the value once per conversion; a list already packed at the wanted type is proved by its tag or record descriptor and skipped. Cost: `readJson` of 100,000 records into `R[]` 0.85 → 7.9 ms (about 70 ns a record); an `AnyVal` `String[]` of 1,000 passed to a typed parameter 100,000 times 0 → 335 ms (3.4 µs a call, O(1) → O(n)); the same with an `Int32[]` from `readJson` 590 → 690 ms | runtime `decode.rs` `lin_anyval_check` | #1133 | a soundness cost: convert once, outside loops |
| **Runtime-built records** are packed straight from field values, in the caller's layout (§ Runtime-built records) | runtime | `059f1157`, #530 | |

### 2.9 Code generation and linking

| Technique | Where | Introduced | Effect |
|---|---|---|---|
| **Internal linkage** for user functions; `nounwind` unless the program spawns threads | codegen | `0370efdb`, `d7b63895` | |
| **Internal linkage for everything a program's module defines** but `main`: the boxed-ABI wrappers, partial applications, drop functions, thunks and forward-declared functions. An external wrapper kept a second reference to its function, so one called from a single place was not inlined. Done before the pipeline; `LIN_CODEGEN_PARTS` re-exports local symbols between parts afterwards, and the runtime refers to none | codegen `internalise_functions` | | a grid simulation 0.69 -> 0.36 s (Rust 0.38); instructions: `ratelookup` -24%, `ratelimit` -3%; code size and build time level; the other benchmarks level |
| **One call a release in unwind cleanup blocks.** A cleanup block calls the runtime, or a `noinline` `cold` function holding the inline sequence, so only the code a fault runs changes; release order is as before | codegen `rc.rs` `call_pad_release` | | `transfer-patterns`: IR handed to LLVM −6% (98,958 to 92,595), object code −3.5%, build 5.58 to 5.12 s |
| **Memory-effect attributes** on runtime declarations; module-local inlinable bodies for `lin_get_tag`/`lin_unbox_*` | codegen `runtime.rs` | `4f81326f`, #363 | |
| **`alwaysinline` small leaf user functions** (never on recursion cycles) and box/dispatch shims; mid-body allocas hoisted to the entry block | codegen | `cb68de94`, `fc9eba70` | |
| **Immutable top-level `val` globals** are interned constants GlobalOpt can fold | codegen | `b0977c6d` | |
| **Math intrinsics.** `sqrt`/`abs`/`floor`/`ceil` lower to LLVM intrinsics | codegen | `ffe4991e` | nbody −5% |
| **Stable layout.** Functions and non-fallthrough blocks are aligned to 64 bytes (`LIN_LAYOUT_FLAGS`), so timings do not depend on where the linker places code | codegen | #322, #365 | |
| **The runtime is one codegen unit** (release profile of `lin-runtime` and `lin-runtime-shared`). With 16, what is inlined into what follows where the split falls, so an unrelated change to the runtime could cost a program 2 to 10% of its instructions | `Cargo.toml`, `#[inline]` hints in `lin-runtime` | | `micro_float32_anyval` −12% instructions, three more −2 to −3%. A release rebuild after a runtime change takes about 20 s longer |
| **SLP capped at 128 bits** (`-slp-max-reg-size`, applied before the optimisation pipeline). Wider straight-line stores lose more to lane shuffles and store forwarding than they gain; loop vectorisation keeps the full width, and LLVM does not apply the limit to every SLP tree. `LIN_SLP_MAX_BITS=<n>` changes the cap, `0` removes it | codegen | | nbody 834 → 679 ms |
| **Dead-code stripping** at link (`--gc-sections` / `-dead_strip`); the bundled musl runtime archive is shrunk | `lin-compile` | `3c392575`, #72 | test-suite link 109 s → 22 s |
| **Profile-guided optimisation**, opt-in (`LIN_PGO_GEN=1`, `LIN_PGO_USE=<profdata>`) | `lin-codegen` | `16a94cf6` | |
| **Bundled linker on one thread** (`--threads=1`): the same bytes; a thread per core added CPU time and no speed to a link this small | `lin-compile` `toolchain.rs` | | links of 1 to 614 KB of objects, 128 cores: CPU 95-130 to 35-57 ms, wall within 2 ms |
| **Import cycles cached.** A cycle is one `.lin-cache` entry, keyed by every member and everything they import | `lin-check` `scc_cache_key` | | warm `lin check` of two journey planners 151 to 77 and 221 to 193 ms |
| **`lin` allocates from mimalloc**, LLVM included: `malloc` and its family are defined in the `lin` executable, so the runtime library of built programs is untouched. No transparent huge pages: with them small builds were slower than glibc and peak memory doubled. The option is set from `.preinit_array`, and `main` clears the flag it sets on the process, which children would inherit | `lin` `alloc.rs` | | builds: `hello` 0%, `ledger` and `tablereport` -4%, two journey planners -3 to -9%; their warm checks -21 to -26%; peak memory of `lin` +15 to 18 MB on the planners (+11 to 13%) |

### 2.10 Runtime, stdlib and tooling

| Technique | Where | Introduced | Effect |
|---|---|---|---|
| **CSV loading.** Unquoted bytes bulk-copied, field buffers pooled, intern table borrowed once per row, string maps committed up front, unused columns skipped, header keys interned | runtime, `std/csv` | `4c277336`, `840284d7`, `c3137b30`, #867, `0acff3a0`, `5bcafebd` | |
| **CSV records parsed in place.** `rows`/`recordRows` find fields as spans of the read buffer, eight bytes at a time, and copy no field bytes; only a `""` escape or text after a closing quote moves bytes. Columns a projection skips are never copied | runtime `stream.rs` `CsvAssembler` | | RAPTOR LOAD from plain files −24% instructions; `micro_csv_records` |
| **Short fields shared, rows sized.** An empty or one-ASCII-character field of `rows` or `split` is a shared immortal string, and `rows` writes each list at its exact size in place of a push per field | runtime `string.rs` `text_string`, `stream.rs` `record_to_string_array` | | 10 short columns: 3886 to 3137 instructions a row, 2 million rows 420 to 350 ms |
| **Row map filled again.** When the consumer of `recordRows` kept no ref to the last row (and did not add to it), the next row's values are written into the same map: no allocation, release or probing, and a column equal to the previous row's skips interning | runtime `stream.rs` `row_map` | | RAPTOR LOAD from plain files a further −22% instructions; wall time for both rows together, median of 9: from the archive 1,105 → 711 ms, from plain files 1,035 → 594 ms; `test_csv_row_maps_are_reused_when_dropped` |
| **CSV fields found a block at a time.** `rows`/`recordRows` find delimiter, quote, CR and LF sixteen bytes at a time (SSE2, NEON) and end a CRLF line without leaving the block loop, which gave half of the gain; `lines` already searched with `memchr2` | runtime `stream.rs` `csv_block`, `scan_plain` | | `recordRows` over 10 short columns: 3850 to 3531 instructions a row |
| **Short CSV fields as one word.** A `recordRows` field of up to eight bytes is compared with the previous row's and looked up in the intern table as a word and a length, with no byte-by-byte hashing or `memcmp` | runtime `string.rs` `CsvInternTable` | | `recordRows` over 10 short columns: 3531 to 2837 instructions a row |
| **Unique CSV columns are not interned.** A `recordRows` column whose values are new on more than 7 of 8 sampled rows, for 8 windows of 4096 rows in a row, makes ordinary counted strings from then on, so the intern table no longer grows with the file; a thread's table also stops at 1,048,576 strings | runtime `stream.rs` `ColumnSharing` | | 2M rows with one unique column, rows dropped: peak 243 MB to 21 MB, 2866 to 2809 instructions a row |
| **A borrowed element of a tagged list is read in place.** A read that takes no reference (`at`, `compact`, a combinator over strings) loads the slot where the list is tagged and the position is in it, and calls the runtime otherwise | codegen `borrow_tagged_inline` | | The table of § The standard library |
| **Algorithmic stdlib fixes.** csv scanners O(N²) → O(N), `buildQuery` via `join`, `chunk` via `slice`, `sliding` O(w), `unique` single probe, `append`/`prepend`/`groupBy` as runtime intrinsics | stdlib | `90406c8c`, `5961181b`, `baa5fc2a`, `673951df`, `d8e50b0e`, `3ee9c9f6` | csv ~60x on large input |
| **`groupBy` per-row work.** The map is a `val` (not a captured cell read and retained per row) and the callback's `match` is a statement (no boxed, discarded result) | stdlib | | about 40 ms of 750 on analytics |
| **Typed `unique` over record arrays.** Record elements are deduplicated with a structural hash of their fields plus the typed same-layout equality (no per-element key string or box); records with array/map/tagged fields keep the dynamic key path | runtime `array.rs`/`sealed.rs` | #596 | `micro_unique_records` 100k records x10: 1960 ms to 19 ms (~100x) |
| **Typed decode in one pass.** `T.fromJson(readJson(path))`, when the parsed tree has no other use, parses the file straight into `T`'s records, lists and string-keyed maps, builds a sum type's object straight into the map its variant is made from, and reads a `T | U` as whichever member alone can hold an object or a list. Other unions, integer-keyed maps, tuples and `AnyVal` parts are parsed as trees and decoded as before; anything that is not a success (malformed text, a mismatch, a repeated field) reruns the two-step form, which alone produces errors. `LIN_NO_JSON_SOURCE_FUSE=1` disables it | `lin-ir/src/json_source_fuse.rs`, runtime `json_typed.rs` | #1139 | 200,000 six-field records, 15 MB: 270 ms to 52 ms. 1,000 sum values: 675 to 305 µs; 1,000 records holding a map: 970 to 455 µs |
| **JSON scalars, record shapes and writing.** A typed decode takes a scalar of its field's exact kind and range as it is and writes a number list straight into its flat buffer. A parsed object whose names and types match one of the 16 shapes its thread last built is allocated from that shape, without the descriptor lock or a layout pass. `writeJson` writes its own text, byte for byte what `serde_json` wrote, and reads a number list where it lies | runtime `json_typed.rs`, `json.rs`, `json_serialize.rs` | | § JSON against Go and Node: untyped read of 100k records 71 to 40 ms |
| **Faster `fromJson`.** Map values validated by a slot-table pass, union probes without path clones, object fields read by byte key | runtime `decode.rs` | #217, `a0dae76f`, `9c7a72a4` | `micro_fromjson_map` −41% |
| **Threads.** Scalar worker replies and cached-box messages cross threads without a copy | runtime | #449 | |
| **An idle pool thread watches the queue before it parks**, one thread at a time, for 5 µs, and a push wakes nobody while it does (a worker's mailbox already watches the same way) | runtime `async_rt.rs` `PoolQueue` | | 200k tiny tasks, unpinned: 8 and 16 threads about 15 to 20% faster with about half the context switches; 1 and 4 threads within noise. Pinned to 8 cores 0 to 9% faster at 8 and 16 threads. Long tasks and more threads than cores: no change. An idle pool uses no CPU |
| **`parallel` copies captures on the task's thread.** Where every task's captures are scalars, strings, lists of numbers or lists of records without heap fields, each thread copies its own: the spawning thread runs no Lin code until all are joined, so nothing writes what is read. The copies overlap, and the thread frees what it allocated. A record without heap fields is copied as one block, neither zeroed nor walked. Otherwise every copy is made by the spawning thread as before | runtime `async_rt.rs` `lin_parallel`, `transfer.rs` `copy_only_reads` | | parallel map over 1M records sliced into the tasks, 5 rounds, pinned: one thread 272 to 203 ms, eight 218-238 to 195-205 ms; the same returning a number: 221 to 151 ms and 143 to 114-120 ms |
| **`std/datetime`** day-of-year from a month table | runtime | `9c93a602` | |
| **Stream buffers taken by cursor.** `lines`, `chunks` and the archive readers advance a start index and drop the consumed bytes only before the next chunk is appended; draining the front per item moved the rest of a 64 KiB chunk for every line | runtime `stream.rs` `ByteQueue` | | streaming a 1M-line file: 360 to 71 ns a line |
| **CSV records written in one call.** `std/csv` `stringifyRecords` hands the records to the runtime, which collects the header and writes each value from its map, in place of a `String[]` per record | `lin-runtime/src/csv.rs` `lin_csv_write_records` | | four columns a record: 122 to 77 ns (10 records), 95 to 54 (1,000), 143 to 90 (100,000, peak 74 to 62 MB); Rust `csv` 36 to 48 |
| **Compiled templates kept.** `renderWith` keeps the last 16 templates each thread compiled (sources up to 64 KB) | runtime `template.rs` | | 400,000 renders of a four-line template 741 to 390 ms |
| **Template context built directly** from the Lin value, not through a JSON value | runtime `template.rs` | | 400,000 renders 390 to 350 ms |
| **Stream file sinks buffered where no one can tell.** `writeLines`/`writeStream` write a line and its newline in one call; a chain with no Lin callback, reading only regular files and lists, into a regular file, is written in 64 KiB blocks of whole lines, flushed at the end, before an error and at exit | runtime `stream.rs` `drive_sink` | | copying 1M lines: 573 to 53 ms, 2,000,001 to 563 writes (Rust with `BufWriter` 54 ms, 4,493) |
| **File content written without a copy.** `writeFile`/`appendFile` borrow the string and skip the UTF-8 check for one known to be ASCII | runtime `fs.rs` `borrow_content` | | 40 MB written 20 times: 405M to 98M instructions |
| **Dates without temporaries.** `std/time` `toIso`/`format`/`parse`/`fromIso` write digits straight into the result and split by iterator | runtime `time.rs` | | toIso 172 to 57 ns, format 188 to 72, fromIso 91 to 48, parse 100 to 53 |
| **Canonical `parseIso`.** `YYYY-MM-DDTHH:MM:SS[.mmm][Z]` is read by byte position; other text takes the splitting parser | stdlib `datetime.lin` | | 255 to 150 ns; the rest is the record in `DateTime \| Error` being built as a map |
| **Parallel object emission.** The optimised module is emitted as up to 6 objects on as many threads (COMPILER.md § Parallel object emission). Code and run times are unchanged; the compiler's peak memory rises from about 150 to 220-380 MB | `codegen/split_emit.rs` | | build of the planner ports -24 to -29% (4.8 to 3.5 s, 2.9 to 2.2 s), generated programs -21 to -29% |
| **Tooling.** `lin test` compiles test files in parallel; the language server keeps checked imports and analyses cached across edits; the checker skips speculative re-checks of context-independent map spreads | `lin`, `lin-lsp`, `lin-check` | `2731d407`, `7c4a3923`, `1cf43bbc`, #54 | |
| **`std/math` as machine operations.** `min`, `max`, `round` and `trunc` are LLVM operations like `floor` and `sqrt`, with the runtime's answers for NaN, signed zeros and halves; loops over them vectorise. `toFixed` scales the binary value exactly in integers (up to 20 places, below 2^64). | `codegen/math.rs`, `lin-runtime/src/math.rs` | 2026-12 | `toFixed` 110-140 to 14-16 ns; `round` 2 to 0.6 ns an element |
| **`clamp`, `sign`, `isNaN`, `isFinite` in line**, as compares and selects; `clamp` calls the runtime only to raise its error | `codegen/math.rs` | | 2.9-3.5 to 1.1-1.7 ns an element, as Rust |

#### Which CSV columns are interned

2,000,000 rows of ten short columns, one of them unique (or repeating), before and after a column
that almost always brings a new value stops being interned:

| data | rows | instructions/row | peak MB |
|---|---|---:|---:|
| one unique column | dropped | 2866 to 2809 | 243 to 21 |
| one unique column | all kept | not measured | 1095 to 996 |
| only repeating columns | dropped | 2572 to 2580 | 19 to 19 |
| only repeating columns | all kept | not measured | 934 to 934 |
| repeats for 10,000 rows, then unique | dropped | 2864 to 2808 | 243 to 21 |
| repeats for 10,000 rows, then unique | all kept | not measured | 1096 to 998 |

With the unique column the median wall time of dropping the rows went from 0.55 s to 0.22 s.
A column whose values only come back after more than about 32,000 rows also stops being interned,
so rows kept from it each hold their own copy.

### 2.11 Whole-program facts

#### Immutability inference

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
  layout mutable (`LIN_IMMUT_REPORT=1` names it). Behaviour never depends on it. A future per-module object cache
  must include the verdicts of the layouts each module mentions in its key.

**Consumers.** Borrowed reads of immutable pinned records need no reference across calls; redundant-read
elimination keeps them across calls; Copy records (§ Copy records). On its own the analysis measured no change:
hot field reads were already constant-offset loads. Marking loads `!invariant.load` was tried and removed:
no gain, and unsound once a callee is inlined into a loop that rebuilds the record in a reused stack slot.

**Open.** Making mutation opt-in on the type (`mut`) is undecided, and must be decided before a layout's
*representation* depends on the fact (see the inline-array result in §3).

#### Copy records

**Context.** A small all-scalar record (an instruction, a point, a `{ found, index }` result) was always a
counted heap object. With § Immutability inference, value and reference semantics cannot be told apart for immutable layouts.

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
  all read before any is written. Where a record cannot be held by value, the escape pass reuses one stack slot
  across tail-call iterations only in one shape: one parameter in the class, the literal built last in its block and
  passed straight to that parameter's slot. Any other record carried round a tail call is built on the heap.

**Effect.** `bytecode` −15% wall (no count per fetched instruction); a two-field record returned through a
recursive function 5.6x with no allocation; other workloads generate identical IR. `LIN_COPY_REPORT=1`
names the use that keeps a value a reference.

#### Literal-union erasure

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
- An integer-literal type, or a union of them, with a member outside `Int32` is always held as `Int64`
  (`Type::int_lit_storage` decides the width), even under `LIN_NO_LIT_ERASE=1`, since the boxed form has no
  32-bit-wide slot to keep it. In a mixed union (`1 | 5000000000 | Null`) every integer-literal member becomes
  `Int64`. A bare narrow literal type becomes `Int32` so it widens into such a slot like any other `Int32`.
- Positions that validate at run time keep the declared type: the `fromJson` target and its definitions,
  and `is`/`has` pattern types.
- `Map` key types are not erased (a closed non-negative integer-literal key selects the dense layout).
- A read through a union-typed receiver (a sum discriminant, a field present in every variant) keeps its
  union type and is converted by an explicit `Coerce`.
- `LIN_NO_LIT_ERASE=1` restores the boxed form; `crates/lin/tests/integration_topics/literal_unions.rs` requires both builds
  to print the same output.

**Effect.** It removes the cost of writing the idiomatic type rather than beating the carrier: RAPTOR's
phases are unchanged within noise, and an interp variant typing `Token.kind` as a string-literal union
drops from 1404M to 933M Ir, the same as `String`. 82 of 83 benchmark programs emit identical IR.

**Not done.** A small-integer index for string-literal unions (integer compare, no string at all) needs a
new carrier type and table-driven printing, JSON and equality in the runtime (#933).

#### Other whole-program facts

- **Return aliasing** (`lin-ir/src/box_shell.rs`): whether any function of the program may return an alias of its
  union parameter, computed over all modules before any is finished; when none can, an indirect call's union result
  is known fresh and guarded shell frees disappear (a record round trip of a union parameter is not an alias, #467).
- **Heap-mutator facts** (`box_shell::heap_mutator_facts`): which functions may write the heap, so a call to one that
  cannot needs no pinned views. Sound because a Lin call never consumes its arguments and closures run only through
  indirect calls or intrinsics.
- **Callers visible** (`PassSet::callers_visible`): in the entry module every call is visible, so argument facts
  (non-negative indexes for bounds elision) can be derived from call sites.
- **Array form** (§2.5) and **destination passing** (§2.2) are proved over the module from what it shows.

### 2.12 Soundness machinery

Optimisations over representation and ownership are only as good as the checks that keep them sound. These make a
wrong conversion or count a reported error instead of a use-after-free.

#### Declared representations

The repr pass exposes each temp's declared (producer) representation and its carry class; `declared_violations`
asserts in every debug build that the join never changes what a producer declared. `LinFunction::user_params()` is
the one mapping of tail-call arguments to parameters (skipping a closure's environment). Mixed-width scalar carries
get an explicit numeric `Coerce`, so no class mixes scalar representations. Representations are not declared when a
temp is allocated, because later passes rewrite instructions and allocate temps, and there is no IR instruction per
conversion kind: it would add a variant every pass must understand without removing a decision.

#### Conversion table

Every representation-changing crossing between two static types is a named row in `lin-ir/src/lower/conv.rs`
(`NumCast`, `IntResize`, `Box`, `Unbox`, `SealedRecordBox`, `SumReproject`, `NullableRecordProject`,
`NestedArrayReproject`, …) returned by `conv::convert(from, to)`, and each row states the ownership of its result
(`Value`, `Fresh`, `Borrowed`). Conversions that depend on the source temp's representation are an ordered list of
named executors. The table is the ownership authority for conversion results; a
boxed branch merging into a sum takes the `SumReproject` row. `LIN_CONV_DRIFT=1` checks that
codegen performs no conversion the table does not name.

#### Exact ownership verifier

`lin_ir::rc_exact` models, per alias class, how many references a function holds along every path, as a second
implementation beside the insertion pass. It is not fully independent: both read the same write/heap facts, the
intrinsic convention table and `intrinsic_arg_runs_code`, so a wrong effect fact misleads both. Producers state what they give, consuming uses take one, `Retain`/`Release` adjust the count;
it reports unowned consumes and releases, leaks, use-after-release and path-dependent counts. Checking every return
against the held count verifies the calling convention on both sides of every call without a whole-program pass.
`LIN_VERIFY_RC=exact` fails the build; CI runs it over the stdlib, examples, integration suite and RAPTOR tests;
triaged open findings are in `rc_exact::KNOWN_FINDINGS`. The boundary fuzzer's leak oracle measures growth between
1 and 4 repetitions, so one-time initialisation is not reported.

#### Slot classifier

`Codegen::field_slot` (`Scalar`, `Ptr(Str|Array|Map|Sealed|SumNode)`, `Tagged`) is the only classification of a
record field's slot; `sealed::for_each_slot` and `sumnode::for_each_variant_slot` are the only descriptor decoders in
the runtime; `Codegen::store_field_slot` is the only slot store (it retains the new value before
releasing the old) and `Codegen::load_projected_field` the only projection read. A new slot class is
a new enum variant, and every exhaustive match fails to compile until it is handled. Nullable pointer slots
(`String | Null`, `T[] | Null`) and raw pointer array elements were examined and are not a standalone win: outside a
record such a value is a `TaggedVal*`, and a pointer slot has no box to lend, so every read would allocate one. They
pay only together with a raw-nullable-pointer ABI for locals, parameters and returns.

---

---

A store through `AnyVal` that converts whole floats into a recursive type records each shared part it copies, and the walk's own hold on a list element makes every element count as shared: such a store takes 30-60% more instructions than before that (#1311, about 3-4k more an element). Stores that convert nothing are unaffected.

## 3. Measured-negative results

Tried, measured, and not adopted. Re-open one only with new evidence.

| Approach | Result | Why |
|---|---|---|
| Other mimalloc page settings for memory freed on another thread (`page_full_retain` -1, 0, 8; `page_max_candidates` 16; `visit_abandoned`; `page_cross_thread_max_reclaim` 0, 4, 64, -1 with reclaim on free) | Only reclaim on free gains. Never abandoning a page (`page_full_retain=-1`) matches it on one program and takes 2 to 4 times the memory; a reclaim limit under 16 loses part of the gain, over 16 adds nothing | The cost is the atomic path of a free into an abandoned page. |
| Watching the pool queue for 20, 50 or 100 µs before parking, or with two watchers | Nothing beyond 5 µs and one watcher outside the noise | |
| A pool thread taking its share of a long queue at once (up to 16 tasks) | Pinned to 8 cores a third faster; unpinned at 8 and 16 threads up to 50% slower; not merged | A task taken this way cannot be run by an idle thread while the one before it runs or waits, which would need work stealing. |
| A lower load limit for maps (3/4, 2/3, 5/8 against 7/8; tables of 8 slots kept at 7/8), since the probe is linear | Real programs within 1% except sets (-4% to -13% instructions) and `micro_map_entries` (-4% to -7%); read-modify-write +2% to +5%, small maps +4% to +6%, hashjoin and knucleotide +1% to +3%. Sizes 1000-2100: build -15%, missed lookups -19% to -40%, hits -10% to +11%. Peak memory up about 45% at the sizes that land in a table twice as big (a map of 100 entries 43 to 64 MB over 10,000 maps, four maps of 100k entries 33 to 47 MB) | The memory. Long probes are now tested 16 control bytes at a time (§2.7). |
| Spinning before taking the lock of a shared value, a plain `Mutex` in its place, or both (8 threads on one shared counter) | Nothing gained 20% consistently: spinning was 30% better at 16 threads and twice as slow at 4 | Which is best turns on the thread count. |
| Keyed sort of records below 512 elements (4096 with a float key) | Kept on the comparator merge: two keys at 16 elements 1.4x slower keyed, at 64 1.1 to 1.3x, float and `Int32` at 512 1.5x, at 2048 1.1x | The key lists and the packing cost more than the calls they save. |
| Growing the set of `unique` over a record list from a small size, as for integers | Not built | Its table is 4 bytes a slot and the rest of its memory is touched only as records are kept; 5M distinct records went from 471 to 601 ms. |
| A number per map entry, written at insert, to binary-search the insertion order for a removed key | Not built | No spare bits (a slot's key is a full pointer that compiled code compares, the control byte is in use), so it costs bytes per entry; and the order list is still moved over the gap, which is linear. Testing 16 keys at a time costs no bytes. The index of large maps that remove keys is kept beside the map and costs other maps nothing. |
| Splicing a stdlib function into the call so that a literal callback's captured `var` stays in a register | Not built | Every literal callback given to a stdlib list function is already inlined or called directly (no closure, no indirect call). Left: `takeWhile`, `dropWhile`, `partition`, `minBy`, `maxBy`, `scan`, `dedupBy`, `countBy`, `groupBy`, `sortBy`, `lowerBound` and `binarySearch` call a specialisation, so a `var` the callback writes is one heap cell per call and a load and store per element. Too narrow for another pass. |
| Packing a recursive union with a literal-union field as a sum node in a program that never writes a field its variants hold (the whole program's typed writes decide) | A rule interpreter 3,677M to 667M instructions, 161 to 42 ms; an AST evaluator 7,724M to 383M, 333 to 18 ms. **Unsound**, so not merged | A variant held boxed can be written through a map view: `val a: AnyVal = t`, then `a is { String: AnyVal }` and `m["a"] = v`. The write changed the value and now faulted, and no static type says the map is a variant; counting every computed-key map write instead turns the gain off for any program using `std/object`. A representation that never copies a variant needs no such rule. Branch `perf/literal-union-sum-nodes`, whose `scripts/union-write-routes.py` holds the routes a replacement must pass |
| A cheaper retain over a run of list elements when appending (one copy, then a signed test and increment per element; or an unconditional increment) | Not built: the loop alone 1.3-1.9x, a whole append about 1.1-1.2x, and slower at 4 elements | The retain is a third of an append's instructions, beside the release at drop and the copy on growth. The immortal test is free; the cost is loading and storing each object's count. |
| Inlining calls in nested loops past the usual limit (LLVM's locally hot call site threshold, at 300 and 525) | `particles` 565 to 740 ms (+31%) although it executes 17% fewer instructions; T-REX on a large feed 3–4% slower at 525 | Judge an inlining rule by the time of a default build: instruction counts, and a build without AVX-512, pointed the other way. |
| Tracing GC instead of RC | No speedup: making the whole allocator and RC no-ops (`LIN_NO_RC` ceiling) left RAPTOR unchanged | No workload is allocation-bound; the cost is work per operation. |
| Flow-sensitive packed-vs-boxed representation | Typed RAPTOR 1.8–3.5x slower; each fix created another boundary bug | Boundary materialisation, not field reads, was the cost. Replaced by type-determined representation (§ Representation is determined by the type). |
| Value semantics for all records | Premise falsified: records are observably mutable references | Value semantics would be a breaking change; Copy records (§ Copy records) get the benefit only where it is unobservable. |
| Inline caches / hidden classes for `AnyVal` field access | 99.6% hit rate, net −3% to +4% | Offset resolution was the cheap part; key handling, unbox and dispatch remained. Type the data instead. |
| Bitcode runtime + `alwaysinline` | < 2% | Box/unbox pairs do not cancel while their consumer (indirect call, tagged arithmetic) stays opaque. |
| Inlining cheap runtime calls (`map_get`, RC ops) | Neutral to slightly worse in release | Removed the call, not the work. |
| Named-call devirtualisation | Nothing to devirtualise | Named calls were already direct; the lever was callbacks inside combinators (§ Combinator loop emitter, flatMap fusion and devirtualisation). |
| Sharing types (`Rc` inside `Type`) to make `lin check` of large types faster | Not built: no measured program needs it | After one layout per recursive type (#1266) the real slow case checks in 0.4 s; what still grows with a record naming others several times over is copying the expanded tree, and sharing would change the checker and the IR throughout. |
| Reading a record's lists once before a loop that contains calls (connection scan) | By hand in Lin: −1.4% query instructions; list loads marked `!invariant.load` in the IR: −3.6%; both: −4.0% | The locals are spilled, and each `list[i]` still reads the length and data pointer and checks the bounds (33 instructions to skip a connection, 30 with the marks). Going further needs our own pass to hoist length and data pointer and prove the index before the loop (about 30% by arithmetic, not measured). |
| Storing a sum variant whose fields are all scalars in the list's slot (interp's number and operator tokens) | Not built: about 400M of 2,087M instructions (19%) are these 3.72M nodes; a gain of up to 15% | A large representation change; Rust holds the token inline in its `Vec`. Inline arrays of immutable records (#886) gave −9.7% and were parked. |
| Inlining `parse_i32` into `lin_parse_int32_range` | Not built: about 1% on interp (50 instructions a parse, Rust 33) | Too small. |
| Immortal constant records for module `val`s built only from constants (optres's shared error value) | Not built: about −4% instructions on optres, up to −7% if the reference counting is removed too | The whole optres gap to Rust (42.5 against 39.4 instructions an event) is the retain and release of that one record; few ordinary programs would notice. |
| Keeping the last position of a short non-ASCII string in the generated loop | Not built: about 70 of 135 instructions a character at 32 characters | Needs a third lowering of `range` loops and a runtime entry taking the position; `while` loops and `map` callbacks, where the measured programs index, would not use it. A per-thread cursor cannot serve short strings: a freed address can be reused. |
| Testing a string's ASCII flag once for a self-recursive scanner | Not built: about 3% on interp | The existing test-once lowering covers `for`/`reduce` over a `range`; a tail-recursive index needs a different proof. |
| Full region / arena inference | Not built; borrow prototype gave wrong values | High use-after-free risk; `frozen()` covers program-lifetime data. |
| Pointer-tagged small integers (SMI) | Fired zero times on the real workload; guard bugs on every consumer | Typed code never boxes those integers; scattered consumer guards are fragile by construction. Inline small-string optimisation is deferred for the same reason. |
| Tagged-box pool | 3–4% slower | The allocator was not the cost. |
| `lines()` refilling the string it last gave out, when the reader dropped it | 6% fewer instructions and 5% less time (252 to 239 ms) on 9M piped lines; most of the per-line cost is the box and the dispatch, not the string | Not worth the aliasing rules |
| Templates rendered straight into the Lin string | Peak 145 to 138MB on a 20MB output, 2% slower: the unused part of the render buffer was never resident | Not worth it |
| Perceus reuse (FBIP) | Ceiling under 1.5x on the target shapes | Not worth the complexity. That was measured when records were boxed objects and the shell was 30% of heap traffic; a record is now one flat block, so reusing it removes the whole allocation (§ *Updating a record in place*, built for that one case). |
| Dropping the `.gcc_except_table` entries of runtime functions that `--gc-sections` removes when lld links (about 350KB a binary) | Not built: not a few lines. rustc gives each table its own section without `SHF_LINK_ORDER`, so lld keeps every one an `.eh_frame` entry points to, and it rejects `-C llvm-args=-binutils-version=2.36`, which would set the flag | It would take compiling the runtime to bitcode for `llc`, or a rustc change. The tables are read only while something unwinds. |
| Frozen-borrow reads | +8–13% | |
| Stack records keeping no-op RC calls | 12% slower | Calls across the runtime boundary cost more than the allocation; shipped later once escape analysis deleted the RC instructions (§2.2). |
| LTO / cross-module inlining of RAPTOR | No speedup | The calls were already direct; the cost was value work inside the loop. |
| Compile-time inline (0xFE) and columnar (0xFC) record arrays | Fired on no benchmark (§ Record arrays) | Arrays are built store-then-push; deleted for simplicity. |
| Dropping list bounds checks proved by the guards of `while` loops (branch `perf/loop-bounds`) | 977 of 4,837 list accesses proved over 530 `.lin` files (the fixed-length pass had 11). Instructions, check kept to proved: binary search −14%, lists −1.1%, analytics −1.6%, count and window loops −2 to −3%, dijkstra and a string loop 0, merging sorted record lists 469.2M to 478.7M (+2%). No wall-time change | LLVM already drops most of these checks in simple loops, and the rest are predicted branches. |
| Inline arrays of immutable records (#886) | interp −9.7% Ir / −5.5% wall at best; RAPTOR nothing (hot arrays already repacked by `frozen()`) | Below the 10% gate; parked. |
| `!invariant.load` on record fields | No gain, unsound under inlining (§ Immutability inference) | |
| Dropping the accumulator's bounds check in a scan loop (`best` is its start value or an index already checked) | Not built | The start value is a runtime fact (the array may be shorter), so a sound drop needs the first iteration peeled; with both checks removed LLVM also turned the select into a cmov chain with a loop-carried load dependency, 4.5 s against 0.95 s. Not small enough to pay. |
| Header-load hoists, TBAA, hand unrolling (nbody) | Neutral or slower | The remaining time was memory latency on heap arrays; closed by static arrays plus the constant-trip loop hint (§ Flat scalar arrays, § Tail calls). |
| Nulling a copy's `heap_desc` to skip its drop walk | Rejected on design | A live object's header descriptor must always describe its layout: drop, freeze and transfer trust it. |
| Stack allocation of non-escaping heap-field records | Fired zero times on interp | The hot records are returned up the parse chain and escape. |
| `std/arena` bump allocator | ~15–18% of peak memory at best | Saves only the allocator header; representation is the bigger lever, and `frozen()` already removes the RC churn. |
| Aligning the runtime to 64 bytes (`-falign-functions=64` for mimalloc, `-C llvm-args=-align-all-functions=6` for Rust), to stop `binarytrees` moving 3 to 10% between builds that run the same instructions | `binarytrees` 5.4% slower; the other 16 comparison programs within 2% | Where a runtime function falls in its 64-byte line does matter (Zen 5, four page placements): `lin_obj_alloc` at offset 0 costs 3% against 16, 32 or 48, `mi_malloc_small` at 16 costs 3 to 4% against 0, 32 or 48, `mi_free` at any offset nothing. Offset 0 is not a good one in general, and 64-byte alignment pins every function to it. |
| Union-narrow project-once; immortality-gated element drop walk | Flat | The copy itself was the cost, not its release walk. |
| Frozen value-layout for RAPTOR (`Frozen<T>` type) | +12% | |
| Service/route split of the RAPTOR timetable | Net loss | |
| Lazy materialise-at-escape of array elements | Unsound in practice (use-after-free) | Needs records stored inline, not a borrow-across-escape pass. A `frozen` list of records still builds a record on every visit for the same reason (a shared-list scan: 0.16 s, against 0.02 s for the plain list). |
| Thread-local string pool | Broke a use-after-free test | The pool mutex is real churn, but a per-thread pool is unsound for strings that cross threads. |
| One map lookup for get-or-create of a record, and for `m[a][b]` at both levels | Not built | Get-or-create of lists, maps and strings is built (§ 2.7, a lookup reused). A record read from a map may be a copy, so writing it back is not nothing, and no program in the corpus writes `m[k] = m[k] ?? { .. }`. In `m[a][b] = m[a][b] ?? []` the outer lookup is reused but the inner write stays; the corpus has no site. A first attempt at the list form, as typed-IR rewrites, was 2x slower because it kept the first read in a boxed binding. |
| One string test for `while i < s.length()` loops, and for reads at `i - 1` or `i + 1` in a `range` loop | Not built | No program has them in a hot loop: of 531 `.lin` files none reads a string by index in a `while` loop or at `i + 1`, and two exercise solutions read at `i - 1`. The `while` form also needs the bounds proof extended to string lengths and keeps the ASCII test inside the loop. |
| Calling a local function that captures directly, passing the closure it is held in, so LLVM can inline it | Not built: instructions fall, time hardly moves (written, about 45 lines of compiler code) | Over loops calling such a helper, instructions fell by 6% to 49% but wall time changed between 7% slower and 7% faster: the indirect call it removes is well predicted. A bytecode interpreter with a captured `pop` helper: 5.65G to 5.29G instructions (−6.4%), 0.16 s to 0.14 s; no benchmark program changed. |
| Dropping the retain/release of a value read from a container and held across a call, when nothing the call reaches writes a list or record of that type | Not built | Counted over 280 `.lin` files: of 366 such pairs, 270 could go (97 of 143 list elements, 136 of 177 record fields, 37 of 46 map reads); the rest are blocked by closure calls, two named calls with unknown effects and one same-type write. About 18 instructions a pair; estimated (not measured) under 1% on interp, 1-3% on RAPTOR, up to 30% on a tight loop with a small callee. Open: other threads, a `var` container reassigned during the call. |
| Faster interpolation of two numbers, `parseInt32`, float `toString` | Not built | 24 ns, 6 ns and 72 ns an operation; no change found that pays for its complexity. |
| Lambda sets for stored closures (switch on which lambda instead of an indirect call) | `closures` ceiling 5% | Hand-written switch in `applyAll`; the composed `chain` half is a recursive set. |
| `!invariant.load` on a closure's environment, signature and entry loads | 0% | 24.6 against 25.3 ms on an indirect-call loop: the call dominates, not the loads. |
| Specialising library functions on constant arguments | `sliding(8)` 8% | A constant width leaves the slice and copy loop; the rest needs the window built as a literal. |
| Unwind pads only in functions reachable from an async boundary | Upper bound 0-8%, size under 1% | Measured as `LIN_UNWIND_PADS=1` against none; a wrong reachability fact would leak silently. |
| Dropping `byteAt`'s bounds check where the program has already tested `0 <= i < lengthBytes(s)` | Not built: at most about 5% of the GTFS load (estimate, about 3 instructions a byte) | The planner's scan is recursive with the index and length as parameters, so the fact has to be proved across its call sites; only a loop holding its own length is local. |
| Cleanup blocks that branch into shorter ones instead of repeating their releases | Not built | A block still calls one release for each value held, so they grow with the square of the values; sharing tails means releasing newest first, and the order during a fault stays as it is. |
| Emitting `icmp` on the pointer for a null test, not `ptrtoint` and `icmp` on the integer | Not built: about 3% of the IR handed to LLVM | The first cheap passes rewrite it. |
| Cutting the time in LLVM's passes another way (port programs, 1.5 to 2.5 s of 3.3 to 5.4 s) | Not built. InstCombine 21-22% of pass time, SimplifyCFG, Inliner, GVN and JumpThreading 5-8% each; inline retain and release 27-37% of the IR, conversion helpers 16-18% | No function dominates (the 20 costliest are about 40%); once-run initialisers are about 1% of the IR; IRCE, SLP and constraint elimination each change the generated code and are about 2-3% each; an out-of-line retain or release on the normal path costs run-time instructions; of the 16-25% of the IR that the first cheap passes delete, emitting it directly saves only those passes. |
| Fusing two walks of one tree | Not built | Needs effect and alias analysis over shared mutable trees; no multi-pass walk in the corpus. |
| Not building fields a program never reads (`fromJson`) | Not built: ceiling 1.25x | Two unread string fields of six cost 10 ms of 52 ms; it needs a whole-program field-read analysis. |
| Sorting strings or records without the second copy: the snapshot taken for the comparator is put into the sorted order and returned | Not built: an anagram grouping that sorts 500k lists of 3 to 6 one-character strings ran 4.9% fewer instructions and 3.4% less time (147 to 142 ms), under the 8% set for it; sorting 100k strings, numbers or records was unchanged | 45 lines and a runtime call to save one list per sort. The two index lists and the copy that is left are the rest. |
| String probes turning to groups after 1 or 2 slots, or testing all 16 from the second | Testing 16 from the second slot with a `movemask` for matches and one for empties: TF-IDF -3% instructions. After 1 or 2 slots with one combined mask: TF-IDF as after 4, but short probes 1 to 4 instructions more | Most probes end within 4 slots. |
| The group loop out of line, to shrink `lin_map_get_into`'s frame | TF-IDF -1% instructions against -11% inline; misses 8 to 20 instructions more | The call costs more than the registers. |
| Dropping the null tests and the uncommitted-kind test from the inline first-slot probe | Not built: about 8 of some 48 instructions, all predicted branches | |
| A typed entry point for storing a number into an integer-keyed map, without the boxed value and its tag checks | Not built: the checks are about 8 of some 70 instructions a store; the rest is the hash (17) and the linear probe (3.4 slots on average at up to 7/8 load). Moving the shaped-map conversion out of `lin_map_set_int`, which shrank the frame of every store, gave 2% of a priority queue's instructions | The load factor, which was settled for memory. |
| Keeping each map entry's slot index beside its key in the insertion-order list, so walks skip the hash lookup | Not built: walks gain (for over a map, `Int32` keys, 74 to 9 instructions an entry) but inserts pay: 4 to 18% more instructions while growing, 7 to 9% more for an integer-key update, and 4 more bytes an entry | Growth has to rewrite the indexes in insertion order. A compact layout (entries dense, the table holding indices) was reasoned about and not measured: every lookup would gain a dependent load. |
| Faster walks of large maps with no layout change. A walk visits slots in no order, so how far a key lies from its home slot, and with it the length of the linear probe, cannot be predicted: that, more than cache misses, is the cost at 100,000 entries. Built (branch `perf/map-walk-values`): walks match 16 control bytes at once in tables of 64K slots and up, and prefetch later keys' slots from 1M | Not taken. `entries(m)`, ns an entry at 1k / 100k / 5M entries: `{ Int32: Int32 }` 4.0 → 3.5 / 12 → 5 to 7 / 33 → 19; `{ Int32: record }` 6.6 → 7.1 / 14 → 11 / 60 → 26; `{ String: Int32 }` 3.8 → 4.0 / 11 → 7 to 10 / 34 → 21; `{ String: String }` 4.1 → 4.5 / 11 → 8 / 40 → 23 (Rust `HashMap` 0.4 to 0.6 up to 100k, 1.2 to 2.8 at 5M). `group`, `index`, `join`, `lists`, `strmap`, `hashjoin`, `knucleotide` and `analytics` were all within noise (-1% to +4%); the walk of 1,000,000 keys in `lists` went from 113 to 83 ms of 2,400. Walks of smaller maps cost up to 0.5 ns an entry more; `m[k]` in a `keys(m)` loop is the inline probe and is not reached | A program spends little of its time walking a map it built. Prefetch alone gains nothing below 1M slots. Knowing each slot position in advance gives 2.5 ns at 100,000 entries, at the cost in the row above |
| Making `searchBy` on a list of records match a hand-written binary search: it already compiles to the same loop (key function and comparator inlined, no result record, no tag test), except that a call on the untaken inline-element branch of the element read (`lin_sealed_array_elem_ptr`) makes the loop reload the list's length and kind each step. Built (commit `f5a9c8bff`, `perf/search-and-text-loops`): the address computed inline, the call kept for the fault | Not taken: the search phase of a program of 2,000,000 searches went from 565 to 544 ms (hand-written 501), 2 to 3% of the program. Lists of numbers already match the hand loop (51 ms each); lists of strings are 162 against 154 ms | What is left of the search is following record pointers and mispredicted branches |
| Telling LLVM that the runtime path of `charCode` writes nothing, so that list and string headers stay in registers across it | Not built: false. It stores the hash and ASCII word in the string's header, which generated code reads, and moves thread-local cursors (it does not fault). The true claim, that it writes through its argument, gains nothing (an edit-distance loop with its loads moved out by hand, 291 to 294 ms). The false one gave 355 to 349 ms on the loop as written and 291 to 265 with the loads moved out (Rust 203) | A variant that never stores, called after the word has been computed before the loop, would be sound but needs a pass that adds it to the loop's entry. The larger part (355 to 291) is reads that sit under `j == 0` and `i == 0` tests. Lookups by a `String` key also cache the hash in the key |
| Building with `default<O3>`, or `default<O2>` plus its non-trivial loop unswitching, argument promotion, call-site splitting, larger inline or unroll thresholds, forced peeling, or unswitching after IRCE | Not built: one program gains from unswitching, and no longer once its three-way minimum is two choices | Over 108 programs (25 runs on those in doubt, loaded machine): unswitching takes the edit distance from 360 to 210 ms, and from 184 to 195 ms (6% slower) with the two-choice minimum; no other program moved by more than 2%. O3 as a whole adds about 7% on one image program. Argument promotion alone costs a closure benchmark 13% more instructions. Peeling every loop once gains nothing on the edit distance and costs up to 35% more instructions. Build time and code size moved by less than 5% except for O3 (up to 8% over the set, none on the RAPTOR planner). IRCE after the pipeline is still wanted: without it one program runs 9% more instructions. Specialisation of functions and aggressive instcombine are the same at O2 and O3. To experiment, note that the pipeline printed by `opt -print-pipeline-passes` is not `default<O2>`: a `while` over a length ran 11x the instructions with it. |
| Fusing `toJson(xs.map(literal))` | Not built: ceiling 1.3x | The one-buffer form written by hand takes 68 ns a record against 88 ns. |
| Borrowing a string or list that `??`, `if` or `match` joins from two fields and only reads | Not built: ceiling 1.15x | Some 20 of 53 instructions a visit on `u["nick"] ?? u["name"]`, a retain and release; `rc_insert` would need a view with two parents, a change to the ownership core. |
| Splitting strings as a fused source | Not built: 1.07x | A loop rewritten with `indexOf` and the parse of a substring range matches `split` and indexing. |
| `pow(x, 2.0)` as `x * x` | Rejected: not bit-identical | The C library's `pow` differs by one unit in the last place where the square is exactly half way between two `Float64`s, as for many 27-bit integers. |
| Composing adjacent stream stages | Not built: ceiling 1.13x | Two extra stages cost 40 ns of 320 ns a line. |
| Speeding up the pull of a lazy stream chain (`count().map().filter().take().for()`) | Not built: about 1.3x at most | Some 160 ns a delivered element is dynamic arithmetic on untyped items (12% of instructions), a boxed call and a box per stage, and a locked pull (8%). The gain is in typed streams, not the runtime. |
| Reading CSV rows by column index instead of building the row map | Not built: ceiling 1.3x | `recordRows({ columns })` against all columns; the rewrite needs every use of the row. |
| Lookup hints for maps of 32K slots and up, and full lookups in the later prefetch steps | Hot lookups cost 29% more at 30K entries and 12% at 100K, where the table stays in cache; full lookups of String keys wait on the key they fetch, so the join on a String key gained nothing (1.15 s of loop, against 0.68 with the control-byte match) | The hint is for tables that miss. At 1M slots, 600K entries cost nothing and 1M gain. |
| Field prefetch from 128K records, as for the records | A 200k-record report +3% instructions and 4 to 6% more time: the hint is a call for each element | Hence 512K. |
| Prefetching a record list's fields wherever the list is long | Strings and lists allocated in list order: a 200k-invoice program 82 to 92 ms, more the further ahead. Reading a later record to find the targets is enough to disturb the hardware prefetcher | Hence the test of the current and next element. |
| The lookup hint in front of the lookup, with its own test of the list and map, called directly | A loop that is one lookup paid 13 instructions an iteration (3-6% of its time) and `analytics` 1.3% of instructions from a test per freed record | Hence one gate, preserving stubs and two drop loops. |
| Prefetch hints in loops that insert into a growing map | The build loop of the join went from 50 to 61 ms | The table moves as it grows. |
| Copying records into list order after `sortBy` (order-restoring output) | With the prefetch in place, a sorted-order copy gains nothing below ~1M records (they fit in cache). At 1M with numbers only it walks at 2.8 ns per element against 11.4, but the copy costs 31 ms and pays from the fourth walk; with `String` fields it walks at 26 against 28 and pays only after ~50 walks | Also doubles the records' memory and makes representation depend on the immutability fact. |
| Branch-free `filter` over number lists (append always, `len += keep`) | With the length left in the list header it is slower almost everywhere (1000 elements, none kept: 12 to 35 ms for 40M elements; 1M all kept: 26 to 37); only an unpredictable 50% filter of a long list gains (47 to 38) | A hand-written version with the length in a register and the output preallocated reached 0.44 to 0.52 ns per element against 1.2 on a 1M list keeping an unpredictable 10, 50 or 90 percent; not built. Predictable filters (0.6 ns) are what the branch is good at. |
| String views: `trim`, `substring` and `split` returning slices of the source, as Go does | Not built. It is the whole gap on an INI parser against Go (102 against 84 ms): each piece is allocated, copied and freed | A representation change to every string. Setting a new string's ASCII state at creation, to save codepoint counting, costs a full hash |
| A chain of one-byte `replaceAll` calls fused into one pass over a byte table (an HTML escaper) | Idea, not built. With one-byte needles each byte maps to its own string whatever the later steps do to it, so the calls compose exactly into one table, with no conditions. Chains appear in five everyday programs (two Markdown converters, a slug maker, `html`, an HTML table) and two docs-site builder files; none in the examples, benchmarks, stdlib or journey planners | Estimated 12 ms of 72 on `html`. The rule would be tied to one library function |
| Multi-core RAPTOR queries | 3x faster but intermittently racy | Declined: breaks like-for-like comparison and needs the whole graph frozen. |
| Holding `String[]` as 8-byte pointers instead of 16-byte tagged slots | Not built: reads gain nothing (a loop already loads the pointer from the slot with no tag test), an estimated 10-17% on `lists` `editWords` and 2-3% on `lists` overall | Up to 265 runtime functions touch list slots or element tags, and one producer or reader missed is garbage memory at run time with no compile error. |
| Returning `String \| Null` without a box (from `pop`, `removeAt`, `at`, `find`) | Not built: only `pop` and `removeAt` allocate a box, about 90 of their 290-320 instructions (`pop` 287 against 148 on a record list); `at`, `find` and `map` reads allocate none. The gain is about 13% of `lists` `editWords` and 0.6% of `lists`. | A raw-pointer representation of the union reaches every producer and reader of it; returning the value on the stack is a second calling convention for two functions. |
| `std/datetime` `weekday`, `addDays`, `toTimestamp`, `plusDuration` at 1.6-2.8x chrono | Not built: the instructions are the calendar arithmetic itself (82-194 a call, inlined, no allocation or runtime call), where chrono reads a stored day of the year. | It needs another record type: `Date` is `{ year, month, day }`, which programs build and read directly. |
| Stack storage for a local list literal read only at constant indexes | Not built: a two-element literal costs 10 ns, but stdlib and examples hold no such binding | Pairs that matter cross a function boundary (`val [q, r] = f()`, `entries`, `partition`), which needs multi-value returns. |
| Releasing the records of a tagged list (`(A \| B)[]`) inside the list's own loop, or by a helper per element shape | Not built: 1.2% of instructions on the transfer-pattern planner's queries | Prototyped in the runtime for any record slot: 1,756M to 1,734M. About 1.7M lists of two records die there, and their cost is the frees, the counts and the per-list work, not the per-element dispatch. Lists held by record pointer already have a generated loop per shape. |
| Reusing a fresh temporary for `reverse`/`sort` | Ceiling about 12 ns per stage on a short list | Each stage is already one exact-size copy. |
| Sorting or mapping a dying list in its own buffer (`xs = xs.sort(f)`, `xs = xs.map(f)`) | Sort: the copy is under 2% of the instructions of a 2,000-item sort. Same-type number `map`: 12.4M to 11.1M instructions by hand (10%), with a callback that could then see the list half-written | The work is in the comparisons and the callback. |
| Preallocating record/`filter` results and storing without `push` | Ceiling about 8% of instructions with trivial callbacks | `lin_array_push` is cheap next to the record allocation and count traffic. |
| Leaving writes to a frozen value unchecked | Record field stores are the one check no other test of the write absorbs: a number field +2 instructions (+5%, +6% wall on a loop of nothing but writes), a `String` field +2 (+4%, +4% wall), in a program that freezes a value of that record type. The others are free: a `Boolean[]` store compares its whole header word, a map store by `Int` key asks for the mark in one test with the value shape, list stores by index are hoisted. | A record store reads nothing of the header that the mark could ride on. |
| `frozen()` on module data a single-threaded program loads once | 861 to 1,265 ms hand-applied to the list benchmarks | It brings in the atomic-count runtime; within that runtime it recovers only 13%. |
| Tail recursion modulo context, for speed | A hand-written loop is 5% faster than building 1,000-node lists recursively | The allocation is the cost. It would remove the stack overflow at very deep recursion, which is not a speed question. |
| Fusing `min`/`max` into the chain | 2 to 3x slower than building the list first (9 to 30 ms) | The first-element rule, or an extreme start value and a seen flag, stops the loop vectorising. |
| A `map` to records, tuples or strings as a fused stage (idea F2) | Not built: 4 sites in 531 `.lin` files. Reopen when a real program has the shape | Instructions over 10M elements, chain against hand-fused: all-scalar record 1,261M to 0.5M, record with a string field (`filter` then `reduce`) 1,411M to 241M, tuple 4,994M to 2,097M, string 4,266M to 3,708M. Of 28 non-scalar `map`s into one list step, 13 end in `join` (already one buffer), 7 need the whole list, 3 make Promises and 1 makes functions; the 4 left are two benchmarks and two `filter`s whose result is kept. |
| A fused `flatMap` whose callback builds its list, under a fold | 10x slower (23 to 230 ms) | The fused engine allocates each inner list; the plain `flatMap` pushes literal elements. Written-out lists are now spliced. |
| 64-byte function alignment for the runtime library (`-align-all-functions=6`, as generated code has) | Over 95 benchmarks a median -0.3% against a -0.7% control; `micro_string_literal_eq` 14–21% slower (controls within 4%); binaries about 10 KB larger | Runtime hot functions move 5–10% on where they land in a cache line (`lin_string_append`); aligning their starts only changes which program is unlucky. |
| Setting a new string's ASCII state in `replaceAll`/`toUpper`, to save `length` its scan | Not built | The state is part of the cached hash word, so setting it at creation costs a full hash, more than the scan. |
| Reading a top-level literal `val` (`M = 1000003`) as the constant inside functions, not as a global | Not built: no time difference (`closures` 736 against 735 ms) | LLVM shrinks the global to "0 or the literal" and keeps a predicted zero check before each `%`. The literal written by hand removes it. |
| Faster list growth (4x instead of 2x, or a capacity hint) | Not built. The class counter's `memcpy` is 14% of instructions but not time: 48 ms now, 47 with 4x, 49 with a hint (Rust 30). Only one very large list gains: 10M pushes 15 to 11 ms (4x) or 8 (hint), peak memory 119 to 72 or 47 MB | 10M pushes spread over lists of 1k or 100k do not change (18 to 19 ms, 10 ms). mimalloc's `realloc` never grew a buffer in place (every one of 80,000, 1,500, 22 and 48,000 growths moved, up to 64 MB), so each growth is a copy. If memory matters, use 4x only above a few MB. |
| A closure that can release something holds itself while it runs, so a caller borrows a closure read from a field or list element instead of retaining it around the call | Not built: about 2% of time on `closures` (retain and release are 11 of the 34 instructions of a handler in `applyAll`; removing them by patching the binary took 700 to 688 ms) | An ownership change that every way of making a closure has to follow, or it is a use after free. |
| Borrowing a record and the closures in its fields across calls of those closures (`rule["test"](i)` in a `reduce` over rules) | Not built: ceiling 1.4x (about 85M of 122M instructions; each element is retained once and each closure read out of a field once, about 32 of 59 instructions a rule). Deleting the pair by hand in `compare/closures` saves 3% of wall time (693 to 671 ms, median of 9) | The called closures are unknown, so proving that they write neither the list nor the record needs a whole-program effect summary over closures. |
| A `searchBy` as fast as a binary search written out | Not built. `surv7/intervals` (about 850 ms, Rust 296): the search phase is 70% of it, and of its 580 ms about 230 is following record pointers and 100 to 140 is `searchBy` against a hand-written loop (Rust over boxed records: 1751 ms) | The larger part is record layout. |
| Hoisting the reads of a text-comparison loop (`charCode` of both strings, the row above) out of the inner loop | Not built. Moving the upper row and the first `charCode` out by hand: 340 to 273 ms on a dynamic-programming edit distance. Declaring the `charCode` slow path as writing nothing: 199 to 178 ms on top of a second optimiser pass, unsound as it stands | The slow path is a call that may write anything, and the reads sit under the `i == 0` and `j == 0` tests. All element checks stay in the loop and the list and string headers are reloaded each turn. |
| Raising `phi-node-folding-threshold` to 3, so that a three-way minimum becomes a conditional move | Not adopted; the source shape is rewritten instead (§2.5). The edit distance 368 to 216 ms, but predictable loops of the same shape 80 to 132 ms and 103 to 132 ms | A global setting turns predicted branches into dependent moves. |
| Setting the module's data layout and target triple before the optimisation pipeline (it runs without them, so loads are `align 4` and no integer width is native) | Not adopted. With LLVM's defaults the counters widen to `i64`, and linear function test replacement then turns each bounds test `i <u bound` into `i != bound`, which IRCE cannot read: a search loop 9x slower. With `-indvars-widen-indvars=false`: a map-heavy simulation -16 to -22%, an image filter +19% instructions (+18% time), an LZ77 coder +9% (+12%). With `-disable-lftr`: no gain over the set, predictable loops +5 to +19% instructions | No setting is better over the whole set. The `nuw`, `nneg` and `samesign` facts are already on the index, and do not stop the replacement. |
| Cheaper `length` of a string that has just been built (word wrapping: 11% of its instructions) | Nothing built. The ASCII case is already read inline; the call is the first reading of a new string, which has to look at its bytes. Not computing and keeping the hash word for short strings made word wrapping 7% slower, and a loop asking the same strings again 29% | The state shares the hash word, so it cannot be kept without the hash |
| Hoisting record-field chains (`net["stops"][i]`) out of loops | Not built. Done by hand in the journey planners: connection scan -4% instructions, raptor +8% | The extra live pointers cost more in spills than the reloads they save. |
| Closing the rest of `compare/closures` and `compare/records` against Rust | Nothing to build. Hand-edited IR of the `closures` fold: without the closure signature test 0.3%, without the list layout tests and prefetch 0%. The `records` step loop is Rust's, instruction for instruction (91 and 92 a step; 1621 against 1646 ms) | With the boxed path of a closure call out of line, `closures` is 698 against 667 ms, and the count pair in the row above is most of the difference. |
| Handing an argument's reference to a function that keeps it on every path (the callee stops retaining, the caller's last use stops releasing) | Not built: at most about 2% of instructions | Of 240 benchmarks, stdlib tests and examples, 136 have such a call whose argument is in its last use (1,063 call sites, 657 of them in the test helpers `expect` and `failCompare`). At about 10 to 15 instructions a pair: `interp` 2% (a push per token), RAPTOR load 0.2% (a push per row); `lists`, `records`, `binarytrees`, `hashjoin`, `analytics` and `closures` have at most one such call per run. Calls through function values and into the runtime were not counted. |
| A fast path in `lin_list_remove_at` for popping a scalar list | `pop` sections of `compare/lists` 6 to 17% fewer instructions, the sections that remove by index or from the front 1 to 9% more; no net gain | The general path is already short, and the extra test is paid by every other removal. |
| `#[inline]` on the runtime's `close_gap`, `removable`, `element_size_align` and `retain_tagged_payload` | No change in instruction counts | The optimiser already makes these choices for the release runtime. |
| Shared constant nodes for sum variants whose one field is a Boolean, a literal union or a small integer | Not built. Over 531 `.lin` files, literals of never-written sums: 0 sites with a Boolean or literal field, 35 integer-field sites in 13 programs (mostly the interp benchmark and test fixtures) | A table for -128..1023 is about 36–55 KB per variant. A miss costing about 3 instructions against about 65 to allocate and free a node is an estimate from reading, not measured. Variants with no field already share one node. |
| Asking for huge pages only above a heap's first 4, 6, 8 or 16 MB, to stop small programs paying for a whole 2 MB page | Not built. It saves 2 to 5 MB on small programs (peak, `print` 6.4 to 2.7 MB, `sets` 8.7 to 3.8, `numeric` 12.1 to 6.6, `hashjoin` 20.4 to 16.7) | A token-scanning program is 1.2 to 2.6% slower at every cut-off and a template one up to 1.5% (24 paired runs on a shared machine; 16 MB on a quiet one: `tokens` 1.2%, `template` 1.8%, `hashjoin` 1.9%). Collapsing the first part into huge pages once the heap passes the cut-off brings the page faults back to the present count (292 against 275) and `tokens` is still 1.5% slower, so the faults are not all of the cost. |
| Releasing a top-level `val` after its last use, when no function reads it | Not built. Hand-moved into a function: a program that scans 1.8M strings' worth of joined text 194 to 176 MB (`tokens`), `knucleotide` 99 to 95 MB (40 MB code list); six others with large top-level values unchanged. About 390 programs, the benchmarks, examples and journey planners were looked at | The usual shape derives something from the big value (split, parse, group), so the peak is while both live and a later release cannot lower it. Freeing millions of objects mid-program also costs what the exit never pays: `tokens` 9 to 16% more CPU. |
| Storing each distinct type once in a `.lin-cache` entry | Not built. In the two journey planners' caches types are 79% of the bytes and 8% of them are distinct (3.1 and 3.4 MB would be about 1.2 and 1.3 MB), but decoding takes 13 to 15 ms of a 77 to 193 ms warm check and would save about 4 ms | |
| A range check in front of a counted loop which may also leave early (`while m < end && a[row + m] > x`), so that a copy of it runs without bounds checks | The loop rule took the shape; T-REX range queries over 200 queries got 6% slower on one feed and did not move on another. With the check in 64 bits instead of 128 they were still 4 to 6% slower | Such a loop usually stops after a few turns and saves only 2 or 3 instructions on each, less than the check costs on entry, and it cannot vectorise. The second copy also raises the inline cost of the function holding the loop (410 to 515), which was not inlined before either. Removing the checks by hand in the same build gained 1 to 4%, so a proof which costs nothing on entry would still pay. |

### Small string maps: the layout (2026-12-25)

A `{ String: String }` map of 1 to 6 entries takes 264 bytes in four blocks (header 64, order list 64, control bytes 8, slots 128). Making, filling and freeing one of 3 entries takes 961 instructions, of which about 206 are the allocator; the rest is hashing, probing, order keeping, reference counts and the release walk. With one, three and eight entries: fill and free 693, 961, 2304; reading every entry 101, 263, 668; copy by merging and free 822, 1320, 3238; `==` 551, 883, 1769.

Layouts tried as standalone prototypes, instructions for one, three and eight entries (bytes as the allocator rounds them):

| Layout | Make, fill, free | Read every entry | Miss | Bytes |
|---|---|---|---|---|
| As built (four blocks, 8 slots at least) | 512, 594, 858 | 71, 171, 421 | 39, 54, 39 | 264, 264, 464 |
| One block | 329, 411, 675 | as built | as built | 320, 320, 512 |
| Table sized to the entry count | 467, 564, 858 | as built | 54, 68, 39 | 120, 168, 464 |
| Sized, one block | 287, 381, 675 | as built | as built | 128, 192, 512 |
| No hash table or control bytes, keys compared in turn | 224, 397, 1092 | 79, 210, 625 | 86, 116, 191 | 192 (8 slots) |

Rejected:

- **No hash table.** At three entries it fills no faster than one block, and it loses every read: with keys that are equal but other string objects, reading every entry takes 128, 402, 1437 against 104, 270, 685.
- **Exact sizing with the runtime as it is.** The empty literal `{}` passes a size hint of 1, so maps start at two slots and grow: 9% more instructions on a program that builds maps key by key. Keeping 8 slots for a hint below 2 gives 0.9% fewer and takes a two-key literal from 264 to 168 bytes.
- **Fewer blocks.** Not built. On a program that decodes 20,000 rows of JSON into maps each round, removing two of the four allocations and frees would save at most about 3% of instructions, under the 10% set for trying it.

### String-key lookup: where the instructions went (2026-12-25)

TF-IDF (9M lookups, most of them misses in maps of up to 7/8 load) spent about 80 instructions a lookup in compiled
code and 85 in `lin_map_get_into`. In compiled code: the map's tests (null, length, slots, key kind, value kind,
cached hash, control array) and first-slot probe are about 48, loop and record reads the rest; two lookups in three
miss the first slot and call. In the runtime: 14 are saving and restoring registers, 14 the map tests again, 20
setting up the probe, and the probe itself was 9 a slot with 7 slots a call on average, which is what was cut.
Hashing is nothing (the hash is cached in the string) and the key compare is under 1% (the control byte rejects
almost every other key). Data cache misses are in compiled code (the maps' headers, keys and control bytes), 6 times
as many as in the runtime. A hit on an equal but different key object is 40 instructions more than on the stored
object, the call of `lin_string_eq`.

Against Rust's `HashMap` with an FxHash-style hasher, an operation on 1,000 10-byte keys takes (ns, Lin before,
after, Rust): hit 5.4, 4.9, 9.4; `??` 5.4, 4.7, 8.2; increment 7.0, 6.9, 11.6; overwrite 4.9, 4.9, 11.3; insert 13
to 19, 11, 16; a miss 2 to 4 in all three. Where Rust is still ahead: iteration (about 4 times, Lin walks in
insertion order) and TF-IDF as a whole (about 1.6 times).

### Everyday operations against Rust (2026-12-24)

Instructions a round, Lin over Rust, on small programs doing the same work (`Rc` where Lin shares, `String` where Lin copies), master `45729fdb4`. Counts, not times.

| Operation | Lin / Rust | Where the extra goes |
|---|---:|---|
| `charCode` loop; `at(i)` compare | 6.23; 1.65, since 1.30; 0.38 | Fixed (§2.6) |
| `contains` after `toUpper` | 2.13 | Searcher built per call, fixed (§2.6) |
| `fromJson(parseBody(req))` | 6.66, since 1.79 | Fixed (§2.6) |
| `s = "${s}x"` | 4.78 | Append call, release and capacity check |
| `entries(m)` walk | 6.30 | A runtime call each for key and value |
| `toJson` of records | 2.10 | String escaping, then the field walk |
| `{ ...acc, n: acc["n"] + 1 }` in `reduce` | 11.99 | A record a step. Not attempted |
| `sortBy` on a two-part key | 7.25 | Generic comparator on boxed lists. Not attempted: 2 uses in 531 files |
| `??` on an optional field | 6.16 | Retain and release of the joined string. Not built (§3) |
| `parseInt32`, `parseFloat64` | 2.03, 1.90 | 65 to 200 instructions a parse. Not attempted |
| `update` a field of each record | 2.31 | 11 instructions against 5. Not attempted |

At or below 1.5: `split`, `join`, `trim`, `replace`, `startsWith`, interpolation, number formatting, date formatting, map counting, grouping, nesting and both key kinds, records as map values, `sortBy` on one key, sort with a comparator, `find`, record spread in `map`, `filter`/`map`/`sum`, `match`, union construction, closures, CSV both ways, reading lines, `fromJson(readJson(path))`.

### I/O and data plumbing against Node (2026-12-25)

Whole-process wall time in ms and peak memory in MB, best of 7, Node 26.15.1, master `16516129f`, load 22 to 32. The same work and the same output on both sides.

| Program | Lin | Node | Lin, in the Go run | Go | Go, 4 procs |
|---|---:|---:|---:|---:|---:|
| Count and group the lines of a 78MB log | 200 / 8 | 520 / 61 | 201 / 8, since 167 | 230 / 10 | 178 / 6 |
| JSON Lines in, filter and map, JSON Lines out (300k lines) | 170 / 6 | 150 / 59 | 183 / 6 | 193 / 7 | 181 / 7 |
| CSV report from 1.5M updates to a file | 100 / 50 | 240 / 134 | 114 / 50 | 189 / 17 | 195 / 15 |
| Write and read back 10k small files | 150 / 6 | 190 / 51 | 163 / 6 | 194 / 6 | 184 / 4 |
| Glob and stat a tree of 20k files, 6 passes | 150 / 8 | 440 / 107 | 137 / 8 | 158 / 8 | 143 / 5 |
| `gzip` to a file, then `gunzip` and count lines (21MB) | 310 / 29, since 200 | 250 / 65 | 205 / 31 | 99 / 4 | 98 / 2 |
| Read a `.tar.gz` of 2000 entries, 148MB unpacked | 140 / 32 | 370 / 62 | 123 / 24 | 341 / 9 | 266 / 8 |
| Stream `map`/`filter`/`take` with an early stop, 200 times | 90 / 7 | 210 / 115 | 99 / 8, since 80 | 65 / 7 | 48 / 6 |
| 60k `appendFile` calls | 120 / 8 | 180 / 56 | 128 / 8 | 180 / 7 | 173 / 6 |
| 10k HTTP requests in turn to a local server | 120 / 7 | 700 / 169 | 125 / 7 | 368 / 11 | 210 / 10 |
| 32k HTTP requests, 32 at a time | 320 / 38 | 1390 / 188 | 330 / 38 | 499 / 10 | 336 / 12 |
| Sum 9M lines piped from `seq` | 250 / 9 | 420 / 70 | 256 / 9 | 161 / 3 | 158 / 1 |
| Render 300k rows with a template to a file | 190 / 301, since 170 / 140 | 160 / 276 | 183 / 141 | 399 / 36 | 388 / 35 |
| Start-up of a program that prints one line | 1.7 / 6 | 20 / 43 | 2.2 / 6 | 2.9 / 3 | 2.1 / 1 |

The Go columns are a later run (Go 1.27.5, median of 7, load 14 to 20) with Lin at `cb0444dc1`; the last one sets `GOMAXPROCS=4`. The programs use `bufio`, `encoding/json`, `encoding/csv`, `compress/gzip`, `archive/tar`, `net/http`, `filepath.WalkDir`, `os/exec` and `text/template`. Go's default gzip level writes 2.23MB where Lin writes 1.81MB; at level 8 (1.84MB) Go takes 180 ms for that row.

The template program compares `std/template` with a JavaScript template literal. JSON Lines is left as it is: three quarters of its instructions are the typed parse.

---

### Open: build time (2026-12-25)

A cold build of the two large journey planners takes 3.8 to 4.7 s, most of it the LLVM passes (43% of instructions) and object emission (34%, since spread over threads). Before the passes they hold 570 to 620 functions in 81k to 86k lines of IR, of which:

| Part | Share | Idea | Estimate, not measured |
|---|---|---|---|
| Record converters (`__lin_convert_N`, about 50, 250 to 290 lines each) | 16-17% | one step shared between converters | build -5 to -10%, more risk to speed |
| `$dps` pairs (about 30): the smaller of each pair | 6-9% | one of each pair calls the other | build -5 to -7% |
| Specialisations | 13-14% | | |
| Retain and release helpers | 5-6% | | |
| Identical function bodies | 3% | | too little to merge them for |

Each needs the benchmarks run on the built programs before it is taken.

## 4. Current standing

### T-REX journey planner, Lin and Rust, 2026-12-31

Range queries over a full day, the headline measure, milliseconds per query on one pinned thread, median of 3
interleaved runs with the lowest and highest in brackets:

| Feed, set | Lin | Rust | Rust, huge pages | Lin / Rust, huge pages |
|---|---:|---:|---:|---:|
| `de`, random | 19.09 (19.05-19.31) | 19.38 (19.35-19.49) | 16.85 (16.82-16.92) | 1.13 |
| `de`, busy | 22.82 (22.80-22.94) | 23.45 (23.35-23.49) | 20.36 (20.28-20.40) | 1.12 |
| `gb`, random | 30.48 (30.34-30.59) | 30.96 (30.86-31.46) | 27.31 (27.15-27.32) | 1.12 |
| `gb`, busy | 42.78 (42.53-42.89) | 43.30 (43.01-44.02) | 38.11 (38.07-38.15) | 1.12 |

Over all four feeds Lin takes 7 to 15% longer than Rust with huge pages on range queries, and 13 to 19% longer on
queries for one departure time. Rust as it comes does not get huge pages here (`madvise` mode); Lin does, so compare
Lin with the huge-page column. Lin is master `fe0f12535` (its speed fixes since 2.3.0 are in 2.3.1), Rust 1.100.0, on an AMD Ryzen Threadripper
9980X. Every count and checksum was the same in Lin, Rust and Node.js. The other tables (two-hour ranges, one
departure, the authors' C++, preparation and memory) are in
[`benchmarks/compare/trex/README.md`](../benchmarks/compare/trex/README.md).

### Lin, 2026-12-25

Master `774248629` (batch 39) against 2.1.0, 16 interleaved runs of each, each program pinned to one core, six programs at a
time on an otherwise quiet machine, ms:

| Workload | 2.1.0 median | Master median | Paired median |
|---|---:|---:|---:|
| nbody | 761 | 761 | 0.0% |
| knucleotide | 698 | 678 | -1.6% |
| closures | 693 | 685 | -1.2% |
| records | 1609 | 1608 | 0.0% |
| bytecode | 1007 | 1015 | +0.9% |
| optres | 682 | 693 | +1.5% |

The whole suite, `RUNS=5` and not pinned, is in `benchmarks/compare/results/2026-12-25.txt`. It gave `nbody` 852 and
`knucleotide` 757, 20% and 16% over the table of the day before, for code that the pinned runs show to be no slower. Compare two
versions only with interleaved, pinned runs.

The transfer pattern planner's `test/compare/journeys` over the GB rail feed of 17 December 2026, the port and the
original alternating, best and median of 5, ms, the same journeys from both:

| Step | Lin | Node 26.15.1 |
|---|---:|---:|
| load the feed | 1184 / 1313 | 3009 / 3266 |
| load the patterns | 40 / 40 | 111 / 125 |
| 576 plans | 148 / 150 | 243 / 278 |

### Lin and Rust, 2026-12-26

Master `e1c06d01a` (2.2.0 plus the one-byte `Boolean[]`), `RUNS=5`, each cell the lower of two passes, min wall-clock ms, Lin
and Rust in the same passes with nothing else running (1-minute load 4 to 6). The table is in
`benchmarks/compare/results/2026-12-26.txt`.

| Workload | Lin | Rust | Lin / Rust |
|---|---:|---:|---:|
| dijkstra | 108 | 835 | 0.13 |
| interp | 698 | 727 | 0.96 |
| parallel | 543 | 540 | 1.01 |
| records | 1489 | 1542 | 0.97 |
| nbody | 718 | 758 | 0.95 |
| knucleotide | 651 | 1070 | 0.61 |
| binarytrees | 748 | 1304 | 0.57 |
| revcomp | 558 | 554 | 1.01 |
| closures | 642 | 603 | 1.06 |
| optres | 630 | 602 | 1.05 |
| bytecode | 946 | 758 | 1.25 |
| analytics | 456 | 740 | 0.62 |
| csvparse | 646 | 1026 | 0.63 |
| hashjoin | 856 | 1090 | 0.79 |
| lists | 470 | 548 | 0.86 |
| sudoku | 820 | 978 | 0.84 |

Rust's time divided by Lin's, geometric mean: 1.17 over the 13 workloads the seven-language table uses for its first mean,
1.17 with `lists` and `sudoku`, 1.32 with `dijkstra` too. `pipeline` (37 against 3872) and `recursion` (59 against 1296) are left out for the
reason given below.

Do not compare these times with those of other days. The machine ran most workloads about 10% faster than on 25 December: 2.1.1,
2.2.0 and this master, five interleaved runs each, gave

| Workload | 2.1.1 | 2.2.0 | Master |
|---|---:|---:|---:|
| recursion | 59 | 59 | 60 |
| interp | 648 | 640 | 646 |
| closures | 631 | 615 | 615 |
| optres | 647 | 640 | 635 |
| nbody | 744 | 734 | 738 |
| dijkstra | 111 | 115 | 113 |
| csvparse | 815 | 676 | 681 |
| lists | 482 | 472 | 468 |

RAPTOR, min of eight interleaved runs, ms, the same journeys from all three. The program built on 24 December is the one timed
that day, when its group queries took 426 ms:

| Phase | Lin | Lin, 24 December | Rust | Lin / Rust |
|---|---:|---:|---:|---:|
| load | 548 | 702 | 933 | 0.59 |
| prepare | 346 | 387 | 469 | 0.74 |
| group queries | 544 | 554 | 1024 | 0.53 |
| range queries | 1580 | 1704 | 2897 | 0.55 |
| whole run | 3062 | 3401 | 5397 | 0.57 |

### Lin and Rust, 2026-12-24

Lin 2.1.0 (master `6d84c0a34`), `RUNS=5`, each cell the lower of two passes, min wall-clock ms. Lin and Rust ran one after
the other on the same machine with nothing else running (1-minute load 1 to 6). The table is in
`benchmarks/compare/results/2026-12-24.txt`.

| Workload | Lin | Rust | Lin / Rust |
|---|---:|---:|---:|
| dijkstra | 125 | 758 | 0.16 |
| interp | 868 | 826 | 1.05 |
| parallel | 546 | 541 | 1.01 |
| records | 1563 | 1493 | 1.05 |
| nbody | 708 | 754 | 0.94 |
| knucleotide | 654 | 1308 | 0.50 |
| binarytrees | 976 | 1433 | 0.68 |
| revcomp | 667 | 676 | 0.99 |
| closures | 787 | 707 | 1.11 |
| optres | 777 | 749 | 1.04 |
| bytecode | 1034 | 883 | 1.17 |
| analytics | 545 | 873 | 0.62 |
| csvparse | 935 | 1155 | 0.81 |
| hashjoin | 1100 | 1168 | 0.94 |
| lists | 570 | 619 | 0.92 |
| sudoku | 958 | 978 | 0.98 |

`sudoku` was added on 2026-12-25 and measured apart from the rest: the min of 15 runs of each, interleaved and pinned to
one core, both built for the native CPU, at a 1-minute load of 24 to 50 (medians 970 and 989). It is in none of the means
below.

Rust's time divided by Lin's, geometric mean: 1.12 over the 13 workloads the table below uses for its first mean, 1.12 with
`lists`, 1.25 with `lists` and `dijkstra`. `pipeline` (42 against 3567) and `recursion` (68 against 1203) are left out for the reason given below.

Some workloads run at more than one speed with the same code, so a single pass can be 15% off. In nine interleaved runs on
the quiet machine, three compilers from this week all gave 800 to 980 ms on `csvparse` and 1490 to 1840 on `records`. Six builds of
`bytecode` gave 880 to 1140.

RAPTOR, min of eight interleaved runs, ms, the same journeys from all three:

| Phase | Lin 2.1.0 | Lin 2.0.3 | Rust |
|---|---:|---:|---:|
| load | 694 | 1440 | 889 |
| prepare | 335 | 668 | 417 |
| group queries | 426 | 490 | 736 |
| range queries | 1220 | 1455 | 2016 |
| total | 2685 | 4135 | 4129 |

Re-measured on `f47281f86` (native CPU, median of 7, interleaved, one program at a time), ms, Lin against Rust: `closures`
678 against 648, `optres` 677 against 655, `records` 1564 against 1597, `interp` 695 against 725. `closures` is noisy (a second
run of 11 gave 735 against 649). Its extra instructions are all in the fold over the handler list (7.41G against 5.95G in
total, AVX-512 off), and `optres`'s are the reference count of its shared error value (6.36G against 5.91G): both are rows
of the measured-negative results.

### Input and output, Lin and Rust, 2026-12-24

On master `a47e15af9`, idiomatic Rust beside each (`println!`, `BufReader`, `BufWriter`, `std::fs`, `flate2`). Times are
the best of 9 runs on a busy machine, so small differences are noise. Instructions are per item (line, read or entry).
Only copying lines with `writeLines` was beyond 1.5x in time; the figure after buffering the sink is in §2.10.

| Case | Time, ms (Lin / Rust) | Instructions per item (Lin / Rust) | System calls (Lin / Rust) |
|---|---:|---:|---|
| copy 1M lines, `lines().writeLines(path)` | 581 / 57 (now 53) | 797 / 767 (now 627) | 2,000,001 / 4,493 writes (now 563) |
| print 1M short lines to a file | 317 / 275 | 778 / 306 | a write per line in both |
| print 1M to a pipe | 164 / 146 | 778 / 306 | a write per line in both |
| print numbers | 324 / 297 | 912 / 730 | |
| print interpolated strings | 355 / 312 | 1247 / 898 | |
| read a 40 MB file whole, 20 times | 90 / 191 | same | |
| read and `split` into lines | 23 / 52 | 256 / 574 | |
| `readLines` | 31 / 52 | 417 / 723 | |
| `lines()` from stdin | 49 / 52 | 727 / 782 | |
| stream lines from a file | 34 / 27 | 699 / 556 | |
| stream lines from stdin | 35 / 31 | 699 / 615 | |
| `writeLines` of a 1M list | 39 / 59 | 618 / 1117 | |
| `writeFile` 40 MB, 20 times | 240 / 198 | 20M / 0.8M per write (now less, §2.10) | |
| `appendFile`, 100,000 times | 175 / 172 | 1055 / 926 | an open, write and close each in both |
| list 1,000 entries, 100 times | 34 / 21 | 747 / 1694 | same |
| read 1,000 small files, 10 times | 28 / 28 | 2144 / 2008 | same |
| gzip / gunzip and count lines | 519 / 518, 67 / 54 | 5283 / 5420, 1253 / 942 | |

`print` runs about 470 more instructions a line than `println!`, hidden behind the system call. Peak memory reading
lines into a list is about twice Rust's (134-152 MB against 69 MB).

### Merging two sorted lists of records, 2026-12-24

A program that merges two 20,000-element `Event[]` lists by `at` with `out.push(a[i])`, 100 times. Callgrind
instructions: Lin 469M, Rust with `Vec<Event>` (8-byte copies) 147M, Rust with `Vec<Rc<Event>>` 182M. A Lin record is a
reference, so the `Rc` program is the one that does the same work: 2.6 times, not 3.2.

| Part of Lin's 469M | Instructions | Per element |
|---|---:|---:|
| `merge` | 268M | 67 |
| the `reduce` over the result | 97M | 24 |
| `memcpy` | 51M | |
| releasing the elements | 48M | 12 |

- Releasing the elements is inherent: the result holds a reference to each, and dropping a `Vec<Rc<_>>` does the same.
- `memcpy` is the result growing by doubling, which `Vec` does too, and callgrind counts `rep movsb` per byte.
- In `merge`, one retain and release pair per element is redundant (about 10 of the 67): reading `a[i]` takes a
  reference, the inlined `push` takes another, and the first is dropped. Passing an owned argument into a function that
  keeps it would remove the pair.
- The rest is each `a[i]` testing the length, the prefetch distance, the list's layout (packed or pointers) and `null`.
  Testing the layout outside the loop would be a larger change.

### Everyday programs, Lin and Go, 2026-12-25

Fourteen small programs doing the same work, Go written as a Go programmer would (`maps.Clone`, `slices.Clone`, `iota` opcodes), no hand tuning. Lin is branch `perf/local-closure-ret` at `00c3007d6` (batch 34, `bebee450a`, with unboxed local closure returns and inline `pop`); Go 1.27.5, default `go build`. AMD Threadripper 9980X (128 threads), Linux 7.0, Debian 12. Wall time of the whole process, median of 7; outputs identical. Go's collector spreads over every processor, so Go is also run with `GOMAXPROCS=4` and the ratio uses the faster of the two. Load was about 30.

| Program | Lin ms | Go ms | Go, 4 procs ms | Lin / best Go | Lin MB | Go MB |
|---|--:|--:|--:|--:|--:|--:|
| bytecode interpreter (446 ms before the two changes) | 169 | 77 | 76 | 2.23 | 6 | 3 |
| task scheduler on a binary heap | 144 | 95 | 88 | 1.63 | 6 | 6 |
| LRU cache | 229 | 157 | 154 | 1.49 | 6 | 7 |
| event emitter | 204 | 152 | 151 | 1.35 | 6 | 3 |
| expression parser and evaluator | 336 | 374 | 353 | 0.95 | 6 | 7 |
| word wrap and common subsequence | 178 | 401 | 220 | 0.81 | 6 | 6 |
| deep copy and equality | 166 | 347 | 235 | 0.70 | 6 | 10 |
| log lines to JSON and back | 108 | 178 | 179 | 0.60 | 38 | 30 |
| persistent AVL tree | 329 | 578 | 546 | 0.60 | 14 | 12 |
| Huffman coding | 113 | 218 | 193 | 0.59 | 12 | 7 |
| heat grid with string keys | 208 | 406 | 356 | 0.58 | 16 | 8 |
| text search | 222 | 638 | 563 | 0.39 | 10 | 10 |
| hash join and aggregate | 211 | 688 | 703 | 0.31 | 20 | 21 |
| sales report | 174 | 1501 | 1476 | 0.12 | 18 | 38 |

#### Where Go is still ahead: LRU cache, event emitter, records from recursion (2026-12-25)

Master after batch 35 (`ea8f57d91`), median of 7, same machine. `recret` is a binary recursion over 4,096 values that returns a record of four `Int32` from each node; an operation is one node. Instructions and allocations are per operation. None of the three has a general fix that helps many programs, and none is built.

| Program | Lin / Go ms | Instructions, Lin / Go | Allocations, Lin / Go |
|---|--:|--:|--:|
| LRU cache | 187 / 157 | 1250 / 1086 | 1.58 / 1.00 |
| event emitter | 199 / 151 | 655 / 519 | 1.00 / 0.00 |
| `recret` | 293 / 242 | 45 / about 38 | 0 / 0 |

- **LRU cache.** Removing a key from the insertion-ordered map costs about 500 instructions (0.57 removals per operation), some 180 per operation more than Go: that is the entry numbering, settled in § 3. Building the key (about 350) is level with Go. The program's own code is 335 against about 200: each `c["entries"][i]["f"] = v` retains the element, stores, and releases it through its drop path, besides a retain and release of `c["entries"]` and the branch on the list's layout.
- **Event emitter.** The event record is one heap allocation per emit, where Go passes it by value. It escapes into a closure that may keep it; reusing one record in the source gives 201 to 185 ms (−8%), which the compiler could only get by recycling a block it finds unshared (§ 3, Perceus reuse). Dispatch is about 33 instructions per handler against 20: the retain and release of each closure around its call, and the signature check. Map access is cheaper than Go's.
- **`recret`.** Nothing is allocated: the record is built in the caller's frame and the result written there by `summarise$copy` (§ 2.11). The difference is that the four fields go through memory, where Go returns them in registers.

| Possible fix | Programs it helps | Ceiling |
|---|---|---|
| Field read or write through a list element borrowed in place, where nothing between can free it | LRU cache, `micro_sum_field_array`, `micro_map_record_update` | about 5% of the LRU cache's instructions (estimate from the IR) |
| No per-element retain and release in a loop calling a list of closures that cannot drop them | event emitter, `examples/raspberry-controller` | about 13% of the event emitter's instructions (estimate) |
| An all-scalar record of at most 16 bytes returned in registers by `$copy` | `recret`, `micro_copy_return`, `micro_copy_width` (no other program built has such a function) | −9% wall on `recret`, measured on a C model of both calling shapes |

### Journey planners: where the time goes (2026-12-25)

The `raptor`, connection scan and transfer pattern planners over a full GTFS feed, master at `bfd9bb32a`, `callgrind` and median wall time. Reference counting, maps and hashing are small in the query loops; the time is in indexing lists reached through record fields.

| phase | wall | G instr | RC | alloc | map | bounds check | hashing | main cost |
|---|--:|--:|--:|--:|--:|--:|--:|---|
| feed load (all four) | 920 ms | 18.6 | 6% | 4% | 5% | small | 1% | CSV scan 35%, `String[]` stores 21%, `fromUtf8` 11%, substrings 8% |
| raptor `createNetwork` | about 0.4 s | about 2.8 | | | | | | |
| raptor queries | 3.2 s | 37.9 | 5% | 1% | 0% | 18% | 0% | `planFrom` 89% |
| connection scan queries, 10 rounds | 1.45 s | 1.84 a round | 0% | 0% | 0% | 29% | 1% | `run` 88% |
| pattern generation, 8 workers | 4.1 s | 29.4 (2 stations) | 7% | 2% | 3% | 13% | 0% | `plan` 66% |
| pattern queries: load | about 1.7 s | 27.1 | 8% | 4% | 17% | | 0% | `toGtfsData` 10%, integer map lookups 10% |
| pattern queries, filtered / unfiltered | 110 / 91 ms | 1.0 / 1.4 | 16% / 42% | 15% / 20% | 4% / 3% | | 2% / 1% | the filter closure 15% / freeing the journeys 60% |

Inside the hot functions, the bounds check and clamp were 20% to 33% of instructions and reloading each list's length and data 14% to 23%. The sign-extended compare (§ 2.5), inline stores into tagged lists (§ 2.5) and validating `fromUtf8` in place came out of this.

### Everyday programs against Go and Node, a further ten (2026-12-25)

Release compiler, median of 7, whole process, the same output from all three. Go's figure with `GOMAXPROCS=4` is
in brackets.

| program | Lin | Go | Node |
|---|---|---|---|
| text table layout | 94 ms | 365 ms (270) | 179 ms |
| configuration merged over defaults | 65 ms | 41 ms (35) | 62 ms |
| date-range scheduling | 76 ms | 327 ms (208) | 313 ms |
| CSV to grouped JSON | 200 ms | 438 ms (256) | 484 ms |
| matrix and statistics | 162 ms | 172 ms (148) | 472 ms |
| event sourcing with replay | 153 ms | 143 ms (139) | 147 ms |
| permission checks over nested roles | 180 ms | 458 ms (372) | 294 ms |
| diff of two record lists | 167 ms | 432 ms (391) | 355 ms |
| filter, sort, paginate | 57 ms | 226 ms (193) | 163 ms |
| rule interpreter | 155 ms | 56 ms (40) | 76 ms |

What is left where Lin is behind:

- **A recursive union with a literal-union field** (`"op": "+" | "-"`) beside a child of the union is not a sum
  node: its variants are maps, every field read is a lookup by name and every `is` test a runtime call. The two
  spellings of the field's layout don't compare equal. Lists and maps of the union are not the cause (§ 3).
- **A record with fields its literal leaves out**, stored into a map value or a union slot, kept the literal's
  shape, and each read of it at the record type converted it (#1413).

### JSON against Go and Node (2026-12-25)

Six programs, each reading a document (`r`) and writing it back (`rw`), against Go 1.27.5 `encoding/json` and Node 26. Median of 7, wall time and peak memory; 7 to 22 MB of JSON each. The programs' output agrees.

| program | what it parses into | Lin | Go | Node |
|---|---|---|---|---|
| records r | 100k records, typed | 46 ms, 40 MB | 96 ms, 56 MB | 99 ms, 105 MB |
| records rw | | 65 ms, 80 MB | 151 ms, 93 MB | 128 ms, 134 MB |
| anyval r | the same file, untyped | 40 ms, 46 MB | 275 ms, 108 MB | 98 ms, 106 MB |
| anyval rw | | 59 ms, 74 MB | 387 ms, 188 MB | 128 ms, 136 MB |
| config r | a 22 KB document, 1000 times | 69 ms, 6 MB | 162 ms, 8 MB | 84 ms, 50 MB |
| config rw | | 103 ms, 8 MB | 277 ms, 8 MB | 124 ms, 51 MB |
| nested r | records of records and lists | 36 ms, 48 MB | 78 ms, 40 MB | 83 ms, 90 MB |
| nested rw | | 52 ms, 72 MB | 114 ms, 66 MB | 104 ms, 107 MB |
| numbers r | number lists | 23 ms, 18 MB | 39 ms, 20 MB | 43 ms, 59 MB |
| numbers rw | | 31 ms, 36 MB | 69 ms, 48 MB | 62 ms, 71 MB |
| strings r | string lists | 19 ms, 30 MB | 40 ms, 25 MB | 65 ms, 94 MB |
| strings rw | | 25 ms, 54 MB | 67 ms, 47 MB | 84 ms, 127 MB |

Three runtime changes came out of profiling these. Instructions, read and write:

| program | before | exact scalars taken as they are | recent record shapes per thread | own JSON writer |
|---|---|---|---|---|
| records rw | 1307M | 1231M | 1230M | 1180M |
| anyval r | 1214M | 1214M | 786M | 787M |
| anyval rw | 1543M | 1543M | 1114M | 1060M |
| config rw | 2028M | 1834M | 1834M | 1738M |
| nested rw | 889M | 854M | 854M | 809M |
| numbers rw | 727M | 628M | 627M | 539M |
| strings rw | 400M | 376M | 376M | 344M |

### Everyday programs, set 8: Lin, Go and Node, 2026-12-25

Master `c91e58744` (batch 36 with the JSON changes), same machine, load 15 to 19, wall time of the whole process, median of 7; outputs identical.

| Program | Lin | Go | Node |
|---|--:|--:|--:|
| dates: parse, format, group | 139 ms, 54 MB | 223 ms, 72 MB | 1364 ms |
| group by, then two-key sort | 124 ms, 20 MB | 359 ms, 41 MB | 330 ms |
| set union, intersection, difference | 162 ms, 8 MB | 362 ms, 8 MB | 89 ms |
| `Float32`, `Int64` and `UInt64` loops | 230 ms, 12 MB | 254 ms, 5 MB | |
| record spread updates in `reduce` | 235 ms, 6 MB | 326 ms, 3 MB | 604 ms |
| optional chains (`T \| Null`) | 169 ms, 18 MB | 42 ms, 8 MB | 124 ms |
| pad, replace, trim, case | 127 ms, 20 MB | 209 ms, 30 MB | 518 ms |
| tagged-union simulation | 86 ms, 18 MB | 89 ms, 8 MB | 299 ms |
| nested maps | 171 ms, 6 MB | 163 ms, 5 MB | 217 ms |
| 8 threads over a shared list | 341 ms, 28 MB | 34 ms, 14 MB | |
| generic functions over records | 100 ms, 20 MB | 255 ms, 14 MB | 589 ms |
| tokenise by character code | 153 ms, 194 MB | 239 ms, 166 MB | 841 ms |

### Everyday programs against Go, second set, 2026-12-25

Fourteen programs in the same algorithm on both sides, master `fa089329f`, median of 7, ms, identical output. `closures`
is shown with its lambda parameters typed, as a declared function type now types them (240 ms before).

| Program | Lin | Go | Go, `GOMAXPROCS=4` | Lin / best Go | Lin MB | Go MB |
|---|---:|---:|---:|---:|---:|---:|
| `containers` (generic stack, queue, heap) | 240 | 150 | 120 | 2.0 | 6 | 6 |
| `dp` (two rows) | 210 | 120 | 110 | 1.9 | 6 | 6 |
| `visitor` (records of functions) | 390 | 240 | 240 | 1.6 | 6 | 3 |
| `mapkeys` | 100 | 100 | 80 | 1.25 | 8 | 7 |
| `recret` (records returned) | 290 | 240 | 240 | 1.21 | 5 | 3 |
| `pipeline` | 150 | 190 | 130 | 1.15 | 8 | 8 |
| `parser` | 190 | 190 | 190 | 1.00 | 6 | 3 |
| `closures` (factories returning lambdas) | 40 | 60 | 40 | 1.00 | 6 | 7 |
| `grid2d` | 190 | 290 | 220 | 0.86 | 6 | 7 |
| `prefix` | 180 | 250 | 230 | 0.78 | 14 | 10 |
| `strbuild` | 150 | 260 | 220 | 0.68 | 5 | 7 |
| `sets` | 100 | 280 | 200 | 0.50 | 8 | 10 |
| `bitops` | 140 | 440 | 430 | 0.33 | 5 | 3 |
| `sorting` | 80 | 260 | 260 | 0.31 | 8 | 7 |

Since then `dp` runs 33% fewer instructions (no count around a store into a captured list) and `visitor` 35% fewer and
300 ms (no call to release a function that captures nothing). Two causes are open:

- `containers`: the heap calls `less` through a record field, so both elements are retained and released around each
  call. Borrowing them needs proof that no body the value can hold writes to the list. Ceiling about 15% of
  instructions.
- `mapkeys`: a `"x,y"` string is built and hashed per lookup (33% of instructions in `lin_string_build_parts`), where Go
  uses a struct key. Ceiling: the 1.25 ratio.

### All seven languages, 2026-12-23

Cross-language suite, `benchmarks/compare/compare.sh`, 2026-12-23, `RUNS=5`, on master `459ad6f0` (after 2.0.3,
up to #1096), min wall-clock ms including process startup (lower is faster). The whole suite ran twice and each cell is the lower of
the two passes. All seven languages agreed on every `RESULT`. Toolchains: Lin built from this commit, rustc 1.100.0
(`-O -C target-cpu=native`), Go 1.27.5, Node v26.15.1, Temurin JDK 25.0.5.1 (no flags), .NET SDK 10.0.405 (Release build, no
flags), Nim 2.4.4 (`-d:release --mm:orc --passC:-march=native`). Machine: AMD Threadripper 9980X with no builds
running: 1-minute load was 1 to 9, all of it the benchmark's own. Timings still drift by 10 to 15% between runs: Lin's
`nbody` and `closures` were about 13% slower here than in side-by-side runs of the same programs shortly afterwards, and `revcomp`
was 517 in one pass and 668 in the other. Compare languages within this table, not cells between dates. The median table is in
`benchmarks/compare/results/2026-12-23.txt`.

| Workload | Lin | Rust | Go | Node | Java | C# | Nim | Lin / Rust |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| dijkstra | 126 | 939 | 1540 | 1250 | 1193 | 1178 | 1765 | 0.13 |
| interp | 962 | 832 | 2514 | 1151 | 807 | 656 | 700 | 1.16 |
| parallel | 549 | 544 | 975 | 24369 | 1073 | 973 | 1362 | 1.01 |
| records | 1398 | 1608 | 4052 | 8038 | 2981 | 1538 | 3478 | 0.87 |
| nbody | 868 | 856 | 1287 | 1644 | 1158 | 1370 | 1310 | 1.01 |
| knucleotide | 742 | 1206 | 835 | 6004 | 2112 | 1312 | 1686 | 0.62 |
| binarytrees | 1062 | 1313 | 1850 | 1703 | 658 | 1297 | 1084 | 0.81 |
| revcomp | 517 | 676 | 747 | 3525 | 714 | 779 | 691 | 0.76 |
| closures | 784 | 737 | 797 | 3138 | 918 | 798 | 711 | 1.06 |
| optres | 777 | 749 | 1574 | 7940 | 1548 | 1755 | 1558 | 1.04 |
| bytecode | 924 | 911 | 1501 | 4915 | 1152 | 997 | 1154 | 1.01 |
| analytics | 684 | 872 | 3101 | 4216 | 2637 | 2330 | 2680 | 0.78 |
| csvparse | 974 | 1158 | 1856 | 2496 | 1230 | 1639 | 1175 | 0.84 |
| hashjoin | 1086 | 1192 | 1379 | 3525 | 1222 | 918 | 1219 | 0.91 |

**`dijkstra` does not reflect general speed.** Lin's lead there comes from the compiler recognising the search for the nearest
queue entry and replacing it with a vectorised one (§ 2.4, position of the minimum or maximum). The other languages' plain
loops do not get this (LLVM vectorises only the comparisons of the Rust port's scan). The means below are given with and
without it.

`pipeline` and `recursion` are listed separately and left out of every mean: Lin fuses the first and merges the
repeated calls of the second (§ 2.4, recursion unrolling), finishing both in tens of ms, below the 500 ms floor
(§ 1.1), so the ratios measure those transforms, not a language speed. Lin's `recursion` time was measured on the
change that added the unrolling (1275 ms without it, 62 ms with it, same session); the other cells are the run above.

| Workload | Lin | Rust | Go | Node | Java | C# | Nim | Lin / Rust |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| pipeline | 42 | 3663 | 1824 | 10046 | 1947 | 1933 | 1271 | 0.01 |
| recursion | 62 | 1177 | 2206 | 4111 | 1320 | 1431 | 1312 | 0.05 |

Geometric mean of each language's time divided by Lin's (above 1 means slower than Lin), from
`benchmarks/compare/summarize.py`:

| Language | 13 workloads (without `pipeline`, `recursion` and `dijkstra`) | 14 workloads (without `pipeline` and `recursion`) | 12 workloads (also without `dijkstra` and `parallel`) |
|---|---:|---:|---:|
| Rust | 1.11 | 1.27 | 1.12 |
| Go | 1.80 | 2.06 | 1.80 |
| Node | 4.72 | 4.97 | 3.91 |
| Java | 1.49 | 1.70 | 1.46 |
| C# | 1.40 | 1.61 | 1.38 |
| Nim | 1.53 | 1.79 | 1.47 |

Leaving out `dijkstra`, Lin is about 11% faster than Rust on the geometric mean. Lin is more than 5% faster than Rust on
`dijkstra`, `knucleotide`, `revcomp`, `analytics`, `binarytrees`, `csvparse`, `records` and `hashjoin`, within 5% on
`parallel`, `nbody`, `bytecode` and `optres`, and more than 5% slower on `closures` and `interp`. Others beat
Lin on `binarytrees` (Java), `hashjoin` (C#), `closures` (Nim) and `interp` (Java, C#, Nim); none is ahead on the geometric
mean.

Where the new languages are slow, only what was checked: on `optres` Rust and Lin (LLVM) emit `cmov` and a 32-bit
`div` where gcc and the .NET JIT emit branches and a 64-bit `idiv` (narrowing the division changed nothing); on
`dijkstra` Rust auto-vectorises the arg-min scan with AVX-512 and gcc does not; on `parallel` LLVM unrolls the walk
loop and gcc does not; on `analytics` the comparator sort is 76% (Java) and 89% (Nim) of the process. The README of
the suite lists the rest as not established.

Sidebars (not in the table; measured 2026-12-19 on the same machine, load 1.5 to 4.5):

- **Process startup**, an empty program printing one line, min of 30 runs: Lin 0.6 ms, Nim 0.4 ms, Java 14 ms
  (JDK 25, default CDS), C# 15 ms (apphost). Startup is about 15 ms of each Java and C# number; warm-up was not measured separately.
- **C# NativeAOT** (`PublishAot`, built offline-capable with the SDK's ILCompiler package and the system `gcc`, min of 5):
  dijkstra 1293, interp 558, parallel 1724, recursion 1945, pipeline 2032, records 3404, nbody 1413, knucleotide 1363,
  binarytrees 1327, revcomp 753, closures 723, optres 1721, bytecode 1225, analytics 2533, csvparse 1558, hashjoin 926.
  Against the JIT build it is clearly faster only on `interp` (558 vs 652) and clearly slower on `parallel`, `recursion`,
  `records` and `knucleotide`, level or slightly different elsewhere. It was built for the default generic x86-64 target with no profile data, while the
  JIT tunes for the host CPU and uses PGO, so this does not isolate the cost of JIT warm-up.
- **Nim `-d:danger`** (no overflow or bounds checks), min of 5: dijkstra 1754, interp 661, parallel 1235, recursion 121,
  pipeline 1335, records 1525, nbody 1494, knucleotide 1905, binarytrees 1149, revcomp 689, closures 686, optres 1368,
  bytecode 1097, analytics 2053, csvparse 1211, hashjoin 1222. Apart from `recursion`, only `records` moves by more than 15% (3570 to 1525, which
  is level with Rust: the overflow checks are the whole gap there). `recursion` falls to 121 ms with the `RESULT`
  unchanged; that row then measures a differently compiled program and the cause was not inspected.

---

### The standard library, function by function, 2026-12-25

Single `std` functions over 10 to 100,000 elements, against a hand-written loop and Go, on one core
(`benchmarks/stdlib-survey/survey.sh`). Only the outliers are listed, in Lin nanoseconds an element
(a key for `merge`, a call for dates). "After" is blank where nothing has changed yet.

| Function | Before | After | Go |
|---|---:|---:|---:|
| `merge` into a `reduce` accumulator, 32,000 steps (total) | 23,400 ms | 5 ms | 4 ms (spread) |
| `merge`, one call over maps | 47-59 | 7-12 | 11-17 |
| `math.min`, `math.max` | 1.1-1.2 | 0.5-0.6 | 0.4 |
| `math.round` | 1.9-2.1 | 0.6-0.7 | 1.0 |
| `math.trunc` | 1.5-1.6 | 0.5-0.6 | 0.5-0.6 |
| `math.toFixed` | 110-140 | 14-16 | 24-30 |
| `iterOf` into `reduce`, `for` (each pass fed by the one before) | 17 | 0.65 | 0.25 (plain sum) |
| `iter` into `reduce`. Not fused: nothing in `std`, the examples or the benchmarks calls `iter`, and splicing its producers needs a second loop form | 20 | | 0.25 |
| `for`, `reduce` over String elements | 2.9 | | 0.5-0.9 |
| `set` on a String list | 7 | 3.4 | 0.5-0.7 |
| `pop` then `push`, String list | 10x Go (records 4x) | | |
| `isEmpty` on a map | 8 | 0.4 or less | 0.4 |
| `date` | 17 | | 8 |
| `dateTime`: valid fields build one record, with no `Date` and `Time` to check them | 58 | 9 | 7 |
| `pairwise`. Each pair is a list of its own (a header and a buffer, about 100 bytes a pair with its slot): two allocations and frees are most of the time, and a flat pair would need another tuple representation | 14.8 | | 1.7 |
| `toIsoOffsetDateTime` | 180 | 128 | 35 |
| `parseIsoOffsetDateTime` | 150 | 30 | 25 |
| `fromCharCode` | 3x Go | | |
| `stripIndent` (1,000 indented lines, ns a line) | 39 | 31 | |
| `stripMargin` | 2-3x Go | | |
| `findMap` over records and Strings: within 1.7x of `for`, no change | 0.6, 0.45 | | |
| `findLast` over records and Strings: the loop counts every element although it keeps only matches | 1.1 | | |
| `lines`: one String an element, no change | 1.5-2x Go | | |

The other modules, ns a call, against Go (`benchmarks/stdlib-survey/more.py`):

| Function | Before | After | Go |
|---|---:|---:|---:|
| `path.basename`, `stem`, `dirname` | 32-40 | 20 | 7-67 |
| `path.extname` | 44 | 20 | 1.7 (Go slices) |
| `path.normalize` | 86 | 61 | 92 |
| `path.join` (3 parts) | 125 | 54 | 43 |
| `toHex`, `sha256Hex` (20 bytes) | 32, 102 | 22, 80 | 57, 125 |
| `constantTimeEqual` | 21 | 6 | |
| `base64Encode`, `base64Decode` | 68, 68 | 27, 49 | 29, 23 |
| `hexDecode` | 60 | 39 | 36 |
| `urlEncode`, `urlDecode` | 78, 82 | 42, 67 | 34, 53 |
| `base64EncodeString`, `base64DecodeString` | 78, 115 | 35, 80 | 33, 31 |
| `buildQuery` | 280 | 205 | 190 |
| `shuffle` of 100 | 960 | 420 | 375 |
| `sample` 5 of 100 | 132 | 100 | 52 |
| `random.choice`: its result has a union field under a generic record alias, and is built as a map | 66 | | 2.6 |
| `bignum.cmp`, `toInt64` over a list: the cost is reading a handle out of the list, which boxes it | 15-17 | | 1-2 |
| `jqFirst`: the value goes through JSON text on the way in and out (the filter is cached) | 1070 | | |

Against Rust, ns an element:

| Function | Before | After | Rust |
|---|---:|---:|---:|
| `keys(m).for`, integer keys | 6.1-6.9 | 0.9-1.3 | 0.4-0.9 |
| `at` on a String list, 10 and 1,000 elements | 3.8-4.2 | 2.5 | 0.3 |
| `compact` on a String list, 10 and 1,000 elements | 2.9-3.7 | 2.0-3.1 | |
| `csv.stringifyRecords` (100,000 rows: peak 90 to 76 MB, Rust 27) | 108-146 | 82-107 | 36-48 |
| `entries` of a large map: the insertion order holds keys only, so each value is one hashed lookup | 10.8 | | 1.0 |

Number parsing at every width, `datetime` arithmetic, `toJson`/`fromJson`, CSV, regex matching and
`std/test` (0.8 us a test) are within 2x of Go or faster.

## 5. Writing fast Lin

1. **Type your data.** A typed record field read is a constant-offset load; an `AnyVal` field read is a
   tag dispatch plus a hash probe and blocks optimisation. Use generics and named or `&`-composed records;
   keep `AnyVal` for genuinely unknown shapes.
2. **Use `{ K: V }` for dictionaries**, and integer keys where the ids are integers.
   Convert an `AnyVal` to its type once, outside a loop: each conversion to a list, tuple or sum type
   checks the whole value.
3. **Write combinator chains with literal lambdas.** They inline and fuse into one loop; a named
   top-level callback is specialised. A lambda passed to your own function costs nothing extra when that function
   only calls it. A stored `Function` value goes through the boxed closure ABI.
4. **Use concrete scalar arrays** (`Int32[]`, `UInt8[]`, `Float64[]`): packed and unboxed.
5. **Keep self-recursion in tail position**: it compiles to a loop.
6. **Prefer small immutable records for values that are passed and returned**: they are held by value.
7. **`frozen()` load-once data**: reads stop counting and record arrays repack inline. Frozen values are
   never freed. Use `Shared<T>` only for state that threads genuinely mutate.
8. **Break reference cycles** by nulling a field; there is no cycle collector.
9. **For hot numeric loops over many mutable records, consider one scalar array per field** (struct of
   arrays). Scalar-array loops vectorise and never chase pointers; each element of a `Particle[]` is a separate
   record, so a pass in an order unrelated to allocation order (after a shuffle, a `sortBy`, or long
   insert/remove churn) also takes a cache miss per element. Six `Float32` fields updated in place, median frame-loop
   ms, Rust built with `-C target-cpu=native` (Lin always tunes for the host CPU):

   | Layout | 1M x 200 frames | 1M shuffled | 4096 x 48828 frames |
   |---|---|---|---|
   | Lin `Particle[]` | 651 | 5974 | 647 |
   | Lin six `Float32[]` | 45 | not run (no pointers to chase) | 33 |
   | Rust `Vec<Box<Particle>>` | 495 | 3859 | 485 |
   | Rust `Vec<Particle>` | 150 | n/a | 148 |
   | Rust six `Vec<f32>` | 69 | n/a | 51 |

   ```
   val integrate = (x: Float32[], vx: Float32[], dt: Float32): Null =>
     range(0, x.length()).for(i => x[i] = x[i] + vx[i] * dt)
   ```

   It gives up the record as a unit (no `Particle` to pass around, and fields must be kept in step by hand), so
   keep records unless the loop is hot.
