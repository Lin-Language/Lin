//! SPEC section 7: every Pareto-optimal (departure, arrival, trips) with a departure in a range.
//!
//! The boardings are taken by departure, latest first, and each departure runs the usual rounds
//! without resetting anything. The reached index and the best arrival are kept per number of
//! trips, so that a later journey with more trips never cuts an earlier one with fewer. An
//! ordinary query leaving just after the range comes first: journeys leaving later beat those
//! in the range too, and the transfers kept by the preprocessing rely on it.

use super::{
    lowest_common_level, prefetch, unpack, Graph, Leg, Network, Router, Segment, State, Target,
    Trex, TripBased, NONE,
};
use crate::check::Check;
use crate::sets::Query;
use crate::INF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Triple {
    pub departure: i32,
    pub arrival: i32,
    pub trips: u32,
}

/// Columns the per-round tables start with; they double when a query needs more.
const ROUNDS: usize = 16;

/// A position in a trip, as the reached index of a range query stores it.
pub(super) trait Position: Copy + Ord {
    /// At or past the end of every trip.
    const UNREACHED: Self;
    fn new(position: u32) -> Self;
    fn get(self) -> u32;
}

impl Position for u8 {
    const UNREACHED: u8 = u8::MAX;

    fn new(position: u32) -> u8 {
        position as u8
    }

    fn get(self) -> u32 {
        u32::from(self)
    }
}

impl Position for u16 {
    const UNREACHED: u16 = u16::MAX;

    fn new(position: u32) -> u16 {
        position as u16
    }

    fn get(self) -> u32 {
        u32::from(self)
    }
}

/// The reached index per trip and number of trips: `value[trip * rounds + n]` is the first
/// position scanned with at most `n + 1` trips.
pub(super) struct Reached<P> {
    value: Vec<P>,
    rounds: usize,
}

impl<P: Position> Reached<P> {
    fn new(trips: usize) -> Reached<P> {
        Reached {
            value: vec![P::UNREACHED; trips * ROUNDS],
            rounds: ROUNDS,
        }
    }

    /// Unreaches everything, with the columns a query starts with.
    fn clear(&mut self) {
        let trips = self.value.len() / self.rounds;
        self.rounds = ROUNDS;
        self.value.truncate(trips * ROUNDS);
        self.value.fill(P::UNREACHED);
    }

    /// Makes column `n` exist. The new columns repeat the last one, as every mark reaches it.
    fn require(&mut self, n: usize) {
        if n < self.rounds {
            return;
        }
        let (old, rounds) = (self.rounds, (self.rounds * 2).max(n + 1));
        let trips = self.value.len() / old;
        self.value.resize(trips * rounds, P::UNREACHED);
        for trip in (0..trips).rev() {
            let (from, to) = (trip * old, trip * rounds);
            self.value.copy_within(from..from + old, to);
            let last = self.value[to + old - 1];
            self.value[to + old..to + rounds].fill(last);
        }
        self.rounds = rounds;
    }
}

/// The reached index in the narrowest type that holds every position of the timetable.
pub(super) enum Table {
    Narrow(Reached<u8>),
    Wide(Reached<u16>),
}

/// What a range query keeps between its departures, and its result.
pub(super) struct Profile {
    /// Taken out while a query runs, which is generic over its type.
    table: Option<Table>,
    /// The best arrival with at most `n + 1` trips; it falls or stays as `n` rises.
    best: Vec<i32>,
    /// The boardings by departure descending: first those of the query just after the range.
    boardings: Vec<(i32, Target)>,
    triples: Vec<Triple>,
}

impl Profile {
    pub(super) fn new(network: &Network) -> Profile {
        let trips = network.lengths.len();
        let longest = network.lengths.iter().copied().max().unwrap_or(0);
        let table = if longest < u16::from(u8::MAX) {
            Table::Narrow(Reached::new(trips))
        } else {
            Table::Wide(Reached::new(trips))
        };
        Profile {
            table: Some(table),
            best: vec![INF; ROUNDS],
            boardings: Vec::new(),
            triples: Vec::new(),
        }
    }

    /// Makes column `n` of both per-round tables exist.
    fn require<P: Position>(&mut self, reached: &mut Reached<P>, n: usize) {
        reached.require(n);
        let last = self.best[self.best.len() - 1];
        if n >= self.best.len() {
            self.best.resize(reached.rounds, last);
        }
    }

