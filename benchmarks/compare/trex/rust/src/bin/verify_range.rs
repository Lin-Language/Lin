//! Proves the range query results. The reference runs the independent RAPTOR separately just
//! after the range and for every departure in it, and keeps what no later departure beats; range RAPTOR,
//! Trip-Based routing and T-REX must give the same triples, and every journey must follow the
//! timetable and leave when its triple says.
//!
//! `verify_range <folder> [--date YYYYMMDD] [--levels K,..] [--imbalance F] [--two-hours N]
//! [--day N] [--against-tb N]`: `two-hours` and `day` are the queries per set checked against the
//! reference, `against-tb` those on which T-REX is also compared with Trip-Based routing.

use std::path::PathBuf;
use std::process::exit;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use trex::date::Date;
use trex::query::{full_graph, Leg, Network, Overlays, RangeRouter, Trex, TripBased, Triple};
use trex::raptor::Raptor;
use trex::rraptor::RangeRaptor;
use trex::sets::{self, Query};
use trex::timetable::{Timetable, PICK_UP};
use trex::{feed, journey, partition, ranks, timetable, transfers, INF};

const USAGE: &str = "usage: verify_range <folder> [--date YYYYMMDD] [--levels K,..] \
                     [--imbalance F] [--two-hours N] [--day N] [--against-tb N] [--threads N]";

struct Options {
    folder: PathBuf,
    date: Date,
    levels: Vec<u32>,
    imbalance: i64,
    two_hours: usize,
    day: usize,
    against_tb: usize,
    threads: usize,
}

fn options() -> Option<Options> {
    let mut args = std::env::args().skip(1);
    let mut options = Options {
        folder: PathBuf::new(),
        date: Date::parse("20270112")?,
        levels: vec![5],
        imbalance: 25,
        two_hours: 200,
        day: 50,
        against_tb: 1000,
        threads: 16,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--date" => options.date = Date::parse(&args.next()?)?,
            "--levels" => {
                options.levels = args
                    .next()?
                    .split(',')
                    .map(|v| v.parse().ok())
                    .collect::<Option<_>>()?;
            }
            "--imbalance" => options.imbalance = args.next()?.parse().ok()?,
            "--two-hours" => options.two_hours = args.next()?.parse().ok()?,
            "--day" => options.day = args.next()?.parse().ok()?,
            "--against-tb" => options.against_tb = args.next()?.parse().ok()?,
            "--threads" => options.threads = args.next()?.parse().ok()?,
            _ => options.folder = PathBuf::from(arg),
        }
    }
    (!options.folder.as_os_str().is_empty()).then_some(options)
}

