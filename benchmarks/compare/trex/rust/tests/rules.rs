//! Small hand-made timetables for the rules that are easy to get wrong. Every query is answered
//! by RAPTOR, Trip-Based routing and T-REX, which must agree.

use trex::date::Date;
use trex::feed::{Call, Feed, FeedTrip, Stop, TransferRow};
use trex::query::{full_graph, Network, Overlays, RangeRouter, Router, Trex, TripBased};
use trex::raptor::Raptor;
use trex::rraptor::RangeRaptor;
use trex::sets::Query;
use trex::timetable::{build, Timetable};
use trex::{journey, partition, ranks, transfers};

/// Runs on every day from `D - 1` to `D + 2`, on `D - 1` only, or on the other days.
const DAILY: u8 = 0b1111;
const ON_THE_DAY: u8 = 0b0010;
const YESTERDAY: u8 = 0b0001;
const TODAY_AND_LATER: u8 = 0b1110;

struct Builder {
    feed: Feed,
}

impl Builder {
    /// Stations named `A`, `B`, ... in a row from west to east.
    fn new(stations: usize) -> Builder {
        let stops = (0..stations)
            .map(|i| Stop {
                id: char::from(b'A' + i as u8).to_string(),
                lon: i as f64 * 0.1,
                lat: (i % 3) as f64 * 0.01,
                ..Stop::default()
            })
            .collect();
        let date = Date::from_ymd(2027, 1, 12);
        Builder {
            feed: Feed {
                date,
                stops,
                trips: Vec::new(),
                transfers: Vec::new(),
            },
        }
    }

    /// A trip calling at (station, arrival, departure), with times in minutes.
    fn trip(&mut self, days: u8, calls: &[(char, i32, i32)]) -> u32 {
        let calls = calls
            .iter()
            .enumerate()
            .map(|(sequence, &(station, arrival, departure))| Call {
                stop: u32::from(station) - u32::from('A'),
                sequence: sequence as u32,
                arrival: arrival * 60,
                departure: departure * 60,
                pickup: true,
                set_down: true,
            })
            .collect();
        self.feed.trips.push(FeedTrip { days, calls });
        self.feed.trips.len() as u32 - 1
    }

    fn row(&mut self, from: char, to: char, kind: u8, seconds: i32) -> &mut TransferRow {
        let stop = |c: char| Some(u32::from(c) - u32::from('A'));
        self.feed.transfers.push(TransferRow {
            from_stop: stop(from),
            to_stop: stop(to),
            kind,
            min_time: seconds,
            ..TransferRow::default()
        });
        self.feed.transfers.last_mut().unwrap()
    }

    fn change(&mut self, station: char, minutes: i32) {
        self.row(station, station, 2, minutes * 60);
    }

    fn walk(&mut self, from: char, to: char, minutes: i32) -> &mut TransferRow {
        self.row(from, to, 2, minutes * 60)
    }

    fn coupling(&mut self, station: char, from_trip: u32, to_trip: u32) {
        let row = self.row(station, station, 4, 0);
        row.from_trip = Some(from_trip);
        row.to_trip = Some(to_trip);
    }
}

fn station(t: &Timetable, name: char) -> u32 {
    t.stations
        .iter()
        .position(|s| s.id == name.to_string())
        .unwrap() as u32
}

/// The (arrival in minutes, trips) pairs, the same from all three algorithms.
fn pairs(t: &Timetable, source: char, target: char, time: i32) -> Vec<(i32, u32)> {
    let query = Query {
        source: station(t, source),
        target: station(t, target),
        time: time * 60,
    };
    let expected = Raptor::new(t).run(query);
    let transfers = transfers::compute(t, 2);
    let network = Network::new(t);
    let graph = full_graph(t, &transfers);
    let check = |router: &mut dyn Router, name: &str| {
        router.run(query);
        let found = router.found().to_vec();
        let pairs: Vec<_> = found.iter().map(|f| (f.arrival, f.trips)).collect();
        assert_eq!(pairs, expected, "{name}");
        for f in found {
            let legs = router.journey(query, f);
            journey::validate(t, query, f.arrival, f.trips, &legs)
                .unwrap_or_else(|e| panic!("{name}: {e}: {legs:?}"));
        }
    };
    check(&mut TripBased::new(&network, &graph), "tb");
    for levels in 0..4 {
        let partition = partition::compute(t, levels, 25);
        let ranks = ranks::compute(t, &transfers, &partition, 2);
        let overlays = Overlays::new(t, &transfers, &partition, &ranks);
        check(&mut Trex::new(&network, &overlays), "trex");
    }
    expected
        .into_iter()
        .map(|(arrival, trips)| (arrival / 60, trips))
        .collect()
}

