"use strict";

// The Lin debug configuration providers: F5 / Ctrl+F5 / the Run and Debug view must work on an
// open .lin file with NO launch.json.
//
//   - resolveDebugConfiguration fills an empty config (`{}`, or `{ noDebug: true }` for Ctrl+F5)
//     with the "Debug Lin file" config when a .lin editor is active;
//   - a `noDebug` config runs the program via `lin run` in a terminal (like `lin.run`), never
//     touches CodeLLDB, and returns undefined so no debug session starts;
//   - the Dynamic provider offers "Lin: Debug current file" without a launch.json;
//   - `lin.debug` starts a session with the default config for the given/active file.
//
// Plain Node, no VS Code host: we fake the handful of vscode APIs the providers touch.

const { vscode } = require("./stubVscode");
const assert = require("assert");
const path = require("path");

// --- Fakes (installed before client.js destructures `vscode` at load time) ---------------------

const log = { terminals: [], errors: [], warnings: [], tasks: [], debugStarts: [], codelldbChecks: 0 };
let codelldbInstalled = true;

vscode.window.createTerminal = (opts) => {
  const t = { opts, sent: [], shown: false, show() { this.shown = true; }, sendText(x) { this.sent.push(x); } };
  log.terminals.push(t);
  return t;
};
vscode.window.showErrorMessage = async (msg) => { log.errors.push(msg); return undefined; };
vscode.window.showWarningMessage = async (msg) => { log.warnings.push(msg); return undefined; };
vscode.window.showInformationMessage = async () => undefined;
vscode.extensions = {
  getExtension: (id) => {
    log.codelldbChecks++;
    return codelldbInstalled && id === "vadimcn.vscode-lldb" ? { id } : undefined;
  },
};
vscode.tasks.executeTask = (task) => {
  log.tasks.push(task);
  return Promise.resolve({ task });
};
vscode.tasks.onDidEndTaskProcess = (fn) => {
  // Complete every build successfully on the next tick.
  setTimeout(() => log.tasks.length && Promise.resolve().then(async () => {
    fn({ execution: await vscode.tasks.executeTask.last, exitCode: 0 });
  }), 0);
  return { dispose() {} };
};
vscode.debug.startDebugging = async (folder, config) => { log.debugStarts.push({ folder, config }); return true; };
vscode.DebugConfigurationProviderTriggerKind = { Initial: 1, Dynamic: 2 };
vscode.Uri = { file: (p) => ({ fsPath: p }), parse: (s) => ({ toString: () => s }) };
vscode.workspace.getWorkspaceFolder = (uri) =>
  uri.fsPath.startsWith("/ws/") ? { uri: { fsPath: "/ws" }, name: "ws" } : undefined;
vscode.ShellExecution = class { constructor(cmd, args) { this.cmd = cmd; this.args = args; } };
vscode.ShellQuoting = { Strong: 2 };
vscode.TaskScope = { Workspace: 2 };
vscode.Task = class {
  constructor(def, scope, name, source, exec) { Object.assign(this, { def, scope, name, source, exec }); }
};

// Make executeTask return the same promise the end-event handler compares against.
{
  const orig = vscode.tasks.executeTask;
  vscode.tasks.executeTask = (task) => {
    const p = orig(task);
    vscode.tasks.executeTask.last = p;
    return p;
  };
}

const { _test } = require(path.join(__dirname, "..", "client.js"));
const { makeDebugConfigProvider, makeDynamicDebugConfigProvider, debugLinFile, targetLinFile } = _test;

const LIN_BIN = "/opt/lin/bin/lin";
const context = { extensionPath: "/ext" };
const provider = makeDebugConfigProvider(LIN_BIN, context);

const setActive = (fsPath) => {
  vscode.window.activeTextEditor = fsPath ? { document: { uri: { fsPath } } } : undefined;
};
const folder = { uri: { fsPath: "/ws" }, name: "ws" };

const tests = [];
const test = (name, fn) => tests.push({ name, fn });

function reset() {
  log.terminals.length = 0;
  log.errors.length = 0;
  log.warnings.length = 0;
  log.tasks.length = 0;
  log.debugStarts.length = 0;
  log.codelldbChecks = 0;
  codelldbInstalled = true;
  setActive(undefined);
}

// --- resolveDebugConfiguration (pre-substitution) ---------------------------------------------

