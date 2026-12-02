"use strict";

// Shared `vscode` stub for the standalone unit tests (plain Node, no VS Code host).
//
// client.js requires `vscode` (injected by the host at runtime) and `vscode-languageclient/node`
// (a bundled dependency); neither exists under plain Node, and node_modules may be absent. Requiring
// this module first installs a `Module._load` hook so those requires resolve to stubs:
//
//   - a small, mutable `vscode` object with working `MarkdownString`, `ConfigurationTarget`,
//     `window` and `workspace` (tests replace `workspace.getConfiguration` / `window.activeTextEditor`
//     as needed — client.js destructures these objects at load time, so mutate their properties
//     rather than reassigning the objects);
//   - for anything else, a Proxy class that satisfies any destructure/`new`/property access.

const Module = require("module");

function makeFallback() {
  const Cls = class {};
  return new Proxy(Cls, { get: () => Cls });
}
const Fallback = makeFallback();

class MarkdownString {
  constructor(value = "", supportThemeIcons = false) {
    this.value = value;
    this.supportThemeIcons = supportThemeIcons;
    this.isTrusted = undefined;
  }
  appendText(text) {
    this.value += text.replace(/[\\`*_{}[\]()#+\-.!<>|]/g, "\\$&");
    return this;
  }
  appendMarkdown(md) {
    this.value += md;
    return this;
  }
}

const defaultConfiguration = () => ({
  get: (_key, fallback) => fallback,
  inspect: () => undefined,
  update: async () => {},
});

const vscode = {
  MarkdownString,
  ConfigurationTarget: { Global: 1, Workspace: 2, WorkspaceFolder: 3 },
  window: {
    activeTextEditor: undefined,
    onDidChangeActiveTextEditor: () => ({ dispose() {} }),
  },
  commands: { registerCommand: () => ({ dispose() {} }), executeCommand: async () => {} },
  tasks: { registerTaskProvider: () => ({ dispose() {} }) },
  debug: { registerDebugConfigurationProvider: () => ({ dispose() {} }) },
  workspace: {
    workspaceFolders: undefined,
    createFileSystemWatcher: () => ({ dispose() {} }),
    onDidChangeWorkspaceFolders: () => ({ dispose() {} }),
    getConfiguration: defaultConfiguration,
  },
};

const vscodeStub = new Proxy(vscode, {
  get: (target, key) => (key in target ? target[key] : Fallback),
});

const origLoad = Module._load;
Module._load = function (request, ...rest) {
  if (request === "vscode") return vscodeStub;
  if (request === "vscode-languageclient/node") return Fallback;
  return origLoad.call(this, request, ...rest);
};

module.exports = { vscode, defaultConfiguration };