#[test]
fn a_change_takes_the_stations_change_time() {
    let mut b = Builder::new(3);
    b.trip(ON_THE_DAY, &[('A', 600, 600), ('B', 610, 610)]);
    b.trip(ON_THE_DAY, &[('B', 614, 614), ('C', 620, 620)]);
    b.trip(ON_THE_DAY, &[('B', 615, 615), ('C', 625, 625)]);
    b.change('B', 5);
    let t = build(&b.feed);
    assert_eq!(pairs(&t, 'A', 'C', 600), [(625, 2)]);
    // Starting at B needs no change time.
    assert_eq!(pairs(&t, 'B', 'C', 614), [(620, 1)]);
}

#[test]
fn changing_back_along_the_way_is_not_needed() {
    let mut b = Builder::new(4);
    b.trip(
        ON_THE_DAY,
        &[('A', 600, 600), ('B', 610, 611), ('C', 620, 620)],
    );
    b.trip(
        ON_THE_DAY,
        &[('C', 625, 625), ('B', 634, 635), ('D', 650, 650)],
    );
    b.change('B', 2);
    let t = build(&b.feed);
    let transfers = transfers::compute(&t, 1);
    // The first trip's events are A, B and C: only the change at B is a candidate.
    assert_eq!(transfers.generated, 1);
    assert!(transfers.from(2).is_empty(), "the change at C is a U-turn");
    assert_eq!(pairs(&t, 'A', 'D', 600), [(650, 2)]);
}

#[test]
fn a_u_turn_is_kept_when_the_earlier_change_is_too_tight() {
    let mut b = Builder::new(4);
    b.trip(
        ON_THE_DAY,
        &[('A', 600, 600), ('B', 610, 611), ('C', 620, 620)],
    );
    b.trip(
        ON_THE_DAY,
        &[('C', 625, 625), ('B', 634, 635), ('D', 650, 650)],
    );
    b.change('B', 30);
    let t = build(&b.feed);
    assert_eq!(pairs(&t, 'A', 'D', 600), [(650, 2)]);
}

#[test]
fn riding_out_and_back_allows_a_second_walk() {
    let mut b = Builder::new(4);
    b.trip(ON_THE_DAY, &[('B', 610, 610), ('C', 620, 620)]);
    b.trip(ON_THE_DAY, &[('C', 630, 630), ('B', 640, 640)]);
    b.trip(ON_THE_DAY, &[('D', 500, 500), ('A', 505, 505)]);
    b.walk('A', 'B', 5);
    b.walk('B', 'D', 5);
    let t = build(&b.feed);
    // Walking from A arrives at B at 605; only a train to B allows the walk on to D.
    assert_eq!(pairs(&t, 'A', 'D', 600), [(645, 2)]);
}

#[test]
fn an_overtaking_train_is_on_its_own_line() {
    let mut b = Builder::new(3);
    b.trip(
        ON_THE_DAY,
        &[('A', 600, 600), ('B', 640, 641), ('C', 700, 700)],
    );
    b.trip(
        ON_THE_DAY,
        &[('A', 610, 610), ('B', 630, 631), ('C', 650, 650)],
    );
    let t = build(&b.feed);
    assert_eq!(t.line_count(), 2);
    assert_eq!(pairs(&t, 'A', 'C', 600), [(650, 1)]);
}

#[test]
fn a_coupled_train_carries_on_over_midnight() {
    let mut b = Builder::new(3);
    let first = b.trip(DAILY, &[('A', 1380, 1380), ('B', 1450, 1450)]);
    let second = b.trip(DAILY, &[('B', 15, 15), ('C', 40, 40)]);
    b.coupling('B', first, second);
    let t = build(&b.feed);
    // Staying on is one trip; the second trip of the next day follows 00:10 at B.
    assert_eq!(pairs(&t, 'A', 'C', 1380), [(1480, 1)]);
}

