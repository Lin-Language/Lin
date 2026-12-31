//! SPEC sections 1 and 2: stations, trips, walks and lines.

use std::collections::HashMap;

use crate::check::Check;
use crate::date::Date;
use crate::feed::{Call, Feed, TransferRow, DAY};
use crate::INF;

pub const PICK_UP: u8 = 1;
pub const SET_DOWN: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Window {
    pub start: i32,
    pub end: i32,
    pub duration: i32,
}

#[derive(Clone, Copy)]
pub struct Walk {
    pub from: u32,
    pub to: u32,
    first_window: u32,
    end_window: u32,
}

/// A boarding: a line picking up at a position.
#[derive(Clone, Copy)]
pub struct Boarding {
    pub line: u32,
    pub position: u32,
}

pub struct Station {
    pub id: String,
    pub code: String,
    pub lon: f64,
    pub lat: f64,
}

/// Lines, their trips and their events are numbered consecutively: the trips of line `l` are
/// `line_first_trip[l]..line_first_trip[l + 1]` and the events of trip `t` are
/// `trip_first[t]..trip_first[t + 1]`.
pub struct Timetable {
    pub stations: Vec<Station>,
    pub change: Vec<i32>,
    /// Walks ordered by (from, to); those from `p` are `walk_first[p]..walk_first[p + 1]`.
    pub walks: Vec<Walk>,
    pub walk_first: Vec<u32>,
    windows: Vec<Window>,
    pub line_first_trip: Vec<u32>,
    pub trip_line: Vec<u32>,
    pub trip_first: Vec<u32>,
    pub event_trip: Vec<u32>,
    pub event_station: Vec<u32>,
    pub event_arrival: Vec<i32>,
    pub event_departure: Vec<i32>,
    pub event_flags: Vec<u8>,
    /// The boardings of station `p` are `boardings[boarding_first[p]..boarding_first[p + 1]]`.
    pub boarding_first: Vec<u32>,
    pub boardings: Vec<Boarding>,
    /// Departures by line, then position, then trip.
    departures: Vec<i32>,
    departures_first: Vec<u32>,
}

impl Timetable {
    pub fn station_count(&self) -> usize {
        self.stations.len()
    }

    pub fn line_count(&self) -> usize {
        self.line_first_trip.len() - 1
    }

    pub fn trip_count(&self) -> usize {
        self.trip_line.len()
    }

    pub fn event_count(&self) -> usize {
        self.event_station.len()
    }

    pub fn line_trips(&self, line: usize) -> std::ops::Range<usize> {
        self.line_first_trip[line] as usize..self.line_first_trip[line + 1] as usize
    }

    pub fn trip_events(&self, trip: usize) -> std::ops::Range<usize> {
        self.trip_first[trip] as usize..self.trip_first[trip + 1] as usize
    }

    pub fn line_length(&self, line: usize) -> usize {
        self.trip_events(self.line_first_trip[line] as usize).len()
    }

    pub fn walk_range(&self, from: usize) -> std::ops::Range<usize> {
        self.walk_first[from] as usize..self.walk_first[from + 1] as usize
    }

    pub fn boardings_at(&self, station: usize) -> &[Boarding] {
        let range =
            self.boarding_first[station] as usize..self.boarding_first[station + 1] as usize;
        &self.boardings[range]
    }

    pub fn windows(&self, walk: usize) -> &[Window] {
        let walk = &self.walks[walk];
        &self.windows[walk.first_window as usize..walk.end_window as usize]
    }

    /// The earliest arrival over a walk when ready at its start at `time`.
    pub fn walk_arrival(&self, walk: usize, time: i32) -> i32 {
        let mut best = INF;
        for w in self.windows(walk) {
            if w.end >= time {
                best = best.min(time.max(w.start) + w.duration);
            }
        }
        best
    }

    /// The latest departure of the walk that arrives by `time`, which some departure must.
    pub fn latest_walk_departure(&self, walk: usize, time: i32) -> i32 {
        let mut latest = 0;
        for w in self.windows(walk) {
            if w.start + w.duration <= time {
                latest = latest.max(w.end.min(time - w.duration));
            }
        }
        latest
    }