    /// Lowers the best arrival of column `n` and those after it.
    fn improve(&mut self, n: usize, arrival: i32) {
        for best in &mut self.best[n..] {
            if *best <= arrival {
                break;
            }
            *best = arrival;
        }
    }

    fn start<P: Position>(
        &mut self,
        reached: &mut Reached<P>,
        network: &Network,
        query: Query,
        to: i32,
    ) {
        reached.clear();
        self.best.fill(INF);
        self.triples.clear();
        self.collect(network, query, to);
    }

    /// The boardings whose journey would leave the source within `query.time..=to`, and those
    /// of a query at `to + 1`.
    fn collect(&mut self, network: &Network, query: Query, to: i32) {
        let t = network.t;
        let source = query.source as usize;
        let boardings = &mut self.boardings;
        boardings.clear();
        // Departures from `station` within `first..end`; `leave` turns one into the departure
        // from the source.
        let mut add = |station: usize, first: i32, end: i32, leave: &dyn Fn(i32) -> i32| {
            for boarding in t.boardings_at(station) {
                let (line, position) = (boarding.line as usize, boarding.position);
                let Some(trip) = t.earliest_trip(line, position as usize, first) else {
                    continue;
                };
                for trip in trip..t.line_trips(line).end {
                    let event = t.trip_first[trip] + position;
                    let departure = t.event_departure[event as usize];
                    let target = Target {
                        trip: trip as u32,
                        position: position + 1,
                    };
                    if departure >= end {
                        boardings.push((to + 1, target));
                        break;
                    }
                    boardings.push((leave(departure), target));
                }
            }
        };
        add(source, query.time, to + 1, &|departure| departure);
        for walk in t.walk_range(source) {
            let station = t.walks[walk].to as usize;
            let change = t.change[station];
            let first = t.walk_arrival(walk, query.time);
            if first == INF {
                continue;
            }
            let end = t.walk_arrival(walk, to + 1).saturating_add(change);
            add(station, first + change, end, &|departure| {
                t.latest_walk_departure(walk, departure - change)
            });
        }
        boardings.sort_unstable_by_key(|&(departure, b)| (-departure, b.trip, b.position));
    }
}

/// Queues what has not been scanned of the transfer's trip with `n + 1` trips, and marks it for
/// that many and more, on that trip and all later ones of its line.
#[inline]
fn enqueue<P: Position>(
    reached: &mut Reached<P>,
    network: &Network,
    Target { trip, position }: Target,
    n: usize,
    parent: u32,
    push: impl FnOnce(Segment),
) {
    let (trip, rounds) = (trip as usize, reached.rounds);
    let previous = reached.value[trip * rounds + n].get();
    if previous <= position {
        return;
    }
    let end = previous.min(u32::from(network.lengths[trip]));
    if position >= end {
        return;
    }
    // Read ahead of the marking, so that its cache miss overlaps that work.
    let first = network.t.trip_first[trip];
    let value = P::new(position);
    let last = network.line_end[trip] as usize;
    for row in reached.value[trip * rounds..last * rounds].chunks_exact_mut(rounds) {
        if row[n] <= value {
            break;
        }
        for later in &mut row[n..] {
            if *later <= value {
                break;
            }
            *later = value;
        }
    }
    let on = first + position;
    push(Segment {
        from: on,
        end: first + end,
        parent,
        on,
    });
}

/// Drops the events of each segment from the first one arriving at or after `bound`.
fn prune(network: &Network, segments: &mut [Segment], bound: i32) {
    for s in segments {
        let mut end = s.from;
        while end < s.end && network.t.event_arrival[end as usize] < bound {
            end += 1;
        }
        s.end = end;
    }
}

/// Starts a departure: nothing found yet, and no arrival as late as walking there.
fn start_departure(state: &mut State, profile: &mut Profile, network: &Network, query: Query) {
    state.found.clear();
    state.queue.clear();
    let t = network.t;
    if let Some(walk) = t.walk_between(query.source as usize, query.target as usize) {
        profile.improve(0, t.walk_arrival(walk, query.time));
    }
}