test("F5 with no launch.json: an empty config is filled with the Debug Lin file config", () => {
  setActive("/ws/main.lin");
  const got = provider.resolveDebugConfiguration(folder, {});
  assert.strictEqual(got.type, "lin");
  assert.strictEqual(got.request, "launch");
  assert.strictEqual(got.name, "Debug Lin file");
  assert.strictEqual(got.source, "${file}");
  assert.strictEqual(got.program, "${fileDirname}/${fileBasenameNoExtension}");
  assert.strictEqual(got.cwd, "${workspaceFolder}");
  assert.ok(!got.noDebug);
});

test("Ctrl+F5 with no launch.json: noDebug survives the fill-in", () => {
  setActive("/ws/main.lin");
  const got = provider.resolveDebugConfiguration(folder, { noDebug: true });
  assert.strictEqual(got.type, "lin");
  assert.strictEqual(got.noDebug, true);
});

test("no workspace folder: cwd is left unset (${workspaceFolder} would not resolve)", () => {
  setActive("/loose/main.lin");
  const got = provider.resolveDebugConfiguration(undefined, {});
  assert.strictEqual(got.type, "lin");
  assert.ok(!("cwd" in got));
});

test("an empty config with no .lin editor aborts silently (undefined, not null) with a message", () => {
  setActive("/ws/README.md");
  const got = provider.resolveDebugConfiguration(folder, {});
  assert.strictEqual(got, undefined);
  assert.strictEqual(log.errors.length, 1);
});

test("a launch.json config passes through unchanged", () => {
  setActive("/ws/main.lin");
  const cfg = { type: "lin", request: "launch", name: "Custom", source: "/ws/other.lin", args: ["x"] };
  assert.strictEqual(provider.resolveDebugConfiguration(folder, cfg), cfg);
});

// --- resolveDebugConfigurationWithSubstitutedVariables ----------------------------------------

test("noDebug runs `lin run` in a terminal with args/cwd, skips CodeLLDB, and starts no session", async () => {
  codelldbInstalled = false; // must not matter for Run Without Debugging
  const got = await provider.resolveDebugConfigurationWithSubstitutedVariables(folder, {
    type: "lin", request: "launch", name: "Debug Lin file", noDebug: true,
    source: "/ws/my app/main.lin", program: "/ws/my app/main", cwd: "/ws/data", args: ["a b", "c"],
  });
  assert.strictEqual(got, undefined);
  assert.strictEqual(log.codelldbChecks, 0, "Run Without Debugging must not check for CodeLLDB");
  assert.strictEqual(log.tasks.length, 0, "no `lin build --debug` for Run Without Debugging");
  assert.strictEqual(log.errors.length, 0);
  assert.strictEqual(log.terminals.length, 1);
  const t = log.terminals[0];
  assert.strictEqual(t.opts.cwd, "/ws/data");
  assert.ok(t.shown);
  if (process.platform !== "win32") {
    assert.deepStrictEqual(t.sent, [`'${LIN_BIN}' run '/ws/my app/main.lin' -- 'a b' 'c'`]);
  }
});

test("noDebug with no args sends exactly what lin.run sends", async () => {
  const got = await provider.resolveDebugConfigurationWithSubstitutedVariables(folder, {
    type: "lin", request: "launch", name: "x", noDebug: true, source: "/ws/main.lin",
  });
  assert.strictEqual(got, undefined);
  assert.strictEqual(log.terminals[0].opts.cwd, "/ws", "same default cwd as F5: the workspace folder");
  assert.ok(!("env" in log.terminals[0].opts));
  assert.strictEqual(log.warnings.length, 0);
  if (process.platform !== "win32") {
    assert.deepStrictEqual(log.terminals[0].sent, [`'${LIN_BIN}' run '/ws/main.lin'`]);
  }
});

test("a non-.lin source (e.g. ${file} on a markdown editor) is refused", async () => {
  const got = await provider.resolveDebugConfigurationWithSubstitutedVariables(folder, {
    type: "lin", request: "launch", name: "x", noDebug: true, source: "/ws/README.md",
  });
  assert.strictEqual(got, undefined);
  assert.strictEqual(log.terminals.length, 0);
  assert.strictEqual(log.errors.length, 1);
  assert.match(log.errors[0], /README\.md/);
});

