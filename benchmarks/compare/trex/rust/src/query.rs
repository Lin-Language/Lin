//! SPEC section 6: the Trip-Based query and the T-REX overlay query.

mod range;

pub use range::{RangeRouter, Triple};

use crate::check::Check;
use crate::partition::Partition;
use crate::ranks::Ranks;
use crate::sets::Query;
use crate::timetable::{prefix_sum, Timetable, SET_DOWN};
use crate::transfers::Transfers;
use crate::INF;

const NONE: u32 = u32::MAX;

/// A Pareto-optimal pair, with where its journey ends.
#[derive(Clone, Copy, Debug)]
pub struct Found {
    pub arrival: i32,
    pub trips: u32,
    /// The segment and event left to reach the target; unused without trips.
    segment: u32,
    exit: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leg {
    Walk {
        from: u32,
        to: u32,
        departure: i32,
        arrival: i32,
    },
    Ride {
        trip: u32,
        from: u32,
        to: u32,
    },
}

#[derive(Default, Clone, Copy)]
pub struct Counters {
    pub relaxed: u64,
    pub segments: u64,
}

#[derive(Clone, Copy)]
struct Segment {
    from: u32,
    end: u32,
    parent: u32,
    /// The first event after boarding, which is before `from` in the later pieces of a split.
    on: u32,
}

/// A transfer, as the query needs it. Most are rejected by the reached index, which needs only
/// these two fields.
#[derive(Clone, Copy)]
struct Target {
    trip: u32,
    /// The position after boarding.
    position: u32,
}

/// Transfers by alighting event.
pub struct Graph {
    first: Vec<u32>,
    targets: Vec<Target>,
}

impl Graph {
    fn new(t: &Timetable, transfers: &Transfers, keep: impl Fn(usize) -> bool) -> Graph {
        let mut first = vec![0; transfers.first.len()];
        let mut targets = Vec::new();
        for event in 0..transfers.first.len() - 1 {
            let range = transfers.first[event] as usize..transfers.first[event + 1] as usize;
            for (i, &boarding) in range.clone().zip(&transfers.boarding[range]) {
                if keep(i) {
                    let trip = t.event_trip[boarding as usize];
                    let position = boarding + 1 - t.trip_first[trip as usize];
                    targets.push(Target { trip, position });
                }
            }
            first[event + 1] = targets.len() as u32;
        }
        Graph { first, targets }
    }

    /// Asks for the memory of a segment a few places ahead in the queue: its index entry, and
    /// then the transfers themselves.
    #[inline]
    fn prefetch(&self, queue: &[Segment], i: usize) {
        if let Some(&s) = queue.get(i + 16) {
            self.prefetch_index(s);
        }
        if let Some(&s) = queue.get(i + 6) {
            self.prefetch_targets(s);
        }
    }

    /// The two index entries `between` reads for the segment.
    #[inline]
    fn prefetch_index(&self, s: Segment) {
        prefetch(self.first.as_ptr().wrapping_add(s.from as usize));
        prefetch(self.first.as_ptr().wrapping_add(s.end as usize));
    }

    #[inline]
    fn prefetch_targets(&self, s: Segment) {
        prefetch(
            self.targets
                .as_ptr()
                .wrapping_add(self.first[s.from as usize] as usize),
        );
    }

    fn between(&self, from: u32, end: u32) -> &[Target] {
        &self.targets[self.first[from as usize] as usize..self.first[end as usize] as usize]
    }
}

#[inline]
fn prefetch<T>(address: *const T) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a prefetch is a hint that cannot fault, whatever the address.
    unsafe {
        std::arch::x86_64::_mm_prefetch(address.cast(), std::arch::x86_64::_MM_HINT_T0);
    }
}

/// What scanning a segment for the target reads about an event.
#[derive(Clone, Copy)]
struct Visit {
    arrival: i32,
    /// The station if the event sets down, otherwise the number of stations.
    set_down_at: u32,
}

/// What both queries read about the timetable.
pub struct Network<'a> {
    pub t: &'a Timetable,
    visits: Vec<Visit>,
    /// The number of events of each trip, and the trip after the last of its line.
    lengths: Vec<u16>,
    line_end: Vec<u32>,
    /// Walks into station `p` are `into[into_first[p]..into_first[p + 1]]`, as walk numbers.
    into_first: Vec<u32>,
    into: Vec<u32>,
}

