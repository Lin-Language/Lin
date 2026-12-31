import { CellSegments } from './cells.ts';
import { INF } from './memory.ts';
import type { Overlays } from './overlays.ts';
import { Segments } from './segments.ts';
import { NEVER, TargetSearch } from './target.ts';
import { earliestTrip, walkArrival, walkBetween } from './timetable.ts';
import type { Timetable } from './timetable.ts';
import type { Transfers } from './transfers.ts';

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

interface Found extends Pair {
  segment: number;
  event: number;
}

/** A query `(source, target, time)`: what Trip-Based routing and T-REX share. */
abstract class ArrivalQuery extends TargetSearch {
  /** `reached[trip]` is the first position already scanned, at first the trip's length. */
  protected readonly reached: Uint16Array;
  private readonly found: Found[] = [];
  private count = 0;

  constructor(timetable: Timetable) {
    super(timetable);
    this.reached = new Uint16Array(timetable.trips);
  }

  abstract run(source: number, target: number, time: number): void;

  /** The pairs of the last query, by ascending number of trips. */
  get pairs(): readonly Pair[] {
    return this.found.slice(0, this.count);
  }

  /** The trips of the `i`th pair of the last query. */
  legs(i: number): Leg[] {
    const { eventTrip } = this.timetable;
    const { parent } = this.journeySegments();
    const legs: Leg[] = [];
    let { segment, event: alight } = this.found[i]!;
    while (segment >= 0) {
      const boarding = this.boardingOf(segment);
      legs.push({ trip: eventTrip[boarding]!, from: boarding, to: alight });
      segment = parent[segment]!;
      if (segment >= 0) alight = this.transferEvent(segment, boarding);
    }
    return legs.reverse();
  }

  /** The segments the parents of a journey are read from. */
  protected abstract journeySegments(): Segments;
  protected abstract boardingOf(segment: number): number;
  protected abstract transfersOf(segment: number): Transfers;

  /** Forgets the last query and takes round 0, a walk from the source to the target. */
  protected start(source: number, target: number, time: number): void {
    this.reached.set(this.timetable.tripLength);
    this.best = NEVER;
    this.count = 0;
    this.aimAt(target);
    const walk = walkBetween(this.timetable, source, target);
    if (walk < 0) return;
    const arrival = walkArrival(this.timetable, walk, time);
    if (arrival < this.best) {
      this.best = arrival;
      this.bestSegment = -1;
      this.bestEvent = -1;
      this.record(0);
    }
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

  /** Boards at the source, and at each station that can be walked to from it. */
  protected boardFrom(source: number, time: number, queue: Segments): void {
    const t = this.timetable;
    this.board(source, time, queue);
    for (let w = t.walkStart[source]!; w < t.walkStart[source + 1]!; w++) {
      const walked = walkArrival(t, w, time);
      if (walked >= INF) continue;
      const to = t.walkTo[w]!;
      this.board(to, walked + t.change[to]!, queue);
    }
  }

  /** Enqueues what the transfers of the events `[first, end)` lead to and has not been scanned. */
  protected follow(transfers: Transfers, first: number, end: number, parent: number, queue: Segments): void {
    const { start, target, positionBits } = transfers;
    const mask = (1 << positionBits) - 1;
    const reached = this.reached;
    for (let x = start[first]!, last = start[end]!; x < last; x++) {
      const packed = target[x]!;
      const trip = packed >>> positionBits;
      const position = packed & mask;
      if (position < reached[trip]!) this.enqueue(trip, position, parent, queue);
    }
  }

  private board(station: number, ready: number, queue: Segments): void {
    const t = this.timetable;
    for (let k = t.boardingStart[station]!, end = t.boardingStart[station + 1]!; k < end; k++) {
      const position = t.boardingPosition[k]!;
      const trip = earliestTrip(t, t.boardingLine[k]!, position, ready);
      if (trip >= 0 && position + 1 < this.reached[trip]!) this.enqueue(trip, position + 1, -1, queue);
    }
  }

  /** Queues the unscanned part of a trip from `position`, and marks it on this and the later trips of its line. */
  private enqueue(trip: number, position: number, parent: number, queue: Segments): void {
    const t = this.timetable;
    const reached = this.reached;
    const first = t.tripEvent[trip]!;
    queue.push(first + position, first + reached[trip]!, parent);
    const lineEnd = t.lineTrip[t.tripLine[trip]! + 1]!;
    for (let later = trip; later < lineEnd && reached[later]! > position; later++) reached[later] = position;
  }

  /** The event of a segment whose transfers lead to `boarding`. */
  private transferEvent(segment: number, boarding: number): number {
    const t = this.timetable;
    const { from, to } = this.journeySegments();
    const { start, target, positionBits } = this.transfersOf(segment);
    const trip = t.eventTrip[boarding]!;
    const wanted = ((trip << positionBits) | (boarding - t.tripEvent[trip]! + 1)) >>> 0;
    for (let e = from[segment]!; e < to[segment]!; e++) {
      for (let x = start[e]!; x < start[e + 1]!; x++) {
        if (target[x] === wanted) return e;
      }
    }
    throw new Error('no transfer leads to the next trip');
  }
}

/** Trip-Based routing: follows every transfer. */
export class TripBasedQuery extends ArrivalQuery {
  private readonly transfers: Transfers;
  private readonly queue: Segments;

