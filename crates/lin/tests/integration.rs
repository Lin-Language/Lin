// Compiler integration tests.
// Each test compiles a Lin snippet to a native binary and runs it.
// Requires `cargo build -p lin` to have been run first.
//
// Run with: cargo test -p lin

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

#[path = "common/leak_runtime.rs"]
mod leak_runtime;
#[path = "common/lld.rs"]
mod lld;

static TEST_COUNTER: TestCounter = TestCounter(AtomicU64::new(0));

/// Ids for scratch file names, unique across test processes too: two suites running in one
/// worktree would otherwise overwrite each other's binaries.
struct TestCounter(AtomicU64);

impl TestCounter {
    fn fetch_add(&self, n: u64, order: Ordering) -> u64 {
        u64::from(std::process::id()) * 1_000_000 + self.0.fetch_add(n, order)
    }
}

/// A scratch path under `target/` for a file with a fixed name, private to this test process.
fn scratch(name: &str) -> PathBuf {
    static SWEPT: std::sync::Once = std::sync::Once::new();
    SWEPT.call_once(remove_dead_processes_scratch);
    workspace_root().join(format!("target/lin_p{}_{name}", std::process::id()))
}

/// Some tests leave their fixed-name files behind, which a later run used to overwrite. With the
/// process id in the name they would pile up, so remove those of processes that have exited.
fn remove_dead_processes_scratch() {
    if !Path::new("/proc/self").exists() {
        return;
    }
    let Ok(entries) = fs::read_dir(workspace_root().join("target")) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let pid = name.to_str().and_then(|n| n.strip_prefix("lin_p")?.split_once('_')?.0.parse::<u32>().ok());
        if pid.is_some_and(|pid| !Path::new(&format!("/proc/{pid}")).exists()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent().unwrap()
        .parent().unwrap()
        .to_path_buf()
}

fn lin_bin() -> PathBuf {
    workspace_root().join("target/debug/lin")
}

/// A debug-STRIPPED copy of `liblin_runtime.a`, built once per test process.
///
/// Every integration test compiles a tiny program with `lin build`, and each such build is
/// dominated not by codegen but by the linker pulling the runtime static archive: in dev builds
/// that archive carries ~250MB of DWARF across ~1000 codegen-unit objects, so the per-test link is
/// hundreds of ms of archive I/O regardless of how small the test program is. Linking against a
/// `strip --strip-debug`'d copy (~95MB) roughly halves total suite wall-clock.
///
/// We strip a COPY and point `lin build` at it via `LIN_RUNTIME_LIB` (see `find_runtime_lib`),
/// deliberately leaving the canonical `target/debug/liblin_runtime.a` untouched — local
/// ASan/UAF-hunting links against that and relies on its runtime symbolization. The string
/// comparisons these tests make never need a symbolized backtrace, so stripping costs them nothing.
///
/// Best-effort: if the canonical archive or the `strip` tool is missing, returns `None` and tests
/// fall back to the full-debug archive (correct, just slower). Built once via `OnceLock`.
fn stripped_runtime_lib() -> Option<&'static Path> {
    static STRIPPED: OnceLock<Option<PathBuf>> = OnceLock::new();
    STRIPPED.get_or_init(|| strip_archive_copy("liblin_runtime")).as_deref()
}

// A program that spawns threads links `liblin_runtime_shared.a`, found next to the archive named by
// `LIN_RUNTIME_LIB`: the canonical one in `target/debug`, or the leak-count / ASan flavour beside the
// leak-count / ASan archive a test selects. It is deliberately not overridden here, so each runtime
// override gets its own matching shared flavour.

fn strip_archive_copy(stem: &str) -> Option<PathBuf> {
    let canonical = workspace_root().join(format!("target/debug/{stem}.a"));
    if !canonical.exists() {
        return None;
    }
    // Keyed on the canonical archive's size and mtime, so a copy stripped from an older
    // archive (e.g. one restored from a build cache with a newer mtime) is never reused.
    let meta = fs::metadata(&canonical).ok()?;
    let stamp = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    let stripped = workspace_root().join(format!("target/debug/{stem}.stripped.{}.{}.a", meta.len(), stamp));
    let needs_rebuild = !stripped.exists();

    if needs_rebuild {
        // Build into a process-unique temp, then atomically rename into place. This keeps
        // the rebuild safe when more than one test process runs at once (e.g. `cargo test
        // --workspace` alongside another invocation): each writes its own temp and the
        // rename is atomic, so no reader ever observes a half-written archive.
        let pid = std::process::id();
        let tmp = workspace_root()
            .join(format!("target/debug/.{stem}.stripped.{}.a", pid));
        if fs::copy(&canonical, &tmp).is_err() {
            return None;
        }
        // GNU strip (Linux) takes --strip-debug; Apple's strip (macOS) spells it -S. Pick
        // via host cfg — the test process runs on its own host.
        let strip_flag = if cfg!(target_os = "macos") { "-S" } else { "--strip-debug" };
        let ok = Command::new("strip")
            .arg(strip_flag)
            .arg(&tmp)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            // strip unavailable/failed: drop the temp and use the canonical archive.
            let _ = fs::remove_file(&tmp);
            return None;
        }
        if fs::rename(&tmp, &stripped).is_err() {
            let _ = fs::remove_file(&tmp);
            return None;
        }
    }
    Some(stripped)
}

/// The entry directory of the one compiler build that has written to `dir`'s module cache.
fn cache_entry_dir(dir: &std::path::Path) -> PathBuf {
    let mut builds = fs::read_dir(dir.join(".lin-cache")).unwrap().map(|e| e.unwrap().path()).filter(|p| {
        p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("m-"))
    });
    let entries = builds.next().expect("no cache entry directory");
    assert!(builds.next().is_none());
    entries
}

/// A `lin` Command pre-armed with the `LIN_ALLOW_INTRINSICS` escape hatch (ADR-032) so the
/// compiler's own intrinsic-exercising fixtures (which write user-level `.lin` sources that call
/// `lin_*` directly) keep type-checking. Tests that must exercise the gate REJECTING an intrinsic
/// build a bare `Command::new(lin_bin())` instead, WITHOUT this env var.
fn lin_cmd() -> Command {
    let mut cmd = Command::new(lin_bin());
    cmd.env("LIN_ALLOW_INTRINSICS", "1");
    lld::use_lld(&mut cmd);
    // Link against the debug-stripped runtime copy (see `stripped_runtime_lib`) to cut per-test
    // link time. Best-effort: absent → `lin build` falls back to the canonical archive.
    // Under `LIN_SANITIZE=address` the ASan runtime (found by `lin build`, or via an explicit
    // `LIN_ASAN_RUNTIME_LIB`) must be linked: never override it with the stripped copy.
    if std::env::var_os("LIN_SANITIZE").is_none() {
        if let Some(rt) = stripped_runtime_lib() {
            cmd.env("LIN_RUNTIME_LIB", rt);
        }
    }
    cmd
}

/// Several independent programs compiled and run as ONE binary. Each case is `(test name, source,
/// expected stdout lines)`; its source is a section of the combined program, after a marker line, so
/// the output splits back into per-case results. Imports are merged and the cases were selected so
/// their top-level names do not clash. When the combined build fails or any case's output differs,
/// every case is rerun on its own, so the failure names the case that is broken (and says so when a
/// case passes alone but fails combined).
fn run_cases(cases: &[(&str, &str, &[&str])]) {
    let mut imports: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> = Default::default();
    imports.entry("std/io".into()).or_default().insert("print".into());
    let mut body = String::new();
    for (i, (_, src, _)) in cases.iter().enumerate() {
        let mut rest = String::new();
        let mut text = *src;
        while let Some(pos) = text.find("import {") {
            if pos == 0 || text.as_bytes()[pos - 1] == b'\n' {
                let close = text[pos..].find('}').expect("import without a closing brace") + pos;
                let names = &text[pos + "import {".len()..close];
                let path = text[close..].split('"').nth(1).expect("import path");
                for n in names.split(',') {
                    let n = n.trim();
                    if !n.is_empty() {
                        imports.entry(path.to_string()).or_default().insert(n.to_string());
                    }
                }
                let end = text[close..].find('\n').map_or(text.len(), |e| close + e + 1);
                rest.push_str(&text[..pos]);
                text = &text[end..];
            } else {
                rest.push_str(&text[..pos + "import {".len()]);
                text = &text[pos + "import {".len()..];
            }
        }
        rest.push_str(text);
        body.push_str(&format!("print(\"@@case {}\")\n{}\n", i, rest));
    }
    let mut combined = String::new();
    for (path, names) in &imports {
        combined.push_str(&format!("import {{ {} }} from \"{}\"\n", names.iter().cloned().collect::<Vec<_>>().join(", "), path));
    }
    combined.push_str(&body);
    let combined_result = std::panic::catch_unwind(|| run(&combined));
    let mut failures: Vec<String> = Vec::new();
    if let Ok(lines) = &combined_result {
        let mut sections: Vec<Vec<&str>> = vec![Vec::new(); cases.len()];
        let mut cur = None;
        for l in lines {
            if let Some(n) = l.strip_prefix("@@case ") {
                cur = n.parse::<usize>().ok();
            } else if let Some(c) = cur {
                sections[c].push(l);
            }
        }
        for (i, (name, _, expected)) in cases.iter().enumerate() {
            if sections[i] != *expected {
                failures.push(format!("{name}: expected {expected:?}, got {:?}", sections[i]));
            }
        }
        if failures.is_empty() {
            return;
        }
    }
    let mut alone: Vec<String> = Vec::new();
    for (name, src, expected) in cases {
        match std::panic::catch_unwind(|| run(src)) {
            Ok(out) if out == *expected => {}
            Ok(out) => alone.push(format!("{name}: expected {expected:?}, got {out:?}")),
            Err(_) => alone.push(format!("{name}: fails on its own (see the panic above)")),
        }
    }
    if alone.is_empty() {
        panic!("every case passes on its own but the combined build fails or differs: {failures:?}\ncombined source:\n{combined}");
    }
    panic!("failing cases:\n{}", alone.join("\n"));
}

