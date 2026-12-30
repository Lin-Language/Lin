//! Checks a journey leg by leg against the timetable.

use crate::query::Leg;
use crate::sets::Query;
use crate::timetable::{Timetable, PICK_UP, SET_DOWN};
use crate::INF;

/// Where a passenger is after a leg, and what they may do next.
struct Passenger {
    station: u32,
    time: i32,
    after_ride: bool,
    after_walk: bool,
}

pub fn validate(
    t: &Timetable,
    query: Query,
    arrival: i32,
    trips: u32,
    legs: &[Leg],
) -> Result<(), String> {
    let mut passenger = Passenger {
        station: query.source,
        time: query.time,
        after_ride: false,
        after_walk: false,
    };
    let mut rides = 0;
    for &leg in legs {
        match leg {
            Leg::Walk {
                from,
                to,
                departure,
                arrival,
            } => {
                if passenger.after_walk {
                    return Err("two walks in a row".into());
                }
                if from != passenger.station {
                    return Err(format!("walk starts at {from}, not {}", passenger.station));
                }
                if departure != passenger.time {
                    return Err(format!(
                        "walk leaves at {departure}, not {}",
                        passenger.time
                    ));
                }
                let walk = t
                    .walk_between(from as usize, to as usize)
                    .ok_or("no such walk")?;
                if arrival == INF || arrival != t.walk_arrival(walk, departure) {
                    return Err(format!("walk cannot arrive at {arrival}"));
                }
                passenger.station = to;
                passenger.time = arrival;
                passenger.after_walk = true;
            }
            Leg::Ride { trip, from, to } => {
                let events = t.trip_events(trip as usize);
                let (board, alight) = (events.start + from as usize, events.start + to as usize);
                if from >= to || alight >= events.end {
                    return Err("ride does not move forwards".into());
                }
                if t.event_flags[board] & PICK_UP == 0 || t.event_flags[alight] & SET_DOWN == 0 {
                    return Err("ride boards or leaves where the train does not allow it".into());
                }
                if t.event_station[board] != passenger.station {
                    return Err("ride boards at another station".into());
                }
                // Boarding at the source itself needs no change time.
                let mut ready = passenger.time;
                if passenger.after_ride || passenger.after_walk {
                    ready += t.change[passenger.station as usize];
                }
                if t.event_departure[board] < ready {
                    return Err(format!(
                        "ride leaves before the passenger is ready at {ready}"
                    ));
                }
                passenger.station = t.event_station[alight];
                passenger.time = t.event_arrival[alight];
                passenger.after_ride = true;
                passenger.after_walk = false;
                rides += 1;
            }
        }
    }
    if passenger.station != query.target {
        return Err("journey ends elsewhere".into());
    }
    if passenger.time != arrival || rides != trips {
        return Err(format!(
            "journey arrives at {} with {rides} trips",
            passenger.time
        ));
    }
    Ok(())
}
