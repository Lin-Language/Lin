import { CellSegments } from './cells.ts';
import { INF, IntList } from './memory.ts';
import type { Overlays } from './overlays.ts';
import { COLUMNS, ReachedTable } from './reached.ts';
import { Segments } from './segments.ts';
import { NEVER, TargetSearch } from './target.ts';
import { earliestTrip, latestWalkStart, walkArrival, walkBetween } from './timetable.ts';
import type { Timetable } from './timetable.ts';
import type { Transfers } from './transfers.ts';

export interface Triple {
  departure: number;
  arrival: number;
  trips: number;
}

/** A boarding's key for sorting is its departure above its number, so this exceeds the number of boardings. */
const BOARDINGS = 2 ** 24;

/**
 * A range query `(source, target, from, to)`. Boardings are grouped by departure and taken latest first, each group
 * running the rounds of a query on what the groups before it have scanned and found.
 */
abstract class RangeQuery extends TargetSearch {
  protected readonly reached: ReachedTable;
  /** `bestWithin[n]`: the best arrival with at most `n` trips so far. */
  private bestWithin = new Int32Array(COLUMNS);

  private readonly boardingTrip = new IntList();
  private readonly boardingPosition = new IntList();
  private readonly boardingDeparture = new IntList();
  private order = new Float64Array(1024);

  private readonly departures = new IntList();
  private readonly arrivals = new IntList();
  private readonly tripCounts = new IntList();

  constructor(timetable: Timetable) {
    super(timetable);
    this.reached = new ReachedTable(timetable);
  }

  /** The triples of the last query: by departure descending, then trips ascending. */
  get triples(): Triple[] {
    return Array.from({ length: this.departures.length }, (_, i) => ({
      departure: this.departures.data[i]!,
      arrival: this.arrivals.data[i]!,
      trips: this.tripCounts.data[i]!,
    }));
  }

  run(source: number, target: number, from: number, to: number): void {
    this.reached.clear();
    this.bestWithin.fill(NEVER);
    this.departures.length = this.arrivals.length = this.tripCounts.length = 0;
    this.prepare(source, target);
    this.aimAt(target);
    this.collectBoardings(source, from, to);
    const count = this.sortBoardings();

    const t = this.timetable;
    const walk = walkBetween(t, source, target);
    const order = this.order;
    for (let next = count - 1; next >= 0; ) {
      const departure = Math.floor(order[next]! / BOARDINGS);
      if (walk >= 0) this.improve(1, walkArrival(t, walk, departure));
      this.clearQueue();
      for (; next >= 0; next--) {
        const i = order[next]! - departure * BOARDINGS;
        if (i < 0) break;
        this.board(this.boardingTrip.data[i]!, this.boardingPosition.data[i]!);
      }
      // The group at `to + 1` only fills `reached` and `bestWithin`.
      this.runRounds(departure, departure <= to);
    }
    this.forgetTarget();
  }

  protected abstract prepare(source: number, target: number): void;
  protected abstract clearQueue(): void;
  /** Enqueues a boarding of round 1. */
  protected abstract board(trip: number, position: number): void;
  protected abstract runRounds(departure: number, recording: boolean): void;

  /** Sets the bound for the target checks of round `round`, widening the tables if it is past them. */
  protected startRound(round: number): void {
    if (round + 1 >= this.reached.columns) this.widen();
    this.best = this.bestWithin[round]!;
  }

  /** Records what the target checks of a round found, and returns the bound for following its transfers. */
  protected finishRound(round: number, departure: number, recording: boolean): number {
    const found = this.best;
    if (found < this.bestWithin[round]!) {
      if (recording) {
        this.departures.push(departure);
        this.arrivals.push(found);
        this.tripCounts.push(round);
      }
      this.improve(round, found);
    }
    return this.bestWithin[round + 1]!;
  }

  /** Lowers the best arrival with `round` trips and more. */
  private improve(round: number, arrival: number): void {
    const { bestWithin } = this;
    for (let n = round; n < this.reached.columns && bestWithin[n]! > arrival; n++) bestWithin[n] = arrival;
  }

  private widen(): void {
    const before = this.reached.columns;
    this.reached.widen();
    const { columns } = this.reached;
    if (this.bestWithin.length < columns) {
      const grown = new Int32Array(columns);
      grown.set(this.bestWithin);
      this.bestWithin = grown;
    }
    this.bestWithin.fill(this.bestWithin[before - 1]!, before, columns);
  }

  /** Orders the boardings by departure, and returns how many there are. */
  private sortBoardings(): number {
    const count = this.boardingDeparture.length;
    if (this.order.length < count) this.order = new Float64Array(count * 2);
    const departures = this.boardingDeparture.data;
    for (let i = 0; i < count; i++) this.order[i] = departures[i]! * BOARDINGS + i;
    this.order.subarray(0, count).sort();
    return count;
  }

  /** The boardings at the source and the stations walked to, each with the latest departure that makes it. */
  private collectBoardings(source: number, from: number, to: number): void {
    const t = this.timetable;
    this.boardingTrip.length = this.boardingPosition.length = this.boardingDeparture.length = 0;
    for (let k = t.boardingStart[source]!; k < t.boardingStart[source + 1]!; k++) {
      this.collectLine(t.boardingLine[k]!, t.boardingPosition[k]!, from, to + 1, to, -1, 0);
    }
    for (let w = t.walkStart[source]!; w < t.walkStart[source + 1]!; w++) {
      const station = t.walkTo[w]!;
      const change = t.change[station]!;
      const first = walkArrival(t, w, from);
      if (first >= INF) continue;
      const after = walkArrival(t, w, to + 1);
      const end = after >= INF ? INF : after + change;
      for (let k = t.boardingStart[station]!; k < t.boardingStart[station + 1]!; k++) {
        this.collectLine(t.boardingLine[k]!, t.boardingPosition[k]!, first + change, end, to, w, change);
      }
    }
  }