/// Compile `source` to a temp binary and return stdout lines.
/// Panics if compilation or execution fails.
fn run(source: &str) -> Vec<String> {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));

    fs::write(&src_path, source).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");

    let _ = fs::remove_file(&src_path);

    assert!(
        compile.status.success(),
        "compilation failed:\nstderr: {}\nstdout: {}\nsource:\n{}",
        String::from_utf8_lossy(&compile.stderr),
        String::from_utf8_lossy(&compile.stdout),
        source
    );

    let run_out = Command::new(&bin_path)
        .output()
        .expect("failed to run compiled binary");

    let _ = fs::remove_file(&bin_path);

    assert!(
        run_out.status.success(),
        "runtime error:\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&run_out.stderr),
        String::from_utf8_lossy(&run_out.stdout),
    );

    let stdout = String::from_utf8_lossy(&run_out.stdout);
    stdout
        .lines()
        .map(|l| l.to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Compile and run, expect either compilation or runtime failure.
/// Returns the combined stderr + stdout for assertion.
fn run_expect_err(source: &str) -> String {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_err_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_err_{}", id));

    fs::write(&src_path, source).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");

    let _ = fs::remove_file(&src_path);

    if !compile.status.success() {
        let _ = fs::remove_file(&bin_path);
        return format!(
            "{}{}",
            String::from_utf8_lossy(&compile.stderr),
            String::from_utf8_lossy(&compile.stdout)
        );
    }

    let run_out = Command::new(&bin_path)
        .output()
        .expect("failed to run compiled binary");

    let _ = fs::remove_file(&bin_path);

    assert!(
        !run_out.status.success(),
        "expected error but program succeeded\nstdout: {}",
        String::from_utf8_lossy(&run_out.stdout)
    );

    format!(
        "{}{}",
        String::from_utf8_lossy(&run_out.stderr),
        String::from_utf8_lossy(&run_out.stdout)
    )
}

/// Compile source to a binary, pipe stdin_data to it, return trimmed stdout.
fn run_with_stdin(source: &str, stdin_data: &str) -> String {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_stdin_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_stdin_{}", id));

    fs::write(&src_path, source).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");

    let _ = fs::remove_file(&src_path);

    assert!(
        compile.status.success(),
        "compilation failed:\nstderr: {}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let mut child = Command::new(&bin_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child.stdin.as_mut().unwrap().write_all(stdin_data.as_bytes()).unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let _ = fs::remove_file(&bin_path);

    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Compile source to a binary, run it with `prog_args` appended after argv[0],
/// and return its trimmed stdout. Panics if compilation or execution fails.
fn run_with_args(source: &str, prog_args: &[&str]) -> String {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_args_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_args_{}", id));

    fs::write(&src_path, source).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");

    let _ = fs::remove_file(&src_path);

    assert!(
        compile.status.success(),
        "compilation failed:\nstderr: {}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let run_out = Command::new(&bin_path)
        .args(prog_args)
        .output()
        .expect("failed to run compiled binary");

    let _ = fs::remove_file(&bin_path);

    assert!(
        run_out.status.success(),
        "runtime error:\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&run_out.stderr),
        String::from_utf8_lossy(&run_out.stdout),
    );

    String::from_utf8_lossy(&run_out.stdout).trim().to_string()
}

#[path = "integration_topics/sums.rs"]
mod sums;
#[path = "integration_topics/workers.rs"]
mod workers;
#[path = "integration_topics/write_hold.rs"]
mod write_hold;
#[path = "integration_topics/rc_leaks.rs"]
mod rc_leaks;
#[path = "integration_topics/closures.rs"]
mod closures;
#[path = "integration_topics/record_returns.rs"]
mod record_returns;
#[path = "integration_topics/function_value_copies.rs"]
mod function_value_copies;
#[path = "integration_topics/records.rs"]
mod records;
#[path = "integration_topics/record_params.rs"]
mod record_params;
#[path = "integration_topics/copy_records.rs"]
mod copy_records;
#[path = "integration_topics/static_records.rs"]
mod static_records;
#[path = "integration_topics/anyval_functions.rs"]
mod anyval_functions;
#[path = "integration_topics/arrays.rs"]
mod arrays;
#[path = "integration_topics/static_arrays.rs"]
mod static_arrays;
#[path = "integration_topics/in_place.rs"]
mod in_place;
#[path = "integration_topics/maps.rs"]
mod maps;
#[path = "integration_topics/strings.rs"]
mod strings;
#[path = "integration_topics/stdlib.rs"]
mod stdlib;
#[path = "integration_topics/checker.rs"]
mod checker;
#[path = "integration_topics/generics.rs"]
mod generics;
#[path = "integration_topics/misc.rs"]
mod misc;
#[path = "integration_topics/literal_unions.rs"]
mod literal_unions;
#[path = "integration_topics/modules.rs"]
mod modules;
#[path = "integration_topics/fmt.rs"]
mod fmt;
#[path = "integration_topics/returns.rs"]
mod returns;
#[path = "integration_topics/local_fns.rs"]
mod local_fns;
#[path = "integration_topics/var_narrowing.rs"]
mod var_narrowing;
#[path = "integration_topics/lost_writes.rs"]
mod lost_writes;
#[path = "integration_topics/decode.rs"]
mod decode;
#[path = "integration_topics/queries.rs"]
mod queries;
#[path = "integration_topics/narrowing.rs"]
mod narrowing;
#[path = "integration_topics/list_patterns.rs"]
mod list_patterns;
#[path = "integration_topics/chain_order.rs"]
mod chain_order;
#[path = "integration_topics/fused_endings.rs"] mod fused_endings;

struct TempProject(PathBuf);

impl TempProject {
    fn new(tag: &str, files: &[(&str, &str)]) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("lin_{}_{}_{}", tag, std::process::id(), id));
        fs::create_dir_all(&dir).unwrap();
        for (name, src) in files {
            fs::write(dir.join(name), src).unwrap();
        }
        TempProject(dir)
    }

    fn path(&self, module: &str) -> String {
        self.0.join(module).to_str().unwrap().to_string()
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const STATEFUL_LIB: &str = "import { print } from \"std/io\"\n\
    export val makeCounter = (): (() => Int64) =>\n\
    \x20 var c = 0\n\
    \x20 return () =>\n\
    \x20   c = c + 1\n\
    \x20   return c\n\
    export val next = makeCounter()\n\
    export val noisy = (tag: String, v: Int64): Int64 =>\n\
    \x20 print(tag)\n\
    \x20 return v\n\
    val traced = noisy(\"init\", 1)\n\
    export val table: Int64[] = [1, 2, 3, 4]\n\
    export val readTable = (): Int64 => table[0] + traced\n\
    export val seed = (): Int64 =>\n\
    \x20 print(\"seed\")\n\
    \x20 return 7\n\
    export val once = seed()\n";

struct TempDirGuard(std::path::PathBuf);
impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{}_{}", tag, std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        TempDirGuard(dir)
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const TYPED_CLOSURE_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { length } from "std/array"
val f1 = (x: Int64): Int64 => x * 3 + 1
val f2 = (x: Int64): Int64 => x * 5 + 2
val fs: ((Int64) => Int64)[] = [f1, f2]
val h1 = (x: Float64): Float64 => x * 1.5
val hs: ((Float64) => Float64)[] = [h1]
val s1 = (s: String): String => "${s}!"
val s2 = (s: String): Int32 => s.length()
val ss: ((String) => String)[] = [s1]
val ls: ((String) => Int32)[] = [s2]
val widen = (x: Int32): Int32 => x + 1
val wide: ((Int32) => Int64)[] = [widen]
val b1 = (x: UInt8): Boolean => x > 3u8
val bs: ((UInt8) => Boolean)[] = [b1]
val mk = (k: Int64): (Int64) => Int64 => (x: Int64): Int64 => x + k
val adders: ((Int64) => Int64)[] = [mk(10), mk(20)]
type Box = { "run": (Int64) => Int64 }
val bx: Box = { "run": mk(7) }
val opaque = (g: Function, v: Int64): Int64 => g(v)
var total: Int64 = 0
range(0, 6).for(i =>
  total = total + fs[i % 2](i) + adders[i % 2](i) + bx["run"](i)
)
print(toString(total))
print(toString(hs[0](2.0)))
print(ss[0]("hi"))
print(toString(ls[0]("four")))
print(toString(wide[0](41)))
print(toString(bs[0](5u8)))
print(toString(bs[0](2u8)))
print(toString(opaque(f1, 4)))
"#;

// #403: the worker owns a private deep copy of its handler's captured state (`val`s and `var`
// cells); parent and worker never share it after creation. The captures here live in a function
// scope (a captured top-level binding is a module global, not a capture).
const WORKER_PRIVATE_STATE_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { worker, request, close, Worker } from "std/async"

type Rec = { "id": Int32, "tags": String[] }

val run = (): Null =>
  var count = 0
  var log = [1]
  var name = "w"
  var maybe: String | Null = null
  val label = "L"
  val nums = [1, 2, 3]
  val cfg = { "a": 1, "b": "x" }
  val rec: Rec = { "id": 7, "tags": ["p", "q"] }
  val u: Int32 | String = "uu"
  val j: AnyVal = { "k": [1, 2] }
  val w = worker(
    (msg: String): String =>
      count = count + 1
      push(log, count)
      name = "${name}${msg}"
      maybe = name
      return "${label}${toString(count)}:${toString(length(log))}:${name}:${toString(nums)}:${toString(cfg)}:${toString(rec)}:${toString(u)}:${toString(j)}",
    () => null
  )
  // The parent mutates its own copies after creation: invisible to the worker.
  count = 100
  push(log, 99)
  name = "main"
  print(request(w, "a"))
  print(request(w, "b"))
  // ... and the worker's mutations are invisible to the parent.
  print("${toString(count)} ${toString(length(log))} ${name}")
  close(w)
  null

run()
"#;

const WORKER_PRIVATE_STATE_OUT: [&str; 3] = [
    r#"L1:2:wa:[1, 2, 3]:{"a": 1, "b": "x"}:{"id": 7, "tags": ["p", "q"]}:uu:{"k": [1, 2]}"#,
    r#"L2:3:wab:[1, 2, 3]:{"a": 1, "b": "x"}:{"id": 7, "tags": ["p", "q"]}:uu:{"k": [1, 2]}"#,
    "100 2 main",
];

/// Build `src` and run it expecting a runtime fault; returns the stderr.
fn run_expecting_fault(src: &str) -> String {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src_path, src).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "build failed:\nstderr: {}", String::from_utf8_lossy(&compile.stderr));
    let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
    let _ = fs::remove_file(&bin_path);
    assert!(!out.status.success(), "expected a runtime fault, got success:\n{}", String::from_utf8_lossy(&out.stdout));
    String::from_utf8_lossy(&out.stderr).to_string()
}

/// Build `source` against the leak-count runtime and return its `live_allocs`, or `None` when that
/// runtime has not been built (`scripts/build-leakcount-runtime.sh`).
fn live_allocs_with_leak_runtime(source: &str, tag: &str) -> Option<u64> {
    live_allocs_with_leak_runtime_env(source, tag, &[])
}

/// [`live_allocs_with_leak_runtime`] with extra environment for the compiler (e.g. `LIN_RC_INSERT_ONLY=...`).
fn live_allocs_with_leak_runtime_env(source: &str, tag: &str, env: &[(&str, &str)]) -> Option<u64> {
    leak_counts_with_leak_runtime_env(source, tag, env).map(|(live, _)| live)
}

/// `(live_allocs, total_allocs)` of `source` run against the leak-count runtime, or `None` when it is not built.
fn leak_counts_with_leak_runtime_env(source: &str, tag: &str, env: &[(&str, &str)]) -> Option<(u64, u64)> {
    let ws = workspace_root();
    let rt = match std::env::var_os("LIN_FUZZ_LEAK_RUNTIME") {
        Some(p) => PathBuf::from(p),
        None => leak_runtime::fresh_default_runtime().unwrap_or_else(|| ws.join("target/leakcount-runtime/debug/liblin_runtime.a")),
    };
    if !rt.exists() {
        assert!(
            std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_none_or(|v| v != "1"),
            "leak-count runtime not built (scripts/build-leakcount-runtime.sh) but LIN_REQUIRE_LEAKCOUNT_RUNTIME is set"
        );
        eprintln!("skipped: leak-count runtime not built");
        return None;
    }
    let src = scratch(&format!("lin_leak_{tag}.lin"));
    let bin = scratch(&format!("lin_leak_{tag}"));
    fs::write(&src, source).unwrap();
    let compile = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_RUNTIME_LIB", &rt)
        .env_remove("LIN_NO_OPT")
        .envs(env.iter().copied())
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    let _ = fs::remove_file(&src);
    assert!(compile.status.success(), "compile failed: {}", String::from_utf8_lossy(&compile.stderr));
    let out = Command::new(&bin).output().unwrap();
    let _ = fs::remove_file(&bin);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err
        .lines()
        .find_map(|l| l.strip_prefix("LEAK_COUNT: live_allocs="))
        .unwrap_or_else(|| panic!("no LEAK_COUNT line: {err}"));
    let live = line.split_whitespace().next().and_then(|n| n.parse().ok());
    let total = line.split("total_allocs=").nth(1).and_then(|n| n.trim().parse().ok());
    match (live, total) {
        (Some(l), Some(t)) => Some((l, t)),
        _ => panic!("malformed LEAK_COUNT line: {err}"),
    }
}

/// #422: closures stored in union slots, cloned into arrays, records and closure environments, and a
/// partial application over a closure, in a loop. A boxed function owns its closure reference (clone
/// retains, release drops). `body` defines `store(i: Int32): Int32`.
fn boxed_function_leak_prog(body: &str, n: u32) -> String {
    format!(r#"import {{ range, for }} from "std/iter"
import {{ push }} from "std/array"
import {{ print }} from "std/io"
import {{ toString }} from "std/string"
type F = (Int32) => Int32
val apply = (f: F, x: Int32): Int32 => f(x)
val call = (u: Int32 | F, x: Int32): Int32 =>
  return match u
    is Int32 => u
    else => u(x)
{body}
var t = 0
range(0, {n}).for(i => t = t + store(i))
print(toString(t > 0))
"#)
}

const BOXED_FN_UNION_BODY: &str = r#"val store = (i: Int32): Int32 =>
  val k = i + 1
  val g: F = (x: Int32): Int32 => x + k
  val u: Int32 | F = g
  var us: (Int32 | F)[] = []
  us.push(u)
  us.push(u)
  val rec = { "f": u, "n": 1 }
  val h = (x: Int32): Int32 => call(u, x)
  return h(1)"#;

// #437: the closure is bound to a union AND partially applied; boxing a read of a named binding used to
// drop the binding's own scope release.
const BOXED_FN_UNION_PARTIAL_BODY: &str = r#"val store = (i: Int32): Int32 =>
  val k = i + 1
  val g: F = (x: Int32): Int32 => x + k
  val u: Int32 | F = g
  val part = apply(g,)
  return part(1) + 1"#;

const BOXED_FN_PARTIAL_BODY: &str = r#"val store = (i: Int32): Int32 =>
  val k = i + 1
  val g: F = (x: Int32): Int32 => x + k
  val part = apply(g,)
  return part(1) + 1"#;

/// Live allocations for `prog(30)` vs `prog(240)` must match (no per-call leak). A missing leak-count
/// runtime skips, except under `LIN_REQUIRE_LEAKCOUNT_RUNTIME` where it fails.
fn assert_no_per_call_leak(prog: impl Fn(u32) -> String, tag: &str) {
    let a = live_allocs_with_leak_runtime(&prog(30), &format!("{tag}_a"));
    let b = live_allocs_with_leak_runtime(&prog(240), &format!("{tag}_b"));
    let (Some(a), Some(b)) = (a, b) else {
        assert!(
            std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_none_or(|v| v != "1"),
            "leak-count runtime not built (scripts/build-leakcount-runtime.sh)"
        );
        return;
    };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

/// Build `source` and run it, failing if it has not exited within `secs` (a deadlock shape).
fn run_with_timeout(source: &str, tag: &str, secs: u64) -> String {
    let ws = workspace_root();
    let src = scratch(&format!("lin_to_{tag}.lin"));
    let bin = scratch(&format!("lin_to_{tag}"));
    fs::write(&src, source).unwrap();
    let compile = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    let _ = fs::remove_file(&src);
    assert!(compile.status.success(), "compile failed: {}", String::from_utf8_lossy(&compile.stderr));
    let mut child = Command::new(&bin).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_file(&bin);
            panic!("program did not finish within {secs}s (deadlock?)");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let out = child.wait_with_output().unwrap();
    let _ = fs::remove_file(&bin);
    assert!(status.success(), "program failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn run_async_parallelism_probe() -> Vec<String> {
    run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"
import { sleep, now } from "std/time"

val unwrap = (r: Int32 | Error): Int32 =>
  return match r
    is Error => 0
    else => r

// Sequential baseline: two 150ms sleeps back to back (~300ms).
val seqStart = now()
sleep(150)
sleep(150)
val seqElapsed = now() - seqStart

// Parallel: the same two sleeps as concurrent thunks (~150ms if they really overlap).
val parStart = now()
val p1 = async(() =>
  sleep(150)
  return 1
)
val p2 = async(() =>
  sleep(150)
  return 2
)
val r1 = unwrap(await(p1))
val r2 = unwrap(await(p2))
val parElapsed = now() - parStart

print(toString(r1 + r2))
// Require a clear margin: parallel must beat sequential by more than a quarter of the
// sequential cost. Real overlap roughly halves it, so this has wide headroom yet still rejects
// a non-overlapping (sequential) implementation.
if parElapsed < seqElapsed - seqElapsed / 4 then print("PARALLEL") else print("SEQUENTIAL")
"#)
}

/// Start a loopback HTTP server that answers every request with the request's method and its
/// `x-*`/`content-type` headers (names lowercased, sorted, joined by `|`) as the body. It uses a plain
/// blocking `accept` with no timeout, so a slow compile under a loaded test run can't make it give up
/// before the client connects. The thread is detached and dies with the test process.
fn spawn_header_echo_server() -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            // Read the head, then any Content-Length body, so the client never sees a reset.
            let head_end = loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break None,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(i);
                }
            };
            let Some(head_end) = head_end else { continue };
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let mut lines = head.split("\r\n");
            let method = lines.next().unwrap_or("").split(' ').next().unwrap_or("").to_string();
            let mut shown: Vec<String> = Vec::new();
            let mut content_len = 0usize;
            for line in lines {
                let Some((name, value)) = line.split_once(':') else { continue };
                let name = name.trim().to_ascii_lowercase();
                let value = value.trim();
                if name == "content-length" {
                    content_len = value.parse().unwrap_or(0);
                }
                if name.starts_with("x-") || name == "content-type" {
                    shown.push(format!("{name}={value}"));
                }
            }
            while buf.len() < head_end + 4 + content_len {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            shown.sort();
            let body = format!("{method} {}", shown.join("|"));
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    port
}

// End-to-end richer-FFI + concurrency keystone tests: the examples/sdl/ project drives the REAL
// SDL3 3.4.10 C ABI (SDL_Init / SDL_CreateWindow / SDL_RenderFillRect / SDL_RenderReadPixels / …)
// against the committed REAL libSDL3.so (examples/sdl/libs/, soname chain
// libSDL3.so -> .so.0 -> .so.0.4.10). Each demo is compiled with `lin build`, then RUN from a
// directory other than the workspace with LD_LIBRARY_PATH cleared — so the only way the vendored
// .so resolves is the baked-in $ORIGIN-relative rpath (NEEDED is the soname libSDL3.so.0). Real
// SDL3 emits no synthetic QUIT, so each demo runs a FIXED frame count and self-terminates, then
// proves rendering by reading a pixel back with SDL_RenderReadPixels. The demos require the dummy
// video driver (no display in CI), so the spawned binary is run with SDL_VIDEODRIVER=dummy.

/// Build `example` with `lin build`, run it from the temp dir with LD_LIBRARY_PATH cleared (proving
/// the $ORIGIN rpath finds the vendored .so) and SDL_VIDEODRIVER=dummy (headless), assert exit 0,
/// and return its stdout.
fn run_sdl_demo(ws: &std::path::Path, lin_bin: &std::path::Path, example: &str, out_name: &str) -> String {
    let example_path = ws.join(example);
    let output_bin = scratch(out_name);
    let compile_out = Command::new(lin_bin)
        .args(["build", example_path.to_str().unwrap(), "-o", output_bin.to_str().unwrap()])
        .current_dir(ws)
        .output()
        .expect("failed to run lin build");
    assert!(
        compile_out.status.success(),
        "lin build {} failed: {}",
        example,
        String::from_utf8_lossy(&compile_out.stderr)
    );
    let run_out = Command::new(&output_bin)
        .current_dir(std::env::temp_dir())
        .env_remove("LD_LIBRARY_PATH")
        .env("SDL_VIDEODRIVER", "dummy")
        .output()
        .expect("failed to run sdl demo binary");
    assert!(
        run_out.status.success(),
        "{} failed (rpath not resolving the vendored .so, or SDL init failed): status={} stderr={}",
        example,
        run_out.status,
        String::from_utf8_lossy(&run_out.stderr)
    );
    String::from_utf8_lossy(&run_out.stdout).into_owned()
}

// examples/vulkan_game: a small 3D game (Lin game logic + maths + meshes) rendering with Vulkan
// through a thin C shim and the vendored libSDL3. The headless mode runs a fixed number of frames
// with a scripted pilot on an offscreen Vulkan target (Mesa lavapipe in CI), reads the pixels
// back, asserts on them and writes a PNG. Skipped when there is no Vulkan loader or no usable
// Vulkan driver (the binary exits 3), so machines without Vulkan stay green.
fn vulkan_loader_present() -> bool {
    ["/usr/lib/x86_64-linux-gnu", "/usr/lib64", "/usr/lib", "/lib/x86_64-linux-gnu"]
        .iter()
        .any(|d| std::path::Path::new(d).join("libvulkan.so.1").exists())
}

// ── Formatter idempotency ─────────────────────────────────────────────────────

/// Lex, parse, and format a Lin source string, preserving comments. Panics on parse errors.
fn fmt(source: &str) -> String {
    let mut lexer = lin_lex::Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    let comments = lexer.comments().to_vec();
    let mut parser = lin_parse::Parser::new(tokens);
    let module = parser.parse_module();
    assert!(
        parser.diagnostics.is_empty(),
        "parse errors: {:?}\nsource:\n{}",
        parser.diagnostics.iter().map(|d| d.message.clone()).collect::<Vec<_>>(),
        source
    );
    lin_parse::Formatter::with_comments(source, comments).format_module(&module)
}

/// Parse a source string and return the parser diagnostics' messages (no panic on errors).
fn parse_diagnostics(source: &str) -> Vec<String> {
    let mut lexer = lin_lex::Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    let mut parser = lin_parse::Parser::new(tokens);
    let _ = parser.parse_module();
    parser.diagnostics.iter().map(|d| d.message.clone()).collect()
}

/// Count `//` occurrences in a string (proxy for comment count for the corpus sanity check).
fn count_comments(s: &str) -> usize {
    s.matches("//").count()
}

/// True if the source has no relative/sibling import (only `std/...` or `foreign`), so it
/// can be type-checked as a standalone temp file in the workspace root.
fn is_self_contained(source: &str) -> bool {
    !source.lines().any(|l| {
        let t = l.trim_start();
        // A top-level `replace` (ADR-036) is only legal in a `*.test.lin`, which the temp-file
        // check cannot reproduce.
        t.starts_with("replace ")
            || (t.starts_with("import") && (t.contains("\"./") || t.contains("\"../")))
    })
}

/// `lin check <path>` succeeds.
fn lin_check_ok(path: &std::path::Path) -> bool {
    lin_cmd()
        .args(["check", path.to_str().unwrap()])
        .current_dir(workspace_root())
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// `lin check` succeeds on a source string (written to a temp file alongside the source
/// dir so relative imports still resolve). Used to check formatted output in place.
fn lin_check_ok_source(source: &str) -> bool {
    // Write into the workspace root so `std/...` imports resolve via the embedded stdlib;
    // corpus files use only std imports or sibling modules, and a root temp file can't see
    // siblings — so multi-module files are checked via the real path in lin_check_ok and
    // this single-file check focuses on the formatted-text validity of self-contained files.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let p = ws.join(format!("target/fmt_check_{}.lin", id));
    std::fs::write(&p, source).unwrap();
    let ok = lin_cmd()
        .args(["check", p.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    let _ = std::fs::remove_file(&p);
    ok
}

/// Build + run with a custom `LIN_SPEC_BUDGET`, returning the compile stderr (for the warning)
/// and the program's stdout lines.
fn run_with_spec_budget(source: &str, budget: &str) -> (String, Vec<String>) {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_budget_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_budget_{}", id));
    fs::write(&src_path, source).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_SPEC_BUDGET", budget)
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));
    let stderr = String::from_utf8_lossy(&compile.stderr).to_string();

    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = fs::remove_file(&bin_path);
    assert!(run_out.status.success(), "runtime error:\n{}",
        String::from_utf8_lossy(&run_out.stderr));
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    let lines: Vec<String> = stdout.lines().filter(|l| !l.is_empty()).map(|l| l.to_string()).collect();
    (stderr, lines)
}

/// Find the first `$T<digits>` token in `ir` (a garbage unbound-TypeVar monomorph name). Returns
/// the matched substring, or `None`. Deliberately dependency-free (no `regex` crate in this test
/// binary): scan for the `$T` marker followed by ASCII digits.
fn regex_lite_find_t_id(ir: &str) -> Option<String> {
    let bytes = ir.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'$' && bytes[i + 1] == b'T' && bytes[i + 2].is_ascii_digit() {
            let start = i;
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            return Some(ir[start..j].to_string());
        }
        i += 1;
    }
    None
}

// ADR-036 amendment (#58): exports the compiler lowers inline (never a swappable `Named` call) used
// to have `replace` silently ignored; they are now a compile error. Ordinary exports stay mockable.
fn check_test_lin(body: &str) -> (bool, String) {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let path = ws.join(format!("target/lin_replace_inline_{}.test.lin", id));
    fs::write(&path, body).unwrap();
    let out = lin_cmd()
        .args(["check", path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&path);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    (out.status.success(), combined)
}

// -----------------------------------------------------------------------------
// `lin check` resolves imports (regression: it previously type-checked the bare
// parsed module without loading imports, so any error that depended on an
// imported symbol's real type was silently accepted — `check` passed programs
// that `build` correctly rejected).
// -----------------------------------------------------------------------------

/// Run `lin check <file>` on `source`. Returns (success, combined stderr+stdout).
fn check_source(source: &str) -> (bool, String) {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_check_{}.lin", id));
    fs::write(&src_path, source).unwrap();

    let out = lin_cmd()
        .args(["check", src_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");

    let _ = fs::remove_file(&src_path);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    (out.status.success(), combined)
}

/// Run `lin build <file>` on `source` (no run). Returns whether it compiled.
fn build_succeeds(source: &str) -> bool {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_build_only_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_build_only_{}", id));
    fs::write(&src_path, source).unwrap();

    let out = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");

    let _ = fs::remove_file(&src_path);
    let _ = fs::remove_file(&bin_path);
    out.status.success()
}

// --- `lin test --reporter json` NDJSON contract tests --------------------------
//
// These run a fixture .test.lin through the real `lin test --reporter json` subprocess
// and assert the NDJSON contract the VSCode extension relies on. They are the guard that
// keeps the schema stable.

/// Write `source` to a uniquely-named `<name>.test.lin` under target/ and return its path.
fn write_test_fixture(source: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let path = ws.join(format!("target/lin_jsonrep_{}.test.lin", id));
    fs::write(&path, source).unwrap();
    path
}

/// Run `lin test <fixture> --reporter json [extra...]` and return (exit_success, stdout_lines).
fn run_test_json(fixture: &Path, extra: &[&str]) -> (bool, Vec<String>) {
    let ws = workspace_root();
    let mut args = vec!["test", fixture.to_str().unwrap(), "--reporter", "json"];
    args.extend_from_slice(extra);
    let out = lin_cmd()
        .args(&args)
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin test — run `cargo build -p lin` first");
    let success = out.status.success();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<String> = stdout.lines().map(|l| l.to_string()).filter(|l| !l.trim().is_empty()).collect();
    (success, lines)
}

const TWO_TEST_FIXTURE: &str = r#"import { expect, toBe, test, suite, run } from "std/test"

val s = suite("contract", [
  test("passing test", () =>
    [expect(1).toBe(1)]
  ),
  test("failing test", () =>
    [expect(1).toBe(2)]
  )
])

run(s)
"#;

// A test that calls `print(...)` must have that stdout forwarded as an `output` NDJSON record
// (schema 2). This is what populates the VSCode Test Results output tab; without it the runner's
// `##LINTEST##` records swallow all other stdout.
const PRINT_FIXTURE: &str = r#"import { expect, toBe, test, suite, run } from "std/test"
import { print } from "std/io"

val s = suite("with output", [
  test("prints then passes", () =>
    val _: Null = print("hello from test")
    return [
      expect(1).toBe(1)
    ]
  )
])

run(s)
"#;

// A failing equality matcher (`toBe`) must carry STRUCTURED `expected`/`actual` as proper JSON
// values (not regex-scraped strings), while a non-comparison matcher (`toSatisfy`) must NOT —
// it stays message-only. This is the end-to-end contract the VSCode diff relies on.
const STRUCTURED_FIXTURE: &str = r#"import { expect, toBe, toSatisfy, test, suite, run } from "std/test"

val s = suite("structured", [
  test("equality fail", () =>
    [expect(2).toBe(3)]
  ),
  test("string with quotes", () =>
    [expect("he said \"hi\"").toBe("bye")]
  ),
  test("satisfy fail", () =>
    [expect(5).toSatisfy(x => x > 10)]
  )
])

run(s)
"#;

// --- `lin test` timeout diagnostics ------------------------------------------
//
// A hanging test file used to report a bare `TIMEOUT <file>` with no output and left the child
// process running forever. `std/test` now prints a `##LINTEST## {"event":"start",...}` marker
// before each test body (gated on LIN_TEST_TRACE, which `lin test` always sets), the CLI streams
// the binary's output so it survives the kill, and the last `start` marker names the hung test.

/// A fixture whose SECOND test spins forever. The first test passing (and being reported as
/// started) is what proves the CLI picks the LAST start marker, not merely the first.
const HANGING_FIXTURE: &str = r#"import { expect, toBe, test, suite, run } from "std/test"

val spin = (n: Int32): Int32 =>
  return if n == 0 then
    0
  else
    spin(n)

val s = suite("hang", [
  test("finishes quickly", () =>
    [expect(1).toBe(1)]
  ),
  test("hangs forever", () =>
    [expect(spin(1)).toBe(0)]
  )
])

run(s)
"#;

/// The SECOND of three tests indexes out of bounds: only it fails, the other two still run.
const FAULTING_FIXTURE: &str = r#"import { expect, toBe, test, suite, run } from "std/test"

val xs = [1, 2, 3]
val idx = xs.length() + 4

val s = suite("fault", [
  test("before fault", () =>
    [expect(1).toBe(1)]
  ),
  test("faulting test", () =>
    [expect(xs[idx]).toBe(1)]
  ),
  test("after fault", () =>
    [expect(2).toBe(2)]
  )
])

run(s)
"#;

// A test binary that leaves a BACKGROUND PROCESS running must not stall the runner.
//
// The reader threads that stream the binary's stdout/stderr only finish at EOF, and EOF needs
// every write end closed. `std/process`'s `spawn` leaves stderr inherited, so a spawned
// grandchild that outlives the test binary keeps the pipe open after the binary has exited —
// an unconditional `join()` on the readers then blocks for that grandchild's whole lifetime,
// with no timeout left to rescue it (the child is already reaped). This regressed
// `stdlib/process.test.lin` into a 30s "PASS" under parallel load. `run_binary` now bounds the
// join with a short grace period; this fixture makes the failure deterministic rather than
// load-dependent.
//
// The sleeper self-reaps a few seconds later, so the test leaves nothing running for long, and
// a regression costs seconds rather than a spawned daemon's full lifetime.
const ORPHAN_PIPE_FIXTURE: &str = r#"import { expect, toBe, test, suite, run } from "std/test"
import { spawn } from "std/process"

val s = suite("orphan pipe holder", [
  test("spawns a process that outlives the binary", () =>
    val h = spawn("sh", ["-c", "exec sleep 5"])
    return [expect(h is Error).toBe(false)]
  )
])

run(s)
"#;

/// Parse the `(N.NNs)` duration the human reporter prints on a result line.
fn parse_reported_secs(line: &str) -> Option<f64> {
    let (_, rest) = line.rsplit_once('(')?;
    rest.trim_end_matches(')').strip_suffix('s')?.parse::<f64>().ok()
}

#[cfg(unix)]
fn libc_sigabrt() -> i32 {
    6
}

// ───────────────── Stack allocation of non-escaping sealed records (Stage 4) ─────────────────
// The escape analysis (lin_ir::escape) marks an all-scalar sealed-record construction whose value
// PROVABLY does not escape its frame for stack allocation (a reused function-entry-block alloca,
// no lin_sealed_alloc) AND suppresses the Retain/Release emission on it (so the alloca SROA-promotes
// to registers). The KEY soundness property — never stack-allocating a record that escapes (a
// use-after-return) — is ASan-gated in CI; these tests pin observable behaviour for the stack path,
// the heap fallbacks, a high-iteration no-stack-overflow loop, and the RC-suppressed IR shape.

/// Build `source` with LIN_EMIT_IR=1 + LIN_NO_OPT=1 and return the raw (pre-optimization) LLVM IR
/// text. Used to assert the SHAPE of the emitted IR (e.g. no lin_rc_retain / lin_sealed_release /
/// lin_sealed_alloc on a stack-resident sealed record's hot loop).
fn build_ir(source: &str) -> String {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_ir_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_ir_{}", id));
    let ll_path = ws.join(format!("target/lin_test_ir_{}.ll", id));
    fs::write(&src_path, source).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        // IR-shape assertions are about the un-instrumented IR (ASan adds allocas/calls).
        .env_remove("LIN_SANITIZE")
        .env_remove("LIN_VERIFY_STATIC_IS")
        .env_remove("LIN_VERIFY_ARRAY_FORM")
        .env_remove("LIN_UNWIND_PADS")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&src_path);
    let _ = fs::remove_file(&bin_path);
    assert!(
        compile.status.success(),
        "compilation failed:\nstderr: {}\nsource:\n{}",
        String::from_utf8_lossy(&compile.stderr),
        source
    );
    let ir = fs::read_to_string(&ll_path).expect("LLVM IR .ll not emitted");
    let _ = fs::remove_file(&ll_path);
    ir
}

const INTERP_LOOP_SRC: &str = r#"
import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

val run = (n: Int32): Int32 =>
  var total = 0
  range(0, n).for(i =>
    if "${i} and ${i}" == "x" then total = total + 1
  )
  return total

print(toString(run(10000000)))
"#;

/// Extract the body text of the LLVM function `define ... @<name>(...) { ... }` from emitted IR.
/// Matches on `@<name>(` so it doesn't catch a prefixed/suffixed symbol.
fn ir_function(ir: &str, name: &str) -> String {
    let needle = format!("@{name}(");
    let mut out = String::new();
    let mut in_fn = false;
    for line in ir.lines() {
        if !in_fn && line.starts_with("define ") && line.contains(&needle) {
            in_fn = true;
        }
        if in_fn {
            out.push_str(line);
            out.push('\n');
            if line == "}" {
                break;
            }
        }
    }
    assert!(!out.is_empty(), "function @{name} not found in IR");
    out
}

// ───────────────────────────────────────────────────────────────────────────
// unboxed-sumtype Stage 3 — sum values crossing container / `sum|Null` / dynamic
// boundaries. These exercise the materialize-to-boxed boundary (a recursive sum
// value stored into a record/AnyVal field or `{String:sum}` map, passed to a
// `sum|Null` param, or fed to toString) projecting back to a correct SumNode on
// read — the canonical "build a tree, store it, read it back, traverse it, assert
// the CORRECT numeric result" patterns. (Before this fix these crashed / mis-read
// the discriminant: a SumNode pointer stored raw under TAG_OBJECT was read back as
// a LinObject → null-deref / "non-exhaustive match".)
// ───────────────────────────────────────────────────────────────────────────

const ST3_AST_PRELUDE: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
type Num   = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "op", "op": Int32, "left": Expr, "right": Expr }
type Expr  = Num | BinOp
val eval = (e: Expr): Int32 =>
  return match e
    is Num => e["value"]
    is BinOp =>
      val l = eval(e["left"])
      val r = eval(e["right"])
      if e["op"] == 0 then l + r
      else if e["op"] == 1 then l - r
      else l * r
"#;

const ANYVAL_OVERLOAD_PRELUDE: &str = r#"import { print } from "std/io"
import { length } from "std/array"
import { fromJson } from "std/json"
type A = { "n": Int32 }
type As = A[]
val f = (x: A): Int32 => x["n"]
val f = (x: A[]): Int32 => x.length
"#;

/// Build `source` under `LIN_VERIFY_RC=strict` (the static RC-balance verifier fails the build on
/// any imbalance), run the binary, and return its stdout lines.
fn run_rc_strict(source: &str) -> Vec<String> {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src_path, source).unwrap();
    let compile = lin_cmd()
        .env("LIN_VERIFY_RC", "strict")
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(
        compile.status.success(),
        "strict build failed:\nstderr: {}",
        String::from_utf8_lossy(&compile.stderr),
    );
    let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
    let _ = fs::remove_file(&bin_path);
    assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect()
}

/// Like `run`, but executes the binary under `ulimit -s <kb>`.
#[cfg(target_os = "linux")]
fn run_with_stack_kb(source: &str, kb: u64) -> Vec<String> {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src_path, source).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&compile.stderr));
    let run_out = Command::new("sh")
        .arg("-c")
        .arg(format!("ulimit -s {kb}; exec \"$0\""))
        .arg(&bin_path)
        .output()
        .expect("failed to run compiled binary");
    let _ = fs::remove_file(&bin_path);
    assert!(
        run_out.status.success(),
        "runtime error (stack {kb} KB): {:?}\nstderr: {}",
        run_out.status,
        String::from_utf8_lossy(&run_out.stderr),
    );
    String::from_utf8_lossy(&run_out.stdout).lines().filter(|l| !l.is_empty()).map(|l| l.to_string()).collect()
}

