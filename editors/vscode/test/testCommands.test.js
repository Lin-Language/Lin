"use strict";

// The test-run entry points (lin.testFile / lin.testProject / lin.runTest / lin.runSuite /
// lin.test) must start runs through VS Code's test service — `vscode.runTestsById` — rather than
// calling the run handler themselves; only service-started runs are recorded with their targets,
// so only those can be repeated by "Test: Rerun Last Run" (Ctrl+; L).
//
// Plain Node, no VS Code host. We fake just enough of the Testing API (TestController/TestItem
// collections, run profiles, TestRun) and play the part of the workbench test service ourselves:
// `vscode.runTestsById(group, ...ids)` resolves each NUL-joined id through the controller tree
// (failing the test if an id doesn't name an existing item — the real service silently drops
// those), calls the default Run profile's handler with the resolved items, and remembers the ids
// so we can "rerun last run". The handler spawns a fake `lin` (a node script) that reports
// NDJSON results for the files / `--filter-test` names it was given.

const { vscode } = require("./stubVscode");
const assert = require("assert");
const fs = require("fs");
const os = require("os");
const path = require("path");

// --- Fake Testing API ------------------------------------------------------------------------

class FakeCollection {
  constructor(owner) { this.owner = owner; this.map = new Map(); }
  get(id) { return this.map.get(id); }
  add(item) { item.parent = this.owner; this.map.set(item.id, item); }
  delete(id) { this.map.delete(id); }
  replace(items) { this.map.clear(); items.forEach((i) => this.add(i)); }
  forEach(fn) { [...this.map.values()].forEach((i) => fn(i, this)); }
  get size() { return this.map.size; }
}

class FakeItem {
  constructor(id, label, uri) {
    this.id = id; this.label = label; this.uri = uri;
    this.parent = undefined; this.canResolveChildren = false;
    this.children = new FakeCollection(this);
  }
}

const profiles = [];
const runs = [];
let controller;

function makeController(id) {
  const c = {
    id,
    items: new FakeCollection(undefined),
    createTestItem: (iid, label, uri) => new FakeItem(iid, label, uri),
    createRunProfile(label, kind, handler, isDefault) {
      const p = { label, kind, runHandler: handler, isDefault };
      profiles.push(p);
      return p;
    },
    createTestRun(request) {
      const run = {
        request, states: new Map(), history: [], output: "", ended: false,
        // Reports after end() are recorded (not thrown: the handler swallows errors from its
        // record parsing) so tests can assert there are none.
        set(i, st) {
          if (this.ended) this.lateReports.push([i.id, st]);
          this.states.set(i.id, st); this.history.push([i.id, st]);
        },
        lateReports: [],
        enqueued(i) { this.set(i, "enqueued"); },
        started(i) { this.set(i, "started"); },
        passed(i) { this.set(i, "passed"); },
        failed(i) { this.set(i, "failed"); },
        errored(i) { this.set(i, "errored"); },
        skipped(i) { this.set(i, "skipped"); },
        appendOutput(t) { this.output += t; },
        end() { this.ended = true; if (this.onEnd) this.onEnd(); },
      };
      runs.push(run);
      return run;
    },
    dispose() {},
  };
  // Items created at the top level have no parent.
  const add = c.items.add.bind(c.items);
  c.items.add = (item) => { add(item); item.parent = undefined; };
  return c;
}

function makeToken() {
  const listeners = [];
  return {
    isCancellationRequested: false,
    onCancellationRequested(fn) { listeners.push(fn); return { dispose() {} }; },
    cancel() { this.isCancellationRequested = true; listeners.forEach((f) => f()); },
  };
}

// Resolve a workbench test id (`<controller>\0<file>\0...`) the way the service does.
function resolveWorkbenchId(id) {
  const [ctrl, ...rest] = id.split("\0");
  assert.strictEqual(ctrl, controller.id, `id ${JSON.stringify(id)} must start with the controller id`);
  if (rest.length === 0) return "ROOT";
  let item = controller.items.get(rest[0]);
  for (const part of rest.slice(1)) item = item && item.children.get(part);
  assert.ok(item, `id ${JSON.stringify(id)} must name an existing TestItem`);
  return item;
}

