import { INF, IntList } from './memory.ts';
import type { Overlay, Overlays } from './overlays.ts';
import { NEVER, Search } from './query.ts';
import { walkArrival } from './timetable.ts';
import type { Timetable } from './timetable.ts';

export interface Triple {
  departure: number;
  arrival: number;
  trips: number;
}

/**
 * The state range queries keep from one departure to the next: for each number of trips, the positions already scanned
 * and the best arrival. Boardings are taken latest departure first, each group running the rounds of a query.
 */
abstract class RangeSearch extends Search {
  /**
   * `scanned[t * rounds + n]`: the first position of trip `t` scanned with at most `n` trips, or a value past every
   * position if none is. A byte where all trips are short enough, so that more of it stays cached.
   */
  protected scanned: Uint8Array | Uint16Array;
  private readonly columns: Uint8ArrayConstructor | Uint16ArrayConstructor;
  protected rounds = 16;
  /** `bestWithin[n]`: the best arrival with at most `n` trips so far. */
  private bestWithin = new Int32Array(16);
  private readonly boardTrip = new IntList();
  private readonly boardPosition = new IntList();
  private readonly boardKey = new IntList();
  private order = new Float64Array(1024);

  private readonly departures = new IntList();
  private readonly arrivals = new IntList();
  private readonly counts = new IntList();

  constructor(timetable: Timetable) {
    super(timetable);
    let longest = 0;
    for (let t = 0; t < timetable.trips; t++) longest = Math.max(longest, timetable.tripLength[t]!);
    this.columns = longest < 255 ? Uint8Array : Uint16Array;
    this.scanned = new this.columns(timetable.trips * this.rounds);
  }

  /** The number of triples of the last query. */
  get tripleCount(): number {
    return this.departures.length;
  }

  /** The `i`th triple of the last query: by departure descending, then trips ascending. */
  triple(i: number): Triple {
    return { departure: this.departures.data[i]!, arrival: this.arrivals.data[i]!, trips: this.counts.data[i]! };
  }

  departureAt(i: number): number {
    return this.departures.data[i]!;
  }

  arrivalAt(i: number): number {
    return this.arrivals.data[i]!;
  }

  tripsAt(i: number): number {
    return this.counts.data[i]!;
  }

  run(source: number, target: number, from: number, to: number): void {
    this.reset();
    this.prepare(source, target);
    this.markTarget(target);
    this.collect(source, from, to);

    const count = this.boardKey.length;
    if (this.order.length < count) this.order = new Float64Array(count * 2);
    const order = this.order.subarray(0, count);
    const keys = this.boardKey.data;
    for (let i = 0; i < count; i++) order[i] = keys[i]! * BOARDINGS + i;
    order.sort();

    let walk = -1;
    const t = this.timetable;
    for (let w = t.walkStart[source]!; w < t.walkStart[source + 1]!; w++) if (t.walkTo[w] === target) walk = w;

    for (let next = count - 1; next >= 0; ) {
      const key = Math.floor(order[next]! / BOARDINGS);
      if (walk >= 0) {
        const walked = walkArrival(t, walk, key);
        for (let n = 0; n < this.rounds; n++) if (this.bestWithin[n]! > walked) this.bestWithin[n] = walked;
      }
      this.clearQueue();
      for (; next >= 0; next--) {
        const i = order[next]! - key * BOARDINGS;
        if (i < 0) break;
        this.enqueue(this.boardTrip.data[i]!, this.boardPosition.data[i]!, -1, 1);
      }
      this.runRounds(key, key <= to);
    }
    this.end();
  }

  protected abstract prepare(source: number, target: number): void;
  protected abstract clearQueue(): void;
  protected abstract runRounds(key: number, recording: boolean): void;
  protected abstract enqueue(trip: number, position: number, parent: number, round: number): void;

  private reset(): void {
    this.scanned.fill(0xffff);
    this.bestWithin.fill(NEVER);
    this.boardTrip.length = this.boardPosition.length = this.boardKey.length = 0;
    this.departures.length = this.arrivals.length = this.counts.length = 0;
  }

