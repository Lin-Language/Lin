"use strict";

// Standalone unit test for the inlay-hint hover tooltip and hide/toggle setting logic in client.js.
// Runs under plain Node (`node test/inlayHints.test.js`) with no VS Code host; `./stubVscode`
// supplies a small `vscode` stub whose `workspace.getConfiguration` we back with an in-memory
// settings store below.

const { vscode } = require("./stubVscode");
const assert = require("assert");
const fs = require("fs");
const path = require("path");

const { _test } = require(path.join(__dirname, "..", "client.js"));
const activate = require(path.join(__dirname, "..", "client.js")).activate;
const {
  inlayHintTooltipMarkdown, pickSettingScope, nextInlayHintsEnabled, scopeField, decorateInlayHint,
  provideInlayHintsMiddleware, writeSetting, undoSetting, readSetting, rememberLinEditor, linConfigScope, forgetStaleLinEditor, getPlatformDir,
  INLAY_SETTINGS, INLAY_HIDE_CMDS, INLAY_TOGGLE_CMDS, INLAY_TOOLTIP_TRUSTED_COMMANDS,
} = _test;

// ── in-memory configuration ────────────────────────────────────────────────────

const TARGET_NAMES = { 1: "Global", 2: "Workspace", 3: "WorkspaceFolder" };
// Effective-value precedence, highest first (mirrors VS Code).
const GET_ORDER = [
  "workspaceFolderLanguageValue", "workspaceLanguageValue", "globalLanguageValue", "defaultLanguageValue",
  "workspaceFolderValue", "workspaceValue", "globalValue", "defaultValue",
];

let stores; // section -> key -> { <inspect field>: value }
let configCalls; // [{ section, scope }]
function resetConfig(initial = {}) {
  vscode.workspace.workspaceFolders = undefined;
  vscode.workspace.getWorkspaceFolder = () => undefined;
  stores = { lin: {}, editor: {}, ...JSON.parse(JSON.stringify(initial)) };
  configCalls = [];
  vscode.workspace.getConfiguration = (section, scope) => {
    configCalls.push({ section, scope });
    const store = (stores[section] = stores[section] || {});
    return {
      inspect: (key) => ({ key, ...(store[key] || {}) }),
      get: (key, fallback) => {
        const s = store[key] || {};
        for (const f of GET_ORDER) if (s[f] !== undefined) return s[f];
        return fallback;
      },
      update: async (key, value, target, overrideInLanguage) => {
        const field = scopeField(TARGET_NAMES[target], !!overrideInLanguage);
        const s = (store[key] = store[key] || {});
        if (value === undefined) delete s[field];
        else s[field] = value;
      },
    };
  };
}
const at = (section, key) => stores[section][key] || {};

// ── harness ────────────────────────────────────────────────────────────────────

const cases = [];
const test = (name, fn) => cases.push([name, fn]);

