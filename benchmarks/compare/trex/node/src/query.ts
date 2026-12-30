import { SET_DOWN } from './feed.ts';
import { INF } from './memory.ts';
import type { Overlay, Overlays } from './overlays.ts';
import { earliestTrip, walkArrival } from './timetable.ts';
import type { Timetable } from './timetable.ts';

export interface Pair {
  arrival: number;
  trips: number;
}

export interface Leg {
  trip: number;
  /** The events boarded and left. */
  from: number;
  to: number;
}

/** Later than any time, and small enough to stay a machine integer. */
export const NEVER = 0x3fffffff;

interface Found extends Pair {
  segment: number;
  event: number;
}

/** For each station the lines that set down there, each with one past the last position at which they do. */
interface Alightings {
  start: Int32Array;
  line: Int32Array;
  limit: Int32Array;
}

const built = new WeakMap<Timetable, Alightings>();

function alightings(timetable: Timetable): Alightings {
  let found = built.get(timetable);
  if (found) return found;
  const { stations, lines, lineTrip, tripEvent, eventStation, eventFlags } = timetable;
  const start = new Int32Array(stations + 1);
  const forEachCall = (visit: (station: number, line: number, position: number) => void) => {
    for (let l = 0; l < lines; l++) {
      const first = tripEvent[lineTrip[l]!]!;
      for (let e = first, end = tripEvent[lineTrip[l]! + 1]!; e < end; e++) {
        if (eventFlags[e]! & SET_DOWN) visit(eventStation[e]!, l, e - first);
      }
    }
  };
  forEachCall(station => start[station + 1]!++);
  for (let s = 0; s < stations; s++) start[s + 1]! += start[s]!;
  const line = new Int32Array(start[stations]!);
  const limit = new Int32Array(start[stations]!);
  const fill = start.slice(0, stations);
  forEachCall((station, l, position) => {
    const k = fill[station]!++;
    line[k] = l;
    limit[k] = position + 1;
  });
  built.set(timetable, (found = { start, line, limit }));
  return found;
}

/** What both algorithms share: the reached index, the walks to the target and the pairs found. */
export class Search {
  protected readonly timetable: Timetable;
  protected readonly reached: Uint16Array;
  /** For each station, 1 + the walk from it to the target, -1 for the target itself, else 0. */
  protected readonly toTarget: Int32Array;
  protected readonly parent: Int32Array;
  protected readonly from: Int32Array;
  protected readonly to: Int32Array;
  private readonly alightings: Alightings;
  /**
   * For each line, one past the last position from which the target can be reached, else 0. Segments of other lines
   * need no target check.
   */
  private readonly lineLimit: Int32Array;
  protected target = 0;
  protected best = NEVER;
  protected bestSegment = -1;
  protected bestEvent = -1;
  private readonly found: Found[] = [];
  private count = 0;

  constructor(timetable: Timetable) {
    this.timetable = timetable;
    this.reached = new Uint16Array(timetable.trips);
    this.toTarget = new Int32Array(timetable.stations);
    this.alightings = alightings(timetable);
    this.lineLimit = new Int32Array(timetable.lines);
    this.from = new Int32Array(timetable.events);
    this.to = new Int32Array(timetable.events);
    this.parent = new Int32Array(timetable.events);
  }

  /** The pairs of the last query, by ascending number of trips. */
  get pairs(): readonly Pair[] {
    return this.found.slice(0, this.count);
  }

  get pairCount(): number {
    return this.count;
  }

  pair(i: number): Pair {
    return this.found[i]!;
  }

  protected begin(source: number, target: number, time: number): void {
    const t = this.timetable;
    this.reached.set(t.tripLength);
    this.best = NEVER;
    this.count = 0;
    this.markTarget(target);
    for (let w = t.walkStart[source]!; w < t.walkStart[source + 1]!; w++) {
      if (t.walkTo[w] !== target) continue;
      const arrival = walkArrival(t, w, time);
      if (arrival < this.best) {
        this.best = arrival;
        this.bestSegment = -1;
        this.bestEvent = -1;
        this.record(0);
      }
    }
  }