  /** Makes room for round `round`, the new columns repeating the last. */
  protected reserve(round: number): void {
    if (round < this.rounds) return;
    const before = this.rounds;
    const rounds = before * 2;
    const { trips } = this.timetable;
    const scanned = new this.columns(trips * rounds);
    for (let trip = 0; trip < trips; trip++) {
      scanned.set(this.scanned.subarray(trip * before, (trip + 1) * before), trip * rounds);
      scanned.fill(this.scanned[(trip + 1) * before - 1]!, trip * rounds + before, (trip + 1) * rounds);
    }
    const best = new Int32Array(rounds).fill(this.bestWithin[before - 1]!);
    best.set(this.bestWithin);
    this.scanned = scanned;
    this.bestWithin = best;
    this.rounds = rounds;
  }

  /** Lowers the positions scanned of `trip` and the later trips of its line, for `round` trips and more. */
  protected lower(trip: number, position: number, round: number): void {
    const t = this.timetable;
    const { scanned, rounds } = this;
    const lineEnd = t.lineTrip[t.tripLine[trip]! + 1]!;
    for (let later = trip; later < lineEnd && scanned[later * rounds + round]! > position; later++) {
      for (let k = later * rounds + round, end = (later + 1) * rounds; k < end && scanned[k]! > position; k++) {
        scanned[k] = position;
      }
    }
  }

  /** Sets the bound for the target checks of round `round`. */
  protected startRound(round: number): void {
    this.reserve(round + 1);
    this.best = this.bestWithin[round]!;
  }

  /** Records what the target checks of a round found, and returns the bound for following its transfers. */
  protected finishRound(round: number, key: number, recording: boolean): number {
    const found = this.best;
    const bestWithin = this.bestWithin;
    if (found < bestWithin[round]!) {
      if (recording) {
        this.departures.push(key);
        this.arrivals.push(found);
        this.counts.push(round);
      }
      for (let n = round; n < this.rounds && bestWithin[n]! > found; n++) bestWithin[n] = found;
    }
    return bestWithin[round + 1]!;
  }

  /** The boardings at the source and the stations walked to, each keyed by the latest departure that makes it. */
  private collect(source: number, from: number, to: number): void {
    const t = this.timetable;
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
   * Every trip of the line leaving `position` in `[ready, after)`, then the first leaving from `after` on, keyed `to + 1`.
   * `walk` leads to the station from the source, or is -1 at the source itself.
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
    const firstTrip = t.lineTrip[line]!;
    const count = t.lineTrip[line + 1]! - firstTrip;
    const base = t.lineDepartures[line]! + position * count;
    const departures = t.departures;
    let low = 0;
    let high = count;
    while (low < high) {
      const middle = (low + high) >>> 1;
      if (departures[base + middle]! < ready) low = middle + 1;
      else high = middle;
    }
    for (; low < count; low++) {
      const departure = departures[base + low]!;
      const within = departure < after;
      this.boardTrip.push(firstTrip + low);
      this.boardPosition.push(position + 1);
      this.boardKey.push(!within ? to + 1 : walk < 0 ? departure : this.latestStart(walk, departure - change));
      if (!within) return;
    }
  }

  /** The latest time to set off on `walk` and arrive by `by`. */
  private latestStart(walk: number, by: number): number {
    const t = this.timetable;
    let latest = -INF;
    for (let w = t.windowStart[walk]!; w < t.windowStart[walk + 1]!; w++) {
      const duration = t.windowDuration[w]!;
      if (t.windowOpen[w]! + duration <= by) latest = Math.max(latest, Math.min(t.windowClose[w]!, by - duration));
    }
    return latest;
  }
}

const BOARDINGS = 2 ** 24;

export class RangeTripBasedQuery extends RangeSearch {
  private readonly transfers: Overlay;
  private size = 0;

  constructor(timetable: Timetable, transfers: Overlay) {
    super(timetable);
    this.transfers = transfers;
  }

  protected prepare(): void {}

  protected clearQueue(): void {
    this.size = 0;
  }

