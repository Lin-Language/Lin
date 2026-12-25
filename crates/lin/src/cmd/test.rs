use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::{describe_signal, killing_signal, walk};

#[derive(clap::ValueEnum, Clone, Default, PartialEq)]
pub enum CoverageFormat {
    #[default]
    Console,
    LlvmCov,
}

/// Output reporter for `lin test`. `human` is the default eprintln summary; `json` emits
/// machine-readable NDJSON on stdout (one record per test + one per file), consumed by the
/// VSCode Test Explorer integration. Kept separate from the coverage `--format` flag (which is
/// gated on `--coverage`) to avoid a name clash.
#[derive(clap::ValueEnum, Clone, Default, PartialEq)]
pub enum Reporter {
    #[default]
    Human,
    Json,
}

/// The `##LINTEST## ` prefix the test runner (std/test) prepends to each NDJSON record it
/// prints. It lets the CLI separate runner records from arbitrary `print` output the user's own
/// code may emit on the same stdout stream.
const MARKER: &str = "##LINTEST## ";

/// A canonical CLI-emitted NDJSON record. `file` records describe a whole test file (including
/// ones that never produced per-test output, e.g. compile errors / timeouts); `test` records
/// carry one per-test result with its originating file attached. Re-serialized via serde so the
/// output is always valid/canonical JSON regardless of what the binary printed.
/// The NDJSON schema version emitted as the first `meta` record. Bump when the record shapes
/// change incompatibly so consumers (the VSCode extension) can detect a mismatch. The extension
/// defines its own `SUPPORTED_SCHEMA` and warns when it sees a newer one.
const NDJSON_SCHEMA: u32 = 2;

#[derive(Serialize)]
#[serde(tag = "event")]
enum JsonRecord {
    #[serde(rename = "meta")]
    Meta { schema: u32 },
    #[serde(rename = "test")]
    Test {
        file: String,
        name: String,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        // Structured expected/actual for equality-style failures (passed through untouched as
        // arbitrary JSON). Absent for passes, matchers without a meaningful pair, and tests with
        // multiple failing assertions.
        #[serde(skip_serializing_if = "Option::is_none")]
        expected: Option<serde_json::Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        actual: Option<serde_json::Value>,
        #[serde(rename = "durationMs", skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    #[serde(rename = "file")]
    File {
        file: String,
        status: String,
        #[serde(rename = "durationMs")]
        duration_ms: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    // Free-form stdout the test binary produced that ISN'T a `##LINTEST##` runner record —
    // i.e. the user's own `print(...)` output. Accumulated per file into one blob (newline-joined)
    // so the VSCode extension can surface it in the Test Results output tab. Schema v2.
    #[serde(rename = "output")]
    Output { file: String, text: String },
}

fn emit_record(rec: &JsonRecord) {
    // NDJSON goes to STDOUT so the extension can capture it; human mode uses stderr.
    if let Ok(line) = serde_json::to_string(rec) {
        println!("{}", line);
    }
}

#[derive(clap::Args)]
pub struct TestArgs {
    /// Files, directories, or glob patterns. Defaults to "."
    pub paths: Vec<String>,
    /// Only run tests whose path contains this substring
    #[arg(long)]
    pub filter: Option<String>,
    /// Number of parallel test runners (default: number of CPUs)
    #[arg(long)]
    pub parallel: Option<usize>,
    /// Kill test binary after this many seconds
    #[arg(long, default_value_t = 30)]
    pub timeout: u64,
    /// Show stdout/stderr from passing tests
    #[arg(short, long)]
    pub verbose: bool,
    /// Enable source coverage instrumentation
    #[arg(long)]
    pub coverage: bool,
    /// Coverage output format
    #[arg(long, default_value = "console", requires = "coverage")]
    pub format: CoverageFormat,
    /// Output file for coverage data (llvm-cov format only)
    #[arg(long, requires = "coverage")]
    pub output: Option<PathBuf>,
    /// Output reporter: human (default) or json (NDJSON on stdout)
    #[arg(long, value_enum, default_value = "human")]
    pub reporter: Reporter,
    /// Run only the test(s) with this exact name. Repeatable. When set, every other test in
    /// the matched files is skipped (its body is not evaluated and it emits no record).
    #[arg(long)]
    pub filter_test: Vec<String>,
}

struct TestResult {
    path: PathBuf,
    outcome: Outcome,
    elapsed: Duration,
    stdout: String,
    stderr: String,
}

enum Outcome {
    Pass,
    Fail,
    Timeout,
    CompileError,
}

pub fn run(args: &TestArgs) {
    use rayon::prelude::*;
    use std::process;

    let test_files = collect_test_files(&args.paths, args.filter.as_deref());
    if test_files.is_empty() {
        // Still open the NDJSON stream. A consumer handed zero bytes on stdout can't tell
        // "nothing matched" from "the runner died before it could say anything" — the meta
        // record is the difference between an empty run and a broken one.
        if args.reporter == Reporter::Json {
            emit_record(&JsonRecord::Meta {
                schema: NDJSON_SCHEMA,
            });
        }
        eprintln!("No *.test.lin files found.");
        process::exit(0);
    }

    // Configure rayon thread pool.
    let parallelism = args.parallel.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
    });
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(parallelism)
        .build()
        .expect("failed to build thread pool");