test("debug path still requires CodeLLDB and aborts cleanly without it", async () => {
  codelldbInstalled = false;
  const got = await provider.resolveDebugConfigurationWithSubstitutedVariables(folder, {
    type: "lin", request: "launch", name: "x", source: "/ws/main.lin",
  });
  assert.strictEqual(got, undefined);
  assert.ok(log.codelldbChecks > 0);
  assert.strictEqual(log.tasks.length, 0);
});

test("debug path builds with --debug and hands an lldb config to CodeLLDB", async () => {
  const got = await provider.resolveDebugConfigurationWithSubstitutedVariables(folder, {
    type: "lin", request: "launch", name: "Debug Lin file", source: "/ws/main.lin", args: ["q"],
  });
  assert.strictEqual(log.tasks.length, 1);
  const argv = log.tasks[0].exec.args.map((a) => a.value);
  assert.deepStrictEqual(argv, ["build", "/ws/main.lin", "--debug", "-o", "/ws/main"]);
  assert.strictEqual(got.type, "lldb");
  assert.strictEqual(got.program, "/ws/main");
  assert.deepStrictEqual(got.args, ["q"]);
  assert.strictEqual(got.cwd, "/ws");
  assert.strictEqual(log.terminals.length, 0);
});

// --- Dynamic provider + lin.debug -------------------------------------------------------------

test("dynamic provider offers 'Lin: Debug current file' without a launch.json", () => {
  setActive("/ws/main.lin");
  const configs = makeDynamicDebugConfigProvider().provideDebugConfigurations(folder);
  assert.strictEqual(configs.length, 1);
  assert.strictEqual(configs[0].name, "Lin: Debug current file");
  assert.strictEqual(configs[0].type, "lin");
  assert.strictEqual(configs[0].request, "launch");
  assert.strictEqual(configs[0].source, "${file}");
  assert.strictEqual(configs[0].cwd, "${workspaceFolder}");
});

test("dynamic provider omits cwd with no folder open (${workspaceFolder} would not resolve)", () => {
  setActive("/loose/main.lin");
  const configs = makeDynamicDebugConfigProvider().provideDebugConfigurations(undefined);
  assert.strictEqual(configs.length, 1);
  assert.ok(!("cwd" in configs[0]));
});

test("dynamic provider offers nothing while a non-.lin file is active", () => {
  setActive("/ws/README.md");
  assert.deepStrictEqual(makeDynamicDebugConfigProvider().provideDebugConfigurations(folder), []);
  setActive(undefined);
  assert.deepStrictEqual(makeDynamicDebugConfigProvider().provideDebugConfigurations(folder), []);
});

test("debug path with no cwd and no folder defaults cwd to the source's directory", async () => {
  const got = await provider.resolveDebugConfigurationWithSubstitutedVariables(undefined, {
    type: "lin", request: "launch", name: "x", source: "/loose/dir/main.lin",
  });
  assert.strictEqual(got.cwd, "/loose/dir");
  assert.strictEqual(got.program, path.join("/loose/dir", "main"));
});

test("Ctrl+F5 with no cwd and no folder uses the same default as F5 (the source's directory)", async () => {
  await provider.resolveDebugConfigurationWithSubstitutedVariables(undefined, {
    type: "lin", request: "launch", name: "x", noDebug: true, source: "/loose/dir/main.lin",
  });
  assert.strictEqual(log.terminals[0].opts.cwd, "/loose/dir");
});

test("Ctrl+F5 honours env and warns that preLaunchTask/postDebugTask are not run", async () => {
  const got = await provider.resolveDebugConfigurationWithSubstitutedVariables(folder, {
    type: "lin", request: "launch", name: "x", noDebug: true, source: "/ws/main.lin",
    env: { FOO: "bar" }, preLaunchTask: "gen", postDebugTask: "clean",
  });
  assert.strictEqual(got, undefined);
  assert.deepStrictEqual(log.terminals[0].opts.env, { FOO: "bar" });
  assert.strictEqual(log.warnings.length, 1);
  assert.match(log.warnings[0], /preLaunchTask/);
  assert.match(log.warnings[0], /postDebugTask/);
});