#[test]
fn a_coupling_needs_the_second_trip_on_the_following_day() {
    let mut b = Builder::new(3);
    let first = b.trip(YESTERDAY, &[('A', 1380, 1380), ('B', 1450, 1450)]);
    let second = b.trip(TODAY_AND_LATER, &[('B', 15, 15), ('C', 40, 40)]);
    b.coupling('B', first, second);
    let t = build(&b.feed);
    let through = (0..t.trip_count())
        .filter(|&trip| t.trip_events(trip).len() == 3)
        .map(|trip| t.event_departure[t.trip_first[trip] as usize])
        .collect::<Vec<_>>();
    assert_eq!(through, [(1380 - 1440) * 60]);
}

#[test]
fn a_walk_waits_until_it_opens() {
    let mut b = Builder::new(4);
    b.trip(ON_THE_DAY, &[('A', 300, 300), ('B', 310, 310)]);
    b.trip(ON_THE_DAY, &[('C', 372, 372), ('D', 400, 400)]);
    b.trip(ON_THE_DAY, &[('C', 380, 380), ('D', 410, 410)]);
    let row = b.walk('B', 'C', 5);
    row.start_time = Some(370 * 60);
    row.end_time = Some(1000 * 60);
    let t = build(&b.feed);
    assert_eq!(pairs(&t, 'A', 'D', 300), [(410, 2)]);
    assert_eq!(pairs(&t, 'B', 'C', 100), [(375, 0)]);
    // Closed after 1000 minutes until the next morning.
    assert_eq!(pairs(&t, 'B', 'C', 1001), [(1440 + 375, 0)]);
}

#[test]
fn walks_are_not_chained() {
    let mut b = Builder::new(3);
    b.trip(ON_THE_DAY, &[('A', 300, 300), ('B', 310, 310)]);
    b.trip(ON_THE_DAY, &[('C', 200, 200), ('A', 210, 210)]);
    b.walk('A', 'B', 5);
    b.walk('B', 'C', 5);
    let t = build(&b.feed);
    assert_eq!(pairs(&t, 'A', 'C', 290), [(315, 1)]);
}

#[test]
fn a_set_down_only_call_cannot_be_boarded() {
    let mut b = Builder::new(3);
    b.trip(
        ON_THE_DAY,
        &[('A', 600, 600), ('B', 610, 611), ('C', 620, 620)],
    );
    b.trip(
        ON_THE_DAY,
        &[('A', 630, 630), ('B', 640, 641), ('C', 650, 650)],
    );
    b.feed.trips[0].calls[1].pickup = false;
    let t = build(&b.feed);
    assert_eq!(pairs(&t, 'B', 'C', 600), [(650, 1)]);
    assert_eq!(pairs(&t, 'A', 'B', 600), [(610, 1)]);
}

#[test]
fn a_journey_of_several_trains_is_found_across_cells() {
    let mut b = Builder::new(12);
    let names: Vec<char> = (0..12).map(|i| char::from(b'A' + i)).collect();
    for hour in 0..6 {
        for i in 0..11 {
            let depart = 360 + hour * 60 + i as i32 * 12;
            b.trip(
                ON_THE_DAY,
                &[
                    (names[i], depart, depart),
                    (names[i + 1], depart + 8, depart + 8),
                ],
            );
        }
        let depart = 360 + hour * 60;
        b.trip(
            ON_THE_DAY,
            &[
                ('A', depart, depart),
                ('F', depart + 45, depart + 46),
                ('L', depart + 120, depart + 120),
            ],
        );
    }
    let t = build(&b.feed);
    for &source in &names {
        for &target in &names {
            if source != target {
                pairs(&t, source, target, 365);
            }
        }
    }
}

/// The (departure, arrival, trips) of a range, in minutes, the same from all three algorithms.
fn triples(t: &Timetable, source: char, target: char, from: i32, to: i32) -> Vec<(i32, i32, u32)> {
    let query = Query {
        source: station(t, source),
        target: station(t, target),
        time: from * 60,
    };
    let to = to * 60;
    let expected = RangeRaptor::new(t).range(query, to);
    let transfers = transfers::compute(t, 2);
    let network = Network::new(t);
    let graph = full_graph(t, &transfers);
    let check = |router: &mut dyn RangeRouter, name: &str| {
        let mut legs = Vec::new();
        router.range(query, to, Some(&mut legs));
        assert_eq!(router.triples(), expected, "{name}");
        for (x, legs) in router.triples().iter().zip(&legs) {
            let single = Query {
                time: x.departure,
                ..query
            };
            journey::validate(t, single, x.arrival, x.trips, legs)
                .unwrap_or_else(|e| panic!("{name}: {e}: {legs:?}"));
        }
    };
    check(&mut TripBased::new(&network, &graph), "tb");
    for levels in 0..4 {
        let partition = partition::compute(t, levels, 25);
        let ranks = ranks::compute(t, &transfers, &partition, 2);
        let overlays = Overlays::new(t, &transfers, &partition, &ranks);
        check(&mut Trex::new(&network, &overlays), "trex");
    }
    expected
        .iter()
        .map(|x| (x.departure / 60, x.arrival / 60, x.trips))
        .collect()
}