    let timeout = Duration::from_secs(args.timeout);
    let verbose = args.verbose;
    let coverage = args.coverage;
    let json = args.reporter == Reporter::Json;
    let filter_test = args.filter_test.clone();

    // Emit the schema-version record as the very FIRST NDJSON line, so a consumer can verify
    // it understands the stream before parsing any per-test/per-file records.
    if json {
        emit_record(&JsonRecord::Meta {
            schema: NDJSON_SCHEMA,
        });
    }

    // Compile phase (parallel). Each file compiles in its own LLVM context (`Context::create()`
    // per `compile()` call) and links its own binary, so the compiles are independent. The one
    // shared mutable resource is the `.lin-cache/` written for shared imports (e.g. std/string):
    // its writes are write-to-temp-then-rename with a per-WRITER unique temp name (lin-compile's
    // `unique_tmp_path`), so concurrent writers don't clobber each other and the final file is
    // always a complete image. This is the bulk of `lin test`'s wall time — each compile is a full
    // LLVM build + `cc` link — so parallelising it is the main win. Rendering of human-mode
    // compile diagnostics still happens inside `compile_test` (to stderr); interleaving across
    // threads is acceptable (each diagnostic block is emitted by a single `eprintln!` sequence and
    // failures are also surfaced per-file in the run phase below).
    let run_dirs = RunBinDirs::create(&test_files);
    let compiled: Vec<Result<PathBuf, String>> = pool.install(|| {
        test_files
            .par_iter()
            .map(|src| compile_test(src, run_dirs.dir_for(src), coverage, json, test_files.len() == 1))
            .collect()
    });

    let stdout_lock = Arc::new(Mutex::new(()));

    // Run phase (parallel).
    let mut results: Vec<TestResult> = pool.install(|| {
        test_files
            .par_iter()
            .zip(compiled.par_iter())
            .map(|(src, bin_res)| {
                let bin = match bin_res {
                    Ok(b) => b,
                    Err(msg) => {
                        let result = TestResult {
                            path: src.clone(),
                            outcome: Outcome::CompileError,
                            elapsed: Duration::ZERO,
                            stdout: String::new(),
                            stderr: msg.clone(),
                        };
                        if json {
                            emit_json_for_result(&result, &stdout_lock);
                        }
                        return result;
                    }
                };

                let profraw = src.with_extension("profraw");
                let t = Instant::now();
                let (outcome, stdout, stderr) = run_binary(
                    bin,
                    if coverage { Some(&profraw) } else { None },
                    timeout,
                    json,
                    &filter_test,
                );
                let elapsed = t.elapsed();

                // Keep the binary when collecting coverage — llvm-cov needs it to map the
                // .profraw counters back to source. run_coverage_report cleans it up after.
                if !coverage {
                    let _ = std::fs::remove_file(bin);
                }

                let result = TestResult {
                    path: src.clone(),
                    outcome,
                    elapsed,
                    stdout,
                    stderr,
                };
                if json {
                    emit_json_for_result(&result, &stdout_lock);
                } else {
                    print_result(&result, verbose, &stdout_lock);
                }
                result
            })
            .collect()
    });

    results.sort_by(|a, b| a.path.cmp(&b.path));

    let passed = results
        .iter()
        .filter(|r| matches!(r.outcome, Outcome::Pass))
        .count();
    let failed = results.len() - passed;

    // Human mode prints a trailing summary to stderr; json mode keeps stdout to pure NDJSON.
    if !json {
        eprintln!();
        if failed == 0 {
            eprintln!("{} test file(s) passed", passed);
        } else {
            eprintln!("{} passed, {} failed", passed, failed);
        }
    }

    if coverage {
        run_coverage_report(&test_files, &compiled, args);
    }

    drop(run_dirs);

    if failed > 0 {
        process::exit(1);
    }
}

/// The directory under which every `lin test` run keeps its own subdirectory of compiled test binaries.
fn test_bins_dir(src: &Path) -> PathBuf {
    src.parent()
        .unwrap_or(Path::new("."))
        .join(".lin-cache")
        .join("test-bins")
}

const RUN_LOCK_FILE: &str = "lock";