  /** Marks the stations from which the target is reached, and their lines, until `end`. */
  protected markTarget(target: number): void {
    const t = this.timetable;
    this.target = target;
    this.toTarget[target] = -1;
    this.limitLines(target);
    for (let k = t.intoStart[target]!; k < t.intoStart[target + 1]!; k++) {
      const walk = t.intoWalk[k]!;
      this.toTarget[t.walkFrom[walk]!] = walk + 1;
      this.limitLines(t.walkFrom[walk]!);
    }
  }

  protected end(): void {
    const t = this.timetable;
    this.clearStation(this.target);
    for (let k = t.intoStart[this.target]!; k < t.intoStart[this.target + 1]!; k++) {
      this.clearStation(t.walkFrom[t.intoWalk[k]!]!);
    }
  }

  private limitLines(station: number): void {
    const { start, line, limit } = this.alightings;
    for (let k = start[station]!; k < start[station + 1]!; k++) {
      const l = line[k]!;
      if (limit[k]! > this.lineLimit[l]!) this.lineLimit[l] = limit[k]!;
    }
  }

  private clearStation(station: number): void {
    const { start, line } = this.alightings;
    this.toTarget[station] = 0;
    for (let k = start[station]!; k < start[station + 1]!; k++) this.lineLimit[line[k]!] = 0;
  }

  protected record(trips: number): void {
    let pair = this.found[this.count];
    if (!pair) this.found[this.count] = pair = { arrival: 0, trips: 0, segment: 0, event: 0 };
    pair.arrival = this.best;
    pair.trips = trips;
    pair.segment = this.bestSegment;
    pair.event = this.bestEvent;
    this.count++;
  }

  /** Offers every set-down of a segment as the last one of a journey. */
  protected reachTarget(segment: number): void {
    const { eventArrival, eventStation, eventFlags, eventTrip, tripLine, tripEvent } = this.timetable;
    const toTarget = this.toTarget;
    const first = this.from[segment]!;
    const trip = eventTrip[first]!;
    const limit = this.lineLimit[tripLine[trip]!]!;
    if (limit === 0) return;
    let end = tripEvent[trip]! + limit;
    if (end > this.to[segment]!) end = this.to[segment]!;
    for (let e = first; e < end; e++) {
      let arrival = eventArrival[e]!;
      if (arrival >= this.best) return;
      const walk = toTarget[eventStation[e]!]!;
      if (walk === 0 || !(eventFlags[e]! & SET_DOWN)) continue;
      if (walk > 0) arrival = walkArrival(this.timetable, walk - 1, arrival);
      if (arrival < this.best) {
        this.best = arrival;
        this.bestSegment = segment;
        this.bestEvent = e;
      }
    }
  }

  /** The trips of the `i`th pair of the last query. */
  legs(i: number): Leg[] {
    const pair = this.found[i]!;
    const { eventTrip } = this.timetable;
    const legs: Leg[] = [];
    let segment = pair.segment;
    let alight = pair.event;
    while (segment >= 0) {
      const boarding = this.boardingOf(segment);
      legs.push({ trip: eventTrip[boarding]!, from: boarding, to: alight });
      segment = this.parent[segment]!;
      if (segment >= 0) alight = this.transferEvent(segment, boarding);
    }
    return legs.reverse();
  }

  /** The event of a segment whose transfers lead to `boarding`. */
  private transferEvent(segment: number, boarding: number): number {
    const t = this.timetable;
    const trip = t.eventTrip[boarding]!;
    const position = boarding - t.tripEvent[trip]! + 1;
    for (let e = this.from[segment]!; e < this.to[segment]!; e++) {
      const overlay = this.transfersOf(segment);
      const wanted = ((trip << overlay.bits) | position) >>> 0;
      for (let x = overlay.start[e]!; x < overlay.start[e + 1]!; x++) {
        if (overlay.target[x] === wanted) return e;
      }
    }
    throw new Error('no transfer leads to the next trip');
  }

