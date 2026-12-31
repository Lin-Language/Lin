import { parentPort, workerData } from 'node:worker_threads';
import { buildTransferChunks, searchRankChunks } from './parallel.ts';
import type { Job } from './parallel.ts';
import { RankSearch } from './ranks.ts';
import type { Timetable } from './timetable.ts';

const timetable = workerData as Timetable;
let search: RankSearch | undefined;

parentPort!.on('message', (job: Job) => {
  if (job.kind === 'transfers') {
    const result = buildTransferChunks(timetable, job);
    parentPort!.postMessage(
      result,
      result.chunks.map(([, to]) => to.buffer as ArrayBuffer),
    );
  } else {
    search ??= new RankSearch(timetable, job.cell, job.rank);
    searchRankChunks(timetable, job, search);
    parentPort!.postMessage(null);
  }
});
