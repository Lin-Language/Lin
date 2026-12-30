import { closeSync, openSync, readSync } from 'node:fs';
import { join } from 'node:path';

const COMMA = 44;
const QUOTE = 34;
const CR = 13;
const LF = 10;
const CHUNK = 1 << 24;
/** More than the longest record, so that a record that starts before this margin is wholly in the buffer. */
const MARGIN = 1 << 16;

/** Reads a CSV file from its bytes, a chunk at a time; fields are addressed by the offsets of the current row. */
export class Csv {
  readonly buffer = Buffer.alloc(CHUNK);
  readonly columns: string[] = [];
  readonly start: Int32Array;
  readonly end: Int32Array;
  private position = 0;
  private length = 0;
  private file: number | undefined;

  constructor(folder: string, file: string) {
    this.file = openSync(join(folder, `${file}.txt`), 'r');
    this.fill();
    if (this.buffer[0] === 0xef && this.buffer[1] === 0xbb && this.buffer[2] === 0xbf) this.position = 3;
    let lineEnd = this.buffer.indexOf(LF, this.position);
    if (lineEnd < 0 || lineEnd > this.length) lineEnd = this.length;
    this.columns = this.buffer
      .toString('utf8', this.position, lineEnd)
      .replace(/\r$/, '')
      .split(',')
      .map(name => name.replaceAll('"', '').trim());
    this.position = Math.min(lineEnd + 1, this.length);
    this.start = new Int32Array(this.columns.length);
    this.end = new Int32Array(this.columns.length);
  }

  /** Moves the unread bytes to the front and reads until the buffer is full or the file ends. */
  private fill(): void {
    if (this.file === undefined) return;
    this.buffer.copyWithin(0, this.position, this.length);
    this.length -= this.position;
    this.position = 0;
    while (this.length < this.buffer.length) {
      const read = readSync(this.file, this.buffer, this.length, this.buffer.length - this.length, null);
      if (read === 0) {
        closeSync(this.file);
        this.file = undefined;
        break;
      }
      this.length += read;
    }
    // The parser looks one byte past a field for its delimiter.
    if (this.length < this.buffer.length) this.buffer[this.length] = LF;
  }

  /** The index of a column, or -1 (which every accessor reads as an empty field). */
  column(name: string): number {
    return this.columns.indexOf(name);
  }

  next(): boolean {
    if (this.length - this.position < MARGIN) this.fill();
    const { buffer, start, end, length } = this;
    let p = this.position;
    while (p < length && (buffer[p] === LF || buffer[p] === CR)) p++;
    if (p >= length) return false;
    const count = start.length;
    let field = 0;
    for (;;) {
      let from = p;
      let to: number;
      if (buffer[p] === QUOTE) {
        from = ++p;
        while (p < length && !(buffer[p] === QUOTE && buffer[p + 1] !== QUOTE)) p += buffer[p] === QUOTE ? 2 : 1;
        to = p++;
      } else {
        while (p < length && buffer[p] !== COMMA && buffer[p] !== LF && buffer[p] !== CR) p++;
        to = p;
      }
      if (field < count) {
        start[field] = from;
        end[field] = to;
        field++;
      }
      if (buffer[p] !== COMMA) break;
      p++;
    }
    for (; field < count; field++) start[field] = end[field] = 0;
    this.position = p;
    return true;
  }

  /** Passes over the rows that follow whose first field is `key`, without splitting them. */
  skipRows(key: Buffer, keyLength: number): void {
    const { buffer } = this;
    for (;;) {
      if (this.length - this.position < MARGIN) this.fill();
      const p = this.position;
      if (p + keyLength >= this.length || buffer[p + keyLength] !== COMMA || !this.matches(p, key, keyLength)) return;
      const end = buffer.indexOf(LF, p + keyLength);
      this.position = end < 0 || end >= this.length ? this.length : end + 1;
    }
  }

  /** Whether the bytes at `at` are the first `length` of `key`. */
  matches(at: number, key: Buffer, length: number): boolean {
    const { buffer } = this;
    for (let p = 0; p < length; p++) {
      if (buffer[at + p] !== key[p]) return false;
    }
    return true;
  }

