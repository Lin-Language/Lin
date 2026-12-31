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
query found 4 fewer of 5,681 full-day journeys over 200 random queries on `gb`, and 5 fewer of
21,102 over 200 busy ones.

## Results

Measured on 2026-12-31 on an AMD Ryzen Threadripper 9980X (64 cores, 246 GB), Debian 12, transparent
huge pages in `madvise` mode, with other work on the machine kept low (load at most 5 before a query
run). Lin is master `fe0f12535`, whose compiler speed fixes since 2.3.0 are in 2.3.1. Rust is 1.100.0 and
Node.js 26.15.1; Rust and Lin are built for this processor.

Service date 2027-01-12; `gtfs` and `tfl` use 5 levels, `gb` and `de` 10. Queries run on one pinned
thread. The programs take turns, three rounds; each cell is the median of the three, with the lowest
and highest in brackets, and each run keeps the better of two passes. Every count and checksum was
the same in Lin, Rust and Node.js on all four feeds.

The query timings start from prepared tables, so that the large feeds are not set up again for each
run. The programs that do this are not in this folder; `bench.py` runs the whole program.

"Rust" is the program as it comes, on ordinary pages. "Rust, huge pages" preloads mimalloc, and is
the column to compare with Lin, whose allocator asks for huge pages itself. Node.js runs on ordinary
pages.

### Range queries

T-REX, milliseconds per query, 200 queries of each set. The full day is the headline measure.

| Feed, range, set | Lin | Rust | Rust, huge pages | Node.js |
|---|---|---|---|---|
| `de`, full day, random | 19.09 (19.05-19.31) | 19.38 (19.35-19.49) | 16.85 (16.82-16.92) | 56.78 (56.50-56.80) |
| `de`, full day, busy | 22.82 (22.80-22.94) | 23.45 (23.35-23.49) | 20.36 (20.28-20.40) | 64.80 (64.36-65.09) |
| `de`, two hours, random | 6.29 (6.29-6.32) | 6.62 (6.56-6.63) | 5.74 (5.70-5.74) | 19.36 (19.31-19.61) |
| `de`, two hours, busy | 6.22 (6.18-6.25) | 6.64 (6.59-6.66) | 5.76 (5.74-5.77) | 18.27 (18.20-18.66) |
| `gb`, full day, random | 30.48 (30.34-30.59) | 30.96 (30.86-31.46) | 27.31 (27.15-27.32) | 84.43 (84.29-84.88) |
| `gb`, full day, busy | 42.78 (42.53-42.89) | 43.30 (43.01-44.02) | 38.11 (38.07-38.15) | 111.22 (111.05-112.31) |
| `gb`, two hours, random | 7.26 (7.24-7.27) | 7.75 (7.74-8.04) | 6.79 (6.75-6.79) | 21.63 (21.62-21.70) |
| `gb`, two hours, busy | 8.23 (8.20-8.34) | 8.79 (8.78-8.98) | 7.65 (7.64-7.67) | 23.55 (23.50-23.78) |
| `gtfs`, full day, random | 3.29 (3.27-3.30) | 3.15 (3.14-3.18) | 3.00 (3.00-3.01) | 6.43 (6.40-6.49) |
| `gtfs`, full day, busy | 4.17 (4.04-4.17) | 3.82 (3.81-3.82) | 3.62 (3.60-3.64) | 7.15 (7.04-7.17) |
| `gtfs`, two hours, random | 0.69 (0.69-0.69) | 0.68 (0.68-0.68) | 0.65 (0.65-0.66) | 1.47 (1.45-1.48) |
| `gtfs`, two hours, busy | 0.72 (0.71-0.72) | 0.69 (0.68-0.69) | 0.66 (0.66-0.67) | 1.41 (1.39-1.41) |
| `tfl`, full day, random | 6.59 (6.42-6.63) | 6.21 (6.21-6.23) | 5.84 (5.84-5.90) | 13.30 (13.26-13.52) |
| `tfl`, full day, busy | 10.55 (10.54-10.78) | 9.94 (9.92-9.95) | 9.50 (9.50-9.50) | 18.24 (18.18-18.25) |
| `tfl`, two hours, random | 1.15 (1.14-1.15) | 1.13 (1.13-1.14) | 1.07 (1.07-1.08) | 2.56 (2.55-2.57) |
| `tfl`, two hours, busy | 1.46 (1.46-1.47) | 1.42 (1.41-1.43) | 1.35 (1.35-1.36) | 2.82 (2.81-2.84) |

Lin takes 7 to 15% longer than Rust on huge pages. Against Rust on ordinary pages it is level to
slightly quicker on `de` and `gb`, which is the effect of the page size, and slower on `gtfs` and
`tfl`.

### One departure time

T-REX, milliseconds per query, 2,000 queries of each set.