  protected runRounds(key: number, recording: boolean): void {
    const { eventArrival } = this.timetable;
    const { start, target: targets, bits } = this.transfers;
    const mask = (1 << bits) - 1;
    const { from, to } = this;
    let roundStart = 0;
    for (let round = 1; roundStart < this.size; round++) {
      const roundEnd = this.size;
      this.startRound(round);
      for (let segment = roundStart; segment < roundEnd; segment++) this.reachTarget(segment);
      const cut = this.finishRound(round, key, recording);
      for (let segment = roundStart; segment < roundEnd; segment++) {
        const first = from[segment]!;
        let end = to[segment]!;
        while (end > first && eventArrival[end - 1]! >= cut) end--;
        const { scanned, rounds } = this;
        for (let x = start[first]!, last = start[end]!; x < last; x++) {
          const packed = targets[x]!;
          const trip = packed >>> bits;
          const position = packed & mask;
          if (position < scanned[trip * rounds + round + 1]!) this.enqueue(trip, position, segment, round + 1);
        }
      }
      roundStart = roundEnd;
    }
  }

  protected enqueue(trip: number, position: number, parent: number, round: number): void {
    const reached = this.scanned[trip * this.rounds + round]!;
    if (position >= reached) return;
    const base = this.timetable.tripEvent[trip]!;
    const segment = this.size++;
    this.from[segment] = base + position;
    this.to[segment] = base + Math.min(reached, this.timetable.tripLength[trip]!);
    this.parent[segment] = parent;
    this.lower(trip, position, round);
  }
}

export class RangeTrexQuery extends RangeSearch {
  private readonly overlays: Overlays;
  private readonly level: Uint8Array;
  private readonly inTargetCell: Int32Array;
  private targetCellSize = 0;
  private size = 0;
  private readonly pendingFrom: Int32Array;
  private readonly pendingTo: Int32Array;
  private pending = 0;
  private sourceCell = 0;
  private targetCell = 0;

  constructor(timetable: Timetable, overlays: Overlays) {
    super(timetable);
    this.overlays = overlays;
    this.level = new Uint8Array(timetable.events);
    this.inTargetCell = new Int32Array(timetable.events);
    this.pendingFrom = new Int32Array(timetable.events);
    this.pendingTo = new Int32Array(timetable.events);
  }

  protected prepare(source: number, target: number): void {
    this.sourceCell = this.overlays.cell[source]!;
    this.targetCell = this.overlays.cell[target]!;
  }

  protected clearQueue(): void {
    this.size = 0;
    this.pending = 0;
    this.targetCellSize = 0;
  }

  protected runRounds(key: number, recording: boolean): void {
    const { eventArrival } = this.timetable;
    const { byLevel } = this.overlays;
    const { from, to, level, inTargetCell } = this;
    let roundStart = 0;
    let targetStart = 0;
    for (let round = 1; this.pending > 0; round++) {
      this.split();
      const roundEnd = this.size;
      this.startRound(round);
      for (let i = targetStart; i < this.targetCellSize; i++) this.reachTarget(inTargetCell[i]!);
      targetStart = this.targetCellSize;
      const cut = this.finishRound(round, key, recording);
      for (let segment = roundStart; segment < roundEnd; segment++) {
        const first = from[segment]!;
        if (eventArrival[first]! >= cut) continue;
        const { start, target: targets, bits } = byLevel[level[segment]!]!;
        const mask = (1 << bits) - 1;
        const { scanned, rounds } = this;
        for (let x = start[first]!, last = start[to[segment]!]!; x < last; x++) {
          const packed = targets[x]!;
          const trip = packed >>> bits;
          const position = packed & mask;
          if (position < scanned[trip * rounds + round + 1]!) this.enqueue(trip, position, segment, round + 1);
        }
      }
      roundStart = roundEnd;
    }
  }

  /** Cuts the enqueued segments at cell boundaries, so that each has one level for its transfers. */
  private split(): void {
    const { eventStation, events } = this.timetable;
    const { cell, successor } = this.overlays;
    const { sourceCell, targetCell } = this;
    for (let i = 0; i < this.pending; i++) {
      let start = this.pendingFrom[i]!;
      const end = this.pendingTo[i]!;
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
        this.level[segment] = level;
        if (here === targetCell) this.inTargetCell[this.targetCellSize++] = segment;
        start = next;
      } while (start < end);
    }
    this.pending = 0;
  }

  protected enqueue(trip: number, position: number, _parent: number, round: number): void {
    const reached = this.scanned[trip * this.rounds + round]!;
    if (position >= reached) return;
    const base = this.timetable.tripEvent[trip]!;
    const i = this.pending++;
    this.pendingFrom[i] = base + position;
    this.pendingTo[i] = base + Math.min(reached, this.timetable.tripLength[trip]!);
    this.lower(trip, position, round);
  }
}
