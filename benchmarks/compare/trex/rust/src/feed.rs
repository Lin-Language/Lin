//! Reads the GTFS files into memory, keeping only the calls of trips that run near the service date.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

use crate::date::Date;

pub const DAY: i32 = 86_400;

/// Bit `o + 1` of a service mask says the service runs on `D + o`, for `o` in -1..=2.
pub type DayMask = u8;

#[derive(Default, Clone)]
pub struct Stop {
    pub id: String,
    pub code: String,
    pub parent: Option<u32>,
    pub lon: f64,
    pub lat: f64,
}

#[derive(Clone, Copy)]
pub struct Call {
    pub stop: u32,
    pub sequence: u32,
    pub arrival: i32,
    pub departure: i32,
    pub pickup: bool,
    pub set_down: bool,
}

#[derive(Default)]
pub struct FeedTrip {
    pub days: DayMask,
    /// Ordered by `stop_sequence`.
    pub calls: Vec<Call>,
}

#[derive(Default, Clone)]
pub struct TransferRow {
    pub from_stop: Option<u32>,
    pub to_stop: Option<u32>,
    pub from_trip: Option<u32>,
    pub to_trip: Option<u32>,
    pub kind: u8,
    pub min_time: i32,
    pub start_time: Option<i32>,
    pub end_time: Option<i32>,
    pub start_date: Option<Date>,
    pub end_date: Option<Date>,
    /// Monday first; `None` is an empty column.
    pub days: [Option<bool>; 7],
}

pub struct Feed {
    pub date: Date,
    pub stops: Vec<Stop>,
    pub trips: Vec<FeedTrip>,
    pub transfers: Vec<TransferRow>,
}

struct Table {
    data: Vec<u8>,
    header: Vec<String>,
    body: usize,
}

impl Table {
    fn open(folder: &Path, name: &str) -> io::Result<Table> {
        let data = fs::read(folder.join(name))?;
        let start = if data.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        };
        let mut pos = start;
        let mut fields = Vec::new();
        record(&data, &mut pos, &mut fields);
        let header = fields.iter().map(|f| text(f).trim().to_string()).collect();
        Ok(Table {
            data,
            header,
            body: pos,
        })
    }

    /// The index of a column; a missing column reads as empty.
    fn column(&self, name: &str) -> usize {
        self.header
            .iter()
            .position(|h| h == name)
            .unwrap_or(usize::MAX)
    }

    fn for_each(&self, mut row: impl FnMut(&Row)) {
        let mut pos = self.body;
        let mut fields = Vec::with_capacity(self.header.len());
        while pos < self.data.len() {
            record(&self.data, &mut pos, &mut fields);
            if fields.len() > 1 || !fields[0].is_empty() {
                row(&Row(&fields));
            }
        }
    }
}

struct Row<'a, 'b>(&'b [&'a [u8]]);

impl<'a> Row<'a, '_> {
    fn get(&self, column: usize) -> &'a [u8] {
        self.0.get(column).copied().unwrap_or(b"")
    }
}

