# RAPTOR cross-language benchmark results

Complex-query benchmark over the full UK National Rail GTFS feed (~240k trips, 2.37M
stop_times). Two workloads, **load time and query time reported separately** (the
setup cost — parsing + index build — is one-time and should not be conflated with
per-query cost).

Run it yourself: `benchmarks/compare/raptor/bench.sh` (see "Reproducing" below).

## Workloads

- **GROUP** — the 24 group-station origin/destination-set queries from the reference
  `test/performance.ts`, each planned at 10:00 on 2025-09-02 with the default
  `MultipleCriteriaFilter` (earliestArrival + leastChanges). Origin/destination *sets*
  (e.g. all four Birmingham stations → 18 London terminals).
- **RANGE** — "next 20 journeys departing after 08:00" for 5 city pairs: the RangeQuery
  profile loop (plan, advance past the earliest departure, repeat) capped at 20.

## Phases (the load/query split)

| phase | what | one-time? |
|-------|------|-----------|
| LOAD  | parse the CSV feed → trips/transfers/interchange | yes (setup) |
| PREP  | build the RAPTOR indexes (`RaptorAlgorithmFactory.create`) | yes (setup) |
| GROUP | the 24 group-station queries | per-query work |
| RANGE | next-20 × 5 pairs | per-query work |

`setup = LOAD + PREP`; `query = GROUP + RANGE`.

## Results (single machine, back-to-back, min ms)

The four other languages, measured by `bench.sh` back-to-back:

```
lang     |      LOAD      PREP |     GROUP     RANGE |     setup     query
---------+---------------------+---------------------+----------------------
node     |    1859.3     785.2 |    4499.4   12457.8 |    2644.5   16957.2
go       |     879.0     527.9 |    4375.0   12806.7 |    1406.9   17181.7
rust     |    1036.4     504.7 |    7054.8   20344.9 |    1541.1   27399.7
python   |    6710.3    2779.1 |   11739.5   48249.2 |    9489.4   59988.7
```

Lin is not in this table: measure it with `LANGS=lin benchmarks/compare/raptor/bench.sh` (release
compiler and runtime; method in `docs/PERFORMANCE.md`).

### Correctness gate (all languages agree)

Every language computes identical order-independent digests, so they all did the same
work. Each journey contributes `(dep % 1e9 * 1000003 + arr % 1e9 * 31 + legs) % 1000000007` (64-bit), where `dep`/`arr`
are its departure and arrival times and `legs` its leg count, summed modulo 1000000007 over the journeys of a workload.
The digest covers times and leg counts, not leg contents; the Lin unit suite checks those. Results:

- Full GROUP (24 queries): **39 journeys, digest = 26203913** — all five ✓
- Full RANGE (next-20 ×5): **100 journeys, digest = 773022892** — all five ✓
- Combined: **139 journeys, group=26203913 range=773022892** — node, go, rust, python,
  **lin** all agree. Lin now completes the full GROUP+RANGE workload (not a reduced
  sub-run), byte-identical to the other four.

## Observations

- **Go is fastest** overall (setup 1.4 s, query 15.9 s). Node is close on query
  (16.7 s) with a heavier load. Both beat Rust here.
- **Rust is slower than Go/Node on the query phase** (27.6 s vs ~16 s) — reproducible,
  not a measurement fluke. The faithful Rust port uses `Rc<Trip>` and clones in the
  journey-reconstruction path; its per-journey allocation is heavier than Go's. (A
  perf-tuned Rust port could close this, but the goal was a faithful 1:1 port.)
- **Python** is the slowest of the fast four (~5–7× Go on setup, ~3.5× on query) —
  expected for CPython on an allocation- and dict-heavy workload.
## Reproducing

```bash
cd <repo>
# one-time: extract the feed
mkdir -p benchmarks/compare/raptor/data
tar xzf benchmarks/compare/raptor/gtfs.tar.gz -C benchmarks/compare/raptor/data

# fast four (recommended):
LANGS="node go rust python" benchmarks/compare/raptor/bench.sh
RUNS=3 LANGS="node go rust python" benchmarks/compare/raptor/bench.sh   # min of 3

# include lin (builds a release compiler and runtime first; FAST_BUILD=1 skips the forced runtime rebuild):
benchmarks/compare/raptor/bench.sh
```

Each language's `bench` entry point:
- node:   `node bench.js [dataDir]`
- go:     `go run ./cmd/bench [dataDir]`
- rust:   `cargo run --release --bin bench -- [dataDir]`
- python: `python3 bench.py [dataDir]`
- lin:    `target/release/lin run lin-manually-typed/src/bench.lin` (data dir hardcoded)

All emit the same `LOAD/PREP/GROUP/RANGE/DIGEST` line format, which `bench.sh` parses.
