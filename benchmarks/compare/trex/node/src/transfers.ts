import { mix } from './check.ts';
import { PICK_UP, SET_DOWN } from './feed.ts';
import { DAY, INF, int32, IntList, uint32 } from './memory.ts';
import { earliestTrip, longestTrip, walkArrival } from './timetable.ts';
import type { Timetable } from './timetable.ts';

/**
 * Transfers by the event they leave from: those of event `e` are `start[e]` to `start[e + 1]`. A target packs the trip
 * boarded above the position after boarding, `positionBits` wide, so that following a transfer reads one array.
 */
export interface Transfers {
  start: Int32Array;
  target: Uint32Array;
  positionBits: number;
}

/**
 * To sort candidates by departure, keeping their order among equals, each is keyed by its departure (counted from the
 * start of `D - 1`) above its index. A small integer holds indices of this many bits; more candidates take doubles.
 */
const INDEX_BITS = 12;
const INDEX_LIMIT = 1 << INDEX_BITS;
const WIDE_INDEX_LIMIT = 2 ** 28;

export class TransferBuilder {
  private readonly timetable: Timetable;
  private readonly present: Int32Array;
  private readonly ready: Int32Array;
  private readonly touched: Int32Array;
  private touchedCount = 0;
  private readonly candidates = new IntList();
  private readonly candidateStart: Int32Array;
  private keep = new Uint8Array(1024);
  private keys = new Int32Array(1024);
  private unsorted = new Int32Array(1024);
  private wide = new Float64Array(0);
  generated = 0;

  constructor(timetable: Timetable) {
    this.timetable = timetable;
    this.present = new Int32Array(timetable.stations).fill(INF);
    this.ready = new Int32Array(timetable.stations).fill(INF);
    this.touched = new Int32Array(timetable.stations);
    this.candidateStart = new Int32Array(longestTrip(timetable) + 1);
  }

  /** Appends the transfers of trip `a` to `out` and writes the number from each of its events to `counts`. */
  trip(a: number, out: IntList, counts: Int32Array): void {
    this.generate(a);
    this.reduce(a);
    const { tripEvent } = this.timetable;
    const first = tripEvent[a]!;
    const length = tripEvent[a + 1]! - first;
    const candidates = this.candidates.data;
    for (let j = 1; j < length; j++) {
      let count = 0;
      for (let c = this.candidateStart[j]!; c < this.candidateStart[j + 1]!; c++) {
        if (this.keep[c]) {
          out.push(candidates[c]!);
          count++;
        }
      }
      counts[first + j] = count;
    }
  }

  private generate(a: number): void {
    const t = this.timetable;
    const { tripEvent, eventStation, eventArrival, eventFlags, change, walkStart, walkTo } = t;
    const first = tripEvent[a]!;
    const length = tripEvent[a + 1]! - first;
    this.candidates.length = 0;
    for (let j = 1; j < length; j++) {
      this.candidateStart[j] = this.candidates.length;
      const event = first + j;
      if (!(eventFlags[event]! & SET_DOWN)) continue;
      const station = eventStation[event]!;
      const arrival = eventArrival[event]!;
      this.board(a, j, station, arrival + change[station]!);
      for (let w = walkStart[station]!; w < walkStart[station + 1]!; w++) {
        const walked = walkArrival(t, w, arrival);
        if (walked < INF) {
          const to = walkTo[w]!;
          this.board(a, j, to, walked + change[to]!);
        }
      }
      this.sortByDeparture(this.candidateStart[j]!);
    }
    this.candidateStart[length] = this.candidates.length;
    this.generated += this.candidates.length;
  }

  /** Orders the candidates from `from` on by departure, keeping the order generated among equals. */
  private sortByDeparture(from: number): void {
    const count = this.candidates.length - from;
    if (count < 2) return;
    if (this.unsorted.length < count) {
      this.keys = new Int32Array(count * 2);
      this.unsorted = new Int32Array(count * 2);
    }
    const { keys, unsorted } = this;
    const candidates = this.candidates.data;
    const departure = this.timetable.eventDeparture;
    if (count > INDEX_LIMIT) {
      this.sortWide(from, count);
      return;
    }
    for (let i = 0; i < count; i++) {
      const boarding = candidates[from + i]!;
      unsorted[i] = boarding;
      keys[i] = ((departure[boarding]! + DAY) << INDEX_BITS) | i;
    }
    keys.subarray(0, count).sort();
    for (let i = 0; i < count; i++) candidates[from + i] = unsorted[keys[i]! & (INDEX_LIMIT - 1)]!;
  }

  /** The same order for more candidates than a small integer can index. */
  private sortWide(from: number, count: number): void {
    if (this.wide.length < count) this.wide = new Float64Array(count * 2);
    const { wide, unsorted } = this;
    const candidates = this.candidates.data;
    const departure = this.timetable.eventDeparture;
    for (let i = 0; i < count; i++) {
      const boarding = candidates[from + i]!;
      unsorted[i] = boarding;
      wide[i] = departure[boarding]! * WIDE_INDEX_LIMIT + i;
    }
    wide.subarray(0, count).sort();
    for (let i = 0; i < count; i++) {
      const key = wide[i]!;
      candidates[from + i] = unsorted[key - Math.floor(key / WIDE_INDEX_LIMIT) * WIDE_INDEX_LIMIT]!;
    }
  }

