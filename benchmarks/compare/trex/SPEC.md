# T-REX: what every version computes

T-REX (Transfer-Ranked EXploration) answers "earliest arrival and fewest trains" queries on a timetable. It is Trip-Based
routing (TB) plus a nested partition of the network: each transfer between two trains gets a *rank*, the lowest level at which
it is not needed to cross its cell, and a query skips transfers whose rank is too low for where it is.

- Paper: J. Sauer, P. Steil, S. Witt, *T-REX: Fast and Dynamic Journey Planning for Continental-Scale Public Transit Networks*,
  ESA 2026, [arXiv 2605.18778](https://arxiv.org/abs/2605.18778). The authors' C++ is [PatrickSteil/TREX](https://github.com/PatrickSteil/TREX) (MIT).
- TB: S. Witt, *Trip-Based Public Transit Routing*, ESA 2015, [arXiv 1504.07149](https://arxiv.org/abs/1504.07149).

The Rust, Node and Lin versions follow this document exactly, so every stage has the same counts and checksums in all three.
Numbering and order are part of the contract: they decide which of several equal transfers is kept.

All times are whole seconds. `INF` is 2147483647. Division of integers rounds towards minus infinity.

## 1. Input

An unpacked GTFS folder and a service date `D`. The files read: `stops`, `trips`, `stop_times`, `calendar`, `calendar_dates`,
`transfers`. Columns are found by name in the header row; fields may be quoted. The `start_date` and `end_date` of
`transfers` are written `YYYY-MM-DD`, those of `calendar` and `calendar_dates` `YYYYMMDD`. A column that is not in a file counts as empty, and an empty `stop_lat` or `stop_lon` as 0. The default date is 2027-01-12, a Tuesday.

**Stations.** Follow `parent_station` up from a stop until there is none (at most 10 steps): that is its station, and
everything below is about stations. Stations with at least one call of a trip kept below (through trips included) are
numbered from 0 in ascending
byte order of their `stop_id`. For display a station has the `stop_code` of the stop it resolved to.

**Service days.** The horizon is the dates `D-1`, `D`, `D+1`; a trip running on `D+o` has `o * 86400` added to its times, so
0 is midnight at the start of `D` and yesterday's late trains have times before and after it. A service runs on a date as
`calendar` says, changed by `calendar_dates`.

**Calls.** Calls are ordered by `stop_sequence`. `pickup_type` 1 means no pick-up and `drop_off_type` 1 no set-down; any other
value, or an empty one, allows it. A call with neither is dropped. An empty arrival or departure takes the other's value.

**Couplings.** A `transfers` row with `transfer_type` 4 says the train of `from_trip_id` carries on as `to_trip_id`, so a
passenger can stay on. Each row adds one through trip, beside the two it is made of, if both trips are in `trips` (the
drop rules below apply to each of the three on its own):
- the coupling is at the *last* call of the first trip at the station of `from_stop_id` and the *first* call of the second trip
  at the station of `to_stop_id` (an empty stop means the last call, respectively the first call). None found: no through trip;
- if the second trip's departure there is before the first's arrival, all times of the second get 86400 added, and the second
  trip must run on the day *after* the first's. If it still departs before the arrival: no through trip;
- calls: the first trip's before the coupling; one call with the first's station, arrival and set-down and the second's departure
  and pick-up; the second trip's after the coupling. A joined call with neither is dropped, as above;
- it runs on a date if the first trip runs on it and the second runs on it (or the day after, if shifted).

**Trips.** A trip with fewer than two calls is dropped. The first call never sets down and the last never picks up, whatever the
feed says (a call left with neither by this stays). A trip on `D-1` whose last arrival is before 0 is dropped.

**Change time.** A `transfers` row of type 2 between two stops of one station gives the station's change time,
`min_transfer_time`; a station with none has 0. The last row wins.

**Walks.** A row of type 2 between two different stations, both numbered above, is a walk with a duration and opening hours.
On date `D+o` for `o` in 0, 1, 2 it is open if the row's day-of-week column is 1 and the date is within `start_date` and
`end_date`; empty columns mean always. Its window is then `[o*86400 + start_time, o*86400 + end_time]`, or the whole day
(`o*86400 + 0` to `o*86400 + 86399`) if the times are empty; one empty time takes its end of that range. An empty
`min_transfer_time` is 0. A walk with no window is dropped; two rows for one pair pool their windows, each
with its own duration. Windows are sorted by (start, end, duration).

`walk(p, q, t)`: the earliest arrival at `q` when ready at `p` at time `t` = the minimum over windows with `end >= t` of
`max(t, start) + duration`; `INF` if there is none. A passenger waits for a walk to open. An earlier start never arrives later,
which TB needs.

At most one walk is taken between two trains, before the first and after the last. (The paper asks for transitively closed
walks; with walks not chained, the reduction in section 3 stays right, since it looks at every walk from every alighting.)

## 2. Lines

A trip instance is a trip on one date of the horizon. Sort the instances by (departure at the first call, arrival at the last
call, trip number, date offset), where the trip number is the row number in `trips.txt`, and through trips come after all of
those in the order of their `transfers` rows.

Take them in that order. Instances with the same sequence of (station, pick-up, set-down) share a pattern. Put the instance on
the first line of its pattern, in order of creation, whose last trip is nowhere later: every arrival and departure of that last trip is
`<=` this one's. If there is none, create a line, numbered in order of creation over all patterns.

Trips are numbered line by line, within a line in the order they were added. Events (calls) are numbered trip by trip.

For each station, its *boardings* are the pairs (line, position) where the line picks up there, ascending.

## 3. Transfers (TB preprocessing)

A transfer goes from an alighting (trip `a`, position `j`) to a boarding (trip `b`, position `i`). For each trip `a`:

**Generate.** For `j` = 1, 2, ... to the last position, if `a` sets down at `j`, with station `p` and arrival `t`: take first
`p` itself with ready time `t + change(p)`, then each walk from `p` in ascending order of station `q`, with ready time
`walk(p, q, t) + change(q)`. For each boarding (line, `i`) of that station in order, let `b` be the earliest trip of the line
departing position `i` at or after the ready time. No such trip: skip. Same line as `a`, `b >= a` and `i >= j`: skip.
U-turn, i.e. `station(b, i+1) = station(a, j-1)`, `a` sets down at `j-1`, `b` picks up at `i+1` and
`arrival(a, j-1) + change(station(a, j-1)) <= departure(b, i+1)`, and `station(a, j-1)` does not have both a walk into it and a walk
out of it: skip. Otherwise it is a candidate. (With walks not chained, riding out of a station and straight back turns having walked
there into having arrived by train, after which one can walk again; where that is possible the change back is not redundant.)

**Reduce.** Two arrays over stations, all `INF`: `present` (earliest time there) and `ready` (earliest time able to board).
*Marking* an alighting at station `p` at time `t` lowers `present[p]` to `t`, `ready[p]` to `t + change(p)`, and for each walk
to `q` with arrival `w < INF`, `present[q]` to `w` and `ready[q]` to `w + change(q)`; it reports whether anything got strictly smaller.
The candidates of each `j` are sorted by the departure of `(b, i)`, ascending, ties staying in the order generated (a stable sort).
For `j` from the last position down to 1, if `a` sets down at `j`: mark the alighting of `a` at `j`; then, for each candidate from
`j` in that sorted order, mark every set-down of `b` after `i`, in order, and keep the candidate if any mark reported a change.

Transfers are stored by event of `a`, in that sorted order. Transfer numbers follow it.

## 4. Partition

**Layout graph.** Stations joined by a walk, in either direction, directly or through others, are one vertex, so that no
transfer leaves its cell. Vertices are numbered by their lowest station. A vertex weighs its number of stations. Its position is
the mean over its stations, with `x = floor(floor(lon * 1e6 + 0.5) * 6 / 10)` and `y = floor(lat * 1e6 + 0.5)`, each mean
`floor(sum / count)`. For every line and each pair of consecutive calls in different vertices, the undirected edge between them
gains the line's number of trips.

**Bisection.** To split a set of vertices of total weight `W` with imbalance `f` (default 25%), using only edges inside the set:
for each direction, in the order `x`, `y`, `x + y`, `x - y`, sort the vertices by (that value, vertex number). `f` is a whole number of per cent. The *source* vertices are taken
from the front while the weight `w` taken so far, before adding the vertex, has `100 * w < W * f` (compared like this, without
dividing); the *sink* vertices likewise from the
back. A vertex that would be both ends the attempt for this direction. Find a minimum cut between source and sink vertices with the edge
weights as capacities. It gives two attempts: side A is everything reachable from the source in the residual graph; or everything
that cannot reach the sink. Both are the same for every maximum flow, whichever algorithm finds it. The best attempt has the
smallest `cut / min(weight A, weight B)`, compared by cross-multiplication; the earliest wins a tie.
A set with no valid attempt is split by the `x` order: vertices go to side A while the weight before adding is less than `W / 2`,
and a set with one vertex goes to side A whole.

**Cells.** `K` levels (default 5) split the whole graph `K` times, top down. A station's cell is the `K`-bit number whose highest bit is
the first split (A = 0, B = 1). The cell on level `l` is `cell >> l`; on level `K` all are one cell.

## 5. Ranks (customization)

All ranks start at 0. For each level `l` from 0 to `K-1`, and every pair of consecutive events `(T, i)`, `(T, i+1)` whose
stations are in different cells on level `l`: search within the cell `C` of the second station.

The search is TB's, started with the trip segment of `T` from `i+1` to its end. A segment is cut at its first event outside `C`; if
there is one, the segment has *left* the cell, and all transfers that led to it (following the parent segments back to the start) get rank
`l + 1`. Transfers with rank below `l` are not followed. The number of rounds is not limited.

The order of searches within a level does not matter, so they can run on any number of threads.

## 6. Queries

`(source, target, time)`: all pairs (arrival at the target, number of trips) that no other journey beats. `reached[trip]` is the first
position already scanned, at first the trip's length; scanning a trip from a position lowers it for that trip and all later trips of its line.

Round 0 is a walk from source to target, if there is one. Round 1 boards at the source with ready time `time`, with no change time, and at each `q` that
can be walked to with ready time `walk(source, q, time) + change(q)`. A journey ends at a set-down at the target, or at a set-down followed by a walk
to it; no change time is added at the end. Trips arriving at or after the best arrival so far are cut.

- **TB** follows every transfer.
- **T-REX** follows a transfer from station `p` only if its rank is at least `min(LCL(p, source), LCL(p, target))`, where `LCL(p, q)` is the number of bits of
  `cell(p) xor cell(q)`. The version that counts is the paper's optimised one: one array of transfers per level holding those of rank `>= l`,
  segments split at cell boundaries (each piece takes its level from the station of its own first event, which after boarding may
already be in another cell than the station boarded at), target checks only in the target's cell, and lazy target pruning (paper, section 4 and appendix B).

T-REX must return exactly TB's pairs. Journeys (the trains, stations and times) can be read back from the parent segments; that is tested but not timed.

### Range queries

`(source, target, from, to)`: all triples (departure from the source, arrival, number of trips) with `from <= departure <= to` that no
other journey beats, where leaving later, arriving earlier and fewer trips are better. "No other journey" includes those leaving
after `to`: a train leaving at `to + 1` that arrives no later, with no more trips, beats a journey in the range.

- The departure of a journey that boards at the source is that train's departure. One that walks first to `q` leaves as late as it can:
  the latest `s` with `walk(source, q, s) + change(q) <=` the train's departure, over the walk's windows:
  `max(min(w.end, d - w.duration))` over the windows with `w.start + w.duration <= d`, where `d` is that departure less `change(q)`.
- A walk alone can start at any time, so it is not listed; a journey is dropped if walking from the source at its departure gets there
  no later (`walk(source, target, departure) <= arrival`).

**Boardings.** For each `(line, position)` picking up at the source: every trip with departure in `[from, to]`, keyed by that departure;
then the first trip with departure `>= to + 1`, keyed `to + 1`. For each walk from the source to `q` and `(line, position)` picking up
at `q`: with `a = walk(source, q, from) + change(q)` and `b = walk(source, q, to + 1) + change(q)` (`INF` if there is no such walk
then; skip the walk if `a` is `INF`), every trip departing in `[a, b)`, keyed by its latest departure from the source as above; then the
first trip departing `>= b`, keyed `to + 1`.

**Rounds.** Take the boardings grouped by key, latest first (so `to + 1` first), and run the rounds of the ordinary query for each group,
with that key as the query time, without resetting what earlier groups left:

- `reached[trip][n]`: the first position scanned with at most `n` trips. A segment of round `n` is queued only before `reached[trip][n]`,
  and lowers `reached[t][m]` for every `m >= n` and every later trip `t` of the line.
- `best[n]`: the best arrival with at most `n` trips over the groups so far, never larger for a larger `n`. At the start of a group,
  every `best[n]` is also lowered to `walk(source, target, key)` if there is that walk. Round `n` records `(key, arrival, n)` when it
  finds an arrival below `best[n]` (the best one of the round), and lowers `best[m]`, `m >= n`. Segments of round `n` are cut at the first
  event arriving at or after `best[n + 1]` before their transfers are followed (`best[n]` also works); T-REX tests its first event.
- The group `to + 1` records nothing; it only fills `reached` and `best`.
- There is no limit on the number of rounds: `reached` and `best` grow when a query needs more (the last column is copied).

T-REX splits segments at cell boundaries and picks the transfer array of each piece as in the ordinary query. The arrays depend only on
the source and target cells, so what an earlier group scanned from a position is what a later group would scan.

Why the query at `to + 1` is needed: the U-turn rule drops transfers whose journey is beaten by boarding the second train directly,
which may leave after `to`. Without it TB misses triples at the end of the range (5 of 20 day queries on `gtfs`).

## 7. The query sets

A generator `next(n)`: `s = (s * 48271) mod 2147483647`, result `s mod n`. Start with `s = 20261230` for each set and take 10,000 queries.
- `random`: `source = next(stations)`, `target = next(stations)`, the target drawn again while it equals the source; `time = next(86400)`.
- `busy`: the same, but a station is that of event `next(events)`, so it is drawn by how many trains call there.

Range queries use the first 1,000 queries of each set, in two ranges: `2h` is `from = time`, `to = time + 7200`; `day` is `from = 0`,
`to = 86399`.

## 8. Output

`bench <folder> [--date YYYYMMDD] [--levels K] [--imbalance F] [--threads N] [--runs R] [--queries N]` prints one line per stage. Times are wall-clock milliseconds with
two decimals (queries: mean microseconds per query, for one thread). Each query set is run once untimed, then `R` times, and the best run is printed.

```
LOAD ms=… stations=… trips=… lines=… events=… walks=… check=…
TRANSFERS ms=… threads=… generated=… kept=… check=…
PARTITION ms=… levels=… cells=… cut=… check=…
RANKS ms=… threads=… searches=… ranks=n0,n1,…,nK check=…
OVERLAYS ms=…
QUERY set=random algorithm=tb us=… journeys=… check=…
QUERY set=random algorithm=trex us=… journeys=… check=…
QUERY set=busy …
MEMORY peak_mb=…
```

`LOAD` covers reading the files up to finished lines and boardings. `cut` is the number of trips crossing between level-0 cells
(sum of edge weights), `cells` the number of level-0 cells in use, `searches` the total over all levels, `journeys` the number of pairs found.

`check` folds integers with `h = (h * 31 + (v mod 1000000007)) mod 1000000007`, from `h = 0`, `mod` never negative (`INF` counts as it is):
- LOAD: for each event: station, arrival, departure, `pickUp + 2 * setDown`; then the first trip number of each line; then the change time of each station;
  then for each walk by (from, to): from, to, and each window's start, end, duration;
- TRANSFERS: for each transfer: event of `a`, event of `b`;
- PARTITION: the cell of each station; RANKS: the rank of each transfer;
- QUERY: for each query, its pairs by ascending number of trips: arrival, trips; then -1.

`--ranges off|2h|day|all` (default `all`) adds, after the query lines:

```
RANGE set=random range=2h algorithm=tb us=… journeys=… check=…
RANGE set=random range=2h algorithm=trex us=… journeys=… check=…
RANGE set=random range=day …
RANGE set=busy …
```

`journeys` is the number of triples. `check` folds, for each query, its triples by departure descending, then trips ascending:
departure, arrival, trips; then -1. The Rust version also has `algorithm=raptor` (range RAPTOR) under `--raptor`.