  /** The event at which the trip of a segment was boarded. */
  protected boardingOf(segment: number): number {
    return this.from[segment]! - 1;
  }

  protected transfersOf(_segment: number): Overlay {
    throw new Error('not implemented');
  }
}

/** Trip-Based routing: follows every transfer. */
export class TripBasedQuery extends Search {
  private readonly transfers: Overlay;
  private size = 0;

  constructor(timetable: Timetable, transfers: Overlay) {
    super(timetable);
    this.transfers = transfers;
  }

  protected override transfersOf(): Overlay {
    return this.transfers;
  }

  run(source: number, target: number, time: number): void {
    const t = this.timetable;
    this.begin(source, target, time);
    this.size = 0;
    this.board(source, time);
    for (let w = t.walkStart[source]!; w < t.walkStart[source + 1]!; w++) {
      const walked = walkArrival(t, w, time);
      if (walked < INF) {
        const to = t.walkTo[w]!;
        this.board(to, walked + t.change[to]!);
      }
    }

    const { eventArrival } = t;
    const { start, target: targets, bits } = this.transfers;
    const mask = (1 << bits) - 1;
    const { from, to, reached } = this;
    let roundStart = 0;
    for (let trips = 1; roundStart < this.size; trips++) {
      const roundEnd = this.size;
      const before = this.best;
      for (let segment = roundStart; segment < roundEnd; segment++) this.reachTarget(segment);
      if (this.best < before) this.record(trips);
      const best = this.best;
      for (let segment = roundStart; segment < roundEnd; segment++) {
        const first = from[segment]!;
        let end = to[segment]!;
        while (end > first && eventArrival[end - 1]! >= best) end--;
        for (let x = start[first]!, last = start[end]!; x < last; x++) {
          const packed = targets[x]!;
          const trip = packed >>> bits;
          const position = packed & mask;
          if (position < reached[trip]!) this.enqueue(trip, position, segment);
        }
      }
      roundStart = roundEnd;
    }
    this.end();
  }

  private board(station: number, ready: number): void {
    const t = this.timetable;
    for (let k = t.boardingStart[station]!, end = t.boardingStart[station + 1]!; k < end; k++) {
      const position = t.boardingPosition[k]!;
      const trip = earliestTrip(t, t.boardingLine[k]!, position, ready);
      if (trip >= 0 && position + 1 < this.reached[trip]!) this.enqueue(trip, position + 1, -1);
    }
  }

  private enqueue(trip: number, position: number, parent: number): void {
    const t = this.timetable;
    const reached = this.reached;
    const base = t.tripEvent[trip]!;
    const segment = this.size++;
    this.from[segment] = base + position;
    this.to[segment] = base + reached[trip]!;
    this.parent[segment] = parent;
    const lineEnd = t.lineTrip[t.tripLine[trip]! + 1]!;
    for (let later = trip; later < lineEnd && reached[later]! > position; later++) reached[later] = position;
  }
}

/** T-REX: follows from each cell only the transfers ranked high enough to matter there. */
export class TrexQuery extends Search {
  private readonly overlays: Overlays;
  private readonly level: Uint8Array;
  private readonly inTargetCell: Int32Array;
  private readonly boarding: Int32Array;
  private targetCellSize = 0;
  private size = 0;
  private readonly pendingFrom: Int32Array;
  private readonly pendingTo: Int32Array;
  private readonly pendingParent: Int32Array;
  private pending = 0;
  private sourceCell = 0;
  private targetCell = 0;

  constructor(timetable: Timetable, overlays: Overlays) {
    super(timetable);
    this.overlays = overlays;
    this.level = new Uint8Array(timetable.events);
    this.inTargetCell = new Int32Array(timetable.events);
    this.boarding = new Int32Array(timetable.events);
    this.pendingFrom = new Int32Array(timetable.events);
    this.pendingTo = new Int32Array(timetable.events);
    this.pendingParent = new Int32Array(timetable.events);
  }

  protected override transfersOf(segment: number): Overlay {
    return this.overlays.byLevel[this.level[segment]!]!;
  }

