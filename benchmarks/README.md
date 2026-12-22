# Lin benchmarks

End-to-end runtime benchmarks for **compiled Lin programs**. Each `*.lin` here is
built with the current `lin` binary and the resulting native executable is timed.
This measures the quality of the emitted code (codegen, RC, runtime), not the
speed of the Rust compiler — for that, use `cargo bench` (none wired up yet).

## Running

```bash
benchmarks/run.sh                 # build lin (release), run every benchmark
benchmarks/run.sh recursion       # only benchmarks whose name matches "recursion"
RUNS=10 benchmarks/run.sh         # more samples (default 5)
LABEL=baseline benchmarks/run.sh  # name the results file (default: git short sha)
NO_OPT=1 benchmarks/run.sh        # compile benchmarks with LIN_NO_OPT=1
FAST_BUILD=1 benchmarks/run.sh    # skip the forced runtime rebuild (see below)
```

By default the runner **deletes and rebuilds `liblin_runtime.a`** before timing.
This is deliberate: every benchmark binary links that archive, and cargo's
staleness detection cannot be relied on across commits or worktrees — a stale
archive once produced a phantom 2.5x "regression" that vanished once the runtime
was rebuilt from current source. The results header records the archive's md5
(`# runtime:`) so two result files prove they linked the same runtime. Use
`FAST_BUILD=1` only for repeated runs of an unchanged tree.

Each benchmark is run once un-timed to warm caches, then `RUNS` timed runs; we
report the **min** (most reproducible for CPU-bound work) and **median** wall-clock
in milliseconds. Results land in `benchmarks/results/<LABEL>.txt`.

> Note: `run.sh` truncates the results file for the label it's given on each run,
> and a name filter only writes the matching rows. For a complete baseline run it
> with no filter.

## A/B across two compilers

`benchmarks/ab.sh <lin-binary> <out.tsv> [name-filter]` builds every benchmark with the given `lin`
(all builds first, then timing) and writes `name  min_ms  max_rss_kb  binary_bytes` (`RUNS=5` by default,
runs under `ulimit -v 8000000`). Run it once per compiler and compare the TSVs; `SRCS="a.lin b.lin"` overrides
the benchmark list (e.g. `benchmarks/compare/*/*.lin`). Build `-p lin-runtime -p lin-runtime-shared -p lin` in each tree first.

Two programs share a basename (`benchmarks/recursion.lin` and `benchmarks/compare/recursion/recursion.lin`), so
build them into separate output paths when scripting by hand. A few-percent difference on a call-bound program
(`recursion`) with identical IR and machine code is function-placement alignment, not a regression: diff the
`LIN_EMIT_IR=1` output per function and, where perf is unavailable, use `valgrind --tool=callgrind` for instruction counts.

### Ref-vs-ref regression gate: `scripts/bench_ab.sh <base-ref> <new-ref>`

Builds both refs in release mode in separate worktrees, compiles every `benchmarks/*.lin`, every
`benchmarks/compare/*/<name>.lin` and a short RAPTOR GTFS load (`raptor_load`, skipped if the feed is missing)
with each compiler, then times them interleaved A/B/A/B (min of `RUNS=7`) and prints a table with the delta %.
A program is flagged `SLOWER` when the new ref is more than `THRESHOLD=3` % slower; programs under `MIN_MS=30` ms
are shown but never flagged (ms resolution makes their % meaningless), and suspects are automatically re-timed
with 2x runs before being flagged (`CONFIRM=1`). Exit status is 1 if anything is flagged. Builds run under
`lin-orch/heavy` and timing holds `lin-orch/bench` when those wrappers exist.

Noise floor (origin/master vs itself, two separate builds, 24-core box): programs of 30 ms or more stay within
about +-3% (mean delta about -1%), and sub-30 ms programs swing by tens of percent, so read those rows as noise.
Thread-heavy programs (name contains `worker`, `async` or `thread`) are bimodal when the scheduler places the
cooperating threads freely (`worker_roundtrip` ranges 150-240 ms for one binary), so the script times them
automatically pinned to two CPUs (`taskset -c 2,3`, `PIN_CPUS`), with 21 interleaved samples (`PIN_RUNS`), and
compares the 25th percentile instead of the min; their rows are marked `(pin,p25)` and are stable to about 1%.
`NO_PIN=1` turns this off; `PIN_PATTERN` adds more names. For a one-off look at another program use
`taskset -c 2,3` yourself and compare p25 or the median.

## Comparing before/after a change

```bash
LABEL=before benchmarks/run.sh        # on master / before your change
# ... make the codegen/runtime change, rebuild ...
LABEL=after  benchmarks/run.sh
diff benchmarks/results/before.txt benchmarks/results/after.txt
```

Because absolute numbers depend on the machine, only compare runs taken on the
same hardware in the same session. Commit a results file only as a dated
reference point, not as a pass/fail gate.

