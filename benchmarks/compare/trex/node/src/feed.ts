import { ByteKeys, Csv } from './csv.ts';
import { DAY, INF, IntList } from './memory.ts';

export const PICK_UP = 1;
export const SET_DOWN = 2;

const WEEKDAYS = ['sunday', 'monday', 'tuesday', 'wednesday', 'thursday', 'friday', 'saturday'];

export interface Window {
  start: number;
  end: number;
  duration: number;
}

export interface Walk {
  from: number;
  to: number;
  windows: Window[];
}

export interface Station {
  id: string;
  code: string;
  lon: number;
  lat: number;
  change: number;
}

/**
 * The calls of every trip and through trip, flat. Trip `t` has the calls `first[t]` to `first[t + 1]`, in trip number
 * order, and runs on the dates `D + o` whose bit `o + 1` is set in `days[t]`.
 */
export interface Feed {
  stations: Station[];
  walks: Walk[];
  first: Int32Array;
  days: Uint8Array;
  station: Int32Array;
  arrival: Int32Array;
  departure: Int32Array;
  flags: Uint8Array;
}

interface Call {
  station: number;
  arrival: number;
  departure: number;
  flags: number;
}

interface Stops {
  keys: ByteKeys;
  ids: string[];
  codes: string[];
  lon: number[];
  lat: number[];
  root: Int32Array;
}

export function readFeed(folder: string, date: number): Feed {
  const dates = [-1, 0, 1, 2].map(offset => addDays(date, offset));
  const stops = readStops(folder);
  const services = readServices(folder, dates);
  const trips = readTrips(folder, services);
  const calls = readStopTimes(folder, stops, trips);
  const couplings = readCouplings(folder, stops, trips.keys);
  return assemble(folder, stops, trips, calls, couplings, dates);
}

/** The `YYYYMMDD` date `offset` days after `date`. */
export function addDays(date: number, offset: number): number {
  const day = new Date(Date.UTC(Math.floor(date / 10000), (Math.floor(date / 100) % 100) - 1, (date % 100) + offset));
  return day.getUTCFullYear() * 10000 + (day.getUTCMonth() + 1) * 100 + day.getUTCDate();
}

function weekday(date: number): number {
  return new Date(Date.UTC(Math.floor(date / 10000), (Math.floor(date / 100) % 100) - 1, date % 100)).getUTCDay();
}

function readStops(folder: string): Stops {
  const csv = new Csv(folder, 'stops');
  const id = csv.column('stop_id');
  const code = csv.column('stop_code');
  const parent = csv.column('parent_station');
  const lon = csv.column('stop_lon');
  const lat = csv.column('stop_lat');
  const stops: Stops = { keys: new ByteKeys(), ids: [], codes: [], lon: [], lat: [], root: new Int32Array(0) };
  const parents: string[] = [];
  while (csv.next()) {
    const index = stops.keys.add(csv.buffer, csv.start[id]!, csv.end[id]!);
    stops.ids[index] = csv.text(id);
    stops.codes[index] = csv.text(code);
    stops.lon[index] = Number(csv.text(lon));
    stops.lat[index] = Number(csv.text(lat));
    parents[index] = csv.text(parent);
  }
  const byId = new Map(stops.ids.map((stopId, index) => [stopId, index]));
  stops.root = Int32Array.from(stops.ids, (_, index) => {
    let stop = index;
    for (let step = 0; step < 10; step++) {
      const next = byId.get(parents[stop]!);
      if (next === undefined) break;
      stop = next;
    }
    return stop;
  });
  return stops;
}

/** For each service, the bits of the four dates from `D - 1` on which it runs. */
function readServices(folder: string, dates: number[]): Map<string, number> {
  const services = new Map<string, number>();
  const calendar = new Csv(folder, 'calendar');
  const id = calendar.column('service_id');
  const start = calendar.column('start_date');
  const end = calendar.column('end_date');
  const days = dates.map(date => calendar.column(WEEKDAYS[weekday(date)]!));
  while (calendar.next()) {
    let mask = 0;
    for (let i = 0; i < dates.length; i++) {
      const date = dates[i]!;
      if (calendar.integer(days[i]!) === 1 && date >= calendar.integer(start) && date <= calendar.integer(end)) {
        mask |= 1 << i;
      }
    }
    services.set(calendar.text(id), mask);
  }

  const exceptions = new Csv(folder, 'calendar_dates');
  const service = exceptions.column('service_id');
  const day = exceptions.column('date');
  const type = exceptions.column('exception_type');
  while (exceptions.next()) {
    const i = dates.indexOf(exceptions.integer(day));
    if (i < 0) continue;
    const key = exceptions.text(service);
    const mask = services.get(key) ?? 0;
    services.set(key, exceptions.integer(type) === 1 ? mask | (1 << i) : mask & ~(1 << i));
  }
  return services;
}

