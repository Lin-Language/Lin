"use strict";

// Standalone unit test for the pure inlay-hint hover/toggle helpers in client.js.
// Runs under plain Node (`node test/inlayHints.test.js`) with no VS Code host; `vscode` and
// `vscode-languageclient/node` are stubbed exactly as in discovery.test.js.

const Module = require("module");
const assert = require("assert");
const path = require("path");

const STUBBED = new Set(["vscode", "vscode-languageclient/node"]);
function makeStub() {
  const Cls = class {};
  return new Proxy(Cls, { get: () => Cls });
}
const origLoad = Module._load;
Module._load = function (request, ...rest) {
  if (STUBBED.has(request)) return makeStub();
  return origLoad.call(this, request, ...rest);
};

const { _test } = require(path.join(__dirname, "..", "client.js"));
const { inlayHintTooltipMarkdown, pickSettingScope, nextInlayHintsEnabled, INLAY_TOOLTIP_TRUSTED_COMMANDS } = _test;

let passed = 0;
function test(name, fn) {
  fn();
  passed++;
  console.log(`ok - ${name}`);
}

const linkOrder = (md) => [...md.matchAll(/\[(Hide [^\]]+)\]/g)].map((m) => m[1]);
const commandIds = (md) => [...md.matchAll(/\(command:([\w.]+)/g)].map((m) => m[1]);

test("variable hint leads with the variable link", () => {
  const md = inlayHintTooltipMarkdown("variable", "linux");
  assert.deepStrictEqual(linkOrder(md), [
    "Hide variable type hints",
    "Hide parameter type hints",
    "Hide all type hints",
  ]);
  assert.ok(md.startsWith("*Inferred variable type*"));
  assert.ok(md.includes("Ctrl+Alt"));
});

test("parameter hint leads with the parameter link", () => {
  const md = inlayHintTooltipMarkdown("parameter", "darwin");
  assert.deepStrictEqual(linkOrder(md), [
    "Hide parameter type hints",
    "Hide variable type hints",
    "Hide all type hints",
  ]);
  assert.ok(md.startsWith("*Inferred parameter type*"));
  assert.ok(md.includes("Ctrl+Option"));
});

test("untagged hint (older server) still gets all three links, no heading", () => {
  const md = inlayHintTooltipMarkdown(undefined, "linux");
  assert.strictEqual(linkOrder(md).length, 3);
  assert.ok(md.startsWith("[Hide variable type hints]"));
});

test("every command link is in the trusted allow-list (and only those)", () => {
  for (const kind of ["variable", "parameter", undefined]) {
    const ids = commandIds(inlayHintTooltipMarkdown(kind, "linux"));
    assert.strictEqual(ids.length, 3);
    for (const id of ids) assert.ok(INLAY_TOOLTIP_TRUSTED_COMMANDS.includes(id), id);
  }
  assert.deepStrictEqual([...INLAY_TOOLTIP_TRUSTED_COMMANDS].sort(), [
    "lin.hideAllTypeHints",
    "lin.hideParameterTypeHints",
    "lin.hideVariableTypeHints",
  ]);
});

test("pickSettingScope: nothing set -> user (Global)", () => {
  assert.deepStrictEqual(pickSettingScope({ key: "k", defaultValue: true }), {
    target: "Global",
    overrideInLanguage: false,
  });
  assert.deepStrictEqual(pickSettingScope(undefined), { target: "Global", overrideInLanguage: false });
});

test("pickSettingScope: workspace value overrides user -> write workspace", () => {
  assert.deepStrictEqual(pickSettingScope({ globalValue: true, workspaceValue: true }), {
    target: "Workspace",
    overrideInLanguage: false,
  });
  assert.deepStrictEqual(
    pickSettingScope({ globalValue: true, workspaceValue: true, workspaceFolderValue: false }),
    { target: "WorkspaceFolder", overrideInLanguage: false }
  );
});

test("pickSettingScope: a language-specific value outranks plain ones", () => {
  assert.deepStrictEqual(pickSettingScope({ workspaceValue: true, globalLanguageValue: true }), {
    target: "Global",
    overrideInLanguage: true,
  });
});

test("pickSettingScope languageScoped: always lands in a [lin] scope", () => {
  // Only the extension's configurationDefaults `[lin]` value -> user-level [lin].
  assert.deepStrictEqual(pickSettingScope({ defaultLanguageValue: "onUnlessPressed" }, true), {
    target: "Global",
    overrideInLanguage: true,
  });
  // A plain workspace `editor.inlayHints.enabled` is outranked by any [lin] value -> user [lin].
  assert.deepStrictEqual(pickSettingScope({ workspaceValue: "on" }, true), {
    target: "Global",
    overrideInLanguage: true,
  });
  // A workspace [lin] override wins over a user [lin] write -> update the workspace [lin].
  assert.deepStrictEqual(
    pickSettingScope({ globalLanguageValue: "on", workspaceLanguageValue: "on" }, true),
    { target: "Workspace", overrideInLanguage: true }
  );
});

test("nextInlayHintsEnabled flips between onUnlessPressed and offUnlessPressed", () => {
  assert.strictEqual(nextInlayHintsEnabled("onUnlessPressed"), "offUnlessPressed");
  assert.strictEqual(nextInlayHintsEnabled("on"), "offUnlessPressed");
  assert.strictEqual(nextInlayHintsEnabled(undefined), "offUnlessPressed");
  assert.strictEqual(nextInlayHintsEnabled("offUnlessPressed"), "onUnlessPressed");
  assert.strictEqual(nextInlayHintsEnabled("off"), "onUnlessPressed");
});

console.log(`\n${passed} passed`);