    pub fn walk_between(&self, from: usize, to: usize) -> Option<usize> {
        let range = self.walk_range(from);
        let found = self.walks[range.clone()].binary_search_by_key(&(to as u32), |w| w.to);
        found.ok().map(|i| range.start + i)
    }

    /// The first trip of `line` departing `position` at or after `time`.
    pub fn earliest_trip(&self, line: usize, position: usize, time: i32) -> Option<usize> {
        let first = self.line_first_trip[line] as usize;
        let count = self.line_first_trip[line + 1] as usize - first;
        let start = self.departures_first[line] as usize + position * count;
        let departures = &self.departures[start..start + count];
        let index = departures.partition_point(|&d| d < time);
        (index < count).then_some(first + index)
    }

    pub fn check(&self) -> u64 {
        let mut check = Check::default();
        for e in 0..self.event_count() {
            check.add(self.event_station[e].into());
            check.add(self.event_arrival[e].into());
            check.add(self.event_departure[e].into());
            check.add(self.event_flags[e].into());
        }
        for &trip in &self.line_first_trip[..self.line_count()] {
            check.add(trip.into());
        }
        for &change in &self.change {
            check.add(change.into());
        }
        for (i, walk) in self.walks.iter().enumerate() {
            check.add(walk.from.into());
            check.add(walk.to.into());
            for w in self.windows(i) {
                check.add(w.start.into());
                check.add(w.end.into());
                check.add(w.duration.into());
            }
        }
        check.value()
    }
}

/// A trip on one date of the horizon, with calls at stations (still numbered as stops).
struct Instance {
    number: u32,
    offset: i32,
    calls: Vec<Call>,
}

fn station_of(feed: &Feed, mut stop: u32) -> u32 {
    for _ in 0..10 {
        match feed.stops[stop as usize].parent {
            Some(parent) => stop = parent,
            None => break,
        }
    }
    stop
}

fn runs(days: u8, offset: i32) -> bool {
    days & (1 << (offset + 1)) != 0
}

/// The calls of every trip at stations, without those that neither pick up nor set down.
fn station_calls(feed: &Feed) -> Vec<Vec<Call>> {
    feed.trips
        .iter()
        .map(|trip| {
            trip.calls
                .iter()
                .filter(|c| c.pickup || c.set_down)
                .map(|&c| Call {
                    stop: station_of(feed, c.stop),
                    ..c
                })
                .collect()
        })
        .collect()
}

/// The calls of the train formed by a coupling, and whether the second trip is a day later.
fn couple(
    feed: &Feed,
    row: &TransferRow,
    first: &[Call],
    second: &[Call],
) -> Option<(Vec<Call>, bool)> {
    let at = |stop: Option<u32>| stop.map(|s| station_of(feed, s));
    let from = match at(row.from_stop) {
        Some(station) => first.iter().rposition(|c| c.stop == station)?,
        None => first.len().checked_sub(1)?,
    };
    let to = match at(row.to_stop) {
        Some(station) => second.iter().position(|c| c.stop == station)?,
        None => (!second.is_empty()).then_some(0)?,
    };
    let shifted = second[to].departure < first[from].arrival;
    let shift = if shifted { DAY } else { 0 };
    if second[to].departure + shift < first[from].arrival {
        return None;
    }
    let later = |c: &Call| Call {
        arrival: c.arrival + shift,
        departure: c.departure + shift,
        ..*c
    };
    let mut calls = first[..from].to_vec();
    let joined = Call {
        departure: second[to].departure + shift,
        pickup: second[to].pickup,
        ..first[from]
    };
    if joined.pickup || joined.set_down {
        calls.push(joined);
    }
    calls.extend(second[to + 1..].iter().map(later));
    Some((calls, shifted))
}

