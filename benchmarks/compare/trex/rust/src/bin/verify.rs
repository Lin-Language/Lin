//! Proves the query results: an independent round-based RAPTOR, Trip-Based routing and T-REX
//! must give the same Pareto sets, and every journey must follow the timetable.
//!
//! `verify <folder> [--date YYYYMMDD]... [--levels K,K,..] [--imbalance F,F,..] [--queries N]
//! [--against-tb N]`; the last also compares T-REX with Trip-Based routing over N queries a set,
//! for feeds where RAPTOR is too slow for them all.

use std::path::PathBuf;
use std::process::exit;
use std::thread;

use trex::date::Date;
use trex::query::{full_graph, Graph, Network, Overlays, Router, Trex, TripBased};
use trex::raptor::Raptor;
use trex::sets::{self, Query};
use trex::timetable::Timetable;
use trex::{feed, journey, partition, ranks, timetable, transfers};

const USAGE: &str = "usage: verify <folder> [--date YYYYMMDD].. [--levels K,..] \
                     [--imbalance F,..] [--queries N] [--against-tb N] [--threads N]";

struct Options {
    folder: PathBuf,
    dates: Vec<Date>,
    levels: Vec<u32>,
    imbalances: Vec<i64>,
    queries: usize,
    against_tb: usize,
    threads: usize,
}

fn list<T: std::str::FromStr>(text: &str) -> Option<Vec<T>> {
    text.split(',').map(|v| v.parse().ok()).collect()
}

fn options() -> Option<Options> {
    let mut args = std::env::args().skip(1);
    let mut options = Options {
        folder: PathBuf::new(),
        dates: Vec::new(),
        levels: vec![5],
        imbalances: vec![25],
        queries: 10_000,
        against_tb: 0,
        threads: 16,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--date" => options.dates.push(Date::parse(&args.next()?)?),
            "--levels" => options.levels = list(&args.next()?)?,
            "--imbalance" => options.imbalances = list(&args.next()?)?,
            "--queries" => options.queries = args.next()?.parse().ok()?,
            "--against-tb" => options.against_tb = args.next()?.parse().ok()?,
            "--threads" => options.threads = args.next()?.parse().ok()?,
            _ => options.folder = PathBuf::from(arg),
        }
    }
    if options.dates.is_empty() {
        options.dates.push(Date::parse("20270112")?);
    }
    (!options.folder.as_os_str().is_empty()).then_some(options)
}

type Pairs = Vec<(i32, u32)>;

#[derive(Default)]
struct Tally {
    queries: u64,
    journeys: u64,
    legs: u64,
    differences: u64,
    invalid: u64,
}

impl Tally {
    fn add(&mut self, other: Tally) {
        self.queries += other.queries;
        self.journeys += other.journeys;
        self.legs += other.legs;
        self.differences += other.differences;
        self.invalid += other.invalid;
    }
}

/// Runs a router over the queries, comparing with the expected pairs and checking journeys.
fn compare(
    t: &Timetable,
    name: &str,
    router: &mut dyn Router,
    queries: &[Query],
    expected: &[Pairs],
) -> Tally {
    let mut tally = Tally::default();
    for (&query, expected) in queries.iter().zip(expected) {
        router.run(query);
        tally.queries += 1;
        let found = router.found().to_vec();
        let pairs: Pairs = found.iter().map(|f| (f.arrival, f.trips)).collect();
        if pairs != *expected {
            tally.differences += 1;
            if tally.differences <= 3 {
                eprintln!("{name} differs for {query:?}: {pairs:?}, expected {expected:?}");
            }
        }
        for f in found {
            let legs = router.journey(query, f);
            tally.journeys += 1;
            tally.legs += legs.len() as u64;
            if let Err(problem) = journey::validate(t, query, f.arrival, f.trips, &legs) {
                tally.invalid += 1;
                if tally.invalid <= 3 {
                    eprintln!("{name} journey for {query:?} is wrong: {problem}: {legs:?}");
                }
            }
        }
    }
    tally
}

/// `compare` on several threads.
fn compare_all<R: Router>(
    t: &Timetable,
    name: &str,
    router: impl Fn() -> R + Sync,
    queries: &[Query],
    expected: &[Pairs],
    threads: usize,
) -> Tally {
    let size = queries.len().div_ceil(threads.max(1)).max(1);
    let mut total = Tally::default();
    thread::scope(|scope| {
        let workers: Vec<_> = queries
            .chunks(size)
            .zip(expected.chunks(size))
            .map(|(queries, expected)| {
                let router = &router;
                scope.spawn(move || compare(t, name, &mut router(), queries, expected))
            })
            .collect();
        for worker in workers {
            total.add(worker.join().unwrap());
        }
    });
    total
}

