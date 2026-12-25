# Lin cross-language comparison suite

A self-contained suite that compares **Lin** against **Go, Rust, Java, C#, Nim, Python and
Node.js** on nineteen identical workloads, and prints a single table of min
wall-clock milliseconds (lower = faster).

The first seven (`dijkstra`…`async_io`) are macro/realistic + concurrency
workloads; the last four (`nbody`, `knucleotide`, `binarytrees`, `revcomp`) are
ports of the classic numeric/string/hash/allocation micro-benchmarks that every
standard cross-language suite (Computer Language Benchmarks Game, Are-We-Fast-Yet,
kostya) treats as table stakes, added so the set covers the float, string,
hash-map and GC/refcount axes the original seven did not.
The last six (`closures`, `optres`, `bytecode`, `analytics`, `csvparse`, `hashjoin`)
are code shapes the classic set does not exercise: closures stored in records and
composed, optional/error values in a hot loop, tagged-union dispatch over an array,
non-fused record-array combinators, string splitting/indexing/building, and
integer- plus string-keyed map read-modify-write. A JSON round-trip workload is not
included because Rust has no JSON in its standard library and the suite uses no
third-party packages. `lists` is the everyday list and iteration vocabulary over
numbers, strings and records, including the in-place edits of a list.
`sudoku` is plain backtracking, the only one with a short loop that is fully unrolled, many bounds checks on one
list and recursion that undoes its writes.