/// Splits the record at `pos` into fields, without the surrounding quotes of quoted ones.
fn record<'a>(data: &'a [u8], pos: &mut usize, fields: &mut Vec<&'a [u8]>) {
    fields.clear();
    let mut i = *pos;
    loop {
        let (from, to);
        if data.get(i) == Some(&b'"') {
            from = i + 1;
            i += 1;
            while i < data.len() {
                if data[i] == b'"' {
                    if data.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            to = i;
            while i < data.len() && data[i] != b',' && data[i] != b'\n' {
                i += 1;
            }
        } else {
            from = i;
            while i < data.len() && data[i] != b',' && data[i] != b'\n' {
                i += 1;
            }
            let trailing_return = i > from && data[i - 1] == b'\r';
            to = i - usize::from(trailing_return);
        }
        fields.push(&data[from..to]);
        if data.get(i) == Some(&b',') {
            i += 1;
        } else {
            *pos = i + 1;
            return;
        }
    }
}

fn text(field: &[u8]) -> &str {
    std::str::from_utf8(field).unwrap_or("")
}

fn number(field: &[u8]) -> Option<u32> {
    if field.is_empty() {
        return None;
    }
    field.iter().try_fold(0u32, |n, &c| {
        c.is_ascii_digit().then(|| n * 10 + u32::from(c - b'0'))
    })
}

/// `H:MM:SS` in seconds.
fn time(field: &[u8]) -> Option<i32> {
    if field.is_empty() {
        return None;
    }
    let mut total = 0;
    let mut part = 0;
    for &c in field {
        match c {
            b':' => {
                total = (total + part) * 60;
                part = 0;
            }
            b'0'..=b'9' => part = part * 10 + i32::from(c - b'0'),
            _ => {}
        }
    }
    Some(total + part)
}

/// `YYYYMMDD`, or `YYYY-MM-DD` as `transfers.txt` writes it.
fn date(field: &[u8]) -> Option<Date> {
    Date::parse(&text(field).replace('-', ""))
}

const WEEKDAYS: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

fn read_services(folder: &Path, day: Date) -> io::Result<HashMap<Vec<u8>, DayMask>> {
    let dates: [Date; 4] = std::array::from_fn(|i| day.plus(i as i64 - 1));
    let mut services: HashMap<Vec<u8>, DayMask> = HashMap::new();

    let calendar = Table::open(folder, "calendar.txt")?;
    let id = calendar.column("service_id");
    let weekdays = WEEKDAYS.map(|d| calendar.column(d));
    let (start, end) = (calendar.column("start_date"), calendar.column("end_date"));
    calendar.for_each(|row| {
        let (Some(from), Some(to)) = (date(row.get(start)), date(row.get(end))) else {
            return;
        };
        let mut mask = 0;
        for (bit, &d) in dates.iter().enumerate() {
            if from <= d && d <= to && row.get(weekdays[d.weekday()]) == b"1" {
                mask |= 1 << bit;
            }
        }
        *services.entry(row.get(id).to_vec()).or_default() |= mask;
    });

    let exceptions = Table::open(folder, "calendar_dates.txt")?;
    let id = exceptions.column("service_id");
    let (on, kind) = (
        exceptions.column("date"),
        exceptions.column("exception_type"),
    );
    exceptions.for_each(|row| {
        let Some(d) = date(row.get(on)) else { return };
        let Some(bit) = dates.iter().position(|&x| x == d) else {
            return;
        };
        let mask = services.entry(row.get(id).to_vec()).or_default();
        match row.get(kind) {
            b"1" => *mask |= 1 << bit,
            b"2" => *mask &= !(1 << bit),
            _ => {}
        }
    });
    Ok(services)
}

pub fn read(folder: &Path, day: Date) -> io::Result<Feed> {
    let services = read_services(folder, day)?;

    let table = Table::open(folder, "stops.txt")?;
    let [id, code, parent, lon, lat] = [
        "stop_id",
        "stop_code",
        "parent_station",
        "stop_lon",
        "stop_lat",
    ]
    .map(|c| table.column(c));
    let mut stops = Vec::new();
    let mut parents = Vec::new();
    let mut stop_index: HashMap<Vec<u8>, u32> = HashMap::new();
    table.for_each(|row| {
        stop_index.insert(row.get(id).to_vec(), stops.len() as u32);
        parents.push(row.get(parent).to_vec());
        stops.push(Stop {
            id: text(row.get(id)).to_string(),
            code: text(row.get(code)).to_string(),
            parent: None,
            lon: text(row.get(lon)).parse().unwrap_or(0.0),
            lat: text(row.get(lat)).parse().unwrap_or(0.0),
        });
    });
    for (stop, parent) in stops.iter_mut().zip(&parents) {
        stop.parent = stop_index.get(parent.as_slice()).copied();
    }

    let table = Table::open(folder, "trips.txt")?;
    let (id, service) = (table.column("trip_id"), table.column("service_id"));
    let mut trips = Vec::new();
    let mut trip_index: HashMap<Vec<u8>, u32> = HashMap::new();
    table.for_each(|row| {
        trip_index.insert(row.get(id).to_vec(), trips.len() as u32);
        let days = services.get(row.get(service)).copied().unwrap_or(0);
        trips.push(FeedTrip {
            days,
            calls: Vec::new(),
        });
    });

    let table = Table::open(folder, "stop_times.txt")?;
    let [id, arrival, departure, stop, sequence, pickup, drop_off] = [
        "trip_id",
        "arrival_time",
        "departure_time",
        "stop_id",
        "stop_sequence",
        "pickup_type",
        "drop_off_type",
    ]
    .map(|c| table.column(c));
    let mut last_id = Vec::new();
    let mut last_trip = None;
    table.for_each(|row| {
        let trip_id = row.get(id);
        if trip_id != last_id.as_slice() {
            last_id.clear();
            last_id.extend_from_slice(trip_id);
            last_trip = trip_index.get(trip_id).copied();
        }
        let Some(trip) = last_trip else { return };
        let trip = &mut trips[trip as usize];
        if trip.days == 0 {
            return;
        }
        let arrives = time(row.get(arrival));
        let departs = time(row.get(departure));
        let (Some(arrives), Some(departs)) = (arrives.or(departs), departs.or(arrives)) else {
            return;
        };
        let Some(&stop) = stop_index.get(row.get(stop)) else {
            return;
        };
        trip.calls.push(Call {
            stop,
            sequence: number(row.get(sequence)).unwrap_or(0),
            arrival: arrives,
            departure: departs,
            pickup: row.get(pickup) != b"1",
            set_down: row.get(drop_off) != b"1",
        });
    });
    for trip in &mut trips {
        trip.calls.sort_by_key(|c| c.sequence);
    }

    let table = Table::open(folder, "transfers.txt")?;
    let [from_stop, to_stop, from_trip, to_trip, kind, min_time] = [
        "from_stop_id",
        "to_stop_id",
        "from_trip_id",
        "to_trip_id",
        "transfer_type",
        "min_transfer_time",
    ]
    .map(|c| table.column(c));
    let [start_time, end_time, start_date, end_date] =
        ["start_time", "end_time", "start_date", "end_date"].map(|c| table.column(c));
    let weekdays = WEEKDAYS.map(|d| table.column(d));
    let mut transfers = Vec::new();
    table.for_each(|row| {
        transfers.push(TransferRow {
            from_stop: stop_index.get(row.get(from_stop)).copied(),
            to_stop: stop_index.get(row.get(to_stop)).copied(),
            from_trip: trip_index.get(row.get(from_trip)).copied(),
            to_trip: trip_index.get(row.get(to_trip)).copied(),
            kind: number(row.get(kind)).unwrap_or(0) as u8,
            min_time: number(row.get(min_time)).unwrap_or(0) as i32,
            start_time: time(row.get(start_time)),
            end_time: time(row.get(end_time)),
            start_date: date(row.get(start_date)),
            end_date: date(row.get(end_date)),
            days: weekdays.map(|c| match row.get(c) {
                b"" => None,
                v => Some(v == b"1"),
            }),
        });
    });

    Ok(Feed {
        date: day,
        stops,
        trips,
        transfers,
    })
}
