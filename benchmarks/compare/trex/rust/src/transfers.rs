//! SPEC section 3: generation and reduction of the transfers between trips.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use crate::check::Check;
use crate::timetable::{prefix_sum, Timetable, PICK_UP, SET_DOWN};
use crate::INF;

/// Transfers by alighting event: those from event `e` board the events
/// `boarding[first[e]..first[e + 1]]`.
pub struct Transfers {
    pub first: Vec<u32>,
    pub boarding: Vec<u32>,
    pub generated: u64,
}

impl Transfers {
    pub fn len(&self) -> usize {
        self.boarding.len()
    }

    pub fn is_empty(&self) -> bool {
        self.boarding.is_empty()
    }

    pub fn from(&self, event: usize) -> &[u32] {
        &self.boarding[self.first[event] as usize..self.first[event + 1] as usize]
    }

    pub fn check(&self) -> u64 {
        let mut check = Check::default();
        for event in 0..self.first.len() - 1 {
            for &boarding in self.from(event) {
                check.add(event as i64);
                check.add(boarding.into());
            }
        }
        check.value()
    }
}

/// The earliest time at, and ability to board at, each station, over the alightings marked so far.
struct Labels {
    present: Vec<i32>,
    ready: Vec<i32>,
    touched: Vec<u32>,
}

impl Labels {
    fn new(stations: usize) -> Labels {
        Labels {
            present: vec![INF; stations],
            ready: vec![INF; stations],
            touched: Vec::new(),
        }
    }

    fn clear(&mut self) {
        for &s in &self.touched {
            self.present[s as usize] = INF;
            self.ready[s as usize] = INF;
        }
        self.touched.clear();
    }

    fn lower(&mut self, station: usize, present: i32, ready: i32) -> bool {
        if present < self.present[station] {
            if self.present[station] == INF {
                self.touched.push(station as u32);
            }
            self.present[station] = present;
            self.ready[station] = self.ready[station].min(ready);
            true
        } else if ready < self.ready[station] {
            self.ready[station] = ready;
            true
        } else {
            false
        }
    }

    fn mark(&mut self, t: &Timetable, event: usize) -> bool {
        let station = t.event_station[event] as usize;
        let time = t.event_arrival[event];
        let mut changed = self.lower(station, time, time + t.change[station]);
        for walk in t.walk_range(station) {
            let arrival = t.walk_arrival(walk, time);
            if arrival < INF {
                let to = t.walks[walk].to as usize;
                changed |= self.lower(to, arrival, arrival + t.change[to]);
            }
        }
        changed
    }
}

struct Worker<'a> {
    t: &'a Timetable,
    /// Stations with a walk in and a walk out, where the U-turn rule does not hold.
    walked_through: &'a [bool],
    labels: Labels,
    candidates: Vec<u32>,
    candidate_first: Vec<usize>,
    kept: Vec<bool>,
    generated: u64,
}

