# Lin performance

> Engineering documentation, not marketing. Every quantitative claim below is
> traced to a measured source — a benchmark in `benchmarks/`, a cross-language
> cell in `benchmarks/compare/`, an ADR in `docs/DECISIONS.md`, or one of the
> `path-*` perf proposals (which this document is the surviving distillation of).
> Where a number is *inferred* rather than measured it says so.

---

## 1. TL;DR

Lin compiles to native code via LLVM, so **type-bound, statically-shaped code
runs at or near systems-language parity**: the `records` cross-language workload
(constant-offset field access on a sealed all-scalar struct) lands at **Lin 200 ms
vs Rust 224 ms vs Go 624 ms** — Lin beats both. The eager combinator `pipeline`
workload (`map`/`filter`/`reduce`) **beats Rust ~4×** (25 ms vs 100 ms) because the
chain fuses to a single zero-allocation loop.

Lin is **slow exactly where the program leans on its dynamic escape hatch**:
`AnyVal`-typed field access lowers to a **runtime tag-dispatch + an O(1) hashed
`lin_map_get`** (or, for a `TAG_RECORD` value, a descriptor field read) and is an LLVM
**optimization barrier** — the type is unknown at compile time, so the read can't fold
to a constant-offset load, hoist, or elide — measured **~4× slower** than the
equivalent typed record on the `records` workload, and ~70× slower on heavily
`AnyVal`-read-bound code (RAPTOR). (The cost is the per-access dispatch + barrier,
**not** an O(n) association-list scan — that `LinObject` representation was deleted in
the reset, §5.6.) The other structural cost is the **call boundary**: a polymorphic
combinator calling a non-devirtualizable closure boxes each element and unboxes
the result across an opaque indirect call. The one-line story: **Lin is a
fast native language when you give it types, and a slow dynamic one when you
hand it `AnyVal`.**

---

## 2. The benchmark picture

There are two harnesses, deliberately separate:

- **`benchmarks/run.sh` + `benchmarks/*.lin`** — Lin-only. Times compiled Lin
  binaries against each other across code changes. This is the regression gate
  for codegen/runtime work. Targets per file:

  | File | Hot path exercised |
  |------|--------------------|
  | `recursion` | call/return overhead, TCO loop transform, non-tail self-recursion (`fib`); mostly unboxed `Int32` so isolates call + branch |
  | `array_pipeline` | `map`/`filter`/`reduce` over a range: indirect closure calls, Int32 box/unbox through the `AnyVal` element slot, RC on intermediates |
  | `object_access` | object construction + dynamic field lookup (tag-dispatch + O(1) hashed `map_get`); chained reads multiply the per-access dispatch + optimization barrier |
  | `string_build` | string allocation (historically no SSO), interpolation/concat, string RC |
  | `map_flat_scalar` | packed scalar array + `{String:T}` map store in a hot loop |
  | `async_await` / `worker_roundtrip` | **latency** — per-op round-trip (thread spawn, env deep-copy, mailbox) |
  | `parallel_speedup` | **throughput** — 8 CPU-bound chunks; wall-clock should approach one chunk, `user` ~8× |
  | `thread_pool` / `shared_lock` | dispatch + lock/queue contention |

- **`benchmarks/compare/`** — cross-language. Seven identical workloads against
  **Rust, Go, Python, Node**, plus the larger **RAPTOR** GTFS journey-planner
  port (`benchmarks/compare/raptor/`, five-language). Whole-process min
  wall-clock; startup is deliberately included. **Indicative, not authoritative**
  (one machine, one timer). The seven workloads: `dijkstra` (graph build +
  shortest path + parsing), `interp` (tokenize → recursive-descent parse →
  tree-walk eval — the call-bound generalized workload), `parallel` (CPU fan-out),
  `recursion` (`fib` + iterative sum), `pipeline` (eager `map`/`filter`/`reduce`),
  `records` (constant-offset struct field access — the typed-layout workload), and
  `async_io` (latency-bound bounded concurrency).

> **⚠ Measure perf in RELEASE, never debug.** `compare.sh` builds `target/release/lin` +
> `cargo build --release -p lin-runtime -p lin-runtime-shared -p lin` (it forces a fresh *release* runtime archive). A/B
> testing with `target/debug/lin` links the *unoptimized* debug `liblin_runtime.a`, where every
> runtime-call (the bounds `_oob` accessor, `lin_map_get`, RC ops, string ops) is ~8× costlier than
> release. That inverts the signal for any change that inlines/elides runtime-calls: it looks like a
> large win in debug and is neutral-or-negative in release. The "take-five" campaign (§5.9) learned
> this the hard way — a debug-measured **−18 % on RAPTOR turned into a +2.5 % release regression**
> once re-measured correctly. Always: release build, release runtime, same-batch interleaved, min of
> ≥3 (`compare.sh` is the reference harness).

### Cross-language results

Measured on master (`benchmarks/compare/compare.sh`, RUNS=5, min wall-clock ms,
lower = faster; every language computed the same result per workload — a
correctness gate):

| workload | lin | rust | go | python | node |
|----------|----:|-----:|---:|-------:|-----:|
| records   | 200 | 224 | 624 | 23581 | 1135 |
| pipeline  | 25  | 100 | 116 | 1402  | 500  |
| recursion | 479 | 476 | 883 | 20178 | 2193 |
| async_io  | 202 | 202 | 202 | 230   | 216  |
| parallel  | 168 | 104 | 172 | 18904 | 4265 |
| dijkstra  | 35  | 8   | 13  | 205   | 52   |
| interp    | 363 | 12  | 50  | 216   | 42   |

**The shape you can state confidently** (mechanism-grounded, not noise):

- **`records` beats Rust, ≫ Go/Python/Node.** Sealed all-scalar records lay
  out as packed heap structs; each field read is a constant-offset load LLVM can
  hoist/fold. This is Lin's headline strength.
- **`pipeline` beats Rust ~4×.** The eager `map`/`filter`/`reduce` chain fuses into
  a single loop with zero per-element boxing (ADR-044, Path 6).
- **`recursion` ≈ Rust** (TCO loop transform + unboxed Int32).
- **`interp` is Lin's weakest cell** (~30× Rust): it is call- and allocation-bound
  — per-iteration token arrays, AST nodes, recursion, tagged-union dispatch —
  exactly the non-devirtualizable-call cost of §4.
- **`dijkstra` trails Rust/Go** but beats the interpreters; the gap is the
  linear-scan PQ and object field access in the graph representation.
- **`parallel`/`async_io` ≈ Rust** (native threads; async_io is latency-floored,
  every language pins to the sleep floor).

### Typed vs `AnyVal` (RAPTOR)

RAPTOR is the load-bearing real-world workload — a GTFS journey planner threaded
through many generic boundaries. We measured a **fully-typed** RAPTOR (trips as
`Trip{tripId, stopTimes: StopTime[], service}` records, the route map as
`{String: Trip[]}`) against the `AnyVal` baseline on the same compiler, full feed,
O2, single-run min, digest byte-identical (`group=26203913 range=773022892
journeys=139`). The "naive typed" column is the straightforward typed port; the
"typed" column is after the **de-materialization** pass described below:

| phase | `AnyVal` (ms) | naive typed | typed (de-mat) | typed / `AnyVal` |
|-------|----:|----:|----:|----:|
| LOAD  | 15779 | 16209 | 17353 | 1.10× |
| PREP  | 28365 | 119567 | 104264 | **3.67×** |
| GROUP | 62040 | 140221 | 114583 | 1.85× |
| RANGE | 184475 | 401310 | 334286 | 1.81× |
| total | 290759 | 677807 | 571086 | **1.96×** |

**Two distinct costs, with opposite outlooks — this is the key finding.**

A typed heap-field record (`Trip` holds a `String` and a `StopTime[]`) does **not**
reach the packed flat layout — it is boxed, like the `AnyVal` form — and a *typed*
read **materializes the record per access** (a `lin_sealed_alloc` re-projection as
it is read out of a `{String: Trip[]}` map, narrowed from a `Trip | Null`, or bound
out of a boxed `Trip[]`). The naive typed port paid this everywhere, for the ~2×
query penalty.

1. **Query READ materialization is de-materializable — and we fixed it.** Wherever
   the hot path only needs a *field*, read it directly by **fused const-offset
   index** off the packed array (`trip["stopTimes"][i]["arrivalTime"]`) instead of
   binding the whole record (`val st = trip["stopTimes"][i]`); and thread loop state
   as an **`Int32` index**, not a materialized `Trip | Null`, materializing the one
   chosen record at the end. Applied to `scanRouteAt`/`scanBack` (query) and the
   `getRouteId`/`buildRoutes` per-stop loops (PREP), this cut `lin_sealed_alloc`
   **299.6M → 184.5M** and pulled the query phases from ~2.2–2.3× to **~1.8×**,
   digest-exact. The earlier "`Trip | Null` union in `scanRouteAt` is the dominant
   seam" read (from an IR-op *count*) was a partial red herring: the dominant
   *time* was per-step whole-record binds, which this idiom removes.

2. **PREP construction/regroup materialization is largely INHERENT.** PREP stays
   **3.67×** because it does not *read* records, it *builds and copies* them:
   `tripsByRoute[routeId]` is grown by `push(arr, sorted[i])`, and a packed value
   array **copies each `Trip` record in** (a required `lin_sealed_alloc`), where the
   `AnyVal` form copies a pointer. The stable `sort` likewise binds whole `Trip`s per
   comparison. De-materialization removed only the incidental per-stop `StopTime`
   binds (the −13% PREP delta); the regroup/sort copies are the price of value
   semantics for a construct-heavy workload and are not addressable without storing
   indices in place of records. **Typing reaches ~1.8× on read-heavy query work, but
   record construction/regrouping carries an inherent copy cost `AnyVal`'s pointer
   sharing avoids.**

Two honesty notes: (a) the comparison is kept **algorithmically faithful to the
reference** (node/go/rust) — a `runsOn`-by-`serviceId` memo that would have shaved
another ~20s was *dropped*, not added, because the reference does not memoize and
mirroring it into the `AnyVal` port would have let Lin cheat cross-language; (b) the
typed RAPTOR is **leak-free** (RSS bounded/flat, ASan-clean), so the residual gap is
materialization *time*, not allocation churn.

The orthogonal win that *did* pay independently of all this: typing the
**dictionaries** — the `{String: Int32}`/`{String: Trip[]}` index and scan-state
maps that were `AnyVal` objects — replaced O(n) association-list scans with O(1)
hashed `LinMap` lookups. So the guidance is nuanced: typing your *dictionaries* and
*scalar records* is a clear win; typing *heap-field record graphs* is a clear win
for the **read** path (use the const-offset-index idiom) but carries an inherent
copy cost on the **construct/regroup** path. The one remaining *representation*
lever (unshipped) is teaching `match` on a union to narrow the **value** to a packed
repr, not just the type — the boxed-record-in-a-union seam (`Conn = Boarding |
Transfer`) that still materializes per read (see §5).

---

## 3. Strengths 

Each of these is why a typed Lin program is fast; the mechanism is the thing to
preserve.

- **Closed/sealed records → flat structs, constant-offset reads.** A named
  all-scalar `type State { a..f: Int64 }` is laid out as a packed heap struct;
  `state["a"]` is a constant-offset load, not a string-keyed hash probe. This is
  what puts `records` at Rust parity. (`records` bench; measured ~4× over the
  same code typed `AnyVal`.)
- **Combinator fusion.** `range().map().filter().reduce()` lowers to one counted
  loop with **zero per-element boxing** at `-O2` (ADR-044). Measured ~3.3× over
  the unfused path (200 M elements: 0.817 s → 0.247 s, Path 6); the `pipeline`
  cell beats Rust as a result. The capture-less *and* (since this session)
  capturing literal-lambda callbacks both inline at the Layer-1 gate.
- **Packed unboxed scalar arrays.** `Int8..Int64`/`UInt*`/`Float32/64` arrays are
  contiguous element-width buffers, no per-element tag (ADR-040). A `UInt8[]` is a
  literal byte buffer. In-place packed-array iteration (Path 1 steps 1+2) measured
  **~4.5×** over materializing to boxed `Object[]` (2.84 s → 0.63 s).
- **Unboxed primitives.** `Int32→i32`, `Float64→double`, `Bool→i1`; no boxing for
  arithmetic/comparison/calls on scalars (ADR-015) — the 50–200× gap over a
  tree-walking interpreter.
- **TCO via alloca/loop transform** (ADR-016): tail self-recursion runs in
  constant stack as a native loop `mem2reg` promotes to phi nodes — no trampoline,
  no per-call heap.
- **Unboxed recursive sum types** (ADR / sumtype build): tagged sum nodes are
  unboxed with a tag-switch and child drop-walk — the lever for interpreter ASTs.
  Not yet when a variant child is nullable (`Expr | Null`): that sum is boxed,
  ~10x slower and ~8x the memory (§5.18, ADR-098).
- **`{String:T}` index-signature maps → real hashed `LinMap`** (ADR-055):
  open-addressing FNV-1a, **O(1) average** lookup, not the O(n) association-list
  `LinObject`. Choosing `{String:T}` over an open object for dictionary data is a
  direct algorithmic win (digest-identical, measured on 783k-read RAPTOR data).
- **Singleton string-literal types** (ADR-034) let tagged unions discriminate at
  compile time rather than via a runtime string compare.
- **Deterministic refcounting** (ADR-024) with Perceus-style compile-time elision
  (`rc_elide.rs`): no GC pauses, predictable memory. Escape analysis suppresses RC
  entirely for non-escaping records (an all-scalar sealed record in a 200 M-iter
  loop SROAs to registers, ~0 runtime RC — Path 3).
- **Small-value caches.** Immortal interned `LinString` per small int in
  `[-128,1024)` for `toString` (measured map_flat_scalar allocs 38.9 M→26.1 M,
  ~33%; wall ~5.8 s→5.5 s), and the scalar-box cache routes flat-scalar gets
  through the same window. Float/int stringification writes into a stack buffer
  rather than `format!`.
- **Native concurrency at Rust parity** (`parallel`/`async_io`): OS threads with
  copy-by-default transfer (ADR-028), atomic-RC `Shared<T>` box + `RwLock`, and
  immortal zero-copy `Frozen<T>` reads — the single-threaded hot path keeps
  non-atomic RC.

---

## 4. Where it struggles

- **`AnyVal`-read-bound code is the cliff.** `AnyVal` field access lowers to a
  **runtime tag-dispatch** (unbox → load tag → branch, `codegen/data/index.rs`) that
  routes to an **O(1) hashed `lin_map_get`** for a `TAG_MAP` value or a
  descriptor-driven field read (`lin_record_get_field`) for a `TAG_RECORD`, *and* it is
  an LLVM optimization barrier — the type is unknown at compile time, so the compiler
  can't elide, hoist, or fold the read the way it does a typed record's constant-offset
  slot. Measured ~4× on `records`, ~70× on RAPTOR-class code. **NB — not an O(n)
  scan:** the per-access cost is the tag-dispatch + barrier (+ the hashed probe / a
  small descriptor walk), **not** an association-list scan over the object's entries.
  That O(n) `LinObject`/`TAG_OBJECT` representation was *deleted* in the representation
  reset (§5.6); dynamic string-keyed data is now an O(1) `LinMap`. Don't re-describe
  `AnyVal` access as "O(n) field lookup." `AnyVal` is a genuine escape hatch (untyped
  wire data, recursive ASTs), not a default. The fix is *userland*: type the data
  (§6), not a codegen tweak — see the path-9 closed-negative in §5.
- **The non-devirtualizable call boundary.** A polymorphic combinator (or any
  stored closure) calls its callback through a uniform all-ptr boxed-closure ABI:
  it boxes each element argument and unboxes the boxed result across an opaque
  indirect call (`CallTarget::Indirect`), which LLVM cannot see through, so the
  box/unbox pair never cancels. This is the dominant cost in `interp` (call-bound)
  and is why Tier-1 "make the runtime inlinable" bought <2% alone (§5, path-8):
  the *consumer* stays opaque. Devirtualization (this session: `find`/`some`/`every`
  with a named no-capture callback) attacks it directly and measured **2.54×** on
  the microbench, but the general case is unsolved. Closures over scalar and `String`
  signatures now also carry a typed entry (`(env, T...) -> R`, closure offset 48,
  signature id at offset 4): a call whose static function type matches passes raw
  arguments and skips the argument boxes (a closure array of `(Int64) => Int64`
  dropped from 2 allocations per call to 0). Anonymous closure bodies still return
  a boxed result, so a capturing closure keeps one result box per call.
- **String building had no SSO historically.** Every `LinString` is a heap
  allocation; hot interpolation/concat loops allocate per step. Partially
  addressed this session (immortal small-int `toString` cache, one-pass
  `utf8Bytes`/`fromCodePoints`/`tryParse` intrinsics) but there is still no true
  short-string optimization (`string_build` bench).
- **RAPTOR's structural cap.** Functional code threads records through many
  generic boundaries; each is a representation-boundary materialize-or-leak site.
  This caps how fast RAPTOR-shaped programs can get *without* a whole-program
  representation change — and that change (end-to-end packing) measured *slower*
  (§5). Honest status: the biggest real-world lever (typed RAPTOR end-to-end) is
  not yet a net win.
- **Peak memory on typed RAPTOR is high (~25 GB vs Node ~2–4 GB).** This is a
  *separate axis* from the throughput finding that "no workload is alloc-bound"
  (§5, path-7): that's about allocation *churn*; this is about *live* peak RSS.
  Per-kind attribution of the 132M-live peak (2026-06): **maps = 15.25 GB / 76 %**
  (51.5M live maps, ~296 B each), sealed records = 4.47 GB, transient
  tag-boxes/array/string < 1 GB. **Crucially, those maps are NOT dictionaries — a
  per-first-insert-tag census (`LIN_VKIND_STATS`) found 99.99 % of them are
  *materialized records*** (a `StopTime{stopId:String, arrivalTime:Int64, …}`
  flattened field-by-field into a `{String:…}` map: first key tag String 204.8 M,
  then a differently-typed field → heterogeneous). So the lever is **stop
  materializing records into maps** (keep them packed — the §5.6/§5.7
  de-materialization direction), *not* a per-map slot tweak. The slot *is*
  structurally floored (`hash 8 + key 8 + value:TaggedVal 16 = 32 B`), and
  **value-unbox** (24 B homogeneous slots / 32 B MIXED, ABI preserved via a
  per-thread scratch ring + record-materializers born MIXED) *shipped* this
  session — but it's **neutral on RAPTOR** precisely because those dominant maps
  are heterogeneous; it wins on genuinely homogeneous scalar maps (`{_:UInt32}`).
  The cheap structural win (`INITIAL_CAP` 8→4, −1.4 GB, byte-identical IR) shipped, and was later
  reverted to 8 with the SwissTable layout (4 slots hold three entries at the 7/8 limit, so a four-field
  literal map grew on its last insert).
  See §5.7 for the full memory deep-dive.
- **No reference-cycle collection** (ADR-024). Cycles between long-lived heap
  objects leak; documented, the fix is to null a field to break the cycle.
- **`Number` (boxed numeric union) is ~3.6× slower than a concrete family**
  (ADR-014) — prefer a concrete `Int32`/`Float64`.

---

## ★ 5. Path-n learnings — the consolidated record

