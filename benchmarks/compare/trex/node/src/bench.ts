import { availableParallelism } from 'node:os';
import { parseArgs } from 'node:util';
import { checksum, mix } from './check.ts';
import { readFeed } from './feed.ts';
import { DAY } from './memory.ts';
import { buildOverlays } from './overlays.ts';
import { Pool } from './parallel.ts';
import { partition } from './partition.ts';
import { querySet } from './queries.ts';
import type { Query, QuerySet } from './queries.ts';
import { TrexQuery, TripBasedQuery } from './query.ts';
import { RangeTrexQuery, RangeTripBasedQuery } from './range.ts';
import { buildTimetable, timetableCheck } from './timetable.ts';
import { transfersCheck } from './transfers.ts';

const USAGE =
  'usage: bench <folder> [--date YYYYMMDD] [--levels K] [--imbalance F] [--threads N] [--runs R] [--queries N] [--ranges off|2h|day|all]';
const SETS: QuerySet[] = ['random', 'busy'];
/** The departures a range query covers, by the time of the query it is made from. */
const RANGES = {
  '2h': (time: number) => [time, time + 7200] as const,
  day: () => [0, DAY - 1] as const,
};
/** Range queries take the first of each set. */
const RANGE_QUERIES = 1000;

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
  console.error(USAGE);
  process.exit(2);
}
const levels = Number(values.levels);
const threads = Number(values.threads);
const runs = Number(values.runs);
const queryCount = Number(values.queries);

const since = (start: number) => (performance.now() - start).toFixed(2);

/** Runs and reports the stages up to the queries. The transfers are released with it: level 0 holds them. */
async function preprocess(folder: string) {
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
    `TRANSFERS ms=${since(start)} threads=${threads} generated=${generated} kept=${transfers.target.length} ` +
      `check=${transfersCheck(timetable, transfers)}`,
  );

  start = performance.now();
  const { cell, cells, cut } = partition(timetable, feed.stations, levels, Number(values.imbalance));
  console.log(`PARTITION ms=${since(start)} levels=${levels} cells=${cells} cut=${cut} check=${checksum(cell)}`);

  start = performance.now();
  const { rank, searches } = await pool.ranks(transfers, cell, levels);
  const rankTime = since(start);
  await pool.close();
  const histogram = new Array<number>(levels + 1).fill(0);
  for (const value of rank) histogram[value]!++;
  console.log(
    `RANKS ms=${rankTime} threads=${threads} searches=${searches} ranks=${histogram.join(',')} check=${checksum(rank)}`,
  );

  start = performance.now();
  const overlays = buildOverlays(timetable, transfers, rank, cell, levels);
  console.log(`OVERLAYS ms=${since(start)}`);
  return { timetable, overlays };
}

const { timetable, overlays } = await preprocess(folder);

/**
 * Answers every query once untimed, for the count and check of the journeys, then `runs` times over for the best mean
 * time. `answer` gives the numbers checked for each journey of the last query run.
 */
function measure(queries: Query[], run: (query: Query) => void, answer: () => number[][]) {
  let journeys = 0;
  let check = 0;
  for (const query of queries) {
    run(query);
    const found = answer();
    for (const journey of found) for (const value of journey) check = mix(check, value);
    check = mix(check, -1);
    journeys += found.length;
  }
  let best = Infinity;
  for (let i = 0; i < runs; i++) {
    const began = performance.now();
    for (const query of queries) run(query);
    best = Math.min(best, performance.now() - began);
  }
  return `us=${((best * 1000) / queries.length).toFixed(2)} journeys=${journeys} check=${check}`;
}

const algorithms = { tb: new TripBasedQuery(timetable, overlays.byLevel[0]!), trex: new TrexQuery(timetable, overlays) };
for (const set of SETS) {
  const queries = querySet(timetable, set, queryCount);
  for (const [name, algorithm] of Object.entries(algorithms)) {
    const result = measure(
      queries,
      ({ source, target, time }) => algorithm.run(source, target, time),
      () => algorithm.pairs.map(({ arrival, trips }) => [arrival, trips]),
    );
    console.log(`QUERY set=${set} algorithm=${name} ${result}`);
  }
}

const ranges = (Object.keys(RANGES) as (keyof typeof RANGES)[]).filter(
  range => values.ranges === 'all' || values.ranges === range,
);
if (ranges.length) {
  const rangeAlgorithms = {
    tb: new RangeTripBasedQuery(timetable, overlays.byLevel[0]!),
    trex: new RangeTrexQuery(timetable, overlays),
  };
  for (const set of SETS) {
    const queries = querySet(timetable, set, Math.min(RANGE_QUERIES, queryCount));
    for (const range of ranges) {
      for (const [name, algorithm] of Object.entries(rangeAlgorithms)) {
        const result = measure(
          queries,
          ({ source, target, time }) => algorithm.run(source, target, ...RANGES[range](time)),
          () => algorithm.triples.map(({ departure, arrival, trips }) => [departure, arrival, trips]),
        );
        console.log(`RANGE set=${set} range=${range} algorithm=${name} ${result}`);
      }
    }
  }
}
console.log(`MEMORY peak_mb=${(process.resourceUsage().maxRSS / 1024).toFixed(2)}`);
