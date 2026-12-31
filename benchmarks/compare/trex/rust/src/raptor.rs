//! Round-based routing (RAPTOR) over the lines, walks and change times, with no preprocessing.
//! It shares nothing with the Trip-Based code and serves as its reference.

use crate::sets::Query;
use crate::timetable::{Timetable, PICK_UP, SET_DOWN};
use crate::INF;

/// A set of stations or lines that can be emptied in time proportional to its size.
struct Marked {
    member: Vec<bool>,
    list: Vec<usize>,
}

impl Marked {
    fn new(size: usize) -> Marked {
        Marked {
            member: vec![false; size],
            list: Vec::new(),
        }
    }

    fn insert(&mut self, i: usize) {
        if !self.member[i] {
            self.member[i] = true;
            self.list.push(i);
        }
    }

    fn clear(&mut self) {
        for &i in &self.list {
            self.member[i] = false;
        }
        self.list.clear();
    }
}

pub struct Raptor<'a> {
    t: &'a Timetable,
    /// The earliest set-down at each station over all rounds so far.
    alighted: Vec<i32>,
    /// The earliest time able to board at each station over all rounds so far.
    ready: Vec<i32>,
    /// Stations set down at in the current round.
    arrivals: Marked,
    /// Stations where the current round may board.
    boardable: Marked,
    lines: Marked,
    /// The earliest marked position of each marked line.
    start: Vec<usize>,
    best: i32,
}

impl<'a> Raptor<'a> {
    pub fn new(t: &'a Timetable) -> Self {
        Raptor {
            t,
            alighted: vec![INF; t.station_count()],
            ready: vec![INF; t.station_count()],
            arrivals: Marked::new(t.station_count()),
            boardable: Marked::new(t.station_count()),
            lines: Marked::new(t.line_count()),
            start: vec![0; t.line_count()],
            best: INF,
        }
    }

    fn board_from(&mut self, station: usize, time: i32) {
        if time < self.ready[station] {
            self.ready[station] = time;
            self.boardable.insert(station);
        }
    }

    /// The pairs (arrival, trips) of the query, by ascending number of trips.
    pub fn run(&mut self, query: Query) -> Vec<(i32, u32)> {
        let t = self.t;
        let (source, target) = (query.source as usize, query.target as usize);
        self.alighted.fill(INF);
        self.ready.fill(INF);
        self.arrivals.clear();
        self.boardable.clear();
        self.best = INF;
        let mut found = Vec::new();

        self.board_from(source, query.time);
        for walk in t.walk_range(source) {
            let to = t.walks[walk].to as usize;
            let arrival = t.walk_arrival(walk, query.time);
            if arrival < INF {
                if to == target {
                    self.best = arrival;
                    found.push((arrival, 0));
                }
                self.board_from(to, arrival + t.change[to]);
            }
        }

        let mut trips = 1;
        while !self.boardable.list.is_empty() {
            let before = self.best;
            self.ride();
            self.transfer(target);
            if self.best < before {
                found.push((self.best, trips));
            }
            trips += 1;
        }
        found
    }

    /// Rides every line through a boardable station, noting where it sets down earlier.
    fn ride(&mut self) {
        let t = self.t;
        self.lines.clear();
        for &station in &self.boardable.list {
            for boarding in t.boardings_at(station) {
                let (line, position) = (boarding.line as usize, boarding.position as usize);
                if !self.lines.member[line] || position < self.start[line] {
                    self.start[line] = position;
                }
                self.lines.insert(line);
            }
        }
        // Boarding uses the labels of the previous round, which `transfer` changes afterwards.
        self.arrivals.clear();
        for &line in &self.lines.list {
            let mut trip: Option<usize> = None;
            for position in self.start[line]..t.line_length(line) {
                let first = t.trip_first[t.line_trips(line).start] as usize + position;
                let station = t.event_station[first] as usize;
                let flags = t.event_flags[first];
                if let Some(current) = trip {
                    let arrival = t.event_arrival[t.trip_first[current] as usize + position];
                    if flags & SET_DOWN != 0
                        && arrival < self.alighted[station]
                        && arrival < self.best
                    {
                        self.alighted[station] = arrival;
                        self.arrivals.insert(station);
                    }
                }
                if flags & PICK_UP != 0 && self.ready[station] < INF {
                    let catchable = t.earliest_trip(line, position, self.ready[station]);
                    trip = match (trip, catchable) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                }
            }
        }
    }

    /// Ends journeys and finds where the next round may board, from this round's set-downs.
    fn transfer(&mut self, target: usize) {
        let t = self.t;
        self.boardable.clear();
        for i in 0..self.arrivals.list.len() {
            let station = self.arrivals.list[i];
            let time = self.alighted[station];
            if station == target {
                self.best = self.best.min(time);
            }
            self.board_from(station, time + t.change[station]);
            for walk in t.walk_range(station) {
                let to = t.walks[walk].to as usize;
                let arrival = t.walk_arrival(walk, time);
                if arrival < INF {
                    if to == target {
                        self.best = self.best.min(arrival);
                    }
                    self.board_from(to, arrival + t.change[to]);
                }
            }
        }
    }
}
