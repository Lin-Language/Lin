import { mix } from './check.ts';
import { int32, IntList } from './memory.ts';
import type { Timetable } from './timetable.ts';

/** The events `(T, i + 1)` entering another cell on `level`, one search for each. */
export function borderEvents(timetable: Timetable, cell: Int32Array, level: number): Int32Array {
  const { eventTrip, eventStation } = timetable;
  const found = new IntList();
  for (let e = 1; e < timetable.events; e++) {
    if (eventTrip[e] === eventTrip[e - 1] && cell[eventStation[e]!]! >> level !== cell[eventStation[e - 1]!]! >> level) {
      found.push(e);
    }
  }
  return found.toArray();
}

/** The transfers a level follows: those of rank `level` or more, with their packed targets and transfer numbers. */
export interface LevelTransfers {
  start: Int32Array;
  target: Int32Array;
  id: Int32Array;
  bits: number;
}

export function levelTransfers(previous: LevelTransfers, rank: Uint8Array, level: number): LevelTransfers {
  const { start, target, id, bits } = previous;
  let count = 0;
  for (let x = 0; x < id.length; x++) if (rank[id[x]!]! >= level) count++;
  const next: LevelTransfers = { start: int32(start.length), target: int32(count), id: int32(count), bits };
  let n = 0;
  for (let e = 0; e + 1 < start.length; e++) {
    for (let x = start[e]!, end = start[e + 1]!; x < end; x++) {
      const transfer = id[x]!;
      if (rank[transfer]! < level) continue;
      next.target[n] = target[x]!;
      next.id[n] = transfer;
      n++;
    }
    next.start[e + 1] = n;
  }
  return next;
}

/** The Trip-Based search within one cell, raising the rank of each transfer that leads out of it. */
export class RankSearch {
  private readonly timetable: Timetable;
  private readonly rank: Uint8Array;
  private readonly cell: Int32Array;
  private readonly reached: Uint16Array;
  private readonly lowered: Int32Array;
  private loweredCount = 0;
  private from = new Int32Array(1 << 16);
  private to = new Int32Array(1 << 16);
  private parent = new Int32Array(1 << 16);
  private transfer = new Int32Array(1 << 16);
  private marked = new Uint8Array(1 << 16);
  private size = 0;

  constructor(timetable: Timetable, cell: Int32Array, rank: Uint8Array) {
    this.timetable = timetable;
    this.cell = cell;
    this.rank = rank;
    this.reached = timetable.tripLength.slice();
    this.lowered = new Int32Array(timetable.trips);
  }

  /**
   * Searches the cell of `event` on `level` from that event to the end of its trip. `successor` is that of the level.
   */
  run(event: number, level: number, transfers: LevelTransfers, successor: Int32Array): void {
    const { eventStation, eventTrip, tripEvent } = this.timetable;
    const { cell } = this;
    const { start, target, id, bits } = transfers;
    const mask = (1 << bits) - 1;
    const reached = this.reached;
    const home = cell[eventStation[event]!]! >> level;
    const first = eventTrip[event]!;
    this.size = 0;
    this.enqueue(first, event - tripEvent[first]!, -1, -1);
    for (let segment = 0; segment < this.size; segment++) {
      const begin = this.from[segment]!;
      let end = this.to[segment]!;
      const leaves = cell[eventStation[begin]!]! >> level !== home ? begin : successor[begin]!;
      if (leaves < end) {
        this.leave(segment, level + 1);
        end = leaves;
      }
      for (let x = start[begin]!, last = start[end]!; x < last; x++) {
        const packed = target[x]!;
        const trip = packed >>> bits;
        const position = packed & mask;
        if (position < reached[trip]!) this.enqueue(trip, position, segment, id[x]!);
      }
    }
    this.reset();
  }

  private enqueue(trip: number, position: number, parent: number, transfer: number): void {
    const reached = this.reached;
    const end = reached[trip]!;
    if (position >= end) return;
    const t = this.timetable;
    const base = t.tripEvent[trip]!;
    if (this.size === this.from.length) this.grow();
    const segment = this.size++;
    this.from[segment] = base + position;
    this.to[segment] = base + end;
    this.parent[segment] = parent;
    this.transfer[segment] = transfer;
    this.marked[segment] = 0;
    const lineEnd = t.lineTrip[t.tripLine[trip]! + 1]!;
    for (let later = trip; later < lineEnd && reached[later]! > position; later++) {
      if (reached[later] === t.tripLength[later]) this.lowered[this.loweredCount++] = later;
      reached[later] = position;
    }
  }

  /** The queue starts small, since a search stays in its cell and each thread holds one. */
  private grow(): void {
    const doubled = (array: Int32Array) => {
      const grown = new Int32Array(array.length * 2);
      grown.set(array);
      return grown;
    };
    this.from = doubled(this.from);
    this.to = doubled(this.to);
    this.parent = doubled(this.parent);
    this.transfer = doubled(this.transfer);
    const marked = new Uint8Array(this.marked.length * 2);
    marked.set(this.marked);
    this.marked = marked;
  }

  private leave(segment: number, rank: number): void {
    for (let s = segment; s > 0 && !this.marked[s]; s = this.parent[s]!) {
      this.marked[s] = 1;
      this.rank[this.transfer[s]!] = rank;
    }
  }

  private reset(): void {
    const length = this.timetable.tripLength;
    for (let i = 0; i < this.loweredCount; i++) {
      const trip = this.lowered[i]!;
      this.reached[trip] = length[trip]!;
    }
    this.loweredCount = 0;
  }
}

export function ranksCheck(rank: Uint8Array): number {
  let hash = 0;
  for (const value of rank) hash = mix(hash, value);
  return hash;
}