const DROP_SLOT_KINDS: &str = r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { length } from "std/array"
type Leaf = { "n": Int32, "s": String }
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "e": String }
type Ex = Num | Neg
type Rec = {
  "i": Int32,
  "f": Float64,
  "b": Boolean,
  "s": String,
  "a": Int32[],
  "m": { String: Int32 },
  "r": Leaf,
  "ol": Leaf | Null,
  "e": Ex,
  "x": String | Null
}
val mk = (n: Int32): Rec =>
  return {
    "i": n,
    "f": 1.5,
    "b": true,
    "s": "str${n}",
    "a": [n, n + 1],
    "m": { "k": n },
    "r": { "n": n, "s": "leaf${n}" },
    "ol": { "n": n, "s": "ol${n}" },
    "e": { "k": "neg", "e": "neg${n}" },
    "x": "x${n}"
  }
val once = (n: Int32): Int32 =>
  val r = mk(n)
  return r["a"].length()
val twice = (n: Int32): Int32 =>
  val r = mk(n)
  val xs = [r, r]
  val ys = [r, r]
  return xs.length() + ys.length()
range(0, COUNT).for(i =>
  once(i)
  return twice(i)
)
print("done")
"#;

const DROP_DISTINCT_SUM_FIELDS: &str = r#"import { print } from "std/io"
import { range, for } from "std/iter"
type E1a = { "k": "a", "s": String }
type E1b = { "k": "b", "n": Int32 }
type E1 = E1a | E1b
type E2a = { "k": "a", "n": Int32 }
type E2b = { "k": "b", "s": String }
type E2 = E2a | E2b
type A = { "e": E1 }
type B = { "e": E2 }
val mkA = (i: Int32): A => { "e": { "k": "a", "s": "a${i}" } }
val mkA2 = (i: Int32): A => { "e": { "k": "b", "n": i } }
val mkB = (i: Int32): B => { "e": { "k": "a", "n": i } }
val mkB2 = (i: Int32): B => { "e": { "k": "b", "s": "b${i}" } }
var n = 0
range(0, 50).for(i =>
  val a = mkA(i)
  val a2 = mkA2(i)
  val b = mkB(i)
  val b2 = mkB2(i)
  n = n + 1
)
print(n)
"#;