// Our stand-in for the workbench test service.
const serviceCalls = [];
let lastRunIds;
const tokens = [];
// How many upcoming service calls to "drop": resolve without running anything, as the real
// service does when an id isn't in its collection yet.
let serviceDrops = 0;
function serviceRunById(group, ...ids) {
  serviceCalls.push({ group, ids });
  if (serviceDrops > 0) { serviceDrops--; return Promise.resolve(undefined); }
  lastRunIds = ids;
  const resolved = ids.map(resolveWorkbenchId);
  const profile = profiles.find((p) => p.isDefault && p.kind === vscode.TestRunProfileKind.Run);
  assert.ok(profile, "a default Run profile must exist");
  const include = resolved.includes("ROOT") ? undefined : resolved;
  const token = makeToken();
  tokens.push(token);
  const before = runs.length;
  profile.runHandler({ include, exclude: [], profile }, token);
  const run = runs[before];
  return new Promise((resolve) => {
    if (!run || run.ended) return resolve();
    run.onEnd = resolve;
  });
}
const rerunLastRun = () => serviceRunById(2, ...lastRunIds);

// --- vscode stub additions (must precede loading client.js, which destructures them) ---------

const registered = new Map();
const executed = [];
const warnings = [];
const errors = [];
Object.assign(vscode, {
  Uri: {
    file: (p) => ({ fsPath: p, scheme: "file", toString: () => "file://" + p }),
    parse: (s) => ({ fsPath: decodeURIComponent(s.replace(/^file:\/\//, "")), scheme: "file" }),
  },
  Range: class { constructor(a, b) { this.start = a; this.end = b; } },
  Position: class { constructor(l, c) { this.line = l; this.character = c; } },
  TestRunProfileKind: { Run: 1, Debug: 2, Coverage: 3 },
  TestMessage: class { constructor(m) { this.message = m; } },
  tests: { createTestController: (id) => (controller = makeController(id)) },
});
vscode.commands.registerCommand = (id, fn) => { registered.set(id, fn); return { dispose() {} }; };
vscode.commands.executeCommand = async (id, ...args) => {
  executed.push(id);
  if (id === "vscode.runTestsById") return serviceRunById(...args);
};
vscode.window.showWarningMessage = (m) => warnings.push(m);
vscode.window.showErrorMessage = (m) => errors.push(m);
vscode.window.setStatusBarMessage = () => {};
const watcherHandlers = {};
vscode.workspace.createFileSystemWatcher = () => ({
  onDidCreate(fn) { watcherHandlers.create = fn; },
  onDidChange(fn) { watcherHandlers.change = fn; },
  onDidDelete(fn) { watcherHandlers.delete = fn; },
  dispose() {},
});
vscode.workspace.onDidOpenTextDocument = () => ({ dispose() {} });
vscode.workspace.openTextDocument = async (uri) => {
  const text = fs.readFileSync(uri.fsPath, "utf8");
  return { getText: () => text };
};

// The run handler spawns `linBin`. Rather than making the fake `lin` script executable (a
// shebang breaks with spaces in the node path, and isn't portable), we hand the handler a sentinel
// linBin and route it to `node <script>` here.
const cp = require("child_process");
const FAKE_LIN = "fake-lin-sentinel";
const realSpawn = cp.spawn;
cp.spawn = (cmd, args, opts) => cmd === FAKE_LIN
  ? realSpawn(process.execPath, [fakeLinScript, ...args], opts)
  : realSpawn(cmd, args, opts);

const { _test } = require(path.join(__dirname, "..", "client.js"));
const {
  setupTestController, registerTestCommands, workbenchTestId, runScopeKey, testTreeSyncDelay,
  TEST_GROUP_RUN, collectLinTestFiles,
} = _test;

// --- Fixtures --------------------------------------------------------------------------------

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "lin-vscode-testcmds-"));
const proj = path.join(tmp, "proj");
fs.mkdirSync(path.join(proj, "sub"), { recursive: true });
const fileA = path.join(proj, "a.test.lin");
fs.writeFileSync(fileA, [
  'val s = suite("math", [',
  '  test("adds", () => [ expect(1 + 1).toBe(2) ]),',
  '  test("subs", () => [ expect(1 - 1).toBe(0) ]),',
  "])",
  'test("loose", () => [ expect(true).toBe(true) ])',
  '[1, 2].map(n => test("case ${n}", () => [ expect(n > 0).toBe(true) ]))',
  "",
].join("\n"));
const fileB = path.join(proj, "sub", "b.test.lin");
fs.writeFileSync(fileB, 'test("bee", () => [ expect(1).toBe(1) ])\n');
const mainLin = path.join(proj, "main.lin");
fs.writeFileSync(mainLin, 'print("hi")\n');

// A fake `lin test`: records its argv, optionally sleeps, then reports a passing test record for
// every `--filter-test` name (or, unfiltered, every `test("…")` in the files it was given).
const argvLog = path.join(tmp, "argv.log");
const fakeLinScript = path.join(tmp, "fake lin.js"); // a space on purpose
fs.writeFileSync(fakeLinScript, `
const fs = require("fs");
const args = process.argv.slice(2);
fs.appendFileSync(${JSON.stringify(argvLog)}, JSON.stringify(args) + "\\n");
const files = [], filters = [];
for (let i = 1; i < args.length; i++) {
  if (args[i] === "--filter-test") filters.push(args[++i]);
  else if (args[i] === "--reporter") i++;
  else files.push(args[i]);
}
const emit = () => {
  for (const f of files) {
    // Interpolated names expand like the real runner would: case \${n} -> case 1, case 2.
    const names = filters.length ? filters
      : [...fs.readFileSync(f, "utf8").matchAll(/test\\("([^"]*)"/g)].flatMap((m) =>
          m[1].includes("\${n}") ? [1, 2].map((n) => m[1].replace("\${n}", n)) : [m[1]]);
    for (const name of names) {
      console.log(JSON.stringify({ event: "test", file: f, name, status: "pass", durationMs: 1 }));
    }
    console.log(JSON.stringify({ event: "file", file: f, status: "pass" }));
  }
};
// FAKE_LIN_FLUSH_ON_TERM: like a dying runner, flush (passing) results when killed.
if (process.env.FAKE_LIN_FLUSH_ON_TERM) process.on("SIGTERM", () => { emit(); process.exit(0); });
const delay = Number(process.env.FAKE_LIN_DELAY_MS || 0);
if (delay) setTimeout(emit, delay); else emit();
`);
const readArgv = () => fs.existsSync(argvLog)
  ? fs.readFileSync(argvLog, "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l))
  : [];

// --- Harness ---------------------------------------------------------------------------------

const context = { subscriptions: [] };
setupTestController(context, FAKE_LIN);
registerTestCommands(context, controller);

const tests = [];
const test = (name, fn) => tests.push({ name, fn });

function reset() {
  serviceCalls.length = 0; executed.length = 0; runs.length = 0;
  warnings.length = 0; errors.length = 0;
  if (fs.existsSync(argvLog)) fs.unlinkSync(argvLog);
  delete process.env.FAKE_LIN_DELAY_MS;
  delete process.env.FAKE_LIN_FLUSH_ON_TERM;
  serviceDrops = 0;
}
const cmd = (id) => {
  const fn = registered.get(id);
  assert.ok(fn, `${id} must be registered`);
  return fn;
};
const passedIds = (run) => [...run.states].filter(([, s]) => s === "passed").map(([id]) => id).sort();
const idOf = (file, name) => `${file}::${name}`;
const fileUriString = (f) => "file://" + f;

// --- Tests -----------------------------------------------------------------------------------

test("workbenchTestId joins the controller id and item path with NUL", () => {
  const f = new FakeItem("/x.test.lin", "x", undefined);
  const s = new FakeItem("/x.test.lin::suite::s", "s", undefined);
  const t = new FakeItem("/x.test.lin::t", "t", undefined);
  f.children.add(s); s.children.add(t); f.parent = undefined;
  assert.strictEqual(workbenchTestId("lin", f), "lin\0/x.test.lin");
  assert.strictEqual(workbenchTestId("lin", t), "lin\0/x.test.lin\0/x.test.lin::suite::s\0/x.test.lin::t");
  assert.strictEqual(TEST_GROUP_RUN, 2, "TestRunProfileBitset.Run");
});

test("runScopeKey: same items in any order are one scope; kind and project-wide differ", () => {
  const a = new FakeItem("a", "a"), b = new FakeItem("b", "b");
  assert.strictEqual(runScopeKey({ include: [a, b] }, "run"), runScopeKey({ include: [b, a] }, "run"));
  assert.notStrictEqual(runScopeKey({ include: [a] }, "run"), runScopeKey({ include: [a] }, "coverage"));
  assert.notStrictEqual(runScopeKey({ include: [a] }, "run"), runScopeKey({}, "run"));
});

test("lin.testFile runs the active file through the test service", async () => {
  vscode.window.activeTextEditor = { document: { uri: vscode.Uri.file(fileA) } };
  await cmd("lin.testFile")();
  assert.deepStrictEqual(serviceCalls, [{ group: 2, ids: [`lin\0${fileA}`] }]);
  assert.strictEqual(runs.length, 1);
  assert.deepStrictEqual(readArgv(), [["test", fileA, "--reporter", "json"]]);
  assert.deepStrictEqual(passedIds(runs[0]), [
    idOf(fileA, "adds"), idOf(fileA, "case 1"), idOf(fileA, "case 2"), idOf(fileA, "loose"), idOf(fileA, "subs"),
  ]);
  assert.ok(runs[0].ended);
});

test("lin.testFile on a non-test file warns and starts nothing", async () => {
  vscode.window.activeTextEditor = { document: { uri: vscode.Uri.file(mainLin) } };
  await cmd("lin.testFile")();
  assert.strictEqual(serviceCalls.length, 0);
  assert.strictEqual(warnings.length, 1);
});

test("lin.runTest (CodeLens) targets exactly that TestItem by id and narrows with --filter-test", async () => {
  vscode.window.activeTextEditor = undefined; // must not depend on the cursor / active editor
  await cmd("lin.runTest")(fileUriString(fileA), "subs");
  assert.deepStrictEqual(serviceCalls, [{
    group: 2, ids: [`lin\0${fileA}\0${idOf(fileA, "suite::math")}\0${idOf(fileA, "subs")}`],
  }]);
  assert.deepStrictEqual(readArgv(), [["test", fileA, "--reporter", "json", "--filter-test", "subs"]]);
  assert.deepStrictEqual(passedIds(runs[0]), [idOf(fileA, "subs")]);
});

test("lin.runTest on a not-statically-discovered name creates the item before the run", async () => {
  await cmd("lin.runTest")(fileUriString(fileA), "dynamic 7");
  assert.deepStrictEqual(serviceCalls[0].ids, [`lin\0${fileA}\0${idOf(fileA, "dynamic 7")}`]);
  assert.deepStrictEqual(passedIds(runs[0]), [idOf(fileA, "dynamic 7")]);
});

test("lin.runSuite (CodeLens) runs the discovered suite item", async () => {
  await cmd("lin.runSuite")(fileUriString(fileA), "math", ["adds", "subs"]);
  assert.deepStrictEqual(serviceCalls[0].ids, [`lin\0${fileA}\0${idOf(fileA, "suite::math")}`]);
  assert.deepStrictEqual(readArgv(), [["test", fileA, "--reporter", "json", "--filter-test", "adds", "--filter-test", "subs"]]);
  assert.deepStrictEqual(passedIds(runs[0]), [idOf(fileA, "adds"), idOf(fileA, "subs")]);
});

test("lin.runSuite for an undiscovered suite runs its member items", async () => {
  await cmd("lin.runSuite")(fileUriString(fileA), "ghost", ["adds", "loose"]);
  assert.deepStrictEqual(serviceCalls[0].ids, [
    `lin\0${fileA}\0${idOf(fileA, "suite::math")}\0${idOf(fileA, "adds")}`,
    `lin\0${fileA}\0${idOf(fileA, "loose")}`,
  ]);
  assert.deepStrictEqual(passedIds(runs[0]), [idOf(fileA, "adds"), idOf(fileA, "loose")]);
});

test("lin.testProject runs the controller root (whole project)", async () => {
  await cmd("lin.testProject")();
  assert.deepStrictEqual(serviceCalls, [{ group: 2, ids: ["lin"] }]);
  assert.strictEqual(runs[0].request.include, undefined);
});

test("lin.test (beaker) on a .test.lin file runs that file", async () => {
  vscode.window.activeTextEditor = { document: { uri: vscode.Uri.file(fileB) } };
  await cmd("lin.test")();
  assert.deepStrictEqual(serviceCalls[0].ids, [`lin\0${fileB}`]);
  assert.deepStrictEqual(passedIds(runs[0]), [idOf(fileB, "bee")]);
  assert.ok(!executed.some((id) => /terminal/i.test(id)));
});

test("lin.test (beaker) on another .lin file runs the tests under its directory", async () => {
  vscode.window.activeTextEditor = { document: { uri: vscode.Uri.file(mainLin) } };
  await cmd("lin.test")();
  assert.deepStrictEqual(serviceCalls[0].ids, [`lin\0${fileA}`, `lin\0${fileB}`]);
  assert.deepStrictEqual(readArgv(), [["test", fileA, fileB, "--reporter", "json"]]);
});

test("lin.test uses the explorer resource it was invoked on over the active editor", async () => {
  vscode.window.activeTextEditor = { document: { uri: vscode.Uri.file(mainLin) } };
  await cmd("lin.test")(vscode.Uri.file(fileB));
  assert.deepStrictEqual(serviceCalls[0].ids, [`lin\0${fileB}`]);
});

test("Rerun Last Run replays the recorded ids and runs the same narrowed test", async () => {
  await cmd("lin.runTest")(fileUriString(fileA), "adds");
  const first = serviceCalls[0].ids;
  await rerunLastRun();
  assert.deepStrictEqual(serviceCalls[1].ids, first);
  assert.strictEqual(runs.length, 2);
  assert.deepStrictEqual(passedIds(runs[1]), [idOf(fileA, "adds")]);
  assert.deepStrictEqual(readArgv()[1], ["test", fileA, "--reporter", "json", "--filter-test", "adds"]);
});

test("the run waits out the tree-sync debounce after creating items", async () => {
  const t0 = Date.now();
  await cmd("lin.runTest")(fileUriString(fileA), "fresh name");
  assert.ok(Date.now() - t0 >= 240, "must not request the run before the new item is synced");
  assert.ok(testTreeSyncDelay(Date.now() + 1000) === 0);
});

test("starting the same scope again supersedes (kills) the earlier run", async () => {
  process.env.FAKE_LIN_DELAY_MS = "5000";
  const first = cmd("lin.runTest")(fileUriString(fileA), "loose");
  // Wait until the first run's child has been spawned.
  while (runs.length < 1) await new Promise((r) => setTimeout(r, 10));
  process.env.FAKE_LIN_DELAY_MS = "0";
  const t0 = Date.now();
  await Promise.all([first, cmd("lin.runTest")(fileUriString(fileA), "loose")]);
  assert.ok(Date.now() - t0 < 4000, "the superseded child must be killed, not waited for");
  assert.strictEqual(runs.length, 2);
  assert.ok(runs[0].ended && runs[1].ended);
  assert.deepStrictEqual(passedIds(runs[0]), []);
  assert.strictEqual(runs[0].states.get(idOf(fileA, "loose")), "skipped");
  assert.deepStrictEqual(passedIds(runs[1]), [idOf(fileA, "loose")]);
  assert.deepStrictEqual(errors, [], "a superseded run must not report 'no tests ran'");
});

test("a superseded run ends at once and ignores what its dying child still flushes", async () => {
  process.env.FAKE_LIN_DELAY_MS = "5000";
  process.env.FAKE_LIN_FLUSH_ON_TERM = "1";
  const first = cmd("lin.runTest")(fileUriString(fileA), "adds");
  while (runs.length < 1) await new Promise((r) => setTimeout(r, 10));
  await new Promise((r) => setTimeout(r, 150)); // let the child install its SIGTERM handler
  process.env.FAKE_LIN_DELAY_MS = "0";
  const second = cmd("lin.runTest")(fileUriString(fileA), "adds");
  while (runs.length < 2) await new Promise((r) => setTimeout(r, 10));
  assert.ok(runs[0].ended, "the superseded run is ended when superseded, not when its child exits");
  await Promise.all([first, second]);
  await new Promise((r) => setTimeout(r, 200)); // the killed child's flush has arrived by now
  const id = idOf(fileA, "adds");
  assert.deepStrictEqual(runs[0].history.filter(([i]) => i === id).map(([, st]) => st), ["enqueued", "skipped"]);
  assert.strictEqual(runs[1].states.get(id), "passed");
  assert.ok(/Superseded/.test(runs[0].output));
  for (const r of runs) assert.deepStrictEqual(r.lateReports, [], "nothing is reported after a run ends");
});

test("a different scope does not cancel an in-flight run", async () => {
  process.env.FAKE_LIN_DELAY_MS = "300";
  await Promise.all([
    cmd("lin.runTest")(fileUriString(fileA), "adds"),
    cmd("lin.runTest")(fileUriString(fileB), "bee"),
  ]);
  assert.deepStrictEqual(passedIds(runs[0]), [idOf(fileA, "adds")]);
  assert.deepStrictEqual(passedIds(runs[1]), [idOf(fileB, "bee")]);
});

test("Stop (the service's token) ends the run with its tests skipped, no 'no tests ran' error", async () => {
  process.env.FAKE_LIN_DELAY_MS = "5000";
  const t0 = Date.now();
  const p = cmd("lin.testFile")(vscode.Uri.file(fileB));
  while (tokens.length === 0 || runs.length === 0) await new Promise((r) => setTimeout(r, 10));
  await new Promise((r) => setTimeout(r, 50));
  tokens[tokens.length - 1].cancel();
  await p;
  assert.ok(Date.now() - t0 < 4000);
  assert.ok(runs[0].ended);
  assert.strictEqual(runs[0].states.get(idOf(fileB, "bee")), "skipped");
  assert.deepStrictEqual(errors, []);
});

test("an on-demand item (interpolated name) survives a save, so Rerun Last Run still runs it", async () => {
  await cmd("lin.runTest")(fileUriString(fileA), "case 1");
  assert.deepStrictEqual(passedIds(runs[0]), [idOf(fileA, "case 1")]);
  // Save: the watcher re-reads the file and rebuilds its children from the text.
  watcherHandlers.change(vscode.Uri.file(fileA));
  await new Promise((r) => setTimeout(r, 20));
  await rerunLastRun(); // asserts every replayed id still names an item
  assert.strictEqual(runs.length, 2);
  assert.deepStrictEqual(passedIds(runs[1]), [idOf(fileA, "case 1")]);
  assert.deepStrictEqual(readArgv()[1], ["test", fileA, "--reporter", "json", "--filter-test", "case 1"]);
});

test("on-demand suite members also survive a save", async () => {
  await cmd("lin.runSuite")(fileUriString(fileA), "ghost", ["ghost member"]);
  watcherHandlers.change(vscode.Uri.file(fileA));
  await new Promise((r) => setTimeout(r, 20));
  await rerunLastRun();
  assert.strictEqual(runs.length, 2);
  assert.deepStrictEqual(readArgv()[1], ["test", fileA, "--reporter", "json", "--filter-test", "ghost member"]);
});

test("a whole-file run prunes on-demand names the file no longer reports", async () => {
  await cmd("lin.runTest")(fileUriString(fileA), "renamed away");
  const fileItem = controller.items.get(fileA);
  const has = (name) => {
    let f = false;
    const walk = (it) => it.children.forEach((c) => { if (c.id === idOf(fileA, name)) f = true; walk(c); });
    walk(fileItem);
    return f;
  };
  assert.ok(has("renamed away"));
  await cmd("lin.testFile")(vscode.Uri.file(fileA));
  assert.ok(!has("renamed away"), "stale on-demand item is dropped");
  assert.ok(has("case 1"), "a name the run did report is kept");
  watcherHandlers.change(vscode.Uri.file(fileA));
  await new Promise((r) => setTimeout(r, 20));
  assert.ok(!has("renamed away"), "and is not re-attached on the next refresh");
});

test("if the service doesn't start the run, retry once", async () => {
  serviceDrops = 1;
  await cmd("lin.runTest")(fileUriString(fileA), "adds");
  assert.strictEqual(serviceCalls.length, 2);
  assert.deepStrictEqual(passedIds(runs[0]), [idOf(fileA, "adds")]);
  assert.deepStrictEqual(warnings, []);
});

test("if the service still doesn't start the run, warn instead of doing nothing", async () => {
  serviceDrops = 2;
  await cmd("lin.runTest")(fileUriString(fileA), "adds");
  assert.strictEqual(serviceCalls.length, 2);
  assert.strictEqual(runs.length, 0);
  assert.strictEqual(warnings.length, 1);
  assert.ok(/did not start/.test(warnings[0]));
});

test("test and suite items span their whole call (Run Test at Cursor)", () => {
  const fileItem = controller.items.get(fileA);
  const suite = fileItem.children.get(idOf(fileA, "suite::math"));
  assert.deepStrictEqual([suite.range.start.line, suite.range.end.line], [0, 3]);
  const adds = suite.children.get(idOf(fileA, "adds"));
  assert.deepStrictEqual([adds.range.start.line, adds.range.start.character, adds.range.end.line], [1, 2, 1]);
  assert.strictEqual(adds.range.end.character, '  test("adds", () => [ expect(1 + 1).toBe(2) ]),'.length);
});

test("beaker on a non-test file resolves each file into the suite-grouped tree first", async () => {
  const dir = path.join(tmp, "fresh");
  fs.mkdirSync(dir);
  const f = path.join(dir, "c.test.lin");
  fs.writeFileSync(f, 'suite("grp", [\n  test("one", () => [ x ]),\n])\n');
  fs.writeFileSync(path.join(dir, "app.lin"), "");
  vscode.window.activeTextEditor = { document: { uri: vscode.Uri.file(path.join(dir, "app.lin")) } };
  await cmd("lin.test")();
  const fileItem = controller.items.get(f);
  assert.strictEqual(fileItem.canResolveChildren, false);
  const grp = fileItem.children.get(idOf(f, "suite::grp"));
  assert.ok(grp && grp.children.get(idOf(f, "one")), "test is under its suite");
  assert.strictEqual(runs[0].states.get(idOf(f, "one")), "passed");
  assert.strictEqual(fileItem.children.get(idOf(f, "one")), undefined, "no flat duplicate");
});

test("beaker selects the same files as `lin test <dir>` (dot-dirs, node_modules, target, symlinks)", async () => {
  const dir = path.join(tmp, "sel");
  for (const d of [".hidden", "node_modules/pkg", "target/x", "real"]) fs.mkdirSync(path.join(dir, d), { recursive: true });
  const want = [".hidden/h.test.lin", "node_modules/pkg/n.test.lin", "target/x/t.test.lin", "real/r.test.lin", "top.test.lin"]
    .map((r) => path.join(dir, r));
  for (const f of want) fs.writeFileSync(f, 'test("t", () => [ x ])\n');
  fs.writeFileSync(path.join(dir, "not-a-test.lin"), "");
  fs.symlinkSync(path.join(dir, "real"), path.join(dir, "link"));
  fs.symlinkSync(dir, path.join(dir, "real", "loop")); // a cycle must terminate
  const got = await collectLinTestFiles(dir);
  for (const f of want) assert.ok(got.includes(f), `missing ${f}`);
  assert.ok(got.includes(path.join(dir, "link", "r.test.lin")), "follows a symlinked dir like the CLI");
  assert.ok(!got.some((f) => f.endsWith("not-a-test.lin")));
  assert.deepStrictEqual(got, [...got].sort());
});

test("every entry point is a registered command and none bypasses the service", () => {
  for (const id of ["lin.test", "lin.testFile", "lin.testProject", "lin.runTest", "lin.runSuite"]) cmd(id);
  const src = fs.readFileSync(path.join(__dirname, "..", "client.js"), "utf8");
  assert.ok(!/new TestRunRequest\(/.test(src), "no hand-built TestRunRequest may bypass the service");
});

(async () => {
  let failures = 0;
  for (const t of tests) {
    reset();
    tokens.length = 0;
    try {
      await t.fn();
      console.log(`  ok   ${t.name}`);
    } catch (err) {
      failures++;
      console.log(`  FAIL ${t.name}: ${err.stack || err.message}`);
    }
  }
  fs.rmSync(tmp, { recursive: true, force: true });
  if (failures) {
    console.log(`\n${failures} failure(s)`);
    process.exit(1);
  }
  console.log(`\nall ${tests.length} passed`);
})();
