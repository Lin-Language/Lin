// Differential boundary fuzzer (simplification programme, stage 0).
//
// The recurring bug class in this compiler is a value changing physical representation at a
// "boundary" (call, closure, container store/read, merge, tail call, ...) and one side getting the
// conversion or the ownership wrong. This test builds small programs that take a value of some
// type (scalar-with-null, record, nullable record, recursive sum, arrays, maps, ...) and push it
// through a random chain of boundary crossings that are all semantically the identity, then print it.
//
// Oracles (all derived from "a crossing is the identity"):
//   1. metamorphic      output(chain) == output(same program with the chain removed)
//   3. optimisation     LIN_NO_OPT=1 build prints the same as the default build
//   4. memory / RC      the chain build runs under `LIN_VERIFY_RC=strict`; run the whole suite with
//                       `LIN_SANITIZE=address` (the environment is inherited) for ASan
//   5. leak count       linked against the counting runtime (scripts/build-leakcount-runtime.sh,
//                       `LIN_RUNTIME_LIB=...`), the chain and chain-free programs must leave the same
//                       number of live allocations at exit
//   6. reference semantics  record chains write through the result and read through the original;
//                       the chain-free program defines the expected (aliased) answer
// Oracle 2 (typed vs `AnyVal`) is not implemented: the `AnyVal -> typed` direction needs `fromJson`
// per type, which would make the chains type-specific.
//
// Oracle 7 (opt-in, `LIN_FUZZ_RC_INSERT=1`): the build under `LIN_RC_INSERT=1` prints the same and
// leaks the same as the default build. Extra crossings (opt-in, `LIN_FUZZ_EXTRA=1`) add module-level
// `var`, `match`, `T | Null` widening, destructured pairs, `sort`/`flatMap`, generic wrappers, ...
//
// Smoke run (CI): a fixed seed range, `cargo test -p lin --test boundary_fuzz`.
// Long run:       `LIN_FUZZ_COUNT=300 LIN_FUZZ_START=1000 cargo test -p lin --test boundary_fuzz \
//                   boundary_fuzz_long -- --ignored --nocapture`
//                 (`scripts/fuzz-boundaries.sh` wraps this and builds the leak-count runtime).
// A failing program is written to target/fuzz-failures/ together with the failing oracle.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

static FILE_COUNTER: AtomicU32 = AtomicU32::new(0);

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf()
}

// ---------------------------------------------------------------------------------------------
// Tiny deterministic RNG (xorshift64*), so a seed always generates the same program.
// ---------------------------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03 | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

// ---------------------------------------------------------------------------------------------
// Value kinds and crossings
// ---------------------------------------------------------------------------------------------

struct Kind {
    /// Lin type spelling (parenthesise before `[]`).
    ty: &'static str,
    /// Alternative literal builds (each a Lin expression of type `ty`).
    builds: &'static [&'static str],
    /// The type contains `Null`, so `m[k] ?? v` would change meaning.
    nullable: bool,
    /// A packed record with an `Int32` field "x" that can be assigned through (oracle 6).
    writable_x: bool,
}