test("targetLinFile (lin.run / lin.build / lin.debug) prefers the menu's resource URI over the active editor", () => {
  setActive("/ws/active.lin");
  assert.deepStrictEqual(targetLinFile({ fsPath: "/ws/clicked.lin" }), { file: "/ws/clicked.lin" });
  assert.deepStrictEqual(targetLinFile(undefined), { file: "/ws/active.lin" });
  assert.ok(targetLinFile({ fsPath: "/ws/notes.md" }).error, "a non-.lin resource is refused, not swapped for the editor");
  setActive(undefined);
  assert.match(targetLinFile(undefined).error, /No active file/);
});

test("lin.run and lin.build pass the menu's resource through to runLinCommand", () => {
  // activate() can't run to completion under the stub (no Test Explorer API), so check the wiring.
  const src = require("fs").readFileSync(path.join(__dirname, "..", "client.js"), "utf8");
  assert.match(src, /registerCommand\("lin\.build", \(resource\) => runLinCommand\("build", resource\)\)/);
  assert.match(src, /registerCommand\("lin\.run", +\(resource\) => runLinCommand\("run", resource\)\)/);
  assert.match(src, /const runLinCommand = \(subcommand, resource\) => \{\s*(\/\/.*\s*)*const \{ file, error \} = targetLinFile\(resource\);/);
});

test("initial provider still generates the launch.json entry", () => {
  const configs = provider.provideDebugConfigurations(folder);
  assert.strictEqual(configs[0].name, "Debug Lin file");
  assert.strictEqual(configs[0].cwd, "${workspaceFolder}");
  assert.ok(!("cwd" in provider.provideDebugConfigurations(undefined)[0]));
});

test("lin.debug starts a lin session for the editor's file", async () => {
  await debugLinFile({ fsPath: "/ws/sub/app.lin" });
  assert.strictEqual(log.debugStarts.length, 1);
  const { folder: f, config } = log.debugStarts[0];
  assert.strictEqual(f.name, "ws");
  assert.strictEqual(config.type, "lin");
  assert.strictEqual(config.request, "launch");
  assert.strictEqual(config.source, "/ws/sub/app.lin");
  assert.strictEqual(config.program, path.join("/ws/sub", "app"));
  assert.strictEqual(config.cwd, "/ws");
});

test("lin.debug falls back to the active .lin editor, and the file's dir outside a workspace", async () => {
  setActive("/loose/x.lin");
  await debugLinFile(undefined);
  const { folder: f, config } = log.debugStarts[0];
  assert.strictEqual(f, undefined);
  assert.strictEqual(config.source, "/loose/x.lin");
  assert.strictEqual(config.cwd, "/loose");
});

test("lin.debug with no .lin file warns and starts nothing", async () => {
  setActive("/ws/README.md");
  assert.strictEqual(await debugLinFile(undefined), false);
  assert.strictEqual(log.debugStarts.length, 0);
  assert.strictEqual(log.warnings.length, 1);
});

test("package.json wires the debugger for no-launch.json use", () => {
  const pkg = require(path.join(__dirname, "..", "package.json"));
  for (const ev of ["onDebugResolve:lin", "onDebugDynamicConfigurations:lin"]) {
    assert.ok(pkg.activationEvents.includes(ev), `missing activation event ${ev}`);
  }
  assert.ok(!pkg.activationEvents.includes("onDebugInitialConfigurations"),
    "unscoped onDebugInitialConfigurations would activate Lin in every workspace creating a launch.json");
  const dbg = pkg.contributes.debuggers.find((d) => d.type === "lin");
  assert.deepStrictEqual(dbg.languages, ["lin"]);
  const run = pkg.contributes.menus["editor/title/run"].map((m) => m.command);
  assert.deepStrictEqual(run, ["lin.run", "lin.debug"]);
  const title = pkg.contributes.menus["editor/title"].map((m) => m.command);
  assert.ok(!title.includes("lin.run"), "lin.run must not also be a separate editor/title button");
  const dbgCmd = pkg.contributes.commands.find((c) => c.command === "lin.debug");
  assert.ok(dbgCmd);
  assert.ok(!dbgCmd.enablement, "lin.debug must not be disabled by unrelated debug sessions");
});

(async () => {
  let failures = 0;
  for (const t of tests) {
    reset();
    try {
      await t.fn();
      console.log(`  ok   ${t.name}`);
    } catch (err) {
      failures++;
      console.log(`  FAIL ${t.name}: ${err.stack || err.message}`);
    }
  }
  if (failures) {
    console.log(`\n${failures} failure(s)`);
    process.exit(1);
  }
  console.log(`\nall ${tests.length} passed`);
})();