#[test]
fn a_train_leaving_after_the_range_beats_one_in_it() {
    let mut b = Builder::new(4);
    b.trip(ON_THE_DAY, &[('B', 600, 600), ('C', 610, 610)]);
    b.trip(
        ON_THE_DAY,
        &[('C', 615, 615), ('B', 625, 630), ('D', 640, 640)],
    );
    let t = build(&b.feed);
    assert_eq!(triples(&t, 'B', 'D', 600, 600), []);
    assert_eq!(triples(&t, 'B', 'D', 600, 630), [(630, 640, 1)]);
}

#[test]
fn a_later_journey_with_more_trips_does_not_hide_an_earlier_one_with_fewer() {
    let mut b = Builder::new(3);
    b.trip(ON_THE_DAY, &[('A', 600, 600), ('C', 700, 700)]);
    b.trip(ON_THE_DAY, &[('A', 610, 610), ('B', 620, 620)]);
    b.trip(ON_THE_DAY, &[('B', 630, 630), ('C', 650, 650)]);
    let t = build(&b.feed);
    assert_eq!(
        triples(&t, 'A', 'C', 600, 660),
        [(610, 650, 2), (600, 700, 1)]
    );
}

#[test]
fn a_journey_that_walks_first_leaves_as_late_as_it_can() {
    let mut b = Builder::new(3);
    b.trip(ON_THE_DAY, &[('B', 700, 700), ('C', 710, 710)]);
    b.trip(ON_THE_DAY, &[('C', 900, 900), ('A', 910, 910)]);
    b.walk('A', 'B', 10).end_time = Some(650 * 60);
    b.change('B', 5);
    let t = build(&b.feed);
    assert_eq!(triples(&t, 'A', 'C', 600, 700), [(650, 710, 1)]);
    assert_eq!(triples(&t, 'A', 'C', 660, 700), []);
}

#[test]
fn a_trip_of_more_than_254_calls_is_reached_at_its_far_end() {
    let mut b = Builder::new(3);
    let calls: Vec<_> = (0..300)
        .map(|i| (['A', 'B'][i % 2], 600 + i as i32, 600 + i as i32))
        .chain([('C', 900, 900)])
        .collect();
    b.trip(ON_THE_DAY, &calls);
    let t = build(&b.feed);
    assert_eq!(triples(&t, 'A', 'C', 890, 900), [(898, 900, 1)]);
}

#[test]
fn a_router_answers_alike_after_a_range_query_of_many_trips() {
    let mut b = Builder::new(20);
    let name = |i: u8| char::from(b'A' + i);
    for start in [600, 800] {
        for i in 0..19 {
            let time = start + 10 * i32::from(i);
            b.trip(
                ON_THE_DAY,
                &[(name(i), time, time), (name(i + 1), time + 5, time + 5)],
            );
        }
    }
    let t = build(&b.feed);
    assert_eq!(
        triples(&t, 'A', 'T', 600, 900),
        [(800, 985, 19), (600, 785, 19)]
    );

    let transfers = transfers::compute(&t, 2);
    let network = Network::new(&t);
    let graph = full_graph(&t, &transfers);
    let partition = partition::compute(&t, 2, 25);
    let ranks = ranks::compute(&t, &transfers, &partition, 2);
    let overlays = Overlays::new(&t, &transfers, &partition, &ranks);
    let routers: [&mut dyn RangeRouter; 2] = [
        &mut TripBased::new(&network, &graph),
        &mut Trex::new(&network, &overlays),
    ];
    for router in routers {
        for target in ['T', 'C', 'T'] {
            let query = Query {
                source: station(&t, 'A'),
                target: station(&t, target),
                time: 600 * 60,
            };
            router.range(query, 900 * 60, None);
            let expected = RangeRaptor::new(&t).range(query, 900 * 60);
            assert_eq!(router.triples(), expected, "{target}");
        }
    }
}