| Feed, set | Lin | Rust | Rust, huge pages | Node.js |
|---|---|---|---|---|
| `de`, random | 3.26 (3.24-3.30) | 3.22 (3.22-3.27) | 2.79 (2.78-2.80) | 10.02 (9.99-10.16) |
| `de`, busy | 3.09 (3.06-3.15) | 3.07 (3.06-3.10) | 2.64 (2.62-2.64) | 9.05 (9.02-9.15) |
| `gb`, random | 3.31 (3.27-3.38) | 3.30 (3.21-3.32) | 2.88 (2.86-2.89) | 9.82 (9.79-9.87) |
| `gb`, busy | 3.41 (3.40-3.44) | 3.44 (3.35-3.45) | 3.00 (2.99-3.00) | 9.55 (9.52-9.64) |
| `gtfs`, random | 0.33 (0.33-0.34) | 0.30 (0.30-0.30) | 0.28 (0.28-0.29) | 0.58 (0.58-0.59) |
| `gtfs`, busy | 0.30 (0.29-0.30) | 0.27 (0.27-0.27) | 0.25 (0.25-0.26) | 0.50 (0.49-0.51) |
| `tfl`, random | 0.48 (0.48-0.49) | 0.44 (0.44-0.45) | 0.42 (0.42-0.43) | 0.88 (0.88-0.89) |
| `tfl`, busy | 0.41 (0.41-0.41) | 0.38 (0.37-0.38) | 0.35 (0.35-0.36) | 0.68 (0.67-0.69) |

Lin takes 13 to 19% longer than Rust on huge pages.

### Against the authors' C++

On the plain folders described above, at 10 levels, with the same queries. It is a different question
from the feed, so these compare only with each other. The C++ range time does not include reading the
journeys out. C++ found a few journeys fewer on some sets, as listed above; the other sets agree
exactly. "Huge pages" preloads mimalloc in both.

| Feed, queries | Rust | Rust, huge pages | C++ | C++, huge pages |
|---|---|---|---|---|
| `de`, full day, random | 18.97 (18.92-18.99) | 16.60 (16.54-16.62) | 19.05 (18.98-19.17) | 17.16 (17.14-17.22) |
| `de`, full day, busy | 23.61 (23.56-23.75) | 20.62 (20.59-20.63) | 24.83 (24.78-24.86) | 22.18 (22.15-22.21) |
| `de`, two hours, random | 6.50 (6.49-6.52) | 5.66 (5.66-5.66) | 7.20 (7.16-7.26) | 6.56 (6.55-6.57) |
| `de`, two hours, busy | 6.56 (6.55-6.56) | 5.70 (5.67-5.71) | 7.36 (7.33-7.39) | 6.63 (6.61-6.68) |
| `de`, one departure, random | 3.18 (3.14-3.20) | 2.79 (2.76-2.80) | 3.81 (3.81-3.81) | 3.41 (3.40-3.41) |
| `de`, one departure, busy | 2.95 (2.93-2.97) | 2.54 (2.53-2.57) | 3.52 (3.51-3.52) | 3.13 (3.11-3.13) |
| `gb`, full day, random | 33.48 (33.45-33.54) | 28.91 (28.86-29.04) | 37.51 (37.33-37.73) | 32.81 (32.81-33.00) |
| `gb`, full day, busy | 70.83 (70.77-70.87) | 60.17 (60.11-60.17) | 80.36 (80.06-80.72) | 69.67 (69.66-69.73) |
| `gb`, two hours, random | 7.48 (7.48-7.51) | 6.49 (6.45-6.50) | 8.76 (8.72-8.77) | 7.71 (7.69-7.71) |
| `gb`, two hours, busy | 11.01 (10.99-11.04) | 9.43 (9.41-9.45) | 12.77 (12.64-12.79) | 11.04 (11.02-11.09) |
| `gb`, one departure, random | 3.09 (3.08-3.13) | 2.70 (2.70-2.73) | 4.07 (4.07-4.11) | 3.64 (3.62-3.67) |
| `gb`, one departure, busy | 3.37 (3.33-3.45) | 2.94 (2.90-2.94) | 4.41 (4.38-4.44) | 3.90 (3.82-3.91) |

Preparation is not compared with C++: their transfers and partition are built differently.

### Preparation

Seconds on 32 threads, and the peak resident memory of the whole run. The programs take turns,
three rounds. Loading and overlays are included so that the stages add up to the set-up.