  run(source: number, target: number, time: number): void {
    const t = this.timetable;
    const { cell, byLevel } = this.overlays;
    this.begin(source, target, time);
    this.sourceCell = cell[source]!;
    this.targetCell = cell[target]!;
    this.size = 0;
    this.pending = 0;
    this.targetCellSize = 0;
    this.board(source, time);
    for (let w = t.walkStart[source]!; w < t.walkStart[source + 1]!; w++) {
      const walked = walkArrival(t, w, time);
      if (walked < INF) {
        const to = t.walkTo[w]!;
        this.board(to, walked + t.change[to]!);
      }
    }

    const { eventArrival } = t;
    const { from, to, level, reached, inTargetCell } = this;
    let roundStart = 0;
    let targetStart = 0;
    for (let trips = 1; this.pending > 0; trips++) {
      this.split();
      const roundEnd = this.size;
      const before = this.best;
      for (let i = targetStart; i < this.targetCellSize; i++) this.reachTarget(inTargetCell[i]!);
      targetStart = this.targetCellSize;
      if (this.best < before) this.record(trips);
      const best = this.best;
      for (let segment = roundStart; segment < roundEnd; segment++) {
        const first = from[segment]!;
        if (eventArrival[first]! >= best) continue;
        const overlay = byLevel[level[segment]!]!;
        const { start, target: targets, bits } = overlay;
        const mask = (1 << bits) - 1;
        for (let x = start[first]!, last = start[to[segment]!]!; x < last; x++) {
          const packed = targets[x]!;
          const trip = packed >>> bits;
          const position = packed & mask;
          if (position < reached[trip]!) this.enqueue(trip, position, segment);
        }
      }
      roundStart = roundEnd;
    }
    this.end();
  }

  protected override boardingOf(segment: number): number {
    return this.boarding[segment]!;
  }

  /** Cuts the enqueued segments at cell boundaries, so that each has one level for its transfers. */
  private split(): void {
    const { eventStation, events } = this.timetable;
    const { cell, successor } = this.overlays;
    const { sourceCell, targetCell } = this;
    for (let i = 0; i < this.pending; i++) {
      let start = this.pendingFrom[i]!;
      const end = this.pendingTo[i]!;
      const parent = this.pendingParent[i]!;
      const boarding = start - 1;
      do {
        const here = cell[eventStation[start]!]!;
        const fromSource = 32 - Math.clz32(here ^ sourceCell);
        const fromTarget = 32 - Math.clz32(here ^ targetCell);
        const level = fromSource < fromTarget ? fromSource : fromTarget;
        let next = successor[(level > 0 ? level - 1 : 0) * events + start]!;
        if (next > end) next = end;
        const segment = this.size++;
        this.from[segment] = start;
        this.to[segment] = next;
        this.parent[segment] = parent;
        this.level[segment] = level;
        this.boarding[segment] = boarding;
        if (here === targetCell) this.inTargetCell[this.targetCellSize++] = segment;
        start = next;
      } while (start < end);
    }
    this.pending = 0;
  }

  private board(station: number, ready: number): void {
    const t = this.timetable;
    for (let k = t.boardingStart[station]!, end = t.boardingStart[station + 1]!; k < end; k++) {
      const position = t.boardingPosition[k]!;
      const trip = earliestTrip(t, t.boardingLine[k]!, position, ready);
      if (trip >= 0 && position + 1 < this.reached[trip]!) this.enqueue(trip, position + 1, -1);
    }
  }

  private enqueue(trip: number, position: number, parent: number): void {
    const t = this.timetable;
    const reached = this.reached;
    const base = t.tripEvent[trip]!;
    const i = this.pending++;
    this.pendingFrom[i] = base + position;
    this.pendingTo[i] = base + reached[trip]!;
    this.pendingParent[i] = parent;
    const lineEnd = t.lineTrip[t.tripLine[trip]! + 1]!;
    for (let later = trip; later < lineEnd && reached[later]! > position; later++) reached[later] = position;
  }
}