const DROP_DIFFERENT_SIZED_CHILDREN: &str = r#"import { print } from "std/io"
import { range, for } from "std/iter"
type C1 = { "a": Int32 }
type C2 = { "a": Int64, "b": Int64, "c": Int64, "d": Int64 }
type P1 = { "s": String, "c": C1 }
type P2 = { "s": String, "c": C2 }
val mk1 = (i: Int32): P1 => { "s": "p1-${i}", "c": { "a": i } }
val mk2 = (i: Int32): P2 => { "s": "p2-${i}", "c": { "a": 1, "b": 2, "c": 3, "d": 4 } }
var n = 0
range(0, 50).for(i =>
  val p = mk1(i)
  val q = mk2(i)
  n = n + 1
)
print(n)
"#;

const DROP_SUM_VARIANT_WITH_MAP: &str = r#"import { print } from "std/io"
import { range, for } from "std/iter"
type A = { "k": "a", "m": { String: Int32 } }
type B = { "k": "b", "n": Int32 }
type E = A | B
val mk = (i: Int32): E => { "k": "a", "m": { "x": i } }
var n = 0
range(0, 100).for(i =>
  val e = mk(i)
  n = n + 1
)
print(n)
"#;

/// The recursive sum and its sub-union used by the #163 tests: `Op`'s `Ex` children are full `Ex`
/// nodes, not `Op` nodes.
const SUB_UNION_163_PRELUDE: &str = r#"type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
type Op = Neg | Add
val ev = (e: Ex): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
val evOp = (o: Op): Int32 => match o
  is Neg => 0 - ev(o["x"])
  is Add => ev(o["l"]) + ev(o["r"])
"#;

/// Virtual-memory cap for programs that must run in constant space: a per-call box leak over
/// millions of iterations exceeds it and aborts the program.
#[cfg(target_os = "linux")]
const FLAT_NULLABLE_VMEM_CAP_KB: u64 = 60_000;

/// Like `run`, but executes the binary under `ulimit -v <cap_kb>`.
#[cfg(target_os = "linux")]
fn run_with_vmem_cap_kb(source: &str, cap_kb: u64) -> Vec<String> {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src_path, source).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(
        compile.status.success(),
        "compilation failed:\nstderr: {}\nsource:\n{}",
        String::from_utf8_lossy(&compile.stderr),
        source
    );
    let run_out = Command::new("sh")
        .arg("-c")
        .arg(format!("ulimit -v {}; exec \"$0\"", vmem_cap_arg(cap_kb)))
        .arg(&bin_path)
        .output()
        .expect("failed to run compiled binary");
    let _ = fs::remove_file(&bin_path);
    assert!(
        run_out.status.success(),
        "runtime error (memory cap {cap_kb} KB):\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&run_out.stderr),
        String::from_utf8_lossy(&run_out.stdout),
    );
    String::from_utf8_lossy(&run_out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect()
}

// --- `std/test` `run` over an array of suites, and zero-test files ------------