  /** The candidates from position `j` of trip `a` to the lines of `station`. */
  private board(a: number, j: number, station: number, ready: number): void {
    const t = this.timetable;
    const { tripEvent, eventStation, eventArrival, eventDeparture, eventFlags, boardingLine, boardingPosition } = t;
    const lineA = t.tripLine[a]!;
    const previous = tripEvent[a]! + j - 1;
    const previousStation = eventStation[previous]!;
    // Where one can walk both away from a station and back, riding out of it and back is a way to walk again.
    const walkable =
      t.walkStart[previousStation + 1]! > t.walkStart[previousStation]! &&
      t.intoStart[previousStation + 1]! > t.intoStart[previousStation]!;
    const uTurnReady =
      !walkable && eventFlags[previous]! & SET_DOWN ? eventArrival[previous]! + t.change[previousStation]! : INF;
    for (let k = t.boardingStart[station]!, end = t.boardingStart[station + 1]!; k < end; k++) {
      const line = boardingLine[k]!;
      const i = boardingPosition[k]!;
      const b = earliestTrip(t, line, i, ready);
      if (b < 0 || (line === lineA && b >= a && i >= j)) continue;
      const boarding = tripEvent[b]! + i;
      const next = boarding + 1;
      if (eventStation[next] === previousStation && eventFlags[next]! & PICK_UP && uTurnReady <= eventDeparture[next]!) {
        continue;
      }
      this.candidates.push(boarding);
    }
  }

  private reduce(a: number): void {
    const t = this.timetable;
    const { tripEvent, eventTrip, eventStation, eventArrival, eventFlags } = t;
    const first = tripEvent[a]!;
    const length = tripEvent[a + 1]! - first;
    const candidates = this.candidates.data;
    if (this.keep.length < this.candidates.length) this.keep = new Uint8Array(this.candidates.length * 2);
    for (let j = length - 1; j >= 1; j--) {
      const event = first + j;
      if (!(eventFlags[event]! & SET_DOWN)) continue;
      this.mark(eventStation[event]!, eventArrival[event]!);
      for (let c = this.candidateStart[j]!; c < this.candidateStart[j + 1]!; c++) {
        const boarding = candidates[c]!;
        const end = tripEvent[eventTrip[boarding]! + 1]!;
        let improved = 0;
        for (let e = boarding + 1; e < end; e++) {
          if (eventFlags[e]! & SET_DOWN) improved |= this.mark(eventStation[e]!, eventArrival[e]!);
        }
        this.keep[c] = improved;
      }
    }
    for (let i = 0; i < this.touchedCount; i++) {
      const station = this.touched[i]!;
      this.present[station] = INF;
      this.ready[station] = INF;
    }
    this.touchedCount = 0;
  }

  /** Lowers the times reachable by alighting at `station` at `time`; 1 if any got smaller. */
  private mark(station: number, time: number): number {
    const t = this.timetable;
    let improved = this.lower(station, time, time + t.change[station]!);
    for (let w = t.walkStart[station]!, end = t.walkStart[station + 1]!; w < end; w++) {
      const to = t.walkTo[w]!;
      const soonest = time + t.walkShortest[w]!;
      if (soonest >= this.present[to]! && soonest + t.change[to]! >= this.ready[to]!) continue;
      const walked = walkArrival(t, w, time);
      if (walked < INF) {
        improved |= this.lower(to, walked, walked + t.change[to]!);
      }
    }
    return improved;
  }

  private lower(station: number, present: number, ready: number): number {
    let improved = 0;
    if (present < this.present[station]!) {
      if (this.present[station] === INF && this.ready[station] === INF) this.touched[this.touchedCount++] = station;
      this.present[station] = present;
      improved = 1;
    }
    if (ready < this.ready[station]!) {
      this.ready[station] = ready;
      improved = 1;
    }
    return improved;
  }
}

/**
 * Joins the chunks of boarding events, in trip order, into one packed adjacency array. `counts` holds the transfers
 * from each event. The chunks are emptied as they are read.
 */
export function joinTransfers(timetable: Timetable, counts: Int32Array, chunks: Int32Array[]): Transfers {
  const { eventTrip, tripEvent, trips } = timetable;
  const positionBits = 32 - Math.clz32(longestTrip(timetable));
  if (trips > 2 ** (32 - positionBits)) throw new Error('timetable too large to pack a transfer into 32 bits');
  const events = counts.length;
  const start = int32(events + 1);
  let total = 0;
  for (let e = 0; e < events; e++) start[e + 1] = total += counts[e]!;
  if (total >= 2 ** 31) throw new Error(`too many transfers: ${total}`);
  const target = uint32(total);
  let x = 0;
  for (let c = 0; c < chunks.length; c++) {
    for (const boarding of chunks[c]!) {
      const trip = eventTrip[boarding]!;
      target[x++] = (trip << positionBits) | (boarding - tripEvent[trip]! + 1);
    }
    chunks[c] = new Int32Array(0);
  }
  return { start, target, positionBits };
}

export function transfersCheck({ tripEvent }: Timetable, { start, target, positionBits }: Transfers): number {
  const mask = (1 << positionBits) - 1;
  let hash = 0;
  for (let e = 0; e + 1 < start.length; e++) {
    for (let x = start[e]!; x < start[e + 1]!; x++) {
      const boarding = tripEvent[target[x]! >>> positionBits]! + (target[x]! & mask) - 1;
      hash = mix(mix(hash, e), boarding);
    }
  }
  return hash;
}
