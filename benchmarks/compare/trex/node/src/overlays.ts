import { int32 } from './memory.ts';
import type { Timetable } from './timetable.ts';
import type { Transfers } from './transfers.ts';

/**
 * The transfers from each event. A target packs the trip boarded above the first position scanned on it, so that
 * following a transfer reads one array; `bits` is the width of the position.
 */
export interface Overlay {
  start: Int32Array;
  target: Uint32Array;
  bits: number;
}

export interface Overlays {
  levels: number;
  cell: Int32Array;
  /** `byLevel[l]` holds the transfers of rank `l` or more. */
  byLevel: Overlay[];
  /**
   * `successor[l * events + e]` is the first event after `e` on its trip whose cell on level `l` differs from that of
   * `e`, or the end of the trip.
   */
  successor: Int32Array;
}

export function fullOverlay(timetable: Timetable, { start, to }: Transfers): Overlay {
  const { eventTrip, tripEvent, trips } = timetable;
  let longest = 0;
  for (const length of timetable.tripLength) if (length > longest) longest = length;
  const bits = 32 - Math.clz32(longest);
  if (trips > 2 ** (32 - bits)) throw new Error('timetable too large to pack a transfer into 32 bits');
  const target = new Uint32Array(new SharedArrayBuffer(to.length * 4));
  for (let x = 0; x < to.length; x++) {
    const boarding = to[x]!;
    const trip = eventTrip[boarding]!;
    target[x] = (trip << bits) | (boarding - tripEvent[trip]! + 1);
  }
  return { start, target, bits };
}

/** The transfers of rank `level` or more, and their ranks. */
function filterOverlay(previous: Overlay, ranks: Uint8Array, level: number) {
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
  return { overlay: { start, target, bits: previous.bits }, ranks: kept };
}

export function buildOverlays(
  timetable: Timetable,
  full: Overlay,
  rank: Uint8Array,
  cell: Int32Array,
  levels: number,
): Overlays {
  const byLevel = [full];
  let ranks = rank;
  for (let level = 1; level <= levels; level++) {
    const next = filterOverlay(byLevel[level - 1]!, ranks, level);
    byLevel.push(next.overlay);
    ranks = next.ranks;
  }

  const { events } = timetable;
  const successor = new Int32Array(Math.max(levels, 1) * events);
  for (let level = 0; level < Math.max(levels, 1); level++) {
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
