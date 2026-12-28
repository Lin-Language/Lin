import { createReadStream } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { QUERIES, TIMES } from "../connection-scan-algorithm-lin/test/compare/queries.mjs";

const [modules, feed, rounds = "1"] = process.argv.slice(2);
const { loadGtfs, ConnectionScanAlgorithm, ScanResultsFactory, JourneyFactory, DepartAfterQuery, MultipleCriteriaFilter } =
  await import(pathToFileURL(resolve(modules, "connection-scan-algorithm/dist/esm/index.js")).href);

let started = performance.now();
const gtfs = await loadGtfs(createReadStream(feed));
console.log(`load: ${Math.round(performance.now() - started)}ms`);
const query = new DepartAfterQuery(new ConnectionScanAlgorithm(gtfs, new ScanResultsFactory(gtfs)), new JourneyFactory(gtfs), [new MultipleCriteriaFilter()]);
const date = new Date(2027, 0, 12);
let found = 0;
started = performance.now();
for (let r = 0; r < Number(rounds); r++) {
  for (const time of TIMES) {
    for (const [origins, destinations] of QUERIES) found += query.plan(origins, destinations, date, time).length;
  }
}
console.log(`queries: ${Math.round(performance.now() - started)}ms, ${found} journeys`);