const KINDS: &[Kind] = &[
    Kind { ty: "String", builds: &["\"s\"", "\"hello world\""], nullable: false, writable_x: false },
    Kind { ty: "Int32 | Null", builds: &["5", "null"], nullable: true, writable_x: false },
    Kind { ty: "String | Null", builds: &["\"a\"", "null"], nullable: true, writable_x: false },
    Kind { ty: "P", builds: &["{ \"x\": 1, \"name\": \"p\" }"], nullable: false, writable_x: true },
    Kind { ty: "P | Null", builds: &["{ \"x\": 2, \"name\": \"q\" }", "null"], nullable: true, writable_x: false },
    Kind { ty: "N", builds: &["{ \"x\": 3, \"tag\": \"t\" }", "{ \"x\": 4, \"tag\": null }"], nullable: false, writable_x: true },
    // Stage 7 (D2): a record whose fields are all TAGGED slots (a closure, `AnyVal`, `Int32 | Null`)
    // next to a scalar; and arrays of the tagged-field records.
    Kind {
        ty: "W",
        builds: &["{ \"x\": 5, \"f\": inc, \"a\": \"s\", \"n\": null }", "{ \"x\": 6, \"f\": inc, \"a\": [1, 2], \"n\": 7 }"],
        nullable: false,
        writable_x: true,
    },
    Kind { ty: "W | Null", builds: &["{ \"x\": 8, \"f\": inc, \"a\": null, \"n\": 1 }", "null"], nullable: true, writable_x: false },
    // Stage 7 step 2 (decision 2): ANONYMOUS record types (no `type` alias) and un-annotated literals.
    Kind { ty: "{ \"x\": Int32, \"name\": String }", builds: &["{ \"x\": 11, \"name\": \"anon\" }"], nullable: false, writable_x: true },
    Kind {
        ty: "{ \"x\": Int32, \"name\": String } | Null",
        builds: &["{ \"x\": 12, \"name\": \"anon2\" }", "null"],
        nullable: true,
        writable_x: false,
    },
    Kind {
        ty: "{ \"x\": Int32, \"in\": { \"y\": Int32, \"s\": String | Null } }",
        builds: &["{ \"x\": 13, \"in\": { \"y\": 1, \"s\": \"n\" } }", "{ \"x\": 14, \"in\": { \"y\": 2, \"s\": null } }"],
        nullable: false,
        writable_x: true,
    },
    Kind {
        ty: "{ \"x\": Int32, \"name\": String }[]",
        builds: &["[{ \"x\": 1, \"name\": \"a\" }, { \"x\": 2, \"name\": \"b\" }]", "[]"],
        nullable: false,
        writable_x: false,
    },
    Kind { ty: "N[]", builds: &["[{ \"x\": 1, \"tag\": \"a\" }, { \"x\": 2, \"tag\": null }]", "[]"], nullable: false, writable_x: false },
    Kind {
        ty: "E",
        builds: &[
            "{ \"k\": \"num\", \"v\": 7 }",
            "{ \"k\": \"add\", \"l\": { \"k\": \"num\", \"v\": 1 }, \"r\": { \"k\": \"num\", \"v\": 2 } }",
        ],
        nullable: false,
        writable_x: false,
    },
    Kind { ty: "E | Null", builds: &["{ \"k\": \"num\", \"v\": 9 }", "null"], nullable: true, writable_x: false },
    Kind { ty: "Int32[]", builds: &["[1, 2, 3]", "[]"], nullable: false, writable_x: false },
    Kind { ty: "String[]", builds: &["[\"a\", \"b\"]", "[]"], nullable: false, writable_x: false },
    Kind { ty: "P[]", builds: &["[{ \"x\": 1, \"name\": \"a\" }, { \"x\": 2, \"name\": \"b\" }]", "[]"], nullable: false, writable_x: false },
    Kind {
        ty: "E[]",
        builds: &["[{ \"k\": \"num\", \"v\": 1 }, { \"k\": \"add\", \"l\": { \"k\": \"num\", \"v\": 1 }, \"r\": { \"k\": \"num\", \"v\": 2 } }]"],
        nullable: false,
        writable_x: false,
    },
    Kind { ty: "{ String: P }", builds: &["{ \"a\": { \"x\": 1, \"name\": \"m\" } }", "{}"], nullable: false, writable_x: false },
    Kind { ty: "{ String: Int32 }", builds: &["{ \"a\": 1, \"b\": 2 }"], nullable: false, writable_x: false },
];

/// (type, crossing) pairs that break and are therefore not generated unless `LIN_FUZZ_KNOWN_CRASHES=1`.
/// The base crossings have no known crash (stage 7 step 2 closed #289 and #291). Every entry below is
/// for a crossing in `EXTRA_CROSSINGS`, which is itself only generated with `LIN_FUZZ_EXTRA=1`:
/// `wrap` (generic record `{ "v": T }`) copies instead of aliasing packed records (#372) and frees an
/// invalid pointer for nullable ones (#371); `widen` over a nullable record whose merge feeds the same
/// value on both arms is #367.
const KNOWN_CRASHES: &[(&str, &str)] = &[
    ("P", "wrap"),
    ("N", "wrap"),
    ("W", "wrap"),
    ("{ \"x\": Int32, \"name\": String }", "wrap"),
    ("{ \"x\": Int32, \"in\": { \"y\": Int32, \"s\": String | Null } }", "wrap"),
    ("P | Null", "wrap"),
    ("W | Null", "wrap"),
    ("{ \"x\": Int32, \"name\": String } | Null", "wrap"),
    // #367: `match u is Null => v else => u` with `v` and `u` the same nullable record (debug-build
    // repr assertion; a garbage value and a crash in release).
    ("P | Null", "widen"),
    ("W | Null", "widen"),
    ("{ \"x\": Int32, \"name\": String } | Null", "widen"),
];

const CROSSINGS: &[&str] = &[
    "id", "gid", "closure", "arr", "map", "rec", "var", "capvar", "if", "tail", "mapiter", "filter", "reduce",
];

/// Extra crossings, enabled with `LIN_FUZZ_EXTRA=1`. They currently find open leaks (the
/// `rc_insert:` / `default-path only` issues from the adversarial bug hunt), so they are not part of
/// the CI smoke run: module-level `var`, `match` with a catch-all, a widening to `T | Null` and
/// back, a destructured pair, `sort`/`flatMap`, a generic wrapper record, a closure returning a
/// closure, a closure assigning a captured `var`, a tail call swapping two aliasing owned
/// parameters, and a nested record-of-array.
const EXTRA_CROSSINGS: &[&str] = &[
    "gvar", "match", "widen", "pair", "sort", "flatmap", "wrap", "closure2", "capset", "swaptail", "nest",
];

