import { availableParallelism } from 'node:os';
import { parseArgs } from 'node:util';
import { mix } from './check.ts';
import { DAY } from './memory.ts';
import { readFeed } from './feed.ts';
import { buildOverlays, fullOverlay } from './overlays.ts';
import { Pool } from './parallel.ts';
import { partition } from './partition.ts';
import { querySet } from './queries.ts';
import type { Query } from './queries.ts';
import { TrexQuery, TripBasedQuery } from './query.ts';
import { RangeTrexQuery, RangeTripBasedQuery } from './range.ts';
import { ranksCheck } from './ranks.ts';
import { buildTimetable, timetableCheck } from './timetable.ts';
import { transfersCheck } from './transfers.ts';

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    date: { type: 'string', default: '20270112' },
    levels: { type: 'string', default: '5' },
    imbalance: { type: 'string', default: '25' },
    threads: { type: 'string', default: String(Math.min(16, availableParallelism())) },
    runs: { type: 'string', default: '5' },
    queries: { type: 'string', default: '10000' },
    ranges: { type: 'string', default: 'all' },
  },
});
const folder = positionals[0];
if (!folder) {
  console.error('usage: bench <folder> [--date YYYYMMDD] [--levels K] [--imbalance F] [--threads N] [--runs R] [--queries N] [--ranges off|2h|day|all]');
  process.exit(2);
}
const levels = Number(values.levels);
const threads = Number(values.threads);
const runs = Number(values.runs);

const since = (start: number) => (performance.now() - start).toFixed(2);

let start = performance.now();
const feed = readFeed(folder, Number(values.date));
const timetable = buildTimetable(feed);
console.log(
  `LOAD ms=${since(start)} stations=${timetable.stations} trips=${timetable.trips} lines=${timetable.lines} ` +
    `events=${timetable.events} walks=${timetable.walkTo.length} check=${timetableCheck(timetable)}`,
);

start = performance.now();
const pool = new Pool(timetable, threads);
const { transfers, generated } = await pool.transfers();
console.log(
  `TRANSFERS ms=${since(start)} threads=${threads} generated=${generated} kept=${transfers.to.length} ` +
    `check=${transfersCheck(transfers)}`,
);

start = performance.now();
const { cell, cells, cut } = partition(timetable, feed.stations, levels, Number(values.imbalance));
let check = 0;
for (const c of cell) check = mix(check, c);
console.log(`PARTITION ms=${since(start)} levels=${levels} cells=${cells} cut=${cut} check=${check}`);

start = performance.now();
const { rank, searches } = await pool.ranks(transfers, cell, levels);
const rankMs = since(start);
await pool.close();
const histogram = new Array<number>(levels + 1).fill(0);
for (let x = 0; x < rank.length; x++) histogram[rank[x]!]!++;
console.log(
  `RANKS ms=${rankMs} threads=${threads} searches=${searches} ranks=${histogram.join(',')} check=${ranksCheck(rank)}`,
);

start = performance.now();
const full = fullOverlay(timetable, transfers);
const overlays = buildOverlays(timetable, full, rank, cell, levels);
console.log(`OVERLAYS ms=${since(start)}`);

const algorithms = { tb: new TripBasedQuery(timetable, full), trex: new TrexQuery(timetable, overlays) };

function runAll(query: TripBasedQuery | TrexQuery, queries: Query[]): void {
  for (const { source, target, time } of queries) query.run(source, target, time);
}

for (const set of ['random', 'busy'] as const) {
  const queries = querySet(timetable, set, Number(values.queries));
  for (const [name, query] of Object.entries(algorithms)) {
    let journeys = 0;
    let hash = 0;
    for (const { source, target, time } of queries) {
      query.run(source, target, time);
      for (let i = 0; i < query.pairCount; i++) {
        const { arrival, trips } = query.pair(i);
        hash = mix(mix(hash, arrival), trips);
      }
      hash = mix(hash, -1);
      journeys += query.pairCount;
    }
    let best = Infinity;
    for (let run = 0; run < runs; run++) {
      const began = performance.now();
      runAll(query, queries);
      best = Math.min(best, performance.now() - began);
    }
    const micros = ((best * 1000) / queries.length).toFixed(2);
    console.log(`QUERY set=${set} algorithm=${name} us=${micros} journeys=${journeys} check=${hash}`);
  }
}
const ranges = { '2h': (time: number) => [time, time + 7200], day: () => [0, DAY - 1] } as const;
const chosen = (Object.keys(ranges) as (keyof typeof ranges)[]).filter(r => values.ranges === 'all' || values.ranges === r);
if (chosen.length) {
  const rangeAlgorithms = {
    tb: new RangeTripBasedQuery(timetable, full),
    trex: new RangeTrexQuery(timetable, overlays),
  };
  for (const set of ['random', 'busy'] as const) {
    const queries = querySet(timetable, set, Math.min(1000, Number(values.queries)));
    for (const range of chosen) {
      for (const [name, query] of Object.entries(rangeAlgorithms)) {
        let journeys = 0;
        let hash = 0;
        for (const { source, target, time } of queries) {
          const [from, to] = ranges[range](time);
          query.run(source, target, from!, to!);
          for (let i = 0; i < query.tripleCount; i++) {
            hash = mix(mix(mix(hash, query.departureAt(i)), query.arrivalAt(i)), query.tripsAt(i));
          }
          hash = mix(hash, -1);
          journeys += query.tripleCount;
        }
        let best = Infinity;
        for (let run = 0; run < runs; run++) {
          const began = performance.now();
          for (const { source, target, time } of queries) {
            const [from, to] = ranges[range](time);
            query.run(source, target, from!, to!);
          }
          best = Math.min(best, performance.now() - began);
        }
        const micros = ((best * 1000) / queries.length).toFixed(2);
        console.log(`RANGE set=${set} range=${range} algorithm=${name} us=${micros} journeys=${journeys} check=${hash}`);
      }
    }
  }
}
console.log(`MEMORY peak_mb=${(process.resourceUsage().maxRSS / 1024).toFixed(2)}`);