impl<'a> Network<'a> {
    pub fn new(t: &'a Timetable) -> Network<'a> {
        let n = t.station_count();
        let visits = (0..t.event_count())
            .map(|e| Visit {
                arrival: t.event_arrival[e],
                set_down_at: if t.event_flags[e] & SET_DOWN != 0 {
                    t.event_station[e]
                } else {
                    n as u32
                },
            })
            .collect();
        let lengths = (0..t.trip_count())
            .map(|trip| u16::try_from(t.trip_events(trip).len()).expect("trip too long"))
            .collect();
        let line_end = t
            .trip_line
            .iter()
            .map(|&l| t.line_first_trip[l as usize + 1])
            .collect();
        let mut into_first = vec![0; n + 1];
        for walk in &t.walks {
            into_first[walk.to as usize + 1] += 1;
        }
        prefix_sum(&mut into_first);
        let mut into = vec![0; t.walks.len()];
        let mut next = into_first.clone();
        for (i, walk) in t.walks.iter().enumerate() {
            into[next[walk.to as usize] as usize] = i as u32;
            next[walk.to as usize] += 1;
        }
        Network {
            t,
            visits,
            lengths,
            line_end,
            into_first,
            into,
        }
    }
}

/// Queues the part of the transfer's trip that has not been scanned, and marks it as scanned on
/// that trip and all later ones of its line. Most calls find it scanned already.
#[inline]
fn enqueue(
    reached: &mut [u32],
    base: u32,
    network: &Network,
    Target { trip, position }: Target,
    parent: u32,
    push: impl FnOnce(Segment),
) {
    let trip = trip as usize;
    let value = base + position;
    let previous = reached[trip];
    if previous <= value {
        return;
    }
    // An entry of an earlier query is at least an epoch above the base.
    let end = (previous - base).min(u32::from(network.lengths[trip]));
    if position >= end {
        return;
    }
    // Read ahead of the marking, so that its cache miss overlaps that work.
    let first = network.t.trip_first[trip];
    for later in &mut reached[trip..network.line_end[trip] as usize] {
        if *later <= value {
            break;
        }
        *later = value;
    }
    let on = first + position;
    push(Segment {
        from: on,
        end: first + end,
        parent,
        on,
    });
}

/// How a station reaches the target.
#[derive(Clone, Copy, PartialEq)]
enum Access {
    None,
    AtTarget,
    Walk(u32),
}

/// Larger than any position in a trip.
const EPOCH: u32 = 1 << 16;

/// Per trip, the first position already scanned, offset by a base that falls with every query,
/// so that entries of earlier queries read as not reached without being cleared.
struct Reached {
    value: Vec<u32>,
    base: u32,
}

impl Reached {
    fn new(trips: usize) -> Reached {
        Reached {
            value: vec![u32::MAX; trips],
            base: u32::MAX - EPOCH,
        }
    }

    fn next_query(&mut self) {
        if self.base < EPOCH {
            self.value.fill(u32::MAX);
            self.base = u32::MAX - EPOCH;
        }
        self.base -= EPOCH;
    }
}

/// The per-query state both algorithms share.
struct State {
    reached: Reached,
    access: Vec<Access>,
    target: u32,
    best: i32,
    found: Vec<Found>,
    queue: Vec<Segment>,
    counters: Counters,
}

impl State {
    fn new(t: &Timetable) -> State {
        State {
            reached: Reached::new(t.trip_count()),
            access: vec![Access::None; t.station_count() + 1],
            target: 0,
            best: INF,
            found: Vec::new(),
            queue: Vec::new(),
            counters: Counters::default(),
        }
    }

    fn start(&mut self, network: &Network, query: Query) {
        self.reached.next_query();
        self.access[self.target as usize] = Access::None;
        for &walk in Self::walks_into(network, self.target) {
            self.access[network.t.walks[walk as usize].from as usize] = Access::None;
        }
        self.target = query.target;
        for &walk in Self::walks_into(network, self.target) {
            self.access[network.t.walks[walk as usize].from as usize] = Access::Walk(walk);
        }
        self.access[self.target as usize] = Access::AtTarget;
        self.best = INF;
        self.found.clear();
        self.queue.clear();
    }

