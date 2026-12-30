import { DAY } from './memory.ts';
import type { Timetable } from './timetable.ts';

export interface Query {
  source: number;
  target: number;
  time: number;
}

export type QuerySet = 'random' | 'busy';

export function querySet(timetable: Timetable, set: QuerySet, count: number): Query[] {
  let seed = 20261230;
  const next = (n: number) => (seed = (seed * 48271) % 2147483647) % n;
  const station =
    set === 'random' ? () => next(timetable.stations) : () => timetable.eventStation[next(timetable.events)]!;
  return Array.from({ length: count }, () => {
    const source = station();
    let target = station();
    while (target === source) target = station();
    return { source, target, time: next(DAY) };
  });
}
