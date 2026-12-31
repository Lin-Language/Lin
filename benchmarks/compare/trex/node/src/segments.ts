/** Trip segments in the order enqueued: the events `[from, to)` of one trip, and the segment whose transfer led there. */
export class Segments {
  readonly from: Int32Array;
  readonly to: Int32Array;
  readonly parent: Int32Array;
  length = 0;

  constructor(capacity: number) {
    this.from = new Int32Array(capacity);
    this.to = new Int32Array(capacity);
    this.parent = new Int32Array(capacity);
  }

  push(from: number, to: number, parent: number): void {
    const i = this.length++;
    this.from[i] = from;
    this.to[i] = to;
    this.parent[i] = parent;
  }
}
