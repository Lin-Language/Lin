import { SET_DOWN } from './feed.ts';
import { walkArrival } from './timetable.ts';
import type { Timetable } from './timetable.ts';

/** Later than any time, and small enough to stay a machine integer. */
export const NEVER = 0x3fffffff;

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

/** The target of a query, and the best arrival there found by scanning segments. */
export class TargetSearch {
  protected readonly timetable: Timetable;
  protected target = 0;
  protected best = NEVER;
  /** The segment and event that reached `best`, or -1 for a walk from the source. */
  protected bestSegment = -1;
  protected bestEvent = -1;
  /** For each station, 1 + the walk from it to the target, -1 for the target itself, else 0. */
  private readonly toTarget: Int32Array;
  private readonly alightings: Alightings;
  /**
   * For each line, one past the last position from which the target can be reached, else 0. Segments of other lines
   * need no scan.
   */
  private readonly lineLimit: Int32Array;

  constructor(timetable: Timetable) {
    this.timetable = timetable;
    this.toTarget = new Int32Array(timetable.stations);
    this.alightings = alightings(timetable);
    this.lineLimit = new Int32Array(timetable.lines);
  }

  /** Marks the stations from which the target is reached, and their lines, until `forgetTarget`. */
  protected aimAt(target: number): void {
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

  protected forgetTarget(): void {
    const t = this.timetable;
    this.clearStation(this.target);
    for (let k = t.intoStart[this.target]!; k < t.intoStart[this.target + 1]!; k++) {
      this.clearStation(t.walkFrom[t.intoWalk[k]!]!);
    }
  }

  /** Offers every set-down of a segment, the events `[first, end)`, as the last one of a journey. */
  protected scan(segment: number, first: number, end: number): void {
    const { eventArrival, eventStation, eventFlags, eventTrip, tripLine, tripEvent } = this.timetable;
    const toTarget = this.toTarget;
    const trip = eventTrip[first]!;
    const limit = this.lineLimit[tripLine[trip]!]!;
    if (limit === 0) return;
    let last = tripEvent[trip]! + limit;
    if (last > end) last = end;
    for (let e = first; e < last; e++) {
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

  /** The end of the events `[first, end)` that arrive before `bound`. */
  protected before(bound: number, first: number, end: number): number {
    const { eventArrival } = this.timetable;
    while (end > first && eventArrival[end - 1]! >= bound) end--;
    return end;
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
}
