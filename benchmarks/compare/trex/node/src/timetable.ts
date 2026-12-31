import { mix } from './check.ts';
import { PICK_UP } from './feed.ts';
import type { Feed, Walk } from './feed.ts';
import { DAY, INF, int32, int32From, uint16, uint8 } from './memory.ts';

/**
 * The timetable as flat arrays in shared memory. Trips of line `l` are `lineTrip[l]` to `lineTrip[l + 1]`; events of
 * trip `t` are `tripEvent[t]` to `tripEvent[t + 1]`. Departures of line `l` are also held by column: the departure at
 * position `i` of its `k`th trip is `departures[lineDepartures[l] + i * trips + k]`.
 */
export interface Timetable {
  stations: number;
  trips: number;
  lines: number;
  events: number;

  lineTrip: Int32Array;
  lineDepartures: Int32Array;
  departures: Int32Array;

  tripLine: Int32Array;
  tripEvent: Int32Array;
  tripLength: Uint16Array;

  eventTrip: Int32Array;
  eventStation: Int32Array;
  eventArrival: Int32Array;
  eventDeparture: Int32Array;
  eventFlags: Uint8Array;

  change: Int32Array;

  boardingStart: Int32Array;
  boardingLine: Int32Array;
  boardingPosition: Int32Array;

  walkStart: Int32Array;
  walkFrom: Int32Array;
  walkTo: Int32Array;
  windowStart: Int32Array;
  windowOpen: Int32Array;
  windowClose: Int32Array;
  windowDuration: Int32Array;
  /** The shortest duration of each walk, a bound that saves looking at its windows. */
  walkShortest: Int32Array;

  intoStart: Int32Array;
  intoWalk: Int32Array;
}

/** The earliest arrival at the end of walk `walk` when ready at its start at `time`; `INF` if it never opens again. */
export function walkArrival(timetable: Timetable, walk: number, time: number): number {
  const { windowOpen, windowClose, windowDuration } = timetable;
  let best = INF;
  for (let w = timetable.windowStart[walk]!, end = timetable.windowStart[walk + 1]!; w < end; w++) {
    if (windowClose[w]! >= time) {
      const open = windowOpen[w]!;
      const arrival = (time > open ? time : open) + windowDuration[w]!;
      if (arrival < best) best = arrival;
    }
  }
  return best;
}

/** The walk from station `from` to station `to`, or -1. */
export function walkBetween({ walkStart, walkTo }: Timetable, from: number, to: number): number {
  for (let w = walkStart[from]!, end = walkStart[from + 1]!; w < end; w++) {
    if (walkTo[w] === to) return w;
  }
  return -1;
}

/** The latest time to set off on walk `walk` and arrive by `by`; `-INF` if it never does. */
export function latestWalkStart(timetable: Timetable, walk: number, by: number): number {
  const { windowOpen, windowClose, windowDuration } = timetable;
  let latest = -INF;
  for (let w = timetable.windowStart[walk]!, end = timetable.windowStart[walk + 1]!; w < end; w++) {
    const duration = windowDuration[w]!;
    if (windowOpen[w]! + duration <= by) latest = Math.max(latest, Math.min(windowClose[w]!, by - duration));
  }
  return latest;
}

export function longestTrip({ tripLength }: Timetable): number {
  let longest = 0;
  for (const length of tripLength) if (length > longest) longest = length;
  return longest;
}

/** The first trip of `line` leaving position `position` at or after `ready`, or -1. */
export function earliestTrip(timetable: Timetable, line: number, position: number, ready: number): number {
  const firstTrip = timetable.lineTrip[line]!;
  const count = timetable.lineTrip[line + 1]! - firstTrip;
  const base = timetable.lineDepartures[line]! + position * count;
  const departures = timetable.departures;
  let low = 0;
  let high = count;
  while (low < high) {
    const middle = (low + high) >>> 1;
    if (departures[base + middle]! < ready) low = middle + 1;
    else high = middle;
  }
  return low === count ? -1 : firstTrip + low;
}

/**
 * The trips of the horizon: instance `i` runs the calls of template `template[i]` `shift[i]` seconds later. Those of
 * line `l` are `member[start[l]]` to `member[start[l + 1]]`, in order.
 */
interface Lines {
  count: number;
  start: Int32Array;
  member: Int32Array;
  template: Int32Array;
  shift: Int32Array;
}

export function buildTimetable(feed: Feed): Timetable {
  return layOut(feed, groupLines(feed));
}