This is the heart of the document: one row per perf-investigation path, distilled
so the `path-*` proposal docs can be deleted without losing the conclusion. The
recurring theme: **two bottlenecks in two programs** — `interp` is *call-bound*,
RAPTOR is *`AnyVal`-read-bound* — and the cost is always *work per operation*
(reads, calls, materialization), never allocation/reclamation itself.

### The big closed-negatives (do not re-try these)

| Path | Tried | Measured | Verdict | WHY |
|------|-------|----------|---------|-----|
| **7 — tracing GC** | Replace RC with generational tracing GC to make allocation cheap | `LIN_NO_RC` ceiling (entire allocator+RC as no-ops): **0.48 s vs 0.408 s = NO speedup**; RAPTOR ~1.0× all phases despite textbook GC-bait retention (32.9 GB allocated, 0.039 retention, 96% dying young) | **CLOSED-NEGATIVE** | A GC can't recover a cost that deleting the *entire* heap+RC subsystem doesn't recover — the cost is work-per-allocation (reads + calls), which GC doesn't touch. **No workload is alloc-bound.** Revisit only for correctness (RC-UAF), never perf. |
| **9 — end-to-end packed records** | Pack heap-field records all the way (loader→map→read) so RAPTOR's 630 M linear scans become const-offset loads | Three independent agents built digest-correct end-to-end typed RAPTOR: PREP 7.7 s→27.2 s (**3.5× slower**), GROUP 19.9 s→36.2 s (**1.82×**), RANGE 59.4 s→105.3 s (**1.77×**) | **CLOSED-NEGATIVE as a flow-sensitive oracle → re-approached and RESOLVED by the representation reset (§5.6)** | The cost is **representation-boundary materialization, not field reads.** Each packing fix repaired a bug a prior packing fix introduced — "fix-for-a-fix all the way down" — *because* it tried to reconcile packed-vs-boxed at compile time. The **reset (§5.6)** deletes that reconciliation: representation is type-determined (a record is *always* packed; the dynamic case is runtime-tagged `TAG_RECORD`/`AnyVal`). That landed the architecture — but the honest re-measure (§5.6) shows it lands at **parity**, because representation is ≤4% of RAPTOR; the real lever is the call/value axis. |
| **5 — value records** | Make fixed-key records inline values (no header/shell RC), claimed semantics-preserving | Falsifying test on master: `val b=a; a["state"]=99; b["state"]` → **99** | **CLOSED-NEGATIVE (premise falsified)** | Records are observably-mutable **reference** types; value semantics is a *breaking* change, not a free representation swap. Cost diagnosis was right; the "non-breaking" framing was wrong. The live form is Path 1 (packed *representation*, not value *semantics*). |
| **2 — inline caches / hidden classes** | Shape ids + per-site inline cache for `AnyVal` field offset resolution | **99.56% cache hit rate** (656.6 M/659.5 M); but RAPTOR GROUP −3.3%, RANGE +3.8% slower, interp +2.5% slower — **net wash-to-loss** | **CLOSED-NEGATIVE (built, sound, gated off)** | The IC mechanism works perfectly, but it optimizes the *cheapest* part. The real per-read cost is the wrapper (key-intern + unbox + tag-dispatch + owning clone), not offset resolution. The cheap corollary is to use `{String:T}` → `lin_map_get` instead. |
| **8 Tier-1 — bitcode runtime** | Compile runtime to bitcode + `alwaysinline` so box/unbox can cancel | Spike: **<2%** (interp −0.6%, object_access −1.8%); box/unbox pairs do **not** cancel | **Dead-end alone** | The *consumer* (indirect closure call / `lin_tagged_arith` / `lin_object_get`) stays opaque, so the box never meets its unbox. Inline the consumer (Tier 2/3) first; Tier 1 last. Reversed the path-8 sequencing. |
| **8 Tier-3 — named-call devirt** | Devirtualize known/named calls | Named calls are **already** direct; interp hot path 100% direct; devirtualizable population ~0 | **Dead-end** | The lever is *lambda-set*-shaped (callback sites *inside* stdlib combinator bodies), not named-call devirt. |
| **3 — inferred arenas (full)** | Whole region inference: bump-allocate scoped graphs, suppress RC, bulk-free | Foundation (escape analysis) proven live; full arena **not attempted**; borrow prototype returned **wrong values** | **Deferred (soundness risk)** | Multi-week with high region-drop-UAF risk. The shippable sub-piece (B2 escape-RC elision for non-escaping heap-field records) is sound and landed; full arena isn't worth the UAF surface. |
| **6c — leaf-helper inlining** | Inline leaf helpers LLVM can't see | ~2–3% interp, **0% on fused chains** | No-win standalone | Box/unbox can't cancel while the consumer (`tagged_arith`/`object_get`) stays opaque — same opacity wall as Tier-1. |

### The wins (shipped, with the mechanism that paid)

| Path / work | What shipped | Measured | WHY it worked |
|-------------|-------------|----------|---------------|
| **1 (steps 1+2) — in-place packed-array ABI** | `length`/index/`for`/`map`/`reduce` operate on `0xFE` packed arrays without materializing to boxed `Object[]` | **~4.5×** (2.84 s→0.63 s); 0 `sealed_array_to_tagged`, 0 `lin_object_get` in IR | Killed cost #2 (whole-array materialization at combinator entry); the in-place ABI thesis validated. |
| **6 / 8 Tier-2 — combinator fusion** | `range().map().filter().reduce()` fuses to one loop; record-combinator fusion (Step 8.1) | ~3.3× (200 M: 0.817 s→0.247 s); pipeline 75 ms→27 ms (2.8×); Step 8.1 ~2.28× over 2 M records | Removes the per-element call **and** the intermediate arrays — the only lever consistent with the call-bound ceiling test. Merged `acf35a83`. |
| **6b — monomorphic dispatch** | Monomorphic dispatch for polymorphic stdlib ops | ~1.35× on length-bound loops | Direct dispatch removes one indirect hop. |
| **Wave C — lambda-set devirt (this session)** | `find`/`some`/`every` with a *named no-capture* callback: per-callback spec axis substitutes the callback param with the named fn `L`, turning the per-element boxed indirect call into a direct `@isEven(i32)` call | **2.54×** (find+some over 2 M Int32[], 200 iters: 32.6 s→12.85 s); RAPTOR IR byte-identical | Attacks the call boundary (§4) directly for the devirtualizable subset. Capturing-lambda callbacks correctly stay on the indirect path. This is the realized, narrow form of path-11's lambda-set thesis. |
| **flatMap fusion (Wave D, this session)** | flatMap fuses as a push-model loop-nest stage; empty-inner (`x=>[]`) case fuses + reclaims | byte-identical corpus | flatMap is fusable as a nested push loop, not a pull-fusion barrier. |
| **dict→Map fidelity (path-9 salvage)** | `AnyVal`-as-dict → real `{String:T}` `LinMap` | 783k reads, digest-identical | O(1) hashed lookup vs O(n) assoc-list — the cheap corollary of the path-2 finding. |
| **capturing-lambda inline + stack-overflow fix (this session)** | Admit capturing literal lambdas at the Layer-1 inline gate | ~3.9× on local-capture map/reduce microbench | Earlier revert was a *stack* overflow (per-iteration `alloca` in the loop body), not a heap leak; fixed by hoisting the scratch alloca to the entry block (`entry_block_alloca`). |
| **9C salvage — seal-propagation** | Producer/consumer seal agreement in the checker | fixed live data corruption (nested all-scalar sealed-record-array read: garbage `7 0` → correct `33 44`) | A correctness fix surfaced by the packing work; merged independently of the (negative) packing chain. |
| **Runtime alloc wins (this session)** | toString small-int cache (~33% allocs); one-pass `utf8Bytes`/`fromCodePoints`/`tryParse*` intrinsics; byte-key `lin_object_get_bytes` (no temp LinString); display stringifier into one buffer; float/decode via `write!` not `format!`; union-probe save-len/truncate not clone | per-commit allocation reductions; map_flat_scalar wall ~5.8 s→5.5 s | Eliminate per-call transient allocation in hot runtime paths. |
| **stdlib algorithmic wins (this session)** | csv scanners/trim tail-recursive (was `range().while`); `buildQuery` `string.join` not O(n²) `joinAmp`; `array.chunk` inner copy via `slice`; `object.pick` bind-once; `lin_object_eq` O(n·m)→hash-index | csv ~60× on large input; object-eq ~2.0× on 24-key records | Big-O fixes beat micro-tuning; the csv O(N²)→O(N) is the largest single win this session. |
| **loop-emitter unification (this session, cleanup)** | `emit_combinator_loop`: one counted-loop scaffold for index + packed views; `lower_while` re-expressed through it | for/map/filter/fusion byte-identical | Not a perf win itself — removes ~95% duplication so future loop work lands once. |
| **ownership-as-a-fact verifier (this session)** | `Convention{Borrow,Own,Inout}` on `LinFunction` + `LIN_OWNERSHIP_SHADOW` report-only RC-balance verifier; first per-site heuristic consumed (Index-result lifetime) | zero behaviour change; shadow CLEAN | Foundation for sound RC elision and path-10's borrowed-reads; ships as inert metadata first. |

### 5.6 The representation reset — path-9 re-approached and resolved (2026-06)

Path-9 (above) closed *negative* because it tried to recover struct speed for dynamic-context records
with a **flow-sensitive, compile-time packed-vs-boxed oracle** (`repr.rs`, ADR-062) — every generic
boundary became a materialize-or-leak seam, and each packing fix repaired a bug a prior packing fix
introduced. The **representation reset** re-approached the same goal from the opposite side and is the
project that finally closed it — not by a better oracle, but by **deleting the oracle**.

**The thesis.** A *record* and a *JSON object* had been welded into one boxed, refcounted,
**string-keyed** representation (`LinObject`), so field access was an association-list lookup and an LLVM
optimization barrier even when the field set was statically known. The fix draws three clean lines:

- **Records are flat packed sealed structs** with constant-offset field access — and keep **reference
  semantics** (`val b = a` shares; mutation through a parameter is visible). Representation is now
  **type-determined**, not inferred: a record is *always* a packed struct; there is no boxed shadow.
- **The dynamic value is `AnyVal`** (née `AnyVal`) — a **JSON-shaped** tagged union (`Null | Bool | Int* |
  Float* | String | AnyVal[] | {String:AnyVal} | <record>`) that is **runtime-tagged** (`TAG_RECORD`
  carries a sealed pointer + descriptor, modelled on `SumNode`/ADR-064) rather than reconciled by a
  compile-time oracle. It deliberately **cannot hold an opaque handle** (`Function`/`Iterator`/`Stream`/
  `Shared`/`Promise`/`TarEntry`); handle-carrying code stays statically typed. There is intentionally
  no true `Any` top type — generics `<T>` and unions cover the parametric cases.
- **Dynamic string-keyed data is a real `LinMap` hashmap** (`{String:T}`), O(1) — not a string-keyed
  object. Genuinely-dynamic runtime objects (HTTP/URL/env/error) now build `LinMap`; known-shape
  results reconstruct typed records.

**What landed (on `master`):** Stages 0–4 + 6a + the 6b runtime-producer migration. `T | Null` over a
record is a **nullable sealed pointer** (`Layout::NullableRecord`, no per-access materialize); `A | B`
is a tag + sealed payload; `match … is T` narrows to a typed pointer. `repr.rs` collapsed to a **pure
layout calculator**; the entire "path-9" problem space is deleted. **ADR-069 supersedes ADR-062.** The
compiler got *smaller*. Also shipped on this foundation: numeric **`{Int:T}` map keys** (raw-`i64`
inline keys — faster *and* smaller than string keys; SPECIFICATION.md §5.1.1).

**The honest verdict (measured, not asserted).** Typed RAPTOR is at **~parity** with the pre-reset
baseline — *not* faster. A cycle profile (rdtsc bucket counters) explains why:

| bucket | share |
|---|---|
| `lin_map_get` (string-keyed) | 9.5% |
| field lookups (`record_get_field`/`object_get`) | 3.7% |
| `tagged_eq` / alloc / box-unbox / ptr-chase | ~2% combined |
| **`tagged_arith`** | **0.0%** (typed arithmetic fully inlines) |
| **everything else (~85%)** | **the call/value axis — closure + loop dispatch, control flow** |

Representation touches **≤ ~4%** of RAPTOR, so the reset is an **architecture + simplification win at
parity**, *not* a RAPTOR speedup — and that is the correct, honest outcome. It retires `§5.6`-style
inline-array layout (the pointer-chase it targets is 0.2%) and the older "inherent PREP copy" framing
(§2.4): under pointer-backed reference arrays the regroup shares a pointer.

**Therefore the real Go-gap lever is the call/value axis** — confirmed by direct interp profiling: ~82%
of the `interp` benchmark is **object allocation + RC at call/value boundaries** (per-frame `Cursor`/
`Token` allocs, ~1000 retain/release sites), not representation, dispatch, or strings (a measured
"string slice-copy" worry proved false at 0.01%). The tractable levers there are **alloc elimination**
(stack-alloc non-escaping frames, multi-value returns) and **RC elision on hot borrows** — a separate
project from the reset, and the one that actually narrows the 80–113× interp gap to Go/Rust. (A
sealed-struct version of the `Cursor` was tried and *regressed* 9%: un-boxing is not the same as not
allocating — the alloc count is what matters.)

---

### 5.7 Memory + interp — the 2026-06 deep-dive (what worked, what was sound-but-0%, and why)

This session attacked the two open gaps from §5.6 — typed-RAPTOR peak memory (~25 GB) and the interp
call/value axis — with a fleet of file-disjoint lanes. The headline reinforces §5/§5.6: **both gaps are
allocation/materialization-bound, and that lives in *how the program is written*, not in the representation.**
Nearly every "clean" compiler-side repr/RC optimization came back **sound but ~0 %**; the wins came from
changing what the program *allocates*.

**Map attribution, corrected.** §4's 76 %-of-peak LinMap is **99.99 % materialized records**, not dictionaries
(`LIN_VKIND_STATS` census). Confirms the de-materialization direction, not a per-map tweak.

**What worked (merged):**
- **`Cursor.node` union-field sealing (lane U).** The interp's per-node `Cursor{node:<sum>, pos}` was boxed as
  a hashmap because its single-pointer union field disqualified sealing. Admitting single-pointer (`*SumNode`)
  union fields into the packed layout (`NKIND_SUMNODE`) cut the parser hot loop **1.66 M `lin_map_get`/run → 0**
  and dropped the interp leak 10×. (Distinct from §5.6's "sealed-struct Cursor regressed 9 %" — that made the
  whole record a value struct; this seals one *field* and keeps reference semantics + removes the map.)
- **Interp leak fix.** Interp leaked ~34 MB / 1.49 M allocs *per run* (a String-TCO under-release in
  `lin_string_slice`/`char_at`) → **424 B / 27 allocs** (residual = intentional string-interning).
- **LinMap `INITIAL_CAP` 8→4** (−1.4 GB, byte-identical) — the one cheap structural memory win (current value: 8; see §5.7).

**Sound but ~0 % (the pattern is the point):**

| Lever | State | Why ~0 % |
|---|---|---|
| **value-unbox** (24 B homogeneous slots / 32 B MIXED; ABI kept via a scratch ring; materializers born MIXED) | merged, neutral | dominant RAPTOR maps are heterogeneous materialized records → can't shrink. *Wins on homogeneous scalar maps* (`{_:UInt32}`/`{_:Boolean}` — the fully-typed port). |
| **0xFE inline record arrays** (compile-time; deleted by ADR-105) | merged, sound | RAPTOR builds arrays **store-then-push** (`g[k]=[]; push(g[k],…)`), incompatible with inline (push corrupts the headerless buffer). Fires only for local read-only arrays. *Unblocks once the port build-then-stores / `freeze`s.* |
| **RC-elision at Borrow calls** (Option C) | merged, sound | interp is alloc-bound, not RC-bound — 28 elided RC ops are dwarfed by `lin_map_alloc`/node. |
| **stack-alloc heap-field records** (interp-D) | branch, not merged | the interp's `Cursor`/`Token` are *returned up the parse chain* → escape the frame → 0 stack allocas in interp IR. The lever is **arena/region**, not stack. |

The recurring shape: an optimization is sound and passes every gate, but moves ~0 % because the program's data
doesn't meet its precondition (heterogeneous maps; store-then-push arrays; escaping frames). The wins need to
attack the *allocation* directly — de-materialize records (port-side), eliminate the per-node alloc (arena),
and the convergent idea, **`freeze`** (below).

**SMI — inert → enabled → dropped (a full round-trip, worth recording).** Pointer-tagged small-int inlining
(`(n<<1)|1`) was carried as "what dates-as-ints needs." Three findings killed it: (1) the merged `smi` feature
was **inert** — `lin_box_int*` never emitted immediates, so "it passes all gates" was verifying a no-op;
(2) when actually enabled it was a **whack-a-mole of consumer-guard bugs** — every `*const u8` deref must check
`is_smi_ptr`, and **"tests pass" is necessary but NOT sufficient** (an unguarded path with no test is invisible:
array-slice and regex both shipped green and segfaulted later); (3) decisively, the fully-typed RAPTOR port
stores dates as **typed `UInt32`** — unboxed record fields, raw integer map keys, scalar map values — which
**never call `lin_box_int`**, SMI's only target. SMI fires *zero times* on the real workload. Stripped from
master (−811 lines), preserved on `reference/smi`. The general lesson — a tagged-pointer scheme with scattered
consumer guards is fragile by construction — also gates **inline SSO** (its design agent independently flagged
the same surface).

**Process lessons (cost real time):**
- **Agent self-reports are not trustworthy.** Lanes self-reported "820/0, mergeable" with real regressions (a
  4-RAPTOR-query break; an all-scalar stack-residence regression; the SMI guard bugs). Re-run every gate.
- **Stale / feature-mixed incremental builds give *flaky* failures.** Interleaving `--features`/ASan builds in
  a worktree produced phantom "2 failed" that vanished after `cargo clean` — which led to chasing non-bugs
  *and* nearly dismissing a real one as "stale." Rule: `cargo build --workspace` first, then test; `cargo
  clean` between feature states.

