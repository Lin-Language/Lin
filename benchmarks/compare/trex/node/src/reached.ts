import { longestTrip } from './timetable.ts';
import type { Timetable } from './timetable.ts';

/** The columns a range query starts with, until a journey needs more trips. */
export const COLUMNS = 16;

/**
 * The reached index of a range query: `positions[trip * columns + n]` is the first position of `trip` scanned with at
 * most `n` trips, or a value past every position if none is.
 */
export class ReachedTable {
  /** Bytes where every trip is short enough, so that more of the table stays cached. */
  positions: Uint8Array | Uint16Array;
  columns = COLUMNS;
  private readonly type: Uint8ArrayConstructor | Uint16ArrayConstructor;
  /** The bytes of `positions`, for moving rows four at a time. */
  private words: Uint32Array;
  private readonly timetable: Timetable;

  constructor(timetable: Timetable) {
    this.timetable = timetable;
    this.type = longestTrip(timetable) < 255 ? Uint8Array : Uint16Array;
    this.positions = new this.type(timetable.trips * COLUMNS);
    this.words = new Uint32Array(this.positions.buffer);
  }

  /** Unreaches everything, with the columns a query starts with. */
  clear(): void {
    this.columns = COLUMNS;
    this.positions.fill(0xffff, 0, this.timetable.trips * COLUMNS);
  }

  /** Doubles the columns, the new ones repeating the last. The buffer is kept for later queries. */
  widen(): void {
    const { trips } = this.timetable;
    const before = this.columns;
    if (this.positions.length < trips * before * 2) this.grow(trips * before * 2);
    const { positions, words } = this;
    const bytes = positions.BYTES_PER_ELEMENT;
    const rowWords = (before * bytes) / 4;
    const everyElement = bytes === 1 ? 0x01010101 : 0x00010001;
    // Rows move up, so the last goes first.
    for (let trip = trips - 1; trip >= 0; trip--) {
      const last = positions[trip * before + before - 1]! * everyElement;
      const from = trip * rowWords;
      const to = from * 2;
      for (let w = 2 * rowWords - 1; w >= rowWords; w--) words[to + w] = last;
      for (let w = rowWords - 1; w >= 0; w--) words[to + w] = words[from + w]!;
    }
    this.columns = before * 2;
  }

  /** Lowers the positions scanned of `trip` and the later trips of its line, for `round` trips and more. */
  mark(trip: number, position: number, round: number): void {
    const { lineTrip, tripLine } = this.timetable;
    const { positions, columns } = this;
    const lineEnd = lineTrip[tripLine[trip]! + 1]!;
    for (let later = trip; later < lineEnd && positions[later * columns + round]! > position; later++) {
      for (let k = later * columns + round, end = (later + 1) * columns; k < end && positions[k]! > position; k++) {
        positions[k] = position;
      }
    }
  }

  private grow(length: number): void {
    const positions = new this.type(length);
    positions.set(this.positions);
    this.positions = positions;
    this.words = new Uint32Array(positions.buffer);
  }
}