fn crossing_pool() -> Vec<&'static str> {
    let mut v = CROSSINGS.to_vec();
    if std::env::var_os("LIN_FUZZ_EXTRA").is_some() {
        v.extend_from_slice(EXTRA_CROSSINGS);
    }
    v
}

#[derive(Clone)]
struct Chain {
    kind: usize,
    build: usize,
    crossings: Vec<&'static str>,
}

fn gen_chain(rng: &mut Rng) -> Chain {
    let kind = rng.below(KINDS.len());
    let build = rng.below(KINDS[kind].builds.len());
    let len = 1 + rng.below(4);
    let mut crossings = Vec::new();
    let pool = crossing_pool();
    for _ in 0..len {
        loop {
            let c = pool[rng.below(pool.len())];
            if c == "map" && KINDS[kind].nullable {
                continue;
            }
            if std::env::var_os("LIN_FUZZ_KNOWN_CRASHES").is_none()
                && KNOWN_CRASHES.iter().any(|(t, k)| *t == KINDS[kind].ty && *k == c)
            {
                continue;
            }
            crossings.push(c);
            break;
        }
    }
    Chain { kind, build, crossings }
}

/// Emit the top-level helpers and the function `c{idx}` for one chain. `with_chain == false`
/// emits the chain-free baseline (same build, same prints, no crossings).
fn emit_chain(idx: usize, ch: &Chain, with_chain: bool, out: &mut String) {
    let k = &KINDS[ch.kind];
    let t = k.ty;
    let mut body = String::new();
    let mut cur = "v0".to_string();
    body.push_str("  val flag = length([1, 2, 3]) > 2\n");
    body.push_str(&format!("  val v0: {t} = {}\n", k.builds[ch.build]));
    if k.writable_x {
        // Keep an alias to the original to observe reference semantics (oracle 6).
        body.push_str("  val orig: ");
        body.push_str(t);
        body.push_str(" = v0\n");
    }
    // The top-level helper functions are emitted in BOTH programs (the baseline simply never calls
    // them) so that their program-lifetime initialisation allocates identically in each; only the
    // function body differs.
    let prefix = body.clone();
    {
        for (step, c) in ch.crossings.iter().enumerate() {
            let n = step + 1;
            let prev = cur.clone();
            let next = format!("v{n}");
            match *c {
                "id" => {
                    out.push_str(&format!("val id{idx}_{n} = (x: {t}): {t} => x\n"));
                    body.push_str(&format!("  val {next}: {t} = id{idx}_{n}({prev})\n"));
                }
                "gid" => body.push_str(&format!("  val {next}: {t} = gid({prev})\n")),
                "closure" => {
                    body.push_str(&format!("  val f{n} = () => {prev}\n"));
                    body.push_str(&format!("  val {next}: {t} = f{n}()\n"));
                }
                "arr" => {
                    body.push_str(&format!("  val a{n}: ({t})[] = [{prev}]\n"));
                    body.push_str(&format!("  val {next}: {t} = a{n}[0]\n"));
                }
                "map" => {
                    body.push_str(&format!("  val m{n}: {{ String: {t} }} = {{ \"k\": {prev} }}\n"));
                    body.push_str(&format!("  val {next}: {t} = m{n}[\"k\"] ?? {prev}\n"));
                }
                "rec" => {
                    body.push_str(&format!("  val w{n}: {{ \"f\": {t} }} = {{ \"f\": {prev} }}\n"));
                    body.push_str(&format!("  val {next}: {t} = w{n}[\"f\"]\n"));
                }
                "var" => {
                    body.push_str(&format!("  var t{n}: {t} = {prev}\n"));
                    body.push_str(&format!("  val {next}: {t} = t{n}\n"));
                }
                "capvar" => {
                    body.push_str(&format!("  var t{n}: {t} = {prev}\n"));
                    body.push_str(&format!("  val g{n} = () => t{n}\n"));
                    body.push_str(&format!("  val {next}: {t} = g{n}()\n"));
                }
                "if" => body.push_str(&format!("  val {next}: {t} = if flag then {prev} else {prev}\n")),
                "tail" => {
                    out.push_str(&format!(
                        "val loop{idx}_{n} = (x: {t}, n: Int32): {t} => if n == 0 then x else loop{idx}_{n}(x, n - 1)\n"
                    ));
                    body.push_str(&format!("  val {next}: {t} = loop{idx}_{n}({prev}, 3)\n"));
                }
                "mapiter" => {
                    body.push_str(&format!("  val m{n}: ({t})[] = [{prev}].map(x => x)\n"));
                    body.push_str(&format!("  val {next}: {t} = m{n}[0]\n"));
                }
                "filter" => {
                    body.push_str(&format!("  val m{n}: ({t})[] = [{prev}].filter(x => true)\n"));
                    body.push_str(&format!("  val {next}: {t} = m{n}[0]\n"));
                }
                "reduce" => {
                    body.push_str(&format!("  val {next}: {t} = [{prev}].reduce({prev}, (acc, x) => x)\n"));
                }
                "gvar" => {
                    // A module-level `var` of the kind's type, assigned and read back.
                    out.push_str(&format!("var gv{idx}_{n}: {t} = {}\n", k.builds[ch.build]));
                    body.push_str(&format!("  gv{idx}_{n} = {prev}\n"));
                    body.push_str(&format!("  val {next}: {t} = gv{idx}_{n}\n"));
                }
                "match" => {
                    body.push_str(&format!("  val {next}: {t} = match {prev}\n    else => {prev}\n"));
                }
                "widen" => {
                    body.push_str(&format!("  val u{n}: {t} | Null = {prev}\n"));
                    body.push_str(&format!("  val {next}: {t} = match u{n}\n    is Null => {prev}\n    else => u{n}\n"));
                }
                "pair" => {
                    body.push_str(&format!("  val pr{n}: [{t}, {t}] = [{prev}, {prev}]\n"));
                    body.push_str(&format!("  val [q{n}a, q{n}b] = pr{n}\n"));
                    body.push_str(&format!("  val {next}: {t} = q{n}b\n"));
                }
                "sort" => {
                    body.push_str(&format!("  val so{n}: ({t})[] = [{prev}, {prev}].sort((a, b) => 0)\n"));
                    body.push_str(&format!("  val {next}: {t} = so{n}[1]\n"));
                }
                "flatmap" => {
                    body.push_str(&format!("  val fm{n}: ({t})[] = [{prev}].flatMap(x => [x, x])\n"));
                    body.push_str(&format!("  val {next}: {t} = fm{n}[1]\n"));
                }
                "wrap" => {
                    body.push_str(&format!("  val wr{n} = wrap({prev})\n"));
                    body.push_str(&format!("  val {next}: {t} = wr{n}[\"v\"]\n"));
                }
                "closure2" => {
                    body.push_str(&format!("  val h{n} = () => () => {prev}\n"));
                    body.push_str(&format!("  val {next}: {t} = h{n}()()\n"));
                }
                "capset" => {
                    body.push_str(&format!("  var cs{n}: {t} = {prev}\n"));
                    body.push_str(&format!("  val st{n} = () =>\n    cs{n} = {prev}\n    null\n"));
                    body.push_str(&format!("  st{n}()\n"));
                    body.push_str(&format!("  val {next}: {t} = cs{n}\n"));
                }
                "swaptail" => {
                    out.push_str(&format!(
                        "val swp{idx}_{n} = (x: {t}, y: {t}, n: Int32): {t} => if n == 0 then x else swp{idx}_{n}(y, x, n - 1)\n"
                    ));
                    body.push_str(&format!("  val {next}: {t} = swp{idx}_{n}({prev}, {prev}, 3)\n"));
                }
                "nest" => {
                    body.push_str(&format!("  val ne{n}: {{ \"a\": ({t})[] }} = {{ \"a\": [{prev}] }}\n"));
                    body.push_str(&format!("  val {next}: {t} = ne{n}[\"a\"][0]\n"));
                }
                other => panic!("unknown crossing {other}"),
            }
            cur = next;
        }
    }
    if !with_chain {
        body = prefix;
        cur = "v0".to_string();
    }
    body.push_str(&format!("  print(\"c{idx} ${{toString({cur})}}\")\n"));
    if k.writable_x {
        body.push_str(&format!("  {cur}[\"x\"] = 99\n"));
        body.push_str(&format!("  print(\"c{idx} alias ${{orig[\"x\"]}}\")\n"));
    }
    body.push_str("  null\n");
    out.push_str(&format!("val c{idx} = (): Null =>\n{body}"));
}

