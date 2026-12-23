# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this project is

`lin-lang` is the reference implementation of **Lin**, a small expression-based language built around strictly typed JSON data, structural typing, first-argument function application (dot syntax), destructuring, pattern matching, opaque iterator/runtime types, and value-based error handling. The full language design is in `docs/SPECIFICATION.md`.

The project has one backend:

- **`lin-codegen`** — an LLVM native-code compiler (`lin build`). Goes through a full type-checking pass (`lin-check`), lowers to flat 3-address IR (`lin-ir`), then to LLVM IR via `inkwell`. Links with a small Rust static library (`lin-runtime`) to produce a standalone binary.

## Process

Do not work or make changes directly in the codebase. Create a subagent with a git worktree do the work there, ensure the workstree is up to date with the latest master, make sure the tests pass, then ask before merging back.

Do not use git stash for no-op comparisons in worktrees — stashes are shared and keep tangling. Compare via git checkout HEAD~1 on the committed branch only.

Expect master have moved on when you go to integrate your worktree back to master. There are multiple agents working at any one time, all with their own cadence. Pull master into your worktree, test and then merge. 

## Build / run / test

```bash
cargo build --workspace && cargo test --workspace   # always build first — integration tests invoke target/debug/lin as a subprocess, so a stale binary causes spurious failures
cargo run -p lin -- build examples/calc/main.lin -o calc  # compile to native binary
cargo run -p lin -- check examples/calc/main.lin    # type check only
cargo run -p lin -- test stdlib/ examples/      # run stdlib + example-project test suites (*.test.lin)
```

Before pushing, run `scripts/pre-push.sh`: the CI checks that fail cheaply (formatting, generated stdlib pages, IR snapshots, unit tests, a sample of the generic `Number` gate, the corpus under the exact ownership verifier).

On Linux the test harness links test programs with lld when it finds it (`apt install lld-22`, or any `ld.lld` on `PATH`): GNU ld is several times slower against the runtime archive. Without it the suite still runs, with the system linker.

A test run stops at once if `target/debug/liblin_runtime*.a` is older than its sources (`cargo test -p lin` does not rebuild it), and after 60 minutes (`LIN_TEST_TIME_LIMIT`, in minutes; 0 removes the limit).