This is **indicative, not authoritative**. It measures whole-process wall-clock
on one machine — it is *not* a definitive cross-language ranking. See
[Caveats](#caveats).

It is separate from the Lin-only harness (`benchmarks/run.sh` +
`benchmarks/*.lin`), which times *only* compiled Lin binaries against each other
across code changes. Nothing here touches that harness.

## What it measures

For each (workload, language) the runner does one un-timed warm-up run, then
`RUNS` timed runs of the **whole process**, and reports the **min** (most
reproducible for CPU-bound work) and also records the **median** over the runs in a second table. The
timed region is the entire process: it **includes process startup, interpreter
launch / JIT warm-up**. That startup cost is a
real, interesting difference between a compiled native binary (Lin, Rust, Go)
and an interpreter/VM (Python, Node), so it is deliberately included rather than
factored out.

Lin and Rust binaries are built once per run and timed; Go is built with
`go build`; Nim with `nim c`; Java is compiled with `javac` to a scratch class
directory and timed as `java -cp <dir> <Workload>`; C# is built in Release from a
generated per-workload project in the temp directory and timed as the built apphost
(never `dotnet run`). Compilation is always outside the timed region. Python and Node
run their scripts directly.

## The nineteen workloads

`compare.sh` runs eighteen of them: `async_io` is latency-bound (see below) and is not in
`ALL_WORKLOADS`; run it directly if wanted.

Every implementation prints **exactly one** stdout line `RESULT=<int>` (all
other logging goes to stderr); the runner uses that value as a correctness gate
(see [Reading the table](#reading-the-table)). Parameters are identical across
all languages and are the single source of truth:

| Workload   | What it exercises | Fixed parameters | Pinned `RESULT` |
|------------|-------------------|------------------|-----------------|
| `dijkstra` | In-code graph generation + linear-scan-PQ shortest path (pure algorithm, no file I/O) | N=90000 nodes, ~750k edges, source `n0`, target `n89999` | `216225834` |
| `interp`   | Expression interpreter: tokenize → recursive-descent parse → tree-walk eval | REPS=600000 over 8 fixed exprs | `627600000` |
| `parallel` | CPU-bound fan-out across threads/processes | START=27, ITERS=1700000000, CHUNKS=8 | `12317714077200` |
| `recursion`| Recursive call overhead (`fib`) + iterative loop (`sumTo`) | FIB_N=44, SUM_N=50000000 | `702658737934861131` |
| `pipeline` | Eager `map`/`filter`/`reduce`, materializing each stage | N=20000000, REPS=40 | `5333343466666692` |
| `records`  | Record-access-bound: thread one struct through field-read + reconstruct cycles (constant-offset struct-layout field access) | N=400000000, MOD=2147483647 | `140736894` |
| `async_io` | I/O-bound bounded concurrency (latency/overlap, not runtime speed) | TASKS=200, SLEEP_MS=50, CONCURRENCY=50 | `40000` |
| `nbody`    | Floating-point numerics: symplectic n-body integrator (Float64 mul/add + sqrt over body pairs) | N=30000000 steps, dt=0.01, 5 bodies | `-171649496` |
| `knucleotide` | String-keyed hash-map throughput + per-window substring allocation (k-mer frequency count) | N=40000000 bases, K=8 | `24453572421` |
| `binarytrees` | Allocation / refcount-vs-GC churn: bottom-up allocate + traverse + reclaim many 2-pointer nodes | MIN_DEPTH=4, MAX_DEPTH=19 | `136664414` |
| `revcomp`  | Byte-buffer throughput: generate + reverse-complement + checksum a large contiguous buffer | N=100000000 bases | `933549858` |
| `closures` | Closure-heavy: capturing closures from factory functions stored in typed records in an array, folded by a user-defined higher-order fn and composed into one nested closure | EVENTS=6000000, HANDLERS=16, M=1000003 | `5750622676796` |
| `optres`   | `T \| Null` / `T \| Error` values returned, forwarded through a second function and matched on every iteration of a hot loop | EVENTS=150000000, M=1000003 | `21566359230578675` |
| `bytecode` | Sum-type dispatch over an array: a stack-machine VM whose program is an array of a tagged union of instruction records, matched per executed instruction | N=80000000 loop iterations (1.2B instructions) | `419096202933670` |
| `analytics`| Record-array data processing with the non-fused combinators: `partition`, `sortBy`, `slice`, `groupBy`, `minBy` | ROWS=60000, ROUNDS=600, TOP=500 | `17617927848` |
| `csvparse` | String processing: build a CSV with interpolation + `join`, `split` lines and fields, parse ints, `charCode` scan, build output strings | ROWS=20000, ROUNDS=300 | `79133736` |
| `hashjoin` | Hash-map heavy: join an event stream against a customer table with an integer-keyed map and string-keyed read-modify-write totals | CUSTOMERS=60000, EVENTS=32000000 | `40288022443` |
| `lists` | Everyday list and iteration operations over numbers, strings and records, on many short lists and on long ones; stacks, insertion and removal by index, sorted insertion, front removal | REPS=570, SHORTS=1000, NUMBERS=5000, WORDS=2000, ROUNDS=88, PARTICLES=50000, PRODUCTS=20000, SHORT_RECORDS=1000, EDIT_REPS=100, EDITS=4, SORTED=1000, QUEUE=3000 | `171279619` |
| `sudoku` | Plain backtracking over a flat 81-cell grid: short loops that are fully unrolled, many bounds checks on one list, recursion with undo | REPS=270 over 3 puzzles | `6421` |

Workload sizes are chosen so the Lin build runs roughly 1-2 s (on the reference
development machine) and the fastest compiled language (Lin, Rust or Go) runs for at
least ~500 ms (`pipeline` and `recursion` are the exceptions: Lin fuses the whole
pipeline, and unrolls `fib` until its repeated calls merge, so both finish in tens of ms
while other languages take seconds), so fixed overhead (process start, thread spawn) is a small
fraction and a 10% change is measurable — a workload that finishes in ~10-100ms
hides the real per-operation gap behind startup and noise (see the scaling notes in
`## Caveats`). Python versions are kept in step with the same constants but are
not run at these sizes (they take minutes). Peak memory per process stays under ~1 GB
(`revcomp` N=100M is ~0.8 GB in Lin). The slowest compiled/JIT leg is Node on
`parallel` (~23 s), then `records` (BigInt, N=400M, ~8.5 s).

Per-workload checksum definitions:

- **dijkstra**: `dist[target] * 1000003 + (sum of all finite dist values mod 1e9)`,
  in 64-bit, where `target` is node `N-1`. "Finite" means `dist < 1000000000` (the
  infinity sentinel). The graph is generated IN CODE (no file read) by a portable
  Park-Miller MINSTD generator (`state = state*16807 mod 2147483647`, seed 1234; every
  intermediate `< 2^53`, so it is bit-identical across i64/int64/Python-int/JS Number),
  so every language builds the identical graph in memory and the timed region is the
  algorithm itself — not file I/O or parsing. For N=90000 → `216225834`.
- **interp**: a faithful port of `examples/calc/` — a tokenizer → recursive-descent
  parser (`expr = term (('+'|'-') term)*`, standard precedence) → tree-walking
  evaluator, run over 8 fixed integer expressions REPS=600000 times. Tokens are a
  tagged union (`Token = TNum | TOp | TLParen | TRParen`, Rust's `enum Tok`) and the
  AST is a recursive one (`Ast = Num | BinOp`, Rust's `enum Ast`). Every
  expression evaluates successfully (no div-by-zero) and uses truncating integer
  division, so the result is deterministic. `RESULT` = sum of all evaluated values
  = (14+20+10+24+21+10+31+916) × 600000 = `627600000`. This is a second *generalized*
  workload (like dijkstra): unlike the micro-benchmarks below it stresses
  per-iteration allocation (token arrays + AST nodes), string scanning, recursion,
  and tagged-union dispatch over both tokens and AST nodes — representative of real interpreter/parser code.
- **parallel**: sum of the 8 chunk results. Each chunk runs `walk(27, 1700000000)`,
  a Collatz-style integer walk (`next = 27 if start==1 else start/2 if even else
  3*start+1`) accumulating `steps + start` in 64-bit. One chunk = `1539714259650`,
  ×8 = `12317714077200`.
- **recursion**: `fib(44) * 1000000007 + sumTo(50000000)`. `fib(44)=701408733`,
  `sumTo(50000000)=1250000025000000` → `702658737934861131`.
- **pipeline**: `range(0,N).map(x=>x*2).filter(x=>x%3==0).reduce(0,+)` for
  N=20000000 per repetition, repeated for REPS=40 repetitions where repetition `r`
  pipelines `range(r, r+N)` (so no two repetitions are identical); `RESULT` is the sum
  over all repetitions → `5333343466666692`. (The `r=0` repetition alone is the
  original `133333326666666`.)
- **records**: a single 6-field struct `State{a..f}` (all Int64) initialised `1..6`,
  threaded through N=400000000 read-all-6 / reconstruct-all-6 cycles via a bounded
  LCG-style mix kept in `[0, MOD)` (`MOD=2147483647`), then `RESULT = (a+b+c+d+e+f) % MOD`.
  Because every value stays under 2^31 the per-iteration math is bit-identical across
  i64/int64/Python-int and JS **BigInt** (the transient pre-mod product
  `a*1103515245 ≈ 2.3e18` exceeds 2^53, so `records.js` uses BigInt). Field access
  dominates: this is the workload Lin's **sealed-record struct layout** accelerates —
  the named all-scalar `type State` is laid out as a packed heap struct, so each field
  read is a constant-offset load instead of a boxed string-keyed `lin_object_get` hash
  lookup. (Measured Lin-to-Lin: the same code typed `State: Json` ran ~4× slower.) →
  `140736894`.
- **async_io**: `sum_{i=0..199}(i*2+1) = 200*200 = 40000`. NOTE: this workload is
  latency-bound — every language pins to the `ceil(TASKS/CONCURRENCY)*SLEEP_MS`
  sleep floor, so it tests concurrency *overlap*, not runtime speed (see the source
  comment in `async_io.lin`).
- **nbody**: the Computer Language Benchmarks Game "n-body" — a symplectic-integrator
  simulation of the Sun + four Jovian planets, N=30000000 timesteps of `dt=0.01` over
  all 10 body-pairs, in Float64. This is the suite's only **float-dominant** workload
  (the axis CLBG/Are-We-Fast-Yet/kostya all lead with). `RESULT = trunc(energy * 1e9)`
  after the run → `-171649496`. **FP determinism:** every product is bound to a local
  *before* any add/subtract, so no backend contracts a multiply-add into an FMA (which
  would change the last bit); all five run the identical f64 op sequence in the same
  pair order, so the (non-associative) energy sum is bit-identical and the truncated
  checksum agrees. Lin uses 7 parallel flat `Float64[]` arrays and writes the time-step loops as
  tail-recursive (TCO) loops so the number reflects float arithmetic, not loop-driver
  overhead.
- **knucleotide**: a k-mer frequency count — a deterministic Park-Miller MINSTD
  generator (`state = state*16807 mod 2147483647`, seed 42; every intermediate < 2^53
  so it is bit-identical across i64/int64/Python-int/JS Number) builds an N=40000000-base
  ACGT sequence; a sliding K=8 window is counted into a string-keyed map. This exercises
  the **string-keyed hash + per-window substring** path — the counterpart to `records`,
  which deliberately measures the sealed-struct const-offset *fast* path; knucleotide
  measures the `lin_map_get`-style hashing path `records` avoids. `RESULT = (sum over
  keys of count²) + (distinct key count)` (order-independent) → `24453572421`.
- **binarytrees**: the Computer Language Benchmarks Game "binary-trees" — bottom-up
  allocate many short-lived 2-pointer tree nodes, traverse each to a node-count
  checksum, and reclaim them, for even depths `MIN_DEPTH=4..MAX_DEPTH=19`. There is
  almost no arithmetic: the workload **is** allocate + traverse + reclaim, so it measures
  Lin's reference-counting allocator against Go's and Node's tracing GCs (a node is a
  named record with two optional children). `RESULT = stretchCheck + (sum of all
  iteration checks) + longLivedCheck` (the long-lived tree is referenced after the churn
  loop so it stays alive across it) → `136664414`.
- **revcomp**: a checksum form of the Computer Language Benchmarks Game
  "reverse-complement" — the same Park-Miller generator fills an N=100000000-base ACGT
  buffer; it is reverse-complemented (`A<->T`, `C<->G`, read back-to-front) into a second
  buffer; then a rolling checksum `h = (h*31 + code) mod 1000000007` is folded over the
  result (`h < 1e9` keeps `h*31 < 2^53`, so it is bit-identical across all languages).
  This is large contiguous-buffer **allocate + write-pass + read-pass** — a memory-
  bandwidth / flat-array workload distinct from `binarytrees`' small-object churn
  (Lin uses flat scalar `UInt8[]` buffers, its strong path) → `933549858`.
- **closures**: EVENTS=6000000 Park-Miller draws (seed 7, `x = state mod 1000003`) are
  each pushed through 16 handler closures twice: once by a user-defined `applyAll`
  that folds over an array of `{ kind, run }` records, once through a single closure
  built by composing the handlers in reverse order. Handlers are made by a factory
  (`kind = i mod 4`, `k = i+1`): `(x+k)%M`, `(x*(k+1))%M`, `x/2 if even else (3x+k)%M`,
  `(x*x+k)%M`. `RESULT` = sum of `applyAll(x) + chain(x)` → `5750622676796`.
  Exercises closure creation/capture, indirect calls through record fields, and
  closures returning closures.
- **optres**: EVENTS=150000000 draws (seed 99, `x = state mod 1000003`). `halve(x)`
  returns `x/2` or `Null`, and is applied again to a non-null result; `divide(x, x mod
  7)` returns an `Error` when the divisor is 0, flows through `addOne` (which forwards
  an `Error`), and is matched. The error is one shared preallocated value in every
  language (a static `&str` in Rust, a sentinel `error` in Go, a constant object in
  JS), so the workload measures the optional/result representation and `match`, not
  error allocation. `RESULT = sumA + sumB + misses*1000003 + errs*1000000007` →
  `21566359230578675` (> 2^53, so `optres.js` combines the totals in BigInt).
- **bytecode**: a stack-machine VM over an array of a 9-way tagged union of
  instruction records (`push`/`load`/`store`/`add`/`sub`/`mul`/`mod`/`jnz`/`halt`),
  dispatched per executed instruction. The program loops N=80000000 times computing
  `acc = (acc + i*i + 7) mod 1000003`; 15 instructions execute per iteration.
  `RESULT = acc*1000000007 + steps` → `419096202933670`. Rust uses an `enum`, Go an
  interface with a type switch, JS/Python objects/dicts tagged by `op`.
- **analytics**: a ROWS=60000 table of `{ id, region, qty, price, score }` rows
  (seed 2024). Each of ROUNDS=600 rounds with threshold `t = (round*7) mod 100`:
  `partition` by `score >= t`; `sortBy (price*100000 + id)` and take the first
  TOP=500 (the key is unique, so every language's sort agrees); `groupBy region` over
  the rest, folding each group to `count*31 + cheapest price` (`minBy`); and `minBy
  (qty*100000 + id)` over the passing rows. Rows are shared references through every
  stage (pointers in Go, `&Row` in Rust). `RESULT` = sum over rounds → `17617927848`.
- **csvparse**: ROUNDS=300 rounds, each building ROWS=20000 lines
  `"<i>,item<a>,<b>,<c>"` (seed 31, carried across rounds) with interpolation, joining
  them with a newline, splitting back into lines and fields, parsing the integers,
  hashing the name field with a `charCode`/byte loop (`h = (h*31 + c) mod 1e9+7`) and
  building an output string `"<name>:<qty*price>"` per line. `RESULT` = the running
  `total` → `79133736`. ASCII only, so byte and code-point lengths agree.
- **hashjoin**: an integer-keyed customer map (`id = i*5+1 -> region`, CUSTOMERS=60000)
  joined against EVENTS=32000000 draws (seed 5, `id = state mod 300000`, `amount =
  (state/1000) mod 1000`). A hit does a string-keyed read-modify-write
  (`totals["c<id>"] += amount`); a miss increments an integer-keyed counter
  (`id mod 1024`). `RESULT` folds both maps in a fixed order → `40288022443`.
- **lists**: seed 4321 builds the stored lists once: 1000 short `Int32` lists of 8 to 16
  items, 5000 numbers, 2000 six-letter words, 50000 `Particle` records (numbers and a
  boolean) and 20000 `Product` records (numbers and two strings), plus a sorted copy of each
  record list and 1000 short record lists taken from the sorted particles. Every repetition
  draws a salt and folds each operation's result into `h = (h*31 + v) mod 1000000007`.
  REPS=570 repetitions cover numbers and strings: map/filter/reduce chains, some/every/find
  stopping at varying positions and scanning to the end, indexed callbacks (also after a
  filter), sum/min/max, take/drop/slice, concat, reverse, zip, sliding, chunk, unique,
  sortBy, indexOf/contains, flatMap and join. ROUNDS=88 rounds, a little under a third of Lin's time,
  cover records: build with map, scans of one and several fields in creation and sorted
  order, min/max by field, filter, some/every/find, sortBy, map to new records and to
  numbers, flatMap, group by a string field, and one pass that updates `score` in place.
  No scan of the sorted list reads `score`, so a sorted list that shares its records and one
  that holds copies give the same result. EDIT_REPS=100 repetitions, about a seventh of
  Lin's time, edit lists in place: each of the short lists is used as a bracket-matching stack
  (push, pop) and the 5000 numbers as an undo history; copies of the short number lists, of
  1000 short word lists and of the short record lists have EDITS=4 items removed by index and
  inserted elsewhere, then one more removed; SORTED=1000 numbers are inserted one at a time at
  their place in a sorted list, found by binary search; and QUEUE=3000 numbers are taken off
  the front of a list one by one. → `171279619`.
- **sudoku**: three puzzles, each parsed into a flat grid of 81 integers (0 empty) and solved
  by plain backtracking, no bit masks or candidate sets: take the next empty cell, try the
  digits 1 to 9 that are in none of its row, column and box (one loop of nine steps that stops
  at the first conflict), recurse, and empty the cell again if that leads nowhere. REPS=270
  repetitions. `RESULT` = `checksum = (checksum*31 + digest) mod 100003` over the solved grids,
  where `digest` = the sum of `digit * (cell+1)`, mod 100003 → `6421`.

## How to run

```bash
benchmarks/compare/compare.sh                    # all workloads; lin rs go java cs nim js (python is opt-in)
benchmarks/compare/compare.sh recursion          # only workloads matching "recursion"
RUNS=10 benchmarks/compare/compare.sh            # more samples (default 5)
LABEL=mybox benchmarks/compare/compare.sh        # tag the results file (default: git short sha)
LANGS="lin rs go py js" benchmarks/compare/compare.sh  # include python (very slow at these sizes)
USE_HYPERFINE=1 benchmarks/compare/compare.sh    # use hyperfine if installed (auto = if present)
FAST_BUILD=1 benchmarks/compare/compare.sh       # skip the forced lin-runtime rebuild
```

`LANGS` defaults to `lin rs go java cs nim js`: the Python versions take minutes per workload at
the deepened sizes (and use several GB on `revcomp`), so they are opt-in. `LANGS` accepts both the short keys and friendly aliases:
`lin`, `rs`/`rust`, `go`/`golang`, `java`, `cs`/`csharp`/`c#`/`dotnet`, `nim`, `py`/`python`,
`js`/`node`/`nodejs`.

Results are written to `benchmarks/compare/results/<LABEL>.txt` and echoed to
stderr. `benchmarks/compare/summarize.py results/<LABEL>.txt` prints each language's
geometric mean relative to Lin (over all workloads, without `pipeline`/`recursion`, and
also without `parallel`)
and lists the workloads where it is faster than Lin.

Like the Lin-only harness, the runner **deletes and rebuilds `liblin_runtime.a`**
before timing the Lin column (unless `FAST_BUILD=1`), because cargo's staleness
detection cannot be trusted across commits/worktrees — a stale archive once
produced a phantom regression. The results header records the archive's md5
(`# runtime:`) so the Lin number is comparable between this suite and
`benchmarks/run.sh` (both use the same release build + forced rebuild).

### Optional: hyperfine

If [`hyperfine`](https://github.com/sharkdp/hyperfine) is installed, pass
`USE_HYPERFINE=1` (or rely on `auto`) to use it for the timed runs
(`--warmup 1 --runs $RUNS --export-json`, parsed with `jq`), emitting the same
`(min, median)`. The bash `EPOCHREALTIME` timer is the **default and the
fallback** — hyperfine is never required.

## Reading the table

Rows are workloads, columns are the eight languages (always shown, in the order
`lin rust go java csharp nim python node`). Each cell is one of:

- a number — the **min wall-clock in milliseconds**;
- `--` — the language was skipped (toolchain not installed, or excluded via
  `LANGS`), or no source file exists for that workload;
- `BUILD_FAIL` — that implementation failed to build/run (the error is logged to
  stderr);
- `MISMATCH` — that implementation computed a **different** `RESULT` than the
  reference for that workload.

**Correctness gate.** Per workload, the first available language's `RESULT` is
the reference; every other language is compared to it. Any disagreement flags the
cell `MISMATCH` and adds a line to the correctness footer
(`# correctness: ...`). When all agree the footer reads
`# correctness: all languages agreed ✓`. This guarantees every language did the
*same work* before its timing is meaningful.

## Fairness rules

1. **Matched algorithm beats matched idiom.** Every language runs the same
   complexity, even when that isn't the most idiomatic local form.
2. **Dijkstra uses a linear-scan priority queue in ALL languages** (O(V²)), not a
   binary heap. This avoids writing/diverging five different heaps and keeps the
   benchmark about each language's runtime on identical work rather than about its
   heap library. All five implementations also use the **same data structures**:
   node names `n<k>` are interned to the integer index `k`, and `dist`/`visited`/
   `adj` are integer-indexed arrays with O(1) access, with the PQ as parallel
   arrays + an O(1) swap-remove. (An earlier Lin version reused the string-keyed
   `Json` maps from `examples/dijkstra/` — whose field lookup is an O(n) linear
   scan — which was a data-structure handicap, not a fair language comparison; it
   has been rewritten to match.) The Lin graph is declared as `Edge[][]`, matching the typed
   edge lists of the Rust and Go versions.
3. **Identical sizes / iteration counts** — the fixed parameters above; each
   impl hard-codes the same numbers or reads the same graph files.
4. **Same opt level:** Rust `rustc -O -C target-cpu=native` (Lin also tunes for the
   host CPU by default), Go default-optimized `go build`, Lin
   default O2 (no `LIN_NO_OPT`), Nim `nim c -d:release --mm:orc --passC:-march=native`
   (override with `NIM_FLAGS`). Java and C# use the stock optimising JIT and default GC
   with no flags (both JITs already target the host CPU); the C# project is a plain
   Release build (default tiered compilation and PGO, `unchecked` arithmetic). Python
   and Node run as-is — a documented asymmetry (no AOT level for interpreted/JIT
   runtimes).
5. **Single-thread workloads** (dijkstra, recursion, pipeline) use no threads.
6. **Parallel CPU-bound:** Python uses **`multiprocessing`** (the GIL serializes
   CPU-bound *threads*, so a thread pool would be misleadingly slow), Node uses
   `worker_threads`, Go uses goroutines + `WaitGroup`, Rust uses `std::thread`,
   Lin uses `parallel` over a list of thunks. Fixed worker count 8.
7. **I/O-bound async:** each language's natural concurrent-wait mechanism, with
   **bounded concurrency 50** enforced everywhere (so Lin's thread-per-thunk
   model doesn't finish in a single sleep while bounded languages take ~4×). Rust
   uses a dependency-free fixed pool of 50 sleeping threads (avoids forcing a
   tokio/cargo project); Python uses `asyncio` + `Semaphore(50)`; Node a 50-wide
   promise pool; Go a size-50 channel semaphore over 200 goroutines; Lin a
   `threadPool(50)` + `poolAsync`. These idiom differences are honest and
   intended.
8. **Warm-up** before every timed run.
9. **Dijkstra generates its graph in code, identically in every language** — a
   portable deterministic generator (Park-Miller MINSTD, seed 1234) builds the same
   in-memory adjacency in all five, so there is NO file read or parse in the timed
   region. This isolates the O(V²) algorithm itself (an earlier version read a
   `graph.json`/`graph.txt` from disk, which charged the JSON-native languages a
   parse cost the plain-text readers never paid — a format asymmetry, removed here).
10. **Same machine / same session only.**
11. **lists: every language keeps the same lists and uses its natural record type.**
    Numbers and strings use each language's usual pipeline (Rust iterators, Java streams,
    C# LINQ, Go loops with `slices`, Nim `sequtils` and loops, JS array methods, Python
    comprehensions). Records are stored **inline** in the list in Rust (`Vec<Particle>`,
    `Vec<Product>`), Go (`[]Particle`), C# (`record struct` arrays) and Nim (`seq` of
    `object`); their sorted copies are contiguous in sorted order, and filter and group
    results copy the records (Rust's groups and short-list filter hold references). Java,
    JS and Python store **references**, as Lin does today, so a sorted list points at
    records scattered in creation order. Java uses a `record` for `Product`, and a final
    class for `Particle` because a Java record cannot be updated in place. C# and Java times
    include LINQ and stream set-up on many short lists, which is how such code is normally
    written there, so `lists` measures that style and not the fastest loop each language
    can do. The in-place edits use each language's growable list (`Vec`, a Go slice with
    `slices.Insert`/`slices.Delete`, a JS array, a Python `list`, `ArrayList`, `List<T>`,
    `seq`), and items are taken off the front with that list's ordinary removal, not a deque
    or a re-slice. That removal shifts every remaining item in some of them and not in others.

## Missing-toolchain behaviour

The runner detects each toolchain once at startup, prints a banner
(`toolchains: lin=ok rust=1.95 go=1.26 python=3.11 node=v24 hyperfine=MISSING`)
and a `skipped:` line for anything absent, then **continues with whatever is
present** — it never hard-fails on a missing toolchain and never requires
`hyperfine`. A skipped language's cells are `--`, and the run still exits 0 and
writes a complete table.

The devcontainer provisions `lin`'s toolchain (Rust + LLVM) plus Node, Python and
Go. Java, .NET and Nim are not provisioned: `compare.sh` looks for `javac`/`java`,
`dotnet` and `nim` on `PATH`, then under `$LIN_BENCH_TOOLCHAINS` (default
`$HOME/.local/share/lin-bench-toolchains/{java,dotnet,nim}`) and skips a language it
cannot find. The reference numbers use Temurin JDK 25 (LTS), .NET SDK 10.0.405 (LTS)
and Nim 2.4.4, unpacked from the official release tarballs (checksums verified) with no
system packages; the C# build needs no NuGet access. `hyperfine` is optional and not
installed by default — the bash `EPOCHREALTIME` timer is used unless you install
it and pass `USE_HYPERFINE=1`.

## Caveats

- Whole-process wall-clock includes process startup + interpreter/JIT warm-up;
  for the cheaper workloads that fixed cost is a meaningful fraction of the
  number, especially for Python/Node.
- **JIT warm-up is part of the Java, C# and Node numbers.** The whole process is timed,
  so runtime start and tiered-JIT warm-up are included. An empty program takes about 14 ms
  on the JVM and 15 ms on .NET (0.6 ms Lin, 0.4 ms Nim; 2026-12-19, `docs/PERFORMANCE.md` section 4).
  The cost of warm-up itself was not measured separately.
- **Overflow semantics differ by language.** Rust release, Java and C# (unchecked) wrap
  silently. Nim `-d:release` keeps integer-overflow checks on (it only drops them with
  `-d:danger`); the Nim ports use plain operators wherever the Rust version does not wrap,
  so the checks are a cost Nim pays that Rust does not. Bounds checks are on in every language.
- **Boxing and library containers.** The Java and C# ports use the standard library's
  hash maps (`HashMap<String,..>`, `HashMap<Integer,Integer>`, `Dictionary`), and
  Nim uses `std/tables`; none hand-roll a specialised container, as Rust and Go do not.
  Java boxes `Integer` keys/values in `hashjoin`. Per-window substrings in
  `knucleotide` allocate in Rust, Java, C# and Nim but not in Go (it slices).
- **Where Java, C# and Nim lose to Rust, and what was established** (the cause is
  stated only where it was checked; the rest is left open):
  - `optres`: Rust and Lin (LLVM) compile the data-dependent `Option` tests to `cmov` and
    the `a / b` to a 32-bit `div`; gcc (Nim) and the .NET JIT emit conditional branches and a
    64-bit `idiv`. Narrowing the division, or turning Nim's overflow checks off, did not change
    Nim, C# or Java timings, so those are not the cause; why the branchy code is slower is not
    established. Java's escape analysis fails for `OptionalLong`/`Ok` (one GC per ~1.2 GB;
    the harness version allocates), so the Java port uses small final records
    (`Opt`, `Res`) that C2 does scalar-replace.
  - `analytics`: the time is in the comparator sort of the row handles (Java 76 %, Nim 89 %
    of the process, Rust 52 %). Java `Arrays.sort` (TimSort) and Nim `sort` (merge sort) take
    several times as long as Rust's driftsort on this input; rewriting the Java comparator as a
    plain lambda made no difference. C# (`Array.Sort`, introsort) was not broken down. Why the
    Java and Nim sorts are slower is not established.
  - `parallel`: LLVM unrolls and jump-threads the walk loop; gcc emits the rolled
    three-branch loop. Nim's overflow checks add a further ~10 %.
  - `dijkstra`: Rust auto-vectorises the arg-min scan with AVX-512 (`vpcmpgtq` on `zmm`);
    gcc (Nim) does not vectorise it.
  - `knucleotide`: for Java, building the key `String`s costs about a third of the run
    and the `HashMap<String,..>` lookups the rest; switching `new String(byte[],..)` to
    `String.substring` did not help. The mechanism is not isolated.
- **Java `dijkstra`** keeps each node's edges in a growable `long[]` of inline
  (to, weight) pairs, the closest Java form of `Vec<Vec<(usize,i64)>>`.
- Numbers are **machine-, core-count-, and scheduler-dependent**. The parallel
  and async workloads depend heavily on available cores and the OS scheduler.
- This is **not** a definitive language ranking — it is a coarse, indicative
  same-machine snapshot for orientation.
- Compare runs only from the **same machine in the same session**. Commit a
  results file only as a dated reference point, never as a pass/fail gate.
- **Scale matters — a too-small workload hides the real gap.** Below ~50-100ms,
  fixed overhead (process start, thread spawn) dominates and the cross-language
  ratio collapses toward 1×. Measured examples that drove the current sizes:
  recursion at FIB_N=38 showed a *false* 1.1× (the sumTo loop masked the recursive
  call cost) but 7× at FIB_N=42; parallel at ITERS=30M showed 1.5× (thread-spawn
  bound) but 15× at 300M; dijkstra showed 67× at N=1000 but the ratio *grew* with N
  (super-quadratic Lin cost), settling the choice of N=4000. When adding or
  resizing a workload, target roughly 1-2 s for Lin (and no compiled/JIT language over
  ~20 s) so a 10% change is measurable above startup and scheduler noise.
  (`async_io` is the exception — it is latency-bound by `sleep`, so no size makes
  it reflect runtime speed; it stays as an overlap-correctness check.)

## How the Dijkstra graph is generated

There is no committed graph file — each implementation builds the graph in memory
at the start of the timed region, identically, from a portable deterministic
generator (so the number reflects the algorithm, not parsing). The generator is a
Park-Miller MINSTD LCG, `state = state*16807 mod 2147483647`, seed `1234` (every
intermediate stays `< 2^53`, so the sequence — and therefore the graph and the
checksum — is bit-identical across Lin/Go/Rust i64, Python int, and JS Number).

Graph shape (N=90000 nodes `n0..n89999`): for each node `i`, a forward edge to each
of `i+1 .. i+8` that is in range (weight `nxt%100 + 1`), which guarantees `n0`
reaches `n89999`; then with probability ~0.3 (`nxt%10 < 3`) one extra forward
"skip" edge to a random `j` in `(i, N)` (weight `nxt%100 + 1`). The order of `nxt()`
calls is the single source of truth and is identical in every implementation
(`benchmarks/compare/dijkstra/dijkstra.{lin,py,js,go,rs}`); ~750k edges total.

## Relationship to the Lin-only harness

`benchmarks/run.sh` times only compiled Lin binaries against each other, to guide
Lin codegen/runtime optimisation work across changes. This suite reuses its
patterns (release build, forced `liblin_runtime.a` rebuild, `# runtime:` md5
header, `EPOCHREALTIME` timing, warm-up + min/median) so that the **Lin column
here is directly comparable to the analogous `benchmarks/run.sh` benchmark** —
the constants were chosen to overlap (parallel/recursion/pipeline mirror
`parallel_speedup.lin`, `recursion.lin`, `array_pipeline.lin`). A large
divergence between the two harnesses' Lin numbers would indicate a build/flag
mistake, not a real change.

## Particles (layout study, not in `compare.sh`)

`particles/` times a Lin and a Rust implementation of an in-place simulation of six-`Float32` particles
in several layouts (array of records, shuffled array of records, struct of arrays; Rust `Vec`, field
vectors, `Vec<Box>`, shuffled `Vec<Box>`). `particles/run.sh [RUNS]` builds both, interleaves the variants at
N=1M and N=4096, checks that every variant prints the same `RESULT`, and reports the frame-loop time
(setup is timed separately) and peak RSS. The result is summarised in `docs/PERFORMANCE.md` § Writing fast Lin.
