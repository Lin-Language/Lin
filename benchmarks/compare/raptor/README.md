# RAPTOR — five-language port

A near-direct port of the [planarnetwork/raptor](https://github.com/planarnetwork/raptor)
Round-bAsed Public Transit Optimized Router (a GTFS journey planner) to **Lin, Go,
Rust, Python and Node.js**. Node.js is the golden reference (a faithful, type-stripped
copy of the original TypeScript); the other four are checked against the same unit
tests it passes.

This is the correctness foundation for an eventual cross-language *performance*
benchmark (driven by a real GTFS feed). **Start with the unit tests** — they are
thorough and encode every subtle semantic. The shared semantics every port must
honor are documented in [`PORTING_CONTRACT.md`](./PORTING_CONTRACT.md).

## What's ported

The full journey planner and the transfer-pattern subsystem — every module that has
a unit test in the reference:

- **GTFS**: `Service.runsOn` calendar logic, `TimeParser` (`HH:MM:SS` → seconds).
- **Raptor core**: `QueueFactory`, `RouteScanner` (+factory), `ScanResults`
  (+factory), `RaptorAlgorithm` (+factory).
- **Queries**: `DepartAfterQuery`, `GroupStationDepartAfterQuery` (multi-day
  stitching), `RangeQuery` (profile queries).
- **Results**: `JourneyFactory`, `MultipleCriteriaFilter`.
- **Transfer patterns**: `GraphResults` (DAG merge), `StringResults`.

Skipped (no unit tests / Node-only I/O): `GTFSLoader`, `TransferPatternQuery`,
`TransferPatternRepository`, the worker/CLI entry points, integration/perf tests.

## Running the tests

Each port mirrors the reference's `describe`/`it` names so failures are traceable to
a specific reference case. All run with the language's native test runner and exit
nonzero on failure.

| Language | From | Command | Cases |
|----------|------|---------|-------|
| Node.js  | `node/`   | `node --test "test/*.test.js"` (or `npm test`) | 48 |
| Go       | `go/`     | `go test ./...` | 48 |
| Rust     | `rust/`   | `cargo test` | 51¹ |
| Python   | `python/` | `python3 -m unittest discover` | 51¹ |
| Lin      | repo root | `target/debug/lin test benchmarks/compare/raptor/lin-manually-typed/` | 13 |

¹ Rust and Python add a few extra date-arithmetic sanity tests (`getDateNumber`,
day-of-week, month/year rollover); all 48 reference `it()` cases are covered in every
language.

The Lin suite uses the freshly built `lin` binary, so build the workspace first:
`cargo build --workspace`.

## Single-query runners

Each port has a CLI that loads the feed and plans one journey, printing the same diffable
`JOURNEY` blocks and final `RESULT` line on stdout (timings go to stderr). Arguments are
`[dataDir] [origin] [destination] [YYYY-MM-DD] [HH:MM]`, defaulting to
`../data TBW NRW 2025-09-02 08:00`:

| Language | From | Command |
|----------|------|---------|
| Node.js (reference) | `node/` | `node run.js` |
| Go | `go/` | `go run ./cmd/run` |
| Rust | `rust/` | `cargo run --release --bin run --` |
| Python | `python/` | `python3 run.py` |
| Lin | `lin-manually-typed/` | no single-query runner; `src/bench.lin` is the benchmark (run from the repo root with `target/release/lin run benchmarks/compare/raptor/lin-manually-typed/src/bench.lin`) |

The cross-language benchmark entry points and results are in [`BENCHMARKS.md`](./BENCHMARKS.md);
the loader semantics every port mirrors are in [`LOADER_CONTRACT.md`](./LOADER_CONTRACT.md).

## Toolchains (devcontainer)

Node 24, Go 1.26, Rust/cargo 1.95, Python 3.11, plus the `lin` toolchain. No external
test dependencies: Node uses built-in `node:test`, Python uses stdlib `unittest`
(pytest is not installed), Rust's only dependency is `indexmap`, Go is stdlib-only.