interface Trips {
  keys: ByteKeys;
  days: IntList;
}

function readTrips(folder: string, services: Map<string, number>): Trips {
  const csv = new Csv(folder, 'trips');
  const id = csv.column('trip_id');
  const service = csv.column('service_id');
  const trips: Trips = { keys: new ByteKeys(), days: new IntList() };
  while (csv.next()) {
    const index = trips.keys.add(csv.buffer, csv.start[id]!, csv.end[id]!);
    if (index === trips.days.length) trips.days.push(services.get(csv.text(service)) ?? 0);
  }
  return trips;
}

/** Calls of the trips that run at all, grouped by trip and ordered by `stop_sequence`. */
interface Calls {
  first: Int32Array;
  order: Int32Array;
  station: Int32Array;
  arrival: Int32Array;
  departure: Int32Array;
  flags: Int32Array;
}

function readStopTimes(folder: string, stops: Stops, trips: Trips): Calls {
  const csv = new Csv(folder, 'stop_times');
  const tripColumn = csv.column('trip_id');
  const stopColumn = csv.column('stop_id');
  const arrivalColumn = csv.column('arrival_time');
  const departureColumn = csv.column('departure_time');
  const sequenceColumn = csv.column('stop_sequence');
  const pickUpColumn = csv.column('pickup_type');
  const dropOffColumn = csv.column('drop_off_type');
  const { buffer, start, end } = csv;

  const trip = new IntList();
  const sequence = new IntList();
  const station = new IntList();
  const arrival = new IntList();
  const departure = new IntList();
  const flags = new IntList();

  const previous = Buffer.alloc(1024);
  let previousLength = -1;
  let current = -1;
  while (csv.next()) {
    const from = start[tripColumn]!;
    const to = end[tripColumn]!;
    if (to - from !== previousLength || !csv.matches(from, previous, previousLength)) {
      current = trips.keys.get(buffer, from, to);
      previousLength = buffer.copy(previous, 0, from, to);
    }
    if (current < 0 || trips.days.data[current] === 0) {
      if (tripColumn === 0) csv.skipRows(previous, previousLength);
      continue;
    }

    const pickUp = csv.integer(pickUpColumn) === 1 ? 0 : PICK_UP;
    const setDown = csv.integer(dropOffColumn) === 1 ? 0 : SET_DOWN;
    if ((pickUp | setDown) === 0) continue;
    const stop = stops.keys.get(buffer, start[stopColumn]!, end[stopColumn]!);
    if (stop < 0) continue;

    let arrives = csv.time(arrivalColumn);
    let departs = csv.time(departureColumn);
    if (arrives < 0) arrives = departs;
    if (departs < 0) departs = arrives;

    trip.push(current);
    sequence.push(csv.integer(sequenceColumn));
    station.push(stops.root[stop]!);
    arrival.push(arrives);
    departure.push(departs);
    flags.push(pickUp | setDown);
  }

  const count = trips.days.length;
  const first = new Int32Array(count + 1);
  for (let i = 0; i < trip.length; i++) first[trip.data[i]! + 1]!++;
  for (let t = 0; t < count; t++) first[t + 1]! += first[t]!;
  const fill = first.slice(0, count);
  const order = new Int32Array(trip.length);
  for (let i = 0; i < trip.length; i++) order[fill[trip.data[i]!]!++] = i;
  const sequences = sequence.data;
  for (let t = 0; t < count; t++) {
    for (let i = first[t]! + 1; i < first[t + 1]!; i++) {
      if (sequences[order[i - 1]!]! > sequences[order[i]!]!) {
        order.subarray(first[t], first[t + 1]).sort((a, b) => sequences[a]! - sequences[b]!);
        break;
      }
    }
  }
  return { first, order, station: station.data, arrival: arrival.data, departure: departure.data, flags: flags.data };
}

interface Coupling {
  from: number;
  to: number;
  fromStation: number | undefined;
  toStation: number | undefined;
}