/// Trip instances in the order of SPEC section 2, before patterns are formed.
fn instances(feed: &Feed) -> Vec<Instance> {
    let calls = station_calls(feed);
    let mut result = Vec::new();
    let mut add = |number: u32, offset: i32, base: &[Call]| {
        if base.len() < 2 {
            return;
        }
        let shift = offset * DAY;
        let mut calls: Vec<Call> = base
            .iter()
            .map(|c| Call {
                arrival: c.arrival + shift,
                departure: c.departure + shift,
                ..*c
            })
            .collect();
        calls[0].set_down = false;
        calls.last_mut().unwrap().pickup = false;
        if offset == -1 && calls.last().unwrap().arrival < 0 {
            return;
        }
        result.push(Instance {
            number,
            offset,
            calls,
        });
    };
    for (number, trip) in feed.trips.iter().enumerate() {
        for offset in -1..=1 {
            if runs(trip.days, offset) {
                add(number as u32, offset, &calls[number]);
            }
        }
    }
    let couplings = feed.transfers.iter().filter(|r| r.kind == 4);
    for (number, row) in (feed.trips.len() as u32..).zip(couplings) {
        let (Some(a), Some(b)) = (row.from_trip, row.to_trip) else {
            continue;
        };
        let (a, b) = (a as usize, b as usize);
        let Some((joined, shifted)) = couple(feed, row, &calls[a], &calls[b]) else {
            continue;
        };
        for offset in -1..=1 {
            if runs(feed.trips[a].days, offset)
                && runs(feed.trips[b].days, offset + i32::from(shifted))
            {
                add(number, offset, &joined);
            }
        }
    }
    result.sort_by_key(|i| {
        (
            i.calls[0].departure,
            i.calls[i.calls.len() - 1].arrival,
            i.number,
            i.offset,
        )
    });
    result
}

/// Numbers the stations called at, rewriting the calls to use those numbers.
fn number_stations(feed: &Feed, instances: &mut [Instance]) -> (Vec<Station>, Vec<u32>) {
    let mut used = vec![false; feed.stops.len()];
    for call in instances.iter().flat_map(|i| &i.calls) {
        used[call.stop as usize] = true;
    }
    let mut stops: Vec<usize> = (0..feed.stops.len()).filter(|&s| used[s]).collect();
    stops.sort_by(|&a, &b| feed.stops[a].id.cmp(&feed.stops[b].id));
    let mut number = vec![u32::MAX; feed.stops.len()];
    let stations = stops
        .iter()
        .enumerate()
        .map(|(n, &s)| {
            number[s] = n as u32;
            let stop = &feed.stops[s];
            Station {
                id: stop.id.clone(),
                code: stop.code.clone(),
                lon: stop.lon,
                lat: stop.lat,
            }
        })
        .collect();
    for call in instances.iter_mut().flat_map(|i| &mut i.calls) {
        call.stop = number[call.stop as usize];
    }
    (stations, number)
}

fn walk_windows(row: &TransferRow, date: Date) -> impl Iterator<Item = Window> + '_ {
    (0..3).filter_map(move |offset| {
        let day = date.plus(offset);
        let open = row.days[day.weekday()] != Some(false)
            && row.start_date.is_none_or(|s| s <= day)
            && row.end_date.is_none_or(|e| day <= e);
        let shift = offset as i32 * DAY;
        open.then(|| Window {
            start: shift + row.start_time.unwrap_or(0),
            end: shift + row.end_time.unwrap_or(DAY - 1),
            duration: row.min_time,
        })
    })
}