/// Moves what the departure found into the result, with the journeys if they are wanted.
fn finish_departure<'g>(
    state: &State,
    profile: &mut Profile,
    network: &Network,
    query: Query,
    to: i32,
    legs: &mut Option<&mut Vec<Vec<Leg>>>,
    transfers: impl Fn(u32) -> (&'g Graph, u32, u32),
) {
    let wanted: &[_] = if query.time > to { &[] } else { &state.found };
    for &found in wanted {
        profile.triples.push(Triple {
            departure: query.time,
            arrival: found.arrival,
            trips: found.trips,
        });
        if let Some(legs) = legs {
            legs.push(unpack(state, network, query, found, &transfers));
        }
    }
}

pub trait RangeRouter: Router {
    /// Finds the triples departing in `query.time..=to`, and their journeys into `legs`.
    fn range(&mut self, query: Query, to: i32, legs: Option<&mut Vec<Vec<Leg>>>);

    /// The triples of the last range query, by departure descending, then trips ascending.
    fn triples(&self) -> &[Triple];

    fn check_range(&self, check: &mut Check) {
        for triple in self.triples() {
            check.add(triple.departure.into());
            check.add(triple.arrival.into());
            check.add(triple.trips.into());
        }
        check.add(-1);
    }
}

impl TripBased<'_> {
    fn range_over<P: Position>(
        &mut self,
        reached: &mut Reached<P>,
        query: Query,
        to: i32,
        mut legs: Option<&mut Vec<Vec<Leg>>>,
    ) {
        let network = self.network;
        let graph = self.graph;
        let (state, profile) = (&mut self.state, &mut self.profile);
        state.start(network, query);
        profile.start(reached, network, query, to);
        let boardings = std::mem::take(&mut profile.boardings);
        for group in boardings.chunk_by(|a, b| a.0 == b.0) {
            let query = Query {
                time: group[0].0,
                ..query
            };
            start_departure(state, profile, network, query);
            let mut queue = std::mem::take(&mut state.queue);
            for &(_, target) in group {
                enqueue(reached, network, target, 0, NONE, |s| queue.push(s));
            }
            let mut begin = 0;
            let mut n = 0;
            while begin < queue.len() {
                profile.require(reached, n + 1);
                let round = begin..queue.len();
                state.counters.segments += round.len() as u64;
                state.best = profile.best[n];
                for i in round.clone() {
                    let s = queue[i];
                    state.scan_for_target(network, i as u32, s.from, s.end, n as u32 + 1);
                }
                profile.improve(n, state.best);
                prune(network, &mut queue[round.clone()], profile.best[n + 1]);
                for i in round.clone() {
                    graph.prefetch(&queue, i);
                    let s = queue[i];
                    let targets = graph.between(s.from, s.end);
                    state.counters.relaxed += targets.len() as u64;
                    for &target in targets {
                        enqueue(reached, network, target, n + 1, i as u32, |s| queue.push(s));
                    }
                }
                begin = round.end;
                n += 1;
            }
            state.queue = queue;
            finish_departure(state, profile, network, query, to, &mut legs, |parent| {
                let s = state.queue[parent as usize];
                (graph, s.from, s.end)
            });
        }
        profile.boardings = boardings;
    }
}

