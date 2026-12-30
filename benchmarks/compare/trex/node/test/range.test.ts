import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { Triple } from '../src/range.ts';
import { generated } from './generated.ts';
import { prepare, seconds } from './fixture.ts';

interface Ranged {
  run(source: number, target: number, from: number, to: number): void;
  tripleCount: number;
  triple(i: number): Triple;
}

function triples(query: Ranged, source: number, target: number, from: number, to: number) {
  query.run(source, target, from, to);
  return Array.from({ length: query.tripleCount }, (_, i) => query.triple(i));
}

test('a journey beaten by one leaving after the range is dropped, and a walk sets off as late as it can', async t => {
  const { rangeTb, station } = await prepare(t, {
    trips: [
      { id: 'early', calls: [['B', '10:00'], ['C', '11:00']] },
      { id: 'late', calls: [['B', '10:30'], ['C', '11:00']] },
      { id: 'elsewhere', calls: [['A', '05:00'], ['D', '05:30']] },
    ],
    transfers: [['A', 'B', 300]],
  });
  const ask = (from: string, to: string) =>
    triples(rangeTb, station('A'), station('C'), seconds(from), seconds(to)).map(x => [x.departure, x.arrival, x.trips]);
  assert.deepEqual(ask('09:00', '12:00'), [[seconds('10:25'), seconds('11:00'), 1]]);
  assert.deepEqual(ask('09:00', '10:00'), []);
});

for (const [seed, levels] of [[1, 2], [3, 4]] as const) {
  test(`range queries answer every departure as single queries do (seed ${seed})`, async t => {
    const { timetable, tb, rangeTb, rangeTrex } = await prepare(t, generated(seed), levels);
    let found = 0;
    for (let source = 0; source < timetable.stations; source += 2) {
      for (let target = 1; target < timetable.stations; target += 3) {
        if (source === target) continue;
        const from = 6 * 3600;
        const to = from + 3 * 3600;
        const range = triples(rangeTb, source, target, from, to);
        assert.deepEqual(triples(rangeTrex, source, target, from, to), range);
        for (const { departure, arrival, trips } of range) {
          assert.ok(departure >= from && departure <= to);
          tb.run(source, target, departure);
          assert.ok(
            tb.pairs.some(p => p.arrival === arrival && p.trips === trips),
            `${source} to ${target} leaving ${departure}: ${arrival} with ${trips}`,
          );
        }
        found += range.length;
      }
    }
    assert.ok(found > 100);
  });
}