/** A station for a coupling's stop: undefined when the row names none, -1 when it names an unknown one. */
function couplingStation(csv: Csv, column: number, stops: Stops): number | undefined {
  if (csv.empty(column)) return undefined;
  const stop = stops.keys.get(csv.buffer, csv.start[column]!, csv.end[column]!);
  return stop < 0 ? -1 : stops.root[stop]!;
}

function readCouplings(folder: string, stops: Stops, trips: ByteKeys): Coupling[] {
  const csv = new Csv(folder, 'transfers');
  const type = csv.column('transfer_type');
  const fromTrip = csv.column('from_trip_id');
  const toTrip = csv.column('to_trip_id');
  const fromStop = csv.column('from_stop_id');
  const toStop = csv.column('to_stop_id');
  const couplings: Coupling[] = [];
  while (csv.next()) {
    if (csv.integer(type) !== 4 || fromTrip < 0 || toTrip < 0) continue;
    const from = trips.get(csv.buffer, csv.start[fromTrip]!, csv.end[fromTrip]!);
    const to = trips.get(csv.buffer, csv.start[toTrip]!, csv.end[toTrip]!);
    if (from < 0 || to < 0) continue;
    couplings.push({
      from,
      to,
      fromStation: couplingStation(csv, fromStop, stops),
      toStation: couplingStation(csv, toStop, stops),
    });
  }
  return couplings;
}

function callsOf(calls: Calls, trip: number): Call[] {
  const result: Call[] = [];
  for (let i = calls.first[trip]!; i < calls.first[trip + 1]!; i++) {
    const row = calls.order[i]!;
    result.push({
      station: calls.station[row]!,
      arrival: calls.arrival[row]!,
      departure: calls.departure[row]!,
      flags: calls.flags[row]!,
    });
  }
  return result;
}

/** The calls of the two trips joined, and whether the second runs on the day after the first. */
function couple(first: Call[], second: Call[], coupling: Coupling): { calls: Call[]; shifted: boolean } | undefined {
  const { fromStation, toStation } = coupling;
  const at = fromStation === undefined ? first.length - 1 : first.findLastIndex(c => c.station === fromStation);
  const on = toStation === undefined ? 0 : second.findIndex(c => c.station === toStation);
  const arriving = first[at];
  const departing = second[on];
  if (!arriving || !departing) return undefined;
  const shifted = departing.departure < arriving.arrival;
  const shift = shifted ? DAY : 0;
  if (departing.departure + shift < arriving.arrival) return undefined;

  const joined: Call = {
    station: arriving.station,
    arrival: arriving.arrival,
    departure: departing.departure + shift,
    flags: (arriving.flags & SET_DOWN) | (departing.flags & PICK_UP),
  };
  const rest = second.slice(on + 1).map(c => ({ ...c, arrival: c.arrival + shift, departure: c.departure + shift }));
  return { calls: [...first.slice(0, at), ...(joined.flags === 0 ? [] : [joined]), ...rest], shifted };
}