function groupLines(feed: Feed): Lines {
  const { first, days, station, arrival, departure, flags } = feed;

  let instances = 0;
  for (let t = 0; t < days.length; t++) instances += (days[t]! & 1) + ((days[t]! >> 1) & 1) + ((days[t]! >> 2) & 1);
  const template = new Int32Array(instances);
  const shift = new Int32Array(instances);
  const starts = new Int32Array(instances);
  const ends = new Int32Array(instances);
  for (let t = 0, i = 0; t < days.length; t++) {
    for (let bit = 0; bit < 3; bit++) {
      if (days[t]! & (1 << bit)) {
        template[i] = t;
        shift[i] = (bit - 1) * DAY;
        starts[i] = departure[first[t]!]! + shift[i]!;
        ends[i] = arrival[first[t + 1]! - 1]! + shift[i]!;
        i++;
      }
    }
  }
  // Instances are numbered by trip and then date, so that their own numbers break the ties.
  const sorted = new Int32Array(instances);
  for (let i = 0; i < instances; i++) sorted[i] = i;
  sorted.sort((a, b) => starts[a]! - starts[b]! || ends[a]! - ends[b]! || a - b);

  const patterns = new Map<string, number[]>();
  const patternOf = new Array<number[] | undefined>(days.length);
  const last: number[] = [];
  const size: number[] = [];
  const lineOf = new Int32Array(instances);
  for (const instance of sorted) {
    const t = template[instance]!;
    let pattern = patternOf[t];
    if (!pattern) {
      let key = '';
      // Each call's station above its two pick-up and set-down bits.
      for (let i = first[t]!; i < first[t + 1]!; i++) key += `${station[i]! * 4 + flags[i]!},`;
      pattern = patterns.get(key);
      if (!pattern) patterns.set(key, (pattern = []));
      patternOf[t] = pattern;
    }
    let line = -1;
    for (const candidate of pattern) {
      const earlier = last[candidate]!;
      if (nowhereLater(feed, template[earlier]!, shift[earlier]!, t, shift[instance]!)) {
        line = candidate;
        break;
      }
    }
    if (line < 0) {
      line = last.length;
      pattern.push(line);
      size.push(0);
    }
    last[line] = instance;
    size[line]!++;
    lineOf[instance] = line;
  }

  const count = last.length;
  const start = new Int32Array(count + 1);
  for (let l = 0; l < count; l++) start[l + 1] = start[l]! + size[l]!;
  const fill = start.slice(0, count);
  const member = new Int32Array(instances);
  for (const instance of sorted) member[fill[lineOf[instance]!]!++] = instance;
  return { count, start, member, template, shift };
}

function nowhereLater(feed: Feed, earlier: number, earlierShift: number, template: number, shift: number): boolean {
  const { first, arrival, departure } = feed;
  const offset = first[earlier]! - first[template]!;
  const difference = shift - earlierShift;
  for (let i = first[template]!; i < first[template + 1]!; i++) {
    if (arrival[i + offset]! > arrival[i]! + difference || departure[i + offset]! > departure[i]! + difference) return false;
  }
  return true;
}