fn emit_program(chains: &[Chain], with_chain: bool) -> String {
    let mut s = String::new();
    s.push_str("import { print, args } from \"std/io\"\n");
    s.push_str("import { toString } from \"std/string\"\n");
    s.push_str("import { push, length, sort } from \"std/array\"\n");
    s.push_str("import { map, filter, reduce, range, for, flatMap } from \"std/iter\"\n");
    s.push_str("type P = { \"x\": Int32, \"name\": String }\n");
    s.push_str("type N = { \"x\": Int32, \"tag\": String | Null }\n");
    s.push_str("type W = { \"x\": Int32, \"f\": (Int32) => Int32, \"a\": AnyVal, \"n\": Int32 | Null }\n");
    s.push_str("val inc = (v: Int32): Int32 => v + 1\n");
    s.push_str("type Num = { \"k\": \"num\", \"v\": Int32 }\n");
    s.push_str("type Add = { \"k\": \"add\", \"l\": E, \"r\": E }\n");
    s.push_str("type E = Num | Add\n");
    s.push_str("val gid = <T>(x: T): T => x\n");
    s.push_str("val wrap = <T>(x: T): { \"v\": T } => { \"v\": x }\n");
    for (i, ch) in chains.iter().enumerate() {
        emit_chain(i, ch, with_chain, &mut s);
    }
    // Every chain runs `reps` times, `reps` = number of program arguments (1 when none). The leak
    // oracle runs the same binary with 1 and with 4 arguments: a one-time lazy initialisation
    // (descriptors, interned literals) is a constant offset, a real leak grows with `reps`.
    s.push_str("val reps = if length(args()) == 0 then 1 else length(args())\n");
    for i in 0..chains.len() {
        s.push_str(&format!("range(0, reps).for(i => c{i}())\n"));
    }
    s
}