fn tb_all(network: &Network, graph: &Graph, queries: &[Query], threads: usize) -> Vec<Pairs> {
    let size = queries.len().div_ceil(threads.max(1)).max(1);
    thread::scope(|scope| {
        let workers: Vec<_> = queries
            .chunks(size)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut tb = TripBased::new(network, graph);
                    let pairs = |&q: &Query| {
                        tb.run(q);
                        tb.found().iter().map(|f| (f.arrival, f.trips)).collect()
                    };
                    chunk.iter().map(pairs).collect::<Vec<Pairs>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect()
    })
}

fn raptor_all(t: &Timetable, queries: &[Query], threads: usize) -> Vec<Pairs> {
    let size = queries.len().div_ceil(threads.max(1)).max(1);
    thread::scope(|scope| {
        let workers: Vec<_> = queries
            .chunks(size)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut raptor = Raptor::new(t);
                    chunk.iter().map(|&q| raptor.run(q)).collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect()
    })
}

/// The assumptions the algorithms make about the timetable.
fn check_timetable(t: &Timetable) {
    let mut backwards = 0;
    for trip in 0..t.trip_count() {
        let events = t.trip_events(trip);
        for e in events.start..events.end - 1 {
            if t.event_departure[e] > t.event_arrival[e + 1]
                || t.event_arrival[e] > t.event_arrival[e + 1]
                || t.event_departure[e] > t.event_departure[e + 1]
            {
                backwards += 1;
            }
        }
    }
    println!("timetable: {backwards} hops that go back in time");
}

fn report(what: &str, tally: &Tally) -> bool {
    println!(
        "{what}: queries={} journeys={} legs={} differences={} invalid={}",
        tally.queries, tally.journeys, tally.legs, tally.differences, tally.invalid
    );
    tally.differences == 0 && tally.invalid == 0
}

fn main() {
    let Some(options) = options() else {
        eprintln!("{USAGE}");
        exit(2);
    };
    let mut ok = true;
    for &date in &options.dates {
        let feed = feed::read(&options.folder, date).expect("readable feed");
        let t = timetable::build(&feed);
        drop(feed);
        println!(
            "date day={} trips={} events={}",
            date.0,
            t.trip_count(),
            t.event_count()
        );
        check_timetable(&t);
        let transfers = transfers::compute(&t, options.threads);
        let network = Network::new(&t);
        let graph = full_graph(&t, &transfers);
        let sets: Vec<(&str, Vec<Query>, Vec<Pairs>)> = sets::NAMES
            .into_iter()
            .enumerate()
            .map(|(busy, name)| {
                let queries = sets::generate(&t, busy == 1, options.queries);
                let expected = raptor_all(&t, &queries, options.threads);
                (name, queries, expected)
            })
            .collect();
        for (set, queries, expected) in &sets {
            let tb = || TripBased::new(&network, &graph);
            let tally = compare_all(&t, "tb", tb, queries, expected, options.threads);
            ok &= report(&format!("set={set} raptor=tb"), &tally);
        }
        for &imbalance in &options.imbalances {
            for &levels in &options.levels {
                let partition = partition::compute(&t, levels, imbalance);
                let ranks = ranks::compute(&t, &transfers, &partition, options.threads);
                let overlays = Overlays::new(&t, &transfers, &partition, &ranks);
                for (set, queries, expected) in &sets {
                    let trex = || Trex::new(&network, &overlays);
                    let tally = compare_all(&t, "trex", trex, queries, expected, options.threads);
                    let what =
                        format!("set={set} raptor=trex levels={levels} imbalance={imbalance}");
                    ok &= report(&what, &tally);
                }
                for (busy, set) in sets::NAMES.into_iter().enumerate() {
                    if options.against_tb == 0 {
                        break;
                    }
                    let queries = sets::generate(&t, busy == 1, options.against_tb);
                    let expected = tb_all(&network, &graph, &queries, options.threads);
                    let trex = || Trex::new(&network, &overlays);
                    let tally = compare_all(&t, "trex", trex, &queries, &expected, options.threads);
                    let what = format!("set={set} tb=trex levels={levels} imbalance={imbalance}");
                    ok &= report(&what, &tally);
                }
            }
        }
    }
    println!("{}", if ok { "VERIFIED" } else { "FAILED" });
    exit(i32::from(!ok));
}