impl Trex<'_> {
    fn range_over<P: Position>(
        &mut self,
        reached: &mut Reached<P>,
        query: Query,
        to: i32,
        mut legs: Option<&mut Vec<Vec<Leg>>>,
    ) {
        let network = self.network;
        let overlays = self.overlays;
        let k = overlays.levels as usize;
        let source_cell = overlays.cell[query.source as usize];
        let target_cell = overlays.cell[query.target as usize];
        let level_at = |event: u32| {
            let cell = overlays.event_cell[event as usize];
            lowest_common_level(cell, source_cell).min(lowest_common_level(cell, target_cell))
        };
        let (state, profile) = (&mut self.state, &mut self.profile);
        let (levels, unsplit) = (&mut self.levels, &mut self.unsplit);
        let in_target_cell = &mut self.in_target_cell;
        state.start(network, query);
        profile.start(reached, network, query, to);
        let boardings = std::mem::take(&mut profile.boardings);
        for group in boardings.chunk_by(|a, b| a.0 == b.0) {
            let query = Query {
                time: group[0].0,
                ..query
            };
            start_departure(state, profile, network, query);
            let mut queue = std::mem::take(&mut state.queue);
            unsplit.clear();
            levels.clear();
            for &(_, target) in group {
                enqueue(reached, network, target, 0, NONE, |s| unsplit.push(s));
            }
            let mut n = 0;
            while !unsplit.is_empty() {
                profile.require(reached, n + 1);
                let begin = queue.len();
                in_target_cell.clear();
                for (i, &segment) in unsplit.iter().enumerate() {
                    if let Some(ahead) = unsplit.get(i + 8) {
                        let from = ahead.from as usize;
                        prefetch(overlays.event_cell.as_ptr().wrapping_add(from));
                        prefetch(overlays.boundary.as_ptr().wrapping_add(from * k));
                    }
                    let mut from = segment.from;
                    loop {
                        let level = level_at(from);
                        let next = if k == 0 {
                            segment.end
                        } else {
                            let below = (level.saturating_sub(1) as usize).min(k - 1);
                            let boundary = overlays.boundary[from as usize * k + below];
                            (from + u32::from(boundary)).min(segment.end)
                        };
                        if overlays.event_cell[from as usize] == target_cell {
                            in_target_cell.push(queue.len() as u32);
                        }
                        queue.push(Segment {
                            from,
                            end: next,
                            ..segment
                        });
                        levels.push(level as u8);
                        if next >= segment.end {
                            break;
                        }
                        from = next;
                    }
                }
                unsplit.clear();
                let end = queue.len();
                state.counters.segments += (end - begin) as u64;
                state.best = profile.best[n];
                for &i in in_target_cell.iter() {
                    let s = queue[i as usize];
                    state.scan_for_target(network, i, s.from, s.end, n as u32 + 1);
                }
                profile.improve(n, state.best);
                let bound = profile.best[n + 1];
                for i in begin..end {
                    if let Some(ahead) = queue.get(i + 16) {
                        let from = ahead.from as usize;
                        prefetch(network.t.event_arrival.as_ptr().wrapping_add(from));
                    }
                    let s = queue[i];
                    // Lazy target pruning looks at the first event only.
                    if network.t.event_arrival[s.from as usize] >= bound {
                        continue;
                    }
                    if let (Some(&s), Some(&at)) = (queue.get(i + 16), levels.get(i + 16)) {
                        overlays.graphs[at as usize].prefetch_index(s);
                    }
                    if let (Some(&s), Some(&at)) = (queue.get(i + 6), levels.get(i + 6)) {
                        overlays.graphs[at as usize].prefetch_targets(s);
                    }
                    let targets = overlays.graphs[levels[i] as usize].between(s.from, s.end);
                    state.counters.relaxed += targets.len() as u64;
                    for &target in targets {
                        enqueue(reached, network, target, n + 1, i as u32, |s| {
                            unsplit.push(s)
                        });
                    }
                }
                n += 1;
            }
            state.queue = queue;
            finish_departure(state, profile, network, query, to, &mut legs, |parent| {
                let s = state.queue[parent as usize];
                let graph = &overlays.graphs[levels[parent as usize] as usize];
                (graph, s.from, s.end)
            });
        }
        profile.boardings = boardings;
    }
}

impl RangeRouter for TripBased<'_> {
    fn range(&mut self, query: Query, to: i32, legs: Option<&mut Vec<Vec<Leg>>>) {
        let mut table = self.profile.table.take().expect("the table is put back");
        match &mut table {
            Table::Narrow(reached) => self.range_over(reached, query, to, legs),
            Table::Wide(reached) => self.range_over(reached, query, to, legs),
        }
        self.profile.table = Some(table);
    }

    fn triples(&self) -> &[Triple] {
        &self.profile.triples
    }
}

impl RangeRouter for Trex<'_> {
    fn range(&mut self, query: Query, to: i32, legs: Option<&mut Vec<Vec<Leg>>>) {
        let mut table = self.profile.table.take().expect("the table is put back");
        match &mut table {
            Table::Narrow(reached) => self.range_over(reached, query, to, legs),
            Table::Wide(reached) => self.range_over(reached, query, to, legs),
        }
        self.profile.table = Some(table);
    }

    fn triples(&self) -> &[Triple] {
        &self.profile.triples
    }
}
