import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { TestContext } from 'node:test';
import { readFeed } from '../src/feed.ts';
import { buildOverlays, fullOverlay } from '../src/overlays.ts';
import { Pool } from '../src/parallel.ts';
import { partition } from '../src/partition.ts';
import { TrexQuery, TripBasedQuery } from '../src/query.ts';
import { RangeTrexQuery, RangeTripBasedQuery } from '../src/range.ts';
import { buildTimetable } from '../src/timetable.ts';

export const DATE = 20270112;

export interface TripSpec {
  id: string;
  /** `[stop, time, pickupType, dropOffType]`; the time is `departure`, or `arrival/departure`. */
  calls: [stop: string, time: string, pickUp?: number, dropOff?: number][];
  /** A service running on this date only; every day when absent. */
  on?: number;
}

export interface FeedSpec {
  trips: TripSpec[];
  /** Change times and walks: `[from, to, seconds, startTime?, endTime?]`. */
  transfers?: [from: string, to: string, seconds: number, start?: string, end?: string][];
  couplings?: [fromTrip: string, toTrip: string][];
  positions?: Record<string, [lon: number, lat: number]>;
}

function csv(folder: string, name: string, header: string, rows: (string | number)[][]): void {
  writeFileSync(join(folder, `${name}.txt`), [header, ...rows.map(row => row.join(','))].join('\n') + '\n');
}

export function writeFeed(context: TestContext, spec: FeedSpec): string {
  const folder = mkdtempSync(join(tmpdir(), 'trex-'));
  context.after(() => rmSync(folder, { recursive: true }));
  const stops = [...new Set(spec.trips.flatMap(trip => trip.calls.map(([stop]) => stop)))];
  csv(
    folder,
    'stops',
    'stop_id,stop_code,parent_station,stop_lon,stop_lat',
    stops.map((stop, i) => [stop, stop, '', ...(spec.positions?.[stop] ?? [i % 7, Math.floor(i / 7) + 50])]),
  );
  csv(folder, 'trips', 'route_id,service_id,trip_id', spec.trips.map(trip => ['r', trip.on ?? 'daily', trip.id]));
  csv(
    folder,
    'stop_times',
    'trip_id,arrival_time,departure_time,stop_id,stop_sequence,pickup_type,drop_off_type',
    spec.trips.flatMap(trip =>
      trip.calls.map(([stop, time, pickUp = 0, dropOff = 0], i) => {
        const [arrival, departure = arrival] = time.split('/');
        return [trip.id, `${arrival}:00`, `${departure}:00`, stop, i + 1, pickUp, dropOff];
      }),
    ),
  );
  const days = 'monday,tuesday,wednesday,thursday,friday,saturday,sunday';
  const dates = spec.trips.flatMap(trip => (trip.on ? [trip.on] : []));
  csv(folder, 'calendar', `service_id,${days},start_date,end_date`, [['daily', 1, 1, 1, 1, 1, 1, 1, 20260101, 20281231]]);
  csv(folder, 'calendar_dates', 'service_id,date,exception_type', [...new Set(dates)].map(date => [date, date, 1]));
  csv(folder, 'transfers', 'from_stop_id,to_stop_id,from_trip_id,to_trip_id,transfer_type,min_transfer_time,start_time,end_time', [
    ...(spec.transfers ?? []).map(([from, to, seconds, start, end]) => [
      from,
      to,
      '',
      '',
      2,
      seconds,
      start ? `${start}:00` : '',
      end ? `${end}:00` : '',
    ]),
    ...(spec.couplings ?? []).map(([from, to]) => ['', '', from, to, 4, '', '', '']),
  ]);
  return folder;
}

export async function prepare(context: TestContext, spec: FeedSpec, levels = 2) {
  const feed = readFeed(writeFeed(context, spec), DATE);
  const timetable = buildTimetable(feed);
  const pool = new Pool(timetable, 1);
  const { transfers } = await pool.transfers();
  const { cell } = partition(timetable, feed.stations, levels, 25);
  const { rank } = await pool.ranks(transfers, cell, levels);
  const full = fullOverlay(timetable, transfers);
  const overlays = buildOverlays(timetable, full, rank, cell, levels);
  const station = (id: string) => feed.stations.findIndex(s => s.id === id);
  return {
    feed,
    timetable,
    transfers,
    rank,
    station,
    tb: new TripBasedQuery(timetable, full),
    trex: new TrexQuery(timetable, overlays),
    rangeTb: new RangeTripBasedQuery(timetable, full),
    rangeTrex: new RangeTrexQuery(timetable, overlays),
  };
}

export const seconds = (time: string) => {
  const [h, m] = time.split(':').map(Number);
  return h! * 3600 + m! * 60;
};