Environment variables for `lin build`:
- `LIN_EMIT_IR=1` — write the LLVM IR (`.ll`) alongside the binary
- `LIN_NO_OPT=1` — skip LLVM optimisation passes (faster builds, slower output)
- `LIN_UNWIND_PADS=1` — emit the unwind cleanup blocks (landing pads that release a frame's owned values when a fault unwinds to an async boundary) for every program, not only those that use async; used to run the whole corpus through the cleanup path (#439)
- `LIN_LAYOUT_FLAGS="<llvm opts>"` — override the LLVM codegen layout options (default `--align-all-functions=6 --align-all-nofallthru-blocks=6`, only codegen options are supported (help/version/print-* are rejected); keeps benchmark timings independent of where the linker places code; issue #321). `benchmarks/layout-check.sh` measures layout sensitivity
- `LIN_SLP_MAX_BITS=<n>` — register width the SLP vectoriser is limited to (`-slp-max-reg-size`, default 128; `0` leaves LLVM's default). Independent of `LIN_LAYOUT_FLAGS`; the loop vectoriser is not capped
- `LIN_NO_AVX512=1` — tune the object code for `x86-64-v3` (AVX2) and strip every AVX-512 feature from the host feature list, in both the optimisation pipeline and the object emission. Build a probe with it when you profile with `valgrind --tool=callgrind`: valgrind cannot decode AVX-512, so a binary compiled for an AVX-512 host dies with SIGILL, and `LIN_NO_OPT=1` (the old workaround) changes what is being measured. Not for release builds; it slows vectorisable code.
- `LIN_SANITIZE=address` — instrument the generated code for AddressSanitizer (`sanitize_address` on every function + the `asan` pass), link with clang `-fsanitize=address` against the mimalloc-free ASan runtime from `scripts/build-asan-runtime.sh` (found relative to cwd, the `lin` executable's repo, or `LIN_ASAN_RUNTIME_LIB`; an explicit `LIN_RUNTIME_LIB` still wins, and a missing ASan runtime fails the build rather than falling back to the normal runtime). Use it to hunt heap use-after-frees (docs/COMPILER.md, Stage 7)
- `LIN_ALLOW_INTRINSICS=1` — test-only: lets a non-stdlib file call `lin_*` intrinsics (normally an error); the integration harness's `lin_cmd()` sets it for fixtures that drive intrinsics directly
- `LIN_LINKER=auto|bundled|system` — link with the bundled lld + static-musl toolchain or the system `cc` (default `auto`: bundled when present on Linux, except for `import foreign`/coverage builds). COMPILER.md § Bundled linker.
- `LIN_LINK_VERBOSE=1` — print the exact link command and the linker's raw status/stdout/stderr (the user-facing link error is deliberately jargon-free)
- `LIN_TOOLCHAIN_DIR=<dir>` — location of the bundled toolchain (default `<dir of lin>/toolchain`). It only works with a `lin` built with `--features embedded-lld` (links LLVM 22's lld into lin; needs `liblld-22-dev`). Assemble one with `cargo build -p lin --features embedded-lld && scripts/build-toolchain.sh` (→ `target/lin-toolchain`; needs rustup's musl target and `musl-tools`). The toolchain is stamped for the exact lin + runtime sources it was built with and rejected otherwise. Dev builds don't have one next to `target/debug/lin` (and the test harness sets `LIN_RUNTIME_LIB`, which forces `cc`), so the test suite links with `cc`; the bundled-toolchain integration tests skip unless a fresh toolchain exists (`LIN_REQUIRE_BUNDLED_TOOLCHAIN=1` turns the skip into a failure, as in CI).

New integration tests go in the matching topic module `crates/lin/tests/integration_topics/<topic>.rs` (`sums`, `workers`, `rc_leaks`, `closures`, `records`, `arrays`, `maps`, `strings`, `stdlib`, `checker`, `misc`); create a new topic file and add a `#[path = "integration_topics/<topic>.rs"] mod <topic>;` line to `integration.rs` if none fits. Never append tests to `integration.rs` itself: concurrent PRs all appending at the end of a 50k-line file always conflict. Topic modules are compiled into the same `integration` test binary (the subdirectory has no `main.rs`, so Cargo does not make it a separate target; do not add new test targets, since extra binaries cost link time). They start with `use super::*;` to reuse the helpers in `integration.rs`. Test names become `<topic>::test_foo`, and substring filters such as `cargo test -p lin --test integration test_foo` still match.

CI runs on GitHub Actions (`.github/workflows/ci.yml`): `cargo build`, `cargo test --workspace`, `lin fmt --check` over `stdlib/`/`examples/`/`benchmarks/`, and all non-network `examples/*.lin` on every push.

On Linux the workspace tests and the ASan integration suite are split over several runners: `scripts/test-shard.sh` runs one shard of a test target, and a final job carries each required check name (`Test (ubuntu-22.04)`, `ASan (LinIR path, Linux)`) and fails unless every shard passed.

A source formatter exists: `cargo run -p lin -- fmt <paths>` rewrites `.lin` files to canonical form in place; `lin fmt --check <paths>` verifies without writing (used by CI). It is comment-preserving and AST-faithful — it must never change program meaning, which is enforced by the corpus type-check + run-equivalence gate in the formatter tests (`crates/lin/tests/integration.rs`). See ADR-048 for comment handling.

## Releasing

Releases are automated with [git-cliff](https://git-cliff.org/) (in `.github/workflows/release-stable.yml`, config in `cliff.toml`) and driven by Conventional Commits. (This replaced release-plz, whose change-detection requires every crate to be independently `cargo package`-able — which this binary-shipping workspace, with crates that `include_str!` the workspace-root stdlib, is not.)

- **Single source of truth for the version**: `[workspace.package].version` in the root `Cargo.toml`. Every crate inherits it via `version.workspace = true`; never bump a crate version by hand.
- **Cutting a release**: every push to `master` updates an open "chore: release" PR (git-cliff bumps the version in `Cargo.toml`/`Cargo.lock` and prepends the new section to `CHANGELOG.md`). **Merging that PR cuts the release** — the `release` job sees the bumped version has no matching tag, so it creates the `vX.Y.Z` tag + GitHub release (its notes are that version's `CHANGELOG.md` section, via `scripts/release-notes.sh`; add hand-written notes there on the release PR just before merging) and attaches the platform binaries/VSIX. Commit prefixes matter: `feat` → minor, `fix`/`perf` → patch, `!`/`BREAKING CHANGE` → major; `chore`/`ci`/`test`/`style` are skipped.
- **Artifacts are attached per platform**: the reusable `build-binaries.yml` (called with `release_tag`) uploads each platform's tarball + VSIX to the release from its own matrix leg as soon as that leg succeeds, so a slow/failed/cancelled platform (usually macOS) never blocks the others. Its `verify-release` job then fails the run, with a checklist in the job summary, if any platform's assets are missing, so a partial release is never silent.
- **Repairing a release**: `release-attach.yml` (manual `workflow_dispatch`, input `tag`, e.g. `gh workflow run release-attach.yml -f tag=v1.3.0`) rebuilds that tag's sources and re-uploads every platform with `--clobber`. Marketplace publish is off unless `publish_vsix` is set. Use it rather than re-running an old release run.
- **Nothing cancels a stable release**: `release-stable.yml` has no workflow-level concurrency group. Only its short `release-pr` and `release` jobs are serialised, per job, with `cancel-in-progress: false`, and the build/upload jobs are in no group. Don't add a workflow-level group: it would hold the lock for the whole ~30 min build, and GitHub cancels all but the newest *queued* run in a group. Superseded-run cancellation (`cancel-in-progress: true`) is only for `ci.yml`, `docs.yml` and `release.yml`; `vscode-extension.yml` publishes, so it is serialised with `cancel-in-progress: false` (a cancel mid-publish would leave a version on only some platforms). The `release` job tags the commit that bumped `[workspace.package].version` (walking first-parent history), not the run's own HEAD, because a later push's run may be the one that cuts the release.
- **Repair limitation**: `release-attach.yml` uses the current `build-binaries.yml` on the tag's sources, so its `prep` job fails fast for tags missing the scripts it runs (`scripts/build-toolchain.sh`, `scripts/verify-package.sh`, the `embedded-lld` feature).
- **Bleeding edge**: `release.yml` still publishes a rolling `latest` *prerelease* on every push to `master`. A newer push cancels it. If a platform leg fails, it uploads the platforms that built onto the existing `latest` with `--clobber` (the failed platform keeps its previous assets) and then fails the run. It only deletes and recreates `latest` when every leg succeeded. Its VSIXes are attached to `latest` but **never published to the Marketplace** (`build-binaries.yml`'s `publish` defaults to false).
- **VS Code extension (Marketplace `LinusN.lin-lang`) is published only** (a) by a stable release (`release-stable.yml`, `publish: true`; `release-attach.yml` with `publish_vsix`) and (b) by `vscode-extension.yml` when a push to `master` changes `editors/vscode/**`. (b) compiles nothing: it downloads each platform's tarball from the stable release named by the commit's `[workspace.package].version` (waiting up to an hour if that release's assets are still building), packages it with the same `scripts/package-vsix.sh` as `build-binaries.yml` (ubuntu runners for all targets; Linux legs on native arch run the *release tag's* `verify-package.sh` + `install.sh`, so checks added on master later never fail against the older binaries; the macOS leg gets the script's byte-for-byte layout check), and publishes a normal version. It defensively skips the version-bump commit itself, which the stable release publishes. PRs touching the extension or the packaging scripts run it as a dry run; `workflow_dispatch` (and `release-attach.yml`'s `publish_vsix`) may publish only from `master`. `build-binaries.yml` takes `package-vsix.sh`/`publish-vsix.sh`/`release-versions.sh` from the caller's commit (`.ci-scripts` checkout), so `release-attach.yml` can still repack old tags.
- **VSIX version — the extension is versioned independently of Lin**: `<major>.<minor>` of `editors/vscode/package.json` (the extension's own version; bump it by hand for a notable extension change) + `.` + `git rev-list --count` of the commit built, computed only by `scripts/release-versions.sh vsix <commit>` (which also parses Lin's version: `release-versions.sh lin <commit>`), on every path (`vscode-extension.yml`, `release-stable.yml` — the tagged version-bump commit, `release-attach.yml` — the tag, and `release.yml`'s `latest` attachments; needs `fetch-depth: 0`). The patch (commit count) keeps every publish monotonic, so a stable release always outranks an earlier extension-only publish. E.g. extension 2.1 with Lin 2.0.0 cut at commit 4400 → 2.1.4400, an extension change at 4450 → 2.1.4450, Lin 2.0.1 cut at 4500 → 2.1.4500. The extension's version starts at **2.1** because the Marketplace already has 0.3.x, 1.x and 2.0.0 from when the VSIX carried Lin's version, and it must stay above those (the script stamps commits from before 2.1, e.g. old tags repaired by `release-attach.yml`, as 2.1.<count>). Which Lin a VSIX bundles is written into its description by `package-vsix.sh`: "… Bundles Lin 2.0.0.", or for `latest`/dry-run builds "… Bundles an unreleased Lin build (<sha>, after 2.0.0)." The tag, GitHub release and `lin --version` stay Lin's `X.Y.Z`.
- **Install**: `install.sh` installs the newest *stable* release by default (skips the rolling prerelease); `LIN_VERSION=vX.Y.Z` pins one.

## Workspace layout

Cargo workspace with nine crates (`crates/`):

- **`lin-common`** — shared `Span`, `Diagnostic`, `Interner`, edit-distance helpers. No dependencies on other crates.
- **`lin-lex`** — lexer with indentation tracking. Produces `Token` stream with synthetic `Indent`/`Dedent`/`Newline` tokens.
- **`lin-parse`** — parser, surface AST (`Module`, `Stmt`, `Expr`, `Pattern`, `TypeExpr`). Includes parser error recovery and "did you mean" diagnostics. The recursive-descent parser is one `impl Parser` split across a `parser/` module tree by concern (`parser/mod.rs` holds `Parser` + token-cursor helpers; `stmt.rs`, `expr.rs` incl. the precedence ladder, `function.rs`, `pattern.rs`, `types.rs`).
- **`lin-check`** — type checker. Consumes the surface AST; produces `TypedModule` (typed IR). Handles bidirectional inference, structural typing, union narrowing, exhaustiveness checking, TypeVar zonking, and numeric widening. Emits `Diagnostic` values with Ariadne-style multi-span rendering. The `Checker` is one `impl` split across a `checker/` module tree (`checker/mod.rs` holds `Checker` + module-level passes; `stmt.rs`, `expr.rs`, `ops.rs`, `call.rs`, `function.rs`, `pattern.rs`, `intrinsics.rs`, `helpers.rs`).
- **`lin-ir`** — flat 3-address IR (`LinIR`) sitting between `TypedExpr` and LLVM, and the **sole** lowering path. Contains: IR data types (`ir.rs`), the `TypedModule → LinModule` lowering pass (`lower.rs`, incl. `lower_module` for the main module and `lower_import_module` for imports), backwards-dataflow liveness analysis (`liveness.rs`), and the Perceus-inspired RC elision pass (`rc_elide.rs`). Note: `lin-ir` also deliberately hosts the **monomorphizer** (`monomorphize.rs`, `TypedModule → TypedModule` generic specialization) — it operates on `lin-check` typed IR but lives here because it runs immediately before lowering, as part of the same pipeline stage.
- **`lin-codegen`** — LLVM backend via `inkwell`. Compiles a `LinModule` (the flat IR) to LLVM IR via `compile_module_from_ir` (main module) and `compile_import_from_ir` (imports). Handles functions, closures, objects, arrays, strings, union tagged dispatch, pattern matching, TCO, and unboxed scalar arrays. (The former TypedAST-direct backend was removed once the IR path reached parity.) One `impl Codegen` split across a `codegen/` module tree (`mod.rs`, `runtime.rs` = `RuntimeFns` runtime decls, `builder_ext.rs` = `BuilderExt` façade over inkwell's `build_*().unwrap()`, plus `types`/`boxing`/`literals`/`arith`/`call`/`data`/`intrinsics`/`match`/`rc`).
- **`lin-runtime`** — small static library linked into every compiled binary. Provides refcounted strings/arrays/objects, intrinsics (`lin_print`, `lin_string_concat`, etc.), and flat scalar array variants (`lin_flat_array_alloc_i32`, etc.).
- **`lin-compile`** — orchestrates the full compilation pipeline: source → lex → parse → type check → codegen → link. Includes a module cache (`.lin-cache/<sha256>.typed`) and module signature files (`.lin-cache/<sha256>.sig`) to skip re-checking unchanged imports.
- **`lin`** — CLI binary. Dispatches `build`, `check`, `test`, `fmt` and `migrate-return` subcommands.
- **`lin-lsp`** — language server (in progress).

Stdlib lives in `stdlib/*.lin` and is loaded via `include_str!` in `lin-compile`. Current stdlib modules: `std/io`, `std/string`, `std/number`, `std/iter`, `std/array`, `std/object`, `std/async`, `std/fs`, `std/stream`, `std/compress`, `std/archive`, `std/http`, `std/net`, `std/process`, `std/tty`, `std/signal`, `std/template`, `std/test`, `std/time`.

## Pipeline shape

**Compiler (`lin build`)**:
```
source (.lin)
  → Lexer → Tokens → Parser → AST
  → lin-check: type checker → TypedModule
  → lin-ir: TypedModule → LinModule (flat 3-address IR) → RC elision pass
  → lin-codegen: LinModule → LLVM IR (via inkwell)
  → LLVM optimisation passes (default: O2)
  → emit .o object file
  → link with lin-runtime.a → native binary
    (Linux with bundled toolchain: lld embedded in lin + static musl sysroot; otherwise system cc — COMPILER.md § Bundled linker)
```

Imports are resolved recursively before the main module is checked. Each imported module is type-checked once and cached in `.lin-cache/` by a key of source hash + import signatures + a compiler build fingerprint (build.rs hash of the front-end/stdlib sources), so a rebuilt compiler never reuses stale entries. If the cache hit is valid, the `TypedModule` is deserialised instead of re-checked. A separate `ModuleSignature` (`.sig` file) records just the exported name→type map; dependents only need that to verify their own usage, not the full IR.

## Key design choices to be aware of

These are non-obvious and easy to break. Language-design rationale lives in the ADRs of `docs/DECISIONS.md`; implementation and performance techniques (e.g. tail calls, inline loops, ownership insertion) are described in `docs/PERFORMANCE.md`, and compiler internals (e.g. the interpolation token, the bundled linker) in the design notes of `docs/COMPILER.md`. Read the relevant record before making structural changes.

- **`return` is a checked, lowered construct** (ADR-050, COMPILER.md § `return`). `lin-parse/src/return_check.rs` validates where it may appear; `lin-check/src/checker/returns.rs` types it (a tail `return` is just its value, any other becomes `TypedExpr::Return` of type `Never`); `lin-ir` lowers it to a jump to one shared exit block per function or inlined lambda body. A function body that is a single expression returns it implicitly, however it is laid out (including an indented block of one expression); a body of more than one statement yields a value only through `return`, and falling off its end returns `Null`. The formatter never adds or removes a `return`. New `.lin` code (stdlib, examples, tests) follows this; `lin migrate-return <paths>` converts pre-`return` code.
- **Indentation lexing is suppressed inside `{ }`, `( )`, `[ ]`.** This lets JSON object literals span lines without triggering block parsing. Don't add INDENT/DEDENT logic inside delimiter-balanced spans (ADR-001).
- **String interpolation is one compound token** (`InterpString(Vec<InterpPart>)`) whose `Expr` parts each carry their own sub-token-stream. The parser recurses into those sub-streams (COMPILER.md § String interpolation token).
- **Dot-chaining across newlines uses save/restore lookahead** in the parser's postfix loop. Don't aggressively skip newlines — it breaks block structure (ADR-001). After a `Dedent`, postfix `[` and `(` are suppressed but `.` is allowed (ADR-001).
- **Bare-identifier lambdas (`x => x * 2`) are only recognised in argument position.** `is_bare_lambda()` looks ahead from inside argument parsing (ADR-002).
- **`val` whose RHS is a function literal is forward-declared** before codegen via a pre-scan, so mutual recursion works between top-level functions (ADR-024). Non-function `val` cannot self-reference (spec §7.3).
- **TCO uses an alloca/loop transform in codegen.** Direct self-recursive calls in tail position are emitted as jumps back to a `tco_loop` header. Mutual TCO is not implemented (PERFORMANCE.md § Tail calls, spec §27.3).
- **`var` is captured by reference** — a heap-allocated mutable slot shared by all closures over the same binding (spec §27.2, ADR-024).
- **Bracket access is safe by default.** Missing object key → `Null`; `Null` propagates through chains; array OOB is a runtime error (spec §6.1).
- **Prefer generics and named/intersection (`&`) record types over `AnyVal` in `.lin` code.** `AnyVal` is a dynamic escape hatch for genuinely unknowable shapes (untyped wire data, recursive ASTs) — it disables type checking and is a perf cliff (field access on `AnyVal` is an optimisation barrier; typed records inline to a constant slot load). Default to monomorphised generics `<T>` for shape-agnostic code and named records (composed with `&`, ADR-013) for known shapes.
- **Compiler builtins use `lin_*` names; user-facing names come from stdlib.** All polymorphic primitives (`lin_print`, `lin_for`, `lin_iter`, `lin_length`, `lin_to_string`, `lin_push`, `lin_keys`, and all concurrency: `lin_async` etc.) are dispatched specially in codegen. They are not visible to user code (now ENFORCED in the checker: `lin_*` names resolve only when type-checking a trusted stdlib module — ADR-032). Stdlib files re-export them under their clean names: `std/io` exports `print`, `std/iter` exports the iterable combinators `map`/`filter`/`reduce`/`for`/`range` (and dispatches them on the receiver's type — eager over Array/Iterator, lazy over `Stream`; ADR-038), `std/array` exports array-shaped ops `push`/`length`/`slice`/`sort`/…, `std/object` exports `keys`, `std/string` exports `toString`, `std/async` exports `async`/`await` etc. User code must import them explicitly (ADR-032).
- **Inline blocks inside parentheses.** Lambdas like `x => val y = x*2; y` passed to `.for(...)` have no INDENT/DEDENT (suppressed by ADR-001). `parse_function_body` detects `val`/`var` as the multi-statement-body signal (ADR-001).
- **Imports: `std/...` resolves into the embedded stdlib sources; everything else is resolved relative to the importing file's directory with `.lin` appended** (ADR-033). Module init is lazy; cycles within a single init chain are a compile-time error.
- **`async(f)` thunks must not capture `var` bindings** and must not return `Function` or `Iterator` values. Both are compile-time errors in `lin-check`. The checker tracks mutable global slots separately (`mutable_global_slots`) because global vars are not recorded as captures (ADR-042).
- **`import foreign "path"` declares external C symbols.** The compiler emits LLVM `declare` directives and passes library paths to the linker (ADR-047). Real FFI calls work only via `lin build`.
- **`import foreign "lin-runtime"` is a reserved internal path** used by stdlib files to declare their FFI dependencies on `lin-runtime.a` symbols (e.g. `lin_string_trim`, `lin_fs_read`). The compiler recognises this path, skips normal FFI type validation (to allow Array/Object return types), and doesn't add it to `foreign_lib_paths` (it's always linked). User code cannot use this path meaningfully — the runtime symbols are only accessible through the stdlib wrappers.

## Adding a language feature

The typical path:

1. **Tokens** — add `TokenKind` variants in `lin-lex/src/token.rs`, lex them in `lin-lex/src/lexer.rs`. Remember the indentation suppression invariants for new delimiters.
2. **AST** — add `Expr`/`Stmt`/`Pattern`/`TypeExpr` variants in `lin-parse/src/ast.rs`. Each variant carries its own `Span`. Add a branch in `Expr::span()`.
3. **Parser** — wire into the `lin-parse/src/parser/` module tree (expressions in `expr.rs`, statements in `stmt.rs`, etc.). For postfix operators, mind the DEDENT suppression rule (ADR-001). For continuation-line constructs, use the `skip_continuation_newline` pattern (ADR-001).
4. **Type checker** — add handling in the `lin-check/src/checker/` module tree (expression inference in `expr.rs`, statements in `stmt.rs`, etc.).
5. **Codegen** — add handling in the `lin-codegen/src/codegen/` module tree (instruction dispatch in `mod.rs`; intrinsics in `intrinsics.rs`, etc.). If a new runtime intrinsic is needed, add it to `lin-runtime/src/` and declare it in `codegen/runtime.rs`'s `RuntimeFns`.
6. **Tests** — add an end-to-end test in the matching `crates/lin/tests/integration_topics/<topic>.rs` (never appended to `integration.rs`) and a fixture in `examples/`.

## Adding a stdlib function

Make sure it is included in the `docs/STDLIB.md` documentation. Add a test case to the colocated `stdlib/<module>.test.lin` file. Document it with a doc comment directly above the export: a one-line imperative summary ending with a period, then `// @param name  meaning`, `// @returns …` (including the `Error`/`Null` arm of a `T | Error`/`T | Null` result) and optionally `// @example expr   // result`. The docs site's stdlib reference is generated from these by `docs-site/builder/gen-stdlib.lin`; a module's header (its caller-facing intro) is the contiguous `//` block before its first `import`/`export`.

## Where things live by topic

- **Operator precedence** — `parse_or_expr` → `parse_and_expr` → `parse_comparison` → ... in `lin-parse/src/parser/expr.rs`. Mirror the spec §24.2 ladder when changing.
- **Iterator semantics** — `lin_iter` / `lin_for` intrinsics in `lin-runtime`; `lin_iter` constructs an opaque iterator handle. 
- **Equality** — implemented in codegen's `emit_eq`; objects are order-independent, arrays are ordered, cross-numeric (`Int == Float`) compares by value.
- **Display / `toString`** — `lin_to_string` in `lin-runtime/src/`.

## Reading order for a new contributor

1. `docs/SPECIFICATION.md` — what the language is meant to be.
2. `docs/STDLIB.md` — specification of the stdlib.
3. `docs/DECISIONS.md` — the language-design decisions and why; `docs/COMPILER.md` design notes for compiler internals. **Read these before touching the lexer or parser.**
4. `docs/PERFORMANCE.md` — the benchmarking process, the catalogue of optimisations, measured-negative results and current standing.
5. `crates/lin/tests/integration.rs` — what currently works end-to-end.
6. `examples/*.lin` — example programs.