  empty(column: number): boolean {
    return column < 0 || this.start[column] === this.end[column];
  }

  text(column: number): string {
    if (column < 0) return '';
    const value = this.buffer.toString('utf8', this.start[column], this.end[column]);
    return value.includes('""') ? value.replaceAll('""', '"') : value;
  }

  integer(column: number): number {
    if (column < 0) return 0;
    const { buffer } = this;
    let value = 0;
    for (let p = this.start[column]!, to = this.end[column]!; p < to; p++) {
      const digit = buffer[p]! - 48;
      if (digit >= 0 && digit <= 9) value = value * 10 + digit;
    }
    return value;
  }

  /** `H:MM:SS` as seconds, or -1 when the field is empty. */
  time(column: number): number {
    if (this.empty(column)) return -1;
    const { buffer } = this;
    let total = 0;
    let part = 0;
    for (let p = this.start[column]!, to = this.end[column]!; p < to; p++) {
      const digit = buffer[p]! - 48;
      if (digit >= 0 && digit <= 9) part = part * 10 + digit;
      else if (buffer[p] === 58) {
        total = (total + part) * 60;
        part = 0;
      }
    }
    return total + part;
  }
}

/** A hash map from a field's bytes to the order in which the key was first added, without building strings. */
export class ByteKeys {
  private table = new Int32Array(1 << 12);
  private hashes = new Int32Array(1 << 11);
  private offsets = new Int32Array(1 << 11);
  private lengths = new Int32Array(1 << 11);
  private bytes = Buffer.alloc(1 << 16);
  private used = 0;
  size = 0;

  get(buffer: Buffer, from: number, to: number): number {
    const slot = this.find(buffer, from, to, hashBytes(buffer, from, to));
    return this.table[slot]! - 1;
  }

  add(buffer: Buffer, from: number, to: number): number {
    const hash = hashBytes(buffer, from, to);
    const slot = this.find(buffer, from, to, hash);
    const found = this.table[slot]!;
    if (found !== 0) return found - 1;
    const index = this.size++;
    const length = to - from;
    if (index === this.hashes.length) this.growEntries();
    while (this.used + length > this.bytes.length) {
      const bytes = Buffer.alloc(this.bytes.length * 2);
      this.bytes.copy(bytes, 0, 0, this.used);
      this.bytes = bytes;
    }
    buffer.copy(this.bytes, this.used, from, to);
    this.hashes[index] = hash;
    this.offsets[index] = this.used;
    this.lengths[index] = length;
    this.used += length;
    this.table[slot] = index + 1;
    if (this.size * 2 > this.table.length) this.rehash();
    return index;
  }

  private find(buffer: Buffer, from: number, to: number, hash: number): number {
    const mask = this.table.length - 1;
    for (let slot = hash & mask; ; slot = (slot + 1) & mask) {
      const entry = this.table[slot]! - 1;
      if (entry < 0 || (this.hashes[entry] === hash && this.matches(entry, buffer, from, to))) return slot;
    }
  }

  private matches(entry: number, buffer: Buffer, from: number, to: number): boolean {
    if (this.lengths[entry] !== to - from) return false;
    const offset = this.offsets[entry]! - from;
    for (let p = from; p < to; p++) {
      if (this.bytes[offset + p] !== buffer[p]) return false;
    }
    return true;
  }

  private growEntries(): void {
    const grow = (array: Int32Array) => {
      const grown = new Int32Array(array.length * 2);
      grown.set(array);
      return grown;
    };
    this.hashes = grow(this.hashes);
    this.offsets = grow(this.offsets);
    this.lengths = grow(this.lengths);
  }

  private rehash(): void {
    this.table = new Int32Array(this.table.length * 2);
    const mask = this.table.length - 1;
    for (let entry = 0; entry < this.size; entry++) {
      let slot = this.hashes[entry]! & mask;
      while (this.table[slot] !== 0) slot = (slot + 1) & mask;
      this.table[slot] = entry + 1;
    }
  }
}

function hashBytes(buffer: Buffer, from: number, to: number): number {
  let hash = 0x811c9dc5;
  for (let p = from; p < to; p++) hash = Math.imul(hash ^ buffer[p]!, 0x01000193);
  return hash | 0;
}