/// The latest departure from the source that walks to a train leaving `ready` after its change
/// time, found by bisection as walking later never arrives earlier.
fn latest_leave(t: &Timetable, walk: usize, from: i32, to: i32, ready: i32) -> Option<i32> {
    if t.walk_arrival(walk, from) > ready || t.walk_arrival(walk, to + 1) <= ready {
        return None;
    }
    let (mut low, mut high) = (from, to);
    while low < high {
        let middle = low + (high - low + 1) / 2;
        if t.walk_arrival(walk, middle) <= ready {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    Some(low)
}

/// Every time in `from..=to` at which some train can be left for, latest first.
fn departures(t: &Timetable, source: usize, from: i32, to: i32) -> Vec<i32> {
    let mut departures = Vec::new();
    let mut at = |station: usize, leave: &dyn Fn(i32) -> Option<i32>| {
        for boarding in t.boardings_at(station) {
            for trip in t.line_trips(boarding.line as usize) {
                let event = t.trip_first[trip] as usize + boarding.position as usize;
                if t.event_flags[event] & PICK_UP != 0 {
                    departures.extend(leave(t.event_departure[event]));
                }
            }
        }
    };
    at(source, &|d| (from..=to).contains(&d).then_some(d));
    for walk in t.walk_range(source) {
        let station = t.walks[walk].to as usize;
        at(station, &|d| {
            latest_leave(t, walk, from, to, d - t.change[station])
        });
    }
    departures.sort_unstable_by(|a, b| b.cmp(a));
    departures.dedup();
    departures
}

/// The triples of a range, from single-departure queries.
fn reference(t: &Timetable, raptor: &mut Raptor, query: Query, to: i32) -> (Vec<Triple>, usize) {
    let departures = departures(t, query.source as usize, query.time, to);
    let mut triples: Vec<Triple> = Vec::new();
    let mut later = Vec::new();
    for &departure in std::iter::once(&(to + 1)).chain(&departures) {
        let single = Query {
            time: departure,
            ..query
        };
        for (arrival, trips) in raptor.run(single) {
            let beaten = later.iter().any(|&(a, k)| k <= trips && a <= arrival);
            if beaten {
                continue;
            }
            later.push((arrival, trips));
            if trips > 0 && departure <= to {
                triples.push(Triple {
                    departure,
                    arrival,
                    trips,
                });
            }
        }
    }
    (triples, departures.len())
}

#[derive(Default)]
struct Tally {
    queries: u64,
    departures: u64,
    triples: u64,
    legs: u64,
    differences: u64,
    invalid: u64,
}

impl Tally {
    fn add(&mut self, other: Tally) {
        self.queries += other.queries;
        self.departures += other.departures;
        self.triples += other.triples;
        self.legs += other.legs;
        self.differences += other.differences;
        self.invalid += other.invalid;
    }

    fn compare(&mut self, name: &str, query: Query, found: &[Triple], expected: &[Triple]) {
        self.queries += 1;
        self.triples += found.len() as u64;
        if found != expected {
            self.differences += 1;
            if self.differences <= 3 {
                let missing: Vec<_> = expected.iter().filter(|x| !found.contains(x)).collect();
                let extra: Vec<_> = found.iter().filter(|x| !expected.contains(x)).collect();
                eprintln!("{name} differs for {query:?}: missing {missing:?}, extra {extra:?}");
            }
        }
    }
}

/// Splits the work over threads that each build their own state, taking one item at a time.
fn over<S>(
    items: usize,
    threads: usize,
    state: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, usize, &mut Tally) + Sync,
) -> Tally {
    let next = AtomicUsize::new(0);
    let mut total = Tally::default();
    thread::scope(|scope| {
        let workers: Vec<_> = (0..threads.max(1))
            .map(|_| {
                scope.spawn(|| {
                    let mut state = state();
                    let mut tally = Tally::default();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= items {
                            return tally;
                        }
                        work(&mut state, i, &mut tally);
                    }
                })
            })
            .collect();
        for worker in workers {
            total.add(worker.join().unwrap());
        }
    });
    total
}

/// Checks the journeys of one router against the expected triples.
fn check_router(
    t: &Timetable,
    name: &str,
    router: &mut dyn RangeRouter,
    query: Query,
    to: i32,
    expected: &[Triple],
    tally: &mut Tally,
) {
    let mut legs: Vec<Vec<Leg>> = Vec::new();
    router.range(query, to, Some(&mut legs));
    tally.compare(name, query, router.triples(), expected);
    for (triple, legs) in router.triples().iter().zip(&legs) {
        tally.legs += legs.len() as u64;
        let single = Query {
            time: triple.departure,
            ..query
        };
        let problem = journey::validate(t, single, triple.arrival, triple.trips, legs)
            .err()
            .or_else(|| (!leaves_at(t, legs, triple.departure, to)).then(|| "departure".into()));
        if let Some(problem) = problem {
            tally.invalid += 1;
            if tally.invalid <= 3 {
                eprintln!("{name} journey for {query:?} is wrong: {problem}: {legs:?}");
            }
        }
    }
}

/// Whether the journey cannot leave the source any later than `departure`.
fn leaves_at(t: &Timetable, legs: &[Leg], departure: i32, to: i32) -> bool {
    let boards = |leg: &Leg| match *leg {
        Leg::Ride { trip, from, .. } => {
            let event = t.trip_events(trip as usize).start + from as usize;
            Some(t.event_departure[event])
        }
        Leg::Walk { .. } => None,
    };
    match *legs {
        [Leg::Walk {
            from, to: station, ..
        }, ref ride, ..] => {
            let walk = t.walk_between(from as usize, station as usize).unwrap();
            let ready = boards(ride).unwrap_or(INF) - t.change[station as usize];
            latest_leave(t, walk, departure, to, ready) == Some(departure)
        }
        [ref ride, ..] => boards(ride) == Some(departure),
        [] => false,
    }
}