/// Suffix of the directory a run builds and locks before publishing it (`.<name>.staging`).
const STAGING_SUFFIX: &str = ".staging";

/// The per-run binary directories of one `lin test` invocation: one `<pid>-<nonce>` subdirectory
/// per `.lin-cache/test-bins` the test files live under, holding a lock file this run keeps locked
/// for its whole lifetime. Concurrent runs therefore never share a path, and a sweep can tell a
/// finished or killed run (lock free) from a live one (lock held) without looking at pids or ages.
struct RunBinDirs {
    dirs: std::collections::BTreeMap<PathBuf, (PathBuf, std::fs::File)>,
}

impl RunBinDirs {
    fn create(test_files: &[PathBuf]) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut dirs = std::collections::BTreeMap::new();
        for bins in test_files.iter().map(|f| test_bins_dir(f)) {
            if dirs.contains_key(&bins) {
                continue;
            }
            let name = format!("{}-{:x}", std::process::id(), nonce);
            let (run_dir, lock) = publish_run_dir(&bins, &name);
            sweep_finished_runs(&bins);
            dirs.insert(bins, (run_dir, lock));
        }
        RunBinDirs { dirs }
    }

    fn dir_for(&self, src: &Path) -> &Path {
        &self.dirs[&test_bins_dir(src)].0
    }
}

impl Drop for RunBinDirs {
    fn drop(&mut self) {
        for (run_dir, _lock) in self.dirs.values() {
            let _ = std::fs::remove_dir_all(run_dir);
        }
    }
}

/// Create `bins/<name>` holding a lock file this run keeps locked. The directory is built and locked
/// under a dot-prefixed staging name, then renamed into place, so a concurrent run's sweep never
/// finds a published directory whose lock is not yet held. A sweep may still reach the staging
/// directory in the instant between creating the lock file and locking it and delete it; every step
/// then fails or the lock file is gone, and the attempt is repeated.
fn publish_run_dir(bins: &Path, name: &str) -> (PathBuf, std::fs::File) {
    let run_dir = bins.join(name);
    let staging = bins.join(format!(".{name}{STAGING_SUFFIX}"));
    for _ in 0..16 {
        if std::fs::create_dir_all(&staging).is_err() {
            continue;
        }
        let Ok(lock) = std::fs::File::create(staging.join(RUN_LOCK_FILE)) else {
            continue;
        };
        if lock.lock().is_err() || !staging.join(RUN_LOCK_FILE).exists() {
            continue;
        }
        if std::fs::rename(&staging, &run_dir).is_ok() {
            return (run_dir, lock);
        }
    }
    panic!("failed to publish the test run directory {}", run_dir.display());
}

/// Remove what finished or killed runs left under `bins`: run subdirectories whose lock can be
/// taken (their owner is gone, including a run killed before publishing its `.<name>.staging`
/// directory), and the pid-less `<stem>.bin` files an older `lin test` wrote
/// straight into this directory. A directory whose lock is held belongs to a live run and is left
/// alone, in any pid namespace.
fn sweep_finished_runs(bins: &Path) {
    let Ok(entries) = std::fs::read_dir(bins) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        // A dot-prefixed entry is only a run in the middle of publishing (or killed there): swept below
        // like a published run once its lock is free. Anything else dot-prefixed is not ours.
        if name.starts_with('.') && !name.ends_with(STAGING_SUFFIX) {
            continue;
        }
        if path.is_file() {
            if path.extension().is_some_and(|e| e == "bin") {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        let Ok(lock) = std::fs::File::open(path.join(RUN_LOCK_FILE)) else {
            continue;
        };
        if lock.try_lock().is_ok() {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// Compile a single test file. On failure returns a human-readable error message. In human
/// mode the rich Ariadne diagnostics are still rendered to stderr here (preserving the previous
/// behaviour); in json mode rendering is suppressed and the message is instead folded into a
/// `compile_error` NDJSON file record by the caller.
fn compile_test(
    src: &PathBuf,
    bin_dir: &Path,
    coverage: bool,
    json: bool,
    only_file: bool,
) -> Result<PathBuf, String> {
    use lin_compile::{compile, CompileError, CompileOptions};
    use std::fs;

    let stem = src.file_stem().unwrap_or_default().to_string_lossy();
    let bin = bin_dir.join(format!("{}.bin", stem));

    let opts = CompileOptions {
        source_path: src.clone(),
        output_path: bin.clone(),
        emit_ir: false,
        optimize: false,
        coverage,
        debug: false,
        pgo: lin_compile::PgoMode::None,
        reuse: true,
        // Many files already build on every core.
        split_objects: only_file,
    };

    match compile(&opts) {
        Ok(()) => Ok(bin),
        Err(CompileError::TypeCheck(diagnostics)) => {
            let entry_path = src.display().to_string();
            let entry_source = fs::read_to_string(src).unwrap_or_default();
            if !json {
                eprintln!("FAIL (compile) {}", src.display());
                for diag in &diagnostics {
                    let (path, source) = match &diag.file {
                        Some(f) => (f.as_str(), fs::read_to_string(f).unwrap_or_default()),
                        None => (entry_path.as_str(), entry_source.clone()),
                    };
                    diag.render(path, &source);
                }
            }
            let mut msg = format!("type check failed in {}", entry_path);
            for diag in &diagnostics {
                msg.push('\n');
                msg.push_str(&diag.message);
            }
            Err(msg)
        }
        Err(e) => {
            if !json {
                eprintln!("FAIL (compile) {}: {}", src.display(), e);
            }
            Err(format!("{}", e))
        }
    }
}

/// Drain `pipe` into `sink` until EOF. Runs on its own thread so a chatty child can never block
/// on a full pipe buffer while we're waiting for it, and — crucially — so whatever the binary
/// managed to print is still available if we have to kill it. Reading line-at-a-time (rather
/// than `read_to_end`) keeps the shared buffer usefully complete at any instant.
fn drain_pipe<R: std::io::Read + Send + 'static>(
    pipe: Option<R>,
    sink: Arc<Mutex<String>>,
) -> std::thread::JoinHandle<()> {
    use std::io::BufRead;
    std::thread::spawn(move || {
        let Some(pipe) = pipe else { return };
        let mut reader = std::io::BufReader::new(pipe);
        let mut buf: Vec<u8> = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    let chunk = String::from_utf8_lossy(&buf);
                    if let Ok(mut sink) = sink.lock() {
                        sink.push_str(&chunk);
                    }
                }
            }
        }
    })
}