**The convergent direction — `freeze` as a repack primitive (MERGED `46cc61f7`).** RAPTOR's `Trip[]` can't go
0xFE at compile time because it's store-then-push — but `frozen(v)` is the missing *signal*: build naturally
with `push`, then `freeze` when done. `frozen()` already deep-immortalizes (RC-suppresses) the graph; it now
also **repacks 0xFD pointer-spine record arrays → 0xFE inline** (allocate a headerless buffer, copy payloads,
swap `elem_tag→0xFE`, free the old spine — sound because the frozen contract forbids post-freeze mutation).
One user-driven primitive unifies inline-layout + RC-elimination, sidestepping the store-then-push hazard by
construction. **This is the lever for the typed-port memory gap** — `frozen(...)` the loadGTFS return and the
`Trip[]`/`StopTime[]` arrays go inline (~48 B/record saved). A `std/arena` bump-allocator (`arena.build(thunk)`
→ thread-local bump-alloc with immortal-RC) was also prototyped but **not merged**. The measurement: a full
arena would save **~15–18 % / 3.5–4.2 GB** of the 23 GB by removing the 16 B malloc header per object — but
**representation is the bigger lever, not the arena**: 0xFE (now freeze-only)/columnar (deleted, ADR-105)/freeze-repack remove the *objects*, the
arena only removes their per-object *tax* (Node holds the same data in 2–4 GB, a 6–10× gap that dwarfs the
arena's 17 %). And `frozen` already delivers the arena's RC-churn-elimination subset for free, with zero new
machinery. So `frozen` covers the shippable program-lifetime case; the bump-arena spike is parked on
`explore/arena` as a complementary follow-up *after* representation, not before.

**[DELETED by ADR-105 — historical note] Columnar (struct-of-arrays) record arrays (MERGED `20876032`).** Beyond 0xFE's array-of-structs: a `0xFC`
columnar array stores each field in its own contiguous buffer (`dep[]`, `arr[]`, `stop[]`) instead of
interleaved records. The win is **field-at-a-time scans** — RAPTOR's hot loop scans `trip.dep` across all
trips of a route, and on AoS (0xFE, stride 24 B) each cache line loads ~2–3 elements with the unused `arr`/
`stop` fields, ≈3× wasted bandwidth; SoA loads only `dep`. Escape-analysis-gated like 0xFE (read-only,
non-aliased), field-get = two-ptr-load + GEP + scalar-load. Verified sound + RAPTOR-digest-exact. **But it
fires on nothing today** (RAPTOR's arrays are store-then-push → 0xFD; no benchmark opts in) — Phase-2
(push-scatter fusion) + Phase-3 (`@columnar` on the port's `Trip` type) + a field-scan measurement remain.

**Honest scoreboard for the memory work.** value-unbox, 0xFE, freeze-repack, and columnar (**since deleted**, as was the compile-time 0xFE inline flag; ADR-105) were all **merged,
verified, and neutral** — but they **fire on nothing in the current benchmarks** (RAPTOR calls `frozen()` 0
times; produces 0 columnar arrays). They are *enabling infrastructure*; their measured impact is **0 until the
typed port uses `frozen()` + build-then-store**. The only *measured* perf wins this session are on interp
(Cursor-sealing 1.66 M map_gets→0; leak fix 34 MB→424 B). The decisive next experiment is getting
`lin-manually-typed` compiling and measured with `frozen()` applied — that tells us whether this infrastructure
actually closes the 25 GB gap, and it's the natural test because that one change exercises value-unbox +
freeze-repack + RC-suppression at once.

**Parked / decided (2026-06):**
- **interp-D (stack-alloc heap-field records)** — sound but 0%: the interp's `Cursor`/`Token` are returned up
  the parse chain (escape the frame), so 0 stack allocas fire. The interp alloc lever is arena/region (those
  records are parse-lifetime), i.e. the `freeze`/region direction — not stack. On `explore/interpd`, not pursuing.
- **inline SSO** (`explore/sso`, design + spike only) — ≤15 B strings inline in the value word, eliminating the
  alloc for the ≤7 B strings that are 100 % of interp/dijkstra hot strings. **Deferred behind the value-record
  repr reset**: same "guard every consumer" fragility as SMI (every `LinString` consumer must branch
  inline-vs-heap), and it tangles with the string-field layout inside sealed structs.
- **mimalloc default allocator** — left **opt-in (default-off)**. It's ~10 % RSS but **−3–5 % wall-clock** and a
  build dependency, and Wave M proved it does NOT fix the RAPTOR peak (glibc ≈ arena-max ≈ mimalloc at peak —
  the 25 GB is genuinely live, not fragmentation). Not worth flipping for a memory-for-speed trade that doesn't
  even address the real problem.
- **SMI** — dropped/stripped (above); on `reference/smi`. **Header compaction 24→16 B**, **B2 tag-walker
  unification** — won't-do (subsumed / low-value). **#8 Float32 sealed size divergence** — fixed (`NKIND_FLOAT32`).

**Still-open ideas (unscoped):** multi-core parallel RAPTOR queries (the 24 GROUP + 5 RANGE queries are
independent — fan out via the existing worker/async; speed not memory); broaden the benchmark suite beyond
RAPTOR (dijkstra/pipeline/parallel cells) with CI regression tracking.

---

### 5.8 The 2026-06-21 session — the data layer is EXHAUSTED; the gap is the call/value axis (DEFINITIVE)

> **⚠ SUPERSEDED IN PART by §5.9 (2026-06-22).** This section's headline — "data layer exhausted,
> ≤16 %, do not propose data-layer tweaks again" — and its cycle attribution were based on a **debug
> rdtsc profile** and **debug-runtime A/B**, which (per the §2 banner) inflate runtime-call costs and
> mis-rank wall-time. Re-measured in **release**, a *data-layer* change — caching the string hash so
> string-keyed `map_get`/`map_set` skip re-hashing — cut RAPTOR **−25 %** (the single biggest lever
> found), and a combined fix landed **−29 %**. The "9.5 % map_get" / "85 % call-value" split below is
> a debug artifact; the string-key map work was the dominant *wall* cost. The §5.8 *mechanisms*
> (representation reset, keep-packed, etc.) remain correct and merged; only the "exhausted /
> data-layer-is-hopeless" *conclusion* is wrong. See §5.9.

This session removed, one at a time, **every** remaining data/representation-layer cost on RAPTOR — and
*also* copied the Go port's data design — and **none of it moved the wall clock** (~82–91 s throughout,
all digest-exact `group=26203913 range=773022892 journeys=139`). That is not a string of failures; taken
together it is **proof**, and it closes the question of where the Go gap lives.

**Why removing real costs changes nothing — the authoritative attribution.** The §5.6 rdtsc *cycle*
profile is the wall-time truth; callgrind *instruction* counts mislead here (cheap pipelined arithmetic
shows large instruction share but tiny cycle share). Cycle shares: `lin_map_get` 9.5%, field lookups 3.7%,
alloc/box-unbox/ptr-chase/`tagged_eq` ~2%, typed arithmetic 0% — **≤ ~16% total.** The other **~85% is the
call/value axis: closure + loop dispatch, control flow** (plus Lin's per-iteration safe-access null/bounds/
union checks that Go does not pay). Map probes are 9.5%, representation ≤4%. So no data-layer lever can
exceed single digits, and each one we shipped lands exactly there.

**The wins that shipped this session (all merged, digest-exact, `cargo test --workspace` green — and all
≤ single-digit %, confirming the ≤16% ceiling):**

| Commit | Change | Measured |
|--------|--------|----------|
| `d2bf74c6` | **fix(codegen): NullableRecord vs null compared its refcount byte as a tag.** A `T \| Null` record (raw struct ptr or null, e.g. `getTrip`'s `Trip \| Null`) compared via `lin_tagged_eq`, which reads the first byte as a `TaggedVal` tag — but a `NullableRecord` is a raw struct pointer, so it read the struct's **refcount**. A `frozen()` record's rc is `IMMORTAL_RC = 0x80000000`, whose low byte `0x00 == TAG_NULL`, so `trip != null` wrongly returned false → the scan never boarded a frozen trip → 0 journeys. **Latent soundness bug for ANY `T\|Null` record whose rc low-byte collides with a tag.** Fix: lower `NullableRecord` Eq/NotEq to a pointer-null check / null-guarded boxing, not `lin_tagged_eq`. | correctness keystone |
| `8bd68e34` | `lin_rc_release` was missing the `IMMORTAL_RC` guard that `lin_rc_retain`/`lin_sealed_release` have — a frozen array/object released via that path drifted out of immortal range → eventual UAF. | latent UAF closed |
| `ae9b0775` | The `LITERAL_CACHE` (string-literal intern) used SipHash; swapped to an FxHash-style mix. callgrind put `lin_string_literal` at ~13–19% of *instructions* (~453 M calls/run). | **PREP ~12%, total ~5%** |
| `531ec933` | Emit each string literal as a constant immortal `LinString` global in rodata (matching `#[repr(C)] LinString`); use a pointer to it — eliminates the `lin_string_literal` runtime call entirely. Needs a `freeze_string` guard (`rc < IMMORTAL_RC` before writing — rodata is read-only). Supersedes the fast-hasher path. | **PREP ~13%, total ~4%** |
| `9b722eb1` | **keep records PACKED into mixed-union value slots (`TAG_RECORD`).** RAPTOR's `setTrip` (~623 M iters) stored `[trip,…]` into a `Connection \| Transfer` union value via the `is_union_type` coerce arm, which O(n) `sealed_materialize_to_map`-ed the **whole Trip graph per iteration** (~3 `lin_map_alloc` + ~12 `lin_box_*` + ~12 `lin_map_set`). Route it through O(1) `lin_box_record` (`TAG_RECORD`), gated by `union_keep_packed_record_safe` (fires only when every object-shaped variant is a sealed record and no read-back reads it as a raw `LinMap*`). `setTrip` materialization 42→0 refs. | **WALL-NEUTRAL + RSS-NEUTRAL** |

The last row is the clincher: deleting the single biggest per-iteration instruction *and* allocation cost
in the hottest loop in the program moved **neither the clock nor peak RSS** (~82 s and ~6.4 GB either way).
That is only possible if the CPU was stalled elsewhere — the call/value axis — the whole time.

**Closed experiments (do not re-run):**
- **"Copy the Go data approach."** Go does NOT int-index — it uses string-keyed maps too
  (`Interchange = map[StopID]Time`, inline scalar values), and Lin already matches that model
  (value-unbox makes Lin's `{StopId:Time}` slots inline; `bestArrival` reads with no unbox). The one
  structural difference is that Go's `Connection` is a single struct with a nullable `Transfer` field
  (`IsTransfer() = Transfer != nil`), not a `Connection | Transfer` union. Collapsing the Lin union into
  one nullable-field record (the faithful Go shape) was digest-exact and tests-green but **wall-NEUTRAL
  (82 s)** and re-introduced the materialization keep-packed had removed → **discarded.** Data layout is
  not the differentiator.
- **Multi-core parallel queries** (the §5.7 "still-open idea"). The 24 GROUP + 5 RANGE queries are
  independent; fanning them across `async`/workers (128 cores) over the `frozen()`-shared index gave
  **GROUP 19 s→0.87 s (22×), total ~91 s→~31 s (~3×), digest-exact** — the ONLY large speedup found.
  BUT: it needs the whole query graph `frozen()` (else cross-thread non-atomic RC corrupts the heap), and
  a 20-run hardening pass showed **15/20** — a real intermittent cross-thread race, not production-ready.
  And it parallelizes only the Lin bench while the other ports run sequentially, so it breaks the
  like-for-like cross-language comparison. **Declined for benchmark fairness + race-robustness**; recorded
  as the genuine but off-table lever.
- **`frozen()` on the RAPTOR index.** Perf-neutral (§5.7 said so; re-confirmed). Surfaced + fixed two real
  `frozen()` crash bugs along the way (int-keyed map keys deref'd as `LinString*` → segfault; the 0xFD→0xFE
  repack freed *shared* element shells → heap corruption) and the `d2bf74c6` keystone above.

**What it would actually take to close the Go gap (the lever is the EXECUTION MODEL, not the data layer):**
1. **The combinator loop-flattening is ALREADY done** (re-measured 2026-06-22 — see the update below). The
   RAPTOR hot loop `range(a,b).for(pi => …)` — a *capturing* literal lambda over mutable `var`s, outer `val`s,
   and params — already inlines its whole body into a flat native loop (`for_header`/`for_body`/`for_latch`,
   no closure alloc, no per-element indirect dispatch), verified by reading the emitted IR. The per-stop
   helpers (`previousArrival`/`bestArrival`/`setTrip`/`getTrip`) are *direct* monomorphic calls, not indirect
   dispatch. So the loop is **already structurally flat**; what remains un-folded is the **boxed value
   representation crossing those direct call boundaries** (e.g. a `Trip | Null` return materializing a record)
   + RC churn + the per-iteration safe-access null/bounds/union checks. That is exactly why LTO/cross-module
   inlining showed **no speedup** — the calls were never the overhead. The genuinely-remaining execution-model
   lever is *not* "flatten the scan" (done) but **eliminating the per-iteration boxed-value/RC/safe-access work
   inside the already-flat loop** — value-flowing across call boundaries unboxed, and proving away the safe
   checks — which is a harder, narrower frontier than "monomorphize + flatten" implied.
2. **A JIT** (the V8 route) — keep full dynamism, specialize map/field/closure access at runtime. A
   different backend, multi-quarter.
3. Int-indexed contiguous arrays (cache-friendly, no hashing) — but per the cycle profile this only attacks
   the 9.5% map bucket, and it changes the data model the other ports share (off-table for fairness).

**Update (2026-06-22) — the loop-flattening is already implemented; one narrow detector gap remains.**
Acting on lever #1 above, the first step was to *verify* the premise rather than assume it. Reproducing the
exact hot-loop shape (a `range().for` whose capturing lambda mutates `var`s and calls direct helpers) and
reading the unoptimized IR showed the lambda body is **already spliced inline into a flat counted loop** — the
"whole-program monomorphization + loop-flattening" frontier as stated is, for this shape, **already done**
(mature combinator inline/devirt/fusion machinery: ADR-044 literal-lambda inline, the capturing-lambda inline
gate, Wave C/D devirt+fusion). This *confirms* the §5.8 thesis from the other direction: with the loop already
flat and the calls already direct, the residual gap can only be the value-representation/RC/safe-access work
inside it — not loop structure. The honest correction to lever #1: the flattening is shipped; do not scope a
project to "make the scan a flat loop."

The IR did expose **one real, un-flattened thing** — a narrow detector gap, not a general frontier:
`range(a,b).for(f)` is *supposed* to fuse into a native `i32` register-counter loop (`lower_range_for`), but
the detector `range_for_bounds` only recognises the `range` callee via `intrinsic_slots`/`import_fn_slots` —
and after monomorphization the 2-arg `range` (a thin `lin_range` wrapper) is a **rehomed `global_fn_slots`
spec** (`std_iter_range$Int32_Int32_NN`) that neither bucket holds. So fusion **silently never fires in real
code** (even trivial `range(0,10).for(print)`): every range loop iterates a heap-materialised *tagged* array
with per-element `lin_array_get_tagged` + `lin_unbox_int32` instead of a flat counter — including RAPTOR's
hottest inner loop. The *same* `global_fn_slots` gap exists in a second detector, `is_provably_flat_producer`
(an explicit `// not a flat producer we trust here` no-op), which de-optimises the element reads of **every
lambda-free producer spec** — empirically `range`, `range`-with-step, `arrayAllocate`, `arrayAllocateFilled`
all iterate via tagged-get+unbox; only literal-array + lambda combinators (`[…].map(f)`, which inline to
intrinsics) stay flat. The fix is mechanical and sound — consult the existing `spec_origins`-gated
`combinator_spec_slots` tag (already used for `flatMap`/`some`/`every`/`find`) for the `global_fn_slots` case
in both detectors. **In flight on `perf/range-for-fusion-fix`; RAPTOR wall + digest measurement pending.**
Honest expectation, set by this whole campaign: counter-fusion deletes a heap alloc and the per-iteration
index box/unbox and lets LLVM see a real induction variable — but the *value* work in the loop body is
untouched, so per the ≤16% data-layer ceiling and the keep-packed wall-neutral result it **may well land
wall-neutral on RAPTOR too**. It is worth shipping regardless (it changes the loop's fundamental shape and is
a clean general win for all range loops), and its RAPTOR delta is one more direct probe of the call/value
ceiling.

**Bottom line.** The data-layer optimization well is **dry**: representation, allocation, RC, GC,
materialization, literals, hashing, map-value-boxing, and Go-style data layout are all measured ≤ ~16% and
individually wall-neutral. Closing the 4–5× gap is an **execution-model project** — and (per the 2026-06-22
update) *not* "flatten the scan", which is already done: it is **unboxing values across the already-direct
call boundaries + eliding the per-iteration safe-access checks** in the already-flat hot loop, or a JIT.
Not another patch. Do not propose data-layer tweaks as the RAPTOR speedup again.

---

### 5.9 The "take-five" campaign (2026-06-22) — debug fooled us, release found the real lever (RAPTOR −29 %)

This is the consolidated record of the `project-performance-take-five.md` campaign (that doc is now
deleted; everything load-bearing is here). It set out to close the "call/value axis" §5.8 named, ran
14 lanes via parallel agents, **failed on a measurement mistake, then succeeded once measured
correctly** — and in doing so overturned §5.8's "data layer is exhausted" verdict.

**Act 1 — the debug-measurement mistake.** 14 lanes (internalization, bounds-check elision + IRCE,
RC-op inlining, `map_get` inlining, `alwaysinline`, devirt generalization, LSS-v1, scalar-CPR,
bitcode-runtime, PGO wiring) were built, verified, and A/B'd — all with `target/debug/lin`. The debug
runtime (unoptimized `liblin_runtime.a`) makes runtime-calls ~8× costlier, so the "inline/elide a
runtime-call" lanes looked huge: "wave-2" measured a stable **−18 % on RAPTOR**. Re-measured in
**release** (release compiler + release runtime, the `compare.sh` configuration), that −18 % was a
**+2.5 % regression** — the debug A/B had measured a cost profile that does not exist in production.
The release per-phase chain (min, same-batch): pre-campaign 80 s → batch-1 (internalization/devirt/
entries) **77 s (−4 %, a genuine win)** → +wave-2 **81 s (+5 %, wipes it)** → +phase-2 **82 s**. The
"inline a cheap release-runtime op" lanes (`alwaysinline`, RC-inline, `map_get`-inline) removed the
*call*, not the *work*, and their added code slightly regressed release.

**Act 2 — profile in release, find the truth.** `perf` is unavailable in this container (no
`CAP_PERFMON`) and `valgrind` SIGILLs on the AVX-512 codegen, so the release binary was profiled with
a **sudo-gdb stack-sampler** (300 samples). Self-time, with the IR confirming each:

| release self-time | bucket | mechanism |
|---|--:|---|
| **~30 %** | string-keyed map work | `lin_map_get`/`lin_map_set` + `lin_string_eq` + `memcmp` (every probe hashes a `StopId`/`RouteId` string and compares string keys) |
| **~40 %** | algorithm in **boxed-closure wrappers** | `std_iter_whileLoop` (the dominant loop) calls its body via an **indirect `call ptr %fnp`** from a heap closure, boxed-`bool` return unboxed per iteration, per-iter `lin_closure_release` |
| **~11 %** | RC | `retain_sealed_payload_fields`, releases, `tagged_clone` |
| **~10 %** | allocation + `getTrip` record materialization | `_int_malloc`, `lin_sealed_alloc` |

**Act 3 — fix it, measured in release from the start.** Three lanes, each targeting a profiled
hotspot, baseline `c46e2379`, same-batch, min of 3, digest-exact:

| lever | what | release RAPTOR | Δ |
|---|---|--:|--:|
| baseline | — | 76 s | — |
| **STR-KEY** | cache the FNV-1a hash in the `LinString` header; codegen loads it, skips re-hash + hash-gates `memcmp` | **57 s** | **−25 %** |
| CLOS-DEVIRT | inline the boxed `while(() => …)` loop into a direct loop (no `std_iter_whileLoop`, no indirect call) | 75 s | −1 % |
| REC-CPR | `is T` on a `Record \| Null` → pointer-null check, not box + `lin_matches_schema` | 75 s | −1 % |
| **COMBO** | all three | **54 s** | **−29 %** |

Cross-language (release, same machine, digest-exact `26203913/773022892/139`): **Go ~18.7 s, Node
~29.4 s, Lin 76 s → 54 s** — the gap closes **4.1×→2.9× vs Go and 2.6×→1.8× vs Node.** (Go/Node use
string-keyed maps too, so the cached-hash win is like-for-like.)

**The two findings that matter:**

1. **Self-time ≠ wall-time lever — and it inverted the priority.** The boxed-closure dispatch was
   **40 % of self-time** but removing it bought **−1 % wall** (the indirect call is well-predicted and
   overlaps memory stalls). String-key map work was **30 % of self-time** but cutting it bought
   **−25 % wall** (the hash + `string_eq` *serializes* the hot loop). Where the PC sits is not where
   the wall-time is. This is also why §5.8's debug "inline `map_get`" (RT.2c) was neutral — it removed
   the call; STR-KEY removed the **work**.

2. **§5.8's "data layer is exhausted" was wrong, for the §2 reason.** A data-layer change (string-key
   hashing) was the **single biggest releasable lever (−25 %)**. §5.8's debug rdtsc profile ranked
   `map_get` at 9.5 % and declared the data layer dead; release ranks it first. Do **not** trust the
   "≤16 % / call-value-axis-only" framing — it was a debug artifact.

**Durable process lessons (the campaign's real ROI):**
- **All perf A/B must be release** (release compiler **and** release runtime). Debug inverts the
  signal for anything touching runtime-call overhead. (§2 banner.)
- **Differential stdout probes** (compile+run the same program on master vs the change, diff output)
  caught **three soundness bugs** that green test suites + RC-verify + ASan all missed — all in `is`/
  null fast-path lowering: (a) `is`-elision used `is_compatible`, treating `Int32`→`Int64`/`Float64`
  as widening-compatible, so `(x:Int32) is Int64` folded to `true`; (b) `is T` on `R | Null` lowered
  to a pure non-null check, so `(Trip|Null) is Other` reported a non-null `Trip` as `Other`. `is`/
  narrowing fast paths are a soundness minefield — keep a permanent `is`-on-`T|Null` differential.
- **Build the integration; never trust a clean cherry-pick.** Two lanes with zero textual conflict
  failed to compile together (one added an IR struct field the other's new sites didn't set).
- **Same-batch interleaved, min of ≥3.** Cross-batch single-pair comparisons at RAPTOR's noise floor
  (~7 % debug / ~1 % release) produced two false-regression alarms (machine drift, e.g. the recorded
  a537b8c8 interp 94 ms measured 107 ms on a busier day for the *identical* commit).
- **Agent self-reports are not trustworthy** (cf. §5.7): every lane self-reported green; the orchestrator
  re-ran every gate and the differential, which is what caught the soundness bugs.

---

### 5.10 The 2026-06-23 session — records aren't maps; the wall is reference-record memory latency

Continuing §5.9's RAPTOR work (which ended at 54 s), this session merged one more real lever
(RC-ELIDE, −9 %), a batch of correctness + general-quality changes, and — driven by the question
"*why* is Lin still ~2.5× Go" — produced the **definitive structural diagnosis** of the residual gap.

**Merged (master, release-verified, digest-exact `26203913/773022892/139`):**

| change | effect | mechanism |
|---|--:|---|
| **RC-ELIDE** | **−9 %** (54→49 s) | de-materialize *view-only* sealed-array element binds (`val s = arr[i]` used only for field reads → borrowed const-offset reads, no `lin_sealed_alloc`/`retain_sealed_payload_fields`). The one real perf win — removes *serializing work*, like §5.9's STR-KEY. |
| SwissTable | general; RAPTOR-neutral | control-byte (h2) probe for `LinMap`, Go-grade map quality. ~17 % on a hot small-map microbench; **0 % on RAPTOR** (cold random-slot miss, not probe length). |
| utf8-fast | ~2 % LOAD | drop the per-CSV-field `from_utf8_lossy` double-alloc (2→1 alloc/field). |
| SEAL-FIELD | **correctness** | `m[k]["field"]` on `{String:Record}` returned **null** (NullableRecord map-value field read mis-lowered) → offset `FieldGet`. |
| coerce-fin | **correctness** | `coerce_if_branch` concrete-concrete arm leaked a ref on narrowed-union `if`-branch results (`owned=false` → orphaned retain → u32 wrap → UAF at scale). |
| BOUND-ELEM | neutral, cleaner | escaping sealed-array element field reads → offset (getTrip `map_get` 48→28). |
| FROZEN-RC | neutral, sound | immortal early-out in `retain_sealed_payload_fields` — skip the deep RC walk for frozen graphs. |
| stride-spec | general | fused `arr[i]["heapField"]` → inlined `SealedArrayFieldGet` instead of materialize. |

**The structural diagnosis (the session's real output).** The recurring question — *are records secretly
maps?* — was **answered no, by direct IR probing.** Typed-record field access compiles to a constant-offset
load for **direct, param, fused, and view-only** binds (all 0 `map_get`). The `map_get` fallbacks were two
**narrow boundary cases** — a record retrieved from a map (`m[k]["f"]`) and an *escaping* bound element
(`val e=arr[i]; …; saved=e`) — both now fixed. Records and maps share `Type::Object{sealed}` at the type
level, but the *representation* is already right: sealed records are packed structs with offset access; the
remaining `map_get`s in RAPTOR are *genuine collection lookups* (`{StopId:V}` maps).

**So the Go gap is the DATA LAYOUT, not the access mechanism.** Records are **reference types stored as
0xFD pointer-spines** — a `Trip[]` is an array of pointers to separately-heap-allocated `Trip`s scattered
across the heap; Go uses inline value structs (`[]Trip`, contiguous). getTrip's backward scan pointer-chases
a cache-missing struct per element. `frozen()` **does** de-scatter at runtime (measured:
`repacked_0xfd_arrays=242744`, `freed_struct_shells=2372709` — the trip data physically becomes 0xFE
contiguous) — **but codegen can't exploit it**: `repr.rs:599/638/654` stamp every map-/field-read array
`inline:false`, so element access is a **per-element runtime call** (`lin_sealed_array_elem_ptr` /
`lin_array_get_tagged`), not an inlined `base + i*elem_stride` loop the CPU can stride/prefetch.

**Every access-mechanism lever is wall-neutral — proof, from ~8 angles.** SwissTable, INTERN, typed-get,
SEAL-FIELD, BOUND-ELEM (getTrip 48→28 `map_get`), reduce-devirt, getTrip-hoist, FROZEN-RC, stride-spec are
**all wall-neutral on RAPTOR.** Eliminating 20 `map_get`s from the hottest function moved the clock **0 %**.
The `map_get`/RC machinery is *overlapped* with the cache-miss load of the scattered data; the load is the
cost. The only levers that ever moved the wall (RC-ELIDE here, STR-KEY/CLOS combo in §5.9) removed
*serializing work + allocations*. This **refines §5.8/§5.9**: not "data layer exhausted" (§5.8, wrong) nor
"string-key hashing" alone (§5.9), but specifically **memory latency on heap-scattered reference records** —
the layout, the one axis left untouched.

**The lever that hits it — and why it's hard.** `lazy-materialize-at-escape`: keep an escaping bound element
a *borrowed view* (offset reads), materialize the copy only at the escape site (N reads + 1 copy, not N
copies). A microbench isolates it: an escaping scan = 4 s, the same scan view-only = ~0 s; a port proxy
(store the *index*, re-read once) gave RAPTOR **GROUP −4.3 %, digest-exact** — RC-ELIDE-shaped, the first
non-neutral signal since RC-ELIDE. **But the sound compiler realization is a UAF minefield** — two agent
attempts (a `bench.lin` build-panic, then a runtime segfault in PREP): borrowing array elements across a
loop with conditional escape is exactly the use-after-free class. **The safe form needs
records-as-value-types-stored-inline** (the §5.6 representation-reset direction), not a point
borrow-across-escape pass. Shelved on `take5/lazymat*`.

**Conclusion / the fork.** The per-op levers are exhausted (all neutral); the next real RAPTOR gain is the
**value-struct inline layout** — `frozen()` already produces the contiguous runtime buffer; what's missing
is codegen *striding* it (a static `frozen`/0xFE type so the scan emits an inlined `base+i*stride` loop, not
per-element calls). That is the reset campaign (records = value types), a deliberate larger effort — or
accept the **~2.5× Go floor** as the cost of reference-record semantics. Either way the point-lever well for
RAPTOR is dry. Arc across §5.9+§5.10: **~80 s → ~46–49 s; 4.1×→~2.5× Go, 2.6×→~1.6× Node.**

**Process lesson (now a gate).** **Seven** lanes this session passed their full unit gate (`cargo test` +
`LIN_VERIFY_RC` + ASan on small repros) but **failed on RAPTOR** — neutral-ineffective, build-panic, or
runtime-segfault. The cheap catch: **`lin build <raptor>/bench.lin` (build-only, no run)** is now a
mandatory gate for any codegen/lowering lane — it caught the lazy-mat codegen panic the unit suite missed.
(Reinforces §5.7/§5.9: "tests pass" is necessary, not sufficient; RAPTOR is the oracle.)

### 5.11 Stage 5 — locking the record-never-a-map invariant (2026-06-23)

**What was fixed.** The representation-reset campaign (Stages 1–4c, see §5.6) made it *structurally impossible* to represent a sealed record as a string-keyed `LinMap` for most call sites — but one leaf remained: `lin_sealed_any_to_tagged`'s 0xFE inline arm still built a `LinMap` per element via descriptor-walk, then stored it as `TAG_MAP`. Stage 5 fixed this last site (delegate to `sealed_elem_payload_to_record_box`, same as `lin_array_get_tagged`'s 0xFE arm) and added enforcement so no future change can silently regress.

**What changed in measured terms.** On the manually-typed RAPTOR bench (release, digest-exact `26203913/773022892/139`), `LIN_VERIFY_REPR` conversion counts show:

| site | before | after |
|---|--:|--:|
| `lin_sealed_ptr_array_to_tagged` | ~28 M | ~0 |
| `lin_sealed_any_to_tagged` | ~23 M | ~0 |
| `dynamic_to_map` + `lin_union_force_to_map` | ~0.4 M | ~2.4 M |
| **TOTAL** | **~51.9 M** | **~2.4 M (~95% reduction)** |

Wall-clock impact (release, medians):

| phase | before | after | change |
|---|--:|--:|--:|
| PREP | ~6.9 s | ~6.0 s | **−13 %** |
| GROUP | ~9.9 s | ~9.0 s | **−9 %** |
| RANGE | ~27.5 s | ~26.3 s | **−4 %** |

**Honest reconciliation with §5.10.** Section 5.10 predicted that access-mechanism fixes would be wall-neutral. This *was* a real, if modest, lever — but it belongs to a different cost class. The cost removed is *materialization allocation*: per-record `LinMap` builds (alloc + key-intern + field-insert per element). This is the same alloc-elimination class as RC-ELIDE (§5.10) and STR-KEY (§5.9), not pure access-mechanism. PREP (the construction-heavy phase) benefits most because it iterates the entire dataset and builds collections. RANGE benefits least because its bottleneck is the pointer-chasing scatter load (§5.10), not allocations.

The remaining 2.4 M conversions are legitimate: `dynamic_to_map` and `lin_union_force_to_map` are called on genuine `{String:T}` map values and `AnyVal` blobs (union display/json paths), not on records.

**The design win, independent of perf.** "A record is sometimes a map at runtime" is now impossible by construction. The type-system invariant (sealed record ↔ TAG_RECORD, dictionary ↔ TAG_MAP) is enforced at three layers: the structural fix (the last TAG_MAP-producing leaf eliminated), `debug_assert` guards in every array-converter arm (fires in debug/ASan on any regression), and the `repr_invariant_tests` CI gate (three tests covering 0xFD, 0xFE, and nested-record paths — verified live by sabotage). See ADR-088.

---

### 5.12 The 2026-06-23 (pm) session — string keys aren't the problem, *our strings* were (RAPTOR −33%)

This session reopened the RAPTOR gap with one question: **Go and Node both key their maps by string and are
fast — so "string maps are slow" is wrong. Why are *their* string lookups fast and ours weren't?** The
answer, and the three levers that followed, took the manually-typed RAPTOR bench from ~46 s → ~33 s
(**~1.76× Go, ~1.1× Node**, from 2.5×/1.6× at session start; ~80 s → ~33 s ≈ **−59%** cumulative across the
whole effort). All numbers are release, digest-exact `26203913/773022892/139`, same-batch interleaved A/B.

**The keystone — data-string interning (−22%).** Per-lookup, the three runtimes do very different work on
the *key*:
- **Go**: `string` is a weightless value `{ptr,len}` — no header, no refcount; the map hashes bytes + `memcmp`s, but carrying the key costs nothing.
- **V8**: strings are **interned** — equal strings are the *same object*, so a lookup is cached-hash + **pointer-identity** key compare (no `memcmp`), and no per-use allocation.
- **Lin (before)**: `LinString` is a heap-allocated, **refcounted, non-interned** object (literals were interned; CSV-parsed feed strings each got a fresh `lin_string_alloc`). So the map's stored key and the lookup key were *different objects with the same bytes* → `lin_string_eq`'s `a == b` fast-path missed → a **`memcmp` on every probe** (`LIN_MAP_PROFILE`: `key_eq_calls ≈ 273 M`, all matching), plus a header cache-miss and refcount traffic per use.

The fix interns feed strings at CSV-parse time (a lock-free `thread_local` table; interned entries are
immortal) so equal `StopId`/`RouteId`s become *the same object*. Then `lin_string_eq` short-circuits on
pointer identity → the 273 M `memcmp`s vanish; `string_eq`/`memcmp` left the profile entirely (was ~17% of
RANGE). **Faithful — string keys stay string keys.** GROUP 9302→7077 ms.

> **Lesson — a parked "negative" can be an implementation artifact.** A prior `experiment/string-intern`
> measured only ~3-4% and was shelved; I nearly trusted that and skipped the spike. It used a **global
> Mutex** (a lock per intern lookup) that ate the win. The lock-free `thread_local` version on the live
> baseline pays **−22%**. Re-measure shelved ideas on the current head, with a clean implementation.

**Read-only RC elision (−8-12%).** With the string cost gone, RC became the biggest RANGE category (~25%).
Extending RC-ELIDE's borrow analysis to **map-get / call results consumed read-only** (compare/arith,
non-escaping) elides the owning `CloneBox`/`Release` — keep the borrow (`lin_map_get` already returns a
borrowed `*TaggedVal`). RAPTOR clones 211→99 (−53%). GROUP 6971→6124 ms. Same UAF discipline as RC-ELIDE
(digest-exact + ASan + `LIN_VERIFY_RC`); elide only when provably read-before-mutation + non-escaping.

**Closure-devirt of reduce-into-map (−3.5%).** `getQueue`'s `markedStops.reduce({}, …)` dispatched its body
through a boxed closure per element. Inlining it (raw-ptr accumulator through a phi loop, identity-aware
`ReleaseRawIfDistinct` for the per-iteration RC) removed the indirect dispatch. **This is the same shape
that heap-corrupted RAPTOR in an earlier reduce-devirt attempt** — done soundly this time by handling the
accumulator's ownership across iterations; bench-RUN + valgrind clean.

**The grind convergence — serializing vs overlapped (the definitive cut line).** After the three wins, a
fan-out of spikes on every remaining residual returned **five straight neutrals**: per-query map seeding
(`fromKeys` fusion), LOAD (column-skip — already merged by another agent), PREP (sort-by-key — phase already
~2.8 s), box/unbox at null-check sites (§5.8), and the scan's map-writes / `map_keys` iteration. The rule is
now sharp and predictive: **a lever moves the wall iff it removes *serializing* work on the hot path**
(string `memcmp`, owning clones, indirect dispatch — all merged). **Overlapped work is wall-neutral no
matter its self-time** — allocation (~17% self-time), boxing, per-query setup, map-iteration all profile
high but sit off the critical path. This is §5.10's self-time≠wall-time, now with a clean mechanism test.

> **Measurement gotchas banked this session.** (1) The `sudo gdb` phase sampler *inflates* per-phase
> wall-ms ~2-3× (it pauses the process per sample) — its phase *ms* are unusable for phase-share claims;
> only its sample *distribution* is valid. Use un-sampled clean runs for phase shares. (2) Master moves
> under you (many concurrent agents) — a profile goes stale in minutes; re-profile on the true current head
> before scoping. My "LOAD+PREP are 57% of the wall" was wrong on both counts (stale *and* gdb-inflated);
> the truth is RANGE ≈ 60% (query-bound), as it always was.

**Two structural lanes — and both paid off.** getTrip was ~32% of RANGE, dominated by record-field reads
still lowering to `lin_map_get` instead of offset loads (keys: `RouteScanner`/`StopTime`/`Service` field
names). A diagnosis lane (`recoffset`) split the cause cleanly:

- **`RouteScanner` wouldn't seal** because its `dow: DayOfWeek` field is a **pure-IntLit union** (`0|…|6`),
  and union fields are stored as heap `TaggedVal*`, which forces the whole record unsealed → ~24 of
  getTrip's `map_get`s were scanner fields. The fix (`Type::IntUnion` — represent a small pure-IntLit union
  as an **i32 sealed scalar**, boxing to `TaggedVal*` only at generic-Union call boundaries) makes
  `RouteScanner` seal (`dow@36` becomes a 4-byte i32 slot) and turns those reads into const-offset GEPs.
  **−12% GROUP** (6139→5414, digest-exact). Contained to the type/codegen layers; the one excluded-file
  touch (`boxing.rs`) is a clean *additive* IntLit-union→`TAG_INT32` guard (flagged for repr-agent merge).
  *Map-typed fields like `tripsByRoute` were never the blocker — they seal fine as a heap ptr slot.* The
  `StopTime`/`Service` field reads are a **separate** cause (frozen-array element materialization) and
  remain the repr-agent's domain (§5.11).
- **The inner-array pointer-chase** (§5.10): `routeTrips` is a 0xFD pointer-spine array (cache-miss per
  element via a `lin_sealed_ptr_array_get_ptr` *call*). Full 0xFE inline repack is **blocked — by shared
  ownership, not heterogeneity** (`Trip` is uniform 56 B): after `frozen(tripsByRoute)`, `trips[]` +
  `sortedTrips` (from `.sort()`) still hold refs, so the rc==1 exclusivity check fails and it stays 0xFD;
  repacking would need cross-call liveness-driven RC elision. *And* a 0xFE `val trip = arr[i]` would flip a
  1-bump retain-ptr into alloc+memcpy+4-field-retain — possibly slower for a heap-heavy struct. But the
  cheap part paid: **inlining the 0xFD pointer-spine load** (kill the per-element *call*) is **−3.3% GROUP**
  (digest-exact) — the call overhead was serializing on the hot path.

So the record-offset path is partly unlocked (scanner fields now offset; the rest awaits the repr-agent),
and the full value-layout (fixed-length `T[N]` / contiguous inline) remains the deeper open lever, gated on
the ownership-at-`frozen()` problem above. End-of-session RAPTOR ≈ **30-31 s** (~1.6× Go, ≈ Node parity).

---

### 5.13 nbody — the float/global-array workload: 1319→358→319 ms (4.1×), then a memory-latency wall

The `nbody` cross-language cell (`benchmarks/compare/nbody/`, 5M-step symplectic integrator over 7
parallel global `Float64[]` arrays) started at **Lin 1319 ms vs Rust 138 / Go 210 / Node 297** — 4.4× node.
Instruction-level profiling (gdb stack-sampler, `perf` unavailable in-container) showed the hot fn
`advancePairs` was **~80 % overhead, not float math**: per pair iteration **36 RC-retain + 32 release + 28
bounds-check + 20 global-reload + 6 `set()` calls** versus only 31 float ops. The float work itself is
identical across languages (the bench binds every product to a `val` to forbid FMA), so the whole gap is
per-access overhead.

**Two general, sound wins shipped (merged to master, nbody digest `RESULT=-171605325` + RAPTOR digest
exact, `LIN_VERIFY_RC` clean):**

| change | nbody | mechanism |
|---|--:|---|
| **RC-elide read-only global array reads** | 1319→779 | a top-level immutable `val` global (in `global_val_slots`, not `global_var_slots`) holds a permanent reference; borrowing it for an element read needs no retain/release. `lower_container_base_borrowed` now emits a bare `GlobalValGet{immutable:true}` for it. Killed 36 retains/pair. |
| **`sqrt`→`llvm.sqrt.f64` intrinsic** | (−5 %) | direct calls to `lin_math_sqrt`/`abs_f64`/`floor`/`ceil` lower to the IEEE-exact LLVM intrinsic (single `sqrtsd`), not an opaque libm call — bit-identical digest, but pure/hoistable/inlinable. |
| **borrow non-escaping array args** | 779→**358** | the keystone. `set(arr,i,v)`'s `arr` param is inferred `Convention::Inout` (in-place store, never escapes); treating `Inout` as non-interfering in `rc_elide` (alongside `Borrow`) drops the retain/release on the array argument. `infer_conventions` assigns `Inout` *only* when the param provably does not escape (`escapes ⇒ Own`), so this is sound — and `rc_verify` already grouped `Borrow|Inout`. Killed the remaining 18 retains/pair. |

**Then a hard wall — four experiments, all negative, do NOT re-try on this workload:**

- **Bounds-check elision — CRUDE probe negative, SOUND pass POSITIVE (important nuance).** A crude
  "skip the OOB branch" env-probe made nbody **slower** (358→415 ms, twice) — the probe leaves the
  load structure that LLVM then schedules worse. But a *sound* forward-dataflow `bounds_elide.rs`
  pass (proves the index in-bounds, emits a clean GEP+load with no branch) landed from a **parallel
  session** (`fd6ab802` / `59123235` / `8f64f27d`) and pays **−10 %** (358→322 ms). Lesson: a crude
  probe that just deletes a branch ≠ a sound pass that proves the access and lets LLVM re-codegen.
  Don't trust a "remove the work" probe as the ceiling for a *transform* — only as the ceiling for a
  pure *deletion*.
- **`!invariant.load` on global pointer loads:** LLVM **already** hoists them via LICM (the internal
  linkage suffices); redundant, neutral.
- **Header-load hoist (TBAA / `invariant.load` on the `len`@8 / data-ptr@24 reloads):** only **−5.6 %**
  ceiling at the 358 base; and at the post-bounds-elision **319 ms base the data-ptr hoist is
  wall-NEUTRAL** — a careful **interleaved** A/B reads 319=319 (a sloppy cross-batch probe had shown a
  false −11 %, pure concurrent-load noise — the §5.9 trap, again). The header reloads profile hot but
  are stalled on the element loads, not serializing.
- **Hand-unrolling** the fixed 10-pair loop into constant-index straight-line code: **slower** (358→535) —
  the TCO loop is small and I-cache-friendly; unrolling just bloats code without folding the heap-array
  accesses.

**The diagnosis (definitive): the residual 358-vs-138 ms gap is MEMORY LATENCY, not removable overhead.**
The PC sits on the bounds/header instructions because they are *stalled waiting on the element loads*
(textbook self-time≠wall-time, cf. §5.9/§5.10) — which is why removing them is neutral-to-negative. Lin's 7
arrays are **module-global heap buffers**, so every element access is an L1 load (~34/pair × 5M); Rust keeps
the 35 doubles in **registers** (0 loads, fully unrolled), Node JITs typed-arrays. **Closing it needs
register/value residency of the arrays — but they are global mutable `val`s, so SROA/register-promotion
can't reach them.** With the parallel session's sound bounds-elision landed, master nbody is **~319 ms
(4.1× from the 1319 start, 1.07× node — 22 ms away)**, and at that base *every* remaining per-access lever
(data-ptr hoist, header hoist, `!invariant.load`, unrolling) re-confirms wall-neutral by interleaved A/B.
The only lever left is the **value/inline-array representation frontier** (§5.10/§5.12) — the same one
RAPTOR is gated on, a deliberate larger effort, not a point fix. The 22 ms gap is float-op throughput +
load latency in the dependency chain, all overlapped. Decision: **accepted at ~319 ms** rather than take on
the representation rewrite (which parallel `nbody-res-*` sessions are already exploring — that line is what
landed the bounds-elision).

**Process note:** the differential ceiling-probe discipline (an unsound env-gated "skip the work" hack,
measured before tasking an agent) caught all four negatives cheaply and prevented building a sound TBAA
pass / bounds-elision for a neutral lever. The two wins that shipped both removed *serializing* work (RC
retain/release on the hot path); everything that only touched *overlapped* work was neutral.

---

### 5.14 knucleotide — string-keyed map throughput: 216→115 ms (−47%) via map-key fusion

The `knucleotide` cell (`benchmarks/compare/knucleotide/`, slide a K=8 window over a 4 M-base DNA string,
counting each k-mer into a `{String:Int64}` map) is the deliberate counterpart to `records`: it exercises
the **string-keyed `lin_map_get` hashing path** that `records` avoids. It started at **Lin 216 ms vs
Rust 116 / Go 73 / Node 549 / Python 676** (Lin already beat the interpreters). Goal: under 150 ms.

The hot loop is `key = substring(seq,i,i+K); cur = counts[key]; counts[key] = cur==null ? 1 : cur+1`. gdb
profiling showed **~50 % is the per-window substring allocate→copy→hash→free churn** (`lin_string_free` 24 %,
`lin_string_alloc` 17 %, memcpy/release) — and with only 4^8 = 65536 distinct keys, after warmup ~99 % of
windows allocate a substring whose key already lives in the map, then free it. The remaining ~26 % is the
two map probes (get then set). **Kept the `.lin` faithful** (the header comment says the workload tests the
string-map path; int-packing the key would be cheating) — the wins are all compiler/runtime.

**Two fusion passes shipped (merged to master, `RESULT=248211949` + RAPTOR digest exact, valgrind-clean):**

| change | knucleotide | mechanism |
|---|--:|---|
| **substring→byte-slice map-key fusion** (`substr_map_fuse.rs`) | 216→159 | a substring (`lin_string_slice`) used ONLY as a `{String:_}` map key, non-escaping, is never materialized — the get/set take the source bytes directly via `lin_map_get_bytes` / `lin_map_set_bytes` (key LinString allocated only on insert). Eliminates the ~50 % alloc churn. |
| **get-then-set fusion** (`getset_map_fuse.rs`) | 159→**115** | `cur=m[k]; m[k]=f(cur)` on the same key lowers to ONE `lin_map_upsert_slot_bytes` probe (find-or-insert slot, read old, write new) instead of two hash+probes. A CFG window analysis pairs the cross-block Index/IndexSet; only flat-scalar-value maps (no RC on the value). |

**Three soundness bugs caught in review that the agents' green suites + RC-verify all missed** (each now a
regression test) — the map-lowering "silent corruption" class:
1. The substring pass only checked the `key` operand of Index/IndexSet — a substring stored as a map
   **value** (`m[k]=substring(...)`) was mis-fused (materialization skipped → empty/garbage value). Fix:
   disqualify slice temps used as object/value.
2. The get-set pass holds the **raw upsert slot pointer** across the get→set window and writes through it at
   the set; a **call** in that window can grow/realloc the same map → dangling slot → UAF. It was only
   *incidentally* safe (how the map temp is represented across a call); fix: an explicit call-guard in the
   window scan (knucleotide's window is pure null-check + i64 add, so it still fuses).
3. Both agents **skipped the RAPTOR gate** (ran the broken `lin/`+`lin-typed/` variants, not
   `lin-manually-typed`) — the soundness oracle for string-keyed maps. Verified independently + with valgrind.

**Why it worked where nbody hit a wall:** unlike nbody (irreducible memory latency on register-resident
data), knucleotide's dominant cost was *removable allocation + a redundant probe* — serializing work on the
hot path, the class that always moves the wall (§5.9/§5.10). Lin now lands between Rust and Go on this cell.
**Process note:** the agent self-report-untrusted discipline paid for itself three times here — every "all
gates pass" report had a real hole (a missed gate or a latent UAF) that only the orchestrator's independent
RAPTOR + adversarial + valgrind re-verification caught.

---

### 5.15 RAPTOR GROUP 2026-07-01 — the real lever was ALLOCATION, not the map lookups the profile showed

After the drop-Trip + dense-`routeStopIndex` refactors, the manually-typed RAPTOR **GROUP** phase (the 24
group-station queries) sat at **Lin 1881 ms vs Go 343 ms = 5.5×** (RANGE 6145 vs 1107). A gdb self-time
sampler of the GROUP-only loop (perf is locked down in-container; `sudo gdb -batch -ex bt` sampling works)
attributed **~33 % to `lin_map_get_int`** — integer-keyed hashmaps that Go stores as dense int-indexed
slices — with `getTrip` at 18 % self / 48 % inclusive and the allocator ~18 %. The obvious read was "kill the
int-keyed maps." **That read was wrong**, and correcting it is the lesson.

**Two changes shipped (both merged, release-verified, digest-exact `26203913/773022892/139`, RAPTOR suite 13/13):**

| commit | change | GROUP | mechanism |
|---|---|--:|---|
| `b5b3aa0e` | **stack-promote loop-captured scalar `var` cells** (`escape.rs`) | 1881→1197 (**−36 %***) | Lin's idiomatic loop `while(() => …)` captures its mutable `var`s by reference (ADR-012) → each is a heap `lin_alloc(4)` cell. `getTrip`'s IR showed **3 `lin_alloc(4)` per call** (`var i`/`lastFoundPosition`/`lastFound`). Relaxing the escape pass so a **flat-scalar** cell (Int/UInt/Float/Bool — no RC, so a missing `FreeCell` can't leak) promotes on the local-use signal **alone** puts them in entry-block allocas → mem2reg → registers. Fires for every hot loop (getTrip/scanRoutes/scanTransfers/getQueue). |
| `3562e955` | **dense arrays for the int-keyed scan maps** | 1197→1032 (**−14 %**) | interchange `{StopIntId:Time}`→`Time[]`, routeScanPosition `{RouteIntId:Int32}`→`Int32[]`, route queue→dense (`queueStop`/`queueSet` + a `queueOrder` insertion-order list, mirroring Go — the order is digest-load-bearing); + read `Route` fields directly instead of binding+passing the whole record to `stopTimeIndexOf` (kills a per-call `lin_sealed_alloc(48)`). Dense interchange is never null, so the defensive `?? 0` is dropped. Faithful — Go/Rust do exactly this; the ids are already `0..N-1`. |

*The −36 % figure is measured on the post-`ce6051b5` master (footpath transfers interned to int at build
time, which independently removed the scanTransfers string-hash); the pure lever-A delta on the prior base was −31 %.

**Cumulative: GROUP 1881→1029 ms (−45 %), RANGE 6145→3009 ms (−51 %); 5.5×→~3.0× Go.**

**The finding (self-time ≠ wall-time, third confirmation — cf. §5.9/§5.10).** `lin_map_get_int` was the single
biggest **self-time** bucket (33 %), yet the dense-array change that removes it bought only **−10 % alone** and,
on the messy pre-transfer base, **~+1 % on top of lever A**. The map probes were **overlapped** with the
loop-var/`getTrip` **allocations**; once lever A removes the serializing alloc traffic, the map work was already
hidden behind it. **The real GROUP lever was allocation, not the map lookups the profile pointed at.** The
dense-array change is still worth it (−14 % on the clean base, and it moves the layout toward Go's), but it is
the *second* lever, not the first — and a self-time profile again mis-ranked which one moves the wall. `routeStopIndex`
(a `{StopIntId:RoutePosition}[]` per-route inner map) remains a map — deferred.

**Process note (the diff is the gate, not the digest).** Two sonnet port-agents, briefed on a base that master had
already moved past, *both* independently rewrote the transfer path in the wrong direction (string re-interning
instead of the int endpoints). This was **invisible to the digest** — it hashes only `departureTime`/`arrivalTime`/
`legs.length()`, not leg *contents* — and passed `cargo test` (which doesn't run the `.lin` RAPTOR suite). Only
reading the diff + running the RAPTOR `.lin` unit tests (which *do* assert transfer-leg contents) caught it. And a
backgrounded `cargo test` wrapper reported "exit 0" that was the trailing `echo`'s code, masking the real `101` —
capture `$?` to a file and read the result line (§2 / the never-pipe-mask rule), every time.

---

### 5.16 RC elision for read-only borrowed FieldGet/Index results (2026-07-01)

After §5.15 landed (RAPTOR GROUP 1881→1029 ms), a gdb profile of the `getTrip` hot path showed **~19 % self-time in `lin_rc_release` calls on arrays that are loaded from frozen `timetable` fields** (`stopTimes`, `services`, `tripServiceId`). These fields are immortal (Frozen<Timetable>), but the codegen still emits a Retain when binding a FieldGet result and a Release when that binding leaves scope — a no-op increment/decrement pair on a value whose real RC is pinned at the outer scope.

**Root cause.** The RC-elision pass (`rc_elide.rs`) treated every `CallTarget::Named` call as interference (an unknown potential owner-transfer), so cross-block Retain/Release pairs around calls to `timetable.departureTime`, `timetable.arrivalOf`, etc. were never elided. Two structural gaps compounded:

1. **Cross-module convention blindness.** `elide_rc` received `&HashMap::new()` for the import module's compilation — so convention information from `timetable`'s functions (whose array params are correctly inferred `Borrow`) was invisible to `route_scanner`'s elision pass.

2. **Liveness gate over-conservative for loop bodies.** For a Retain/Release pair inside a while-loop body (`getTrip`'s inner scan), the temp is still live after the Release (the outer loop re-uses it), so the liveness last-use gate blocked elision even on a fully-clean path.

**Two fixes, both in `rc_elide.rs`:**

| Fix | Mechanism |
|---|---|
| **Cross-module Named call convention lookup** | `extract_named_conventions(module)` builds a `HashMap<String, Vec<Convention>>` from a compiled import. `Codegen` accumulates these in `import_named_convs` as imports are compiled in topological order, then passes the map to every subsequent `elide_rc` call (both import and main module). `instr_is_interference` checks the map for Named calls and returns `false` when all positions where the temp appears have `Borrow` or `Inout` convention. |
| **`path_all_borrow` liveness gate bypass** | When the complete path from Retain to Release (retain-block tail, all intermediate idom-chain blocks, release-block prefix) contains no interference, the Retain/Release is provably a no-op — no instruction creates an independent owner, so the outer reference already keeps the value alive. The inner pair is removed unconditionally, without requiring liveness `last_use`. |

**Result (6-trial medians, RAPTOR benchmark, digest-exact `group=26203913 range=773022892 journeys=139`):**

| Benchmark | Before | After | Delta |
|---|--:|--:|---:|
| GROUP | 688 ms | 654 ms | **−5.1 %** |
| RANGE | 2042 ms | 1953 ms | **−4.4 %** |

Total Retain calls removed: 7292 → 6944 (−348), of which 340 → 327 in `getTrip`. ASan clean; 988/989 tests pass (1 pre-existing UDP sandbox failure).

**Lesson (convention propagation matters at module boundaries).** The elision pass had the right shape — it inferred Borrow on array params and checked conventions on intra-module calls. But imports were compiled with `&HashMap::new()`, so the conventions never crossed the module boundary. The pattern generalises: any optimisation that keys off inferred facts must thread those facts through the compilation order, not re-derive from scratch per module.

---

### 5.17 RAPTOR GROUP 2026-07-08 — union-var boxing, arrival-row hoists; the elem-copy walk-skip is a wall-clock no-op

Fresh gdb profile at 660 ms GROUP (post-§5.16): `getTrip` 36 % self, then ~21 % of all samples in RC/boxing calls Go doesn't pay — `lin_tagged_release`/`lin_unbox_*`/`lin_tagged_clone` attributed to the scan loop, `lin_array_release` under `getTrip`, `lin_map_get_int` under `runsOn`.

**Three port commits (merged), all mirroring what the Go reference already does:**

| Change | Mechanism | Where |
|---|---|---|
| `tripIdx: UInt32 \| Null` → `Int32 = -1` sentinel | A union-typed `var` boxes on every write, unboxes on every read, and releases the old box on every reassignment — in the innermost scan loop. Go uses `int32(-1)`; the sentinel is both faster and *more* faithful. | `scanRoutes` |
| bind `service["dates"][date]` once | The exception-hit path probed the dates map twice (`if x != null then x`). | `runsOn` |
| hoist `prevArrivals` / `bestArrivals` rows | `previousArrival` re-did the boxed outer read `kArrivals[k-1]` per stop visit; Go binds the row slices once per scan. In-place element writes stay visible through the hoisted binding (records are reference types). | `scanRoutes`, `scanTransfers` |

**Result (4-round interleaved, quiet box, digest-exact):** GROUP 676 → 604 ms median (**−11 %**), RANGE 1947 → 1770 ms (**−9 %**). Cumulative campaign: GROUP 1881 → ~604 ms, 5.5× → ~1.5× Go.

**Negative result (unmerged `perf/group-borrow-v3`) — don't re-try:** `services[idx].runsOn(...)` materializes a 48-byte Service copy per reachable-trip test; its drop's per-field release walk is ~6 % of gdb *self*-time. Gating that walk on source-array immortality (flag threaded from materialize site to the same-function drop; IR-verified firing in `getTrip`) was **perf-neutral** — the release calls overlap the copy's `lin_sealed_alloc`+memcpy latency. Self-time ≠ wall-time, again (§5.9, §5.15). The copy *itself* is the remaining cost; only a borrowed-element pass (interior/spine pointer to Borrow-convention callees, with the temp's drop suppressed, runtime elem-tag dispatch, and a callee "field-reads-only" fact) can remove it. Two earlier attempts that nulled the stored `heap_desc` instead are rejected on design: a live record's header must always match its type's layout.

**Correctness fallout (fixed on master):** baselining `lin test` with the *release* lin masked a latent bug — SumDescs carried the sealed-namespace `KIND_SUMNODE_FIELD` (5) for sum-typed variant fields, and the sumnode materializer double-released map-set heap fields. Debug builds assert (`sumnode.rs:144`); release builds walked wrong descriptors silently. Both fixed in `fix(codegen)` with fail-before/pass-after regression tests; `stdlib/ examples/` is 74/74 under the **debug** lin (always baseline with debug — `debug_assert`s don't exist in release).

---

### 5.18 Nullable sum-type children (`Expr | Null`, issue #87) — baseline (2026-12-02)

`benchmarks/sum_nullable_child.lin` builds a depth-22 binary tree (4.2M leaves) and sums it through an `Expr | Null` param. When the variant children are `Expr | Null`, ADR-095 rule 4 keeps the whole sum on the boxed-union representation; with `Expr` children it is an unboxed `SumNode`. Debug `lin`, default O2:

| Children | Time | Max RSS |
|---|---|---|
| `Expr \| Null` (boxed union), before stage 0 | 9.5 s | 3.36 GB |
| `Expr \| Null` (boxed union), after stage 0 | 10.2 s | 2.96 GB |
| `Expr` (unboxed SumNode) | 1.0 s | 0.40 GB |

Stage 0 (ADR-098) fixed the RC bugs the representation change sits on (a TCO use-after-free on borrowed child args, a 32-byte leak per boxed discriminator test) and left the representation unchanged. The 0.4 GB drop is the discriminator leak (two 16-byte boxes per `is` arm test, ~8M tests); freeing them costs ~0.7 s on this run (load average ~5, so treat time as ±5%). See ADR-098 for why the value-level `NullableSumNode` layout has to land before the nullable child slot.

### 5.19 `S | Null` as a raw nullable `*SumNode` (issue #87 stage 1, ADR-099) — 2026-12-02

`benchmarks/sum_nullable_param.lin` walks an unboxed `Expr` tree (non-nullable children) through an `Expr | Null` PARAMETER. Before ADR-099 `Expr | Null` was a boxed union, so every `sumOpt(e["l"])` call materialized the child's whole subtree into a boxed map and the arms re-projected it: O(n · depth) time and allocation. Now the value is the child pointer itself (`Layout::NullableSumNode`), the `match` is a null check plus the inline tag compare, and the call passes the pointer unchanged. Debug `lin`, default O2, five sums of the tree:

| Tree | Before | After | `Expr` param (reference) |
|---|---|---|---|
| depth 14 (16K leaves) | 2.28 s, 1.02 GB | 0.00 s, 6.8 MB | — |
| depth 20 (1M leaves) | segfault at the 4 GB `ulimit -v` cap after 11.1 s | 0.29 s, 105 MB | 0.29 s, 105 MB |

The nullable walk now costs the same as the non-nullable one. Map reads (`{ String: Expr }` → `Expr | Null`) and `Expr | Null` returns take the same path: a single projection (or a pointer pass) instead of a materialize per boundary. Unchanged: `(S | Null)[]` / `S[]` elements are still stored as materialized boxes and re-projected on every read, and `benchmarks/sum_nullable_child.lin` (nullable CHILDREN, ADR-095 rule 4) still runs on the boxed union until stage 2 (done: §5.20).

### 5.20 Nullable sum children as inline `*SumNode` slots (issue #87 stage 2, ADR-100) — 2026-12-02

`benchmarks/sum_nullable_child.lin` builds a depth-22 binary tree (4.2M leaves) whose `Add` children are typed `Expr | Null`, then sums it through an `Expr | Null` parameter. Before ADR-100 the nullable child made the whole sum ineligible (ADR-095 rule 4), so every node was a boxed string-keyed map. Now a nullable child is an 8-byte slot holding a raw `*SumNode` or null, and a child read is a borrowed pointer load. Debug `lin`, default O2, `ulimit -v 4000000`:

| Variant | Time | Max RSS |
|---|---|---|
| children `Expr \| Null`, before (boxed union) | 11.7 s | 2.96 GB |
| children `Expr \| Null`, after (SumNode, nullable slots) | 0.94 s | 0.40 GB |
| children `Expr` (non-nullable SumNode, reference) | 0.97 s | 0.40 GB |

The nullable tree now costs the same as the non-nullable one. Still boxed: a variant record's own nullable alias (`type B = { "k": "b", "c": B | Null }` inside `A | B`) and `P | Null` record fields inside a variant (stage 3). An un-narrowed child read (`z["c"]` without matching the variant first) still materializes the receiver's subtree.

### 5.20 Perf regression + opportunity audit of the 2026-12-02 correctness merges

About 40 correctness PRs merged on 2026-12-02 (`git log --first-parent f15d2198..origin/master`,
41 merges), many adding retains/releases/conversions/runtime checks. This audit compares master at
`cd9182bd` against `f15d2198` (master that morning). Method: both compilers are release builds
(`cargo build --release -p lin-runtime -p lin-runtime-shared -p lin`, fresh runtime archive per tree), every program built
first and timed afterwards by `benchmarks/ab.sh` (min wall ms of 5 runs, max RSS from `/usr/bin/time`,
`ulimit -v 8000000`); anything that moved more than ~5% was re-run interleaved at 15 runs and
bisected over the merge list. The machine was shared with other builds, so differences under ~15 ms on
sub-100 ms programs are noise. New micro-benchmarks `benchmarks/micro_*.lin` target today's changes.

| Benchmark | base ms | cur ms | base RSS KB | cur RSS KB | Note |
|---|---:|---:|---:|---:|---|
| array_pipeline | 4 | 6 | 29492 | 29484 | noise (3 vs 3 on re-run) |
| async_await | 349 | 403 | 10076 | 10128 | noise (272 vs 261 on re-run) |
| closures | 4 | 3 | 29508 | 29348 | |
| cse_field_reads | 29-39 | 58-67 | 9188 | 9020 | **regression, fixed here** (see below) |
| map_flat_scalar | 255 | 272 | 43776 | 8992 | RSS -79% |
| map_index_signature | 29 | 41 | 28448 | 28456 | noise (33 vs 34 on re-run) |
| object_access | 90 | 90 | 284976 | 284936 | |
| object_equality | 148 | 147 | 6492 | 6360 | |
| parallel_speedup | 27 | 34 | 6780 | 6816 | noise (28 vs 26) |
| record_array_scan | 48 | 41 | 63748 | 63736 | |
| recursion | 112 | 69 | 6428 | 6328 | -38% |
| shared_lock | 35 | 48 | 23276 | 23028 | noise (34 vs 36) |
| string_build | 43 | 44 | 36172 | 36232 | |
| sum_nullable_child | 3170 | 2578 | 3358164 | 2963904 | -19% time, -12% RSS |
| sum_nullable_param | 4082 | 121 | 7992992 | 104560 | -97% / -99% (#156/#162; base hit the 8 GB ulimit) |
| thread_pool | 27 | 38 | 14800 | 14744 | noise (26 vs 26) |
| worker_roundtrip | 186 | 180 | 9408 | 9360 | |
| micro_array_push_index | 224 | 232 | 69524 | 69444 | |
| micro_closure_loop | 103 | 100 | 145340 | 145304 | leak, see #185 |
| micro_float32_anyval | 746 | 792 | 17108 | 17200 | |
| micro_fromjson_map | 172-174 | 232-250 | 36180 | 36696 | **+35-44%**, #153 (intentional), see #188 |
| micro_map_rmw | 363 | 371 | 11120 | 11204 | |
| micro_match_nullable | 1152 | 1064 | 840912 | 6896 | RSS -99% (leak fixed), time flat; see #186 |
| micro_string_interp | 309 | 302 | 8452 | 9072 | |
| micro_tailrec_walk | 1855 | 1803 | 1507784 | 6964 | RSS -100% (leak fixed), time flat; see #186 |

Cross-language `benchmarks/compare/*` Lin programs (min of 5): async_io 207/207, binarytrees 222/223,
dijkstra 251/234, interp 113/105, knucleotide 134/138, nbody 275/268, parallel 251/240, pipeline 23/23,
records 201/209, recursion 556/476, revcomp 182/190 ms (base/cur); RSS identical to within 1% in every
case. Binary size grew 0.25% (about 23 KB on 9.0 MB; the runtime dominates). **No broad regression**: the
net effect of the day is neutral-to-positive on time and strongly positive on memory (three leak fixes
visible above).

#### Regressions found

1. **`cse_field_reads` +70-100%** (22 vs 6 `lin_map_get` calls in the hot loop). Bisected to PR #171
   (`8a0f36e0`, "fix #166"): `redundant_read::read_owns_via_retain` only allows CSE when the instruction
   *immediately after* the read is a `CloneBox`/`Retain`. For a `{String: Int32}` read the result type is
   `Int32 | Null`; the lowerer does emit a `CloneBox`, but RC elision (which runs before
   `redundant_read::run`) removes it for scalar-only unions, so the probe fails and every repeated read
   is kept. **Fixed in this PR**: a union made only of scalars and `Null` carries no heap payload and is
   always shareable (the `Own`-convention gate in `run_fn` still applies; the #166 nullable-record case
   is unaffected). The benchmark is back to base (33 vs 40 ms, 6 `lin_map_get` calls).
2. **`fromJson` into `{ String: T }` +25-45%** (`micro_fromjson_map`). PR #153 (`47554193`, #148) added
   per-value validation of map targets (`KIND_MAP` / `validate_map_values`). That is a correctness fix and
   intended; the per-entry cost (a hash lookup via `lin_map_get` plus path-string building that is only
   needed on error) can be cut: #188.

#### Opportunities (not fixed here)

- **#186 `match p is P` on `P | Null` boxes and deep-validates.** The inlined IR does
  `lin_box_record` (heap TaggedVal) + `lin_matches_schema` (recursive descriptor walk) +
  `lin_tagged_release` per match, where a null test is equivalent for a closed concrete `T | Null`.
  `micro_match_nullable` is 53 ns per iteration, `micro_tailrec_walk` 60 ns. Expected several-x on any
  nullable-record-heavy loop.
- **#187 recursive `Node | Null` matches are O(n^2) and overflow the stack** (same lowering; n=2000/4000/8000
  take 0.15/0.60/2.4 s, n=100000 segfaults in `decode::validate`), and indexing a `(P | Null)[]` element
  into a `P | Null` parameter segfaults. Both pre-existing.
- **#185 boxed Int64 args/results are never freed at indirect closure calls** (about 32-48 bytes leaked per
  call for values outside the small-int cache; `micro_closure_loop` 145 MB RSS, a closure-creation-free repro 98 MB for
  3M calls). Also a performance opportunity: monomorphic closures with scalar signatures need not box at all.
- The `AnyVal[]` Float32 path (`micro_float32_anyval`, 100M reads in 0.79 s) and the string interpolation
  path (`micro_string_interp`, 2M interpolations in 0.30 s, 150 ns each, all through `lin_string_build_n`)
  showed no regression or obvious redundant work in their IR.

#### Reading the numbers

Reproduce with `benchmarks/ab.sh <lin-binary> <out.tsv> [name-filter]` (set `SRCS="..."` to point it at
other sources, e.g. `benchmarks/compare/*/*.lin`). Build the runtime archive in the same tree
(`cargo build --release -p lin-runtime -p lin-runtime-shared -p lin`) or `lin build` links nothing. Timing programs that
other agents may be building next to is noisy at the 10-30 ms scale; always repeat and take the min.

### 5.21 Sub-unions of a sum narrowed out of a match (issue #163, ADR-099 item 8) — 2026-12-03

In `match e  is Num => …  else => …` over a sum `Ex = Num | Neg | Add`, the `else` arm sees `e` as the sub-union `Neg | Add`, whose layout differs from `Ex`'s: a recursive sub-union is a boxed union, a non-recursive one a sum with its own positional tags. What each use of the narrowed `e` costs:

| Use in the `else` arm | Cost |
|---|---|
| call a param of the full sum (`size(e)`, `e: Ex`), or of `Ex \| Null` | free: the same node is passed |
| nested `match e` | free: the arms test the same node's tag |
| capture in a closure | free: captured as the `Ex` node |
| pass to a declared `Op` / `Op \| Null` param, store into `Op[]` / `{ String: Op }`, return as `Op \| Null`, bind (`val o = e`) | O(subtree): the node is converted (materialized, then projected for an `Op` slot) |
| `==`, `toString`, interpolation | O(subtree): the same materialization any sum pays for these boxed consumers |

A depth-18 tree walked with a nested `match e` in the `else` arm takes 0.14 s with the free path, against 18 s if every level converted. To keep a hot recursive walk on the free path, pass the narrowed value to a function taking the full sum, or match on it directly. A declared `Op` parameter costs a full conversion per call.

### 5.22 Sum-list build O(n^2), `fromJson` map values (#206, #188; #186 status) — 2026-12-03

Release builds, `benchmarks/ab.sh`-style min of runs, machine shared (load ~10), so small deltas are noise.

| Case | Before | After |
|---|---|---|
| #206 tail-call build of a `List = Leaf \| Cons` (`"rest": acc`), 12000 nodes | 20.5 s | 2 ms |
| #206 same, `reduce` accumulator, 3000 nodes | segfault (300 nodes already crashed) | 1 ms |
| #206 `reduce` accumulator, 20000 nodes | 31.7 s (with the crash fixed, before the keep-packed return) | 3 ms |
| #188 `Counts.fromJson` over 50k `{String: Int64}`, 600 rounds (user s, min of 8) | 0.57-0.61 | 0.29 |
| #186 `micro_match_nullable` / `micro_tailrec_walk` | 153 / 242 ms | unchanged (see below) |

**#206 cause.** (1) A call argument that is a sum-variant literal (`{ "k": "cons", ..., "rest": acc }`) flowing into an unboxed-sum param was built as a sealed variant record and then re-materialised into a boxed map (`lin_summat` of the whole `rest` subtree) and projected back to a `SumNode`: O(n) per call. `lower_call_arg` now builds the `SumNode` directly (`try_lower_sum_literal`), moving/retaining the child. (2) An anonymous closure (uniform boxed-return ABI) returning a sum materialised the whole tree into a map to box it. It now returns a keep-packed `TAG_SUMNODE` box (O(1), `lin_box_sumnode` over a retained node), and a literal body is built as a `SumNode` first; readers already tag-dispatch. (3) The `reduce` exit leaked the final accumulator box for sum results; it is now released.

**#188 cause.** For numeric value types the map goes through `decode_map` (not `validate_map_values`): a `lin_map_get` hash lookup plus path push/truncate per entry. Both loops now first do a pass over the slot table (`map_try_for_each_value`) with no lookup and no path building; any error or value needing conversion falls back to the original insertion-order walk, so error text and conversion are unchanged.

**#186.** Already fixed on master by #200 (nullable-record raw path): the hot loops of `micro_match_nullable` and `micro_tailrec_walk` contain no `lin_matches_schema` or `lin_box_record` (the only remaining box is in the unused closure wrapper). Remaining `lin_matches_schema` uses are for multi-variant `P | Q | Null`, where the schema test is needed to tell `P` from `Q`.

### 5.23 Nullable record fields, variant self-aliases and un-narrowed reads in sums (issue #87 stage 3, ADR-101) — 2026-12-03

Release builds of master (`355853d8`) and this change, `benchmarks/ab.sh` (min of 5 runs, max RSS), machine shared with other builds.

| Benchmark | Shape | Before | After |
|---|---|---|---|
| `micro_sum_nullable_record` | depth-20 tree, variants carry `Meta \| Null` | 1354 ms, 789 MB | 264 ms, 181 MB |
| `micro_sum_variant_self_alias` | 2M `E = A \| B` values, `B` holds its own `B \| Null` | 490 ms, 6.9 MB | 115 ms, 7.1 MB |
| `micro_sum_unnarrowed_read` | `e["id"]` / `e["l"]` / `e["x"]` without a match, depth 16, 20 walks | 2198 ms, 15.7 MB | 7 ms, 7.0 MB |
| `sum_nullable_child` / `sum_nullable_param` | (unchanged shapes) | 196 / 115 ms | 216 / 117 ms (noise: 187-217 vs 189-195 interleaved) |

Before, the first two shapes made the whole sum a boxed union (ADR-095 rule 4), and every un-narrowed field read materialized the receiver's subtree into a map to look one key up, so a walk that reads children without matching was O(n · depth). Now a nullable record field (including a variant's own `B | Null`) is an 8-byte pointer slot read as a borrowed load, and an un-narrowed read is a tag test plus a constant-offset load. `micro_sum_nullable_record` still spends part of its time in `meta(d)`: an `if … then { … } else null` returned as `Meta | Null` builds a boxed map and projects it (the literal is not directed at `Meta`), independent of the sum.

### 5.24 Perf re-audit of the 2026-12-02/03 correctness merges, `cd9182bd` .. `b0cc138f` (27 merges) — 2026-12-03

Baseline is the §5.20 point `cd9182bd`; current is `origin/master` `b0cc138f`. Both are release builds (`cargo build --release -p lin-runtime -p lin-runtime-shared -p lin`, own runtime archive per tree), every benchmark in `benchmarks/*.lin` and `benchmarks/compare/*/*.lin` built from the *current* sources with each compiler and timed by `benchmarks/ab.sh` (min of 5, `ulimit -v 8000000`, all builds before any timing). Candidates moving >5% were re-run interleaved (15 runs, min) and bisected over the first-parent merges.

| Benchmark | base ms | cur ms | base RSS KB | cur RSS KB | Note |
|---|---:|---:|---:|---:|---|
| array_pipeline / closures | 4 / 4 | 3 / 3 | 29476 / 29392 | 29480 / 29648 | |
| async_await | 363 | 377 | 9852 | 7716 | noise |
| cse_field_reads | 65 | 30 | 8960 | 8936 | faster (the #171 CSE regression fix from §5.20 is not in the baseline) |
| map_flat_scalar / map_index_signature | 264 / 32 | 260 / 35 | 8928 / 28464 | 8980 / 28368 | |
| object_access / object_equality | 87 / 153 | 83 / 152 | 285464 / 6928 | 285472 / 6940 | |
| parallel_speedup / thread_pool / shared_lock | 32 / 39 / 50 | 34 / 39 / 37 | | | noise |
| record_array_scan | 43 | 47 | 64280 | 64300 | noise (41 vs 42 interleaved) |
| recursion | 72 | 84 | 6896 | 6888 | code-layout artifact, see below |
| string_build | 44 | 47 | 36212 | 36504 | noise (40 vs 40 interleaved) |
| sum_nullable_child | 2551 | 169 | 2964068 | 400220 | -93% time, -86% RSS |
| sum_nullable_param | 116 | 101 | 105164 | 105708 | |
| worker_roundtrip | 178 | 134 | 9688 | 9584 | |
| micro_array_push_index / micro_map_rmw / micro_float32_anyval / micro_string_interp | 257 / 377 / 779 / 293 | 251 / 377 / 779 / 295 | | | flat |
| micro_closure_loop | 101 | 109 | 145168 | 8060 | RSS -94% (#185 leak fixed) |
| micro_fromjson_map | 344 | 202 | 36488 | 36164 | -41% (#188) |
| micro_match_nullable / micro_tailrec_walk | 1063 / 1786 | 126 / 227 | 7032 / 6928 | 6944 / 6848 | -88% / -87% (#186 / #200) |
| micro_sum_nullable_record | 1068 | 221 | 788980 | 180720 | -79% / -77% |
| micro_sum_unnarrowed_read / micro_sum_variant_self_alias | 33 / 1337 | 9 / 90 | 13072 / 6556 | 7480 / 6872 | -73% / -93% |
| micro_sum_tree_build | 3 | 2 | 7284 | 6576 | |
| compare/async_io, binarytrees, dijkstra | 208, 196, 206 | 209, 181, 199 | 9416, 30944, 82716 | 9428, 31364, 82888 | |
| compare/knucleotide, nbody, parallel, pipeline | 116, 253, 243, 22 | 109, 244, 244, 24 | RSS identical | RSS identical | |
| compare/records, revcomp | 203, 177 | 200, 181 | 6756, 166848 | 7012, 166540 | |
| **compare/interp** | 82-83 | 88-91 | 6836 | 6608 | **+8-10%, see below, #260** |
| compare/recursion | 474 | 520 | 6896 | 6920 | +10-13%, code-layout artifact, see below |

Binary size grew 0.2% (9.03 MB to 9.05 MB, about 18 KB) on every program; the runtime dominates it. Memory is flat or sharply better everywhere; no benchmark got more memory-hungry.

#### Regressions found

1. **`compare/interp` +8-10%** (82-83 to 88-91 ms; callgrind 1509.7M to 1574.1M instructions, +4.3%). Bisected to PR #198 (`62491ad0`, 82 to 89 ms; `4727a51e` is 82). The generated LLVM IR of every user function is byte-identical before and after (diffed per function with `LIN_EMIT_IR=1`); only `lin-runtime` changed. #198 made `sealed::release_heap_fields` / `sumnode::release_heap_fields` push nested children on a `DropStack` drained by the caller's loop, so a deep tree drops in constant native stack. Per binary AST node that is a push, a pop and loop bookkeeping where the old code made direct recursive calls (`lin_sumnode_release` 39M to 84M Ir, sealed release 54M to ~116M). The change is a correctness fix (deep chains overflowed the stack) so it stays. I tried a 16-slot uninitialised inline stack plus an "rc > 1: decrement, do not push" shortcut: no change in time or instruction count, so the stack's `Vec` allocation is not the cost. Not fixed here; **issue #260** has the numbers and the suggested direction (recurse directly under a depth bound, iterate beyond it).
2. **`compare/recursion` +10-13% and `benchmarks/recursion` +5-10%** are *not* a code regression: `fib`'s LLVM IR is identical and its disassembly is instruction-for-instruction identical in the two binaries (only the address differs: `fib` sits at `0x129f0` in the baseline binary and `0x13b20` in the current one). It is a function-placement / alignment effect from the runtime and stdlib symbols changing size.

No other benchmark moved by more than the noise floor.

#### Reading the numbers

Reproduce with `benchmarks/ab.sh <lin-binary> <out.tsv>` once per compiler (`SRCS="$(ls benchmarks/compare/*/*.lin)"` for the cross-language programs). Note that two programs named `recursion` exist (`benchmarks/recursion.lin` and `benchmarks/compare/recursion/recursion.lin`), so do not build both into one output directory by basename. There is no `perf` access on the audit machine (`perf_event_paranoid=4`); `valgrind --tool=callgrind` gives per-function instruction counts on the unstripped runtime symbols.

### 5.25 Bounded-recursion drop of recursive children (issue #260) — 2026-12-03

#198 made sealed/sum drops iterative (a `DropStack` for every nested child), which cost `compare/interp` about 8% (82 to 88-91 ms). Drops now recurse directly down to `MAX_DROP_DEPTH` (64) levels, the original code shape, and only a child at the bound is handed to a cold iterative loop that finishes its whole subtree in constant native stack (a 200000-deep left- or right-leaning chain still drops under `ulimit -s 1024`). Release builds, min of 7, two interleaved rounds, same machine state; "#198" is the master before this change, "pre" is `4727a51e` (before #198):

| Benchmark | pre ms | #198 ms | now ms |
|---|---:|---:|---:|
| compare/interp | 81-86 | 86-97 | 81-87 (83 / 82 in the cleanest round) |
| compare/binarytrees | 173-180 | 172-179 | 171-176 |
| sum_nullable_child | 2483 (pre-ADR-100) | 163-165 | 153-160 |
| sum_nullable_param | 116-119 | 97-100 | 97-98 |
| micro_sum_nullable_record | 950-978 | 203-205 | 204-208 |
| micro_sum_variant_self_alias | 1225-1227 | 86-89 | 81-83 |

Two non-obvious details. (1) Fewer instructions was not faster: a first version with a depth-threaded `release_node` and a `DropStack` argument ran fewer instructions than master yet 10-20% slower on `binarytrees`/`sum_nullable_child`; recursive `drop_rec` must be `#[inline(never)]` (inlined, the recursive closure body bloated and `binarytrees` lost 8%). (2) Child free order matters on a balanced tree: the sum-node walk releases heap fields in reverse descriptor order (right child first), which matches the old stack's pop order and is what keeps `sum_nullable_child` fast; the sealed walk keeps forward order (`interp`).

### 5.26 Total sealing: records with nullable, function and `AnyVal` fields are packed (simplification stage 7, ADR-118) — 2026-12-04

**Mechanism.** A named record with a `String | Null`, `Int32 | Null`, `T[] | Null`, function or `AnyVal` field used to fall back to a `LinMap` (a hash lookup per field read, `lin_map_get` + `lin_string_eq` + an unbox + a release). It is now a packed struct whose such fields are 16-byte inline tagged slots; reading one is `gep` + the owning read the type implies. The micro benchmark `benchmarks/record_nullable_fields.lin` (a `Row` with seven fields of those kinds, 1000 rows x 4000 passes, seven reads per row) went from `lin_map_get` x 7 per row to none in the emitted IR (`benchmarks/ir-snapshots/record_nullable_fields.txt`).

**Measured** (release `lin` and runtime from `origin/master` 9afa0929 vs this branch, interleaved A/B, `benchmarks/ab.sh`, min over 2 rounds of RUNS=5; the eight rows that looked slower were re-run with RUNS=15 and are within noise):

| benchmark | master (ms) | stage 7 (ms) | change |
|---|---:|---:|---:|
| `record_nullable_fields` (new) | 187 | 111 | -41 % |
| `compare/dijkstra` | 197 | 164 | -17 % |
| `compare/pipeline` | 28 | 23 | -18 % |
| `object_access` | 84 | 85 | +1 % (noise) |
| `cse_field_reads` | 31 | 32 | +3 % (noise) |
| `record_array_scan` | 43 | 44 | +2 % (noise) |
| `compare/records` | 188 | 190 | +1 % |
| `compare/interp` | 84 (87) | 87 (89) | +2 to +4 % (noise: IR differs only by the alias branch below) |
| `compare/binarytrees` | 171 (190) | 184 (178) | +8 % at RUNS=5, -6 % at RUNS=15 |
| `map_index_signature` | 33 (45) | 49 (42) | +48 % at RUNS=5 (IR identical), -7 % at RUNS=15 |
| `micro_match_nullable` | 106 (112) | 122 (106) | +15 % at RUNS=5, -5 % at RUNS=15 |

(Parentheses: the RUNS=15 re-run.) The full-IR comparison (`scripts/ir_compare.py`, 82 builds) differs on 18: the new benchmark, and every program that projects a boxed record into a typed record — `sealed_project_from_hint` now compares the record's named descriptor with the target's and RETAINS the record when they are the same layout (the #291 aliasing), which adds one load, a compare and a branch to a path that used to copy the whole record. `RSS` is unchanged everywhere (+-2 %). Compile time is unchanged within noise.

**What did not get faster, and why.** A tagged read of a union-typed field returns a fresh +1 box (`lin_tagged_clone` of the slot: small ints and booleans come from the cached boxes, a string/array field allocates one 16-byte shell), exactly the allocation the `lin_map_get` path already paid for its `CloneBox`; the win is the hash lookup, not the box. A borrowed read of a union field (no clone when the consumer only inspects it) is the follow-up that would remove the remaining allocation; the exact verifier (`LIN_VERIFY_RC=exact`) models `FieldGet` as a borrowed view, so it is a table change, not a new instruction.

### Sum-typed arrays store packed nodes (#591)

An element of a `Shape[]` (an eligible sum type) is stored as a keep-packed `TAG_SUMNODE` box
sharing the `*SumNode`, not a materialised `LinMap`. Stores that do this: `push` of a sum value,
array literals whose elements are sum values, and array-literal elements that are object literals
(projected to a node once at construction). A read of such an element is
`lin_array_get_sumnode`: a tag + descriptor compare and a retain, with no allocation; a slot
holding a materialised map (from `fromJson`, `map` results through the boxed closure ABI, transfer)
still reads correctly through the projecting fallback. Measured on a `Shape[]` element read plus
match (10^7 reads): 380 ms to 41 ms and 3.5 allocations per read to 0; the `bytecode` workload
(sum-dispatch VM) 1.37 s to 0.15 s and 1.2M allocations to 238. Dynamic consumers of the element
(`AnyVal` views, `keys`, object patterns, `==`, `toString`, JSON, `fromJson`) go through the runtime
`TAG_SUMNODE` handlers: a field is read or written by name straight from the node through the
per-variant field tables its `SumDesc` points at (`lin_sumnode_get_field` / `lin_sumnode_set_field`),
so an `AnyVal` view of a sum element still reads and writes fields in place. The node is shared with
whatever pushed it, so a write through such a view is visible to every holder of the node.

### 5.27 Typed structural equality for records, sums, record arrays and union-vs-literal (issue #601) — 2026-12-10

**Mechanism.** `==`/`!=` on two records of the same layout with a heap field, two values of the same sum type, two record arrays, and a boxed union against a string literal used to materialise both operands into `LinMap`s (or a tagged `Object[]`), call `lin_tagged_eq`/`lin_array_eq`, and release the copies. Codegen now emits one internal function per layout (`__eq_<hash>`, from `field_slot`) and per sum type (`__eqS_<hash>`) that compares the slots in place, scalar slots first so a mismatch exits early; a record-array function (`__eqA_<hash>`) loops over a pair of pointer-backed (0xFD) arrays and defers any other representation (a frozen 0xFE array) to `lin_array_eq`. A boxed pair of the same sum type takes the node compare when both boxes hold a `TAG_SUMNODE`. `u == "lit"` is a tag test plus the inline literal compare, with no shell allocated for the literal. The last self-child of a sum variant is compared in tail position (a linear chain runs in constant stack); other children recurse to a depth of 64, then the rest is compared through the materialising runtime path. Open or width-subtyped operands, a differently ordered layout with heap fields, and any record with a slot the generator does not cover (a `Named` self-reference, a pure `IntLit` field) keep the runtime path.

**Measured** (`benchmarks/micro_record_eq.lin`: 20 000 heap-field record compares, 20 000 all-scalar record compares, 20 000 sum compares, 20 000 `String | Null == "lit"` and 200 record-array compares; release `lin`/runtime vs master `4c6474bc`, callgrind total Ir):

| | master | typed `==` |
|---|---:|---:|
| total Ir | 247 431 436 | 36 169 399 |
| `total_allocs` (leak-count runtime) | 1 152 751 | 191 951 |

Per section (setup 21.5M Ir included in each): heap-field record 88.2M -> 27.6M, record array 104.8M -> 26.3M, union-vs-literal 28.6M -> 25.6M, all-scalar record unchanged (already inline).

### 5.28 Generated per-type drop functions (issue #582) — 2026-12-09

**Mechanism.** The at-zero path of a sealed-record or sum-node release now calls a straight-line `__drop_*` / `__dropS_*` function emitted per layout instead of the runtime's descriptor walk (`drop_rec`, `for_each_variant_slot`). Each generated function first compares the block's header descriptor with the static type's and falls back to the descriptor walk on mismatch. Measured with callgrind Ir, release build, vs master `23531b2e`, guards included: binarytrees (MAX_DEPTH 12) 149.3M -> 116.2M (-22.2%); `sum_nullable_child` 1532M -> 1218M (-20.5%); `micro_match_nullable` 2022M -> 1702M (-15.8%); `micro_tailrec_walk` 3687M -> 3111M (-15.6%); `micro_sum_variant_self_alias` 1621M -> 1247M (-23.1%); `micro_sum_nullable_record` 620M -> 492M (-20.6%); interp (REPS=300) 28.0M -> 25.9M (-7.7%). Wall (min of 5, locked, before the guards were added): binarytrees 144 -> 113 ms, interp 41 -> 38 ms.

**Limit.** interp's remaining drop cost is array-element drops (`lin_array_drop` -> `lin_sealed_release_self` -> `drop_rec`) and release of nodes behind type-erased slots; those have no static type at the release site and still walk the descriptor.

### 5.29 Record and sum-node allocation visible to LLVM, no zeroing (issues #583, #584) — 2026-12-10

**Mechanism.** A record or sum-node construction no longer calls `lin_sealed_alloc` / `lin_sumnode_alloc`. Codegen calls the raw allocator `lin_obj_alloc(size)` (an LLVM allocation family `lin_obj`: `noalias nonnull`, `allockind("alloc,uninitialized")`, `allocsize(0)`; `lin_sealed_free` / `lin_sumnode_free` are its `allockind("free")` members) and writes the header (rc = 1, size, descriptors) inline. LLVM forwards the rc = 1 store through the release's load, folds the at-zero branch and deletes an allocation whose only uses are stores and the matching free, so a record that is dead once its constructor is inlined costs nothing. The allocator also stops zeroing: construction stores zero over every byte that no plain field store covers (omitted fields, padding, a sum variant's unused tail, every tagged slot, which reads its old content on store). Runtime-side constructors (JSON decode, transfer, freeze) keep the zeroing `lin_sealed_alloc`. Debug runtimes fill `lin_obj_alloc` blocks with `0xA5`, so the whole test corpus doubles as an uninitialised-read check.

**Construction window invariant.** Between `lin_obj_alloc` and the last slot store a construction may retain or release other objects and convert the incoming values, but the new block itself is never read, released or walked, so no drop sees an unwritten slot.

**Measured** (release, callgrind Ir, vs master `3c69554e`): binarytrees (full size) 23.87G -> 19.69G (-17.5%; the zeroed-allocator step alone -6.9%); interp 21.10G -> 19.30G (-8.5%); `micro_tailrec_walk` 3111M -> 329M (-89%); bytecode and optres unchanged. Wall (min of 5, locked): `micro_match_nullable` 74 -> 2 ms, `micro_tailrec_walk` 129 -> 20 ms, binarytrees 1050 -> 979 ms, interp 817 -> 809 ms (noise).

### 5.30 `is Error` as one fused object test, narrow-then-rebox cancelled (issue #594, stage 3 boxed path) — 2026-12-11

**Mechanism.** An object pattern with string-literal discriminants (`is Error` is `{ "type": "error", "message": String }`) used to build a boxed literal, read the field through a union `Index`, compare with `lin_tagged_eq` and AND that with one `lin_value_has_field` call per key, for every value including the `Int64` ones. `HasDesc` now carries the `(key, literal)` pairs and codegen emits an inline tag test (record, map or sum node) that skips the rest for any other tag, then one allocation-free `lin_value_field_is_str` per discriminant. Separately, `union_roundtrip` (before the ownership passes) rewrites `match v is Error => v` over unions of scalars, strings and unsealed objects: the unbox of the member and its re-box into the result union become one same-representation `Coerce`, so the error is no longer materialised as a map and re-boxed.

**Measured** (release, callgrind Ir, vs master `e099f1f4`, reduced sizes): optres (200k events) 154.4M -> 68.0M (-56%); `micro_is_error` 2037M -> 1431M (-30%); bytecode, analytics and interp unchanged (+/-0.02%). What remains in optres is the heap shell of every `Int64 | Error` value (#594 stage 2, a pair representation).

### 5.32 One pass pipeline for the entry module and imports (issue #597) — 2026-12-11

**Mechanism.** `lin_ir::pipeline::run` is the single post-lowering pass list: shell-free resolution, ownership insertion, RC elision, escape analysis, redundant-read elimination, box/unbox cancellation, closure-return unboxing, bounds-check elision, the two map fusions, and the flat-nullable assertion. The entry module and every imported module (stdlib included) call it with the same `PassSet::ALL`. Before this, imports skipped redundant-read, box/unbox, bounds and both fusions, so every non-generic stdlib function and every user module other than the entry file was compiled without them (a generic stdlib function is specialised into its caller and got them only when the caller was the entry module).

**Measured** (release build, callgrind total Ir, vs a release build of the unmodified pipeline). The issue's probe, with the hot function in an imported module (`benchmarks/multifile_cse_reads.lin`): 66.8M -> 24.8M Ir (-63%, 200 passes), the figure the same loop has in the entry module. The `benchmarks/compare` suite is unchanged (closures, csvparse, dijkstra, knucleotide, nbody, optres, revcomp, bytecode, analytics, hashjoin, interp, binarytrees, async_io, pipeline: identical to 0.00%), because those programs keep their hot code in the entry module or in specialised generics. Cold-cache `lin build` time of the calc and web-server examples and the two multi-file benchmarks is within noise (-7% to +7%, min of 5).

### 5.31 Destination-passing records with heap fields (issue #589) — 2026-12-11

**Mechanism.** `lin_ir::dps` proves, for a whole program, which functions return a record they just built (`parse*` returning `Cursor { node, pos }`: the returned class is defined only by literals of that layout or by calls of other such functions, holds no parameter and is used only for field reads, reference counting and the return). Each gets a second entry `f$dps(dest, ...)` that builds the record into caller-provided storage. A caller whose result class is closed (single definition, no parameter, no `Phi`, only field reads and reference counting) keeps that storage in an entry-block alloca: `dst = MakeObject { fields: [], stack: true }` plus a `$dps` call. The record keeps its normal refcount (1), so the existing Retain/Release placement is unchanged; its header size is 0, which the generated drop reads as "stack-resident" and skips the free. Anything else (returned, stored, captured, passed to a call, pushed, sent to a worker, stored into a global) keeps the heap path. `LIN_NO_DPS=1` disables the rewrite for A/B.

**Measured** (release, callgrind Ir, same base with and without `LIN_NO_DPS`): interp 19.368G -> 17.800G (-8.1%); closures 2790.6M -> 2790.6M (unchanged); every other benchmark's IR snapshot is unchanged. The no-Cursor ceiling measured by rewriting the parser to a module-level position was -18.1%.

### 5.33 Inferred immutability: the analysis and its first consumers (issue #885, ADR-146) — 2026-12-13

The whole-program immutability analysis (`lin_ir::immut`) and three consumers of it: borrowed field reads out of an immutable, pinned record need no reference across calls (`rc_insert` / `rc_elide`), `redundant_read` keeps such reads across calls, and codegen marks the loads `!invariant.load`.

**Result: no measurable change.** Release build, wall clock under `perf-lock`, interleaved, min of 7. `base` is the same compiler with `LIN_NO_IMMUT=1`, `rc` has the RC and CSE consumers only (`LIN_NO_INVARIANT_LOADS=1`), `full` has all three.

| Workload | base ms | rc | full |
|---|---:|---:|---:|
| bytecode | 47.0 | +0.5% | -2.4% |
| interp | 514.2 | +1.4% | -0.7% |
| analytics | 81.8 | +2.8% | +3.2% |
| records | 1414.0 | +0.1% | +0.5% |
| optres | 235.5 | +0.1% | +0.9% |
| binarytrees | 996.8 | -2.0% | -0.3% |
| dijkstra | 997.2 | +1.2% | +0.6% |
| closures | 166.5 | +1.1% | +2.1% |
| nbody | 1310.6 | +1.5% | +0.6% |
| hashjoin | 944.1 | -7.2% | -1.4% |
| csvparse | 1016.1 | -4.5% | -5.2% |
| pipeline | 34.2 | +0.3% | -0.8% |

Every difference is inside the run-to-run noise of the machine at the time (other agents were building): `hashjoin` shows -7.2% with fewer consumers and -1.4% with more. RAPTOR (`bench.lin`, 9 interleaved runs, digests exact in every variant) is noisier still: the GROUP samples of one variant range from 420 to 757 ms, so no phase can be told apart.

Why: the loads these consumers remove are few. A hot record field read is already a constant-offset load LLVM merges within a region without calls, and the borrowed reads the RC consumer frees are only those of boxed-union fields. The measured costs in these workloads (the #888 plan) are allocation and reference counting of the records themselves, which need the immutable layout to change representation (Copy records, #885 step 2), not just to be known.

The analysis costs a few milliseconds per build (0.1 s on RAPTOR with a debug-profile compiler).

(The `!invariant.load` consumer and its flag were removed afterwards: no gain here, and unsound once a callee is inlined into a loop that rebuilds the record in a reused stack slot; ADR-146.)

### 5.34 Copy records: immutable all-scalar records and sums held by value (issue #885, ADR-147) — 2026-12-13

`lin_ir::copy` holds a value of an immutable, all-scalar layout (at most 8 fields) by value wherever it is only read: built in place, read out of an array without a reference, passed by pointer to storage, returned through a `$copy` entry. A value that is stored, captured, boxed or compared stays the counted heap object it was. Mechanism in `docs/COMPILER.md`, decisions in ADR-147.

**Measured.** Release build; `base` is master `041440ac` built in the same session, `new` is this branch. Wall clock under `perf-lock` on a quiet machine, the three binaries of a workload interleaved, min of 7.

| Workload | base ms | new ms | Rust ms | base / Rust | new / Rust | new / base |
|---|---:|---:|---:|---:|---:|---:|
| bytecode | 45.3 | 41.1 | 14.7 | 3.09 | 2.80 | 0.906 |
| records | 1416.6 | 1412.8 | 1408.4 | 1.01 | 1.00 | 0.997 |
| nbody | 1316.8 | 1313.7 | 734.1 | 1.79 | 1.79 | 0.998 |
| interp | 512.1 | 502.4 | 325.4 | 1.57 | 1.54 | 0.981 |
| optres | 238.9 | 235.3 | 81.8 | 2.92 | 2.88 | 0.985 |
| analytics | 82.9 | 82.5 | 38.8 | 2.14 | 2.13 | 0.996 |
| binarytrees | 1010.4 | 1053.4 | 1262.6 | 0.80 | 0.83 | 1.042 |
| closures | 170.7 | 173.2 | 157.3 | 1.09 | 1.10 | 1.015 |
| dijkstra | 1017.9 | 1020.5 | 888.9 | 1.15 | 1.15 | 1.003 |
| parallel | 647.6 | 652.7 | 401.2 | 1.61 | 1.63 | 1.008 |
| recursion | 1126.1 | 1142.7 | 1146.1 | 0.98 | 1.00 | 1.015 |
| pipeline | 34.5 | 34.0 | | | | 0.985 |
| knucleotide | 631.0 | 619.8 | 1012.2 | 0.62 | 0.61 | 0.982 |
| revcomp | 722.0 | 719.2 | 653.6 | 1.10 | 1.10 | 0.996 |
| csvparse | 1032.5 | 970.9 | 1003.5 | 1.03 | 0.97 | 0.940 |
| hashjoin | 879.6 | 951.9 | 1027.0 | 0.86 | 0.93 | 1.082 |

(`pipeline`'s Rust time is not comparable. `base` is one merged fix behind the master this branch contains, `142eb45f`.)

Only `bytecode` has a hot value of an eligible layout (the fetched `Ins`), and it is the only workload that moves: **-9.4% wall, -12.1% instructions** (callgrind, `LIN_NO_AVX512=1`: 1425.7M -> 1253.2M). Re-measured after master gained positive-only array writes (`92a4d0eb`, #909), min of 9: 40.7 -> 34.6 ms (**-15%**, 2.71x -> 2.31x Rust), 1239.5M -> 1082.0M instructions (-12.7%). That is the per-fetch retain / release, which the #888 plan measured at -9% by editing the IR; the element is now copied out of its array slot and never counted. The rest of bytecode's gap is the form checks and header reloads of #883. `records` carries its `State` round a tail call by value now instead of in a reused stack slot, and generates the same machine code as before.

Micro-benchmarks (same method):

| Program | base ms | new ms | |
|---|---:|---:|---|
| `micro_copy_return` (a two-field record built in a recursive function, returned, read, passed on) | 377.5 | 67.3 | 5.6x; no allocation per iteration (was 4), pinned by `test_copy_record_returned_from_a_call_is_not_allocated` |
| `micro_copy_width` (2, 3, 4 and 6 words through a non-inlined call) | 317.7 | 147.6 | 2.2x |
| `micro_copy_elem_read` (a sum element and a record element read per iteration) | 21.8 | 19.5 | -10% wall, -9.6% instructions (597.2M -> 539.8M) |

**How wide.** One program per width, by value (`LIN_COPY_MAX_FIELDS=16`) against by reference (`LIN_NO_COPY=1`) in the same compiler. `ret`: a record of `Int64` passed to and returned from a recursive function. `elem`: an element of an array of `Int32` records handed whole to a recursive reader of two of its fields.

| `Int64` fields | 2 | 3 | 4 | 6 | 8 | 12 | 16 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `ret` by reference, ms | 118.2 | 116.8 | 147.2 | 143.1 | 181.2 | 159.8 | 194.1 |
| `ret` by value, ms | 27.8 | 28.3 | 93.6 | 78.5 | 123.0 | 124.9 | 131.2 |

| `Int32` fields | 2 | 3 | 4 | 6 | 8 | 12 | 16 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `elem` by reference, ms | 9.5 | 9.9 | 9.6 | 10.0 | 9.7 | 9.9 | 10.0 |
| `elem` by value, ms | 7.6 | 7.5 | 7.4 | 7.8 | 7.5 | 7.5 | 7.4 |

By value is faster at every width, so the limit of 8 fields is a bound on snapshot cost, not a measured crossover.

**Everything else is unchanged, deterministically.** Of the 84 programs under `benchmarks/` (the micro-benchmarks and the cross-language workloads), 9 differ from master in optimised IR at all, the three new ones included: `bytecode`, `micro_sum_array_read` (-25% instructions), `micro_sum_array_set` (-3%), `micro_sortby_minby` (-0.6%), `micro_closure_record_ret` (+0.2%) and `micro_stdlib_ffi_records` (0.0%), and in every one the runtime calls only drop (bytecode: nine `lin_sumnode_free` / `lin_sumnode_release_deep` sites fewer; `micro_sortby_minby`: one allocation and its drop fewer per comparison). The other 75 generate identical IR, so their wall-clock differences in an interleaved run are the machine: in the table above `hashjoin` (+8%), `csvparse` (-6%) and `binarytrees` (+4%) are IR-identical, as is `micro_string_literal_eq`, which measured 34.8 against 40.8 ms in the same run.

`LIN_NO_IMMUT=1` / `LIN_NO_COPY=1` are same-binary switches for bisecting. They are not master: the escape pass no longer builds a tail-call-carried record in a reused stack slot when a parameter is passed on to another slot or read after the literal (ADR-147), with or without the pass.

**What it does not move.** `interp`'s tokens and AST nodes hold strings, analytics' rows are shared between arrays, nbody's time is in its fixed-length arrays: none is an all-scalar value that is only read. RAPTOR's hot scans already read fields straight out of the array (`SealedArrayFieldGet`), so by-value temps appear only in setup and result code there: over 9 interleaved runs of `bench.lin` (digests exact in all 18) the medians are LOAD 1395 -> 1384 ms, PREP 891 -> 924, GROUP 592 -> 563, RANGE 1768 -> 1672, and an earlier 11-run session gave 1324 -> 1347, 844 -> 849, 482 -> 489, 1488 -> 1460: every difference is inside the spread of one variant's own samples. Storing such records inline in arrays and parent records is #886.

### 5.35 Sum-array element reads without form checks (issue #883, stage 2) - 2026-12-14

An element read of an `S[]` over a sum type tests the slot's form and falls back to a general runtime
call, because an array that came from `fromJson`, a checked `AnyVal` unbox, `await`, `Shared`, `groupBy`
or `entries` holds maps. The fallback is a call inside the dispatch loop, which also stops LLVM hoisting
the array's slot and header loads. `lin_ir::array_form` marks the reads whose array is known to hold only
packed nodes (literals, `ArrayAlloc` + conforming `Push`, module slots assigned once, and arrays that are
only handed to read-only callees); they compile to a null test, a bounds test and two loads.
`LIN_VERIFY_ARRAY_FORM=1` compiles the checks back in and aborts on a trusted miss (0 over the integration
suite, `lin test stdlib/ examples/`, RAPTOR tests, 85 benchmark programs and the RAPTOR bench).

Release, min of 7 interleaved, vs master `5bc335f0`: bytecode 35.4 -> 24.9 ms (Lin/Rust 2.19 -> 1.54),
Ir 1082.0M -> 621.5M (Rust 448.8M); `micro_sum_array_read` 30.8 -> 8.0 ms, `micro_copy_elem_read`
21.2 -> 13.1 ms. Every other compare workload has identical LLVM IR (modulo constant ordering), so its
deltas are noise.

Reach: in the corpus (`benchmarks/`, `benchmarks/compare/`, `examples/`, `docs-site/builder`, RAPTOR,
stdlib) only four programs contain a sum-array element read at all (bytecode and three micros); the rule
trusts three of them, and the fourth writes through the array. The win is therefore specific to programs
that build a sum array locally and dispatch over it. Arrays that arrive from the runtime, are returned,
captured, stored in containers or written through an alias stay on the checked path.

### 5.36 Literal unions held as `Int32` / `String` (issue #920, ADR-148) - 2026-12-14

`lin_ir::lit_erase` replaces every integer-literal union by `Int32` and every string-literal union by `String` after type checking, so the values are unboxed (integers) or plain strings and records/arrays with such fields store the carrier type. `LIN_NO_LIT_ERASE=1` turns it off for A/B builds.

Release, interleaved 9 pairs under `perf-lock`, every run at load < 16, digests identical (group 26203913, range 773022892), min per phase, off -> on: RAPTOR LOAD 1230 -> 1226 ms, PREP 635 -> 624, GROUP 329 -> 321, RANGE 956 -> 931. That is inside the run-to-run spread (individual GROUP runs span 321-442 ms); the issue's 1.6% Ir for `DayOfWeek` in `getTrip` is the most it could be. Earlier runs on a loaded machine showed a 2x gap that was load, not the change.

interp types `Token.kind` as `String`, so it is unchanged. A scratch copy typing it as a string-literal union costs 1403.9M Ir without the pass and 932.6M with it (the `String` version is 932.6M): the pass removes the penalty for writing the idiomatic type but does not beat `String`. The #886 gain needs a small-integer index for strings (#933).

Sweep: 82 benchmark programs emit identical LLVM IR with and without the pass (line-sorted; the emitter's order is not deterministic); only `micro_sum_field_array` (a `Dice` union) differs, 144.90M -> 144.87M Ir.

### 5.37 Static numeric arrays and unrolled constant-trip tail loops (issue #885, option G) - 2026-12-14

nbody's seven `Float64[5]` module values become static storage (a constant immortal `LinArray` header over a private `[5 x double]`), and its pair loops (`advancePairs`, `advancePos`, `energyInner`, `energyOuter`, the thin `advance` driver) are inlined and fully unrolled. `LIN_STATIC_ARRAY_REPORT=1` shows which arrays qualify; `LIN_NO_STATIC_ARRAY=1` and `LIN_NO_UNROLL_HINT=1` turn the halves off.

Ceiling first, on hand-edited LLVM IR (release, wall, interleaved min of 7 under `perf-lock`, Rust 757 ms): today 1278, static arrays alone 1210 (1.60x), raised global inline/unroll thresholds alone 1204, static arrays plus raised global thresholds 930, static arrays plus `alwaysinline` on the loops only 1199, static arrays plus `alwaysinline` plus `llvm.loop.unroll.full` 849-875 (1.12-1.16x). Neither half moves nbody alone. Global thresholds are not an option: with them dijkstra goes 1079 -> 1334 ms (+24%); bytecode, interp and records are within noise.

Implemented, release, interleaved min of 9, digests identical (`RESULT=-171649496`; RAPTOR `group=26203913 range=773022892 journeys=139`):

| | master | this change | Rust |
|---|---:|---:|---:|
| nbody wall (ms) | 1418 | 832 | 821 |
| nbody binary size (bytes) | 8,960,080 | 8,960,040 | |

Sweep of `benchmarks/compare` (min of 7 under `perf-lock`, master -> this change, ms): dijkstra 1253 -> 1133, bytecode 1154 -> 1262, records 1507 -> 1459, recursion 1207 -> 1187, binarytrees 953 -> 964, analytics 1010 -> 1034, closures 738 -> 782, csvparse 1028 -> 986, hashjoin 869 -> 876, interp 1072 -> 988, knucleotide 676 -> 645, optres 666 -> 690, pipeline 38 -> 38, revcomp 617 -> 627. The four apparent regressions (bytecode, analytics, closures, optres) are noise: re-run interleaved 9 times with the two halves switched off separately, bytecode is 1157 / 1141 (this change) / 1148 (no hint) / 1147 (no static), closures 630 / 622 / 621 / 621, optres 616 / 618 / 621 / 606, analytics 940 / 917 / 921 / 924. None of them uses the hint or a static array (bytecode's three module arrays are not flat scalars or not literals; `LIN_STATIC_ARRAY_REPORT=1` names each reason). knucleotide, revcomp and `micro_const_table` also get static arrays (their lookup tables); `scripts/ir_snapshot.py` shows the dropped `lin_flat_array_alloc_*` / `push` calls and nothing else changed.

**Why.** nbody keeps its bodies in seven module-level `Float64[]` of length 5. Each was a heap `LinArray` behind a global pointer, so every element access loaded the pointer, the header's length and its data pointer, and the compiler could not tell two of the arrays apart. Rust, with `[f64; 5]`, unrolls the pair loop and keeps the bodies in registers; Rust with `Vec<f64>` and slices of unknown length runs at Lin's old speed, so the gap was the missing compile-time length and distinctness, not the array form. A hand-edited IR with the arrays static reached only 1.6x Rust: the pair loop, a self tail call, is a loop LLVM neither inlines into a constant-argument caller nor unrolls.

**What.** Two parts, each useless without the other on nbody.

1. `lin_ir::static_array` chooses the arrays of the entry module that are static: a `val` whose initialiser is an array literal of flat scalars (at most 4096), stored once by the module initialiser in a block that cannot run twice, and used only by element reads and writes, `length`, retain and release, and passes to direct-call or self-tail-call parameters that are themselves used only that way (a greatest fixed point). Anything else keeps a heap array. Codegen gives a chosen array a constant immortal `LinArray` header whose length, capacity and data pointer are constants, pointing at a private mutable `[N x T]` buffer; the literal's elements are stored into the buffer where the heap array used to be built, and `GlobalValGet` yields the header with no load. The array is still a `LinArray`, so every runtime function and generated sequence that takes an array works on it, and retain/release on the immortal count are no-ops. Because the header is constant LLVM folds the length and data pointer of every access (including inside `set$Float64` once inlined), removes the bounds checks, and knows two static arrays are different objects.
2. `lin_ir::unroll_hint` marks a plain function `alwaysinline`, and its back edges `llvm.loop.unroll.full`, when it tail-calls itself, has at most 160 IR instructions, has an integer parameter compared with a constant that is only passed on unchanged or advanced by a constant, and is called from at most three places that each pass a constant within 16 of that bound. A thin driver (at most 24 instructions, no loop, every call to a hinted function) is marked `alwaysinline` too: left as a call it was too large for the inliner after its callees unrolled, and it kept the arrays in memory across the call. Global inliner and unroller thresholds are untouched: raising them globally made dijkstra 24% slower.

**Alternatives rejected.** Raising `-inline-threshold`/`-unroll-threshold` globally: reaches 1.23x on nbody and regresses dijkstra by 24%. Unrolling hints without static arrays, or static arrays without the hints: both stay at about 1.6x. A new IR instruction for the static array: the verdict is a side table the code generator reads, so no pass after the analysis needs to know. Making the header writable and loading from it: LLVM could not fold the length through the runtime calls that take the header.

**Consequences.** `LIN_STATIC_ARRAY_REPORT=1` prints each module-level array and either `static` or the first use that kept it a heap array; `LIN_NO_STATIC_ARRAY=1` and `LIN_NO_UNROLL_HINT=1` turn the parts off. Only the entry module's arrays are considered (nothing else can reach its globals). Printing, pushing, returning, storing, capturing by a worker, boxing and passing to an imported function keep an array on the heap. An out-of-range access still faults at its source location; a negative index still faults. Pinned by `crates/lin/tests/integration_topics/static_arrays.rs`.

## 6. Guidance for writing fast Lin

1. **Prefer typed records and `&`-composed named types over `AnyVal`.** This is the
   single biggest lever — a typed record field read is a constant-offset load;
   `AnyVal` field access is a runtime tag-dispatch + an O(1) hashed `map_get` and an
   optimization barrier the compiler can't fold to a constant-offset load (~4–70×
   slower) — not an O(n) scan (§4). `AnyVal` is for genuinely unknowable shapes only.
2. **Use `{String:T}` for dictionary data**, not an open object. It's an O(1)
   hashed `LinMap`, not an O(n) association list.
3. **Use the fusable eager combinators** (`map`/`filter`/`reduce`/`for`) in chains
   — they fuse to a single zero-allocation loop. A literal lambda (capturing or
   not) inlines; a named no-capture callback to `find`/`some`/`every`
   devirtualizes.
4. **Pass named no-capture functions** to the combinators that devirtualize them,
   rather than capturing closures, where you have the choice.
5. **Use concrete scalar arrays** (`Int32[]`, `UInt8[]`, …) — they're packed,
   unboxed, contiguous buffers; avoid the boxed `Number` union (~3.6× slower).
6. **Keep tail recursion in tail position** — it compiles to a constant-stack loop.
7. **For shared state, use `Frozen<T>`** for load-once read-only reference data
   (immortal, zero-copy, lock-free reads) and `Shared<T>` only for genuine shared
   *mutable* state.
8. **Break reference cycles manually** (null a field) — there is no cycle collector.
9. **`freeze` load-once, never-mutated data** (e.g. the return of a `loadData`/index-build function).
   `frozen(v)` deep-immortalizes the graph (retain/release become no-ops for the rest of the program — the
   LIN_NO_RC ceiling showed RC is pure overhead for program-lifetime retention) **and** repacks its 0xFD
   pointer-spine record arrays to compact 0xFE inline (~48 B/record saved). Build naturally with `push`, then
   `freeze` once you're done mutating. Only freeze genuinely read-after-this data; a frozen value is never
   reclaimed until process exit.

---

## Provenance

Synthesized from the `docs/DECISIONS.md` perf ADRs
(014/015/016/024/028/034/040/044/045/055), the `benchmarks/` + `benchmarks/compare/`
suites, and the perf/cleanup work merged through this codebase's history. All
cross-language and typed-vs-`AnyVal` numbers are measured (`compare.sh` and the RAPTOR
A/B harness); every quantitative claim is cited to its measured source. The path-n
learnings table (§5) is the consolidated record of the perf-investigation paths.