function assemble(
  folder: string,
  stops: Stops,
  trips: Trips,
  calls: Calls,
  couplings: Coupling[],
  dates: number[],
): Feed {
  const first = new IntList();
  const days = new IntList();
  const station = new IntList();
  const arrival = new IntList();
  const departure = new IntList();
  const flags = new IntList();
  const used = new Uint8Array(stops.ids.length);

  /** The dates of `mask` on which a trip is kept: it needs two calls, and on `D - 1` must run on into `D`. */
  const keptDates = (length: number, mask: number, lastArrival: number): number => {
    if (length < 2) return 0;
    return lastArrival < DAY ? mask & 0b110 : mask & 0b111;
  };
  /** Adds a call to the trip being built, and marks its station as used. */
  const push = (callStation: number, arrives: number, departs: number, callFlags: number) => {
    used[callStation] = 1;
    station.push(callStation);
    arrival.push(arrives);
    departure.push(departs);
    flags.push(callFlags);
  };

  for (let t = 0; t < trips.days.length; t++) {
    const from = calls.first[t]!;
    const to = calls.first[t + 1]!;
    const mask = keptDates(to - from, trips.days.data[t]!, to > from ? calls.arrival[calls.order[to - 1]!]! : 0);
    if (mask === 0) continue;
    first.push(station.length);
    days.push(mask);
    for (let i = from; i < to; i++) {
      const row = calls.order[i]!;
      let callFlags = calls.flags[row]!;
      if (i === from) callFlags &= ~SET_DOWN;
      if (i === to - 1) callFlags &= ~PICK_UP;
      push(calls.station[row]!, calls.arrival[row]!, calls.departure[row]!, callFlags);
    }
  }

  for (const coupling of couplings) {
    const joined = couple(callsOf(calls, coupling.from), callsOf(calls, coupling.to), coupling);
    if (!joined) continue;
    const running = trips.days.data[coupling.from]! & (trips.days.data[coupling.to]! >> (joined.shifted ? 1 : 0));
    const length = joined.calls.length;
    const mask = keptDates(length, running, length > 0 ? joined.calls[length - 1]!.arrival : 0);
    if (mask === 0) continue;
    first.push(station.length);
    days.push(mask);
    joined.calls.forEach((call, i) => {
      let callFlags = call.flags;
      if (i === 0) callFlags &= ~SET_DOWN;
      if (i === length - 1) callFlags &= ~PICK_UP;
      push(call.station, call.arrival, call.departure, callFlags);
    });
  }
  first.push(station.length);

  const order: number[] = [];
  for (let stop = 0; stop < used.length; stop++) if (used[stop]) order.push(stop);
  order.sort((a, b) => (stops.ids[a]! < stops.ids[b]! ? -1 : 1));
  const numbers = new Int32Array(stops.ids.length).fill(-1);
  order.forEach((stop, number) => (numbers[stop] = number));
  for (let i = 0; i < station.length; i++) station.data[i] = numbers[station.data[i]!]!;

  const stations = order.map(stop => ({
    id: stops.ids[stop]!,
    code: stops.codes[stop]!,
    lon: stops.lon[stop]!,
    lat: stops.lat[stop]!,
    change: 0,
  }));
  const walks = readWalks(folder, stops, numbers, stations, dates);

  return {
    stations,
    walks,
    first: first.toArray(),
    days: new Uint8Array(days.data.subarray(0, days.length)),
    station: station.toArray(),
    arrival: arrival.toArray(),
    departure: departure.toArray(),
    flags: new Uint8Array(flags.data.subarray(0, flags.length)),
  };
}

/** Reads the type 2 rows: change times within a station (set on `stations`) and walks between two. */
function readWalks(folder: string, stops: Stops, numbers: Int32Array, stations: Station[], dates: number[]): Walk[] {
  const csv = new Csv(folder, 'transfers');
  const type = csv.column('transfer_type');
  const fromStop = csv.column('from_stop_id');
  const toStop = csv.column('to_stop_id');
  const duration = csv.column('min_transfer_time');
  const startTime = csv.column('start_time');
  const endTime = csv.column('end_time');
  const startDate = csv.column('start_date');
  const endDate = csv.column('end_date');
  const days = [1, 2, 3].map(i => csv.column(WEEKDAYS[weekday(dates[i]!)]!));
  const walks = new Map<number, Walk>();

  const stationOf = (column: number) => {
    if (column < 0) return -1;
    const stop = stops.keys.get(csv.buffer, csv.start[column]!, csv.end[column]!);
    return stop < 0 ? -1 : numbers[stops.root[stop]!]!;
  };

  while (csv.next()) {
    if (csv.integer(type) !== 2) continue;
    const from = stationOf(fromStop);
    const to = stationOf(toStop);
    if (from < 0 || to < 0) continue;
    if (from === to) {
      stations[from]!.change = csv.integer(duration);
      continue;
    }
    const opens = csv.time(startTime);
    const closes = csv.time(endTime);
    for (let o = 0; o < 3; o++) {
      const date = dates[o + 1]!;
      const day = days[o]!;
      if (day >= 0 && !csv.empty(day) && csv.integer(day) !== 1) continue;
      if (!csv.empty(startDate) && date < csv.integer(startDate)) continue;
      if (!csv.empty(endDate) && date > csv.integer(endDate)) continue;
      const key = from * stations.length + to;
      let walk = walks.get(key);
      if (!walk) walks.set(key, (walk = { from, to, windows: [] }));
      walk.windows.push({
        start: o * DAY + (opens < 0 ? 0 : opens),
        end: o * DAY + (closes < 0 ? DAY - 1 : closes),
        duration: Math.min(csv.integer(duration), INF),
      });
    }
  }

  const sorted = [...walks.entries()].sort(([a], [b]) => a - b).map(([, walk]) => walk);
  for (const walk of sorted) {
    walk.windows.sort((a, b) => a.start - b.start || a.end - b.end || a.duration - b.duration);
  }
  return sorted;
}
