# Getting Started

This guide walks you through installing Lin, writing your first program, and getting oriented in the language.

## Installation

### Install script (recommended)

The quickest way to get Lin is the install script:

```bash
curl -fsSL https://raw.githubusercontent.com/Lin-Language/Lin/master/install.sh | sh
```

To choose where the library and binary are installed, set `LIN_LIB_DIR` and `LIN_BIN_DIR`:

```bash
curl -fsSL https://raw.githubusercontent.com/Lin-Language/Lin/master/install.sh | \
  LIN_LIB_DIR="$HOME/.local/lib/lin" LIN_BIN_DIR="$HOME/.local/bin" sh
```

Verify the installation:

```bash
lin --version
```

To update later, run `lin update` (newest stable release) or `lin version 1.2.1` to switch to an exact release. Both replace the whole install, including `lin-lsp`, the runtime library and the bundled toolchain. Use `sudo lin update` if the install directory needs root, as the default `/usr/local/lib/lin` does. Add `--force` to reinstall a version you already have. The `lin` bundled with the VS Code extension updates with the extension instead.

### VS Code extension

If you use VS Code, the **Lin Language** extension is the easiest way to get started — it bundles the `lin` compiler and the `lin-lsp` language server, so there is nothing else to install.

Install it from the Marketplace (search for **"Lin Language"** in the Extensions view). The Marketplace extension bundles the latest *stable* release of Lin and updates whenever a new stable release is cut or the extension itself changes. The extension has its own version number, independent of Lin's; its description in the Extensions view says which Lin it bundles (for example "Bundles Lin 2.0.0"), and `lin --version` in the integrated terminal tells you too.

For the bleeding edge, grab `lin-lang-<platform>.vsix` (`linux-x64`, `linux-arm64` or `darwin-arm64`) from the [`latest` prerelease](https://github.com/Lin-Language/Lin/releases/tag/latest) and install it from the command line:

```bash
code --install-extension lin-lang-linux-x64.vsix
```

The extension provides syntax highlighting, inline type/parse diagnostics, hover types, go-to-definition, and dot-completion with auto-import, plus **Lin: Build / Run / Test** commands from the Command Palette. `*.test.lin` files show up in VS Code's Testing view with **Run Test** / **Run Suite** CodeLenses, and VS Code's testing shortcuts work on them: `Ctrl+;` `L` reruns the last run, `Ctrl+;` `F` runs the current file, `Ctrl+;` `C` the test at the cursor and `Ctrl+;` `A` all tests (`Cmd` on macOS). It also puts the bundled `lin` on the PATH of VS Code's integrated terminal — run the **Lin: Install `lin` on PATH** command to make it available in every shell.

### Build from source

Building from source requires a Rust toolchain and LLVM 22.

```bash
git clone https://github.com/Lin-Language/Lin.git
cd Lin
cargo build --workspace
# The binary is at target/debug/lin
```

## Your first program

Create a file called `hello.lin`:

```lin
import { print } from "std/io"

print("hello, world")
```

Run it directly:

```bash
lin run hello.lin
```

Or compile it to a standalone native binary and run that:

```bash
lin build hello.lin -o hello
./hello
```

Output:

```
hello, world
```

## The CLI

Lin ships a single `lin` binary with a few subcommands:

- `lin run path/to/main.lin` — compile and run
- `lin build src/main.lin -o myapp` — build a native binary
- `lin check src/main.lin` — type-check only
- `lin test src/` — run `*.test.lin` suites
- `lin fmt src/` — format source files in place
- `lin update [--force]` — update to the newest stable release
- `lin version [X.Y.Z|latest]` — print the version, or switch to another release

## What's next?

Work through the tutorials in order to learn the language properly:

1. [Hello World & I/O](/tutorials/hello-world.html) — your first Lin program
2. [Values & Types](/tutorials/values.html) — the type system
3. [Functions](/tutorials/functions.html) — functions and closures
4. [Working with JSON](/tutorials/json-records.html) — objects and arrays
5. [Pattern Matching](/tutorials/pattern-matching.html) — match and is/has
6. [Arrays & Iteration](/tutorials/arrays.html) — map/filter/reduce
7. [Modules](/tutorials/modules.html) — imports and exports
8. [Error Handling](/tutorials/error-handling.html) — errors as values
9. [Concurrency](/guides/concurrency.html) — native threads and workers
```