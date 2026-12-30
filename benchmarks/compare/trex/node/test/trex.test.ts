import assert from 'node:assert/strict';
import { test } from 'node:test';
import { walkArrival } from '../src/timetable.ts';
import { prepare } from './fixture.ts';
import { generated } from './generated.ts';

for (const [seed, levels] of [[1, 2], [2, 3], [3, 4]] as const) {
  test(`T-REX equals Trip-Based on a generated timetable (seed ${seed}, ${levels} levels)`, async t => {
    const { timetable, rank, tb, trex } = await prepare(t, generated(seed), levels);
    assert.ok(rank.some(r => r > 0), 'some transfer crosses a cell');
    let journeys = 0;
    for (let source = 0; source < timetable.stations; source++) {
      for (let target = 0; target < timetable.stations; target++) {
        if (source === target) continue;
        for (const time of [0, 6 * 3600, 13 * 3600, 22 * 3600]) {
          tb.run(source, target, time);
          trex.run(source, target, time);
          assert.deepEqual(
            trex.pairs.map(p => [p.arrival, p.trips]),
            tb.pairs.map(p => [p.arrival, p.trips]),
            `${source} to ${target} at ${time}`,
          );
          journeys += tb.pairCount;
          for (const query of [tb, trex]) checkLegs(query, source, target, time);
        }
      }
    }
    assert.ok(journeys > 1000);

    /** Each journey's trips connect, with their changes, from the source to the target at the time reported. */
    function checkLegs(query: typeof tb | typeof trex, source: number, target: number, time: number): void {
      const { eventStation, eventArrival, eventDeparture, change } = timetable;
      const walk = (from: number, to: number, at: number) => {
        if (from === to) return at;
        for (let w = timetable.walkStart[from]!; w < timetable.walkStart[from + 1]!; w++) {
          if (timetable.walkTo[w] === to) return walkArrival(timetable, w, at);
        }
        return Infinity;
      };
      query.pairs.forEach(({ arrival, trips }, i) => {
        const legs = query.legs(i);
        assert.equal(legs.length, trips);
        let station = source;
        let at = time;
        legs.forEach((leg, n) => {
          const board = eventStation[leg.from]!;
          const walked = walk(station, board, at);
          const ready = n === 0 && board === source ? walked : walked + change[board]!;
          assert.ok(ready <= eventDeparture[leg.from]!);
          station = eventStation[leg.to]!;
          at = eventArrival[leg.to]!;
        });
        assert.equal(walk(station, target, at), arrival);
      });
    }
  });
}
