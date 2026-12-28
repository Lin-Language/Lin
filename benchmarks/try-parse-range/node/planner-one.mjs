import { createReadStream } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { QUERIES, DATES, TIMES } from "../transfer-pattern-planner-lin/test/compare/queries.mjs";

const [modules, feed, patternFile, rounds = "1"] = process.argv.slice(2);
const { loadGtfs, StopTable, PatternLoader, DepartAfterQuery } =
  await import(pathToFileURL(resolve(modules, "transfer-pattern-planner/dist/esm/index.js")).href);

let started = performance.now();
const stops = new StopTable();
const gtfs = await loadGtfs(createReadStream(feed), stops);
console.log(`feed: ${Math.round(performance.now() - started)}ms`);
started = performance.now();
const patterns = await new PatternLoader(stops).load(createReadStream(patternFile));
console.log(`patterns: ${Math.round(performance.now() - started)}ms`);

async function count(query) {
  let found = 0;
  for (let r = 0; r < Number(rounds); r++) {
    for (const date of DATES) {
      const day = new Date(Math.floor(date / 10000), Math.floor(date / 100) % 100 - 1, date % 100);
      for (const at of TIMES) {
        for (const [origins, destinations] of QUERIES) {
          found += (await query.plan(origins, destinations, day, at)).length;
        }
      }
    }
  }
  return found;
}

for (const [name, query] of [["filtered", new DepartAfterQuery(gtfs, patterns)], ["unfiltered", new DepartAfterQuery(gtfs, patterns, [])]].filter(([n]) => n === process.argv[6])) {
  started = performance.now();
  const found = await count(query);
  console.log(`${name} queries: ${Math.round(performance.now() - started)}ms, ${found} journeys`);
}
