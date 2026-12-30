import { once } from 'node:events';
import { Worker } from 'node:worker_threads';
import { int32, IntList, uint8 } from './memory.ts';
import { fullOverlay, successors } from './overlays.ts';
import { borderEvents, levelTransfers, RankSearch } from './ranks.ts';
import type { LevelTransfers } from './ranks.ts';
import type { Timetable } from './timetable.ts';
import { joinTransfers, TransferBuilder } from './transfers.ts';
import type { Transfers } from './transfers.ts';

const TRIPS_PER_CHUNK = 256;
const SEARCHES_PER_CHUNK = 64;

export interface TransferJob {
  kind: 'transfers';
  counts: Int32Array;
  next: Int32Array;
}

export interface TransferResult {
  chunks: [index: number, to: Int32Array][];
  generated: number;
}

export interface RankJob {
  kind: 'ranks';
  transfers: LevelTransfers;
  successor: Int32Array;
  cell: Int32Array;
  rank: Uint8Array;
  events: Int32Array;
  level: number;
  next: Int32Array;
}

export type Job = TransferJob | RankJob;

export function buildTransferChunks(timetable: Timetable, { counts, next }: TransferJob): TransferResult {
  const builder = new TransferBuilder(timetable);
  const out = new IntList();
  const chunks: TransferResult['chunks'] = [];
  for (;;) {
    const chunk = Atomics.add(next, 0, 1);
    const first = chunk * TRIPS_PER_CHUNK;
    if (first >= timetable.trips) return { chunks, generated: builder.generated };
    out.length = 0;
    for (let trip = first, end = Math.min(first + TRIPS_PER_CHUNK, timetable.trips); trip < end; trip++) {
      builder.trip(trip, out, counts);
    }
    chunks.push([chunk, out.toArray()]);
  }
}

export function searchRankChunks(timetable: Timetable, job: RankJob, search: RankSearch): void {
  const { events, level, transfers, successor, next } = job;
  for (;;) {
    const first = Atomics.add(next, 0, SEARCHES_PER_CHUNK);
    if (first >= events.length) return;
    for (let i = first, end = Math.min(first + SEARCHES_PER_CHUNK, events.length); i < end; i++) {
      search.run(events[i]!, level, transfers, successor);
    }
  }
}

/** Runs the preprocessing jobs on this thread, or on `threads` workers sharing the timetable. */
export class Pool {
  private readonly timetable: Timetable;
  private readonly workers: Worker[] = [];

  constructor(timetable: Timetable, threads: number) {
    this.timetable = timetable;
    if (threads > 1) {
      for (let i = 0; i < threads; i++) {
        this.workers.push(new Worker(new URL('./worker.ts', import.meta.url), { workerData: timetable }));
      }
    }
  }

  async close(): Promise<void> {
    await Promise.all(this.workers.map(worker => worker.terminate()));
  }

  private broadcast<R>(job: Job): Promise<R[]> {
    return Promise.all(
      this.workers.map(async worker => {
        const reply = once(worker, 'message');
        worker.postMessage(job);
        const [result] = await reply;
        return result as R;
      }),
    );
  }

  async transfers(): Promise<{ transfers: Transfers; generated: number }> {
    const job: TransferJob = { kind: 'transfers', counts: int32(this.timetable.events), next: int32(1) };
    const results = this.workers.length
      ? await this.broadcast<TransferResult>(job)
      : [buildTransferChunks(this.timetable, job)];
    const chunks = results.flatMap(result => result.chunks).sort(([a], [b]) => a - b);
    return {
      transfers: joinTransfers(job.counts, chunks.map(([, to]) => to)),
      generated: results.reduce((sum, result) => sum + result.generated, 0),
    };
  }

  async ranks(
    transfers: Transfers,
    cell: Int32Array,
    levels: number,
  ): Promise<{ rank: Uint8Array; searches: number }> {
    const { start, target, bits } = fullOverlay(this.timetable, transfers);
    let followed: LevelTransfers = {
      start,
      target: new Int32Array(target.buffer),
      id: int32(target.length),
      bits,
    };
    for (let x = 0; x < target.length; x++) followed.id[x] = x;
    const rank = uint8(target.length);
    const local = this.workers.length ? undefined : new RankSearch(this.timetable, cell, rank);

    let searches = 0;
    for (let level = 0; level < levels; level++) {
      const events = borderEvents(this.timetable, cell, level);
      searches += events.length;
      const shared = int32(events.length);
      shared.set(events);
      if (level > 0) followed = levelTransfers(followed, rank, level);
      const job: RankJob = {
        kind: 'ranks',
        transfers: followed,
        successor: successors(this.timetable, cell, level),
        cell,
        rank,
        events: shared,
        level,
        next: int32(1),
      };
      if (local) searchRankChunks(this.timetable, job, local);
      else await this.broadcast(job);
    }
    return { rank, searches };
  }
}