// ---------------------------------------------------------------------------------------------
// Building and running
// ---------------------------------------------------------------------------------------------

struct Ran {
    stdout: String,
    live_allocs: Option<i64>,
}

fn leak_runtime() -> Option<PathBuf> {
    let p = match std::env::var_os("LIN_FUZZ_LEAK_RUNTIME") {
        Some(p) => PathBuf::from(p),
        None => workspace_root().join("target/leakcount-runtime/debug/liblin_runtime.a"),
    };
    if p.exists() { Some(p) } else { None }
}

/// Build `source` and run it. `envs` are extra environment variables for the build.
fn build_and_run(source: &str, envs: &[(&str, &str)], runtime: Option<&Path>) -> Result<Ran, String> {
    Ok(build_and_run_multi(source, envs, runtime, &[&[]])?.remove(0))
}

/// Build once, run once per argument set (see `emit_program`: the number of arguments is the
/// repetition count).
fn build_and_run_multi(
    source: &str,
    envs: &[(&str, &str)],
    runtime: Option<&Path>,
    arg_sets: &[&[&str]],
) -> Result<Vec<Ran>, String> {
    let ws = workspace_root();
    let id = FILE_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = ws.join("target/fuzz");
    fs::create_dir_all(&dir).unwrap();
    let stem = format!("f{}_{}", std::process::id(), id);
    let src = dir.join(format!("{stem}.lin"));
    let bin = dir.join(&stem);
    fs::write(&src, source).unwrap();
    let mut cmd = Command::new(ws.join("target/debug/lin"));
    cmd.args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws);
    if let Some(rt) = runtime {
        cmd.env("LIN_RUNTIME_LIB", rt);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let compile = cmd.output().map_err(|e| format!("cannot run lin: {e}"))?;
    let _ = fs::remove_file(&src);
    if !compile.status.success() {
        return Err(format!("build failed: {}", String::from_utf8_lossy(&compile.stderr)));
    }
    let mut out = Vec::new();
    for args in arg_sets {
        let run = Command::new(&bin).args(*args).output().map_err(|e| format!("cannot run binary: {e}"))?;
        let stderr = String::from_utf8_lossy(&run.stderr).to_string();
        if !run.status.success() {
            let _ = fs::remove_file(&bin);
            return Err(format!("run failed ({:?}): {}", run.status.code(), stderr));
        }
        let live_allocs = stderr
            .lines()
            .find_map(|l| l.strip_prefix("LEAK_COUNT: live_allocs="))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|n| n.parse::<i64>().ok());
        out.push(Ran { stdout: String::from_utf8_lossy(&run.stdout).to_string(), live_allocs });
    }
    let _ = fs::remove_file(&bin);
    Ok(out)
}

/// Run arguments for the leak oracle: 1 repetition and 4 repetitions.
const REPS_1: &[&str] = &[];
const REPS_4: &[&str] = &["a", "b", "c", "d"];

/// Build env for the default RC path vs the `LIN_RC_INSERT=1` path (oracle 7).
const RC_INSERT_ON: &[(&str, &str)] = &[("LIN_RC_INSERT", "1")];

/// Per-repetition leak of `src` relative to its own single-repetition run: the difference of live
/// allocations between 4 repetitions and 1, so one-time initialisation cancels.
fn growth(src: &str, rt: &Path) -> Result<i64, String> {
    growth_env(src, rt, &[])
}