| Feed, stage | Lin | Rust | Rust, huge pages | Node.js |
|---|---|---|---|---|
| `de`, load | 4.5 (4.4-4.5) | 5.8 (5.2-5.8) | 3.9 (3.8-3.9) | 7.1 (6.9-7.1) |
| `de`, transfers | 3.0 (2.9-3.1) | 3.5 (3.4-3.7) | 2.0 (2.0-2.1) | 5.2 (5.1-5.3) |
| `de`, partition | 16.9 (16.5-17.5) | 19.6 (19.3-19.6) | 17.5 (17.5-17.6) | 20.8 (20.2-23.3) |
| `de`, ranks | 15.6 (15.4-15.9) | 16.7 (16.7-16.7) | 14.9 (14.9-15.0) | 14.6 (14.5-15.1) |
| `de`, overlays | 3.8 (3.7-3.8) | 4.1 (4.0-4.1) | 3.7 (3.7-3.8) | 3.7 (3.6-3.7) |
| `de`, peak memory | 7.4 GB | 6.5 GB | 5.0 GB | 6.4 GB |
| `gb`, load | 5.3 (5.2-5.4) | 7.8 (7.7-7.9) | 4.5 (4.4-4.5) | 8.5 (8.2-8.7) |
| `gb`, transfers | 9.0 (9.0-9.1) | 9.8 (9.2-9.9) | 7.7 (7.7-7.9) | 9.4 (9.4-9.5) |
| `gb`, partition | 5.4 (5.4-5.5) | 6.4 (6.0-6.9) | 5.8 (5.5-6.2) | 10.3 (9.9-10.9) |
| `gb`, ranks | 42.3 (42.2-42.6) | 46.6 (46.0-46.8) | 42.9 (42.8-43.2) | 32.1 (32.1-32.3) |
| `gb`, overlays | 4.4 (4.4-4.6) | 4.7 (4.6-4.9) | 4.3 (4.2-4.3) | 4.3 (4.2-4.3) |
| `gb`, peak memory | 9.0 GB | 7.0 GB | 6.0 GB | 7.0 GB |
| `gtfs`, load | 0.46 (0.44-0.46) | 0.41 (0.39-0.41) | 0.29 (0.28-0.30) | 0.63 (0.58-0.63) |
| `gtfs`, transfers | 0.42 (0.37-0.43) | 0.34 (0.32-0.36) | 0.31 (0.31-0.38) | 0.70 (0.66-0.75) |
| `gtfs`, partition | 0.01 (0.01-0.01) | 0.01 (0.01-0.01) | 0.01 (0.01-0.01) | 0.04 (0.03-0.04) |
| `gtfs`, ranks | 0.61 (0.60-0.65) | 0.61 (0.61-0.61) | 0.56 (0.56-0.56) | 0.57 (0.54-0.59) |
| `gtfs`, overlays | 0.08 (0.08-0.08) | 0.09 (0.09-0.09) | 0.08 (0.08-0.08) | 0.10 (0.09-0.11) |
| `gtfs`, peak memory | 565 MB | 294 MB | 373 MB | 922 MB |
| `tfl`, load | 0.73 (0.63-0.75) | 0.58 (0.53-0.61) | 0.42 (0.42-0.44) | 0.87 (0.82-0.87) |
| `tfl`, transfers | 1.1 (1.0-1.1) | 0.93 (0.84-0.99) | 0.83 (0.81-0.86) | 1.3 (1.2-1.3) |
| `tfl`, partition | 0.01 (0.01-0.01) | 0.01 (0.01-0.01) | 0.01 (0.01-0.01) | 0.04 (0.04-0.04) |
| `tfl`, ranks | 1.1 (1.1-1.2) | 1.1 (1.1-1.1) | 0.98 (0.98-0.99) | 0.94 (0.92-1.07) |
| `tfl`, overlays | 0.14 (0.13-0.15) | 0.14 (0.13-0.15) | 0.12 (0.12-0.14) | 0.17 (0.16-0.18) |
| `tfl`, peak memory | 726 MB | 456 MB | 539 MB | 1022 MB |

Seconds on one thread:

| Feed, stage | Lin | Rust | Rust, huge pages | Node.js |
|---|---|---|---|---|
| `gtfs`, transfers | 7.7 (7.7-7.7) | 7.4 (7.4-7.8) | 7.4 (7.4-7.4) | 8.2 (8.2-8.2) |
| `gtfs`, ranks | 10.1 (10.1-10.2) | 10.0 (10.0-10.1) | 9.2 (9.2-9.2) | 8.2 (8.1-8.2) |
| `tfl`, transfers | 25.0 (25.0-26.0) | 23.5 (23.4-23.6) | 23.2 (23.1-23.3) | 24.8 (24.7-24.9) |
| `tfl`, ranks | 20.1 (19.8-20.1) | 20.7 (20.4-20.8) | 18.5 (18.5-18.5) | 16.8 (16.7-16.9) |

### Memory while querying

Resident memory in GB (`de`, `gb`) or MB (`gtfs`, `tfl`) with the tables loaded, during the range
queries.

| Feed | Lin | Rust | Rust, huge pages | Node.js | C++ |
|---|---|---|---|---|---|
| `de` | 5.3 GB | 4.3 GB | 4.4 GB | 4.5 GB | 13.2 GB |
| `gb` | 6.2 GB | 5.0 GB | 5.3 GB | 5.0 GB | 18.0 GB |
| `gtfs` | 181 MB | 134 MB | 185 MB | 222 MB | |
| `tfl` | 301 MB | 223 MB | 299 MB | 306 MB | |

The C++ figures are for the plain folders and its whole data set.