const linkOrder = (md) => [...md.matchAll(/\[(Hide [^\]]+)\]/g)].map((m) => m[1]);
const commandIds = (md) => [...md.matchAll(/\(command:([\w.]+)/g)].map((m) => m[1]);
const ALL_ON = { variable: true, parameter: true };

// ── tooltip markdown ───────────────────────────────────────────────────────────

test("variable hint leads with the variable link", () => {
  const md = inlayHintTooltipMarkdown("variable", ALL_ON, "linux");
  assert.deepStrictEqual(linkOrder(md), ["Hide variable type hints", "Hide parameter type hints", "Hide all type hints"]);
  assert.ok(md.startsWith("*Inferred variable type*"));
  assert.ok(md.includes("Ctrl+Alt"));
});

test("parameter hint leads with the parameter link", () => {
  const md = inlayHintTooltipMarkdown("parameter", ALL_ON, "darwin");
  assert.deepStrictEqual(linkOrder(md), ["Hide parameter type hints", "Hide variable type hints", "Hide all type hints"]);
  assert.ok(md.startsWith("*Inferred parameter type*"));
  assert.ok(md.includes("Ctrl+Option"));
});

test("links only for kinds that are currently enabled", () => {
  const md = inlayHintTooltipMarkdown("parameter", { variable: false, parameter: true }, "linux");
  assert.deepStrictEqual(linkOrder(md), ["Hide parameter type hints", "Hide all type hints"]);
});

test("untagged hint (older server) gets all links, no heading", () => {
  const md = inlayHintTooltipMarkdown(undefined, ALL_ON, "linux");
  assert.strictEqual(linkOrder(md).length, 3);
  assert.ok(md.startsWith("[Hide variable type hints]"));
});

test("every command link is in the trusted allow-list (and only those)", () => {
  for (const kind of ["variable", "parameter", undefined]) {
    for (const id of commandIds(inlayHintTooltipMarkdown(kind, ALL_ON, "linux"))) {
      assert.ok(INLAY_TOOLTIP_TRUSTED_COMMANDS.includes(id), id);
    }
  }
  assert.deepStrictEqual([...INLAY_TOOLTIP_TRUSTED_COMMANDS].sort(), Object.values(INLAY_HIDE_CMDS).sort());
});

// ── decorateInlayHint / middleware ─────────────────────────────────────────────

test("decorateInlayHint attaches a trusted, cached tooltip and keeps the label", () => {
  const h1 = decorateInlayHint({ label: ": Int", data: { linHintKind: "parameter" } }, ALL_ON);
  const h2 = decorateInlayHint({ label: ": Str", data: { linHintKind: "parameter" } }, ALL_ON);
  assert.strictEqual(h1.label, ": Int");
  assert.ok(h1.tooltip instanceof vscode.MarkdownString);
  assert.deepStrictEqual(h1.tooltip.isTrusted, { enabledCommands: INLAY_TOOLTIP_TRUSTED_COMMANDS });
  assert.ok(h1.tooltip.value.startsWith("*Inferred parameter type*"));
  assert.strictEqual(h1.tooltip, h2.tooltip, "same kind/flags should reuse one MarkdownString");
  const v = decorateInlayHint({ label: ": Int", data: { linHintKind: "variable" } }, ALL_ON);
  assert.notStrictEqual(v.tooltip, h1.tooltip);
});

test("decorateInlayHint keeps a server tooltip (escaped plain text) above the links", () => {
  const h = decorateInlayHint({ label: ": Int", tooltip: "a*b", data: { linHintKind: "variable" } }, ALL_ON);
  assert.ok(h.tooltip.value.startsWith("a\\*b\n\n*Inferred variable type*"), h.tooltip.value);
  assert.deepStrictEqual(h.tooltip.isTrusted, { enabledCommands: INLAY_TOOLTIP_TRUSTED_COMMANDS });
  const m = decorateInlayHint({ tooltip: new vscode.MarkdownString("**md**") }, ALL_ON);
  assert.ok(m.tooltip.value.startsWith("**md**\n\n[Hide variable type hints]"), m.tooltip.value);
});

test("middleware: data tag -> tooltip, honouring current settings", async () => {
  resetConfig({ lin: { "inlayHints.variableTypes": { globalValue: false } } });
  const served = [{ label: ": Int", data: { linHintKind: "parameter" } }, { label: ": Str" }];
  let nextArgs;
  const out = await provideInlayHintsMiddleware("doc", "range", "tok", async (...args) => {
    nextArgs = args;
    return served;
  });
  assert.deepStrictEqual(nextArgs, ["doc", "range", "tok"]);
  assert.strictEqual(out, served);
  assert.deepStrictEqual(linkOrder(out[0].tooltip.value), ["Hide parameter type hints", "Hide all type hints"]);
  assert.deepStrictEqual(linkOrder(out[1].tooltip.value), ["Hide parameter type hints", "Hide all type hints"]);
  assert.strictEqual(await provideInlayHintsMiddleware("d", "r", "t", async () => null), null);
});

// ── package.json wiring ────────────────────────────────────────────────────────

test("command ids and settings match package.json", () => {
  const pkg = JSON.parse(fs.readFileSync(path.join(__dirname, "..", "package.json"), "utf8"));
  const cmds = new Map(pkg.contributes.commands.map((c) => [c.command, c]));
  const titles = {
    [INLAY_TOGGLE_CMDS.variable]: "Toggle Variable Type Hints",
    [INLAY_TOGGLE_CMDS.parameter]: "Toggle Parameter Type Hints",
    [INLAY_TOGGLE_CMDS.all]: "Toggle All Inlay Hints",
  };
  for (const [id, title] of Object.entries(titles)) {
    assert.ok(cmds.has(id), `missing ${id}`);
    assert.strictEqual(cmds.get(id).title, title);
    assert.strictEqual(cmds.get(id).category, "Lin");
  }
  const hiddenFromPalette = new Set(
    pkg.contributes.menus.commandPalette.filter((m) => m.when === "false").map((m) => m.command)
  );
  for (const id of Object.values(INLAY_HIDE_CMDS)) {
    assert.ok(cmds.has(id), `missing ${id}`);
    assert.ok(hiddenFromPalette.has(id), `${id} should be hidden from the palette`);
  }
  const src = fs.readFileSync(path.join(__dirname, "..", "client.js"), "utf8");
  for (const kind of ["variable", "parameter", "all"]) {
    assert.ok(src.includes(`registerCommand(INLAY_HIDE_CMDS.${kind}`), `hide ${kind} not registered`);
    assert.ok(src.includes(`registerCommand(INLAY_TOGGLE_CMDS.${kind}`), `toggle ${kind} not registered`);
  }
  const props = pkg.contributes.configuration.properties;
  for (const spec of [INLAY_SETTINGS.variable, INLAY_SETTINGS.parameter]) {
    const prop = props[`${spec.section}.${spec.key}`];
    assert.ok(prop, `missing setting ${spec.key}`);
    // Window-scoped (no `scope`), matching `resource: false` — never written per folder.
    assert.strictEqual(prop.scope, undefined);
    assert.strictEqual(spec.resource, false);
  }
  assert.strictEqual(pkg.contributes.configurationDefaults["[lin]"]["editor.inlayHints.enabled"], "onUnlessPressed");
});

// ── scope selection ────────────────────────────────────────────────────────────

test("pickSettingScope: window-scoped lin.* never picks folder or language scopes", () => {
  const spec = INLAY_SETTINGS.variable;
  assert.deepStrictEqual(pickSettingScope(undefined, spec), { target: "Global", overrideInLanguage: false });
  assert.deepStrictEqual(
    pickSettingScope({ workspaceFolderValue: false, globalLanguageValue: true, globalValue: true }, spec),
    { target: "Global", overrideInLanguage: false }
  );
  assert.deepStrictEqual(pickSettingScope({ globalValue: true, workspaceValue: true }, spec), {
    target: "Workspace",
    overrideInLanguage: false,
  });
});

test("pickSettingScope: editor.inlayHints.enabled always lands in a [lin] scope", () => {
  const spec = INLAY_SETTINGS.all;
  assert.deepStrictEqual(pickSettingScope({ defaultLanguageValue: "onUnlessPressed" }, spec), {
    target: "Global",
    overrideInLanguage: true,
  });
  // A plain workspace value is outranked by any [lin] value -> user [lin].
  assert.deepStrictEqual(pickSettingScope({ workspaceValue: "on" }, spec), { target: "Global", overrideInLanguage: true });
  assert.deepStrictEqual(pickSettingScope({ globalLanguageValue: "on", workspaceLanguageValue: "on" }, spec), {
    target: "Workspace",
    overrideInLanguage: true,
  });
  assert.deepStrictEqual(pickSettingScope({ workspaceLanguageValue: "on", workspaceFolderLanguageValue: "on" }, spec), {
    target: "WorkspaceFolder",
    overrideInLanguage: true,
  });
});

// ── write / undo ───────────────────────────────────────────────────────────────

test("write with nothing set goes to user settings; undo removes it (no pinned value)", async () => {
  resetConfig();
  const rec = await writeSetting(INLAY_SETTINGS.variable, false);
  assert.deepStrictEqual(at("lin", "inlayHints.variableTypes"), { globalValue: false });
  assert.strictEqual(readSetting(INLAY_SETTINGS.variable), false);
  assert.strictEqual(await undoSetting(rec), true);
  assert.deepStrictEqual(at("lin", "inlayHints.variableTypes"), {});
  assert.strictEqual(readSetting(INLAY_SETTINGS.variable), true);
});

test("a workspace override is the scope that gets written; undo restores it", async () => {
  resetConfig({ lin: { "inlayHints.parameterTypes": { globalValue: true, workspaceValue: true } } });
  const rec = await writeSetting(INLAY_SETTINGS.parameter, false);
  assert.deepStrictEqual(at("lin", "inlayHints.parameterTypes"), { globalValue: true, workspaceValue: false });
  assert.strictEqual(readSetting(INLAY_SETTINGS.parameter), false);
  await undoSetting(rec);
  assert.deepStrictEqual(at("lin", "inlayHints.parameterTypes"), { globalValue: true, workspaceValue: true });
});

test("hide all writes [lin] at user scope; undo removes it", async () => {
  resetConfig({ editor: { "inlayHints.enabled": { defaultLanguageValue: "onUnlessPressed", defaultValue: "on" } } });
  const rec = await writeSetting(INLAY_SETTINGS.all, nextInlayHintsEnabled(readSetting(INLAY_SETTINGS.all)));
  assert.strictEqual(at("editor", "inlayHints.enabled").globalLanguageValue, "offUnlessPressed");
  assert.strictEqual(at("editor", "inlayHints.enabled").globalValue, undefined, "must not change other languages");
  assert.strictEqual(readSetting(INLAY_SETTINGS.all), "offUnlessPressed");
  await undoSetting(rec);
  assert.strictEqual(at("editor", "inlayHints.enabled").globalLanguageValue, undefined);
  assert.strictEqual(readSetting(INLAY_SETTINGS.all), "onUnlessPressed");
});

test("a folder [lin] value is updated in place; undo restores it", async () => {
  resetConfig({ editor: { "inlayHints.enabled": { workspaceFolderLanguageValue: "on" } } });
  const rec = await writeSetting(INLAY_SETTINGS.all, nextInlayHintsEnabled(readSetting(INLAY_SETTINGS.all)));
  assert.deepStrictEqual(at("editor", "inlayHints.enabled"), { workspaceFolderLanguageValue: "off" });
  await undoSetting(rec);
  assert.deepStrictEqual(at("editor", "inlayHints.enabled"), { workspaceFolderLanguageValue: "on" });
});

test("undo is refused once the value at that scope has changed since", async () => {
  resetConfig();
  const rec = await writeSetting(INLAY_SETTINGS.variable, false);
  stores.lin["inlayHints.variableTypes"].globalValue = true; // user flipped it back by hand
  assert.strictEqual(await undoSetting(rec), false);
  assert.deepStrictEqual(at("lin", "inlayHints.variableTypes"), { globalValue: true });
});

test("no Lin document: single folder is used, multi-root uses no folder scope", async () => {
  resetConfig();
  const f = (n) => ({ uri: { fsPath: "/" + n }, name: n });
  vscode.workspace.workspaceFolders = [f("a")];
  readSetting(INLAY_SETTINGS.all);
  assert.deepStrictEqual(configCalls[0].scope, { uri: { fsPath: "/a" }, languageId: "lin" });
  vscode.workspace.workspaceFolders = [f("a"), f("b")];
  const rec = await writeSetting(INLAY_SETTINGS.all, "off");
  assert.deepStrictEqual(configCalls[1].scope, { languageId: "lin" });
  assert.deepStrictEqual(rec.scope, { languageId: "lin" });
  assert.notStrictEqual(rec.target, "WorkspaceFolder");
  assert.strictEqual(await undoSetting(rec), true);
  assert.deepStrictEqual(configCalls[configCalls.length - 1].scope, { languageId: "lin" });
  vscode.workspace.workspaceFolders = undefined;
});

test("editor setting is scoped to the most recent Lin document; lin.* is unscoped", async () => {
  resetConfig();
  const linUri = { fsPath: "/w/a.lin" };
  vscode.workspace.getWorkspaceFolder = () => ({ uri: { fsPath: "/w" }, name: "w" });
  rememberLinEditor({ document: { languageId: "lin", uri: linUri } });
  vscode.window.activeTextEditor = { document: { languageId: "markdown", uri: { fsPath: "/w/README.md" } } };
  readSetting(INLAY_SETTINGS.all);
  readSetting(INLAY_SETTINGS.variable);
  assert.deepStrictEqual(configCalls[0], { section: "editor", scope: { uri: linUri, languageId: "lin" } });
  assert.deepStrictEqual(configCalls[1], { section: "lin", scope: undefined });
  vscode.window.activeTextEditor = undefined;
});

test("lastLinUri is cleared only when its folder is removed", () => {
  resetConfig();
  const folderA = { uri: { fsPath: "/a" }, name: "a" };
  const folderB = { uri: { fsPath: "/b" }, name: "b" };
  const inA = { fsPath: "/a/x.lin" };
  vscode.workspace.workspaceFolders = [folderA, folderB];
  rememberLinEditor({ document: { languageId: "lin", uri: inA } });
  assert.deepStrictEqual(linConfigScope(), { uri: inA, languageId: "lin" });
  // Removing an unrelated folder keeps it.
  forgetStaleLinEditor({ removed: [folderB], added: [] });
  assert.deepStrictEqual(linConfigScope(), { uri: inA, languageId: "lin" });
  // A file outside any folder (untitled / outside workspace) is never forgotten by unrelated events.
  const outside = { fsPath: "/elsewhere/y.lin" };
  rememberLinEditor({ document: { languageId: "lin", uri: outside } });
  forgetStaleLinEditor({ removed: [folderA], added: [] });
  assert.deepStrictEqual(linConfigScope(), { uri: outside, languageId: "lin" });
  // Removing the containing folder forgets it; multi-root then has no folder scope.
  rememberLinEditor({ document: { languageId: "lin", uri: inA } });
  vscode.workspace.workspaceFolders = [folderB, { uri: { fsPath: "/c" }, name: "c" }];
  forgetStaleLinEditor({ removed: [folderA], added: [] });
  assert.deepStrictEqual(linConfigScope(), { languageId: "lin" });
});

test("activate: missing lin-lsp skips only the client; commands/providers still register", () => {
  const registered = [];
  let taskProvider = false;
  vscode.tasks.registerTaskProvider = () => ((taskProvider = true), { dispose() {} });
  vscode.commands.registerCommand = (id) => (registered.push(id), { dispose() {} });
  const ctx = {
    extensionPath: "/nonexistent-ext", subscriptions: [],
    environmentVariableCollection: { prepend() {} },
  };
  const savedPath = process.env.PATH;
  const errors = [];
  const origErr = vscode.window.showErrorMessage;
  vscode.window.showErrorMessage = (m) => errors.push(m);
  process.env.PATH = "/nonexistent-dir";
  try {
    try { activate(ctx); } catch (_) { /* the stub lacks the Test Explorer API; everything asserted below runs before it */ }
  } finally {
    process.env.PATH = savedPath;
    vscode.window.showErrorMessage = origErr;
  }
  assert.strictEqual(errors.length, 1);
  assert.ok(/lin-lsp/.test(errors[0]));
  assert.ok(registered.includes(INLAY_TOGGLE_CMDS.all), "commands must still register");
  assert.ok(taskProvider, "task provider must still register");
});

test("getPlatformDir: known targets map; unknown archs/platforms are null", () => {
  assert.strictEqual(getPlatformDir("linux", "x64"), "linux-x64");
  assert.strictEqual(getPlatformDir("linux", "arm64"), "linux-arm64");
  assert.strictEqual(getPlatformDir("darwin", "arm64"), "darwin-arm64");
  assert.strictEqual(getPlatformDir("darwin", "x64"), "darwin-x64");
  assert.strictEqual(getPlatformDir("win32", "x64"), "win32-x64");
  assert.strictEqual(getPlatformDir("linux", "arm"), null);
  assert.strictEqual(getPlatformDir("linux", "riscv64"), null);
  assert.strictEqual(getPlatformDir("freebsd", "x64"), null);
});

test("nextInlayHintsEnabled round-trips each mode", () => {
  assert.strictEqual(nextInlayHintsEnabled("onUnlessPressed"), "offUnlessPressed");
  assert.strictEqual(nextInlayHintsEnabled("offUnlessPressed"), "onUnlessPressed");
  assert.strictEqual(nextInlayHintsEnabled("on"), "off");
  assert.strictEqual(nextInlayHintsEnabled("off"), "on");
  assert.strictEqual(nextInlayHintsEnabled(undefined), "offUnlessPressed");
  for (const m of ["on", "off", "onUnlessPressed", "offUnlessPressed"]) {
    assert.strictEqual(nextInlayHintsEnabled(nextInlayHintsEnabled(m)), m);
  }
});

(async () => {
  let failures = 0;
  for (const [name, fn] of cases) {
    try {
      await fn();
      console.log(`  ok   ${name}`);
    } catch (err) {
      failures++;
      console.log(`  FAIL ${name}: ${err.stack || err.message}`);
    }
  }
  console.log(`\n${cases.length - failures}/${cases.length} passed`);
  if (failures > 0) process.exit(1);
})();
