<p align="center">
  <img src="https://raw.githubusercontent.com/Lin-Language/Lin/master/logo.png" width="128" height="128" alt="Lin logo" />
</p>

# Lin Language

Language support for [**Lin**](https://github.com/Lin-Language/Lin) — a compiled, functional programming language built around JSON data, structural typing, pattern matching, and dot-chained pipelines.

The extension bundles the `lin` compiler and `lin-lsp` language server, so there is **nothing else to install** — syntax highlighting and type-aware editing work the moment it activates on a `.lin` file.

It always bundles the latest stable release of Lin, and the description above says which one ("Bundles Lin …"). The extension's own version number is independent of Lin's: from 2.1 onward it counts extension releases, and every new Lin release or extension change publishes a higher version.

## Features

- **Syntax highlighting** for `.lin` files.
- **Diagnostics** — type errors and parse errors shown inline as you type.
- **Hover types** — hover over any expression to see its inferred type.
- **Inlay hints** — inferred type annotations shown inline on `val`/`var` bindings and unannotated parameters (on by default; hold `Ctrl`+`Alt` to toggle). Hover a hint for one-click **Hide variable type hints** · **Hide parameter type hints** · **Hide all type hints** links; the **Lin: Toggle … Hints** commands turn them back on. Fine-grained control: `lin.inlayHints.variableTypes` / `lin.inlayHints.parameterTypes`.
- **Semantic highlighting** — type-aware token colouring (variables, parameters, functions, types, namespaces), on by default.
- **Signature help** — parameter hints while typing a call.
- **Code actions** — quick fixes and refactors offered inline.
- **Go to definition** — jump to where a binding is declared.
- **Find references, rename, and workspace symbols** — cross-file navigation across your project.
- **Dot-completion with auto-import** — type `myArr.` and the completion list shows only functions that accept an array as their first argument (`map`, `filter`, `reduce`, …). Selecting one automatically inserts the `import` at the top of the file if it isn't already there.
- **Snippets** — idiomatic scaffolds for `import`, `val`/`var`, function literals, `type`/union declarations, `match`, dot-chained `map`/`filter`/`reduce`, and `test`/`suite` blocks. Type the prefix and press `Tab`.
- **Test Explorer & CodeLens** — `*.test.lin` suites are discovered into the Testing view with per-test gutter ▶ and **Run Test** / **Run Suite** CodeLenses; runs and code coverage are reported inline. Every way of starting a run (gutter, CodeLens, the beaker button, the **Lin: Test…** commands) goes through VS Code's test service, so it appears in Test Results history, can be stopped from the Testing UI, and **Test: Rerun Last Run** repeats it. See [Testing keyboard shortcuts](#testing-keyboard-shortcuts).
- **Tasks & Problems** — a `lin` task type (`build`/`run`/`test`) with a problem matcher that turns compiler diagnostics into clickable entries in the Problems panel.
- **Editor & explorer commands** — a ▶ Run button (with **Run Lin File** / **Debug Lin File** in its dropdown) in the editor title bar plus a **Lin** submenu (Run / Debug / Build / Test / Format) on `.lin` files in the editor and explorer context menus.
- **`lin` on your PATH, no install step** — when the extension is active, the bundled `lin` is automatically added to the PATH of VS Code's integrated terminal, so `lin run foo.lin` just works. To use `lin` in any shell, run **Lin: Install `lin` on PATH** from the Command Palette.

Screenshots can be added here to showcase highlighting, the Testing view, and the Problems panel.

## Commands

Open the Command Palette (`Ctrl+Shift+P` / `Cmd+Shift+P`) and search for "Lin":

| Command | Description |
|---|---|
| **Lin: Build** | Compile the active `.lin` file to a native binary. |
| **Lin: Run Lin File** | Compile and run the active `.lin` file. |
| **Lin: Debug Lin File** | Build the active `.lin` file with `--debug` and debug it (no `launch.json` needed). |
| **Lin: Test** (beaker button) | On a `*.test.lin` file, run that file; on any other `.lin` file, run the same `*.test.lin` files `lin test <dir>` would for its directory (recursively, including dot-dirs, `node_modules` and `target`). |
| **Lin: Test File** / **Lin: Test Project** | Run the active test file, or every suite in the project, via the Test Explorer. |
| **Lin: Format** | Format the active `.lin` file. |
| **Lin: Install `lin` on PATH** | Symlink the bundled `lin` into `~/.local/bin` for use in any terminal. |
| **Lin: Toggle Variable Type Hints** / **Lin: Toggle Parameter Type Hints** | Flip `lin.inlayHints.variableTypes` / `lin.inlayHints.parameterTypes`. |
| **Lin: Toggle All Inlay Hints** | Flip `editor.inlayHints.enabled` for Lin files only: the default `onUnlessPressed` ↔ `offUnlessPressed` (hold `Ctrl`+`Alt` to peek while off), or `on` ↔ `off` if you use those. |

Settings are written to your user settings, unless a workspace (or folder) value currently overrides them — then that scope is updated so the change takes effect. The hover's **Undo** button restores exactly what was there before.

### Testing keyboard shortcuts

These are VS Code's built-in Testing shortcuts (`Cmd` instead of `Ctrl` on macOS); they work on Lin tests because the extension registers them with the Test Explorer:

| Shortcut | Action |
|---|---|
| `Ctrl+;` `L` | **Test: Rerun Last Run** — repeat the last run, however it was started (CodeLens, beaker, gutter, palette). |
| `Ctrl+;` `F` | **Test: Run Tests in Current File**. |
| `Ctrl+;` `C` | **Test: Run Test at Cursor** — the `test(...)` or `suite(...)` call the cursor is in (anywhere inside it). |
| `Ctrl+;` `A` | **Test: Run All Tests** (every test controller, not only Lin's). |
| `Ctrl+;` `E` | **Test: Rerun Failed Tests**. |

Starting a run of the same tests again while one is still in flight stops the earlier one first (its unfinished tests show as skipped). Tests whose names are only known at run time (e.g. `test("case ${n}")`) keep their Testing-view entries across saves, so a rerun still finds them.

A **Get Started with Lin** walkthrough (Help → Welcome) guides you through installing `lin`, writing a first program, and running it.

## Debugging

Lin supports source-level debugging of compiled programs (breakpoints and stepping in your `.lin` files) via DWARF line tables emitted by `lin build --debug`.

Debugging delegates to **[CodeLLDB](https://marketplace.visualstudio.com/items?itemName=vadimcn.vscode-lldb)** (`vadimcn.vscode-lldb`), which is **installed automatically alongside this extension** (it is part of the extension's pack). It is still not a hard dependency: you can uninstall or disable CodeLLDB and the rest of the extension (syntax highlighting, diagnostics, tasks, tests) keeps working. Only the debugger needs it (Run Without Debugging does not) — if CodeLLDB is missing or disabled when you press **F5** on a `.lin` file, the extension prompts you to install it (with a one-click button) and aborts that launch cleanly. Install or enable it and press F5 again.

No `launch.json` is needed. With a `.lin` file open:

- **F5** (Start Debugging) builds the active file with `lin build --debug` and launches it under CodeLLDB — set a breakpoint in the gutter first.
- **Ctrl+F5** (Run Without Debugging) compiles and runs it with `lin run` in a terminal, exactly like **Lin: Run Lin File**; it doesn't need CodeLLDB.
- The ▶ button in the editor title bar has **Run Lin File** and **Debug Lin File** in its dropdown.
- In the **Run and Debug** view, **Lin: Debug current file** is listed in the configuration dropdown (or under *Show all automatic debug configurations*).

You only need a `launch.json` to customise the launch — program arguments, working directory, output path. Add a configuration of `"type": "lin"` (Ctrl+F5 honours its `source`, `args`, `cwd` and `env` too, but not `preLaunchTask`/`postDebugTask` — it warns that they were skipped):

```json
{
  "type": "lin",
  "request": "launch",
  "name": "Debug Lin file",
  "source": "${file}",
  "program": "${fileDirname}/${fileBasenameNoExtension}",
  "cwd": "${workspaceFolder}",
  "args": []
}
```

`source` is the `.lin` file built with `--debug`; `program` is the resulting binary that is debugged.

### Inspecting values

`lin build --debug` emits your Lin bindings as named DWARF variables: each `val`, each plain `var`, and each function parameter appears **by its source name** in the **Variables** panel (and in lldb's `frame variable`). A `var` captured and mutated by a closure is not listed (its value lives behind a heap cell), and a binding's value is only meaningful once its line has run — in particular, at a breakpoint on a function's first line its parameters may still show stale values; step once to see them.

When stopped at a breakpoint, the **Variables** and **Watch** panels show *logical Lin values* rather than the raw boxed runtime structs: integers/floats/booleans/`null` inline, strings as quoted text, arrays as `[1, 2, 3]`, and objects as `{ "a": 1, "b": true }` (expandable in the tree). This is done by lldb data formatters (`formatters/lin_formatters.py`) that decode Lin's tagged-value representation; the extension auto-imports them into every debug session via the CodeLLDB `initCommands`. The decoding is read-only — it never calls into the debuggee or mutates refcounts.

Each local is typed in the debug info so these formatters apply to it automatically: `Int`/`Float`/`Boolean` locals show their plain value, strings and arrays render as Lin values, and union/`AnyVal`/nullable locals are decoded from their tag.

> Note: record/object locals are not yet reliably pretty-printed in the Variables panel and may appear as a raw pointer. For a value you have an address for, you can still cast it to a runtime type in the Debug Console to render it through the formatters, e.g.:
>
> ```
> p (lin_runtime::array::LinArray*)<addr>
> p (lin_runtime::tagged::TaggedVal*)<addr>
> ```

## Requirements

No LLVM installation is required; it is bundled inside `lin`. On Linux no C compiler is needed either — the extension ships a self-contained link toolchain and builds fully static programs (a system `gcc`/`clang` is only needed for programs using `import foreign` libraries). On macOS a C linker (`cc`) must be on your `$PATH`; it comes with the Xcode Command Line Tools.

For debugging, the **CodeLLDB** extension (`vadimcn.vscode-lldb`) is required. It is installed automatically with this extension; if you remove or disable it, everything except debugging keeps working, and pressing F5 prompts you to install it again.

## Learn more

- [Lin on GitHub](https://github.com/Lin-Language/Lin)
- [Language specification](https://github.com/Lin-Language/Lin/blob/master/docs/SPECIFICATION.md)
- [Standard library reference](https://github.com/Lin-Language/Lin/blob/master/docs/STDLIB.md)

## License

MIT
