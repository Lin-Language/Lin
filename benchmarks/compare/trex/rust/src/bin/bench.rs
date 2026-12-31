use std::path::PathBuf;
use std::process::exit;
use std::thread::available_parallelism;
use std::time::Instant;

use trex::check::Check;
use trex::date::Date;
use trex::query::{Network, Overlays, RangeRouter, Router, Trex, TripBased};
use trex::raptor::Raptor;
use trex::rraptor::RangeRaptor;
use trex::sets::{self, Query};
use trex::timetable::Timetable;
use trex::{feed, partition, ranks, timetable, transfers};

const USAGE: &str = "usage: bench <folder> [--date YYYYMMDD] [--levels K] [--imbalance F] \
                     [--threads N] [--runs R] [--queries N] [--counters] [--raptor] \
                     [--ranges off|2h|day|all]";

/// The queries of each set that are run as range queries.
const RANGE_QUERIES: usize = 1_000;

struct Options {
    folder: PathBuf,
    date: Date,
    levels: u32,
    imbalance: i64,
    threads: usize,
    runs: usize,
    queries: usize,
    counters: bool,
    raptor: bool,
    two_hours: bool,
    day: bool,
}

fn options() -> Option<Options> {
    let mut args = std::env::args().skip(1);
    let mut options = Options {
        folder: PathBuf::new(),
        date: Date::parse("20270112")?,
        levels: 5,
        imbalance: 25,
        threads: available_parallelism().map_or(1, |n| n.get()).min(16),
        runs: 3,
        queries: 10_000,
        counters: false,
        raptor: false,
        two_hours: true,
        day: true,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--date" => options.date = Date::parse(&args.next()?)?,
            "--levels" => options.levels = args.next()?.parse().ok().filter(|&k| k <= 16)?,
            "--imbalance" => options.imbalance = args.next()?.parse().ok()?,
            "--threads" => options.threads = args.next()?.parse().ok()?,
            "--runs" => options.runs = args.next()?.parse().ok()?,
            "--queries" => options.queries = args.next()?.parse().ok()?,
            "--counters" => options.counters = true,
            "--raptor" => options.raptor = true,
            "--ranges" => {
                (options.two_hours, options.day) = match args.next()?.as_str() {
                    "off" => (false, false),
                    "2h" => (true, false),
                    "day" => (false, true),
                    "all" => (true, true),
                    _ => return None,
                }
            }
            _ => options.folder = PathBuf::from(arg),
        }
    }
    (!options.folder.as_os_str().is_empty()).then_some(options)
}

fn millis(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

fn measure(router: &mut dyn Router, queries: &[Query], options: &Options, set: &str, name: &str) {
    let mut check = Check::default();
    let mut journeys = 0;
    for &query in queries {
        router.run(query);
        journeys += router.found().len();
        router.check(&mut check);
    }
    let counters = router.counters();
    let mut best = f64::MAX;
    for _ in 0..options.runs.max(1) {
        let start = Instant::now();
        for &query in queries {
            router.run(query);
            std::hint::black_box(router.found());
        }
        best = best.min(millis(start));
    }
    let count = queries.len().max(1) as f64;
    let extra = if options.counters {
        format!(
            " relaxed={:.1} segments={:.1}",
            counters.relaxed as f64 / count,
            counters.segments as f64 / count
        )
    } else {
        String::new()
    };
    println!(
        "QUERY set={set} algorithm={name} us={:.2} journeys={journeys} check={}{extra}",
        best * 1000.0 / count,
        check.value()
    );
}

/// The baseline without preprocessing.
fn measure_raptor(t: &Timetable, queries: &[Query], options: &Options, set: &str) {
    let mut raptor = Raptor::new(t);
    let mut check = Check::default();
    let mut journeys = 0;
    for &query in queries {
        let pairs = raptor.run(query);
        journeys += pairs.len();
        for (arrival, trips) in pairs {
            check.add(arrival.into());
            check.add(trips.into());
        }
        check.add(-1);
    }
    let mut best = f64::MAX;
    for _ in 0..options.runs.max(1) {
        let start = Instant::now();
        for &query in queries {
            std::hint::black_box(raptor.run(query));
        }
        best = best.min(millis(start));
    }
    println!(
        "QUERY set={set} algorithm=raptor us={:.2} journeys={journeys} check={}",
        best * 1000.0 / queries.len().max(1) as f64,
        check.value()
    );
}

/// The range of a query with the given length: from its time for two hours, or the whole day.
fn ranged(query: Query, day: bool) -> (Query, i32) {
    if day {
        (Query { time: 0, ..query }, 86_399)
    } else {
        (query, query.time + 7_200)
    }
}

fn print_range(
    options: &Options,
    queries: &[Query],
    set: &str,
    day: bool,
    name: &str,
    mut run: impl FnMut(Query, i32, Option<&mut Check>) -> usize,
) {
    let range = if day { "day" } else { "2h" };
    let mut check = Check::default();
    let mut journeys = 0;
    let start = Instant::now();
    for &query in queries {
        let (query, to) = ranged(query, day);
        journeys += run(query, to, Some(&mut check));
    }
    // With `--runs 0` the checked pass is the one timed.
    let mut best = millis(start);
    for i in 0..options.runs {
        let start = Instant::now();
        for &query in queries {
            let (query, to) = ranged(query, day);
            std::hint::black_box(run(query, to, None));
        }
        best = if i == 0 {
            millis(start)
        } else {
            best.min(millis(start))
        };
    }
    println!(
        "RANGE set={set} range={range} algorithm={name} us={:.2} journeys={journeys} check={}",
        best * 1000.0 / queries.len().max(1) as f64,
        check.value()
    );
}

fn measure_range(
    router: &mut dyn RangeRouter,
    options: &Options,
    queries: &[Query],
    set: &str,
    day: bool,
    name: &str,
) {
    print_range(options, queries, set, day, name, |query, to, check| {
        router.range(query, to, None);
        if let Some(check) = check {
            router.check_range(check);
        }
        router.triples().len()
    });
}

fn measure_range_raptor(t: &Timetable, options: &Options, queries: &[Query], set: &str, day: bool) {
    let mut raptor = RangeRaptor::new(t);
    print_range(options, queries, set, day, "raptor", |query, to, check| {
        let triples = raptor.range(query, to);
        if let Some(check) = check {
            for triple in &triples {
                check.add(triple.departure.into());
                check.add(triple.arrival.into());
                check.add(triple.trips.into());
            }
            check.add(-1);
        }
        triples.len()
    });
}

fn peak_megabytes() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find(|l| l.starts_with("VmHWM:"));
    let kilobytes = line.and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok());
    kilobytes.unwrap_or(0) / 1024
}