    fn walks_into<'n>(network: &'n Network, station: u32) -> &'n [u32] {
        let range = network.into_first[station as usize] as usize
            ..network.into_first[station as usize + 1] as usize;
        &network.into[range]
    }

    fn offer(&mut self, found: Found) {
        if found.arrival < self.best {
            self.best = found.arrival;
            match self.found.last_mut() {
                Some(last) if last.trips == found.trips => *last = found,
                _ => self.found.push(found),
            }
        }
    }

    /// Looks for the target along the events `from..end`, scanned in round `trips`.
    #[inline]
    fn scan_for_target(
        &mut self,
        network: &Network,
        segment: u32,
        from: u32,
        end: u32,
        trips: u32,
    ) {
        for (e, visit) in (from..end).zip(&network.visits[from as usize..end as usize]) {
            if visit.arrival >= self.best {
                break;
            }
            let arrival = match self.access[visit.set_down_at as usize] {
                Access::None => continue,
                Access::AtTarget => visit.arrival,
                Access::Walk(walk) => network.t.walk_arrival(walk as usize, visit.arrival),
            };
            self.offer(Found {
                arrival,
                trips,
                segment,
                exit: e,
            });
        }
    }

    /// Boards at the source: the initial walk and the segments of round 1.
    fn board(&mut self, network: &Network, query: Query, mut push: impl FnMut(Segment)) {
        let t = network.t;
        let source = query.source as usize;
        if let Some(walk) = t.walk_between(source, query.target as usize) {
            let arrival = t.walk_arrival(walk, query.time);
            self.offer(Found {
                arrival,
                trips: 0,
                segment: NONE,
                exit: NONE,
            });
        }
        let mut at = |state: &mut State, station: usize, ready: i32| {
            for boarding in t.boardings_at(station) {
                let (line, position) = (boarding.line as usize, boarding.position);
                if let Some(trip) = t.earliest_trip(line, position as usize, ready) {
                    let target = Target {
                        trip: trip as u32,
                        position: position + 1,
                    };
                    let (reached, base) = (&mut state.reached.value, state.reached.base);
                    enqueue(reached, base, network, target, NONE, &mut push);
                }
            }
        };
        at(self, source, query.time);
        for walk in t.walk_range(source) {
            let arrival = t.walk_arrival(walk, query.time);
            if arrival < INF {
                let to = t.walks[walk].to as usize;
                at(self, to, arrival + t.change[to]);
            }
        }
    }
}

pub trait Router {
    fn run(&mut self, query: Query);
    /// The Pareto pairs of the last query, by ascending number of trips.
    fn found(&self) -> &[Found];
    /// The legs of the journey of one of those pairs.
    fn journey(&self, query: Query, found: Found) -> Vec<Leg>;
    fn counters(&self) -> Counters;

    fn check(&self, check: &mut Check) {
        for found in self.found() {
            check.add(found.arrival.into());
            check.add(found.trips.into());
        }
        check.add(-1);
    }
}

/// Reads a journey back from parent segments. `transfers` gives those a segment relaxed.
fn unpack<'g>(
    state: &State,
    network: &Network,
    query: Query,
    found: Found,
    transfers: impl Fn(u32) -> (&'g Graph, u32, u32),
) -> Vec<Leg> {
    let t = network.t;
    let target = query.target;
    let mut legs = Vec::new();
    if found.trips == 0 {
        let (from, departure) = (query.source, query.time);
        legs.push(Leg::Walk {
            from,
            to: target,
            departure,
            arrival: found.arrival,
        });
        return legs;
    }
    let mut segment = found.segment;
    let mut exit = found.exit;
    let station = t.event_station[exit as usize];
    if station != target {
        let departure = t.event_arrival[exit as usize];
        legs.push(Leg::Walk {
            from: station,
            to: target,
            departure,
            arrival: found.arrival,
        });
    }
    loop {
        let s = state.queue[segment as usize];
        let boarded = s.on - 1;
        let trip = t.event_trip[boarded as usize];
        let first = t.trip_first[trip as usize];
        legs.push(Leg::Ride {
            trip,
            from: boarded - first,
            to: exit - first,
        });
        let station = t.event_station[boarded as usize];
        if s.parent == NONE {
            if station != query.source {
                let walk = t
                    .walk_between(query.source as usize, station as usize)
                    .unwrap();
                let arrival = t.walk_arrival(walk, query.time);
                let (from, departure) = (query.source, query.time);
                legs.push(Leg::Walk {
                    from,
                    to: station,
                    departure,
                    arrival,
                });
            }
            break;
        }
        let (graph, from, end) = transfers(s.parent);
        exit = (from..end)
            .find(|&e| {
                let boards = |x: &Target| t.trip_first[x.trip as usize] + x.position == s.on;
                graph.between(e, e + 1).iter().any(boards)
            })
            .expect("parent segment has the transfer");
        let alighted = t.event_station[exit as usize];
        if alighted != station {
            let walk = t.walk_between(alighted as usize, station as usize).unwrap();
            let departure = t.event_arrival[exit as usize];
            let arrival = t.walk_arrival(walk, departure);
            legs.push(Leg::Walk {
                from: alighted,
                to: station,
                departure,
                arrival,
            });
        }
        segment = s.parent;
    }
    legs.reverse();
    legs
}

