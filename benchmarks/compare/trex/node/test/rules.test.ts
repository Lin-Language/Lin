import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { TripBasedQuery } from '../src/query.ts';
import { prepare, seconds } from './fixture.ts';

function ask(query: TripBasedQuery, source: number, target: number, time: string) {
  query.run(source, target, seconds(time));
  return query.pairs.map(({ arrival, trips }) => [arrival, trips]);
}

test('a change needs the change time of the station', async t => {
  const { tb, station } = await prepare(t, {
    trips: [
      { id: 'first', calls: [['A', '10:00'], ['B', '10:30']] },
      { id: 'tight', calls: [['B', '10:34'], ['C', '11:00']] },
      { id: 'next', calls: [['B', '10:35'], ['C', '11:10']] },
    ],
    transfers: [['B', 'B', 300]],
  });
  assert.deepEqual(ask(tb, station('A'), station('C'), '09:00'), [[seconds('11:10'), 2]]);
});

test('a U-turn is dropped only when the change could be made one stop earlier', async t => {
  const trips = [
    { id: 'out', calls: [['A', '10:00'], ['B', '10:10'], ['C', '10:20']] },
    { id: 'back', calls: [['C', '10:21'], ['B', '10:25'], ['D', '10:40']] },
  ] satisfies { id: string; calls: [string, string][] }[];
  const changeAtC = async (changeAtB: number, ...walks: [string, string, number][]) => {
    const rows: [string, string, number][] = [['B', 'B', changeAtB], ...walks];
    const { timetable, transfers, station } = await prepare(t, { trips, transfers: rows });
    let found = 0;
    for (let e = 0; e < timetable.events; e++) {
      if (timetable.eventStation[e] === station('C')) found += transfers.start[e + 1]! - transfers.start[e]!;
    }
    return found;
  };
  assert.equal(await changeAtC(0), 0);
  assert.ok((await changeAtC(1200)) > 0);
  assert.ok((await changeAtC(0, ['B', 'A', 60], ['A', 'B', 60])) > 0, 'B can be walked from and back to');
  assert.equal(await changeAtC(0, ['B', 'A', 60]), 0);
});

test('a trip that overtakes another starts a new line', async t => {
  const { timetable, tb, station } = await prepare(t, {
    trips: [
      { id: 'slow', calls: [['A', '10:00'], ['B', '11:00']] },
      { id: 'fast', calls: [['A', '10:10'], ['B', '10:40']] },
    ],
  });
  assert.equal(timetable.lines, 2);
  assert.deepEqual(ask(tb, station('A'), station('B'), '09:00'), [[seconds('10:40'), 1]]);
});

test('a coupling over midnight carries on as the next day\'s train', async t => {
  const trips = [
    { id: 'evening', calls: [['A', '23:30'], ['B', '23:50']] },
    { id: 'night', calls: [['B', '00:10'], ['C', '00:40']], on: 20270113 },
  ] satisfies { id: string; calls: [string, string][]; on?: number }[];
  const { tb, station } = await prepare(t, { trips, couplings: [['evening', 'night']] });
  assert.deepEqual(ask(tb, station('A'), station('C'), '23:00'), [[seconds('24:40'), 1]]);
  const uncoupled = await prepare(t, { trips });
  assert.deepEqual(ask(uncoupled.tb, uncoupled.station('A'), uncoupled.station('C'), '23:00'), [[seconds('24:40'), 2]]);
});

test('a passenger waits for a walk to open', async t => {
  const { tb, station } = await prepare(t, {
    trips: [
      { id: 'in', calls: [['A', '08:00'], ['B', '09:00']] },
      { id: 'on', calls: [['C', '10:10'], ['D', '10:30']] },
    ],
    transfers: [['B', 'C', 300, '10:00', '22:00']],
  });
  assert.deepEqual(ask(tb, station('B'), station('C'), '09:00'), [[seconds('10:05'), 0]]);
  assert.deepEqual(ask(tb, station('A'), station('D'), '07:00'), [[seconds('10:30'), 2]]);
});

test('a set-down only call cannot be boarded', async t => {
  const { tb, station } = await prepare(t, {
    trips: [
      { id: 'limited', calls: [['A', '10:00'], ['B', '10:10', 1, 0], ['C', '10:20']] },
      { id: 'later', calls: [['B', '11:00'], ['C', '11:10']] },
    ],
  });
  assert.deepEqual(ask(tb, station('B'), station('C'), '09:00'), [[seconds('11:10'), 1]]);
  assert.deepEqual(ask(tb, station('A'), station('B'), '09:00'), [[seconds('10:10'), 1]]);
});