impl Worker<'_> {
    fn generate(&mut self, trip: usize) {
        let t = self.t;
        let events = t.trip_events(trip);
        self.candidates.clear();
        self.candidate_first.clear();
        self.candidate_first.push(0);
        for event in events.clone().skip(1) {
            if t.event_flags[event] & SET_DOWN != 0 {
                let station = t.event_station[event] as usize;
                let time = t.event_arrival[event];
                self.board(trip, event, station, time + t.change[station]);
                for walk in t.walk_range(station) {
                    let arrival = t.walk_arrival(walk, time);
                    if arrival < INF {
                        let to = t.walks[walk].to as usize;
                        self.board(trip, event, to, arrival + t.change[to]);
                    }
                }
            }
            // Earliest departure first, so that the reduction and the query meet the trips that
            // make later ones redundant before them. The sort is stable.
            let start = self.candidate_first[self.candidate_first.len() - 1];
            self.candidates[start..].sort_by_key(|&b| t.event_departure[b as usize]);
            self.candidate_first.push(self.candidates.len());
        }
        self.generated += self.candidates.len() as u64;
    }

    fn board(&mut self, a: usize, alighting: usize, station: usize, ready: i32) {
        let t = self.t;
        let a_first = t.trip_first[a] as usize;
        let j = alighting - a_first;
        for boarding in t.boardings_at(station) {
            let line = boarding.line as usize;
            let i = boarding.position as usize;
            let Some(b) = t.earliest_trip(line, i, ready) else {
                continue;
            };
            if line == t.trip_line[a] as usize && b >= a && i >= j {
                continue;
            }
            let event = t.trip_first[b] as usize + i;
            if self.is_u_turn(alighting, event) {
                continue;
            }
            self.candidates.push(event as u32);
        }
    }

    /// Whether changing one call earlier from `a` to one call later on `b` does as well.
    fn is_u_turn(&self, alighting: usize, boarding: usize) -> bool {
        let t = self.t;
        let back = alighting - 1;
        let on = boarding + 1;
        if on >= t.trip_first[t.event_trip[boarding] as usize + 1] as usize {
            return false;
        }
        let station = t.event_station[back] as usize;
        t.event_station[on] as usize == station
            && !self.walked_through[station]
            && t.event_flags[back] & SET_DOWN != 0
            && t.event_flags[on] & PICK_UP != 0
            && t.event_arrival[back] + t.change[station] <= t.event_departure[on]
    }

    fn reduce(&mut self, trip: usize) {
        let t = self.t;
        let events = t.trip_events(trip);
        self.labels.clear();
        self.kept.clear();
        self.kept.resize(self.candidates.len(), false);
        for j in (1..events.len()).rev() {
            let event = events.start + j;
            if t.event_flags[event] & SET_DOWN == 0 {
                continue;
            }
            self.labels.mark(t, event);
            for c in self.candidate_first[j - 1]..self.candidate_first[j] {
                let boarding = self.candidates[c] as usize;
                let end = t.trip_first[t.event_trip[boarding] as usize + 1] as usize;
                let mut changed = false;
                for later in boarding + 1..end {
                    if t.event_flags[later] & SET_DOWN != 0 {
                        changed |= self.labels.mark(t, later);
                    }
                }
                self.kept[c] = changed;
            }
        }
    }

    /// Appends the trip's kept transfers, and their number for each of its events.
    fn run(&mut self, trip: usize, chunk: &mut Chunk) {
        self.generate(trip);
        self.reduce(trip);
        chunk.counts.push(0);
        for j in 1..self.t.trip_events(trip).len() {
            let before = chunk.boarding.len();
            for c in self.candidate_first[j - 1]..self.candidate_first[j] {
                if self.kept[c] {
                    chunk.boarding.push(self.candidates[c]);
                }
            }
            chunk.counts.push((chunk.boarding.len() - before) as u32);
        }
    }
}

#[derive(Default)]
struct Chunk {
    counts: Vec<u32>,
    boarding: Vec<u32>,
}

pub fn compute(t: &Timetable, threads: usize) -> Transfers {
    const CHUNK: usize = 64;
    let next = AtomicUsize::new(0);
    let mut walked_into = vec![false; t.station_count()];
    for walk in &t.walks {
        walked_into[walk.to as usize] = true;
    }
    let walked_through: Vec<bool> = (0..t.station_count())
        .map(|s| walked_into[s] && !t.walk_range(s).is_empty())
        .collect();
    let mut chunks: Vec<(usize, Chunk)> = Vec::new();
    let mut generated = 0;
    thread::scope(|scope| {
        let workers: Vec<_> = (0..threads.max(1))
            .map(|_| {
                scope.spawn(|| {
                    let mut worker = Worker {
                        t,
                        walked_through: &walked_through,
                        labels: Labels::new(t.station_count()),
                        candidates: Vec::new(),
                        candidate_first: Vec::new(),
                        kept: Vec::new(),
                        generated: 0,
                    };
                    let mut done = Vec::new();
                    loop {
                        let start = next.fetch_add(CHUNK, Ordering::Relaxed);
                        if start >= t.trip_count() {
                            break;
                        }
                        let mut chunk = Chunk::default();
                        for trip in start..(start + CHUNK).min(t.trip_count()) {
                            worker.run(trip, &mut chunk);
                        }
                        done.push((start, chunk));
                    }
                    (done, worker.generated)
                })
            })
            .collect();
        for worker in workers {
            let (done, count) = worker.join().unwrap();
            chunks.extend(done);
            generated += count;
        }
    });
    chunks.sort_by_key(|c| c.0);

    let mut first = Vec::with_capacity(t.event_count() + 1);
    first.push(0);
    let mut boarding = Vec::with_capacity(chunks.iter().map(|c| c.1.boarding.len()).sum());
    for (_, chunk) in chunks {
        first.extend_from_slice(&chunk.counts);
        boarding.extend(chunk.boarding);
    }
    assert!(
        boarding.len() < u32::MAX as usize,
        "too many transfers for 32-bit offsets"
    );
    prefix_sum(&mut first);
    Transfers {
        first,
        boarding,
        generated,
    }
}
