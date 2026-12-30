//! Range RAPTOR: the departures of a range, latest first, keeping the labels of each round
//! between them, after those just past the range. The baseline for range queries.

use crate::query::Triple;
use crate::sets::Query;
use crate::timetable::{Timetable, PICK_UP, SET_DOWN};
use crate::INF;

/// The labels of one round: with at most that many trips.
struct Round {
    /// The earliest set-down at each station.
    alighted: Vec<i32>,
    /// The earliest time able to board at each station.
    ready: Vec<i32>,
    /// Stations whose `ready` fell for the current departure.
    marked: Vec<usize>,
    is_marked: Vec<bool>,
    best: i32,
}

impl Round {
    fn new(stations: usize) -> Round {
        Round {
            alighted: vec![INF; stations],
            ready: vec![INF; stations],
            marked: Vec::new(),
            is_marked: vec![false; stations],
            best: INF,
        }
    }
}

pub struct RangeRaptor<'a> {
    t: &'a Timetable,
    rounds: Vec<Round>,
    /// The number of rounds that hold labels of the current query.
    used: usize,
    lines: Vec<usize>,
    /// The earliest marked position of each marked line, or `usize::MAX`.
    start: Vec<usize>,
    /// Stations set down at earlier than before in this round.
    arrivals: Vec<usize>,
}

impl<'a> RangeRaptor<'a> {
    pub fn new(t: &'a Timetable) -> Self {
        RangeRaptor {
            t,
            rounds: vec![Round::new(t.station_count())],
            used: 1,
            lines: Vec::new(),
            start: vec![usize::MAX; t.line_count()],
            arrivals: Vec::new(),
        }
    }

    /// Makes round `k` exist, starting from the labels of the last one.
    fn require(&mut self, k: usize) {
        while self.used <= k {
            if self.rounds.len() == self.used {
                self.rounds.push(Round::new(self.t.station_count()));
            }
            let (before, after) = self.rounds.split_at_mut(self.used);
            let (last, next) = (&before[self.used - 1], &mut after[0]);
            next.alighted.copy_from_slice(&last.alighted);
            next.ready.copy_from_slice(&last.ready);
            next.best = last.best;
            self.used += 1;
        }
    }

    fn lower_best(&mut self, k: usize, arrival: i32) {
        for round in &mut self.rounds[k..self.used] {
            if round.best <= arrival {
                break;
            }
            round.best = arrival;
        }
    }

    fn lower_ready(&mut self, k: usize, station: usize, time: i32) {
        for (i, round) in self.rounds[k..self.used].iter_mut().enumerate() {
            if round.ready[station] <= time {
                break;
            }
            round.ready[station] = time;
            // Only the first round to improve needs to ride from here.
            if i == 0 && !round.is_marked[station] {
                round.is_marked[station] = true;
                round.marked.push(station);
            }
        }
    }

