import { int32, uint32 } from './memory.ts';
import type { Timetable } from './timetable.ts';
import type { Transfers } from './transfers.ts';

export interface Overlays {
  levels: number;
  cell: Int32Array;
  /** `byLevel[l]` holds the transfers of rank `l` or more. */
  byLevel: Transfers[];
  /**
   * `successor[l * events + e]` is the first event after `e` on its trip whose cell on level `l` differs from that of
   * `e`, or the end of the trip.
   */
  successor: Int32Array;
}

/** The transfers of rank `level` or more, and their ranks. */
function ranked(previous: Transfers, ranks: Uint8Array, level: number) {
  let count = 0;
  for (let x = 0; x < ranks.length; x++) if (ranks[x]! >= level) count++;
  const start = new Int32Array(previous.start.length);
  const target = new Uint32Array(count);
  const kept = new Uint8Array(count);
  let next = 0;
  for (let e = 0; e + 1 < previous.start.length; e++) {
    for (let x = previous.start[e]!, end = previous.start[e + 1]!; x < end; x++) {
      if (ranks[x]! < level) continue;
      target[next] = previous.target[x]!;
      kept[next] = ranks[x]!;
      next++;
    }
    start[e + 1] = next;
  }
  return { transfers: { start, target, positionBits: previous.positionBits }, ranks: kept };
}

export function buildOverlays(
  timetable: Timetable,
  transfers: Transfers,
  rank: Uint8Array,
  cell: Int32Array,
  levels: number,
): Overlays {
  // Queries run a few per cent faster over a copy made now than over the array filled during preprocessing.
  const target = uint32(transfers.target.length);
  target.set(transfers.target);
  const byLevel: Transfers[] = [{ start: transfers.start, target, positionBits: transfers.positionBits }];
  let ranks = rank;
  for (let level = 1; level <= levels; level++) {
    const next = ranked(byLevel[level - 1]!, ranks, level);
    byLevel.push(next.transfers);
    ranks = next.ranks;
  }

  const { events } = timetable;
  // With no levels a query still splits, on level 0.
  const rows = Math.max(levels, 1);
  const successor = new Int32Array(rows * events);
  for (let level = 0; level < rows; level++) {
    successor.set(successors(timetable, cell, level), level * events);
  }
  return { levels, cell, byLevel, successor };
}

/** For each event the first later one on its trip in another cell on `level` than it, or the end of the trip. */
export function successors(timetable: Timetable, cell: Int32Array, level: number): Int32Array {
  const { events, eventTrip, eventStation, tripEvent } = timetable;
  const successor = int32(events);
  for (let e = events - 1; e >= 0; e--) {
    const next = e + 1;
    successor[e] =
      next === tripEvent[eventTrip[e]! + 1] || cell[eventStation[e]!]! >> level !== cell[eventStation[next]!]! >> level
        ? next
        : successor[next]!;
  }
  return successor;
}