/// How long to wait for a reader thread to finish after the child has exited (or been killed).
/// A reader whose every writer has closed drains the pipe and hits EOF in microseconds, so this
/// is ~4 orders of magnitude of headroom for the legitimate case while staying small enough that
/// the pathological case below costs nothing noticeable per test file.
const READER_GRACE: Duration = Duration::from_millis(300);

/// Wait for a reader thread — but NEVER indefinitely.
///
/// A `drain_pipe` reader only finishes at **EOF**, and EOF needs EVERY write end of the pipe
/// closed, not just the test binary's. `std/process`'s `spawn` leaves stderr INHERITED, so a
/// test that spawns a background process hands that grandchild a copy of the binary's stderr
/// write end (`stdlib/process.test.lin` runs `sh -c "sleep 30"`); if the grandchild outlives the
/// binary, the pipe stays open after the binary has already exited. An unconditional `join()`
/// there blocks for the grandchild's ENTIRE lifetime — 30s in that test, unbounded for a spawned
/// daemon or server fixture — and no deadline can rescue it, because the child is already reaped
/// and the timeout loop is over. (Observed as a `PASS stdlib/process.test.lin (30.03s)` under
/// parallel load, where the fork/exec race that lets the sleeper survive its SIGTERM widens.)
///
/// So: poll `is_finished()` briefly, then give up and detach. That is safe — the buffers are
/// `Arc<Mutex<String>>`, so the caller reads everything drained so far without needing the join,
/// and the orphaned thread exits on its own at EOF (or at process exit).
/// **Do not turn this back into a plain `join()`.**
fn join_with_grace(handle: std::thread::JoinHandle<()>, grace: Duration) {
    let deadline = Instant::now() + grace;
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let _ = handle.join();
}