pub fn build(feed: &Feed) -> Timetable {
    let mut instances = instances(feed);
    let (stations, station_number) = number_stations(feed, &mut instances);
    let n = stations.len();

    let mut change = vec![0; n];
    let mut pooled: HashMap<(u32, u32), Vec<Window>> = HashMap::new();
    for row in feed.transfers.iter().filter(|r| r.kind == 2) {
        let number = |stop: Option<u32>| {
            stop.map(|s| station_number[station_of(feed, s) as usize])
                .filter(|&s| s != u32::MAX)
        };
        let (Some(from), Some(to)) = (number(row.from_stop), number(row.to_stop)) else {
            continue;
        };
        if from == to {
            change[from as usize] = row.min_time;
        } else {
            pooled
                .entry((from, to))
                .or_default()
                .extend(walk_windows(row, feed.date));
        }
    }
    let mut pairs: Vec<_> = pooled.into_iter().filter(|(_, w)| !w.is_empty()).collect();
    pairs.sort_by_key(|(pair, _)| *pair);
    let mut walks = Vec::with_capacity(pairs.len());
    let mut windows = Vec::new();
    let mut walk_first = vec![0u32; n + 1];
    for ((from, to), mut pool) in pairs {
        pool.sort();
        walk_first[from as usize + 1] += 1;
        let first_window = windows.len() as u32;
        windows.append(&mut pool);
        walks.push(Walk {
            from,
            to,
            first_window,
            end_window: windows.len() as u32,
        });
    }
    prefix_sum(&mut walk_first);

    // Lines: the instances of each pattern, split so that no trip overtakes another.
    let mut patterns: HashMap<Vec<u32>, Vec<usize>> = HashMap::new();
    let mut lines: Vec<Vec<usize>> = Vec::new();
    let mut key = Vec::new();
    for (i, instance) in instances.iter().enumerate() {
        key.clear();
        key.extend(
            instance
                .calls
                .iter()
                .map(|c| c.stop << 2 | u32::from(flags(c))),
        );
        if !patterns.contains_key(&key) {
            patterns.insert(key.clone(), Vec::new());
        }
        let of_pattern = patterns.get_mut(&key).unwrap();
        let fits = |&&line: &&usize| {
            let last = &instances[*lines[line].last().unwrap()].calls;
            last.iter()
                .zip(&instance.calls)
                .all(|(a, b)| a.arrival <= b.arrival && a.departure <= b.departure)
        };
        match of_pattern.iter().find(fits) {
            Some(&line) => lines[line].push(i),
            None => {
                of_pattern.push(lines.len());
                lines.push(vec![i]);
            }
        }
    }

    let mut line_first_trip = vec![0];
    let mut trip_line = Vec::with_capacity(instances.len());
    let mut trip_first = vec![0];
    let mut event_trip = Vec::new();
    let mut event_station = Vec::new();
    let mut event_arrival = Vec::new();
    let mut event_departure = Vec::new();
    let mut event_flags = Vec::new();
    let mut departures = Vec::new();
    let mut departures_first = Vec::new();
    let mut at_station: Vec<Vec<Boarding>> = (0..n).map(|_| Vec::new()).collect();
    for (line, members) in lines.iter().enumerate() {
        for &i in members {
            let trip = trip_line.len() as u32;
            trip_line.push(line as u32);
            for call in &instances[i].calls {
                event_trip.push(trip);
                event_station.push(call.stop);
                event_arrival.push(call.arrival);
                event_departure.push(call.departure);
                event_flags.push(flags(call));
            }
            trip_first.push(event_station.len() as u32);
        }
        line_first_trip.push(trip_line.len() as u32);
        departures_first.push(departures.len() as u32);
        let pattern = &instances[members[0]].calls;
        for (position, call) in pattern.iter().enumerate() {
            departures.extend(
                members
                    .iter()
                    .map(|&i| instances[i].calls[position].departure),
            );
            if call.pickup {
                let boarding = Boarding {
                    line: line as u32,
                    position: position as u32,
                };
                at_station[call.stop as usize].push(boarding);
            }
        }
    }
    let mut boarding_first = vec![0];
    let mut boardings = Vec::new();
    for list in at_station {
        boardings.extend(list);
        boarding_first.push(boardings.len() as u32);
    }

    Timetable {
        stations,
        change,
        walks,
        walk_first,
        windows,
        line_first_trip,
        trip_line,
        trip_first,
        event_trip,
        event_station,
        event_arrival,
        event_departure,
        event_flags,
        boarding_first,
        boardings,
        departures,
        departures_first,
    }
}

fn flags(call: &Call) -> u8 {
    u8::from(call.pickup) * PICK_UP + u8::from(call.set_down) * SET_DOWN
}

/// Turns per-item counts, stored one place up, into start offsets.
pub fn prefix_sum(counts: &mut [u32]) {
    for i in 1..counts.len() {
        counts[i] += counts[i - 1];
    }
}
