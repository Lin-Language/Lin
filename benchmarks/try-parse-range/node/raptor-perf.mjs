import * as fs from "node:fs";
import * as path from "node:path";
import { pathToFileURL } from "node:url";
import { groupQueries } from "../raptor-lin/test/compare/queries.mjs";

const [modules, feedPath, day] = process.argv.slice(2);
const { createNetwork, loadGTFS, JourneyFactory, GroupStationDepartAfterQuery } =
  await import(pathToFileURL(path.resolve(modules, "raptor-journey-planner/dist/esm/index.js")).href);

let started = performance.now();
const feed = await loadGTFS(fs.createReadStream(feedPath));
console.log(`initial load: ${Math.round(performance.now() - started)}ms`);
started = performance.now();
const network = createNetwork(feed);
const query = new GroupStationDepartAfterQuery(network, new JourneyFactory());
console.log(`pre-processing: ${Math.round(performance.now() - started)}ms`);
started = performance.now();
let found = 0;
for (let i = 0; i < 3; i++) {
  for (const [origins, destinations] of groupQueries) {
    const at = performance.now();
    const results = query.plan(origins, destinations, new Date(day), 36000);
    console.log(`${origins.join()}:${destinations.join()}: ${(performance.now() - at).toFixed(1)}ms`);
    found += results.length;
  }
}
console.log(`planning: ${Math.round(performance.now() - started)}ms`);
console.log(`Num journeys: ${found}`);