  constructor(timetable: Timetable, transfers: Transfers) {
    super(timetable);
    this.transfers = transfers;
    this.queue = new Segments(timetable.events);
  }

  run(source: number, target: number, time: number): void {
    const { queue, transfers } = this;
    const { from, to } = queue;
    this.start(source, target, time);
    queue.length = 0;
    this.boardFrom(source, time, queue);
    let first = 0;
    for (let trips = 1; first < queue.length; trips++) {
      const end = queue.length;
      const previous = this.best;
      for (let s = first; s < end; s++) this.scan(s, from[s]!, to[s]!);
      if (this.best < previous) this.record(trips);
      const best = this.best;
      for (let s = first; s < end; s++) {
        this.follow(transfers, from[s]!, this.before(best, from[s]!, to[s]!), s, queue);
      }
      first = end;
    }
    this.forgetTarget();
  }

  protected journeySegments(): Segments {
    return this.queue;
  }

  protected boardingOf(segment: number): number {
    return this.queue.from[segment]! - 1;
  }

  protected transfersOf(): Transfers {
    return this.transfers;
  }
}

/** T-REX: follows from each cell only the transfers ranked high enough to matter there. */
export class TrexQuery extends ArrivalQuery {
  private readonly overlays: Overlays;
  /** The segments of the next round, before they are split at cell boundaries. */
  private readonly pending: Segments;
  private readonly queue: CellSegments;

  constructor(timetable: Timetable, overlays: Overlays) {
    super(timetable);
    this.overlays = overlays;
    this.pending = new Segments(timetable.events);
    this.queue = new CellSegments(timetable, overlays);
  }

  run(source: number, target: number, time: number): void {
    const { eventArrival } = this.timetable;
    const { byLevel } = this.overlays;
    const { queue, pending } = this;
    const { from, to, level, inTargetCell } = queue;
    this.start(source, target, time);
    queue.between(source, target);
    queue.clear();
    pending.length = 0;
    this.boardFrom(source, time, pending);
    let first = 0;
    let firstInTargetCell = 0;
    for (let trips = 1; pending.length > 0; trips++) {
      queue.split(pending);
      const end = queue.length;
      const previous = this.best;
      for (let i = firstInTargetCell; i < queue.inTargetCellLength; i++) {
        const s = inTargetCell[i]!;
        this.scan(s, from[s]!, to[s]!);
      }
      firstInTargetCell = queue.inTargetCellLength;
      if (this.best < previous) this.record(trips);
      const best = this.best;
      for (let s = first; s < end; s++) {
        // Lazy target pruning looks at the first event only.
        if (eventArrival[from[s]!]! < best) this.follow(byLevel[level[s]!]!, from[s]!, to[s]!, s, pending);
      }
      first = end;
    }
    this.forgetTarget();
  }

  protected journeySegments(): Segments {
    return this.queue;
  }

  protected boardingOf(segment: number): number {
    return this.queue.boarding[segment]!;
  }

  protected transfersOf(segment: number): Transfers {
    return this.overlays.byLevel[this.queue.level[segment]!]!;
  }
}