fn growth_env(src: &str, rt: &Path, envs: &[(&str, &str)]) -> Result<i64, String> {
    let r = build_and_run_multi(src, envs, Some(rt), &[REPS_1, REPS_4])?;
    match (r[0].live_allocs, r[1].live_allocs) {
        (Some(a), Some(b)) => Ok(b - a),
        _ => Err("LEAK_COUNT line missing (is LIN_FUZZ_LEAK_RUNTIME the leak-count runtime?)".to_string()),
    }
}

/// (type, crossing) pairs where the leak oracle (5) currently reports a real, linear leak on master
/// (tracking issue #290). Chains containing one of these skip oracle 5
/// so the smoke run stays green and keeps guarding everything else; set `LIN_FUZZ_KNOWN_LEAKS=1`
/// to include them. Regenerate the table with the ignored `boundary_fuzz_leak_matrix` test.
const KNOWN_LEAKS: &[(&str, &[&str])] = &[
    // LEAK_MATRIX_BEGIN
    ("E", &["sort"]),
    ("E | Null", &["pair", "sort"]),
    ("E[]", &["sort", "widen"]),
    ("Int32[]", &["widen"]),
    ("N", &["pair"]),
    ("N[]", &["sort"]),
    ("P", &["pair"]),
    ("P | Null", &["match", "pair", "sort", "widen"]),
    ("P[]", &["sort"]),
    ("String | Null", &["match", "widen"]),
    ("String[]", &["widen"]),
    ("W", &["pair"]),
    ("W | Null", &["match", "pair", "sort", "widen"]),
    ("{ \"x\": Int32, \"in\": { \"y\": Int32, \"s\": String | Null } }", &["pair"]),
    ("{ \"x\": Int32, \"name\": String }", &["pair"]),
    ("{ \"x\": Int32, \"name\": String } | Null", &["match", "pair", "sort", "widen"]),
    ("{ \"x\": Int32, \"name\": String }[]", &["sort"]),
    ("{ String: Int32 }", &["flatmap", "sort", "widen"]),
    ("{ String: P }", &["flatmap", "sort", "widen"]),
    // LEAK_MATRIX_END
];

fn is_known_leak(ch: &Chain) -> bool {
    if std::env::var_os("LIN_FUZZ_KNOWN_LEAKS").is_some() {
        return false;
    }
    let ty = KINDS[ch.kind].ty;
    KNOWN_LEAKS
        .iter()
        .any(|(t, cs)| *t == ty && ch.crossings.iter().any(|c| cs.contains(c)))
}

/// Run every oracle on one set of chains. `Err` describes the first violated oracle.
fn check(chains: &[Chain]) -> Result<(), String> {
    let chain_src = emit_program(chains, true);
    let base_src = emit_program(chains, false);
    let leak_rt = leak_runtime();

    // Baseline (chain-free). A baseline failure is a generator bug, not a compiler bug.
    let base = build_and_run(&base_src, &[], leak_rt.as_deref())
        .map_err(|e| format!("GENERATOR: baseline program failed: {e}"))?;

    // Oracle 4 (+ 1): chain build under strict RC verification.
    let chain = build_and_run(&chain_src, &[("LIN_VERIFY_RC", "strict")], None)
        .map_err(|e| format!("oracle 4 (strict RC build/run): {e}"))?;
    if chain.stdout != base.stdout {
        return Err(format!("oracle 1/6 (metamorphic/aliasing): outputs differ\n--- chain ---\n{}\n--- baseline ---\n{}", chain.stdout, base.stdout));
    }

    // Oracle 3: optimisation level.
    let noopt = build_and_run(&chain_src, &[("LIN_NO_OPT", "1")], None)
        .map_err(|e| format!("oracle 3 (LIN_NO_OPT build/run): {e}"))?;
    if noopt.stdout != chain.stdout {
        return Err(format!("oracle 3 (opt levels): outputs differ\n--- default ---\n{}\n--- no-opt ---\n{}", chain.stdout, noopt.stdout));
    }

    // Oracle 7 (`LIN_RC_INSERT=1`): the RC-insertion path must agree with the default path, and its
    // own chain-free baseline, on output and (below) on per-repetition leaks.
    if std::env::var_os("LIN_FUZZ_RC_INSERT").is_some() {
        let on = build_and_run(&chain_src, RC_INSERT_ON, None)
            .map_err(|e| format!("oracle 7 (LIN_RC_INSERT=1 build/run): {e}"))?;
        if on.stdout != chain.stdout {
            return Err(format!(
                "oracle 7 (rc_insert): outputs differ\n--- default ---\n{}\n--- LIN_RC_INSERT=1 ---\n{}",
                chain.stdout, on.stdout
            ));
        }
    }

    // Oracle 5: per-repetition leak. A chain must not leave MORE live allocations per repetition
    // than the chain-free program does (one-time lazy initialisation cancels in `growth`).
    if let (Some(rt), false) = (leak_rt.as_deref(), chains.iter().any(is_known_leak)) {
        let g_chain = growth(&chain_src, rt).map_err(|e| format!("oracle 5 (leak-count build/run): {e}"))?;
        let g_base = growth(&base_src, rt).map_err(|e| format!("GENERATOR: baseline leak-count run: {e}"))?;
        if g_chain != g_base {
            return Err(format!(
                "oracle 5 (leak count): chain leaks {} live allocations per 3 extra repetitions, chain-free {}",
                g_chain, g_base
            ));
        }
        if std::env::var_os("LIN_FUZZ_RC_INSERT").is_some() {
            let g_chain = growth_env(&chain_src, rt, RC_INSERT_ON)
                .map_err(|e| format!("oracle 7 (rc_insert leak-count build/run): {e}"))?;
            let g_base = growth_env(&base_src, rt, RC_INSERT_ON)
                .map_err(|e| format!("GENERATOR: baseline rc_insert leak-count run: {e}"))?;
            if g_chain != g_base {
                return Err(format!(
                    "oracle 7 (rc_insert leak count): chain leaks {} live allocations per 3 extra repetitions, chain-free {}",
                    g_chain, g_base
                ));
            }
        }
    }
    Ok(())
}