fn run_binary(
    bin: &PathBuf,
    profraw: Option<&PathBuf>,
    timeout: Duration,
    json: bool,
    filter_test: &[String],
) -> (Outcome, String, String) {
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(bin);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(p) = profraw {
        cmd.env("LLVM_PROFILE_FILE", p);
    }
    // Gate std/test's NDJSON emission on this env var (see stdlib/test.lin `report`).
    if json {
        cmd.env("LIN_TEST_JSON", "1");
    }
    // Always ask std/test to print a `start` marker before each test body. Nothing else is
    // printed until the suite finishes, so these markers are the ONLY way to name the test that
    // was running when a hang forced us to kill the binary. They are filtered back out of human
    // output and are not turned into `test` records in json mode.
    cmd.env("LIN_TEST_TRACE", "1");
    // When the user asked for specific tests, pass the names (newline-separated) so std/test's
    // `test` skips every non-selected body. Test names are single-line string literals, so a
    // newline separator can never collide with a name.
    if !filter_test.is_empty() {
        cmd.env("LIN_TEST_ONLY", filter_test.join("\n"));
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return (
                Outcome::Fail,
                String::new(),
                format!("failed to spawn: {}", e),
            );
        }
    };

    // The `Child` stays owned HERE (rather than being moved into a `wait_with_output` thread) so
    // that a timeout can `kill()` + `wait()` it. Without the wait the killed child would linger
    // as a zombie; without the kill it kept running forever after `lin test` exited.
    let out_buf = Arc::new(Mutex::new(String::new()));
    let err_buf = Arc::new(Mutex::new(String::new()));
    let out_thread = drain_pipe(child.stdout.take(), Arc::clone(&out_buf));
    let err_thread = drain_pipe(child.stderr.take(), Arc::clone(&err_buf));

    // Poll for exit with an exponential backoff: a short first sleep keeps the common case (a
    // test file that finishes in tens of milliseconds) responsive, and the cap keeps a long
    // timeout from busy-spinning.
    let deadline = Instant::now() + timeout;
    let mut backoff = Duration::from_micros(250);
    const MAX_BACKOFF: Duration = Duration::from_millis(20);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                join_with_grace(out_thread, READER_GRACE);
                join_with_grace(err_thread, READER_GRACE);
                return (Outcome::Fail, String::new(), format!("IO error: {}", e));
            }
        }
        let now = Instant::now();
        if now >= deadline {
            break None;
        }
        std::thread::sleep(backoff.min(deadline - now));
        backoff = (backoff * 2).min(MAX_BACKOFF);
    };

    let timed_out = status.is_none();
    if timed_out {
        // Kill, then reap — always before touching the readers, so the binary's own write ends
        // are gone by the time we start waiting on them.
        let _ = child.kill();
        let _ = child.wait();
    }
    // Bounded on BOTH paths: a surviving grandchild can hold the pipe open long after the child
    // itself is gone. See `join_with_grace`.
    join_with_grace(out_thread, READER_GRACE);
    join_with_grace(err_thread, READER_GRACE);

    let take = |b: &Arc<Mutex<String>>| b.lock().map(|g| g.clone()).unwrap_or_default();
    let stdout = take(&out_buf);
    let stderr = take(&err_buf);

    match status {
        Some(status) if status.success() => {
            // A binary that exits 0 without reporting a single test proves nothing (a file
            // that never calls `run`/`report`, or one whose suites are empty). A
            // `--filter-test` selection legitimately matches nothing in most files.
            if filter_test.is_empty() && reported_test_count(&stdout) == 0 {
                let stderr =
                    format!(
                    "{}no tests ran: the file exited successfully without reporting a single test",
                    if stderr.is_empty() { String::new() } else { format!("{}\n", stderr) }
                );
                (Outcome::Fail, stdout, stderr)
            } else {
                (Outcome::Pass, stdout, stderr)
            }
        }
        // A timeout keeps whatever partial output the binary produced — that's what names the
        // test that hung.
        Some(status) => match killing_signal(&status).map(describe_signal).or_else(|| {
            stderr
                .contains("AddressSanitizer:DEADLYSIGNAL")
                .then(|| "fatal signal (caught by AddressSanitizer)".to_string())
        }) {
            Some(what) => {
                let during = match hung_test_name(&stdout) {
                    Some(name) => format!(" during test {:?}", name),
                    None => " before the first test started".to_string(),
                };
                let sep = if stderr.is_empty() { "" } else { "\n" };
                (Outcome::Fail, stdout, format!("{}{}crashed: {}{}", stderr, sep, what, during))
            }
            None => (Outcome::Fail, stdout, stderr),
        },
        None => (Outcome::Timeout, stdout, stderr),
    }
}

/// Total number of tests (passed + failed, skips excluded) reported by the `summary` records
/// `std/test`'s `report` always prints, independent of the reporter mode or any mocked `getEnv`.
fn reported_test_count(stdout: &str) -> u64 {
    stdout
        .lines()
        .filter_map(|line| line.strip_prefix(MARKER))
        .filter_map(|rest| serde_json::from_str::<serde_json::Value>(rest).ok())
        .filter(|val| val.get("event").and_then(|v| v.as_str()) == Some("summary"))
        .map(|val| {
            let n = |k: &str| val.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
            n("passed") + n("failed")
        })
        .sum()
}