    /// The triples departing in `query.time..=to`, by departure descending, then trips ascending.
    pub fn range(&mut self, query: Query, to: i32) -> Vec<Triple> {
        let t = self.t;
        let (source, target) = (query.source as usize, query.target as usize);
        self.used = 1;
        let first = &mut self.rounds[0];
        first.alighted.fill(INF);
        first.ready.fill(INF);
        first.best = INF;

        // (departure from the source, station boarded at, ready time there)
        let mut departures: Vec<(i32, usize, i32)> = Vec::new();
        let mut add = |station: usize, first: i32, end: i32, walk: Option<usize>| {
            for boarding in t.boardings_at(station) {
                let (line, position) = (boarding.line as usize, boarding.position as usize);
                let Some(trip) = t.earliest_trip(line, position, first) else {
                    continue;
                };
                for trip in trip..t.line_trips(line).end {
                    let departs = t.event_departure[t.trip_first[trip] as usize + position];
                    if departs >= end {
                        break;
                    }
                    let leaves = match walk {
                        Some(walk) => t.latest_walk_departure(walk, departs - t.change[station]),
                        None => departs,
                    };
                    departures.push((leaves, station, departs));
                }
            }
        };
        add(source, query.time, to + 1, None);
        for walk in t.walk_range(source) {
            let station = t.walks[walk].to as usize;
            let arrival = t.walk_arrival(walk, query.time);
            if arrival < INF {
                let change = t.change[station];
                let end = t.walk_arrival(walk, to + 1).saturating_add(change);
                add(station, arrival + change, end, Some(walk));
            }
        }
        // A query just after the range: ready at the source and after each walk.
        departures.push((to + 1, source, to + 1));
        for walk in t.walk_range(source) {
            let station = t.walks[walk].to as usize;
            let arrival = t.walk_arrival(walk, to + 1);
            if arrival < INF {
                departures.push((to + 1, station, arrival + t.change[station]));
            }
        }
        departures.sort_unstable_by(|a, b| b.cmp(a));

        let mut triples = Vec::new();
        for group in departures.chunk_by(|a, b| a.0 == b.0) {
            let departure = group[0].0;
            if let Some(walk) = t.walk_between(source, target) {
                self.lower_best(0, t.walk_arrival(walk, departure));
            }
            for &(_, station, ready) in group {
                self.lower_ready(0, station, ready);
            }
            let mut k = 1;
            while !self.rounds[k - 1].marked.is_empty() {
                self.require(k);
                let before = self.rounds[k].best;
                self.ride(k);
                self.transfer(k, target);
                // A round's best that fell only with an earlier round's is beaten by it.
                let best = self.rounds[k].best;
                if departure <= to && best < before && best < self.rounds[k - 1].best {
                    triples.push(Triple {
                        departure,
                        arrival: best,
                        trips: k as u32,
                    });
                }
                k += 1;
            }
        }
        triples
    }

    /// Rides every line through a station marked in round `k - 1`.
    fn ride(&mut self, k: usize) {
        let t = self.t;
        let round = &mut self.rounds[k - 1];
        for &station in &round.marked {
            round.is_marked[station] = false;
            for boarding in t.boardings_at(station) {
                let (line, position) = (boarding.line as usize, boarding.position as usize);
                if self.start[line] == usize::MAX {
                    self.lines.push(line);
                }
                self.start[line] = self.start[line].min(position);
            }
        }
        round.marked.clear();
        self.arrivals.clear();
        for i in 0..self.lines.len() {
            let line = self.lines[i];
            let mut trip: Option<usize> = None;
            for position in self.start[line]..t.line_length(line) {
                let first = t.trip_first[t.line_trips(line).start] as usize + position;
                let station = t.event_station[first] as usize;
                let flags = t.event_flags[first];
                if let Some(current) = trip {
                    let arrival = t.event_arrival[t.trip_first[current] as usize + position];
                    if flags & SET_DOWN != 0
                        && arrival < self.rounds[k].alighted[station]
                        && arrival < self.rounds[k].best
                    {
                        for round in &mut self.rounds[k..self.used] {
                            if round.alighted[station] <= arrival {
                                break;
                            }
                            round.alighted[station] = arrival;
                        }
                        self.arrivals.push(station);
                    }
                }
                let ready = self.rounds[k - 1].ready[station];
                if flags & PICK_UP != 0 && ready < INF {
                    let catchable = t.earliest_trip(line, position, ready);
                    trip = match (trip, catchable) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                }
            }
            self.start[line] = usize::MAX;
        }
        self.lines.clear();
    }

    /// Ends journeys and finds where the next round may board, from this round's set-downs.
    fn transfer(&mut self, k: usize, target: usize) {
        let t = self.t;
        for i in 0..self.arrivals.len() {
            let station = self.arrivals[i];
            let time = self.rounds[k].alighted[station];
            if station == target {
                self.lower_best(k, time);
            }
            self.lower_ready(k, station, time + t.change[station]);
            for walk in t.walk_range(station) {
                let to = t.walks[walk].to as usize;
                let arrival = t.walk_arrival(walk, time);
                if arrival < INF {
                    if to == target {
                        self.lower_best(k, arrival);
                    }
                    self.lower_ready(k, to, arrival + t.change[to]);
                }
            }
        }
    }
}