fn describe(chains: &[Chain]) -> String {
    chains
        .iter()
        .enumerate()
        .map(|(i, c)| format!("c{i}: {} [{}] via {}", KINDS[c.kind].ty, c.build, c.crossings.join(" -> ")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Run one seed. On failure, isolate the failing chain, save the program, and return a report.
fn run_seed(seed: u64, n_chains: usize) -> Result<(), String> {
    let mut rng = Rng::new(seed);
    let chains: Vec<Chain> = (0..n_chains).map(|_| gen_chain(&mut rng)).collect();
    let Err(first) = check(&chains) else { return Ok(()) };
    // Isolate: find the smallest single chain that still fails.
    let mut culprit = (chains.clone(), first.clone());
    for (i, ch) in chains.iter().enumerate() {
        if let Err(e) = check(std::slice::from_ref(ch)) {
            culprit = (vec![ch.clone()], e);
            let _ = i;
            break;
        }
    }
    let dir = workspace_root().join("target/fuzz-failures");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("seed-{seed}.lin"));
    fs::write(&path, emit_program(&culprit.0, true)).unwrap();
    fs::write(dir.join(format!("seed-{seed}.base.lin")), emit_program(&culprit.0, false)).unwrap();
    Err(format!(
        "seed {seed}: {}\n  chains:\n{}\n  program saved to {}",
        culprit.1.lines().next().unwrap_or(""),
        describe(&culprit.0),
        path.display()
    ))
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn run_range(start: u64, count: u64, n_chains: usize) {
    let threads = env_u64("LIN_FUZZ_THREADS", 4).max(1);
    let seeds: Vec<u64> = (start..start + count).collect();
    let failures = std::sync::Mutex::new(Vec::<String>::new());
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= seeds.len() {
                    break;
                }
                if let Err(e) = run_seed(seeds[i], n_chains) {
                    failures.lock().unwrap().push(e);
                }
            });
        }
    });
    let failures = failures.into_inner().unwrap();
    assert!(
        failures.is_empty(),
        "{} of {} seeds failed (leak oracle active: {}):\n\n{}",
        failures.len(),
        count,
        leak_runtime().is_some(),
        failures.join("\n\n")
    );
}

/// Fixed-seed smoke run, cheap enough for CI.
#[test]
fn boundary_fuzz_smoke() {
    run_range(env_u64("LIN_FUZZ_SMOKE_START", 0), env_u64("LIN_FUZZ_SMOKE_COUNT", 6), 5);
}

/// Long run (not part of `cargo test`): `scripts/fuzz-boundaries.sh`.
#[test]
#[ignore]
fn boundary_fuzz_long() {
    run_range(env_u64("LIN_FUZZ_START", 1000), env_u64("LIN_FUZZ_COUNT", 200), env_u64("LIN_FUZZ_CHAINS", 5) as usize);
}