/// The Trip-Based query of Witt: every transfer is followed.
pub struct TripBased<'a> {
    network: &'a Network<'a>,
    graph: &'a Graph,
    state: State,
    profile: range::Profile,
}

pub fn full_graph(t: &Timetable, transfers: &Transfers) -> Graph {
    Graph::new(t, transfers, |_| true)
}

impl<'a> TripBased<'a> {
    pub fn new(network: &'a Network<'a>, graph: &'a Graph) -> Self {
        TripBased {
            network,
            graph,
            state: State::new(network.t),
            profile: range::Profile::new(network),
        }
    }
}

impl Router for TripBased<'_> {
    fn run(&mut self, query: Query) {
        let network = self.network;
        let t = network.t;
        let state = &mut self.state;
        state.start(network, query);
        let mut queue = std::mem::take(&mut state.queue);
        state.board(network, query, |segment| queue.push(segment));

        let mut begin = 0;
        let mut trips = 1;
        while begin < queue.len() {
            let round = begin..queue.len();
            state.counters.segments += round.len() as u64;
            for i in round.clone() {
                if let Some(ahead) = queue.get(i + 8) {
                    prefetch(network.visits.as_ptr().wrapping_add(ahead.from as usize));
                }
                let s = queue[i];
                state.scan_for_target(network, i as u32, s.from, s.end, trips);
            }
            // Target pruning, with the best arrival of the whole round.
            for s in &mut queue[round.clone()] {
                let mut end = s.from;
                while end < s.end && t.event_arrival[end as usize] < state.best {
                    end += 1;
                }
                s.end = end;
            }
            for i in round.clone() {
                self.graph.prefetch(&queue, i);
                let s = queue[i];
                let targets = self.graph.between(s.from, s.end);
                state.counters.relaxed += targets.len() as u64;
                let base = state.reached.base;
                let reached = state.reached.value.as_mut_slice();
                for &target in targets {
                    enqueue(reached, base, network, target, i as u32, |next| {
                        queue.push(next)
                    });
                }
            }
            begin = round.end;
            trips += 1;
        }
        state.queue = queue;
    }

    fn found(&self) -> &[Found] {
        &self.state.found
    }

    fn journey(&self, query: Query, found: Found) -> Vec<Leg> {
        unpack(&self.state, self.network, query, found, |parent| {
            let s = self.state.queue[parent as usize];
            (self.graph, s.from, s.end)
        })
    }

    fn counters(&self) -> Counters {
        self.state.counters
    }
}

/// The transfers of each rank and above, and where trips cross cell boundaries.
pub struct Overlays {
    levels: u32,
    graphs: Vec<Graph>,
    cell: Vec<u32>,
    event_cell: Vec<u32>,
    /// `boundary[e * levels + l]` is the number of events from `e` to the first later one of
    /// its trip whose cell on level `l` differs, or to the end of the trip.
    boundary: Vec<u16>,
}

impl Overlays {
    /// Every transfer: what the Trip-Based query follows.
    pub fn full(&self) -> &Graph {
        &self.graphs[0]
    }

    /// The bytes the transfers and tables of the overlays take.
    pub fn bytes(&self) -> usize {
        let graphs: usize = self
            .graphs
            .iter()
            .map(|g| g.first.len() * 4 + g.targets.len() * 8)
            .sum();
        graphs + self.boundary.len() * 2 + self.event_cell.len() * 4
    }

    pub fn new(t: &Timetable, transfers: &Transfers, partition: &Partition, ranks: &Ranks) -> Self {
        let levels = partition.levels;
        let graphs = (0..=levels)
            .map(|l| Graph::new(t, transfers, |i| u32::from(ranks.rank[i]) >= l))
            .collect();
        let event_cell: Vec<u32> = t
            .event_station
            .iter()
            .map(|&s| partition.cell[s as usize])
            .collect();
        let k = levels as usize;
        let mut boundary = vec![0; t.event_count() * k];
        for trip in 0..t.trip_count() {
            let events = t.trip_events(trip);
            for e in events.clone().rev() {
                for l in 0..k {
                    let ends_here =
                        e + 1 == events.end || event_cell[e] >> l != event_cell[e + 1] >> l;
                    boundary[e * k + l] = if ends_here {
                        1
                    } else {
                        boundary[(e + 1) * k + l] + 1
                    };
                }
            }
        }
        Overlays {
            levels,
            graphs,
            cell: partition.cell.clone(),
            event_cell,
            boundary,
        }
    }
}