function layOut(feed: Feed, lines: Lines): Timetable {
  const { first } = feed;
  const stations = feed.stations.length;
  const trips = lines.member.length;
  const templateOfLine = (l: number) => lines.template[lines.member[lines.start[l]!]!]!;
  let events = 0;
  for (let l = 0; l < lines.count; l++) {
    const template = templateOfLine(l);
    events += (first[template + 1]! - first[template]!) * (lines.start[l + 1]! - lines.start[l]!);
  }
  if (events >= 2 ** 30) throw new Error(`too many events: ${events}`);

  const lineTrip = int32From(lines.start);
  const lineDepartures = int32(lines.count + 1);
  const departures = int32(events);
  const tripLine = int32(trips);
  const tripEvent = int32(trips + 1);
  const tripLength = uint16(trips);
  const eventTrip = int32(events);
  const eventStation = int32(events);
  const eventArrival = int32(events);
  const eventDeparture = int32(events);
  const eventFlags = uint8(events);
  const boardingStart = int32(stations + 1);

  let trip = 0;
  let event = 0;
  for (let l = 0; l < lines.count; l++) {
    const firstEvent = event;
    const count = lines.start[l + 1]! - lines.start[l]!;
    const pattern = templateOfLine(l);
    const length = first[pattern + 1]! - first[pattern]!;
    lineDepartures[l] = firstEvent;
    for (let k = 0; k < count; k++, trip++) {
      const instance = lines.member[lines.start[l]! + k]!;
      const template = lines.template[instance]!;
      const shift = lines.shift[instance]!;
      tripLine[trip] = l;
      tripEvent[trip] = event;
      tripLength[trip] = length;
      for (let i = 0; i < length; i++, event++) {
        const call = first[template]! + i;
        eventTrip[event] = trip;
        eventStation[event] = feed.station[call]!;
        eventArrival[event] = feed.arrival[call]! + shift;
        eventDeparture[event] = feed.departure[call]! + shift;
        eventFlags[event] = feed.flags[call]!;
        departures[firstEvent + i * count + k] = eventDeparture[event]!;
      }
    }
    for (let call = first[pattern]!; call < first[pattern + 1]!; call++) {
      if (feed.flags[call]! & PICK_UP) boardingStart[feed.station[call]! + 1]!++;
    }
  }
  lineDepartures[lines.count] = event;
  tripEvent[trips] = event;

  for (let s = 0; s < stations; s++) boardingStart[s + 1]! += boardingStart[s]!;
  const boardingLine = int32(boardingStart[stations]!);
  const boardingPosition = int32(boardingStart[stations]!);
  const fill = boardingStart.slice(0, stations);
  for (let l = 0; l < lines.count; l++) {
    const template = templateOfLine(l);
    for (let call = first[template]!; call < first[template + 1]!; call++) {
      if (!(feed.flags[call]! & PICK_UP)) continue;
      const index = fill[feed.station[call]!]!++;
      boardingLine[index] = l;
      boardingPosition[index] = call - first[template]!;
    }
  }

  return {
    stations,
    trips,
    lines: lines.count,
    events,
    lineTrip,
    lineDepartures,
    departures,
    tripLine,
    tripEvent,
    tripLength,
    eventTrip,
    eventStation,
    eventArrival,
    eventDeparture,
    eventFlags,
    change: int32From(feed.stations.map(s => s.change)),
    boardingStart,
    boardingLine,
    boardingPosition,
    ...layOutWalks(feed.walks, stations),
  };
}

function layOutWalks(walks: Walk[], stations: number) {
  const walkStart = int32(stations + 1);
  const intoStart = int32(stations + 1);
  const walkFrom = int32(walks.length);
  const walkTo = int32(walks.length);
  const windowStart = int32(walks.length + 1);
  const intoWalk = int32(walks.length);
  const windows = walks.reduce((total, walk) => total + walk.windows.length, 0);
  const windowOpen = int32(windows);
  const windowClose = int32(windows);
  const windowDuration = int32(windows);
  const walkShortest = int32From(walks.map(walk => Math.min(...walk.windows.map(w => w.duration))));

  let window = 0;
  walks.forEach((walk, w) => {
    walkStart[walk.from + 1]!++;
    intoStart[walk.to + 1]!++;
    walkFrom[w] = walk.from;
    walkTo[w] = walk.to;
    windowStart[w] = window;
    for (const { start, end, duration } of walk.windows) {
      windowOpen[window] = start;
      windowClose[window] = end;
      windowDuration[window] = duration;
      window++;
    }
  });
  windowStart[walks.length] = window;
  for (let s = 0; s < stations; s++) {
    walkStart[s + 1]! += walkStart[s]!;
    intoStart[s + 1]! += intoStart[s]!;
  }
  const fill = intoStart.slice(0, stations);
  walks.forEach((walk, w) => (intoWalk[fill[walk.to]!++] = w));

  return { walkStart, walkFrom, walkTo, windowStart, windowOpen, windowClose, windowDuration, walkShortest, intoStart, intoWalk };
}

export function timetableCheck(timetable: Timetable): number {
  let hash = 0;
  for (let e = 0; e < timetable.events; e++) {
    hash = mix(hash, timetable.eventStation[e]!);
    hash = mix(hash, timetable.eventArrival[e]!);
    hash = mix(hash, timetable.eventDeparture[e]!);
    hash = mix(hash, timetable.eventFlags[e]!);
  }
  for (let l = 0; l < timetable.lines; l++) hash = mix(hash, timetable.lineTrip[l]!);
  for (const change of timetable.change) hash = mix(hash, change);
  for (let w = 0; w < timetable.walkTo.length; w++) {
    hash = mix(hash, timetable.walkFrom[w]!);
    hash = mix(hash, timetable.walkTo[w]!);
    for (let i = timetable.windowStart[w]!; i < timetable.windowStart[w + 1]!; i++) {
      hash = mix(hash, timetable.windowOpen[i]!);
      hash = mix(hash, timetable.windowClose[i]!);
      hash = mix(hash, timetable.windowDuration[i]!);
    }
  }
  return hash;
}