/// #356: sorting an array of nullable records leaked the `var i` cell of the stdlib `sort` (the cell
/// is created in the `else` arm, which does not dominate the function exit, so the exit-time
/// `FreeCell` skipped it). Per-repetition growth must be zero, with the ownership pass off and on.
#[test]
fn sort_of_nullable_records_does_not_leak() {
    let Some(rt) = leak_runtime() else {
        eprintln!("skipped: leak-count runtime not built (scripts/build-leakcount-runtime.sh)");
        return;
    };
    let src = r#"import { args } from "std/io"
import { length, sort } from "std/array"
import { range, for } from "std/iter"
type P = { "x": Int32, "name": String }
val body = (i: Int32): Null =>
  val v0: P | Null = { "x": 2, "name": "q" }
  val so: (P | Null)[] = [v0, v0].sort((a, b) => 0)
  null
val reps = length(args())
range(0, reps).for(i => body(i))
"#;
    for envs in [&[][..], RC_INSERT_ON] {
        assert_eq!(growth_env(src, &rt, envs).unwrap(), 0, "leak per call (env {envs:?})");
    }
}

/// Generator self-check: the programs we emit must be deterministic per seed.
#[test]
fn boundary_fuzz_generator_is_deterministic() {
    let gen = |seed| {
        let mut r = Rng::new(seed);
        let chains: Vec<Chain> = (0..5).map(|_| gen_chain(&mut r)).collect();
        emit_program(&chains, true)
    };
    assert_eq!(gen(3), gen(3));
    assert_ne!(gen(3), gen(4));
}

/// Leak matrix: every kind x every single crossing, oracle 5 only. Prints the `KNOWN_LEAKS` table.
/// `cargo test -p lin --test boundary_fuzz boundary_fuzz_leak_matrix -- --ignored --nocapture`
#[test]
#[ignore]
fn boundary_fuzz_leak_matrix() {
    let rt = leak_runtime().expect("build the leak-count runtime first: scripts/build-leakcount-runtime.sh");
    let mut found: std::collections::BTreeMap<&str, std::collections::BTreeSet<&str>> = Default::default();
    let jobs: Vec<(usize, usize, &str)> = (0..KINDS.len())
        .flat_map(|k| (0..KINDS[k].builds.len()).flat_map(move |b| crossing_pool().into_iter().map(move |c| (k, b, c))))
        .filter(|(k, _, c)| !(*c == "map" && KINDS[*k].nullable))
        .filter(|(k, _, c)| !KNOWN_CRASHES.iter().any(|(t, kc)| *t == KINDS[*k].ty && kc == c))
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let hits = std::sync::Mutex::new(Vec::<(usize, &str)>::new());
    let crashes = std::sync::Mutex::new(Vec::<String>::new());
    let mismatches = std::sync::Mutex::new(Vec::<(usize, &str)>::new());
    std::thread::scope(|s| {
        for _ in 0..env_u64("LIN_FUZZ_THREADS", 4) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= jobs.len() {
                    break;
                }
                let (k, b, c) = jobs[i];
                let ch = Chain { kind: k, build: b, crossings: vec![c] };
                let base = build_and_run_multi(&emit_program(std::slice::from_ref(&ch), false), &[], Some(&rt), &[REPS_1, REPS_4]);
                let chain = build_and_run_multi(&emit_program(std::slice::from_ref(&ch), true), &[], Some(&rt), &[REPS_1, REPS_4]);
                let grow = |r: &[Ran]| r[1].live_allocs.zip(r[0].live_allocs).map(|(b, a)| b - a);
                match (base, chain) {
                    (Ok(a), Ok(b2)) if a[0].stdout != b2[0].stdout => mismatches.lock().unwrap().push((k, c)),
                    (Ok(a), Ok(b2)) if grow(&a) != grow(&b2) => hits.lock().unwrap().push((k, c)),
                    (Ok(_), Ok(_)) => {}
                    (a, b2) => crashes.lock().unwrap().push(format!(
                        "{} [{}] via {}: base {:?} / chain {:?}",
                        KINDS[k].ty,
                        b,
                        c,
                        a.err().map(|e| e.lines().last().unwrap_or("").to_string()),
                        b2.err().map(|e| e.lines().last().unwrap_or("").to_string())
                    )),
                }
            });
        }
    });
    for (k, c) in hits.into_inner().unwrap() {
        found.entry(KINDS[k].ty).or_default().insert(c);
    }
    let mut mm: std::collections::BTreeSet<(&str, &str)> = Default::default();
    for (k, c) in mismatches.into_inner().unwrap() {
        mm.insert((KINDS[k].ty, c));
    }
    println!("OUTPUT MISMATCHES (chain-free vs chain; reference semantics, oracle 1/6): {:?}", mm);
    for c in crashes.into_inner().unwrap() {
        println!("CRASH/BUILD FAILURE: {c}");
    }
    println!("    // LEAK_MATRIX_BEGIN");
    for (ty, cs) in &found {
        let mut cs: Vec<&&str> = cs.iter().collect();
        cs.sort();
        println!("    ({:?}, &[{}]),", ty, cs.iter().map(|c| format!("{:?}", c)).collect::<Vec<_>>().join(", "));
    }
    println!("    // LEAK_MATRIX_END");
}
