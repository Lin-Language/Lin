import type { Overlays } from './overlays.ts';
import { Segments } from './segments.ts';
import type { Timetable } from './timetable.ts';

/**
 * T-REX's queue: segments split at cell boundaries, so that each piece has one level and follows the transfers of that
 * level. The level comes from the cell of the piece's first event and the cells of the source and target.
 */
export class CellSegments extends Segments {
  readonly level: Uint8Array;
  /** The event at which the trip of each piece was boarded. */
  readonly boarding: Int32Array;
  /** The pieces in the target's cell, the only ones that can reach it. */
  readonly inTargetCell: Int32Array;
  inTargetCellLength = 0;
  private readonly timetable: Timetable;
  private readonly overlays: Overlays;
  private sourceCell = 0;
  private targetCell = 0;

  constructor(timetable: Timetable, overlays: Overlays) {
    super(timetable.events);
    this.timetable = timetable;
    this.overlays = overlays;
    this.level = new Uint8Array(timetable.events);
    this.boarding = new Int32Array(timetable.events);
    this.inTargetCell = new Int32Array(timetable.events);
  }

  between(source: number, target: number): void {
    this.sourceCell = this.overlays.cell[source]!;
    this.targetCell = this.overlays.cell[target]!;
  }

  clear(): void {
    this.length = 0;
    this.inTargetCellLength = 0;
  }

  /** Appends the pieces of every segment of `pending`, and empties it. */
  split(pending: Segments): void {
    const { eventStation, events } = this.timetable;
    const { cell, successor } = this.overlays;
    const { sourceCell, targetCell } = this;
    const { from, to, parent, level, boarding, inTargetCell } = this;
    const { from: pendingFrom, to: pendingTo, parent: pendingParent, length: count } = pending;
    let piece = this.length;
    let inTarget = this.inTargetCellLength;
    for (let i = 0; i < count; i++) {
      let start = pendingFrom[i]!;
      const end = pendingTo[i]!;
      const leading = pendingParent[i]!;
      const boarded = start - 1;
      do {
        const here = cell[eventStation[start]!]!;
        const fromSource = 32 - Math.clz32(here ^ sourceCell);
        const fromTarget = 32 - Math.clz32(here ^ targetCell);
        const own = fromSource < fromTarget ? fromSource : fromTarget;
        let next = successor[(own > 0 ? own - 1 : 0) * events + start]!;
        if (next > end) next = end;
        from[piece] = start;
        to[piece] = next;
        parent[piece] = leading;
        level[piece] = own;
        boarding[piece] = boarded;
        if (here === targetCell) inTargetCell[inTarget++] = piece;
        piece++;
        start = next;
      } while (start < end);
    }
    this.length = piece;
    this.inTargetCellLength = inTarget;
    pending.length = 0;
  }
}
