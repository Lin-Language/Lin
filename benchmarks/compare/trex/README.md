# T-REX: Lin, Rust and Node.js

Three versions of **T-REX** (Transfer-Ranked EXploration), a journey planner for public transport,
written from one specification and checked against each other stage by stage.

T-REX answers "earliest arrival and fewest trains" queries, for one departure time or for every
departure in a range. It is Trip-Based routing plus a nested partition of the network: each transfer
between two trains is ranked by the lowest level at which it is needed, and a query skips most of
the transfers far from its source and target.

- J. Sauer, P. Steil, S. Witt, *T-REX: Fast and Dynamic Journey Planning for Continental-Scale Public
  Transit Networks*, ESA 2026, [arXiv 2605.18778](https://arxiv.org/abs/2605.18778).
- The authors' C++ is [PatrickSteil/TREX](https://github.com/PatrickSteil/TREX) (MIT). None of it is
  copied here.

[`SPEC.md`](SPEC.md) says exactly what every version computes, down to the numbering and the
checksum of each stage. It follows the paper, with these additions for real timetables: pick-up and
set-down restrictions, walks with opening hours that are not chained, change times, trains that
carry on as another train, and three days of service around the date asked about.

## Layout

| Path | What it is |
|---|---|
| `lin/` | idiomatic Lin |
| `rust/` | Rust, standard library only; also the proof of correctness |
| `node/` | TypeScript run by Node.js, no packages |
| `feeds.py` | rebuilds the feeds from their public sources |
| `bench.py` | builds the three, checks that they agree, times them |

## Running

Needs Rust, Node.js 26, Python 3 and what building Lin needs; `gb` and `de` also need `npm`.

```sh
python3 -I benchmarks/compare/trex/feeds.py --feeds gtfs     # GB rail, a 30 MB download
python3 benchmarks/compare/trex/bench.py                     # about a minute once built
```

`bench.py` fetches the rail feed itself if it is missing. Every count and checksum, of the setup
stages and of the queries, must be the same in every program run, or it fails. To time the large
feeds:

```sh
python3 -I benchmarks/compare/trex/feeds.py                  # all four
python3 benchmarks/compare/trex/bench.py benchmarks/compare/trex/data/de --queries 50 --runs 1
```

| Feed | Contents | Trips a day, about | Levels | A run of `bench.py` |
|---|---|---|---|---|
| `gtfs` | GB rail ([gb-transit](https://github.com/planarnetwork/gb-transit)) | 18,000 | 5 | 1 minute |
| `tfl` | GB rail and TfL (gb-transit) | 24,000 | 5 | 3 minutes |
| `gb` | GB rail, TfL and every bus ([Bus Open Data Service](https://data.bus-data.dft.gov.uk/)) | 580,000 | 10 | 25 minutes |
| `de` | Germany ([gtfs.de](https://gtfs.de/) free feed) | 820,000 | 10 | 20 minutes |

The run times are for 8 cores of a shared machine with the tools already built, with `bench.py`'s
defaults for `gtfs` and `tfl` and `--queries 50 --runs 1` for `gb` and `de`. Most of the large
feeds' time is the Trip-Based full-day queries, which take about half a second each, and the ranks.

The defaults are the feeds of late December 2026 and the service date 2027-01-12. The publishers
replace their files, so later runs need newer dates (`feeds.py --help`), and their counts and
timings are not comparable with the ones here. Each source has its own licence; no data is kept in
this repository. A run on `gb` or `de` needs about 7 GB of memory; merging the feeds needs more.

The tests of each version:

```sh
cargo test --release --manifest-path benchmarks/compare/trex/rust/Cargo.toml
(cd benchmarks/compare/trex/node && npm test)
target/release/lin test benchmarks/compare/trex/lin/src
```

## Huge pages

A full-day range query on `de` runs 10 to 15% faster with its memory in huge pages, so the
programs are compared that way as well as how they come. A Lin program's allocator (mimalloc) asks
for transparent huge pages itself. glibc's `malloc`, which the Rust program uses, does not where
the system setting is `madvise`. `bench.py` therefore runs the Rust version a second time with
`GLIBC_TUNABLES=glibc.malloc.hugetlb=1`. glibc 2.36 ignores that setting in about half of all
processes, so `bench.py` watches `AnonHugePages` and restarts a run that has none. When timing by
hand, check it too, or preload an allocator that asks for huge pages.

## How the answers were checked

Agreement between three versions written from one specification would not show that any of them is
right. The Rust folder therefore has a round-based RAPTOR, and a range RAPTOR, written over the same
lines, walks and change times but sharing nothing with the Trip-Based code, and two programs that
compare:

```sh
cd benchmarks/compare/trex/rust
cargo run --release --bin verify -- <feed> --date 20270112 --date 20270117 --levels 1,3,5,7,9
cargo run --release --bin verify_range -- <feed> --two-hours 1000 --day 200 --levels 5
```

Both require the same Pareto set from RAPTOR, Trip-Based routing and T-REX for every query, and read
each journey back from the query's parent segments to check every leg against the timetable.

What this covered on the default feeds, with no difference and no invalid journey. Query counts are
per set, and there are two sets, `random` and `busy`.

| | `gtfs` and `tfl` | `gb` and `de` |
|---|---|---|
| One departure time, against RAPTOR | 10,000 queries, on a Tuesday, a Saturday and a Sunday with its own walks | 1,000 queries, on the Tuesday |
| T-REX against Trip-Based | (both are compared with RAPTOR) | 10,000 queries |
| Levels | 1, 3, 5, 7, 9; imbalance 5, 10, 25, 40 and 50 at 5 levels | 5 and 10 |
| Two-hour ranges, against range RAPTOR | 1,000 queries | 200 queries, 10 levels |
| Full-day ranges, against range RAPTOR | 200 queries | 50 queries, 10 levels |

The ranges were checked with 1 to 9 levels on the Tuesday and with 5 on the other two days.

## Differences from the authors' C++

Their program and this Rust version were compared on the same questions, which needs a "plain"
folder both read alike, because their reader models less than the specification:

| | Authors' program | Here |
|---|---|---|
| Pick-up and set-down restrictions | not read | honoured |
| Walks | symmetric, always open, assumed closed under chaining | directed, opening hours, one between trains |
| Change time | taken off departures, also after a walk | added on arrival |
| Trains carrying on as another (`transfer_type` 4) | ignored | through trips |
| Walk-less stops within 10 m | joined | not joined |
| A hop taking no time, a trip going back in time, an identical or dominated trip | rest of trip moved a second, dropped, removed | kept |
| Trips of over 255 calls | split | kept whole |
| Rounds | at most 16 | unlimited |
| Partition | Mt-KaHyPar, weighted or not | the specification's inertial flow |

To compare, write a folder with the stations as stops, one service covering the three days with the
times shifted, the through trips already joined, no restrictions and no change times, walks
symmetric, closed under chaining and always open, and without duplicate or dominated trips. Their
reader then changes nothing. It is a different and easier question than the feed itself, so its
timings do not compare with the tables below.

On such folders, over 10,000 random and 10,000 busy queries: on rail every answer of their RAPTOR,
Trip-Based and T-REX matched this Rust version. On `gb` and `de` their RAPTOR matched on all queries;
their Trip-Based and T-REX missed journeys in 7 of the 20,000 queries on `gb` (their default route-based transfer
reduction; their full one finds them) and 5 on `de` (journeys of more than 16 trips). Their range
query missed 4 of 5,681 full-day journeys over 200 queries on `gb`.

## Not included

Query-only timing from prepared tables, which skips the setup stages, is not offered: only two of
the three versions had it, one by rewriting its sources.

## Results

T-REX range queries, milliseconds per query for one thread, random / busy, 200 queries of each set.
`gb` and `de` use 10 levels, `gtfs` 5. The full day is the headline measure, on `de` first.

| Feed, range | Lin | Rust | Rust, huge pages | Node.js |
|---|---|---|---|---|
| `de`, full day | | | | |
| `gb`, full day | | | | |
| `gtfs`, full day | | | | |
| `de`, two hours | | | | |
| `gb`, two hours | | | | |
| `gtfs`, two hours | | | | |

Against the authors' C++, on the plain folders described above (a different question from the feed,
so these compare only with each other):

| Feed, range | Rust | Rust, huge pages | C++ | C++, huge pages |
|---|---|---|---|---|
| `de`, full day | | | | |
| `gb`, full day | | | | |
| `de`, two hours | | | | |
| `gb`, two hours | | | | |