**Measure a change on a branch in this same tree, not in a separate worktree.**
Comparing two worktrees' `target/` dirs is how the stale-runtime trap bit us:
each tree builds its own archive and they can drift. The reliable workflow is to
`LABEL=before` on the current branch, switch to the branch with your change in
the *same* checkout, rebuild (the forced runtime rebuild handles this), then
`LABEL=after`. Confirm the two result files share the same `# runtime:` line is
*expected to differ* (that's the point) but that nothing else in the environment
changed.

## What each benchmark targets

The benchmarks that were resized (see the PR history) target roughly 0.5-2 s on the reference machine so that a 10% change is measurable above process-startup noise; `array_pipeline` and `closures` stay near 0.2 s because larger `n` makes their intermediate arrays exceed ~2 GB (and `array_pipeline` hits an erratic slowdown above ~170M elements), and the sub-second `micro_*` files are deliberately small. When adding a benchmark, size it the same way unless memory prevents it. Lengthen a benchmark by raising its size constant, keeping its top-level shape, so earlier results stay comparable.

| File | Hot path exercised |
|------|--------------------|
| `recursion.lin` | Function call/return overhead, TCO trampoline (tail `sumTo`), non-tail self-recursion (`fib`). Mostly unboxed Int32, so isolates call + branch cost. |
| `array_pipeline.lin` | `map`/`filter`/`reduce` over a large range: indirect closure calls, Int32 box/unbox through the `Json` element slot, RC on intermediate arrays, allocation. |
| `object_access.lin` | Object construction + the O(n) linear-scan field lookup in `lin_object`; chained field reads multiply the scan. |
| `string_build.lin` | String allocation with no small-string optimisation, interpolation/concat, string RC. |
| `async_await.lin` | `async`/`await` spawn-per-call overhead: OS thread spawn + env deep-copy (Option C) + join, per round-trip. Trivial thunk, so time is the thread machinery (mostly `sys`). |
| `parallel_speedup.lin` | Real parallel throughput: 8 CPU-bound chunks via `parallel`. Wall-clock should approach one chunk while `user` CPU stays ~8x — measures overlap, not just spawn cost. |
| `thread_pool.lin` | `ThreadPool` enqueue + dispatch + result collection for many short tasks on a bounded pool (queue contention among workers), vs async's spawn-per-call. |
| `shared_lock.lin` | `Shared<T>` `RwLock` acquire/release + copy-in/out under real cross-thread write contention (8 threads × many `withLock` RMWs on one box). |
| `worker_roundtrip.lin` | `Worker` request/reply: mailbox send + handler dispatch + oneshot reply, per blocking `request`, over a long-lived worker thread. |
| `sum_nullable_child.lin` | A recursive sum type with nullable children (`Expr | Null`, issue #87): build a depth-22 tree and sum it through an `Expr | Null` param. Tracks the boxed-union fallback vs the unboxed `SumNode` representation (time and RSS). |
| `sum_nullable_param.lin` | An unboxed recursive sum (`Expr`, non-nullable children) walked through an `Expr | Null` param (issue #87 stage 1, PERFORMANCE.md § Nullable sums): a depth-20 tree summed five times. `Expr | Null` is a raw nullable `*SumNode`; before that representation every call materialized the child subtree. |
| `multifile_hotloop.lin` | Hot loops that live in an imported module and read imported `val`s: `multifile/kernel.lin` loops over module-level globals from `multifile/params.lin` (an imported record, array and scalar), and the main file calls the imported `mix` each iteration. Covers cross-module calls and lazily initialised module-level globals, which the single-file benchmarks cannot see. |

| `micro_*.lin` | 2026-12-02 audit micro-benchmarks targeting the day's correctness changes: `micro_tailrec_walk` (TCO + `P \| Null` build/match), `micro_match_nullable`, `micro_map_rmw` (map read-modify-write), `micro_map_rmw_local` (the same on a parameter and a local map inside a function), `micro_array_push_index` (flat + record arrays), `micro_string_interp`, `micro_closure_loop` (closure creation + indirect calls), `micro_fromjson_map` (`fromJson` of a 50k map + record array), `micro_float32_anyval` (Float32 through `AnyVal[]`). |

These map to the performance findings in the project's perf review (RC traffic,
boxing at polymorphic boundaries, O(n) object field access, no SSO) plus the
concurrency cost model (ADR-041/043/044: copy-by-default transfer, atomic
`Shared` box + lock, immortal `Frozen` reads). When adding an optimisation, add
or extend a benchmark that targets it.

### Reading the concurrency benchmarks

The async/threading benchmarks measure different costs, so compare each against
itself across changes, not against one another:

- `async_await` / `worker_roundtrip` are **latency** benchmarks — per-operation
  round-trip cost (thread spawn, mailbox round-trip). Most of the time is `sys`
  (syscalls / scheduling), so they're noisier than the CPU-bound benchmarks.
- `parallel_speedup` is a **throughput** benchmark — its wall-clock depends on
  core count. On a busy or low-core machine the speedup shrinks; check `user`
  time stays ~Nx wall-clock to confirm the chunks actually overlapped.
- `thread_pool` / `shared_lock` mix dispatch/lock overhead with light work; they
  surface queue and lock contention.

## Caveats

- Timing is whole-process wall-clock (includes process startup + module init),
  so workloads are sized to run long enough (~80 ms+) that fixed overhead is a
  small fraction. Keep new benchmarks in that range.
- `run.sh` uses bash `EPOCHREALTIME`; it needs bash ≥ 5.0.
- This is a coarse macro-harness for guiding optimisation work, not a precise
  microbenchmark framework.