fn main() {
    let Some(options) = options() else {
        eprintln!("{USAGE}");
        exit(2);
    };

    let start = Instant::now();
    let feed = feed::read(&options.folder, options.date).unwrap_or_else(|e| {
        eprintln!("{}: {e}", options.folder.display());
        exit(1);
    });
    let t = timetable::build(&feed);
    println!(
        "LOAD ms={:.2} stations={} trips={} lines={} events={} walks={} check={}",
        millis(start),
        t.station_count(),
        t.trip_count(),
        t.line_count(),
        t.event_count(),
        t.walks.len(),
        t.check()
    );
    drop(feed);

    let start = Instant::now();
    let transfers = transfers::compute(&t, options.threads);
    println!(
        "TRANSFERS ms={:.2} threads={} generated={} kept={} check={}",
        millis(start),
        options.threads,
        transfers.generated,
        transfers.len(),
        transfers.check()
    );

    let start = Instant::now();
    let partition = partition::compute(&t, options.levels, options.imbalance);
    println!(
        "PARTITION ms={:.2} levels={} cells={} cut={} check={}",
        millis(start),
        options.levels,
        partition.cell_count(),
        partition.cut,
        partition.check()
    );

    let start = Instant::now();
    let ranks = ranks::compute(&t, &transfers, &partition, options.threads);
    let ranks_ms = millis(start);
    let histogram: Vec<String> = ranks
        .histogram(options.levels)
        .iter()
        .map(u64::to_string)
        .collect();
    println!(
        "RANKS ms={ranks_ms:.2} threads={} searches={} ranks={} check={}",
        options.threads,
        ranks.searches,
        histogram.join(","),
        ranks.check()
    );

    let start = Instant::now();
    let network = Network::new(&t);
    let overlays = Overlays::new(&t, &transfers, &partition, &ranks);
    println!(
        "OVERLAYS ms={:.2} bytes={}",
        millis(start),
        overlays.bytes()
    );
    drop(transfers);
    drop(ranks);

    if options.queries > 0 {
        for (busy, set) in sets::NAMES.into_iter().enumerate() {
            let queries = sets::generate(&t, busy == 1, options.queries);
            let mut tb = TripBased::new(&network, overlays.full());
            measure(&mut tb, &queries, &options, set, "tb");
            let mut trex = Trex::new(&network, &overlays);
            measure(&mut trex, &queries, &options, set, "trex");
            if options.raptor {
                measure_raptor(&t, &queries, &options, set);
            }
        }
    }
    for (busy, set) in sets::NAMES.into_iter().enumerate() {
        let queries = sets::generate(&t, busy == 1, options.queries.min(RANGE_QUERIES));
        for day in [false, true] {
            let wanted = if day { options.day } else { options.two_hours };
            if !wanted || queries.is_empty() {
                continue;
            }
            let mut tb = TripBased::new(&network, overlays.full());
            measure_range(&mut tb, &options, &queries, set, day, "tb");
            let mut trex = Trex::new(&network, &overlays);
            measure_range(&mut trex, &options, &queries, set, day, "trex");
            if options.raptor {
                measure_range_raptor(&t, &options, &queries, set, day);
            }
        }
    }
    println!("MEMORY peak_mb={}", peak_megabytes());
}