fn report(what: &str, tally: &Tally) -> bool {
    println!(
        "{what}: queries={} departures={} triples={} legs={} differences={} invalid={}",
        tally.queries,
        tally.departures,
        tally.triples,
        tally.legs,
        tally.differences,
        tally.invalid
    );
    tally.differences == 0 && tally.invalid == 0
}

fn range_of(query: Query, day: bool) -> (Query, i32) {
    if day {
        (Query { time: 0, ..query }, 86_399)
    } else {
        (query, query.time + 7_200)
    }
}

fn main() {
    let Some(options) = options() else {
        eprintln!("{USAGE}");
        exit(2);
    };
    let feed = feed::read(&options.folder, options.date).expect("readable feed");
    let t = timetable::build(&feed);
    drop(feed);
    println!(
        "date day={} trips={} events={}",
        options.date.0,
        t.trip_count(),
        t.event_count()
    );
    let transfers = transfers::compute(&t, options.threads);
    let network = Network::new(&t);
    let graph = full_graph(&t, &transfers);
    let overlays: Vec<(u32, Overlays)> = options
        .levels
        .iter()
        .map(|&levels| {
            let partition = partition::compute(&t, levels, options.imbalance);
            let ranks = ranks::compute(&t, &transfers, &partition, options.threads);
            (levels, Overlays::new(&t, &transfers, &partition, &ranks))
        })
        .collect();
    let mut ok = true;
    for day in [false, true] {
        let count = if day { options.day } else { options.two_hours };
        let range = if day { "day" } else { "2h" };
        for (busy, set) in sets::NAMES.into_iter().enumerate() {
            let what = |rest: &str| format!("set={set} range={range} {rest}");
            if count > 0 {
                let queries = sets::generate(&t, busy == 1, count);
                let expected: Vec<std::sync::OnceLock<Vec<Triple>>> =
                    queries.iter().map(|_| Default::default()).collect();
                let tally = over(
                    count,
                    options.threads,
                    || Raptor::new(&t),
                    |raptor, i, tally| {
                        let (query, to) = range_of(queries[i], day);
                        let (triples, departures) = reference(&t, raptor, query, to);
                        tally.queries += 1;
                        tally.departures += departures as u64;
                        tally.triples += triples.len() as u64;
                        expected[i].set(triples).unwrap();
                    },
                );
                ok &= report(&what("reference"), &tally);
                let expected = |i: usize| expected[i].get().unwrap().as_slice();
                let tally = over(
                    count,
                    options.threads,
                    || RangeRaptor::new(&t),
                    |raptor, i, tally| {
                        let (query, to) = range_of(queries[i], day);
                        let triples = raptor.range(query, to);
                        tally.compare("rraptor", query, &triples, expected(i));
                    },
                );
                ok &= report(&what("reference=rraptor"), &tally);
                let tally = over(
                    count,
                    options.threads,
                    || TripBased::new(&network, &graph),
                    |tb, i, tally| {
                        let (query, to) = range_of(queries[i], day);
                        check_router(&t, "tb", tb, query, to, expected(i), tally);
                    },
                );
                ok &= report(&what("reference=tb"), &tally);
                for (levels, overlays) in &overlays {
                    let tally = over(
                        count,
                        options.threads,
                        || Trex::new(&network, overlays),
                        |trex, i, tally| {
                            let (query, to) = range_of(queries[i], day);
                            check_router(&t, "trex", trex, query, to, expected(i), tally);
                        },
                    );
                    ok &= report(&what(&format!("reference=trex levels={levels}")), &tally);
                }
            }
            if options.against_tb > 0 {
                let queries = sets::generate(&t, busy == 1, options.against_tb);
                for (levels, overlays) in &overlays {
                    let tally = over(
                        queries.len(),
                        options.threads,
                        || {
                            (
                                TripBased::new(&network, &graph),
                                Trex::new(&network, overlays),
                            )
                        },
                        |(tb, trex), i, tally| {
                            let (query, to) = range_of(queries[i], day);
                            tb.range(query, to, None);
                            check_router(&t, "trex", trex, query, to, tb.triples(), tally);
                        },
                    );
                    ok &= report(&what(&format!("tb=trex levels={levels}")), &tally);
                }
            }
        }
    }
    println!("{}", if ok { "VERIFIED" } else { "FAILED" });
    exit(i32::from(!ok));
}