fn run_test_human(source: &str) -> (bool, String) {
    let fixture = write_test_fixture(source);
    let out = lin_cmd()
        .args(["test", fixture.to_str().unwrap()])
        .current_dir(workspace_root())
        .output()
        .expect("failed to invoke lin test - run `cargo build -p lin` first");
    let _ = fs::remove_file(&fixture);
    (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
}

// ---------------------------------------------------------------------------------------------
// Bundled link toolchain (COMPILER.md § Bundled linker): lld + static musl, no system C compiler needed.
//
// These tests need an assembled toolchain (`scripts/build-toolchain.sh`, default output
// `target/lin-toolchain`, or `$LIN_TOOLCHAIN_DIR`) and are SKIPPED (pass with a note) when there
// is none, so a plain `cargo test --workspace` keeps working on machines without the musl target.
// CI's `bundled-toolchain` job assembles it and runs them for real.
// ---------------------------------------------------------------------------------------------

fn bundled_toolchain_dir() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let dir = std::env::var_os("LIN_TOOLCHAIN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join("target/lin-toolchain"));
    // The toolchain must be FRESH: built for exactly this lin (runtime stamp) and this lin must
    // contain the embedded linker. A stale toolchain is skipped (it would link a mismatched
    // runtime), unless LIN_REQUIRE_BUNDLED_TOOLCHAIN=1 (CI), where any skip is a failure.
    let check = || -> Result<(), String> {
        let stamp_out = Command::new(lin_bin())
            .arg("__toolchain-stamp")
            .output()
            .map_err(|e| format!("could not run lin: {e}"))?;
        let expected = String::from_utf8_lossy(&stamp_out.stdout).trim().to_string();
        let lld_ok = Command::new(lin_bin())
            .args(["__lin-lld", "--version"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !lld_ok {
            return Err("target/debug/lin was built without `--features embedded-lld`".to_string());
        }
        match fs::read_to_string(dir.join("STAMP")) {
            Err(_) => Err(format!("no toolchain at {}", dir.display())),
            Ok(s) if s.trim() != expected => Err(format!(
                "toolchain at {} is stale (stamp `{}`, lin expects `{}`)",
                dir.display(),
                s.trim(),
                expected
            )),
            Ok(_) => Ok(()),
        }
    };
    let problem = match check() {
        Ok(()) => return Some(dir),
        Err(p) => p,
    };
    let msg = format!("bundled-toolchain test needs a fresh toolchain: {problem} (run scripts/build-toolchain.sh)");
    if std::env::var_os("LIN_REQUIRE_BUNDLED_TOOLCHAIN").is_some() {
        panic!("{msg}");
    }
    eprintln!("skipping: {msg}");
    None
}

/// An empty directory to use as `PATH`, so no `cc`/`gcc`/`clang`/`ld` can be found.
fn empty_path_dir() -> PathBuf {
    let d = scratch("lin_empty_path");
    fs::create_dir_all(&d).unwrap();
    d
}

/// A directory of POISONED `cc`/`gcc`/`clang`/`ld` shims to PREPEND to the normal `PATH`: each one
/// records that it was invoked (by touching `<dir>/invoked`) and fails. Lets a test keep ordinary
/// tools on `PATH` (std/process tests spawn `sh`, `echo`, …) while proving the C toolchain is never
/// used.
#[cfg(unix)]
fn poisoned_cc_path_dir(tag: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let d = workspace_root().join(format!("target/lin_poisoned_cc_{}_{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    for tool in ["cc", "gcc", "clang", "clang-22", "c++", "g++", "ld", "ld.lld", "ld.bfd", "ld.gold"] {
        let p = d.join(tool);
        fs::write(&p, format!("#!/bin/sh\ntouch '{}/invoked'\nexit 1\n", d.display())).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    d
}

/// `lin` with the bundled toolchain selected and the dev-harness runtime override cleared
/// (`LIN_RUNTIME_LIB` points at the glibc runtime, which the bundled path must not use).
fn bundled_lin_cmd(toolchain: &Path, path: &std::ffi::OsStr, force: bool) -> Command {
    let mut cmd = Command::new(lin_bin());
    cmd.env("PATH", path)
        .env("LIN_TOOLCHAIN_DIR", toolchain)
        .env_remove("LIN_RUNTIME_LIB")
        .env_remove("LIN_SANITIZE");
    if force {
        cmd.env("LIN_LINKER", "bundled");
    } else {
        cmd.env_remove("LIN_LINKER");
    }
    cmd
}

/// Assert `path` is a fully static ELF executable: no `PT_INTERP` (dynamic loader) and no
/// `PT_DYNAMIC` program header. Parsed by hand so the test needs no `file`/`readelf`.
fn assert_fully_static_elf(path: &Path) {
    let bytes = fs::read(path).unwrap();
    assert!(bytes.len() > 64 && &bytes[..4] == b"\x7fELF", "{} is not an ELF file", path.display());
    assert_eq!(bytes[4], 2, "expected a 64-bit ELF");
    let u16_at = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]) as usize;
    let u32_at = |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    let u64_at = |o: usize| {
        let mut b = [0u8; 8];
        b.copy_from_slice(&bytes[o..o + 8]);
        u64::from_le_bytes(b) as usize
    };
    let phoff = u64_at(0x20);
    let phentsize = u16_at(0x36);
    let phnum = u16_at(0x38);
    for i in 0..phnum {
        let p_type = u32_at(phoff + i * phentsize);
        assert_ne!(p_type, 3, "{} has PT_INTERP — it is dynamically linked", path.display());
        assert_ne!(p_type, 2, "{} has PT_DYNAMIC — it is dynamically linked", path.display());
    }
}

/// Build `main` twice — bundled toolchain with an EMPTY `PATH`, and system `cc` — run both from the
/// workspace root, and assert identical exit status + stdout. Returns the (shared) stdout.
fn assert_bundled_matches_system(tc: &Path, main: &Path, tag: &str, force: bool) -> String {
    let ws = workspace_root();
    let bundled_bin = scratch(&format!("lin_bundled_{}", tag));
    let system_bin = scratch(&format!("lin_system_{}", tag));

    let b = bundled_lin_cmd(tc, empty_path_dir().as_os_str(), force)
        .args(["build", main.to_str().unwrap(), "-o", bundled_bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .unwrap();
    assert!(
        b.status.success(),
        "{tag}: bundled build failed:\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&b.stderr),
        String::from_utf8_lossy(&b.stdout)
    );
    assert_fully_static_elf(&bundled_bin);

    let s = lin_cmd()
        .env("LIN_LINKER", "system")
        .args(["build", main.to_str().unwrap(), "-o", system_bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .unwrap();
    assert!(s.status.success(), "{tag}: system build failed: {}", String::from_utf8_lossy(&s.stderr));

    let rb = Command::new(&bundled_bin).current_dir(&ws).output().unwrap();
    let rs = Command::new(&system_bin).current_dir(&ws).output().unwrap();
    let _ = fs::remove_file(&bundled_bin);
    let _ = fs::remove_file(&system_bin);
    assert_eq!(
        rb.status.code(),
        rs.status.code(),
        "{tag}: exit status differs (bundled stderr: {})",
        String::from_utf8_lossy(&rb.stderr)
    );
    let out_b = String::from_utf8_lossy(&rb.stdout).into_owned();
    let out_s = String::from_utf8_lossy(&rs.stdout).into_owned();
    assert_eq!(out_b, out_s, "{tag}: static-musl and system-cc builds printed different output");
    out_b
}

/// The `ulimit -v` argument for memory-capped runs. ASan reserves terabytes of virtual address space
/// for its shadow, so under `LIN_SANITIZE=address` the cap is lifted (ASan then guards UAFs; the
/// leak half of these tests is covered by the normal, un-sanitized run).
fn vmem_cap_arg(cap_kb: u64) -> String {
    if std::env::var_os("LIN_SANITIZE").is_some() { "unlimited".to_string() } else { cap_kb.to_string() }
}

/// Like `run_rc_strict`, but runs the binary under a 70 MB virtual-memory cap so a per-iteration
/// reference leak (which the STATIC strict verifier cannot see) aborts the run instead of passing.
fn run_rc_strict_mem_capped(source: &str) -> Vec<String> {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src_path, source).unwrap();
    let compile = lin_cmd()
        .env("LIN_VERIFY_RC", "strict")
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "strict build failed:\nstderr: {}", String::from_utf8_lossy(&compile.stderr));
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("ulimit -v {}; exec {}", vmem_cap_arg(70000), bin_path.to_str().unwrap()))
        .output()
        .expect("failed to run binary");
    let _ = fs::remove_file(&bin_path);
    assert!(out.status.success(), "binary failed (leak under memory cap?): {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect()
}

/// Genuine tail recursion must STILL be a loop: 10M iterations at -O0 would overflow the stack
/// if the TCO jump were lost.
fn run_no_opt(source: &str) -> Vec<String> {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_tco_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_tco_{}", id));
    fs::write(&src_path, source).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&compile.stderr));
    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = fs::remove_file(&bin_path);
    assert!(run_out.status.success(), "runtime error (stack overflow?):\nstderr: {}", String::from_utf8_lossy(&run_out.stderr));
    String::from_utf8_lossy(&run_out.stdout).lines().map(|l| l.to_string()).filter(|l| !l.is_empty()).collect()
}

/// Like `run`, but builds with extra environment variables (e.g. `LIN_NO_OPT=1`).
fn run_env(source: &str, envs: &[(&str, &str)]) -> Vec<String> {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_env_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_env_{}", id));
    fs::write(&src_path, source).unwrap();
    let mut cmd = lin_cmd();
    cmd.args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let compile = cmd.output().expect("failed to invoke lin binary");
    let _ = fs::remove_file(&src_path);
    assert!(
        compile.status.success(),
        "compilation failed:\n{}\nsource:\n{}",
        String::from_utf8_lossy(&compile.stderr),
        source
    );
    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = fs::remove_file(&bin_path);
    assert!(run_out.status.success(), "runtime error: {}", String::from_utf8_lossy(&run_out.stderr));
    String::from_utf8_lossy(&run_out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Exact ownership verifier (PERFORMANCE.md § Exact ownership verifier): leaks it found, each pinned under the 60 MB memory cap.
// ---------------------------------------------------------------------------------------------

/// Build `source` under `LIN_VERIFY_RC=exact` (the exact ownership verifier fails the build on any
/// finding not in its triaged list), run the binary, and return its stdout lines.
fn run_rc_exact(source: &str) -> Vec<String> {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src_path, source).unwrap();
    let compile = lin_cmd()
        .env("LIN_VERIFY_RC", "exact")
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(
        compile.status.success(),
        "exact-ownership build failed:\nstderr: {}",
        String::from_utf8_lossy(&compile.stderr),
    );
    let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
    let _ = fs::remove_file(&bin_path);
    assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect()
}

/// Build and run a two-module program whose dependency `b` imports the entry `main` back (#298);
/// returns the program's stdout.
fn run_entry_cycle(tag: &str, main_src: &str, b_src: &str) -> String {
    let dir = std::env::temp_dir().join(format!("lin_entry_cycle_{}_{}", tag, std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("main.lin"), main_src).unwrap();
    std::fs::write(dir.join("b.lin"), b_src).unwrap();
    let bin_path = dir.join("m.out");
    let compile = lin_cmd()
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary");
    let combined = format!("{}{}", String::from_utf8_lossy(&compile.stderr), String::from_utf8_lossy(&compile.stdout));
    assert!(compile.status.success(), "expected the entry-import cycle to compile, got: {combined}");
    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(run_out.status.success(), "stderr: {}", String::from_utf8_lossy(&run_out.stderr));
    String::from_utf8_lossy(&run_out.stdout).to_string()
}

fn run_failing_binary(src: &str) -> String {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin = ws.join(format!("target/lin_test_{}", id));
    fs::write(&path, src).unwrap();
    let c = lin_cmd().args(["build", path.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    let _ = fs::remove_file(&path);
    assert!(c.status.success(), "build failed: {}", String::from_utf8_lossy(&c.stderr));
    let out = std::process::Command::new(&bin).output().unwrap();
    let _ = fs::remove_file(&bin);
    assert!(!out.status.success(), "expected a runtime fault");
    String::from_utf8_lossy(&out.stderr).to_string()
}

/// Compile and run (the ownership insertion pass, PERFORMANCE.md § Ownership insertion, always runs) with the exact
/// verifier checking its output. With `asan`, the program is also instrumented and linked against the
/// mimalloc-free ASan runtime (so a use-after-free is reported rather than silently reusing memory);
/// returns `None` (test skipped) when that runtime has not been built (`scripts/build-asan-runtime.sh`).
fn run_rc_insert(source: &str, asan: bool) -> Option<Vec<String>> {
    run_asan_case(source, asan, false)
}

/// [`run_rc_insert`] with ASan's leak detector optional (`leaks`: a leak fails the run).
fn run_asan_case(source: &str, asan: bool, leaks: bool) -> Option<Vec<String>> {
    run_asan_case_lib(source, None, asan, leaks)
}

/// [`run_asan_case`] with an imported user module: `lib` is written next to the program and `{LIB}` in
/// `source` is its import path (`"./{LIB}"`).
fn run_asan_case_lib(source: &str, lib: Option<&str>, asan: bool, leaks: bool) -> Option<Vec<String>> {
    run_asan_case_full(source, lib, asan, leaks, true)
}

/// [`run_asan_case_lib`] with the exact ownership verifier optional (`exact`).
fn run_asan_case_full(source: &str, lib: Option<&str>, asan: bool, leaks: bool, exact: bool) -> Option<Vec<String>> {
    run_asan_case_full_env(source, lib, asan, leaks, exact, &[])
}

/// [`run_asan_case_full`] with extra compiler environment.
fn run_asan_case_full_env(source: &str, lib: Option<&str>, asan: bool, leaks: bool, exact: bool, env: &[(&str, &str)]) -> Option<Vec<String>> {
    let ws = workspace_root();
    if asan && !leak_runtime::fresh_asan_runtime().is_some() {
        eprintln!("skipped: ASan runtime not built (scripts/build-asan-runtime.sh)");
        return None;
    }
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    let lib_name = format!("lin_test_lib_{}", id);
    let lib_path = ws.join(format!("target/{}.lin", lib_name));
    if let Some(l) = lib {
        fs::write(&lib_path, l).unwrap();
    }
    fs::write(&src_path, source.replace("{LIB}", &lib_name)).unwrap();
    let mut cmd = lin_cmd();
    if exact {
        cmd.env("LIN_VERIFY_RC", "exact");
    }
    cmd.envs(env.iter().copied());
    if asan {
        // `lin_cmd()` points `LIN_RUNTIME_LIB` at the mimalloc runtime, which `lin build` prefers over the
        // ASan one: drop it so the ASan runtime (mimalloc-free, instrumented) is what gets linked.
        cmd.env("LIN_SANITIZE", "address").env_remove("LIN_RUNTIME_LIB");
    }
    let compile = cmd
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    let _ = fs::remove_file(&lib_path);
    assert!(compile.status.success(), "build failed:\nstderr: {}", String::from_utf8_lossy(&compile.stderr));
    let out = std::process::Command::new(&bin_path)
        .env("ASAN_OPTIONS", if leaks { "detect_leaks=1" } else { "detect_leaks=0" })
        .output()
        .expect("failed to run binary");
    let _ = fs::remove_file(&bin_path);
    assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
    Some(String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect())
}

/// Stage 9d (boxed unions as classes): builds `source` (the exact verifier is on) and runs it, then again under ASan
/// with the leak detector; both runs must print exactly `want` (checked by hand, and against the pre-flip hand-placed
/// RC path when the cases were written). The ASan half is skipped when the ASan runtime has not been built.
fn assert_union_case(source: &str, want: &[&str]) {
    let want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
    assert_eq!(run_asan_case(source, false, false).expect("build"), want, "plain build");
    if let Some(ins) = run_asan_case(source, true, true) {
        assert_eq!(ins, want, "ASan + leak detector");
    }
}

fn partial_application_all_argument_kinds() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"
type P = { "x": Int32, "name": String }
type A = { "k": "a", "n": Int32 }
type B = { "k": "b", "s": String }
type S = A | B
type V = Int32 | String
val showStr = (s: String, n: Int32): String => "${s}${n}"
val showArr = (xs: Int32[], n: Int32): String => "${toString(xs)}${n}"
val showP = (p: P, n: Int32): String => "${p["name"]}${p["x"] + n}"
val showNP = (p: P | Null, n: Int32): String =>
  return match p
    is Null => "null${n}"
    else => "${p["name"]}${n}"
val showS = (s: S, n: Int32): String =>
  return match s
    is A => "a${s["n"] + n}"
    is B => "${s["s"]}${n}"
val showNS = (s: S | Null, n: Int32): String =>
  return match s
    is Null => "null${n}"
    is A => "a${s["n"] + n}"
    is B => "${s["s"]}${n}"
val showV = (v: V, n: Int32): String => "${toString(v)}${n}"
val showFn = (f: (Int32) => Int32, n: Int32): String => toString(f(n))
val add3 = (a: Int32, b: Int32, c: Int32): Int32 => a + b + c
val viaStr = (f: (String, Int32) => String, s: String): (Int32) => String => f(s,)
val viaArr = (f: (Int32[], Int32) => String, s: Int32[]): (Int32) => String => f(s,)
val viaP = (f: (P, Int32) => String, s: P): (Int32) => String => f(s,)
val viaNP = (f: (P | Null, Int32) => String, s: P | Null): (Int32) => String => f(s,)
val viaS = (f: (S, Int32) => String, s: S): (Int32) => String => f(s,)
val viaNS = (f: (S | Null, Int32) => String, s: S | Null): (Int32) => String => f(s,)
val viaV = (f: (V, Int32) => String, s: V): (Int32) => String => f(s,)
val viaFn = (f: ((Int32) => Int32, Int32) => String, s: (Int32) => Int32): (Int32) => String => f(s,)
val viaAdd = (f: (Int32, Int32, Int32) => Int32, a: Int32, b: Int32): (Int32) => Int32 => f(a, b,)
val mk = (i: Int32): Null =>
  val s = "s${i}"
  val xs = [i, i + 1]
  val p: P = { "x": i, "name": "p${i}" }
  val np: P | Null = { "x": i, "name": "np${i}" }
  val sa: S = { "k": "a", "n": i }
  val sb: S = { "k": "b", "s": "sb${i}" }
  val ns: S | Null = { "k": "b", "s": "ns${i}" }
  val v: V = "v${i}"
  val d1 = showStr(s,)
  val d2 = showArr(xs,)
  val d3 = showP(p,)
  val d4 = showNP(np,)
  val d5 = showS(sa,)
  val d6 = showS(sb,)
  val d7 = showNS(ns,)
  val d8 = showV(v,)
  val d9 = showFn(y => y + i,)
  val i1 = viaStr(showStr, s)
  val i2 = viaArr(showArr, xs)
  val i3 = viaP(showP, p)
  val i4 = viaNP(showNP, np)
  val i5 = viaS(showS, sa)
  val i6 = viaNS(showNS, ns)
  val i7 = viaV(showV, v)
  val i8 = viaFn(showFn, y => y * i)
  print("${d1(1)} ${d2(1)} ${d3(1)} ${d4(1)} ${d5(1)} ${d6(1)} ${d7(1)} ${d8(1)} ${d9(1)}")
  print("${i1(2)} ${i2(2)} ${i3(2)} ${i4(2)} ${i5(2)} ${i6(2)} ${i7(2)} ${i8(2)}")
  null
mk(3)
mk(4)
val sum2 = viaAdd(add3, 1, 2)
val t = async(() => sum2(10))
print(toString(await(t)))
val g = add3(1, 2,)
val t2 = async(() => g(20))
print(toString(await(t2)))
"#;
    let want: Vec<String> = [
        "s31 [3, 4]1 p34 np31 a4 sb31 ns31 v31 4",
        "s32 [3, 4]2 p35 np32 a5 ns32 v32 6",
        "s41 [4, 5]1 p45 np41 a5 sb41 ns41 v41 5",
        "s42 [4, 5]2 p46 np42 a6 ns42 v42 8",
        "13",
        "23",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, asan) {
            assert_eq!(out, want, "asan={asan}");
        }
    }
}

const SUM_491_TYPES: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
type Pass = { "type": "pass" }
type Fail = { "type": "fail", "message": String, "expected": AnyVal, "actual": AnyVal }
type Assertion = Pass | Fail
type TestPass = { "type": "pass", "name": String, "ms": Int64 }
type TestFail = { "type": "fail", "name": String, "failures": Assertion[], "ms": Int64 }
type TestSkip = { "type": "skip", "name": String }
type TestResult = TestPass | TestFail | TestSkip
type SM = { String: String }
val f: Fail = { "type": "fail", "message": "m", "expected": 1, "actual": null }
val mk = (n: String, fs: Assertion[]): TestResult =>
  return if n == "s" then { "type": "skip", "name": n } else { "type": "fail", "name": n, "failures": fs, "ms": 1 }
"#;

/// Build `src`, run it expecting a runtime fault, and return its STDOUT (what it printed before the fault).
fn run_failing_binary_stdout(src: &str) -> String {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin = ws.join(format!("target/lin_test_{}", id));
    fs::write(&path, src).unwrap();
    let c = lin_cmd().args(["build", path.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    let _ = fs::remove_file(&path);
    assert!(c.status.success(), "build failed: {}", String::from_utf8_lossy(&c.stderr));
    let out = std::process::Command::new(&bin).output().unwrap();
    let _ = fs::remove_file(&bin);
    assert!(!out.status.success(), "expected a runtime fault");
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// #507: an anon-layout specialisation (`(o: { "b": Int32 }) => o` called with a wider packed record)
/// returns the caller's packed `{ "b", "a" }` record, and the call site converts it to the open
/// `{ "b": Int32 }` it was checked at. Call sites used to read the packed struct as a boxed object, so
/// every store into a sealed slot (a local / global / captured `var`, an `if` join, an array literal, a
/// map value, `push`, a binding, a return) read it as the wrong representation and segfaulted.
const OPEN_INTO_PACKED_507: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type P = { "b": Int32 }
val id = (o: { "b": Int32 }) => o
val x = id({ "b": 1, "a": "s" })
print(toString(x["b"]))
var g: P = { "b": 0 }
g = id({ "b": 2, "a": "s" })
print(toString(g["b"]))
val f = (): Int32 =>
  var l: P = { "b": 0 }
  l = id({ "b": 3, "a": "s" })
  return l["b"]
print(toString(f()))
val cap = (): Int32 =>
  var c: P = { "b": 0 }
  val set = () =>
    c = id({ "b": 4, "a": "s" })
  set()
  return c["b"]
print(toString(cap()))
val t = true
val j: P = if t then id({ "b": 5, "a": "s" }) else { "b": 0 }
print(toString(j["b"]))
val arr: P[] = [{ "b": 0 }, id({ "b": 6, "a": "s" })]
print(toString(arr[1]["b"]))
val m: { String: P } = {}
m["k"] = id({ "b": 7, "a": "s" })
val mk2: P = m["k"]
print(toString(mk2["b"]))
val ps: P[] = []
ps.push(id({ "b": 8, "a": "s" }))
print(toString(ps[0]["b"]))
val r = (): P => id({ "b": 9, "a": "s" })
print(toString(r()["b"]))
val same = id({ "b": 10 })
print(toString(same["b"]))
var w = { "b": 1 }
w = id({ "b": 12, "a": "s" })
val k = if t then id({ "b": 13, "a": "x" }) else { "b": 3 }
val arr2 = [{ "b": 4 }, id({ "b": 14, "a": "y" })]
print(toString(w["b"] + k["b"] + arr2[1]["b"]))
"#;

/// #507: the result of an anon-layout specialisation used as the packed record it is: chained through a
/// second specialisation and through a generic function (whose specialisation is queued while the anon
/// specialisations are materialised, so both worklists run to a joint fixpoint), read straight off the
/// call, bound to a `val` that is read and passed on, and wrapped in an array, a record and a closure.
/// The `{ "x": o }` result is re-projected into its open-field type at the call site; the packed field
/// used to be stored as a map and released as one (a use-after-free, also with an exact-layout argument).
const ANON_SPEC_RESULT_SHAPES_507: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
val id = (o: { "b": Int32 }) => o
val inner = (o: { "b": Int32 }) => o
val outer = (o: { "b": Int32 }) => inner(o)
val gen = <T>(x: T): T => x
val viaGen = (o: { "b": Int32 }) => gen(o)
val bump = (o: { "b": Int32 }): Int32 => o["b"] + 1
val wrapA = (o: { "b": Int32 }) => [o]
val wrapO = (o: { "b": Int32 }) => { "x": o }
val mk = (o: { "b": Int32 }) => () => o
val step = (i: Int32): Int32 =>
  val r = { "b": i, "a": "s" }
  val x = id(r)
  val y = id(x)
  return x["b"] + y["b"] + bump(x) + bump(id(r)) + id(r)["b"]
val shown = (i: Int32): String =>
  val x = id({ "b": i, "a": "s" })
  return "${toString(x)} ${toString(x["b"])}"
print(toString(outer({ "b": 1, "a": "s" })["b"]))
print(toString(viaGen({ "b": 2, "a": "s" })["b"]))
print(toString(wrapA({ "b": 3, "a": "s" })[0]["b"]))
print(toString(wrapO({ "b": 4, "a": "s" })["x"]["b"]))
print(toString(wrapO({ "b": 5 })["x"]["b"]))
print(toString(mk({ "b": 6, "a": "s" })()["b"]))
print(toString(mk({ "b": 7 })()["b"]))
print(toString(step(2)))
print(shown(8))
"#;

/// #507 review: an anon-layout specialisation whose body builds a NEW object from its param
/// (`{ ...o, "b": o["b"] + 1 }`, always built as a map) typed that object at the caller's packed
/// layout, and returned it as one: the caller read the map as a packed record (a segfault in
/// `lin_map_set`). The spread is now kept at its declared type, the result is returned at the
/// declared type, and a param-derived result (`if c then o else ...`) keeps the packed layout.
const ANON_SPEC_FRESH_RESULT_507: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
val mod2 = (o: { "b": Int32 }) => { ...o, "b": o["b"] + 1 }
val inner = (o: { "b": Int32 }) =>
  val x = { ...o, "b": 7 }
  return x["b"]
val ext = (o: { "b": Int32 }) => { ...o, "c": 5 }
print(toString(mod2({ "b": 1 })))
print(toString(mod2({ "b": 1, "a": "s" })))
print(toString(mod2({ "b": 1, "a": "s" })["b"]))
val m = mod2({ "b": 1, "a": "s" })
print(toString(m["b"]))
print(toString(inner({ "b": 1, "a": "s" })))
print(toString(ext({ "b": 1, "a": "s" })))
"#;

/// #507 review: anon-param functions chained ACROSS a module boundary. The imported `b2`'s body
/// calls its sibling `b1`; re-homed into the importer, the sibling reference became a plain import
/// binding that was never re-specialised, so the call went to `b1`'s open-ABI symbol while the
/// specialised body typed its result at the packed layout (a segfault). The same with a generic in
/// the chain (`a1 = (o) => g1(o)`: `a1(r)["b"]` printed 0). Re-homed siblings are now registered and
/// re-specialised, like a same-module chain.
const ANON_SPEC_XMOD_LIB_507: &str = r#"export val b1 = (o: { "b": Int32 }) => o
export val b2 = (o: { "b": Int32 }) => b1(o)
export val g1 = <T>(o: T) => o
export val a1 = (o: { "b": Int32 }) => g1(o)
export val a2 = (o: { "b": Int32 }) => a1(o)
export val wrap = (o: { "b": Int32 }) => [b1(o)]
export val fresh = (o: { "b": Int32 }) => { ...b1(o), "b": 3 }
"#;

const ANON_SPEC_XMOD_MAIN_507: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { b1, b2, a1, a2, wrap, fresh } from "./{LIB}"
val r = { "b": 5, "a": "s" }
print(toString(b2(r)["b"]))
val z = b2(r)
print(toString(z))
print(toString(a1(r)["b"]))
print(toString(a2(r)["b"]))
print(toString(a2(r)))
print(toString(wrap(r)[0]["b"]))
print(toString(fresh(r)))
print(toString(b1({ "b": 6 })["b"]))
"#;

/// #560: two anonymous params of the SAME type, called with two different wider records, were both
/// specialised at one of the layouts (the substitution was keyed by the type), so the other was read
/// at the wrong offsets. Each param now takes its own layout.
const ANON_SPEC_SAME_TYPE_PARAMS_560: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
val two = (x: { "b": Int32 }, y: { "b": Int32 }) => x["b"] * 10 + y["b"]
val pick = (x: { "b": Int32 }, y: { "b": Int32 }) => y
print(toString(two({ "b": 1, "a": "s" }, { "c": true, "b": 2 })))
print(toString(two({ "b": 3 }, { "c": true, "b": 4 })))
print(toString(pick({ "b": 1, "a": "s" }, { "c": true, "b": 2 })))
print(toString(pick({ "b": 1, "a": "s" }, { "c": true, "b": 2 })["b"]))
"#;

/// #516: a closure RETURNED by an anon-layout specialisation (`(o) => () => [o]`) returned the
/// caller's packed array through its boxed result, which the caller unboxed at the declared
/// `{ "b": Int32 }[]`, reading packed records as maps (a segfault, on master too). A returned closure
/// now keeps its declared result type and converts its body to it.
const ANON_SPEC_RETURNED_CLOSURE_516: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
val mk3 = (o: { "b": Int32 }) => () => [o]
val mk = (o: { "b": Int32 }) => () => o
print(toString(mk3({ "b": 1, "a": "s" })()[0]["b"]))
print(toString(mk3({ "b": 2 })()[0]["b"]))
print(toString(mk3({ "b": 3, "a": "s" })()))
print(toString(mk({ "b": 4, "a": "s" })()["b"]))
"#;

const PARAMS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"

type P = { "x": Int64, "y": Int64 }
type W = { "x": Int64, "y": Int64, "z": Int64 }
type N = { "x": Int64 }

val fa = (m: P, k: Int64): Int64 =>
  m["x"] = 99
  return k
val fn = (m: N, k: Int64): Int64 =>
  m["x"] = 99
  return k
val fr = (m: N, k: Int64): Int64 => m["x"] + k
val fv = (m: AnyVal, k: Int64): Int64 =>
  m["x"] = 99
  return k
val fu = (m: P | Null, k: Int64): Int64 =>
  return if m is Null then k else
    m["x"] = 99
    k

val mk = (): P => { "x": 1, "y": 2 }
val sa: ((P, Int64) => Int64)[] = [fa, fr, fv, fu]
val sv: ((AnyVal, Int64) => Int64)[] = [fv]

val e1 = mk()
fa(e1, 0)
val e2 = mk()
val e2c: N = e2
fn(e2c, 0)
val e3 = mk()
fv(e3, 0)
val e4 = mk()
fu(e4, 0)
print("direct A N V U: ${e1["x"]} ${e2["x"]} ${e3["x"]} ${e4["x"]}")

val c1 = mk()
sa[0](c1, 0)
val c2 = mk()
sa[1](c2, 0)
val c3 = mk()
sa[2](c3, 0)
val c4 = mk()
sa[3](c4, 0)
print("typed  A N V U: ${c1["x"]} ${c2["x"]} ${c3["x"]} ${c4["x"]}")

val v3 = mk()
sv[0](v3, 0)
print("anyval-array V: ${v3["x"]}")

val d1 = mk()
val pd1 = fa(d1,)
pd1(0)
val d2 = mk()
val d2c: N = d2
val pd2 = fn(d2c,)
pd2(0)
val d3 = mk()
val pd3 = fv(d3,)
pd3(0)
val d4 = mk()
val pd4 = fu(d4,)
pd4(0)
print("dpart  A N V U: ${d1["x"]} ${d2["x"]} ${d3["x"]} ${d4["x"]}")

val p1 = mk()
val q1 = sa[0](p1,)
q1(0)
val p2 = mk()
val q2 = sa[1](p2,)
q2(0)
val p3 = mk()
val q3 = sa[2](p3,)
q3(0)
val p4 = mk()
val q4 = sa[3](p4,)
q4(0)
print("tpart  A N V U: ${p1["x"]} ${p2["x"]} ${p3["x"]} ${p4["x"]}")
val p5 = mk()
val q5 = sv[0](p5,)
q5(0)
print("vpart V: ${p5["x"]}")
"#;

const RETURNS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"

type P = { "x": Int64, "y": Int64 }
type W = { "x": Int64, "y": Int64, "z": Int64 }
type NN = { "x": Int64 }

val mkw = (): W => { "x": 1, "y": 2, "z": 3 }
val cw1: W = mkw()
val cw2: W = mkw()
val cw3: W = mkw()
val cw4: W = mkw()
val cw5: W = mkw()
val cw6: W = mkw()
val cw7: W = mkw()
val f1 = (a: P): W => cw1
val f2 = (a: P): W => cw2
val f3 = (a: P): W => cw3
val f4 = (a: P): W => cw4
val f5 = (a: P): W => cw5
val f6 = (a: P): W => cw6
val f7 = (a: P): W => cw7
val p0: P = { "x": 5, "y": 1 }

val r1: P = f1(p0)
r1["x"] = 0

val sw: ((P) => W)[] = [f2]
val sp: ((P) => P)[] = [f3]
val sa: ((P) => AnyVal)[] = [f4]
val sn: ((P) => NN)[] = [f5]
val r2: W = sw[0](p0)
r2["x"] = 0
val r3: P = sp[0](p0)
r3["x"] = 0
val r4 = sa[0](p0)
r4["x"] = 0
val r5 = sn[0](p0)
r5["x"] = 0
val d6: AnyVal = f6(p0)
d6["x"] = 0
val d7: NN = f7(p0)
d7["x"] = 0
print("direct W as P: ${cw1["x"]}")
print("closure typed W ${cw2["x"]}  P ${cw3["x"]}  AnyVal ${cw4["x"]}  NN ${cw5["x"]}")
print("direct AnyVal ${cw6["x"]} NN ${cw7["x"]}")
"#;

const GENERIC: &str = r#"import { print } from "std/io"
import { for } from "std/iter"
type P = { "x": Int64, "y": Int64 }
val mk = (): P => { "x": 1, "y": 2 }
val apply = <T>(v: T, f: (T) => Int64): Int64 => f(v)
val bump = (m: P): Int64 =>
  m["x"] = 99
  return 0
val bumpv = (m: AnyVal): Int64 =>
  m["x"] = 99
  return 0
val e1 = mk()
bump(e1)
val e2 = mk()
apply(e2, bump)
val e3 = mk()
apply(e3, m =>
  m["x"] = 99
  return 0
)
val e4 = mk()
val arr: P[] = [e4]
arr.for(m =>
  m["x"] = 99
)
val e5 = mk()
apply(e5, bumpv)
print("direct ${e1["x"]} apply ${e2["x"]} lambda ${e3["x"]} for ${e4["x"]} applyAnyVal ${e5["x"]}")
val cap: P = mk()
val fnr = (a: P): P | Null => cap
val snr: ((P) => P | Null)[] = [fnr]
val n1 = fnr(e1)
if n1 is Null then print("null") else
  n1["x"] = 77
print("cap direct ${cap["x"]}")
val n2 = snr[0](e1)
if n2 is Null then print("null") else
  n2["x"] = 55
print("cap closure ${cap["x"]}")
"#;

const SUM_FIELD_IN_VARIANT_DECLS: &str = r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Num = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "binop", "op": String, "left": Ast, "right": Ast }
type Ast = Num | BinOp
type Failure = { "type": "failure", "error": String }
type Cursor = { "type": "cursor", "node": Ast, "pos": Int32 }
type Step = Cursor | Failure
val pos = (s: Step): Int32 =>
  return match s
    is Cursor => s["pos"]
    is Failure => -1
"#;

const SUM_FIELD_CONVERSION_DECLS: &str = r#"import { print } from "std/io"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
type Op = Neg | Add
type Wrap = { "t": "w", "e": Ex }
type Zero = { "t": "z" }
type W = Wrap | Zero
val wrap = (o: Op): W => { "t": "w", "e": o }
val tagOf = (e: Ex): String => match e
  is Num => "num"
  is Neg => "neg"
  is Add => "add"
val inner = (w: W): String => match w
  is Wrap => tagOf(w["e"])
  is Zero => "zero"
val route = (e: Ex): String => match e
  is Num => "num"
  else => inner(wrap(e))
"#;

const SUM_NULLABLE_FIELD_DECLS: &str = r#"import { print } from "std/io"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
type Op = Neg | Add
type WrapN = { "t": "w", "e": Ex | Null }
type WrapE = { "t": "e", "e": Ex }
type Zero = { "t": "z" }
type W = WrapN | WrapE | Zero
val pick = (e: Ex): Op | Null => match e
  is Num => null
  else => e
val wrapN = (o: Op | Null): W => { "t": "w", "e": o }
val wrapNum = (n: Num): W => { "t": "e", "e": n }
val tagOf = (e: Ex | Null): String => match e
  is Null => "null"
  is Num => "num"
  is Neg => "neg"
  is Add => "add"
val inner = (w: W): String => match w
  is WrapN => tagOf(w["e"])
  is WrapE => tagOf(w["e"])
  is Zero => "zero"
"#;

const SUM_INTO_BOXED_SLOT_DECLS: &str =r#"import { print } from "std/io"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Ex = Num | Neg
type Holder = { "t": "h", "v": Ex | String }
type Empty = { "t": "e" }
type H = Holder | Empty
val hold = (e: Ex): H => { "t": "h", "v": e }
val describe = (h: H): String => match h
  is Holder => "${h["v"]}"
  is Empty => "empty"
"#;

// ---- PR #615 review: the four regressions the #563/#567 pattern change introduced ----

/// Run `src`, checking its output plainly and, where the
/// ASan runtime is built, under ASan with the leak detector (and the exact ownership verifier when `exact`).
fn assert_pattern_review_both_modes(src: &str, expected: &[&str], exact: bool) {
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        assert_eq!(run_env(src, env), expected, "{mode}");
        if let Some(out) = run_asan_case_full_env(src, None, true, true, exact, env) {
            assert_eq!(out, expected, "{mode} (ASan)");
        }
    }
}

const PR615_EXPR: &str = r#"type Num = { "k": "num", "n": Int32 }
type Add = { "k": "add", "l": Expr, "r": Expr }
type Expr = Num | Add
val mk = (i: Int32): Expr => if i > 0 then { "k": "add", "l": { "k": "num", "n": i }, "r": { "k": "num", "n": 1 } } else { "k": "num", "n": 7 }
"#;

/// #507 re-review: a write into a nested field of an anon-layout specialisation's result was lost. The
/// packed child converted into the caller's open slot (`{ "x": <open> }`, `<open>[]`) was boxed by
/// pointer as a `TAG_RECORD`, which every read unboxes into a fresh copy, so `w["x"]["b"] = 9` wrote
/// to the copy. The child is now materialised into a real map. Wider and exact-layout arguments.
const ANON_SPEC_NESTED_WRITE_507: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
val wrapO = (o: { "b": Int32 }) => { "x": o }
val wrapA = (o: { "b": Int32 }) => [o]
val w = wrapO({ "b": 1, "a": "s" })
w["x"]["b"] = 9
print(toString(w["x"]["b"]))
val w2 = wrapO({ "b": 1 })
w2["x"]["b"] = 8
print(toString(w2["x"]["b"]))
val a = wrapA({ "b": 1, "a": "s" })
a[0]["b"] = 7
print(toString(a[0]["b"]))
val a2 = wrapA({ "b": 1 })
a2[0]["b"] = 6
print(toString(a2[0]["b"]))
print(toString(w))
print(toString(a))
"#;

// #707 / #708: the shapes #703's review found `rc_insert` leaving untaken (a match over a union and a nullable record,
// a self-tail-recursive walk over a sum, a string accumulator threaded through a tail call, a module-level array
// literal of a string). With the lowerer's RC deleted (stage 9 item 8) the pass's RC is all there is: the program must
// build (an untaken class is an internal compiler error), print the same, keep live allocations flat with the
// iteration count and run clean under ASan with leak detection and the exact verifier.
fn untaken_shapes_prog(n: u32) -> String {
    format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ length }} from "std/array"
type P = {{ "name": String, "tags": String[] }}
type E = {{ "error": String }}
type Node = {{ "l": Sum, "r": Sum, "v": Int32 }}
type Leaf = {{ "leaf": Int32 }}
type Sum = Node | Leaf
val tags = (x: P | E | Null): String[] => match x
  is Null => []
  is E => [x["error"], "${{x["error"]}}!"]
  is P => x["tags"]
  else => []
val build = (d: Int32): Sum => if d == 0 then {{ "leaf": 1 }} else {{ "l": build(d - 1), "r": build(d - 1), "v": d }}
val walk = (a: Sum, acc: Int32): Int32 => match a
  is Leaf => acc + a["leaf"]
  else => walk(a["r"], walk(a["l"], acc))
val join = (xs: String[], i: Int32, acc: String): String => if i >= length(xs) then acc else join(xs, i + 1, "${{acc}}${{xs[i]}}")
val g = "global-${{length([1, 2])}}"
val gs = [g, g, "${{g}}x"]
var t = 0
range(0, {n}).for(i =>
  val p: P = {{ "name": "n${{i}}", "tags": ["a", "b${{i}}"] }}
  val q: P | E = if i % 2 == 0 then p else {{ "error": "e${{i}}" }}
  t = t + length(tags(p)) + length(tags({{ "error": "e${{i}}" }})) + length(tags(null)) + length(tags(q))
  t = t + walk(build(2), 0) + length(join(tags(p), 0, "")) + length(join(gs, 0, "${{i}}"))
)
print(t)
print(gs)
"#)
}
/// #692: a record literal assigned to a sum-typed `var` (or returned from an un-annotated `reduce`
/// callback) was materialized to nested maps and re-projected every step, O(depth) per step. A
/// 50000-deep chain built both ways must finish promptly, sum correctly and not leak.
fn sum_chain_program(n: u32, tail: &str) -> String {
    let head = r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, reduce, while } from "std/iter"
type Nil = { "k": "nil" }
type Cons = { "k": "cons", "v": Int64, "rest": L }
type L = Nil | Cons
val sumList = (l: L): Int64 =>
  var cur: L = l
  var total: Int64 = 0
  while(() =>
    match cur
      is Cons =>
        total = total + cur["v"]
        cur = cur["rest"]
        true
      is Nil => false
  )
  return total
val viaVar = (n: Int32): Int64 =>
  var acc: L = { "k": "nil" }
  range(0, n).for(i => acc = { "k": "cons", "v": i, "rest": acc })
  return sumList(acc)
val viaReduce = (n: Int32): Int64 =>
  val nil: L = { "k": "nil" }
  return sumList(range(0, n).reduce(nil, (a: L, i: Int32) => { "k": "cons", "v": i, "rest": a }))
"##;
    format!("{head}{}\n", tail.replace('N', &n.to_string()))
}

const PAPP_FIXTURE_PROG: &str = r#"import { print } from "std/io"
import { expect, toBe, withFixture } from "std/test"
type Conn = { "conn": Int32 }
val setup = (): Conn => { "conn": 7 }
val teardown = (c: Conn): Null => null
val withConn = withFixture(setup, teardown,)
"#;

const PAPP_SUM_DECLS: &str = r#"import { print } from "std/io"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Ex = Num | Neg
type Leaf = { "n": Int32 }
val g: Ex = { "k": "neg", "x": { "k": "num", "v": 1 } }
val keep = (tag: Int32, e: Ex): Ex => e
val global = (tag: Int32, n: Int32): Ex => g
val find = (tag: Int32, n: Int32): Ex | Null => if n == 0 then null else { "k": "num", "v": n }
val leaf = (tag: Int32, n: Int32): Leaf | Null => if n == 0 then null else { "n": n }
val kept = keep(1,)
val fromGlobal = global(1,)
val finder = find(1,)
val leafer = leaf(1,)
val tagOf = (e: Ex | Null): String => match e
  is Null => "null"
  is Num => "num"
  is Neg => "neg"
"#;

fn map_wide_record_program(slot: &str, body: &str) -> String {
    format!(
        r#"import {{ print }} from "std/io"
type Narrow = {{ "type": String }}
val main = (s: String) =>
  val jx: AnyVal = 0
  val wide = {{ "type": s, "extra": 99, "blob": jx }}
  var m: {{ String: {slot} }} = {{}}
  m["key"] = wide
  wide["type"] = "changed"
{body}
main("orig")
"#
    )
}

const SUM_PUSH_DECLS: &str = r#"import { print } from "std/io"
import { map, filter } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Add = { "k": "add", "l": Ex | Null, "r": Ex | Null }
type Ex = Num | Add
val ev = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Add => ev(e["l"]) + ev(e["r"])
  else => 0
val num = (v: Int32): Ex => { "k": "num", "v": v }
val add = (l: Ex | Null, r: Ex | Null): Ex => { "k": "add", "l": l, "r": r }
"#;

const SUM_PUSH_REBUILD_PROG: &str = r#"import { push } from "std/array"
val rebuild = (xs: Ex[]): Ex[] =>
  var out: Ex[] = []
  push(out, add(xs[0], null))
  push(out, num(7))
  return out
val anyv = (e: Ex): AnyVal[] =>
  var out: AnyVal[] = []
  push(out, e)
  push(out, add(e, null))
  return out
val xs: Ex[] = [num(1), add(num(2), null)]
print(rebuild(xs).map(y => ev(y)))
print(anyv(num(5)))
"#;

// #724 item 2 (#516 follow-up): closures created in an anon-layout specialisation that escape it
// keep their declared signatures. Returned through a `val` alias, inside an array or record
// literal, from an `if`, or passed to a function compiled at its declared signature, they took
// or returned the packed layout where the consumer reads the open one (segfaults).
const ANON_ESCAPING_CLOSURES_DECLS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, range, for } from "std/iter"
val app = (o: { "b": Int32 }, f: ({ "b": Int32 }) => { "b": Int32 }) => f(o)
val run = (o: { "b": Int32 }) => app(o, x => x)
val runAlias = (o: { "b": Int32 }) =>
  val f = (x: { "b": Int32 }) => x
  return app(o, f)
val mkVal = (o: { "b": Int32 }) =>
  val g = () => [o]
  return g
val mkArr = (o: { "b": Int32 }) => [() => [o]]
val mkP = (o: { "b": Int32 }) => (x: { "b": Int32 }) => [o, x]
val mkObj = (o: { "b": Int32 }) => { "f": () => [o], "n": 1 }
val local = (o: { "b": Int32 }) =>
  val g = () => o
  return g()["b"]
val viaMap = (o: { "b": Int32 }) => [o].map(x => x["b"])
val mkIf = (o: { "b": Int32 }, c: Boolean) =>
  val g = () => [o]
  val h = () => [o, o]
  return if c then g else h
val w = { "b": 11, "a": "s" }
val w3 = { "c": 2.5, "b": 13, "a": "t" }
val n = { "b": 15 }
"#;

// #710: a recursive record's own array field (`Array(Named("Tree"))`, a tagged 0xFF array for a
// literal or `fromJson`, a pointer-backed 0xFD one for a combinator result) crossing into a packed
// `Tree[]` slot is converted at the boundary: a call argument (including a self-recursive and a
// mutually recursive call, whose callee type still names the alias), a return and an annotated
// `val`. The callee read the tagged slots as packed rows (segfault).
const RECURSIVE_ARRAY_BOUNDARY_DECLS: &str = r#"import { print } from "std/io"
import { map, filter, range, for, reduce } from "std/iter"
import { length } from "std/array"
type Tree = { "v": Int32, "kids": Tree[] }
val leaf = (v: Int32): Tree => { "v": v, "kids": [] }
val fi = (ks: Tree[]): Int32 => ks[0]["v"]
val sumAll = (ks: Tree[]): Int32 => ks.reduce(0, (a, k) => a + k["v"] + sumAll(k["kids"]))
val kidsOf = (t: Tree): Tree[] => t["kids"]
val countT = (t: Tree): Int32 => 1 + countF(t["kids"])
val countF = (ks: Tree[]): Int32 => ks.reduce(0, (a, k) => a + countT(k))
type Pair = { "name": String, "items": Pair[], "w": Float64 }
val firstName = (ps: Pair[]): String => if length(ps) > 0 then ps[0]["name"] else "-"
"#;

// #714: `push` onto a recursive record's own array field mutates the stored (boxed) array through
// the dynamic path instead of writing a struct pointer into its tagged slots; and an element read
// off a `(N | Null)[]` field and narrowed to the bare `Named` alias is read at the record's layout,
// not as a map (`filter` returned the wrong element and `for` aborted with "null reference produced").
const RECURSIVE_ARRAY_PUSH_NULLABLE_DECLS: &str = r#"import { print } from "std/io"
import { map, filter, range, for, reduce } from "std/iter"
import { push, length } from "std/array"
type N = { "s": String, "ks": (N | Null)[] }
type Tree = { "v": Int32, "kids": Tree[] }
val ln = (s: String): N => { "s": s, "ks": [] }
val leaf = (v: Int32): Tree => { "v": v, "kids": [] }
val name = (x: N | Null): String => if x is Null then "N" else x["s"]
val addKid = (t: Tree, v: Int32): Null => push(t["kids"], leaf(v))
"#;

// #713 items 2-3: an element read off `t["children"]` where `t: Tree | Error` (the array behind a
// nullable union) and returned as `Tree | Null` is projected into the raw nullable record, like the
// same read off a plain `Tree[]`: the box was returned as the struct (wrong values).
const UNION_ARRAY_NR_DECLS: &str = r#"import { print } from "std/io"
import { range, for } from "std/iter"
type Tree = { "value": Int32, "children": Tree[] }
val first = (t: Tree | Error): Tree | Null => t["children"][0]
val second = (t: Tree | Error): Tree | Null => t["children"][1]
val pick = (a: Tree | Null, b: Tree | Null): Tree | Null => if a is Null then b else a
val apply = (g: (Tree | Null, Tree | Null) => Tree | Null, x: Tree | Null, y: Tree | Null): Tree | Null => g(x, y)
val bad: Tree | Error = { "type": "error", "message": "m" }
"#;

// #710 follow-up: a recursive record's tagged `Tree[]` field (a literal or `fromJson` buffer) crossing
// into a packed `Tree[]` param / annotated alias / return is converted IN PLACE, so the field and the
// packed value keep one buffer: a `push`, `set`, index write or field write through the param or
// alias is visible through the field and every other alias (mutation through a parameter is visible
// to all aliases). The conversion used to build a fresh packed copy, which dropped the write.
const RECURSIVE_ARRAY_ALIAS_DECLS: &str = r#"import { print } from "std/io"
import { map, range, for, reduce } from "std/iter"
import { push, length, set } from "std/array"
type Tree = { "v": Int32, "kids": Tree[] }
val leaf = (v: Int32): Tree => { "v": v, "kids": [] }
val addP = (ks: Tree[]): Null => push(ks, leaf(9))
val setP = (ks: Tree[]): Null => set(ks, 0, leaf(77))
val writeP = (ks: Tree[]): Null =>
  ks[0]["v"] = 55
  null
val retK = (t: Tree): Tree[] => t["kids"]
val sumT = (ks: Tree[]): Int32 => ks.reduce(0, (a, k) => a + k["v"] + sumT(k["kids"]))
"#;

const RECURSIVE_ARRAY_ALIAS_LITERAL_BODY: &str = r#"  val t: Tree = { "v": 1, "kids": [leaf(2), leaf(3)] }
  addP(t["kids"])
  print(length(t["kids"]))
  val ks: Tree[] = t["kids"]
  push(ks, leaf(10))
  print(length(t["kids"]))
  print(length(ks))
  val r = retK(t)
  push(r, leaf(11))
  print(length(t["kids"]))
  print(length(r))
  setP(t["kids"])
  print(t["kids"][0]["v"])
  ks[1] = leaf(42)
  print(t["kids"][1]["v"])
  print(r[1]["v"])
  writeP(t["kids"])
  print(ks[0]["v"])
  print(sumT(t["kids"]))
  val m: Tree = { "v": 0, "kids": range(0, 2).map(j => leaf(j)) }
  addP(m["kids"])
  print(length(m["kids"]))
  val c: Tree = { "v": 0, "kids": [{ "v": 5, "kids": [leaf(6)] }] }
  addP(c["kids"][0]["kids"])
  print(length(c["kids"][0]["kids"]))
  print(sumT(c["kids"]))
"#;

const RECURSIVE_ARRAY_ALIAS_JSON_BODY: &str = r#"  val j = Tree.fromJson({ "v": 1, "kids": [{ "v": 2, "kids": [] }] })
  if j is Tree then
    addP(j["kids"])
    print(length(j["kids"]))
    setP(j["kids"])
    print(j["kids"][0]["v"])
    val jk: Tree[] = j["kids"]
    jk[1] = leaf(43)
    print(j["kids"][1]["v"])
    print(sumT(j["kids"]))
"#;

// ── #736 / #737 ──────────────────────────────────────────────────────────────────────────────

/// Checks `prog(2)` prints `expected` plainly, under the exact ownership verifier and under ASan +
/// LeakSanitizer, then that the live-allocation count is flat from 10 to 300 iterations.
fn assert_looped_program_sound(prog: &dyn Fn(u32) -> String, expected: &[&str], tag: &str) {
    let src = prog(2);
    assert_eq!(run(&src), expected, "{tag}: plain run");
    assert_eq!(run_rc_exact(&src), expected, "{tag}: LIN_VERIFY_RC=exact");
    if let Some(out) = run_asan_case_full(&src, None, true, true, false) {
        assert_eq!(out, expected, "{tag}: ASan");
    }
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime_env(&prog(10), &format!("{tag}_a"), &[]),
        live_allocs_with_leak_runtime_env(&prog(300), &format!("{tag}_b"), &[]),
    ) else {
        return;
    };
    assert_eq!(a, b, "{tag}: live allocations grew with the iteration count ({a} -> {b})");
}

const P_OR_ERROR_DECLS: &str = r#"import { print } from "std/io"
import { for, range } from "std/iter"
type P = { "x": Int32, "name": String }
val parseP = (s: String): P | Error =>
  return if s == "bad" then
    { "type": "error", "message": "bad ${s}" }
  else
    { "x": 1, "name": s }
val step2 = (p: P | Error): String | Error =>
  return match p
    is Error => p
    else => p["name"]
"#;

const NARROWED_TREE_DECLS: &str = r#"import { print } from "std/io"
import { for, range, map, reduce } from "std/iter"
import { length, push } from "std/array"
type Tree = { "v": Int32, "kids": Tree[] }
type P = { "s": String, "n": Int32 }
val lenP = (ks: Tree[]): Int32 => length(ks)
val sumT = (ks: Tree[]): Int32 => ks.reduce(0, (a, k) => a + k["v"] + sumT(k["kids"]))
val leaf = (v: Int32): Tree => { "v": v, "kids": [] }
"#;

const THREAD_GLOBAL_DECLS: &str = r#"import { print } from "std/io"
import { async, await, frozen, worker, request, close, parallel } from "std/async"
import { length } from "std/array"
import { reduce, range, map } from "std/iter"
type Tree = { "v": Int32, "kids": Tree[] }
val leaf = (v: Int32): Tree => { "v": v, "kids": [] }
val mk = (d: Int32): Tree => if d == 0 then leaf(1) else { "v": d, "kids": range(0, 3).map(i => mk(d - 1)) }
val sumT = (ks: Tree[]): Int32 => ks.reduce(0, (a, k) => a + k["v"] + sumT(k["kids"]))
"#;

const DROP_RECORD_ARRAYS: &str = r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { push, slice, length } from "std/array"
type Tok = { "kind": String, "text": String }
type Pt = { "x": Int32, "y": Int32 }
type Line = { "name": String, "from": Pt, "to": Pt }
val mkTok = (i: Int32): Tok => { "kind": "k${i}", "text": "t${i}" }
val mkLine = (i: Int32): Line => { "name": "n${i}", "from": { "x": i, "y": 0 }, "to": { "x": 0, "y": i } }
var kept = 0
range(0, COUNT).for(r =>
  val toks: Tok[] = []
  val pts: Pt[] = []
  val lines: Line[] = []
  range(0, 20).for(i =>
    push(toks, mkTok(i))
    push(pts, { "x": i, "y": r })
    return push(lines, mkLine(i))
  )
  val shared = mkTok(r)
  val again: Tok[] = []
  push(again, shared)
  push(again, shared)
  val part = toks.slice(2, 9)
  kept = kept + length(part) + length(again) + length(pts) + length(lines)
)
print(kept)
"#;

const IMPORTED_REPEATED_READ_LIB: &str = r#"import { length } from "std/array"
export type Item = { "n": Int32, "s": String }
export val pick = (m: { String: Item }, k: String): Int32 =>
  val a = m[k]
  val b = m[k]
  return match a
    is Null => 0
    else =>
      match b
        is Null => 0
        else => a["n"] + b["n"] + length(a["s"])
export val sumKeys = (m: { String: Int32 }, n: Int32): Int32 =>
  val x = m["a"]
  val y = m["b"]
  val x2 = m["a"]
  val y2 = m["b"]
  return (x ?? 0) + (y ?? 0) + (x2 ?? 0) + (y2 ?? 0) + n
"#;

const IMPORTED_REPEATED_READ_MAIN: &str = r#"import { print } from "std/io"
import { pick, sumKeys, Item } from "./{LIB}"
val m: { String: Item } = { "one": { "n": 5, "s": "abc" } }
val c: { String: Int32 } = { "a": 1, "b": 2 }
print(pick(m, "one"))
print(pick(m, "none"))
print(sumKeys(c, 10))
"#;

/// Programs the exact ownership verifier used to reject although the generated code is correct (verifier model gaps,
/// #742 #743 #764 #765 #766 #626). Each runs normally and under `LIN_VERIFY_RC=exact`.
fn exact_precision_case(src: &str, expected: &[&str]) {
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
}

/// A parameter typed with an alias (`type Toks = Int32[]`) of a function declared later was passed through the
/// forward signature's unresolved `Named` alias, which lowering took for a union and boxed: the callee read a
/// tagged box as its array and crashed on a null data pointer (#919). Every kind of alias target must reach the
/// callee exactly as the callee's own declaration spells it.
fn alias_mutual_recursion_cases() -> Vec<(&'static str, String, &'static str)> {
    let param = |decl: &str, ty: &str, init: &str, read: &str| {
        format!(
            r##"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ length }} from "std/array"
{decl}

val f = (t: {ty}, n: Int32): Int32 =>
  return if n > 3 then
    {read}
  else
    g(t, n + 1) + 1

val g = (t: {ty}, n: Int32): Int32 =>
  return f(t, n)

val init: {ty} = {init}
print(toString(g(init, 0)))
"##
        )
    };
    let ret = |decl: &str, ty: &str, init: &str, read: &str| {
        format!(
            r##"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ length }} from "std/array"
{decl}

val f = (n: Int32): {ty} =>
  return if n > 3 then
    {init}
  else
    g(n + 1)

val g = (n: Int32): {ty} =>
  return f(n)

val r = g(0)
print(toString({read}))
"##
        )
    };
    vec![
        ("array param", param("type Toks = Int32[]", "Toks", "[4, 5, 6]", "length(t) + t[1]"), "12"),
        ("map param", param("type M = { String: Int32 }", "M", "{ \"a\": 5 }", "(if t[\"a\"] == null then 0 else t[\"a\"])"), "9"),
        ("scalar param", param("type Id = UInt32", "Id", "7", "0"), "4"),
        ("nullable param", param("type R = { \"x\": Int32 }\ntype NR = R | Null", "NR", "{ \"x\": 9 }", "(if t != null then t[\"x\"] else 0)"), "13"),
        ("tuple param", param("type P = [Int32, String]", "P", "[4, \"a\"]", "t[0]"), "8"),
        ("record param", param("type R = { \"x\": Int32, \"y\": Int32 }", "R", "{ \"x\": 9, \"y\": 1 }", "t[\"x\"]"), "13"),
        ("array return", ret("type Toks = Int32[]", "Toks", "[4, 5, 6]", "length(r) * 10 + r[1]"), "35"),
        ("map return", ret("type M = { String: Int32 }", "M", "{ \"a\": 5 }", "(if r[\"a\"] == null then 0 else r[\"a\"])"), "5"),
        ("scalar return", ret("type Id = UInt32", "Id", "7", "r"), "7"),
        ("nullable return", ret("type R = { \"x\": Int32 }\ntype NR = R | Null", "NR", "{ \"x\": 9 }", "(if r != null then r[\"x\"] else 0)"), "9"),
        ("tuple return", ret("type P = [Int32, String]", "P", "[4, \"a\"]", "r[0]"), "4"),
        ("record return", ret("type R = { \"x\": Int32, \"y\": Int32 }", "R", "{ \"x\": 9, \"y\": 1 }", "r[\"x\"]"), "9"),
    ]
}

fn range_step_zero_src(body: &str) -> String {
    format!(
        r#"import {{ print }} from "std/io"
import {{ for, map, reduce, range }} from "std/iter"
import {{ length }} from "std/array"

val zero = (): Int32 => length(["x"]) - 1
{body}
"#
    )
}
#[path = "integration_topics/sum_bindings.rs"]
mod sum_bindings;
#[path = "integration_topics/thread_var_closures.rs"]
mod thread_var_closures;
#[path = "integration_topics/sum_child_reads.rs"]
mod sum_child_reads;
#[path = "integration_topics/int_tagged_literals.rs"]
mod int_tagged_literals;
#[path = "integration_topics/union_shares.rs"]
mod union_shares;
#[path = "integration_topics/sum_child_lists.rs"]
mod sum_child_lists;
#[path = "integration_topics/union_field_stores.rs"]
mod union_field_stores;
#[path = "integration_topics/narrowed_stores.rs"]
mod narrowed_stores;
#[path = "integration_topics/narrowed_variant_args.rs"]
mod narrowed_variant_args;
#[path = "integration_topics/match_held_raw.rs"]
mod match_held_raw;
#[path = "integration_topics/spread_sum_append.rs"]
mod spread_sum_append;
#[path = "integration_topics/sum_pattern_reads.rs"]
mod sum_pattern_reads;
#[path = "integration_topics/nullable_record_dynamic_read.rs"]
mod nullable_record_dynamic_read;
#[path = "integration_topics/default_values.rs"]
mod default_values;