  /**
   * Every trip of the line leaving `position` in `[ready, after)`, then the first leaving from `after` on, which counts
   * as a departure at `to + 1`. `walk` leads to the station from the source, or is -1 at the source itself.
   */
  private collectLine(
    line: number,
    position: number,
    ready: number,
    after: number,
    to: number,
    walk: number,
    change: number,
  ): void {
    const t = this.timetable;
    let trip = earliestTrip(t, line, position, ready);
    if (trip < 0) return;
    const firstTrip = t.lineTrip[line]!;
    const lineEnd = t.lineTrip[line + 1]!;
    const column = t.lineDepartures[line]! + position * (lineEnd - firstTrip);
    for (; trip < lineEnd; trip++) {
      const departure = t.departures[column + trip - firstTrip]!;
      const within = departure < after;
      this.boardingTrip.push(trip);
      this.boardingPosition.push(position + 1);
      this.boardingDeparture.push(
        !within ? to + 1 : walk < 0 ? departure : latestWalkStart(t, walk, departure - change),
      );
      if (!within) return;
    }
  }
}

export class RangeTripBasedQuery extends RangeQuery {
  private readonly transfers: Transfers;
  private readonly queue: Segments;

  constructor(timetable: Timetable, transfers: Transfers) {
    super(timetable);
    this.transfers = transfers;
    this.queue = new Segments(timetable.events);
  }

  protected prepare(): void {}

  protected clearQueue(): void {
    this.queue.length = 0;
  }

  protected board(trip: number, position: number): void {
    if (position < this.reached.positions[trip * this.reached.columns + 1]!) {
      enqueue(this.timetable, this.reached, trip, position, 1, this.queue);
    }
  }

  protected runRounds(departure: number, recording: boolean): void {
    const { queue, transfers } = this;
    const { from, to } = queue;
    let first = 0;
    for (let round = 1; first < queue.length; round++) {
      const end = queue.length;
      this.startRound(round);
      for (let s = first; s < end; s++) this.scan(s, from[s]!, to[s]!);
      const bound = this.finishRound(round, departure, recording);
      for (let s = first; s < end; s++) {
        follow(this.timetable, this.reached, transfers, from[s]!, this.before(bound, from[s]!, to[s]!), round + 1, queue);
      }
      first = end;
    }
  }
}

export class RangeTrexQuery extends RangeQuery {
  private readonly overlays: Overlays;
  private readonly pending: Segments;
  private readonly queue: CellSegments;

  constructor(timetable: Timetable, overlays: Overlays) {
    super(timetable);
    this.overlays = overlays;
    this.pending = new Segments(timetable.events);
    this.queue = new CellSegments(timetable, overlays);
  }

  protected prepare(source: number, target: number): void {
    this.queue.between(source, target);
  }

  protected clearQueue(): void {
    this.queue.clear();
    this.pending.length = 0;
  }

  protected board(trip: number, position: number): void {
    if (position < this.reached.positions[trip * this.reached.columns + 1]!) {
      enqueue(this.timetable, this.reached, trip, position, 1, this.pending);
    }
  }

  protected runRounds(departure: number, recording: boolean): void {
    const { eventArrival } = this.timetable;
    const { byLevel } = this.overlays;
    const { queue, pending } = this;
    const { from, to, level, inTargetCell } = queue;
    let first = 0;
    let firstInTargetCell = 0;
    for (let round = 1; pending.length > 0; round++) {
      queue.split(pending);
      const end = queue.length;
      this.startRound(round);
      for (let i = firstInTargetCell; i < queue.inTargetCellLength; i++) {
        const s = inTargetCell[i]!;
        this.scan(s, from[s]!, to[s]!);
      }
      firstInTargetCell = queue.inTargetCellLength;
      const bound = this.finishRound(round, departure, recording);
      for (let s = first; s < end; s++) {
        if (eventArrival[from[s]!]! < bound) {
          follow(this.timetable, this.reached, byLevel[level[s]!]!, from[s]!, to[s]!, round + 1, pending);
        }
      }
      first = end;
    }
  }
}

/** Enqueues what the transfers of the events `[first, end)` lead to and has not been scanned with `round` trips. */
function follow(
  timetable: Timetable,
  reached: ReachedTable,
  { start, target, positionBits }: Transfers,
  first: number,
  end: number,
  round: number,
  queue: Segments,
): void {
  const mask = (1 << positionBits) - 1;
  const { positions, columns } = reached;
  for (let x = start[first]!, last = start[end]!; x < last; x++) {
    const packed = target[x]!;
    const trip = packed >>> positionBits;
    const position = packed & mask;
    if (position < positions[trip * columns + round]!) {
      enqueue(timetable, reached, trip, position, round, queue);
    }
  }
}

/** Queues the unscanned part of a trip from `position`, for a segment of `round` trips. */
function enqueue(
  timetable: Timetable,
  reached: ReachedTable,
  trip: number,
  position: number,
  round: number,
  queue: Segments,
): void {
  const first = timetable.tripEvent[trip]!;
  const scanned = reached.positions[trip * reached.columns + round]!;
  queue.push(first + position, first + Math.min(scanned, timetable.tripLength[trip]!), -1);
  reached.mark(trip, position, round);
}
