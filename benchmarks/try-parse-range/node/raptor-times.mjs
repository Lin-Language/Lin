import * as fs from "node:fs";
import * as path from "node:path";
import { pathToFileURL } from "node:url";
import { groupQueries, rangeQueries, times } from "../raptor-lin/test/compare/queries.mjs";

const [modules, feedPath, day, rounds = "1"] = process.argv.slice(2);
const { createNetwork, loadGTFS, JourneyFactory, MultipleCriteriaFilter, GroupStationDepartAfterQuery, RangeQuery } =
  await import(pathToFileURL(path.resolve(modules, "raptor-journey-planner/dist/esm/index.js")).href);

let started = performance.now();
const feed = await loadGTFS(fs.createReadStream(feedPath));
console.log(`load: ${Math.round(performance.now() - started)}ms`);
started = performance.now();
const network = createNetwork(feed);
console.log(`network: ${Math.round(performance.now() - started)}ms`);
const factory = new JourneyFactory();
const group = new GroupStationDepartAfterQuery(network, factory, 3, [new MultipleCriteriaFilter()]);
const ranged = new RangeQuery(network, factory, 3, [new MultipleCriteriaFilter()]);
let found = 0;
started = performance.now();
for (let r = 0; r < Number(rounds); r++) {
  for (const time of times) {
    for (const [origins, destinations] of groupQueries) found += group.plan(origins, destinations, new Date(day), time).length;
  }
  for (const [origin, destination, from, until] of rangeQueries) found += ranged.plan(origin, destination, new Date(day), from, until).length;
}
console.log(`queries: ${Math.round(performance.now() - started)}ms, ${found} journeys`);