/// Scan a captured stdout blob for the LAST `##LINTEST## {"event":"start",…}` record and return
/// the test name it carries. `std/test` runs test bodies eagerly and sequentially as the suite
/// array is built, and prints nothing on completion until `report` runs at the very end — so the
/// last test to have STARTED is precisely the one that was still running when we killed it.
/// Returns `None` when the binary hung before reaching the first test (module top level).
fn hung_test_name(stdout: &str) -> Option<String> {
    stdout.lines().rev().find_map(|line| {
        let rest = line.strip_prefix(MARKER)?;
        let val = serde_json::from_str::<serde_json::Value>(rest).ok()?;
        if val.get("event").and_then(|v| v.as_str()) != Some("start") {
            return None;
        }
        val.get("name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    })
}

/// Re-emit a finished test file's results as canonical NDJSON on stdout (json reporter mode).
/// For each `##LINTEST## `-prefixed line the binary printed, the trailing JSON is parsed, the
/// originating file path is attached, and the record is re-serialized (so output is always
/// valid). A single `file` record always follows, carrying the overall file status + (for
/// compile errors / timeouts) the diagnostic message — this is how the consumer learns about
/// files that never produced per-test records. The shared lock serializes whole-file output so
/// records from parallel runners don't interleave mid-line.
fn emit_json_for_result(result: &TestResult, lock: &Arc<Mutex<()>>) {
    let _guard = lock.lock().unwrap();
    let file = result.path.display().to_string();

    // Collect the user's own stdout (every non-marker line) so it can be forwarded as an
    // `output` record. Runner records (`##LINTEST## ...`) are handled separately below.
    let mut user_output: Vec<&str> = Vec::new();

    for line in result.stdout.lines() {
        let Some(rest) = line.strip_prefix(MARKER) else {
            user_output.push(line);
            continue;
        };
        // Parse the runner's record, then rebuild a canonical one with the file attached.
        let Ok(val) = serde_json::from_str::<serde_json::Value>(rest) else {
            continue;
        };
        // Only per-test results become `test` records. Other runner records (currently just the
        // `start` trace marker, which exists so a timeout can name the hung test) are consumed
        // here and never forwarded. An ABSENT `event` is treated as `test` for compatibility
        // with a runner that predates the tagged records.
        let event = val.get("event").and_then(|v| v.as_str()).unwrap_or("test");
        if event != "test" {
            continue;
        }
        let name = val
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let status = val
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let message = val
            .get("message")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        // Per-test timing comes from std/test's `ms` field (monotonic elapsed millis around the
        // test body). Clamp negatives to 0; absent/non-numeric → no durationMs.
        let duration_ms = val
            .get("ms")
            .and_then(|v| v.as_i64())
            .map(|m| m.max(0) as u64);
        // Structured expected/actual (present only for equality-style single-assertion failures)
        // flow through untouched as arbitrary JSON.
        let expected = val.get("expected").cloned();
        let actual = val.get("actual").cloned();
        emit_record(&JsonRecord::Test {
            file: file.clone(),
            name,
            status,
            message,
            expected,
            actual,
            duration_ms,
        });
    }

    // Forward the user's `print(...)` output (if any) as one `output` record, emitted before the
    // file-summary record. Skip when empty so consumers don't get noise.
    if !user_output.is_empty() {
        emit_record(&JsonRecord::Output {
            file: file.clone(),
            text: user_output.join("\n"),
        });
    }

    let (status, message) = match result.outcome {
        Outcome::Pass => ("pass", None),
        Outcome::Fail => ("fail", non_empty(&result.stderr)),
        Outcome::Timeout => (
            "timeout",
            Some(match hung_test_name(&result.stdout) {
                Some(name) => {
                    format!("test binary exceeded the timeout during test {:?}", name)
                }
                None => {
                    "test binary exceeded the timeout before the first test started".to_string()
                }
            }),
        ),
        Outcome::CompileError => ("compile_error", non_empty(&result.stderr)),
    };
    emit_record(&JsonRecord::File {
        file,
        status: status.to_string(),
        duration_ms: result.elapsed.as_millis() as u64,
        message,
    });
}

fn non_empty(s: &str) -> Option<String> {
    if s.trim().is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn print_result(result: &TestResult, verbose: bool, lock: &Arc<Mutex<()>>) {
    let _guard = lock.lock().unwrap();
    let label = match result.outcome {
        Outcome::Pass => "PASS",
        Outcome::Fail => "FAIL",
        Outcome::Timeout => "TIMEOUT",
        Outcome::CompileError => "FAIL",
    };
    eprintln!(
        "{}  {}  ({:.2}s)",
        label,
        result.path.display(),
        result.elapsed.as_secs_f64()
    );
    // A timeout used to say nothing about WHICH test hung. The `start` trace markers the binary
    // streamed before we killed it name it.
    if matches!(result.outcome, Outcome::Timeout) {
        match hung_test_name(&result.stdout) {
            Some(name) => eprintln!("  timed out during test: {:?}", name),
            None => eprintln!("  timed out before the first test started (module top level?)"),
        }
    }
    let show_output = verbose || !matches!(result.outcome, Outcome::Pass | Outcome::CompileError);
    if show_output {
        // `##LINTEST## ` lines are machine records for the json reporter (and the trace markers
        // above) — never something a human asked to see.
        let user_stdout: Vec<&str> = result
            .stdout
            .lines()
            .filter(|l| !l.starts_with(MARKER))
            .collect();
        if !user_stdout.is_empty() {
            eprintln!("  --- stdout ---");
            for line in user_stdout {
                eprintln!("  {}", line);
            }
        }
        if !result.stderr.is_empty() {
            eprintln!("  --- stderr ---");
            for line in result.stderr.lines() {
                eprintln!("  {}", line);
            }
        }
    }
}

/// Resolve an LLVM tool name, preferring the version-matched binary (`<tool>-22`) but falling
/// back to the unversioned `<tool>` when the versioned one isn't on PATH. This keeps coverage
/// working on hosts whose LLVM 22 tools aren't suffixed (e.g. a `clang`-only install).
fn llvm_tool(tool: &str) -> String {
    use std::process::Command;
    let versioned = format!("{}-22", tool);
    let found = Command::new(&versioned)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if found {
        versioned
    } else {
        tool.to_string()
    }
}

fn run_coverage_report(
    test_files: &[PathBuf],
    compiled: &[Result<PathBuf, String>],
    args: &TestArgs,
) {
    use std::fs;
    use std::process::Command;

    let profdata_tool = llvm_tool("llvm-profdata");
    let cov_tool = llvm_tool("llvm-cov");

    // Collect the profraw files that actually exist.
    let pairs: Vec<(&PathBuf, &PathBuf)> = test_files
        .iter()
        .zip(compiled.iter())
        .filter_map(|(src, bin_res)| bin_res.as_ref().ok().map(|b| (src, b)))
        .filter(|(src, _)| src.with_extension("profraw").exists())
        .collect();

    if pairs.is_empty() {
        eprintln!("No coverage data collected.");
        return;
    }

    // Determine output root.
    let root = test_files
        .first()
        .and_then(|p| p.parent())
        .unwrap_or(std::path::Path::new("."));

    let profdata_path = root.join("coverage.profdata");

    // Merge .profraw → .profdata.
    let mut merge_cmd = Command::new(&profdata_tool);
    merge_cmd
        .arg("merge")
        .arg("-sparse")
        .arg("-o")
        .arg(&profdata_path);
    for (src, _) in &pairs {
        merge_cmd.arg(src.with_extension("profraw"));
    }
    match merge_cmd.status() {
        Err(e) => {
            eprintln!("{} failed: {}", profdata_tool, e);
            return;
        }
        Ok(s) if !s.success() => {
            eprintln!("{} exited non-zero", profdata_tool);
            return;
        }
        Ok(_) => {}
    }

    match args.format {
        CoverageFormat::Console => {
            // Print a text summary for each binary.
            for (_, bin) in &pairs {
                let out = Command::new(&cov_tool)
                    .arg("report")
                    .arg(bin)
                    .arg(format!("-instr-profile={}", profdata_path.display()))
                    .output();
                match out {
                    Ok(o) if o.status.success() => {
                        print!("{}", String::from_utf8_lossy(&o.stdout));
                    }
                    Ok(o) => eprintln!("{}", String::from_utf8_lossy(&o.stderr)),
                    Err(e) => eprintln!("{} failed: {}", cov_tool, e),
                }
            }
        }
        CoverageFormat::LlvmCov => {
            let lcov_path = args
                .output
                .clone()
                .unwrap_or_else(|| root.join("lcov.info"));
            let mut lcov_data = String::new();
            for (_, bin) in &pairs {
                let out = Command::new(&cov_tool)
                    .arg("export")
                    .arg(bin)
                    .arg(format!("-instr-profile={}", profdata_path.display()))
                    .arg("--format=lcov")
                    .output();
                match out {
                    Ok(o) if o.status.success() => {
                        lcov_data.push_str(&String::from_utf8_lossy(&o.stdout));
                    }
                    Ok(o) => eprintln!("{}", String::from_utf8_lossy(&o.stderr)),
                    Err(e) => eprintln!("{} failed: {}", cov_tool, e),
                }
            }
            fs::write(&lcov_path, &lcov_data).unwrap_or_else(|e| {
                eprintln!("Failed to write {}: {}", lcov_path.display(), e);
            });
            eprintln!("Coverage report: {}", lcov_path.display());
        }
    }

    // Cleanup profraw files, profdata, and the instrumented test binaries (the run phase
    // leaves them in place under coverage so llvm-cov can read them here).
    for (src, bin) in &pairs {
        let _ = fs::remove_file(src.with_extension("profraw"));
        let _ = fs::remove_file(bin);
    }
    let _ = fs::remove_file(&profdata_path);
}

/// Collect *.test.lin files from paths (dirs, files, or globs).
pub fn collect_test_files(paths: &[String], filter: Option<&str>) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();

    let inputs: Vec<String> = if paths.is_empty() {
        vec![".".to_string()]
    } else {
        paths.to_vec()
    };

    let mut dirs: Vec<PathBuf> = Vec::new();
    for input in &inputs {
        let has_glob = input.contains('*') || input.contains('?') || input.contains('[');
        if has_glob {
            match glob_test_files(input) {
                Ok(found) => files.extend(found),
                Err(e) => eprintln!("Invalid glob pattern '{}': {}", input, e),
            }
        } else {
            let path = PathBuf::from(input);
            if path.is_dir() {
                dirs.push(path);
            } else if is_test_lin(&path) {
                files.push(path);
            }
        }
    }
    files.extend(test_files_under(&dirs));

    files.sort();
    files.dedup();

    if let Some(f) = filter {
        files.retain(|p| p.display().to_string().contains(f));
    }

    files
}

fn test_files_under(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let unreadable = |dir: &std::path::Path, e| eprintln!("Cannot read {}: {}", dir.display(), e);
    let mut files = walk::files_under(dirs, |_| true, unreadable);
    files.retain(|p| is_test_lin(p));
    files
}

/// The test files matching `pattern`. `glob` follows links without end under `**`, so such a pattern
/// is matched against the files of a walk.
fn glob_test_files(pattern: &str) -> Result<Vec<PathBuf>, glob::PatternError> {
    if !pattern.contains("**") {
        return Ok(glob::glob(pattern)?.flatten().filter(|p| is_test_lin(p)).collect());
    }
    let matcher = glob::Pattern::new(pattern.strip_prefix("./").unwrap_or(pattern))?;
    let options = glob::MatchOptions { require_literal_separator: true, ..Default::default() };
    let mut root: PathBuf = std::path::Path::new(pattern)
        .components()
        .take_while(|c| !c.as_os_str().to_string_lossy().contains(['*', '?', '[']))
        .collect();
    if root.as_os_str().is_empty() {
        root.push(".");
    }
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    Ok(test_files_under(&[root])
        .into_iter()
        .map(walk::without_dot)
        .filter(|p| matcher.matches_path_with(p, options))
        .collect())
}

fn is_test_lin(p: &std::path::Path) -> bool {
    p.extension().and_then(|e| e.to_str()) == Some("lin")
        && p.file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.ends_with(".test"))
            .unwrap_or(false)
}

#[cfg(test)]
mod sweep_tests {
    use super::*;

    fn run_dir_with_lock(parent: &Path, name: &str) -> (PathBuf, std::fs::File) {
        let dir = parent.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = std::fs::File::create(dir.join(RUN_LOCK_FILE)).unwrap();
        (dir, lock)
    }

    #[test]
    fn sweep_removes_finished_runs_and_abandoned_staging_but_not_locked_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let bins = tmp.path();

        // A published run whose owner is gone (lock free) is swept.
        let (published, _unlocked) = run_dir_with_lock(bins, "100-aa");
        // A staging directory a killed run left behind (lock free) is swept too.
        let (abandoned, _unlocked2) = run_dir_with_lock(bins, ".101-bb.staging");
        // A staging directory a live run is about to publish (lock held) is left alone.
        let (live_staging, live_lock) = run_dir_with_lock(bins, ".x.staging");
        live_lock.lock().unwrap();
        // A published directory of a live run is left alone.
        let (live, live_lock2) = run_dir_with_lock(bins, "102-cc");
        live_lock2.lock().unwrap();
        // A staging directory with no lock file yet (just created) and an unrelated dot directory stay.
        let no_lock_yet = bins.join(".103-dd.staging");
        std::fs::create_dir_all(&no_lock_yet).unwrap();
        let other_dot = bins.join(".keep");
        std::fs::create_dir_all(&other_dot).unwrap();

        sweep_finished_runs(bins);

        assert!(!published.exists(), "a finished run is swept");
        assert!(!abandoned.exists(), "an abandoned staging directory is swept");
        assert!(live_staging.exists(), "a locked staging directory is left");
        assert!(live.exists(), "a locked run directory is left");
        assert!(no_lock_yet.exists(), "a staging directory without a lock file is left");
        assert!(other_dot.exists(), "an unrelated dot directory is left");
    }

    #[test]
    fn a_published_run_dir_is_locked_and_not_swept() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, lock) = publish_run_dir(tmp.path(), "7-abc");
        assert!(dir.join(RUN_LOCK_FILE).exists());
        assert!(!tmp.path().join(".7-abc.staging").exists());
        sweep_finished_runs(tmp.path());
        assert!(dir.exists(), "the run holding its lock is not swept");
        drop(lock);
        sweep_finished_runs(tmp.path());
        assert!(!dir.exists(), "once the lock is released the run is swept");
    }
}