/// The overlay query of T-REX.
pub struct Trex<'a> {
    network: &'a Network<'a>,
    overlays: &'a Overlays,
    state: State,
    /// The level of each queued segment.
    levels: Vec<u8>,
    /// Segments queued for the next round, not yet split at cell boundaries.
    unsplit: Vec<Segment>,
    in_target_cell: Vec<u32>,
    profile: range::Profile,
}

impl<'a> Trex<'a> {
    pub fn new(network: &'a Network<'a>, overlays: &'a Overlays) -> Self {
        Trex {
            network,
            overlays,
            state: State::new(network.t),
            levels: Vec::new(),
            unsplit: Vec::new(),
            in_target_cell: Vec::new(),
            profile: range::Profile::new(network),
        }
    }
}

/// The number of bits of `a ^ b`: the lowest level on which the two cells are the same.
#[inline]
fn lowest_common_level(a: u32, b: u32) -> u32 {
    u32::BITS - (a ^ b).leading_zeros()
}

impl Router for Trex<'_> {
    fn run(&mut self, query: Query) {
        let network = self.network;
        let t = network.t;
        let overlays = self.overlays;
        let k = overlays.levels as usize;
        let source_cell = overlays.cell[query.source as usize];
        let target_cell = overlays.cell[query.target as usize];
        let state = &mut self.state;
        state.start(network, query);
        let mut queue = std::mem::take(&mut state.queue);
        let unsplit = &mut self.unsplit;
        unsplit.clear();
        self.levels.clear();
        let level_at = |event: u32| {
            let cell = overlays.event_cell[event as usize];
            lowest_common_level(cell, source_cell).min(lowest_common_level(cell, target_cell))
        };
        state.board(network, query, |segment| unsplit.push(segment));

        let mut trips = 1;
        while !unsplit.is_empty() {
            let begin = queue.len();
            self.in_target_cell.clear();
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
                        let below = level.saturating_sub(1) as usize;
                        let below = below.min(k - 1);
                        (from + u32::from(overlays.boundary[from as usize * k + below]))
                            .min(segment.end)
                    };
                    if overlays.event_cell[from as usize] == target_cell {
                        self.in_target_cell.push(queue.len() as u32);
                    }
                    queue.push(Segment {
                        from,
                        end: next,
                        ..segment
                    });
                    self.levels.push(level as u8);
                    if next >= segment.end {
                        break;
                    }
                    from = next;
                }
            }
            unsplit.clear();
            let end = queue.len();
            state.counters.segments += (end - begin) as u64;

            for &i in &self.in_target_cell {
                let s = queue[i as usize];
                state.scan_for_target(network, i, s.from, s.end, trips);
            }
            for i in begin..end {
                if let Some(ahead) = queue.get(i + 16) {
                    prefetch(t.event_arrival.as_ptr().wrapping_add(ahead.from as usize));
                }
                let s = queue[i];
                // Lazy target pruning looks at the first event only.
                if t.event_arrival[s.from as usize] >= state.best {
                    continue;
                }
                let level = self.levels[i];
                if let (Some(&s), Some(&at)) = (queue.get(i + 16), self.levels.get(i + 16)) {
                    overlays.graphs[at as usize].prefetch_index(s);
                }
                if let (Some(&s), Some(&at)) = (queue.get(i + 6), self.levels.get(i + 6)) {
                    overlays.graphs[at as usize].prefetch_targets(s);
                }
                let targets = overlays.graphs[level as usize].between(s.from, s.end);
                state.counters.relaxed += targets.len() as u64;
                let base = state.reached.base;
                let reached = state.reached.value.as_mut_slice();
                for &target in targets {
                    enqueue(reached, base, network, target, i as u32, |next| {
                        unsplit.push(next)
                    });
                }
            }
            trips += 1;
        }
        state.queue = queue;
    }

    fn found(&self) -> &[Found] {
        &self.state.found
    }

    fn journey(&self, query: Query, found: Found) -> Vec<Leg> {
        unpack(&self.state, self.network, query, found, |parent| {
            let s = self.state.queue[parent as usize];
            (
                &self.overlays.graphs[self.levels[parent as usize] as usize],
                s.from,
                s.end,
            )
        })
    }

    fn counters(&self) -> Counters {
        self.state.counters
    }
}
