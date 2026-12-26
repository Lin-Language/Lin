//! Standard library module behaviour.

#[allow(unused_imports)]
use super::*;

/// A loopback port nothing is bound to right now, so concurrent test processes never share a fixed one.
fn free_tcp_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[test]
fn test_generic_specialised_across_modules_calls_overloaded_sibling() {
    let proj = TempProject::new("generic_overload_sibling", &[
        (
            "lib.lin",
            "import { length } from \"std/array\"\n\
             export val tag = (x: Int32): Int32 => x + 1\n\
             export val tag = (x: String): Int32 => 7\n\
             export val tag = <T>(xs: T[]): Int32 => xs.length\n\
             val hid = (x: Int32): Int32 => x * 2\n\
             val hid = (x: String): String => x\n\
             export val viaTag = <T>(xs: T[], v: String): Int32 => tag(v) + tag(3) + tag(xs) + hid(4)\n",
        ),
        (
            "mid.lin",
            "import { tag } from \"./lib\"\n\
             export val viaImp = <T>(xs: T[]): Int32 => tag(xs) + tag(\"z\") + tag(10)\n",
        ),
    ]);
    let main = format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ viaTag }} from "{}"
import {{ viaImp }} from "{}"
print(toString(viaTag([1, 2], "a")))
print(toString(viaImp(["a", "b", "c"])))
"#,
        proj.path("lib"),
        proj.path("mid")
    );
    assert_eq!(run(&main), vec!["21", "21"]);
}

#[test]
fn test_generic_specialised_across_modules_calls_generic_and_anon_record_overload_members() {
    let proj = TempProject::new("generic_overload_members", &[(
        "lib.lin",
        "val ident = <T>(x: T): T => x\n\
         val ident = (x: String): String => \"${x}!\"\n\
         val rd = (o: { \"a\": Int32 }): Int32 => o[\"a\"]\n\
         val rd = (s: String): Int32 => 100\n\
         export val viaIdent = <T>(xs: T[], v: T): T => ident(v)\n\
         export val viaRd = <T>(xs: T[]): Int32 => rd({ \"a\": 3, \"b\": 9 }) + rd(\"x\")\n",
    )]);
    let main = format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ viaIdent, viaRd }} from "{}"
print(toString(viaIdent([1, 2], 41)))
print(viaIdent(["a"], "s"))
print(toString(viaRd(["a"])))
"#,
        proj.path("lib")
    );
    assert_eq!(run(&main), vec!["41", "s", "103"]);
}

/// Serialising an array through `tagged_to_json` (yaml, jq, fs writeJson, template) releases the element box `lin_array_get_tagged` hands out.
#[test]
fn test_array_to_json_serialisation_releases_its_element_boxes() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { stringifyAll } from "std/yaml"
import { jq } from "std/jq"
print(stringifyAll([{ "a": 1 }, { "b": 2 }]))
val data = { "users": [{ "name": "Ada" }, { "name": "Bob" }] }
print(toString(jq(data, ".users[] | .name")))
print(stringifyAll([[1.5, 2.5, 3.5]]))
"##;
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output.join("\n"), "---\na: 1\n---\nb: 2\n\n[\"Ada\", \"Bob\"]\n---\n- 1.5\n- 2.5\n- 3.5\n");
    }
}

// Regression (Iterator RC): an `Iterator<T>` value is a freshly-materialised heap `LinArray`
// (`range`/`iter`/`iterOf`), but `is_rc_type`/`ty_is_concrete_rc` used to OMIT `Type::Iterator`,
// so the lowerer never registered it owned and never released it at scope exit — every bound
// `range(...)` / iterator-combinator result leaked its whole array (the RAPTOR LOAD/PREP-phase
// leak; unbounded RSS in a hot loop). Both predicates now include `Iterator` (kept in lockstep:
// an asymmetry would be a double-free). Iterators have no borrowed alias, so this is sound — the
// ASan stdlib/example leg guards the no-double-free half. This test guards that binding + consuming
// an iterator in a loop still computes correctly (an over-eager free would corrupt the sum / crash).
#[test]
fn test_iterator_bound_value_released_and_correct() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
import { length } from "std/array"

val build = (): Int32 =>
  val r = range(0, 100)
  var s = 0
  r.for(i => s = s + i)
  return s + length(r)

var total = 0
range(0, 50).for(i => total = total + build())
print(toString(total))
"#);
    // build() = (0+..+99) + 100 = 4950 + 100 = 5050; summed 50 times = 252500.
    assert_eq!(output, vec!["252500"]);
}

// Regression (box-shell of a fresh heap value coerced to AnyVal — the dominant RAPTOR query-phase
// leak, "leak B"): binding a FRESHLY-ALLOCATED concrete heap value (`{}`, `[..]`, a String/Array
// call result) to a `val`/`var` of UNION (`AnyVal`) type boxes it via `lin_box_object`/`box_array`/
// `box_str` — a 16-byte `TaggedVal*` shell wrapping the raw inner without bumping its rc. The IR
// owning model registered only the RAW INNER, so scope exit released the inner but ORPHANED the box
// shell → 16 B leaked per binding (unbounded RSS in a hot loop). Fix: `lower_value_into_slot` / the
// plain-`var` arm now route through `coerce_to_slot_type_owning_bind`, which transfers ownership of
// the box into the scope (register the box owned, unregister the raw inner) so scope-exit releases
// the box via `lin_tagged_release` (frees shell AND drops the inner) and the inner's single +1 flows
// into the box — no leak, no double-free. A WRONG fix (releasing both, or failing to unregister the
// inner) would double-free the inner and crash / corrupt; ASan (stdlib+examples leg) guards the
// no-leak / no-double-free halves. This test guards that discarding fresh AnyVal-typed bindings in a
// hot loop — and a returned/moved one — stays CORRECT (an over-eager free would corrupt the result).
#[test]
fn test_fresh_json_binding_box_released_and_correct() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
import { keys } from "std/object"
import { length } from "std/array"

// Discarded fresh AnyVal-typed `val`/`var` bindings (the box shell must be reclaimed).
val churn = (): Int32 =>
  val m: AnyVal = {}
  var a: AnyVal = [1, 2, 3]
  val s: AnyVal = "hi"
  return 0

// A returned fresh AnyVal binding MOVES its +1 box out — must NOT be freed at scope exit.
val makeStored = (): Int32 =>
  val o: AnyVal = {}
  o["k"] = 7
  o["j"] = 11
  return length(keys(o))

var total = 0
range(0, 50).for(i =>
  total = total + churn()
  total = total + makeStored()
)
print(toString(total))
"#);
    // churn() = 0; makeStored() = 2 (two keys). 50 * (0 + 2) = 100.
    assert_eq!(output, vec!["100"]);
}

// Regression (L2 — fresh heap literal passed to an AnyVal param, result dropped): a fresh array/object
// literal passed DIRECTLY as an argument to a function whose parameter is `AnyVal` is boxed
// (`lin_box_array`/`box_object`); the caller owns and must reclaim the box shell after the call.
// Two bugs leaked it: (1) when the call result is a SCALAR (`f([1,2,3]): Int32`), codegen's
// `FreeBoxShellIfDistinct` silently skipped the free because the result temp was not a pointer →
// the shell leaked; fixed to free unconditionally when the result can't alias the box. (2) when the
// result is `AnyVal` (`firstOr([1,2,3], d)` / accumulator-threading), a now-obsolete transfer-on-escape
// alias kept the literal alive on the assumption the callee returns its param BY REFERENCE — but
// union returns CLONE (the function-return path takes an independent +1), so the literal's own +1
// leaked every call; fixed by removing the escape-alias. A WRONG fix double-frees the returned value;
// ASan (stdlib+examples leg) + the no-UAF escape test guard that. This guards correctness in a loop.
#[test]
fn test_fresh_literal_json_arg_released_and_correct() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

// Scalar-result callee (leak #1): the boxed array arg's shell must be reclaimed.
val takesJson = (x: AnyVal): Int32 => 0
// AnyVal-result pass-through (leak #2): the literal flows out via the cloned union return.
val firstOr = (arr: AnyVal, d: AnyVal): AnyVal => if arr == null then d else arr

val build = (): Int32 =>
  val a = takesJson([1, 2, 3])
  val r = firstOr([4, 5, 6], 0)
  return a + length(r)

var total = 0
val loop = (i: Int32, n: Int32): Int32 =>
  return if i >= n then 0
  else
    total = total + build()
    loop(i + 1, n)
val _ = loop(0, 50)
print(toString(total))
"#);
    // build() = 0 + length([4,5,6]) = 3; summed 50 times = 150.
    assert_eq!(output, vec!["150"]);
}

// Regression (L4 — non-cached scalar boxed into an AnyVal param): passing a SCALAR (a large int or any
// float) to a function whose parameter is `AnyVal` boxes it via `lin_box_int32`/`box_float64` into a
// fresh 16-byte `TaggedVal*` shell the callee borrows and never releases. `arg_box_is_caller_owned_shell`
// only covered HEAP args, so the scalar box shell leaked every call (cached small-int/bool boxes are
// immortal statics, so only NON-cached scalars leak). Fix: a scalar→AnyVal arg box is now reclaimed via
// `FreeBoxShellIfDistinct` (cached-box safe: immortal boxes are never freed; result-alias safe: a
// pass-through callee returning its AnyVal param hands the same box back, skipped when shell == result).
// This guards correctness in a loop over large-int, float, AND cached-small-int args, plus a scalar
// returned as AnyVal (the box must survive as the result).
#[test]
fn test_scalar_json_arg_box_released_and_correct() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val takesJson = (x: AnyVal): Int32 => 0
val identJson = (x: AnyVal): AnyVal => x

val build = (): Int32 =>
  val a = takesJson(1000000)   // large (non-cached) int box shell must be reclaimed
  val b = takesJson(3.14159)   // float box shell must be reclaimed
  val c = takesJson(5)         // cached small-int box is immortal — must NOT be double-freed
  val r = identJson(2000000)   // scalar RETURNED as AnyVal — box survives as the result
  return a + b + c + (if r is Int32 then r else 0)

var total = 0
val loop = (i: Int32, n: Int32): Int32 =>
  return if i >= n then 0
  else
    total = total + build()
    loop(i + 1, n)
val _ = loop(0, 50)
print(toString(total))
"#);
    // build() = 0 + 0 + 0 + 2000000 = 2000000; summed 50 times = 100000000.
    assert_eq!(output, vec!["100000000"]);
}

// Regression (var-cell loop leak): a `var` declared INSIDE an inlined outer loop body (e.g.
// `range(0,N).for(_ => var arr = []; ...)`) allocates a MakeCell in the loop-body block (non-
// entry). The function-exit FreeCell only fires for entry-block cells (dominance), so the cell
// leaked on every outer iteration — O(N) RSS growth. Fix: `inline_lambda_body_tracking_elem_boxes`
// now emits FreeCell for cells created during the inline body before popping the body scope.
// This test asserts: (a) values are correct (no double-free / UAF), and (b) the loop executes
// without visible corruption regardless of REPS count.
#[test]
fn test_var_in_inline_loop_body_cell_freed_per_iteration() {
    let output = run(r#"import { push } from "std/array"
import { range, for } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
type P = { "x": Int32, "y": Int32 }
// Each outer iteration allocates a fresh arr, fills it with 5 elements, then drops it.
// If the cell isn't freed each iteration, RSS grows with REPS (the leak).
// Assertion: last iteration's arr length = 5 (no corruption from over-release or UAF).
var last_len = 0
range(0, 10).for(_ =>
  var arr: P[] = []
  range(0, 5).for(i => push(arr, { "x": i, "y": i * 2 }))
  last_len = length(arr)
)
print(toString(last_len))
"#);
    assert_eq!(output, vec!["5"]);
}

#[test]
fn test_dynamic_json_arith_missing_key_faults_cleanly() {
    // RAPTOR #5: dynamic `AnyVal` arithmetic on a missing object key (which reads as Null)
    // must route through the null-safe tagged-arith runtime path and produce a CLEAN runtime
    // fault, NOT a raw null-pointer-dereference panic from unboxing a null payload.
    // Operand order must not matter, and a present key must still compute normally.
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
val run = (): Null =>
  val obj: AnyVal = { "a": 5 }
  val sum = 10 + obj["b"]
  print("sum=${toString(sum)}")
run()
"#);
    assert!(
        err.contains("cannot apply operator") && err.contains("Null"),
        "expected clean tagged-arith fault, got: {}",
        err
    );
    // CRUCIALLY: not a raw null-pointer-dereference panic.
    assert!(!err.contains("null pointer dereference"), "got raw panic: {}", err);

    // Operand-flipped form faults the same way.
    let err2 = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
val run = (): Null =>
  val obj: AnyVal = { "a": 5 }
  val sum = obj["b"] + 10
  print("sum=${toString(sum)}")
run()
"#);
    assert!(
        err2.contains("cannot apply operator") && err2.contains("Null"),
        "expected clean tagged-arith fault (flipped), got: {}",
        err2
    );
    assert!(!err2.contains("null pointer dereference"), "got raw panic (flipped): {}", err2);

    // A present key computes normally through the boxed tagged path.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val run = (): Null =>
  val obj: AnyVal = { "a": 5 }
  val sum = 10 + obj["a"]
  print("sum=${toString(sum)}")
run()
"#);
    assert_eq!(out, vec!["sum=15"]);
}

#[test]
fn test_dynamic_json_arith_missing_key_faults() {
    // #5: dynamic `AnyVal` arithmetic where an operand is a missing object key. The key reads
    // as `Null` at runtime; the static path already rejects `Int32 + Null`, but two boxed
    // `AnyVal` operands type-check, so the runtime previously read the null payload as 0 and
    // silently produced `5 + null = 5` / `5 * null = 0`. It must now FAULT with a clear
    // message (not silently garble, and NOT invent JS NaN) — mirroring array-OOB faulting.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_json_arith_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_json_arith_{}", id));
    fs::write(&src_path, r#"import { print } from "std/io"
import { toString } from "std/string"
val run = (): Null =>
  val obj: AnyVal = { "a": 5 }
  val x: AnyVal = obj["b"]
  val sum: AnyVal = obj["a"] + x
  print(toString(sum))
run()
"#).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));
    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = fs::remove_file(&bin_path);
    assert!(!run_out.status.success(),
        "dynamic AnyVal arithmetic with a missing (Null) key must fault (non-zero exit)");
    let stderr = String::from_utf8_lossy(&run_out.stderr);
    assert!(stderr.contains("dynamic AnyVal operands") && stderr.contains("Null"),
        "expected a clear AnyVal-arithmetic runtime fault naming Null, got stderr:\n{}", stderr);
    // And it must NOT have printed a silently-garbled numeric result on stdout.
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    assert!(stdout.trim().is_empty(),
        "must not silently produce a numeric result before faulting, got stdout:\n{}", stdout);
}

#[test]
fn test_default_args_runtime_fill() {
    // Consolidated default-argument runtime behaviours (4 former one-build tests → one program,
    // distinct function names, every assertion preserved in order). The compile-error cases
    // (`too_few_is_error`, `required_after_optional_is_error`) and the file-writing
    // `cross_module` case keep their own tests below — they need `run_expect_err` / fixtures.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

// basic: omitting a trailing optional argument fills it from its default.
val greet = (name: String, greeting: String = "Hello") => "${greeting}, ${name}"
print(greet("World"))
print(greet("World", "Hi"))

// chained: a default may reference earlier parameters, including earlier defaults.
val box = (w: Int32, h: Int32 = w, area: Int32 = w * h) => area
print(toString(box(4)))
print(toString(box(4, 3)))
print(toString(box(4, 3, 99)))

// object: an object-typed default literal.
val config = (name: String, opts: AnyVal = { "v": false }) => "${name}:${opts}"
print(config("a"))
print(config("b", { "v": true }))

// indirect_value: default-fill works when the function is held as a first-class value
// (the closure carries a descriptor so the indirect call fills defaults).
val scale = (x: Int32, factor: Int32 = 2) => x * factor
val g = scale
print(toString(g(5)))
print(toString(g(5, 3)))
"#);
    assert_eq!(
        output,
        vec![
            "Hello, World",        // basic
            "Hi, World",           // basic (explicit)
            "16",                  // chained box(4)
            "12",                  // chained box(4, 3)
            "99",                  // chained box(4, 3, 99)
            "a:{\"v\": false}",    // object (default)
            "b:{\"v\": true}",     // object (explicit)
            "10",                  // indirect g(5)
            "15",                  // indirect g(5, 3)
        ]
    );
}

#[test]
fn test_imported_val_whose_initialiser_faults_inside_a_stream_transform_does_not_hang() {
    let proj = TempProject::new("val_stream_fault", &[
        ("lib.lin", "export val pick = (n: Int64): Int64 => [1, 2][n]\n\
                     export val boom: Int64 = pick(5)\n"),
        ("data.txt", "one\ntwo\n"),
    ]);
    let main = format!(r#"import {{ print }} from "std/io"
import {{ async, await }} from "std/async"
import {{ map }} from "std/iter"
import {{ readStream, lines, collect }} from "std/stream"
import {{ boom }} from "{lib}"
val run = (): Int64[] | Error => readStream("{data}").lines().map((l: String): Int64 => boom).collect()
val a = async(run)
val b = async(run)
val ra = await(a)
val rb = await(b)
print(if ra is Error then "error" else "value")
print(if rb is Error then "error" else "value")
"#, lib = proj.path("lib"), data = proj.path("data.txt"));
    let out = run_with_timeout(&main, "val_stream_fault", 20);
    assert_eq!(out.lines().collect::<Vec<_>>(), vec!["error", "error"]);
}

#[test]
fn test_concurrent_lin_test_runs_in_one_directory_all_succeed() {
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = Dir(std::env::temp_dir().join(format!("lin_concurrent_test_{}_{}", std::process::id(), id)));
    fs::create_dir_all(&dir.0).unwrap();
    for n in 0..6u32 {
        let src = format!(
            "import {{ expect, toBe, test, suite, run }} from \"std/test\"\n\
             val s = suite(\"case {n}\", [\n  test(\"adds\", () => [expect({n} + 1).toBe({m})])\n])\nrun(s)\n",
            m = n + 1
        );
        fs::write(dir.0.join(format!("case{n}.test.lin")), src).unwrap();
    }
    let runs: Vec<_> = (0..4)
        .map(|_| {
            lin_cmd()
                .args(["test", dir.0.to_str().unwrap()])
                .current_dir(workspace_root())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("failed to spawn lin test")
        })
        .collect();
    for child in runs {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "a concurrent `lin test` run failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let leftovers = fs::read_dir(dir.0.join(".lin-cache/test-bins"))
        .map(|d| d.flatten().count())
        .unwrap_or(0);
    assert_eq!(leftovers, 0, "test run directories were left behind");
}

#[test]
fn test_lin_test_sweeps_only_finished_run_directories() {
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = Dir(std::env::temp_dir().join(format!("lin_sweep_test_{}_{}", std::process::id(), id)));
    let bins = dir.0.join(".lin-cache/test-bins");
    let stale = bins.join("111-stale");
    let live = bins.join("222-live");
    fs::create_dir_all(&stale).unwrap();
    fs::create_dir_all(&live).unwrap();
    fs::write(stale.join("lock"), "").unwrap();
    fs::write(stale.join("case.bin"), "").unwrap();
    fs::write(bins.join("old.bin"), "").unwrap();
    let live_lock = fs::File::create(live.join("lock")).unwrap();
    live_lock.lock().unwrap();
    fs::write(live.join("case.bin"), "").unwrap();
    fs::write(
        dir.0.join("case.test.lin"),
        "import { expect, toBe, test, suite, run } from \"std/test\"\n\
         val s = suite(\"case\", [\n  test(\"adds\", () => [expect(1 + 1).toBe(2)])\n])\nrun(s)\n",
    )
    .unwrap();
    let out = lin_cmd()
        .args(["test", dir.0.to_str().unwrap()])
        .current_dir(workspace_root())
        .output()
        .expect("failed to run lin test");
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!stale.exists(), "the unlocked run directory should have been swept");
    assert!(!bins.join("old.bin").exists(), "a pid-less binary should have been swept");
    assert!(live.join("case.bin").exists(), "a run directory whose lock is held must be left alone");
    drop(live_lock);
}

#[test]
fn test_missing_stdlib_import_gives_module_not_found_with_suggestion() {
    // A doubled `std/` typo (`std/std/stream`) is not an embedded stdlib module and must not
    // fall through to a raw io error. We want an actionable "module not found" diagnostic that
    // names the import, the path we tried, and a did-you-mean for the real module `std/stream`.
    let dir = std::env::temp_dir().join(format!("lin_missing_std_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(
        dir.join("main.lin"),
        "import { collect } from \"std/std/stream\"\nprint(\"hi\")\n",
    )
    .unwrap();

    let bin_path = dir.join("a.out");
    let compile = lin_cmd()
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let stderr = String::from_utf8_lossy(&compile.stderr).to_string();
    let stdout = String::from_utf8_lossy(&compile.stdout).to_string();
    let combined = format!("{stderr}{stdout}");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(!compile.status.success(), "expected failure, got success: {combined}");
    assert!(combined.contains("module not found"), "expected 'module not found', got: {combined}");
    assert!(combined.contains("std/std/stream"), "expected the import path, got: {combined}");
    assert!(
        combined.contains("not a built-in stdlib module"),
        "expected the stdlib note, got: {combined}"
    );
    assert!(
        combined.contains("did you mean \"std/stream\""),
        "expected the did-you-mean suggestion 'std/stream', got: {combined}"
    );
}

#[test]
fn test_stdlib_unified_accessors_at_and_get() {
    // The unified defaulted accessors (`std/object.get`, `std/array.at`) over the cross-module
    // monomorphization path. Both take an INDEPENDENT default-type param `D` and return `T | D`;
    // the `D = T` case (a matching-type default) collapses to bare `T` for a known element type.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { get } from "std/object"
import { at } from "std/array"

var m: { String: Int32 } = {}
m["a"] = 7
// Defaulted map reads; the result is `Int32 | Int32` collapsed to `Int32` via the annotation.
val a: Int32 = m.get("a", 0)
val miss: Int32 = m.get("missing", 5)
print(toString(a + 1))
print(toString(miss + 1))

// Over an `Int32[]`, `at(i, d)` with an Int32 default is the bare-Int32 "definitely present" form.
print(toString([10, 20, 30].at(1, -1)))
print(toString([10, 20, 30].at(5, -1)))
print(toString([10, 20, 30].at(-1, -1)))
print(toString([10, 20, 30].at(-9, 99)))
"#);
    assert_eq!(output, vec!["8", "6", "20", "-1", "30", "99"]);
}

#[test]
fn test_emitter_reducer_closing_over_a_var_fails_creation_with_a_clear_error() {
    // `emitter(...)` hands the reducer to a worker, which copies what it captures: a reducer that
    // closes over a `var` cannot be copied, so creation fails clearly (documented in std/event).
    let src = r#"import { emitter, stop } from "std/event"

val run = (): Null =>
  var seen = 0
  val note = (x: Int32): Int32 =>
    seen = seen + x
    return seen
  val e = emitter((x: Int32, s: Int32): Int32 => s + note(x), 0, 0)
  stop(e)
  null

run()
"#;
    let err = run_expecting_fault(src);
    assert!(err.contains("captured state"), "unexpected error: {err}");
}

#[test]
fn test_timeout_expires_to_null() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await, timeout } from "std/async"
import { sleep } from "std/time"

val slow = async(() =>
  sleep(300)
  return "done"
)
val r = await(timeout(slow, 30))
print(toString(r))
"#);
    assert_eq!(output, vec!["null"]);
}

#[test]
fn test_timeout_completes_in_time() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await, timeout } from "std/async"

val quick = async(() => 99)
val r = await(timeout(quick, 5000))
print(toString(r))
"#);
    assert_eq!(output, vec!["99"]);
}

#[test]
fn test_iterator_restart() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { iter } from "std/iter"
import { for } from "std/iter"

val counter = iter(
  () => 0,
  i => i < 3,
  i => i + 1,
  i => i
)
counter.for(i => print(toString(i)))
counter.for(i => print(toString(i)))
"#);
    assert_eq!(output, vec!["0", "1", "2", "0", "1", "2"],
        "Iterator should restart from initial state on second .for call");
}

#[test]
fn test_fs_write_read_roundtrip() {
    let tmp = std::env::temp_dir().join(format!("lin_ctest_rw_{}.txt", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let path = tmp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"

import {{ writeFile, readFile }} from "std/fs"
writeFile("{path}", "hello from lin")
val content = readFile("{path}")
print(content)
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(output, vec!["hello from lin"]);
}

// Stage 3 (streams): open a file as a byte Stream<UInt8[]>, pull chunks until EOF, and count
// the bytes read. Exercises lin_fs_open → lin_stream_read end-to-end (open + read bytes), the
// TAG_STREAM box flowing through a `val`, and the EOF (Null) / chunk discrimination.
#[test]
fn test_stream_open_read_bytes_end_to_end() {
    let tmp = std::env::temp_dir().join(format!("lin_ctest_stream_{}.txt", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let path = tmp.display().to_string();
    // 13 bytes of content.
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ length }} from "std/array"
import {{ writeFile, openRead, readChunk }} from "std/fs"

val countBytes = (s, acc: Int32): Int32 =>
  val chunk = readChunk(s)
  return match chunk
    is Null => acc
    is Error => acc
    else => countBytes(s, acc + length(chunk))

writeFile("{path}", "hello, stream")
val stream = openRead("{path}")
val total = match stream
  is Error => 0 - 1
  else => countBytes(stream, 0)
print(toString(total))
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(output, vec!["13"]);
}

// Stage 4 (streams): the worked CSV example from the design brief. readStream → lines → filter
// → map → writeLines → drain, run on the calling thread. Asserts the exact transformed output
// file (`a,b,c` -> `"a"|"b"|"c"`), plus lazy adapters + in-band drain + sink working together.
#[test]
fn test_stream_csv_pipeline_drain() {
    let indir = std::env::temp_dir();
    let inp = indir.join(format!("lin_ctest_csvin_{}.csv", std::process::id()));
    let outp = indir.join(format!("lin_ctest_csvout_{}.csv", std::process::id()));
    let _ = fs::remove_file(&inp);
    let _ = fs::remove_file(&outp);
    fs::write(&inp, "a,b,c\nx,y,z\n\nfoo,bar,baz").unwrap();
    let inp_s = inp.display().to_string();
    let outp_s = outp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, lines, writeLines, drain }} from "std/stream"
import {{ split, join }} from "std/string"
import {{ length }} from "std/array"
import {{ map as amap, map, filter }} from "std/iter"

val notEmpty = (line: String): Boolean => length(line) > 0
val quoteFields = (line: String): String =>
  return amap(split(line, ","), f => "\"${{f}}\"").join("|")

readStream("{inp_s}").lines().filter(notEmpty).map(quoteFields).writeLines("{outp_s}").drain()
print("ok")
"#));
    let written = fs::read_to_string(&outp).unwrap_or_default();
    let _ = fs::remove_file(&inp);
    let _ = fs::remove_file(&outp);
    assert_eq!(output, vec!["ok"]);
    assert_eq!(written, "\"a\"|\"b\"|\"c\"\n\"x\"|\"y\"|\"z\"\n\"foo\"|\"bar\"|\"baz\"\n");
}

// std/iter unification (Stage 3/4): find/some/every terminals over a stream.
#[test]
fn test_stream_iter_find_some_every() {
    let inp = std::env::temp_dir().join(format!("lin_ctest_fse_{}.txt", std::process::id()));
    let _ = fs::remove_file(&inp);
    fs::write(&inp, "x\ny\nz").unwrap();
    let inp_s = inp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, lines }} from "std/stream"
import {{ find, some, every }} from "std/iter"
import {{ length }} from "std/array"

val f = match readStream("{inp_s}")
  is Error => "e"
  else => unwrapS(readStream("{inp_s}").lines().find(l => l == "y"))
val s = match readStream("{inp_s}")
  is Error => false
  else => unwrapB(readStream("{inp_s}").lines().some(l => l == "z"))
val e = match readStream("{inp_s}")
  is Error => false
  else => unwrapB(readStream("{inp_s}").lines().every(l => length(l) == 1))
print("find=${{f}} some=${{s}} every=${{e}}")

val unwrapS = (r: AnyVal): String =>
  return match r
    is Error => "err"
    else => r
val unwrapB = (r: Boolean | Error): Boolean =>
  return match r
    is Error => false
    else => r
"#));
    let _ = fs::remove_file(&inp);
    assert_eq!(output, vec!["find=y some=true every=true"]);
}

// Stage 6 (streams): affine use-after-move + placement restriction (negative cases).
#[test]
fn test_stream_use_after_move_rejected() {
    let err = run_expect_err(r#"import { readStream, lines, readText } from "std/stream"
import { writeFile } from "std/fs"
writeFile("/tmp/lin_uam.txt", "x")
val s = readStream("/tmp/lin_uam.txt")
val a = s.lines()
val b = s.readText()
"#);
    assert!(
        err.contains("used more than once") || err.contains("affine"),
        "expected a use-after-move error, got:\n{err}"
    );
}

#[test]
fn test_stream_in_var_rejected() {
    let err = run_expect_err(r#"import { readStream } from "std/stream"
import { writeFile } from "std/fs"
writeFile("/tmp/lin_sv.txt", "x")
var s = readStream("/tmp/lin_sv.txt")
"#);
    assert!(
        err.contains("cannot be stored in a `var`") || err.contains("Stream"),
        "expected a var-placement error, got:\n{err}"
    );
}

// Positive: a stream used exactly once (bound, then consumed by one terminal) type-checks + runs.
#[test]
fn test_stream_single_use_ok() {
    let tmp = std::env::temp_dir().join(format!("lin_ctest_single_{}.txt", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let path = tmp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, readText }} from "std/stream"
import {{ writeFile }} from "std/fs"

writeFile("{path}", "hello affine")
val s = readStream("{path}")
val text = s.readText()
print(text)
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(output, vec!["hello affine"]);
}

#[test]
fn test_fs_append_file() {
    let tmp = std::env::temp_dir().join(format!("lin_ctest_append_{}.txt", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let path = tmp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"

import {{ appendFile, readFile }} from "std/fs"
appendFile("{path}", "line1\n")
appendFile("{path}", "line2\n")
val content = readFile("{path}")
print(content)
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(output, vec!["line1", "line2"]);
}

#[test]
fn test_fs_exists() {
    let tmp = std::env::temp_dir().join(format!("lin_ctest_exists_{}.txt", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let path = tmp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"

import {{ writeFile, exists }} from "std/fs"
print(toString(exists("{path}")))
writeFile("{path}", "hi")
print(toString(exists("{path}")))
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(output, vec!["false", "true"]);
}

#[test]
fn test_fs_read_missing_file_returns_error() {
    let output = run(r#"import { print } from "std/io"

import { readFile } from "std/fs"
val result = readFile("/nonexistent/path/that/does/not/exist.lin")
print(result["type"])
"#);
    assert_eq!(output, vec!["error"]);
}

#[test]
fn test_fs_read_lines() {
    let tmp = std::env::temp_dir().join(format!("lin_ctest_lines_{}.txt", std::process::id()));
    let _ = fs::remove_file(&tmp);
    fs::write(&tmp, "alpha\nbeta\ngamma\n").unwrap();
    let path = tmp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ length }} from "std/array"

import {{ readLines }} from "std/fs"
val lines = readLines("{path}")
print(toString(length(lines)))
print(lines[0])
print(lines[2])
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(output, vec!["3", "alpha", "gamma"]);
}

#[test]
fn test_fs_read_write_json() {
    let tmp = std::env::temp_dir().join(format!("lin_ctest_json_{}.json", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let path = tmp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"

import {{ writeJson, readJson }} from "std/fs"
val data = {{ "name": "Lin", "version": 1 }}
writeJson("{path}", data, {{}})
val loaded = readJson("{path}")
print(loaded["name"])
print(toString(loaded["version"]))
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(output, vec!["Lin", "1"]);
}

#[test]
fn test_fs_is_file() {
    let tmp = std::env::temp_dir().join(format!("lin_ctest_isfile_{}.txt", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let path = tmp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"

import {{ writeFile, isFile, isDir }} from "std/fs"
print(toString(isFile("{path}")))
print(toString(isDir("{path}")))
writeFile("{path}", "hello")
print(toString(isFile("{path}")))
print(toString(isDir("{path}")))
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(output, vec!["false", "false", "true", "false"]);
}

#[test]
fn test_fs_is_dir() {
    let tmp_dir = std::env::temp_dir();
    let dir_path = tmp_dir.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"

import {{ isFile, isDir }} from "std/fs"
print(toString(isDir("{dir_path}")))
print(toString(isFile("{dir_path}")))
"#));
    assert_eq!(output, vec!["true", "false"]);
}

#[test]
fn test_fs_stat() {
    let tmp = std::env::temp_dir().join(format!("lin_ctest_stat_{}.txt", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let path = tmp.display().to_string();
    fs::write(&tmp, "hello lin").unwrap();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"

import {{ stat }} from "std/fs"
val s = stat("{path}")
print(toString(s["size"]))
print(toString(s["isFile"]))
print(toString(s["isDir"]))
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(output, vec!["9", "true", "false"]);
}

#[test]
fn test_fs_stat_missing_returns_error() {
    let output = run(r#"import { print } from "std/io"

import { stat } from "std/fs"
val s = stat("/nonexistent/path/that/does/not/exist.txt")
print(s["type"])
"#);
    assert_eq!(output, vec!["error"]);
}

#[test]
fn test_fs_list_dir() {
    let tmp_dir = std::env::temp_dir().join(format!("lin_ctest_listdir_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).unwrap();
    fs::write(tmp_dir.join("a.txt"), "").unwrap();
    fs::write(tmp_dir.join("b.txt"), "").unwrap();
    let dir_path = tmp_dir.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ length }} from "std/array"

import {{ ls }} from "std/fs"
val entries = ls("{dir_path}", {{}})
print(toString(length(entries)))
"#));
    let _ = fs::remove_dir_all(&tmp_dir);
    assert_eq!(output, vec!["2"]);
}

#[test]
fn test_fs_list_dir_missing_returns_error() {
    let output = run(r#"import { print } from "std/io"

import { ls } from "std/fs"
val result = ls("/nonexistent/path/that/does/not/exist", {})
print(result["type"])
"#);
    assert_eq!(output, vec!["error"]);
}

#[test]
fn test_fs_mkdir() {
    let tmp_dir = std::env::temp_dir().join(format!("lin_ctest_mkdir_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    let dir_path = tmp_dir.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"

import {{ mkdir, isDir }} from "std/fs"
val before = isDir("{dir_path}")
mkdir("{dir_path}", {{}})
val after = isDir("{dir_path}")
print(toString(before))
print(toString(after))
"#));
    let _ = fs::remove_dir_all(&tmp_dir);
    assert_eq!(output, vec!["false", "true"]);
}

#[test]
fn test_fs_mkdir_all() {
    let root = std::env::temp_dir().join(format!("lin_ctest_mkdirall_{}", std::process::id()));
    let tmp_dir = root.join("a").join("b");
    let _ = fs::remove_dir_all(&root);
    let dir_path = tmp_dir.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"

import {{ mkdir, isDir }} from "std/fs"
mkdir("{dir_path}", {{ "parents": true }})
print(toString(isDir("{dir_path}")))
"#));
    let _ = fs::remove_dir_all(&root);
    assert_eq!(output, vec!["true"]);
}

#[test]
fn test_fs_delete_file() {
    let tmp = std::env::temp_dir().join(format!("lin_ctest_deletefile_{}.txt", std::process::id()));
    fs::write(&tmp, "hello").unwrap();
    let path = tmp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"

import {{ rm, exists }} from "std/fs"
val before = exists("{path}")
rm("{path}", {{}})
val after = exists("{path}")
print(toString(before))
print(toString(after))
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(output, vec!["true", "false"]);
}

#[test]
fn test_fs_delete_file_missing_returns_error() {
    let output = run(r#"import { print } from "std/io"

import { rm } from "std/fs"
val result = rm("/nonexistent/path/that/does/not/exist.txt", {})
print(result["type"])
"#);
    assert_eq!(output, vec!["error"]);
}

#[test]
fn test_fs_rename() {
    let src = std::env::temp_dir().join(format!("lin_ctest_rename_src_{}.txt", std::process::id()));
    let dst = std::env::temp_dir().join(format!("lin_ctest_rename_dst_{}.txt", std::process::id()));
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
    fs::write(&src, "hello rename").unwrap();
    let src_path = src.display().to_string();
    let dst_path = dst.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"

import {{ mv, exists, readFile }} from "std/fs"
mv("{src_path}", "{dst_path}")
print(toString(exists("{src_path}")))
print(toString(exists("{dst_path}")))
print(readFile("{dst_path}"))
"#));
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
    assert_eq!(output, vec!["false", "true", "hello rename"]);
}

/// End-to-end test of the real HTTP `serve` intrinsic (spec §25.5). `serve` blocks
/// forever, so the compiled program runs as a background child process; we poll-connect
/// a raw TCP client, send an HTTP/1.1 request, and assert the wire response. The child is
/// always killed via a guard so a hung server never leaks past the test.
#[test]
fn test_serve_real_http() {
    use std::io::Read;
    use std::net::TcpStream;
    use std::time::{Duration, Instant};

    let lin_bin = lin_bin();
    if !lin_bin.exists() {
        eprintln!("SKIP test_serve_real_http: lin binary not built");
        return;
    }

    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    // Use a project dir with a SEPARATE router module: `main.lin` imports `router` and calls
    // `router.serve(port)`. This is the real example's shape and also guards the imported-fn-
    // as-value lowering fix — passing an imported function value to serve (see
    // test_imported_fn_passed_as_value).
    let dir = ws.join(format!("target/lin_serve_{}", id));
    let _ = fs::create_dir_all(&dir);
    let src_path = dir.join("main.lin");
    let bin_path = dir.join("server_bin");
    // A high, fixed-ish port derived from the test id to avoid collisions across the suite.
    let port: u16 = 41_900 + (id as u16 % 50);

    fs::write(dir.join("router.lin"),
        r#"import { json, text, matchPath, HttpRequest, HttpResponse } from "std/http"

export val router = (req: HttpRequest): HttpResponse =>
  return match req["path"]
    is "/" => text(200, "hello from lin")
    is path when matchPath(path, "/users/:id") != null =>
      val m = matchPath(path, "/users/:id")
      json(200, { "id": m["id"] })
    else => json(404, { "error": "not found" })
"#).unwrap();

    let source = format!(
        r#"import {{ serve }} from "std/http"
import {{ router }} from "./router"

router.serve({port})
"#
    );
    fs::write(&src_path, &source).unwrap();

    let compile = Command::new(&lin_bin)
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    assert!(
        compile.status.success(),
        "serve program compilation failed:\nstderr: {}\nsource:\n{}",
        String::from_utf8_lossy(&compile.stderr),
        source
    );

    // Guard that always kills the spawned server and removes the project dir on drop.
    struct ChildGuard {
        child: std::process::Child,
        dir: PathBuf,
    }
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    let child = Command::new(&bin_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn serve binary");
    let mut guard = ChildGuard { child, dir: dir.clone() };

    // Poll-connect until the server is accepting (or time out).
    let addr = format!("127.0.0.1:{}", port);
    let deadline = Instant::now() + Duration::from_secs(10);
    let request = |path: &str| -> String {
        let mut last_err = String::new();
        while Instant::now() < deadline {
            match TcpStream::connect(&addr) {
                Ok(mut stream) => {
                    let req = format!("GET {} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n", path);
                    stream.write_all(req.as_bytes()).unwrap();
                    let mut resp = String::new();
                    stream.read_to_string(&mut resp).unwrap();
                    return resp;
                }
                Err(e) => {
                    last_err = e.to_string();
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
        panic!("server never came up on {}: {}", addr, last_err);
    };

    let root = request("/");
    assert!(root.starts_with("HTTP/1.1 200 OK"), "GET / status: {}", root);
    assert!(root.contains("hello from lin"), "GET / body: {}", root);

    let user = request("/users/42");
    assert!(user.starts_with("HTTP/1.1 200 OK"), "GET /users/42 status: {}", user);
    assert!(user.contains("\"id\": \"42\""), "GET /users/42 body: {}", user);

    let missing = request("/nope");
    assert!(missing.starts_with("HTTP/1.1 404"), "GET /nope status: {}", missing);

    // Explicit kill (the guard would also do this on drop).
    let _ = guard.child.kill();
    let _ = guard.child.wait();
}

#[test]
fn test_server_json_helper() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

import { json } from "std/http"
val resp = json(200, "hello")
print(toString(resp["status"]))
print(resp["headers"]["Content-Type"])
"#);
    assert_eq!(output, vec!["200", "application/json"]);
}

// HTTP live tests using an in-process tiny_http server

#[test]
#[ignore = "loopback-contention flake: passes isolated and single-threaded, but the in-process tiny_http server can miss the request under full parallel load (fetchJson then yields null). Run with `--ignored` to exercise deliberately."]
fn test_http_fetch_json() {
    use std::thread;
    use std::time::Duration;
    // Bind on the test thread to an OS-assigned ephemeral port (port 0) so concurrent
    // test runs can never collide on a fixed port. Reading the port back after the bind
    // also guarantees the listener is open before the client runs — no startup sleep race.
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    thread::spawn(move || {
        if let Ok(Some(req)) = server.recv_timeout(Duration::from_secs(10)) {
            let _ = req.respond(tiny_http::Response::from_string(r#"{"value": 42}"#));
        }
    });
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"

import {{ fetchJson }} from "std/http"
val result = fetchJson("http://127.0.0.1:{}")
print(toString(result["value"]))
"#, port));
    assert_eq!(output, vec!["42"]);
}

#[test]
fn test_http_transport_failure_is_error() {
    let output = run(r#"import { print } from "std/io"
import { fetch } from "std/http"
val result = fetch("http://127.0.0.1:1")
print(result["type"])
"#);
    assert_eq!(output, vec!["error"]);
}

// #497: `fetchWith` must send `options.headers`. They can arrive as a header record literal, as a
// `{ String: String }` map, or inside an options value built ahead of time (the http guide example).
// `postJson` sends its JSON `Content-Type`. Numbers and booleans are stringified, a null value omits
// the header, and a structured value or a CR/LF value is rejected as an Error instead of being sent.
// The framing/routing headers (Content-Length, Transfer-Encoding, Host), case-only duplicate names,
// a method that isn't a token (request-line injection) and a non-ASCII value are rejected too, and
// the value is never echoed in the error.
#[test]
fn test_http_fetch_with_sends_headers() {
    let port = spawn_header_echo_server();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ fetchWith, postJson }} from "std/http"

val url = "http://127.0.0.1:{port}/items/7"
val show = (r) => if r is Error then "error: ${{r["message"]}}" else r["body"]

print(show(fetchWith(url, {{ "method": "GET", "headers": {{ "X-One": "1", "X-Two": "two" }} }})))
val h: {{ String: String }} = {{ "X-Map": "from a map" }}
print(show(fetchWith(url, {{ "method": "POST", "headers": h, "body": "x" }})))
val opts = {{ "method": "PUT", "headers": {{ "Content-Type": "application/json" }}, "body": "{{\"done\": true}}" }}
print(show(fetchWith(url, opts)))
print(show(fetchWith(url, {{ "method": "DELETE" }})))
print(show(postJson(url, {{ "name": "Ada" }})))
print(show(fetchWith(url, {{ "headers": {{ "X-N": 5, "X-B": true, "X-Gone": null }} }})))
print(show(fetchWith(url, {{ "headers": {{ "X-Bad": [1, 2] }} }})))
print(show(fetchWith(url, {{ "headers": {{ "X-Inject": "a\r\nX-Evil: 1" }} }})))
print(show(fetchWith(url, {{ "method": "POST", "headers": {{ "Content-Length": "2" }}, "body": "12345678" }})))
print(show(fetchWith(url, {{ "headers": {{ "transfer-encoding": "chunked" }} }})))
print(show(fetchWith(url, {{ "headers": {{ "Host": "evil.example" }} }})))
print(show(fetchWith(url, {{ "headers": {{ "X-Dup": "1", "x-dup": "2" }} }})))
print(show(fetchWith(url, {{ "method": "GET /evil HTTP/1.1\r\nX-Evil: 1\r\n\r\nGET" }})))
print(show(fetchWith(url, {{ "method": "GET /x" }})))
print(show(fetchWith(url, {{ "headers": {{ "Authorization": "Bearer sécret" }} }})))
print(show(fetchWith(url, {{ "headers": {{ "X-Spaced": "a b\tc" }} }})))
"#));
    assert_eq!(output, vec![
        "GET x-one=1|x-two=two",
        "POST x-map=from a map",
        "PUT content-type=application/json",
        "DELETE ",
        "POST content-type=application/json",
        "GET x-b=true|x-n=5",
        "error: header \"X-Bad\" must be a String",
        "error: header \"X-Inject\" contains a line break or NUL",
        "error: header \"Content-Length\" is set by the HTTP client and cannot be overridden",
        "error: header \"transfer-encoding\" is set by the HTTP client and cannot be overridden",
        "error: header \"Host\" is set by the HTTP client and cannot be overridden",
        "error: duplicate header \"x-dup\" (header names are case-insensitive)",
        "error: invalid HTTP method: it must be a token such as GET or POST",
        "error: invalid HTTP method: it must be a token such as GET or POST",
        "error: header \"Authorization\" must contain only visible ASCII characters",
        "GET x-spaced=a b\tc",
    ]);
    // The secret in the rejected Authorization value must not be echoed anywhere in the output.
    assert!(!output.iter().any(|l| l.contains("cret")), "{output:?}");
}

#[test]
fn test_nonliteral_int32_to_uint8_still_rejected() {
    // A NON-literal Int32 value assigned to UInt8 is still a narrowing error: literal
    // context-typing must not loosen the numeric-compatibility rules for computed values.
    let err = run_expect_err(r#"import { print } from "std/io"
val x: Int32 = 100
val y: UInt8 = x
print("unreachable")
"#);
    assert!(
        err.contains("Expected type UInt8") || err.contains("UInt8"),
        "expected a narrowing type error, got:\n{}",
        err
    );
}

// ===========================================================================
// std/net — TCP sockets (Milestone 21, Layer 2)
//
// This exercises REAL loopback sockets. It is consolidated into a single test
// function so that all socket work runs single-threaded with deterministic
// ordering, and so that fixed high ports don't collide across parallel test
// threads. (The former UDP loopback test was removed — it required a UDP bind
// that is unavailable in sandboxed CI/dev environments.)
// ===========================================================================

#[test]
fn test_net_tcp_loopback_echo() {
    // Single-threaded TCP ordering: listen, connect (blocking — the kernel
    // completes the handshake into the listener backlog), then a blocking accept
    // immediately returns the pending connection. The server then reads the
    // client's bytes. After the client closes, the server's recv returns 0.
    let out = run(&r#"import { tcpListen, tcpAccept, tcpConnect, tcpRecv, tcpSend, tcpClose, TcpPeer } from "std/net"
import { print } from "std/io"
import { toString } from "std/string"

val port = PORT
val lis = tcpListen(port)
print("listening: ${toString(!(lis is Error))}")
val cli = tcpConnect("127.0.0.1", port)
print("connected: ${toString(!(cli is Error))}")
if lis is Error then
  print("(listen failed)")
else if cli is Error then
  print("(connect failed)")
else
  val listener = lis
  val client = cli
  val accepted = tcpAccept(listener)
  print("accepted: ${toString(accepted is TcpPeer)}")
  if accepted is TcpPeer then
    val server = accepted["fd"]
    val payload: UInt8[] = [76, 105, 110, 33]
    val sent = tcpSend(client, payload)
    print("sent: ${toString(sent)}")

    val buf: UInt8[] = [0, 0, 0, 0, 0, 0]
    val n = tcpRecv(server, buf)
    print("recv: ${toString(n)}")
    print("b0: ${toString(buf[0])}")
    print("b1: ${toString(buf[1])}")
    print("b2: ${toString(buf[2])}")
    print("b3: ${toString(buf[3])}")

    // Close the client; the server's next recv must return 0 (peer closed).
    val cc = tcpClose(client)
    val buf2: UInt8[] = [0, 0, 0, 0]
    val n2 = tcpRecv(server, buf2)
    print("recv-after-close: ${toString(n2)}")

    val sc = tcpClose(server)
    val lc = tcpClose(listener)
  else
    print("(accept failed)")
"#.replace("PORT", &free_tcp_port().to_string()));
    assert_eq!(
        out,
        vec![
            "listening: true",
            "connected: true",
            "accepted: true",
            "sent: 4",
            "recv: 4",
            "b0: 76",
            "b1: 105",
            "b2: 110",
            "b3: 33",
            "recv-after-close: 0",
        ]
    );
}

// Stage 5 (streams): the unified process-stdout source. `spawn` a child, wrap its piped stdout
// as a Stream<UInt8[]>, and `readText` the whole output through the stream layer.
#[test]
fn test_stream_process_stdout_source() {
    let out = run(r#"import { spawn } from "std/process"
import { stdoutStream } from "std/process"
import { readText } from "std/stream"
import { print } from "std/io"

val h = spawn("sh", ["-c", "printf 'line1\nline2\n'"])
if h is Error then
  print("(spawn failed)")
else
  val text = stdoutStream(h).readText()
  if text is Error then
    print("(read failed)")
  else
    print(text)
"#);
    assert_eq!(out, vec!["line1", "line2"]);
}

// Stage 5 (streams): the unified stdin source. Feed lines on stdin, read them back through a
// stdinStream → lines → for pipeline.
#[test]
fn test_stream_stdin_source() {
    let output = run_with_stdin(r#"import { stdinStream } from "std/io"
import { lines } from "std/stream"
import { for } from "std/iter"
import { print } from "std/io"

stdinStream().lines().for(line => print("got: ${line}"))
"#, "aaa\nbbb\nccc\n");
    let parts: Vec<&str> = output.lines().collect();
    assert_eq!(parts, vec!["got: aaa", "got: bbb", "got: ccc"]);
}

// Stage 5 (streams): the unified TCP source. Loopback connect, send bytes, close the client, and
// read the server side through a tcpStream → readText. The client close makes the server stream
// reach EOF, so readText returns the full payload.
#[test]
fn test_stream_tcp_source() {
    let out = run(&r#"import { tcpListen, tcpAccept, tcpConnect, tcpSend, tcpClose, tcpStream, TcpPeer } from "std/net"
import { readText } from "std/stream"
import { print } from "std/io"

val port = PORT
val lis = tcpListen(port)
val cli = tcpConnect("127.0.0.1", port)
if lis is Error then
  print("(listen failed)")
else if cli is Error then
  print("(connect failed)")
else
  val listener = lis
  val client = cli
  val accepted = tcpAccept(listener)
  if accepted is TcpPeer then
    val server = accepted["fd"]
    val payload: UInt8[] = [72, 105, 33]
    tcpSend(client, payload)
    tcpClose(client)
    val text = tcpStream(server).readText()
    print("got: ${text}")
    tcpClose(listener)
  else
    print("(accept failed)")
"#.replace("PORT", &free_tcp_port().to_string()));
    assert_eq!(out, vec!["got: Hi!"]);
}

#[test]
fn test_process_wait_exit_code() {
    // `sh -c 'exit 3'` exits with code 3.
    let out = run(r#"import { spawn, wait } from "std/process"
import { print } from "std/io"
import { toString } from "std/string"

val h = spawn("sh", ["-c", "exit 3"])
if h is Error then
  print("(spawn failed)")
else
  val code = wait(h)
  print("code: ${toString(code)}")
"#);
    assert_eq!(out, vec!["code: 3"]);
}

#[test]
fn test_process_exec_and_shell_batch() {
    // Batch API: exec collects status + full stdout into an ExecResult; shell runs
    // through /bin/sh; a non-zero exit is reported in `status`; cwd is non-empty.
    let out = run(r#"import { exec, shell, cwd } from "std/process"
import { contains } from "std/string"
import { print } from "std/io"
import { toString } from "std/string"

val r = exec("printf", ["Hello"])
print("exec status: ${toString(r["status"])}")
print("exec stdout: ${r["stdout"]}")

val r2 = shell("printf one; printf two")
print("shell stdout: ${r2["stdout"]}")

val r3 = exec("sh", ["-c", "exit 7"])
print("fail status: ${toString(r3["status"])}")

print("cwd ok: ${toString(contains(cwd(), "/"))}")
"#);
    assert_eq!(
        out,
        vec![
            "exec status: 0",
            "exec stdout: Hello",
            "shell stdout: onetwo",
            "fail status: 7",
            "cwd ok: true",
        ]
    );
}

#[test]
fn test_tty_rawmode_on_non_tty_returns_error() {
    // Under the test harness stdin is not a TTY, so tcgetattr fails and rawMode
    // must return an Error object (type == "error") rather than panicking. We
    // assert "error" (not crash) without depending on the exact message.
    let out = run(r#"import { rawMode } from "std/tty"
import { print } from "std/io"
import { toString } from "std/string"

val r = rawMode(true)
print("type: ${toString(r["type"])}")
"#);
    assert_eq!(out, vec!["type: error"]);
}

#[test]
fn test_time_sleep_micros() {
    // sleepMicros(500) should sleep ~0.5ms and then return; the program must run
    // to completion and print after the sleep. (waitSignal is not tested here as it
    // would block; see the lin-runtime signal.rs sigwait/raise unit test.)
    let out = run(r#"import { sleepMicros } from "std/time"
import { print } from "std/io"

sleepMicros(500)
print("done")
"#);
    assert_eq!(out, vec!["done"]);
}

// ---------------------------------------------------------------------------
// fromJson type-directed decode (ADR-028)
// ---------------------------------------------------------------------------

#[test]
fn test_from_json_decoding() {
    // Consolidated `fromJson` decoder behaviours. These were 15 separate one-build tests; each
    // compiles+links the whole stdlib, so they are merged into a single program — one build,
    // every original assertion preserved in order (one labelled output line per former test).
    // Shapes that were identical across the originals share the `Person = {name,age}` type;
    // distinct shapes keep their own named type. The match/`is`-arm idiom keeps its own test
    // below (different program shape + a non-deterministic message assertion).
    let out = run(r#"import { print } from "std/io"
import { fromJson } from "std/json"
type Person = { "name": String, "age": Int32 }
type Opt = { "name": String, "nick": String | Null }
type IntBox = { "n": Int32 }
type FloatT = Float64
type Addr = { "city": String }
type NestedPerson = { "name": String, "address": Addr }
type IntArr = Int32[]
type Pair = [String, Int32]
type Shape = { "k": String, "r": Float64 } | { "k": String, "w": Int32 }
type Tree = { "value": Int32, "children": Tree[] }

// object_success
val obj = Person.fromJson({ "name": "Bob", "age": 30 })
print(if obj["type"] == "error" then "ERR" else "${obj["name"]} ${obj["age"]}")

// direct_call_form: fromJson(T, j) equals T.fromJson(j)
val direct = fromJson(Person, { "name": "Zoe", "age": 9 })
print(if direct["type"] == "error" then "ERR" else "${direct["name"]} ${direct["age"]}")

// missing_required_field
val missing = Person.fromJson({ "name": "Bob" })
print(if missing["type"] == "error" then "ERR" else "OK")

// missing_nullable_field_ok
val nullable = Opt.fromJson({ "name": "Bob" })
print(if nullable["type"] == "error" then "ERR" else "OK ${nullable["name"]}")

// extra_field_ignored
val extra = Person.fromJson({ "name": "Bob", "age": 30, "extra": true })
print(if extra["type"] == "error" then "ERR" else "OK ${extra["name"]}")

// wrong_type
val wrong = Person.fromJson({ "name": "Bob", "age": "x" })
print(if wrong["type"] == "error" then "ERR ${wrong["path"]}" else "OK")

// int_range_reject: `3.14` is non-integral; `5000000000.0` is integral but exceeds Int32's
// range. (A bare suffixless integer literal like 5000000000 is truncated to Int32 by the lexer
// before it ever reaches the decoder — spec §21 — so the overflow case is expressed as a float.)
val rangeA = IntBox.fromJson({ "n": 3.14 })
val rangeB = IntBox.fromJson({ "n": 5000000000.0 })
print(if rangeA["type"] == "error" then "a ERR" else "a OK")
print(if rangeB["type"] == "error" then "b ERR" else "b OK")

// float_accepts_int
val flt = FloatT.fromJson(5)
print(if flt["type"] == "error" then "ERR" else "OK ${flt}")

// nested_object
val nestedOk = NestedPerson.fromJson({ "name": "A", "address": { "city": "NYC" } })
val nestedBad = NestedPerson.fromJson({ "name": "A", "address": { "city": 5 } })
print(if nestedOk["type"] == "error" then "ERR" else "OK ${nestedOk["address"]["city"]}")
print(if nestedBad["type"] == "error" then "ERR ${nestedBad["path"]}" else "OK")

// array
val arrBad = IntArr.fromJson([1, 2, "x"])
print(if arrBad["type"] == "error" then "ERR ${arrBad["path"]}" else "OK")

// fixed_array
val pairOk = Pair.fromJson(["a", 7])
val pairLen = Pair.fromJson(["a", 7, 9])
print(if pairOk["type"] == "error" then "ERR" else "OK ${pairOk[0]} ${pairOk[1]}")
print(if pairLen["type"] == "error" then "LEN_ERR" else "OK")

// union_variant: first structurally-matching variant wins (ADR-028)
val unionOk = Shape.fromJson({ "k": "circle", "r": 1.5 })
val unionNone = Shape.fromJson({ "k": "x", "z": 9 })
print(if unionOk["type"] == "error" then "ERR" else "OK ${unionOk["k"]}")
print(if unionNone["type"] == "error" then "NONE" else "OK")

// recursive_type: exercises the descriptor back-edge: a recursive type must terminate
val treeOk = Tree.fromJson({ "value": 1, "children": [{ "value": 2, "children": [] }] })
val treeBad = Tree.fromJson({ "value": 1, "children": [{ "value": "x", "children": [] }] })
print(if treeOk["type"] == "error" then "ERR" else "OK ${treeOk["children"][0]["value"]}")
print(if treeBad["type"] == "error" then "ERR ${treeBad["path"]}" else "OK")

// error_value_shape: a decode Error carries type/message/path
val errVal = Person.fromJson({ "name": "Bob", "age": "x" })
print("${errVal["type"]}")
print(if errVal["message"] == null then "NO_MSG" else "HAS_MSG")
print("${errVal["path"]}")

// is_error_discriminates: `is Error` (ADR-028) distinguishes a decode FAILURE from a
// successfully-decoded value: the Error object carries `"type": "error"`, a decoded Person does
// not. `is Error` desugars to the value-constrained object pattern `{ "type": "error", .. }`.
val good = Person.fromJson({ "name": "Ada", "age": 36 })
val bad = Person.fromJson({ "name": "Bob", "age": "old" })
print(if good is Error then "good:ERR" else "good:OK")
print(if bad is Error then "bad:ERR" else "bad:OK")
"#);
    assert_eq!(
        out,
        vec![
            "Bob 30",              // object_success
            "Zoe 9",               // direct_call_form
            "ERR",                 // missing_required_field
            "OK Bob",              // missing_nullable_field_ok
            "OK Bob",              // extra_field_ignored
            "ERR $.age",           // wrong_type
            "a ERR",               // int_range_reject (non-integral)
            "b ERR",               // int_range_reject (overflow)
            "OK 5.0",              // float_accepts_int
            "OK NYC",              // nested_object (ok)
            "ERR $.address.city",  // nested_object (bad)
            "ERR $[2]",            // array
            "OK a 7",              // fixed_array (ok)
            "LEN_ERR",             // fixed_array (wrong length)
            "OK circle",           // union_variant (ok)
            "NONE",                // union_variant (no match)
            "OK 2",                // recursive_type (ok)
            "ERR $.children[0].value", // recursive_type (bad)
            "error",               // error_value_shape (type)
            "HAS_MSG",             // error_value_shape (message)
            "$.age",               // error_value_shape (path)
            "good:OK",             // is_error_discriminates (good)
            "bad:ERR",             // is_error_discriminates (bad)
        ]
    );
}

#[test]
fn test_from_json_match_is_error_idiom() {
    // The idiom `match result | is Error => .. | is Person => ..`. As of ADR-029 the arm order
    // is no longer load-bearing (`is Person` checks required fields, so it does not match the
    // Error object), but the Error-first form remains valid. Exhaustiveness accepts `is Error`
    // as covering the Error variant of `Person | Error`.
    let out = run(r#"import { print } from "std/io"
import { fromJson } from "std/json"
type Person = { "name": String, "age": Int32 }
val describe = (r: Person | Error): Null =>
  match r
    is Error => print("err:${r["message"]}")
    is Person => print("ok:${r["name"]}")
val main = (): Null =>
  describe(Person.fromJson({ "name": "Ada", "age": 36 }))
  describe(Person.fromJson({ "name": "Bob", "age": "old" }))
main()
"#);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0], "ok:Ada");
    assert!(out[1].starts_with("err:"), "expected decode error, got {}", out[1]);
}

// Cast-hole closing (ADR-009): AnyVal -> concrete structured object is now a type error.

#[test]
fn test_json_to_concrete_now_errors() {
    // The TWO-STEP form: an AnyVal-typed identifier assigned to a structured concrete object is a
    // type error (ADR-030). NOTE: this form already worked before the headline fix — see
    // test_json_call_result_to_concrete_now_errors for the real call-result hazard.
    let err = run_expect_err(r#"type Person = { "name": String, "age": Int32 }
val j: AnyVal = { "name": "Bob", "age": 30 }
val p: Person = j
"#);
    assert!(
        err.contains("Person") || err.contains("4294967295") || (err.to_lowercase().contains("json") || err.to_lowercase().contains("anyval")),
        "expected a AnyVal->Person type error, got:\n{}",
        err
    );
}

#[test]
fn test_json_call_result_to_concrete_now_errors() {
    // HEADLINE case (ADR-009): the RHS is a *call* whose return type is AnyVal (here the stdlib
    // `readJson`), assigned to a structured concrete object. This must be a type error. Before
    // the fix this type-checked clean because the bidirectional `val` path propagated the
    // expected concrete type down and a zero/AnyVal-param function was misclassified as opaque,
    // freshening its AnyVal return into a permissive inference var.
    let err = run_expect_err(r#"import { readJson } from "std/fs"
type Person = { "name": String, "age": Int32 }
val p: Person = readJson("p.json")
"#);
    assert!(
        err.contains("Person") || err.contains("4294967295") || (err.to_lowercase().contains("json") || err.to_lowercase().contains("anyval")),
        "expected a AnyVal call-result -> Person type error, got:\n{}",
        err
    );
}

#[test]
fn test_json_local_call_result_to_concrete_now_errors() {
    // Same headline hazard with a LOCAL AnyVal-returning function (zero params). The opaque-
    // Function misclassification used to freshen its `AnyVal` return for zero-param functions,
    // letting `val p: Person = getJson()` slip through. Must now error.
    let err = run_expect_err(r#"type Person = { "name": String, "age": Int32 }
val getJson = (): AnyVal => { "name": "Bob", "age": 30 }
val p: Person = getJson()
"#);
    assert!(
        err.contains("Person") || err.contains("4294967295") || (err.to_lowercase().contains("json") || err.to_lowercase().contains("anyval")),
        "expected a local AnyVal call-result -> Person type error, got:\n{}",
        err
    );
}

#[test]
fn test_json_arg_to_concrete_param_errors() {
    // Passing an AnyVal value into a concrete structured-object parameter is rejected (ADR-009).
    let err = run_expect_err(r#"type Person = { "name": String, "age": Int32 }
val greet = (p: Person): String => p["name"]
val j: AnyVal = { "name": "Bob", "age": 30 }
val r = greet(j)
"#);
    assert!(
        err.contains("Person") || err.contains("4294967295") || (err.to_lowercase().contains("json") || err.to_lowercase().contains("anyval")),
        "expected a AnyVal-arg type error, got:\n{}",
        err
    );
}

#[test]
fn test_literal_type_wrong_tag_rejected() {
    // An object with a tag that matches no variant is a compile error naming the valid tags.
    let err = run_expect_err(r#"import { print } from "std/io"
type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }
val bad: Result<Int32, String> = { "type": "nope", "value": 1 }
print("x")
"#);
    assert!(err.contains("nope") || err.contains("success") || err.contains("failure"),
        "expected the wrong-tag error to mention the bad/valid tags, got:\n{}", err);
}

#[test]
fn test_from_json_strlit_rejects_wrong_tag() {
    // ADR-028: a wrong discriminant value is a decode error (was a silent mis-decode under the
    // old KIND_STRING placeholder), with a path-located message.
    let out = run(r#"import { print } from "std/io"
import { fromJson } from "std/json"
type Tagged = { "kind": "alpha", "n": Int32 }
val r = Tagged.fromJson({ "kind": "beta", "n": 1 })
match r
  is Error => print("err: ${r["message"]}")
  else => print("ok")
"#);
    assert_eq!(out.len(), 1);
    assert!(out[0].contains("alpha") && out[0].contains("beta"),
        "expected literal-mismatch message naming both tags, got: {}", out[0]);
}

#[test]
fn test_check_and_build_agree_on_import_dependent_case() {
    // The bad program: both `check` and `build` must reject it.
    let bad = r#"import { trim } from "std/string"
val x = trim(42)
"#;
    let (check_ok, _) = check_source(bad);
    let build_ok = build_succeeds(bad);
    assert!(!check_ok, "check should reject the bad program");
    assert!(!build_ok, "build should reject the bad program");
    assert_eq!(check_ok, build_ok, "check and build must agree (reject)");

    // The good program: both must accept it.
    let good = r#"import { trim } from "std/string"
import { print } from "std/io"
val x = trim("  hi  ")
print(x)
"#;
    let (check_ok, check_out) = check_source(good);
    let build_ok = build_succeeds(good);
    assert!(check_ok, "check should accept the good program:\n{}", check_out);
    assert!(build_ok, "build should accept the good program");
    assert_eq!(check_ok, build_ok, "check and build must agree (accept)");
}

#[test]
fn test_iter_stream_reduce_and_while_widen_to_error() {
    // reduce over a stream → `U | Error`; while over a stream → `Null | Error`. Assert the `| Error`
    // arm is present (accept the union annotation) and absent forms are rejected.
    // Each terminal consumes its stream (affine resource), so use TWO separate streams — a
    // single stream cannot feed both `reduce` and `while`.
    let ok_src = r#"import { stdinStream } from "std/io"
import { reduce, while } from "std/iter"
val s1: Stream = stdinStream()
val r: Int32 | Error = s1.reduce(0, (acc, x) => acc)
val s2: Stream = stdinStream()
val w: Null | Error = s2.while(x => true)
"#;
    let (ok, out) = check_source(ok_src);
    assert!(ok, "stream reduce/while should widen to `| Error`:\n{}", out);

    // reduce over a stream is `Int32 | Error`, so a bare `Int32` annotation must be rejected.
    let bad_src = r#"import { stdinStream } from "std/io"
import { reduce } from "std/iter"
val s: Stream = stdinStream()
val r: Int32 = s.reduce(0, (acc, x) => acc)
"#;
    let (ok, out) = check_source(bad_src);
    assert!(
        !ok,
        "stream reduce is `Int32 | Error`, must NOT satisfy a bare `Int32`:\n{}",
        out
    );
}

// -----------------------------------------------------------------------------
// std/iter unification — Stage 5: affine consume-check re-keyed off the DISPATCH FACT.
//
// The use-after-move check no longer keys on a hardcoded name allowlist; it consumes any
// DEFINITELY-stream argument passed to a call that ROUTES to a stream op (a std/iter combinator
// dispatched to a stream backend, or a std/stream stream-specific op). This mirrors the IR's
// `move_streamish_arg` (lin-ir/src/lower.rs) exactly, so the checker and IR cannot diverge. These
// adversarial programs reuse a stream AFTER it was moved and MUST be rejected; the positives reuse
// fresh pipeline values / arrays and MUST pass. `stdinStream()` gives a bare concrete `Stream`.
// -----------------------------------------------------------------------------

#[test]
fn test_stream_affine_lines_then_reuse_rejected() {
    // Control (was already caught): `lines` moves the stream; a later `collect` of the same
    // binding is a use-after-move.
    let src = r#"import { stdinStream } from "std/io"
import { lines, collect } from "std/stream"
val s: Stream = stdinStream()
val a: Stream = s.lines()
val b: AnyVal = s.collect()
"#;
    let (ok, out) = check_source(src);
    assert!(!ok, "lines-then-reuse must be rejected:\n{}", out);
    assert!(
        out.contains("used after it was consumed"),
        "rejection should be the affine use-after-move error:\n{}",
        out
    );
}

#[test]
fn test_stream_affine_linesmax_then_reuse_rejected() {
    // HOLE #1 (was wrongly accepted): `linesMax` was absent from the old allowlist, so the checker
    // permitted a later `collect` while the IR moved the stream into `linesMax`.
    let src = r#"import { stdinStream } from "std/io"
import { linesMax, collect } from "std/stream"
val s: Stream = stdinStream()
val a: Stream = s.linesMax(1024)
val b: AnyVal = s.collect()
"#;
    let (ok, out) = check_source(src);
    assert!(!ok, "linesMax-then-reuse must be rejected:\n{}", out);
    assert!(
        out.contains("used after it was consumed"),
        "rejection should be the affine use-after-move error:\n{}",
        out
    );
}

#[test]
fn test_stream_affine_close_then_reuse_rejected() {
    // HOLE #3: `close` ENDS the stream's life (releases the box); a later use is meaningless and
    // a use-after-free. `close` was absent from the old allowlist (there are NO borrow ops).
    let src = r#"import { stdinStream } from "std/io"
import { close, collect } from "std/stream"
val s: Stream = stdinStream()
val unit: Null = s.close()
val c: AnyVal = s.collect()
"#;
    let (ok, out) = check_source(src);
    assert!(!ok, "close-then-reuse must be rejected:\n{}", out);
    assert!(
        out.contains("used after it was consumed"),
        "rejection should be the affine use-after-move error:\n{}",
        out
    );
}

#[test]
fn test_json_reporter_ndjson_contract() {
    let fixture = write_test_fixture(TWO_TEST_FIXTURE);
    let (success, lines) = run_test_json(&fixture, &[]);
    let _ = fs::remove_file(&fixture);

    // A file with a failing test exits non-zero.
    assert!(!success, "fixture with a failing test should exit non-zero");

    // Every non-empty stdout line must be valid JSON (the core contract guard).
    let records: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("invalid JSON line {:?}: {}", l, e)))
        .collect();

    // First line is the schema meta record.
    assert_eq!(
        records[0],
        serde_json::json!({"event": "meta", "schema": 2}),
        "first NDJSON line must be the meta/schema record"
    );

    // A passing `test` record exists.
    let has_pass = records.iter().any(|r| {
        r["event"] == "test" && r["status"] == "pass" && r["name"] == "passing test"
    });
    assert!(has_pass, "expected a pass test record; got:\n{:?}", records);

    // A failing `test` record exists with a diff message.
    let fail_rec = records.iter().find(|r| {
        r["event"] == "test" && r["status"] == "fail" && r["name"] == "failing test"
    });
    let fail_rec = fail_rec.unwrap_or_else(|| panic!("expected a fail test record; got:\n{:?}", records));
    let msg = fail_rec["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("expected") && msg.contains("actual"),
        "fail message should contain expected/actual diff; got {:?}",
        msg
    );

    // A `file` record with the right (fail) status.
    let has_file_fail = records.iter().any(|r| r["event"] == "file" && r["status"] == "fail");
    assert!(has_file_fail, "expected a file record with status fail; got:\n{:?}", records);
}

#[test]
fn test_json_reporter_forwards_user_print() {
    let fixture = write_test_fixture(PRINT_FIXTURE);
    let (_success, lines) = run_test_json(&fixture, &[]);
    let _ = fs::remove_file(&fixture);

    let records: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("invalid JSON line {:?}: {}", l, e)))
        .collect();

    // Meta record carries schema 2.
    assert_eq!(
        records[0],
        serde_json::json!({"event": "meta", "schema": 2}),
        "meta record must report schema 2"
    );

    // The user's print output is forwarded as an `output` record containing the printed text.
    let out_rec = records
        .iter()
        .find(|r| r["event"] == "output")
        .unwrap_or_else(|| panic!("expected an output record; got:\n{:?}", records));
    let text = out_rec["text"].as_str().unwrap_or("");
    assert!(
        text.contains("hello from test"),
        "output record should carry the printed text; got {:?}",
        text
    );
    // It must NOT leak any `##LINTEST##` runner line into the output blob.
    assert!(
        !text.contains("##LINTEST##"),
        "output record must exclude runner records; got {:?}",
        text
    );
}

#[test]
fn test_json_reporter_filter_test() {
    let fixture = write_test_fixture(TWO_TEST_FIXTURE);
    // Select ONLY the passing test by exact name. The unselected "failing test" must be
    // skipped (no record) AND must not cause a non-zero exit.
    let (success, lines) = run_test_json(&fixture, &["--filter-test", "passing test"]);
    let _ = fs::remove_file(&fixture);

    let records: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("invalid JSON line {:?}: {}", l, e)))
        .collect();

    // The selected test's record appears.
    let test_recs: Vec<&serde_json::Value> = records.iter().filter(|r| r["event"] == "test").collect();
    assert_eq!(test_recs.len(), 1, "exactly one test record expected; got:\n{:?}", records);
    assert_eq!(test_recs[0]["name"], "passing test");
    assert_eq!(test_recs[0]["status"], "pass");

    // The unselected (deliberately failing) test produced NO record...
    let has_failing = records.iter().any(|r| r["event"] == "test" && r["name"] == "failing test");
    assert!(!has_failing, "unselected test must not emit a record; got:\n{:?}", records);

    // ...and skipping it means the run does NOT fail.
    assert!(success, "filtered run with only a passing test must exit zero");
    let file_rec = records.iter().find(|r| r["event"] == "file").expect("expected a file record");
    assert_eq!(file_rec["status"], "pass", "file status should be pass when the only failing test is skipped");
}

#[test]
fn test_runtime_fault_fails_only_the_running_test() {
    let fixture = write_test_fixture(&format!(
        "import {{ length }} from \"std/array\"\n{}",
        FAULTING_FIXTURE
    ));
    let ws = workspace_root();
    let out = lin_cmd()
        .args(["test", fixture.to_str().unwrap(), "--reporter", "json"])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin test - run `cargo build -p lin` first");
    let _ = fs::remove_file(&fixture);
    assert!(!out.status.success(), "a faulting test must fail the file");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let records: Vec<serde_json::Value> = stdout
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let status_of = |name: &str| {
        records
            .iter()
            .find(|r| r["event"] == "test" && r["name"] == name)
            .map(|r| r["status"].as_str().unwrap_or("").to_string())
    };
    assert_eq!(status_of("before fault").as_deref(), Some("pass"), "{}", stdout);
    assert_eq!(status_of("faulting test").as_deref(), Some("fail"), "{}", stdout);
    assert_eq!(status_of("after fault").as_deref(), Some("pass"), "{}", stdout);
    assert!(
        stdout.contains("array index") && stdout.contains("out of bounds"),
        "the fault message must be reported; got:\n{}",
        stdout
    );
}

#[test]
fn test_timeout_names_the_hung_test_human_reporter() {
    use std::time::{Duration, Instant};
    let fixture = write_test_fixture(HANGING_FIXTURE);
    let ws = workspace_root();
    let started = Instant::now();
    let out = lin_cmd()
        .args(["test", fixture.to_str().unwrap(), "--timeout", "1"])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin test - run `cargo build -p lin` first");
    let elapsed = started.elapsed();
    let _ = fs::remove_file(&fixture);

    assert!(!out.status.success(), "a timing-out file must exit non-zero");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("TIMEOUT"), "expected a TIMEOUT line; got:\n{}", stderr);
    assert!(
        stderr.contains("timed out during test: \"hangs forever\""),
        "the TIMEOUT report must name the hung test; got:\n{}",
        stderr
    );
    // The runner records are machine chatter - human mode must not dump them.
    assert!(
        !stderr.contains("##LINTEST##"),
        "human output must not leak runner marker lines; got:\n{}",
        stderr
    );
    // The parent must not block waiting on the killed child: the whole invocation returns shortly
    // after the 1s timeout (the bulk of the remaining time is the compile, which happens first).
    // NOTE: we deliberately do NOT assert "no stray process" - there is no portable way to observe
    // another process's liveness from a test without shelling out to `ps`, and any such check
    // would be racy. `kill()` + `wait()` in `run_binary` is what reaps it.
    assert!(
        elapsed < Duration::from_secs(120),
        "lin test should return promptly after killing the child; took {:?}",
        elapsed
    );
}

#[test]
fn test_timeout_names_the_hung_test_json_reporter() {
    let fixture = write_test_fixture(HANGING_FIXTURE);
    let (success, lines) = run_test_json(&fixture, &["--timeout", "1"]);
    let _ = fs::remove_file(&fixture);

    assert!(!success, "a timing-out file must exit non-zero");
    let records: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("invalid JSON line {:?}: {}", l, e)))
        .collect();

    let file_rec = records
        .iter()
        .find(|r| r["event"] == "file")
        .unwrap_or_else(|| panic!("expected a file record; got:\n{:?}", records));
    assert_eq!(file_rec["status"], "timeout");
    assert!(
        file_rec["message"].as_str().unwrap_or("").contains("during test \"hangs forever\""),
        "the timeout file record must name the hung test; got:\n{:?}",
        file_rec
    );

    // `start` markers are runner records, not results: they must not become `test` records
    // (which would show up as nameless/statusless entries in the Test Explorer)...
    for r in records.iter().filter(|r| r["event"] == "test") {
        assert!(
            r["status"] == "pass" || r["status"] == "fail",
            "every emitted test record must carry a real status; got:\n{:?}",
            r
        );
    }
    // ...nor leak into the user-output record.
    for r in records.iter().filter(|r| r["event"] == "output") {
        assert!(
            !r["text"].as_str().unwrap_or("").contains("##LINTEST##"),
            "output record must exclude runner records; got:\n{:?}",
            r
        );
    }
}

#[test]
fn test_background_process_holding_pipes_does_not_stall_runner() {
    let fixture = write_test_fixture(ORPHAN_PIPE_FIXTURE);
    let ws = workspace_root();
    let out = lin_cmd()
        .args(["test", fixture.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin test - run `cargo build -p lin` first");
    let _ = fs::remove_file(&fixture);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "fixture should pass; got:\n{}", stderr);

    // Assert on the duration the runner itself reports. That number is measured around
    // `run_binary` ONLY, so it excludes the (load-sensitive) compile phase and isolates exactly
    // the thing under test. Pre-fix it read 5.00s — the sleeper's whole lifetime; post-fix it is
    // the binary's own runtime plus at most the ~300ms reader grace (measured: 0.33s).
    let pass_line = stderr
        .lines()
        .find(|l| l.starts_with("PASS"))
        .unwrap_or_else(|| panic!("expected a PASS line in:\n{}", stderr));
    let secs = parse_reported_secs(pass_line)
        .unwrap_or_else(|| panic!("could not parse a duration from {:?}", pass_line));

    assert!(
        secs < 3.0,
        "a spawned background process must not hold the runner hostage: run phase took {:.2}s \
         (expected well under the 5s sleeper's lifetime); full output:\n{}",
        secs,
        stderr
    );
}

#[test]
fn test_if_json_branch_vs_concrete_branch_not_collapsed_to_concrete() {
    // The non-tail-recursive minimal form of the same `infer_if` mistyping bug: a plain `if`
    // whose then-branch is `AnyVal` and else-branch is a concrete heap type. The merge must be
    // `AnyVal`, not the concrete type — otherwise lowering boxes the AnyVal branch with the concrete
    // representation and corrupts it on read.
    let out = run(r#"
import { print } from "std/io"

val mkErr = (msg: String): AnyVal => { "type": "error", "message": msg }

val pick = (rows: String[][], state: Int64): AnyVal =>
  return if state == 1 then mkErr("x") else rows

print("${pick([["a"]], 1)}")
print("${pick([["a"]], 0)}")
"#);
    assert_eq!(
        out,
        vec![
            // Phase 2: open objects use LinMap (hash-ordered keys → alphabetical in toString).
            r#"{"type": "error", "message": "x"}"#.to_string(),
            r#"[["a"]]"#.to_string(),
        ]
    );
}

#[test]
fn test_if_branch_calling_json_function_not_mistyped_as_other_branch() {
    // ROOT: calling a value typed `(AnyVal) => AnyVal` (or the bare opaque `Function` annotation)
    // returned a FRESH, never-constrained inference TypeVar instead of `AnyVal`. Both the opaque
    // `Function` and a concrete `(AnyVal) => AnyVal` resolve to the structurally-identical
    // `func([TypeVar(MAX)], TypeVar(MAX))`, so the call-site `is_opaque` heuristic misclassified
    // the concrete signature and freshened its return into a dangling var. Nothing ever solves that
    // var, so an `if` whose then-branch is `jsonFn(x)` (typed `?T`) and whose else-branch is a
    // concrete `Bool` collapsed the merge onto `Bool` via `types_compatible` (an unconstrained
    // TypeVar is vacuously compatible with everything). Codegen then unboxed the AnyVal branch's value
    // AS a raw Bool — a NULL-pointer dereference when that value is `null` (`onRow` returns `null`).
    // Fix: an opaque/AnyVal-function call yields the dynamic top type `AnyVal`, which is concrete, so
    // the merge stays `AnyVal` and each branch boxes into its own correct representation.
    //
    // This is the minimal closure-free form. The then-branch (the AnyVal call returning `null`) is
    // forced taken; on the buggy build this null-derefs in `lin_unbox_bool`.
    let out = run(r#"
import { print } from "std/io"
val onRow = (row: AnyVal): AnyVal => null
var hd = true
val x = if hd then
    onRow([1])
  else
    hd = false
print("${x}")
"#);
    assert_eq!(out, vec!["null".to_string()]);
}

#[test]
fn test_cli_args_read_in_compiled_binary() {
    // Regression: a compiled `lin build` binary can read its command-line arguments
    // via std/io.args(). args() excludes argv[0] and returns the user args in order.
    let src = r#"
import { args, print } from "std/io"
import { for } from "std/iter"
import { length } from "std/array"
import { toString } from "std/string"
val a = args()
print("count=${toString(length(a))}")
a.for(x => print(x))
"#;
    let out = run_with_args(src, &["alpha", "beta", "gamma"]);
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        vec!["count=3", "alpha", "beta", "gamma"]
    );
}

#[test]
fn test_cli_args_empty_when_none_passed() {
    let src = r#"
import { args, print } from "std/io"
import { length } from "std/array"
import { toString } from "std/string"
print("count=${toString(length(args()))}")
"#;
    let out = run_with_args(src, &[]);
    assert_eq!(out, "count=0");
}

#[test]
fn test_coalesce_empty_literal_refines_to_stripped_type() {
    // `m[k] ?? {}` where m's value type is itself a map/record should refine `{}` to that value
    // type, not produce a `ValueType | {}` union. Regression for the case where `infer_coalesce`
    // inferred the right operand with no expected type.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

// Nested map: { String: { UInt32: Boolean } } — the exact pattern from the original bug.
// dates[key] is { UInt32: Boolean } | Null; `?? {}` must refine to { UInt32: Boolean }.
var dates: { String: { UInt32: Boolean } } = {}
dates["svc1"][1u32] = true
val entry: { UInt32: Boolean } = dates["missing"] ?? {}
print(toString(entry[1u32] ?? false))

// { String: Int32[] } — empty-array default refines to Int32[].
var lists: { String: Int32[] } = {}
val xs: Int32[] = lists["k"] ?? []
print(toString(length(xs)))
"#);
    assert_eq!(output, vec!["false", "0"]);
}

// TarEntry entries/header/body composable adapter end-to-end tests.
// Fixtures live at stdlib/fixtures/sample.tar (3 entries: alpha.txt/17B, bravo.txt/31B, large.txt/4390B).

// entries() lists all entry names via header(); body() is drained inline.
#[test]
fn test_tar_entries_header_body_drain() {
    let tar = workspace_root().join("stdlib/fixtures/sample.tar");
    let tar_path = tar.to_str().unwrap();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, drain }} from "std/stream"
import {{ entries, header, body }} from "std/archive"
import {{ for }} from "std/iter"
import {{ push, length }} from "std/array"
import {{ toString }} from "std/string"

val names: String[] = []
readStream("{tar_path}")
  .entries()
  .for(e =>
    names.push(e.header()["name"])
    return e.body().drain()
  )
print(toString(length(names)))
print(names[0])
print(names[1])
print(names[2])
"#));
    assert_eq!(output, vec!["3", "alpha.txt", "bravo.txt", "large.txt"]);
}

// entries() with bodies auto-skipped (header-only scan).
#[test]
fn test_tar_entries_header_only_auto_skip() {
    let tar = workspace_root().join("stdlib/fixtures/sample.tar");
    let tar_path = tar.to_str().unwrap();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, drain }} from "std/stream"
import {{ entries, header }} from "std/archive"
import {{ for }} from "std/iter"
import {{ push, length }} from "std/array"
import {{ toString }} from "std/string"

val names: String[] = []
readStream("{tar_path}")
  .entries()
  .for(e =>
    names.push(e.header()["name"])
  )
print(toString(length(names)))
print(names[0])
"#));
    assert_eq!(output, vec!["3", "alpha.txt"]);
}

// body() returns the correct bytes via readText.
#[test]
fn test_tar_entries_body_readtext() {
    let tar = workspace_root().join("stdlib/fixtures/sample.tar");
    let tar_path = tar.to_str().unwrap();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, readText, drain }} from "std/stream"
import {{ entries, header, body }} from "std/archive"
import {{ for }} from "std/iter"
import {{ toString }} from "std/string"

readStream("{tar_path}")
  .entries()
  .for(e =>
    val h = e.header()
    return if h["name"] == "alpha.txt" then
      val raw = e.body().readText()
      val text = match raw
        is Error => "err"
        else => raw
      print(text)
    else
      e.body().drain()
  )
"#));
    // alpha.txt has content "hello from alpha\n" — print trims trailing newline
    assert_eq!(output, vec!["hello from alpha"]);
}

// entries() correctly reports header size in Int64.
#[test]
fn test_tar_entries_header_size() {
    let tar = workspace_root().join("stdlib/fixtures/sample.tar");
    let tar_path = tar.to_str().unwrap();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream }} from "std/stream"
import {{ entries, header }} from "std/archive"
import {{ for }} from "std/iter"
import {{ toString }} from "std/string"

readStream("{tar_path}")
  .entries()
  .for(e =>
    val h = e.header()
    print("${{h["name"]}}:${{toString(h["size"])}}")
  )
"#));
    assert_eq!(output, vec!["alpha.txt:17", "bravo.txt:31", "large.txt:4390"]);
}

// TarEntry handles can be stored in variables and used after the stream step. This verifies that
// TarEntry is refcounted (not affine) — a handle held across a stream step stays usable for
// header reads (though body would be expired at that point).
#[test]
fn test_tar_entry_stored_in_variable() {
    let tar = workspace_root().join("stdlib/fixtures/sample.tar");
    let tar_path = tar.to_str().unwrap();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, drain }} from "std/stream"
import {{ entries, header, body }} from "std/archive"
import {{ for }} from "std/iter"
import {{ push, length }} from "std/array"
import {{ toString }} from "std/string"

// TarEntry is refcounted: store headers from all entries in a var array.
// (Bodies are drained inline; header reads after the loop are still valid.)
val headers: AnyVal[] = []
readStream("{tar_path}")
  .entries()
  .for(e =>
    headers.push(e.header()["name"])
    return e.body().drain()
  )
print(toString(length(headers)))
print(headers[0])
"#));
    assert_eq!(output, vec!["3", "alpha.txt"]);
}

// ADR-017 + ADR-012: a genuinely uninferrable empty literal in a call argument must point the
// caret AT the `{}` / `[]` and emit the annotation-required message, not a misleading
// "Expected type X, got {}" at the enclosing call span.
#[test]
fn test_empty_literal_arg_uninferrable_points_at_literal() {
    let err = run_expect_err(r#"import { print } from "std/io"
val add = (x: Int32, y: Int32): Int32 => x + y
val result = add({}, 1)
print("unreachable")
"#);
    assert!(
        err.contains("cannot infer the value type of an empty map/object literal"),
        "expected the ADR-012 annotation-required diagnostic at the `{{}}` site, got: {err}"
    );
}

#[cfg(unix)]
#[test]
fn bundled_toolchain_runs_stdlib_suites() {
    let Some(tc) = bundled_toolchain_dir() else { return };
    let poison = poisoned_cc_path_dir("stdlib");
    let mut path = std::ffi::OsString::from(poison.as_os_str());
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    // Runtime-heavy suites: strings/arrays/objects/iterators, JSON/YAML/regex/templates (big Rust
    // deps), fs/process/env (syscalls through musl), threads, crypto, compression, ffi memory.
    let suites = [
        "string", "array", "object", "iter", "number", "math", "json", "yaml", "regex", "template",
        "fs", "path", "process", "env", "async", "crypto", "compress", "archive", "bignum",
        "decimal", "datetime", "time", "encoding", "bytes", "csv", "jq", "ffi", "random", "stream",
    ];
    let files: Vec<String> = suites.iter().map(|s| format!("stdlib/{}.test.lin", s)).collect();
    let out = bundled_lin_cmd(&tc, &path, true)
        .arg("test")
        .args(&files)
        .current_dir(workspace_root())
        .output()
        .unwrap();
    let invoked = poison.join("invoked").exists();
    let _ = fs::remove_dir_all(&poison);
    assert!(
        out.status.success(),
        "stdlib suites failed with the bundled toolchain:\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!invoked, "a system C compiler/linker was invoked despite LIN_LINKER=bundled");
}

#[test]
fn test_val_fn_annotation_incompatible_literals_are_clean_errors() {
    for src in [
        // return String vs Int32 (inferred and declared)
        "val f: (Int32) => Int32 = (x) => \"s\"\n",
        "val s: (Int32) => Int32 = (x: Int32): String => \"a\"\n",
        // narrower annotated return than the literal's
        "val n: (Int8) => Int8 = (x: Int32): Int32 => x\n",
        // literal parameter narrower than / unrelated to the annotated one
        "val e: (Int32) => Boolean = (n: UInt8) => true\n",
        "val e: (Int32) => Int32 = (x: String): Int32 => 1\n",
        // more parameters than the annotation (callers could never supply them)
        "val g: (Int32) => Int32 = (x: Int32, y: Int32 = 1): Int32 => x + y\n",
        "val g: (Int32) => Int32 = (x: Int32, y: Int32): Int32 => x + y\n",
        // default value under a different annotated parameter type
        "val g: (Int32) => Int32 = (x: Int64 = 1) => 0\n",
        // generic literal under a concrete annotation
        "val f: (Int32) => Int32 = <T>(a: T): String => \"s\"\n",
    ] {
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\n{}print(1)\n", src));
        assert!(!err.contains("panicked"), "crash instead of a clean error for:\n{}\n{}", src, err);
        assert!(!err.contains("codegen error"), "codegen error instead of a type error for:\n{}\n{}", src, err);
        assert!(!err.is_empty(), "expected a type error for:\n{}", src);
    }
}

#[test]
fn test_anyval_container_target_containing_anyval_still_allowed() {
    // ADR-009: a target that itself mentions AnyVal (union / alias) is not "concrete".
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Blob = AnyVal
val a: AnyVal[] = ["s"]
val u: (AnyVal | Null)[] = a
val b: Blob[] = a
val m: { String: AnyVal } = { "q": "s" }
val e: { String: AnyVal | Error } = m
print(toString(u))
print(toString(b))
print(toString(e))
"#);
    assert_eq!(output, vec![r#"["s"]"#, r#"["s"]"#, r#"{"q": "s"}"#]);
}

#[test]
fn nested_self_call_not_tail_match_scrutinee_guard_and_fromjson() {
    let out = run(r#"import { print } from "std/io"
val p = (n: Int32): Int32 => if n == 0 then 0 else match p(n - 1)
  is 0 => 1
  else => 2
print(p(1))
print(p(2))
val gd = (n: Int32): Int32 => if n == 0 then 0 else match n
  is Int32 when gd(n - 1) == 0 => 10
  else => 20
print(gd(1))
print(gd(2))
type T = { "a": Int32 }
val fj = (n: Int32): AnyVal => if n == 0 then { "a": 7 } else fromJson(T, fj(n - 1))
print(fj(2))
val fj2 = (n: Int32): AnyVal => if n == 0 then { "a": 7 } else T.fromJson(fj2(n - 1))
print(fj2(2))
"#);
    assert_eq!(out, vec!["1", "2", "10", "20", r#"{"a": 7}"#, r#"{"a": 7}"#]);
}

#[test]
fn test_anyval_literal_regressions_compile_and_run_as_before() {
    // Review of the checker-level attempt at #154: none of these may change. (Thunk literals bound to a user
    // `AnyVal` are now rejected, #473; the stdlib's own `parallel` AnyVal parameter still takes them.) `parallel` still runs, an opaque `Function` callee
    // still reads its `Int32[]` argument flat, and `[1, 2.5]` keeps its unified Float64 values.
    let output = run(r#"import { print } from "std/io"
import { length } from "std/array"
import { toString } from "std/string"
import { parallel, async, await } from "std/async"
val tk = [() => 10, () => 20]
print(toString(parallel(tk)))
val ps = [async(() => 7)]
print(toString(await(ps[0])))
val apply = (f: Function): Int32 => f([4, 5, 6])
print(apply((xs: Int32[]) => xs[2]))
val mixed = [1, 2.5]
print(mixed)
val mx: AnyVal = [1, 2.5]
print(mx)
"#);
    assert_eq!(output, vec!["[10, 20]", "7", "6", "[1.0, 2.5]", "[1.0, 2.5]"]);
}

#[test]
fn test_reduce_anyval_param_identity_is_not_double_freed() {
    // Review of #199: the accumulator param's repr (AnyVal) differs from the Map acc type, so the
    // coerce back is a +0 unbox of the same pointer; the old accumulator must not be released.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { reduce, for, range } from "std/iter"

var n = 0
range(0, 50).for(i =>
  val m = [1, 2, 3].reduce({}, (acc, k) => acc)
  n = n + 1
)
print(n)
"#);
    assert_eq!(output, vec!["50"]);
}

/// #244: the expected result type seeds a generic call's type parameters through a nested literal argument.
#[test]
fn test_from_entries_literal_takes_expected_value_type() {
    let out = run(r#"import { print } from "std/io"
import { fromEntries } from "std/object"
val v1: { String: Int64 } = fromEntries([["k", 1]])
val v2: { String: Float64 } = fromEntries([["k", 1]])
print(v1)
print(v2)
"#);
    assert_eq!(out, vec![r#"{"k": 1}"#, r#"{"k": 1.0}"#]);
}

#[test]
fn test_literal_compare_fallback_operand_shapes_balance() {
    // #677 review: a literal compared against sum-node / nullable-record / plain-string operands and
    // at several sites in different branches keeps one box per literal, freed on every path.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type A = { "kind": "a", "n": Int32 }
type B = { "kind": "b", "s": String }
type Sum = A | B
type Rec = { "type": "x", "v": Int32 }
val sumKind = (v: Sum): String =>
  return match v
    is { "kind": "a" } => "a"
    is { "kind": "b" } => "b"
val nullableKind = (r: Rec | Null): String =>
  return match r
    is { "type": "x" } => "x"
    else => "none"
val branchy = (c: Boolean, v: AnyVal): Int32 =>
  return if c then
    match v
      is { "type": "error" } => 1
      else => 2
  else
    match v
      is { "type": "error" } => 3
      else => 4
val plain = (s: String, t: String | Null): Int32 =>
  return (if s == "error" then 1 else 0) + (if t == "error" then 10 else 0) + (if t != "error" then 100 else 0)
var t = 0
range(0, 200000).for(i =>
  val sv: Sum = if i % 2 == 0 then { "kind": "a", "n": i } else { "kind": "b", "s": "q" }
  if sumKind(sv) == "a" then t = t + 1
  val r: Rec | Null = if i % 3 == 0 then null else { "type": "x", "v": i }
  if nullableKind(r) == "x" then t = t + 1
  val e: AnyVal = if i % 5 == 0 then { "type": "error" } else { "type": "ok" }
  t = t + branchy(i % 2 == 0, e)
  t = t + plain(if i % 4 == 0 then "error" else "fine", if i % 6 == 0 then null else if i % 2 == 0 then "error" else "z")
)
print(t)
print(branchy(true, { "type": "error" }))
print(branchy(false, { "type": "error" }))
print(branchy(true, null))
print(nullableKind(null))
print(plain("error", null))
"#);
    assert_eq!(output, vec!["14843393", "1", "3", "2", "none", "101"]);
}

/// A scalar-accumulator `reduce` whose body returns the (boxed) element: the element box is released
/// once, after the body result is unboxed.
#[test]
fn test_scalar_reduce_returning_the_element_box() {
    let out = run(r##"import { print } from "std/io"
import { reduce } from "std/iter"

val xs: AnyVal[] = [1000000, 2000000]
val r: Int32 = xs.reduce(0, (acc: Int32, x) => match x
  is Int32 => x
  else => acc)
print(r)
val r2: Int32 = xs.reduce(0, (acc: Int32, x) => match x
  is Int32 => x
  else => acc)
print(r2)
"##);
    assert_eq!(out, vec!["2000000", "2000000"]);
}

#[test]
fn test_from_json_missing_target_type_is_a_checker_error() {
    let out = run_expect_err(
        "import { print } from \"std/io\"\nimport { fromJson } from \"std/json\"\nprint(\"${fromJson(\"1\")}\")\n",
    );
    assert!(out.contains("Too few arguments: expected at least 2, got 1"), "got: {out}");
}

#[test]
fn test_debug_build_calls_to_inlinable_helpers_have_dbg_location() {
    // `lin_get_tag` / `lin_unbox_*` are module-local `alwaysinline` definitions, and LLVM's verifier
    // rejects a call to an inlinable function from a function with a DISubprogram unless the call
    // has a `!dbg`. Unboxes in a function/closure prologue (before the first spanned instruction)
    // used to carry none under `--debug`; a function-level fallback location now covers them.
    // Also covers the TCO entry allocas, which used to inherit the previous function's location.
    let progs: [(&str, &str); 3] = [
        (
            r#"import { print } from "std/io"
val mk = (n: Int32 | Null) =>
  return () => if n == null then 0 else n + 1
print(mk(4)())
print(mk(null)())
"#,
            "5\n0\n",
        ),
        (
            r#"import { print } from "std/io"
val f = (a: Int32 | String, b: Float64 | Null): Int32 =>
  val x = if a is Int32 then a else 1
  return if b == null then x else x + 1
print(f(3, null))
print(f("s", 2.5))
"#,
            "3\n2\n",
        ),
        (
            r#"import { print } from "std/io"
val sumTo = (n: Int32, acc: Int32): Int32 => if n == 0 then acc else sumTo(n - 1, acc + n)
print(sumTo(10, 0))
"#,
            "55\n",
        ),
    ];
    let ws = workspace_root();
    for (src, expected) in progs {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let src_path = ws.join(format!("target/lin_test_{}.lin", id));
        let bin_path = ws.join(format!("target/lin_test_{}", id));
        fs::write(&src_path, src).unwrap();
        let compile = lin_cmd()
            .args(["build", "--debug", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary — run `cargo build -p lin` first");
        let _ = fs::remove_file(&src_path);
        assert!(compile.status.success(), "debug build failed for:\n{src}\nstderr: {}", String::from_utf8_lossy(&compile.stderr));
        let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
        let _ = fs::remove_file(&bin_path);
        assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{src}");

    }
}

// ADR-010: the narrowed literal type is still checked — a non-member literal is rejected, and the
// un-narrowed else branch keeps `String`.
#[test]
fn test_is_literal_narrowing_still_rejects() {
    let err = run_expect_err(r#"
type StopId = "r" | "o"
val f = (c: String): StopId =>
  return if c is StopId then c else "x"
"#);
    assert!(err.contains("Expected type"), "{err}");
    let err = run_expect_err(r#"
type StopId = "r" | "o"
val f = (c: String): StopId | Null =>
  return if c is StopId then null else c
"#);
    assert!(err.contains("String"), "{err}");
    let err = run_expect_err(r#"
val f = (c: String): "r" =>
  return match c
    is "o" => c
    else => "r"
"#);
    assert!(err.contains("Expected"), "{err}");
}

#[test]
fn test_literal_in_branch_rejects_non_member() {
    let err = run_expect_err(r#"
type StopId = "r" | "o"
val f = (c: String): StopId | Null => if c == "r" then "x" else null
"#);
    assert!(err.contains("Expected type"), "{err}");
    let err = run_expect_err(r#"
type StopId = "r" | "o"
val f = (c: String): StopId | Null =>
  return match c
    is "r" => "q"
    else => null
"#);
    assert!(err.contains("Expected type"), "{err}");
}

// ADR-040: `is Worker` / `is ThreadPool` are real runtime tests that tell the handle kinds apart.
#[test]
fn test_is_opaque_handle_kinds_at_runtime() {
    let output = run(r#"import { print } from "std/io"
import { worker, close, threadPool, Worker, ThreadPool } from "std/async"

val isW = (x: Worker<String, String> | ThreadPool): Boolean => x is Worker
val isP = (x: Worker<String, String> | ThreadPool): Boolean => x is ThreadPool
val isWorkerOrStr = (x: Worker<String, String> | String): Boolean => x is Worker
val kind = (x: Worker<String, String> | String): String =>
  return match x
    is Worker => "worker"
    is String => "string"

val w = worker((m: String): String => m, (): Null => null)
val p = threadPool(1)
print("${isW(w)} ${isW(p)} ${isP(w)} ${isP(p)}")
print("${isWorkerOrStr(w)} ${isWorkerOrStr("s")}")
print(kind(w))
print(kind("s"))
close(w)
"#);
    assert_eq!(output, vec!["true false false true", "true false", "worker", "string"]);
}

/// #468 / #473: a function LITERAL bound to an `AnyVal` is rejected, as a named function already is. Called back through
/// the `AnyVal` its arguments are never checked against the signature: the module-level form segfaulted (#468) and
/// `h("str")` on a `(Int32) => Int32` returned garbage integers (#473).
#[test]
fn test_a_function_literal_cannot_be_bound_to_anyval() {
    let global = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"

val apply = (f: (AnyVal) => AnyVal, x: AnyVal): AnyVal => f(x)

val f: AnyVal = (x: AnyVal): AnyVal => x
print(toString(apply(f, 5)))
"#);
    assert!(global.contains("Expected type AnyVal, got (AnyVal) => AnyVal"), "unexpected error: {global}");
    let typed = run_expect_err(r#"import { print } from "std/io"
val h: AnyVal = (y: Int32): Int32 => y + 1
print("unreachable")
"#);
    assert!(typed.contains("Expected type AnyVal, got (Int32) => Int32"), "unexpected error: {typed}");
    let in_fn = run_expect_err(r#"import { print } from "std/io"
val main = (): Null =>
  val h: AnyVal = (y: Int32): Int32 => y + 1
  return print("unreachable")
"#);
    assert!(in_fn.contains("Expected type AnyVal"), "unexpected error: {in_fn}");
}

/// #473: the same rule at the other widening sites: a function in a record literal checked against
/// `AnyVal`, and a function passed to a written `(AnyVal) => AnyVal` callee (whose call path did not
/// check its arguments at all).
#[test]
fn test_a_function_cannot_widen_to_anyval_in_a_literal_or_call_argument() {
    let field = run_expect_err(r#"import { print } from "std/io"
val o: AnyVal = { "f": (y: Int32): Int32 => y + 1 }
print("unreachable")
"#);
    assert!(field.contains("Expected type AnyVal, got { \"f\": (Int32) => Int32 }"), "unexpected error: {field}");
    let arg = run_expect_err(r#"import { print } from "std/io"
val g = (y: Int32): Int32 => y + 1
val take = (a: AnyVal): AnyVal => a
val r = take(g)
print("unreachable")
"#);
    assert!(arg.contains("Argument has type (Int32) => Int32, expected AnyVal"), "unexpected error: {arg}");
}

/// A function that is only USED while building an `AnyVal` literal (called, not stored) is fine: the literal's own
/// type holds no function. The check must not leak into nested calls/lambdas.
#[test]
fn test_a_function_used_inside_an_anyval_literal_is_not_rejected() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val g = (y: Int32): Int32 => y + 1
val id = <T>(x: T): T => x
val o: AnyVal = { "x": id({ "cb": g })["cb"](1), "ys": [(() => 3)()] }
val p: AnyVal = [((): Int32 =>
  val z = { "k": g }
  return z["k"](5)
)()]
print(toString(o["x"]))
print(toString(p))
"#);
    assert_eq!(out[0], "2");
}

/// #529 round 7: an `if` / `match` argument whose branch literal has `AnyVal` parts is checked against
/// the parameter (its literal parts converted), as on master; a branch that does not fit is still
/// rejected.
#[test]
fn test_if_or_match_argument_with_anyval_literal_branch_is_converted() {
    let pre = "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\ntype P = { \"x\": Int32 }\n";
    let rec = format!("{pre}val use = (p: P): Int32 => p[\"x\"] + 1\nval go = (j: AnyVal, c: Int32): Int32 => use(if c == 1 then {{ \"x\": j[\"a\"] }} else {{ \"x\": 2 }})\nprint(toString(go({{ \"a\": 5 }}, 0)))\nprint(toString(go({{ \"a\": 5 }}, 1)))\n");
    assert_eq!(run(&rec), vec!["3", "6"]);
    let m = format!("{pre}val use = (p: P): Int32 => p[\"x\"] + 1\nval go = (j: AnyVal, c: Int32): Int32 => use(match c\n  is 1 => {{ \"x\": j[\"a\"] }}\n  else => {{ \"x\": 2 }})\nprint(toString(go({{ \"a\": 5 }}, 1)))\n");
    assert_eq!(run(&m), vec!["6"]);
    let nullable = format!("{pre}val use = (p: P | Null): String => match p\n  is Null => \"null\"\n  else => toString(p[\"x\"] + 1)\nval go = (j: AnyVal, c: Int32): String => use(if c == 1 then {{ \"x\": j[\"a\"] }} else null)\nprint(go({{ \"a\": 5 }}, 0))\nprint(go({{ \"a\": 5 }}, 1))\n");
    assert_eq!(run(&nullable), vec!["null", "6"]);
    let wrong = run_expecting_fault(&format!("{pre}val use = (p: P): Int32 => p[\"x\"] + 1\nval go = (j: AnyVal, c: Int32): Int32 => use(if c == 1 then {{ \"x\": j[\"a\"] }} else {{ \"x\": 2 }})\nprint(toString(go({{ \"a\": \"s\" }}, 1)))\n"));
    assert!(wrong.contains("AnyVal value used as Int32 is String"), "{wrong}");
    let bad = run_expect_err(&format!("{pre}val use = (p: P): Int32 => p[\"x\"] + 1\nval go = (j: AnyVal, c: Int32): Int32 => use(if c == 1 then {{ \"x\": j[\"a\"] }} else null)\nprint(toString(go({{ \"a\": 5 }}, 0)))\n"));
    assert!(bad.contains("expected P"), "{bad}");
}

/// #529 round 6: an Error subtype whose `"message"` is a string literal is cancelled too.
#[test]
fn test_unwrapor_cancels_an_error_subtype_with_a_literal_message() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { unwrapOr } from "std/object"
type ML = { "type": "error", "message": "boom" }
val k2 = (s: String): Int32 | ML => if s == "" then { "type": "error", "message": "boom" } else 3
val z: Int32 = k2("").unwrapOr(9)
print(toString(z + 1))
"#;
    assert_eq!(run(src), vec!["10"]);
}

#[test]
fn test_p_or_error_literal_error_branch_matches_and_narrows_736() {
    let prog = |k: u32| {
        format!(
            "{P_OR_ERROR_DECLS}range(0, {k}).for(i =>
  val s = if i % 2 == 0 then \"bad\" else \"ok${{i}}\"
  val r = parseP(s)
  match r
    is Error => print(\"E:${{r[\"message\"]}}\")
    else => print(r[\"name\"])
  val q = step2(parseP(s))
  return match q
    is Error => print(\"F:${{q[\"message\"]}}\")
    is String => print(q)
)
"
        )
    };
    assert_looped_program_sound(&prog, &["E:bad bad", "F:bad bad", "ok1", "ok1"], "p_or_error_736");
}

#[test]
fn test_error_literal_needs_the_error_tag_736() {
    // `is Error` tests `"type" == "error"` at runtime, so a record with any other tag is not an
    // `Error` (it used to type-check and then take the wrong arm / crash).
    let err = run_expect_err(
        r#"type P = { "x": Int32, "name": String }
val parseP = (s: String): P | Error =>
  return if s == "bad" then { "type": "parse", "message": "bad" } else { "x": 1, "name": s }
"#,
    );
    assert!(err.contains("must be the literal \"error\""), "{err}");
    let err = run_expect_err("val e: Error = { \"type\": \"parse\", \"message\": \"bad\" }\n");
    assert!(err.contains("Expected literal type \"error\", got \"parse\""), "{err}");
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_stdlib_1() {
    run_cases(&[
        ("test_stdlib_imports", r####"
import { trim, toUpper } from "std/string"
import { print } from "std/io"

val cleaned = "  hello  ".trim().toUpper()
print(cleaned)
"####, &["HELLO"]),
        ("test_negative_literals", r####"import { print } from "std/io"
import { toString } from "std/string"

val x = -5
print(toString(x))
val f = (a: Int32, b: Int32): Int32 => a + b
val y = f(-5, 10 - 3)
print(toString(y))
"####, &["-5", "2"]),
        // Regression: arithmetic on two BOXED (AnyVal/union) operands — e.g. Float64 fields
        // destructured from an object by a `has` pattern — dispatched on a hardcoded Int32
        // unbox, so `3.0 * 4.0` reinterpreted the float bits as an integer and returned 0.
        // Codegen now routes boxed-operand Add/Sub/Mul/Div/Mod through lin_tagged_arith,
        // which dispatches on the runtime tag (float result if either operand is a float).
        ("test_boxed_json_float_arithmetic", r####"import { print } from "std/io"
import { toString } from "std/string"

val o: AnyVal = { "a": 3.0, "b": 4.0 }
val mul = match o
  has { a, b } => a * b
  else => -1.0
val add = match o
  has { a, b } => a + b
  else => -1.0
val div = match o
  has { a, b } => a / b
  else => -1.0
print(toString(mul))
print(toString(add))
print(toString(div))

// Integer operands still use the integer path.
val oi: AnyVal = { "a": 3, "b": 4 }
val imul = match oi
  has { a, b } => a * b
  else => -1
print(toString(imul))

// Mixed int/float widens to float.
val om: AnyVal = { "a": 3, "b": 4.0 }
val mmul = match om
  has { a, b } => a * b
  else => -1.0
print(toString(mmul))
"####, &["12.0", "7.0", "0.75", "12", "12.0"]),
        // The fault must be narrow: arithmetic over two PRESENT numeric AnyVal keys is unaffected.
        ("test_dynamic_json_arith_present_keys_still_works", r####"import { print } from "std/io"
import { toString } from "std/string"
val run = (): Null =>
  val obj: AnyVal = { "a": 5, "b": 3 }
  print(toString(obj["a"] + obj["b"]))
  print(toString(obj["a"] * obj["b"]))
run()
"####, &["8", "15"]),
        // The omitted-default runtime path: `at(arr, i)` => `T | Null`, with the value present
        // in-bounds and `null` out-of-bounds, over both Int32[] and String[].
        ("test_at_omitted_default_runtime_t_or_null", r####"import { at } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"

val ints: Int32[] = [10, 20, 30]
val hit = ints.at(1)
match hit
  is Null => print("int-null")
  else => print(toString(hit))
val miss = ints.at(9)
match miss
  is Null => print("int-null")
  else => print("int-value")

val strs: String[] = ["a", "b"]
val shit = strs.at(0)
match shit
  is Null => print("str-null")
  else => print(shit)
val smiss = strs.at(9)
match smiss
  is Null => print("str-null")
  else => print("str-value")
"####, &["20", "int-null", "a", "str-null"]),
        // The annotation route to the same value: `: Int64` gives the literal Int64 context.
        ("test_int64_annotation_preserves_large_literal", r####"import { print } from "std/io"
import { toString } from "std/string"
val ts: Int64 = 1705314600000
print(toString(ts))
"####, &["1705314600000"]),
        // Plain Int32 bitwise arithmetic against literals is unaffected by the small-int rule.
        ("test_int32_bitwise_with_literal_unchanged", r####"import { print } from "std/io"
import { toString } from "std/string"

print(toString(255 & 15))
print(toString(0x3 << 5 | 0x07))
"####, &["15", "103"]),
        // A boxed float in a union must satisfy `is Float64` / `is Float32`. Codegen's tag table
        // (type_tag_const, used by the `is` check) once mapped Float64 to TAG_FLOAT32 (4) while
        // box_value tagged it TAG_FLOAT64 (5), so `x is Float64` compared 5 against a value tagged
        // 4 → always-false dead arm. Both float widths box as TAG_FLOAT64, so both must match.
        ("test_float_is_type_matches_runtime_tag", r####"import { print } from "std/io"
import { toString } from "std/string"
import { toFloat32 } from "std/number"

val mk64 = (b: Boolean): Float64 | String =>
  return match (b)
    is true => 3.5
    else => "hi"

print(toString(mk64(true) is Float64))    // true
print(toString(mk64(false) is Float64))   // false

val mk32 = (b: Boolean): Float32 | String =>
  return match (b)
    is true => toFloat32(2.5)
    else => "hi"

print(toString(mk32(true) is Float32))     // true
print(toString(mk32(false) is Float32))    // false
"####, &["true", "false", "true", "false"]),
        // ── singleton string-literal types (ADR-010) ──────────────────────────────────
        // A discriminated tagged-union value with the correct literal tag is accepted, and the
        // match/has arms discriminate at runtime.
        ("test_literal_type_good_assignment", r####"import { print } from "std/io"
import { toString } from "std/string"
type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }
val r: Result<Int32, String> = { "type": "success", "value": 7 }
val msg = match r
  has { "type": "success", value } => "ok ${toString(value)}"
  has { "type": "failure", error } => "err ${error}"
  else => "?"
print(msg)
"####, &["ok 7"]),
        // #246: a bare float literal default collapses into `Float32`.
        ("test_coalesce_float_literal_default_collapses_to_float32", r####"import { print } from "std/io"
val h: Float32 | Null = null
print((h ?? 0.0) + 1)
val m: { String: Float32 } = { "k": 3 }
print((m["k"] ?? 0.0) / 2)
"####, &["1.0", "1.5"]),
        // ADR-010: `is <int literal type>` on an `Int64` / `UInt8` / `AnyVal` place tests by value but
        // does not narrow (the literal is an `Int32` at runtime); the matched arm keeps the place's own
        // type, as `if` does, instead of retyping a raw scalar slot as a boxed union.
        ("test_is_int_literal_type_on_non_int32_place_keeps_its_type", r####"
import { print } from "std/io"
import { toString } from "std/string"
type Port = 80 | 443
type Mode = "a" | "b"
val show64 = (a: Int64): String => match a
  is Port => "port ${toString(a + 1)}"
  else => "other ${a}"
val show8 = (b: UInt8): String => match b
  is Port => "port ${toString(b)}"
  else => "other ${b}"
val showAny = (v: AnyVal): String => match v
  is Port => "port ${toString(v)}"
  is Mode => "mode ${toString(v)}"
  else => "other ${toString(v)}"
print(show64(80))
print(show64(81))
print(show8(80))
print(show8(7))
print(showAny(443))
print(showAny("b"))
print(showAny(7))
print(showAny("c"))
"####, &["port 81", "other 81", "port 80", "other 7", "port 443", "mode b", "other 7", "other c"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_stdlib_2() {
    run_cases(&[
        // A suffixless float literal defaults to Float64, but when the expected/context type is
        // precisely Float32 it must adopt Float32 — mirroring how a suffixless integer literal
        // adapts to Int8/UInt8/etc. Previously the checker rejected `val x: Float32 = 0.5` with
        // "Expected type Float32, got Float64", which then cascaded to "Undefined variable 'x'".
        // Exercises val-binding, array-literal element, function arg, and function return contexts.
        ("test_float_literal_adopts_float32_context", r####"import { print } from "std/io"
import { toString } from "std/string"

// (1) val binding context.
val x: Float32 = 0.5
print(toString(x))                 // 0.5

// (2) Array-literal element context (Float32[]).
val xs: Float32[] = [0.5, 0.25]
print(toString(xs))                // [0.5, 0.25]

// (3) Function argument context: a bare float literal into a Float32 parameter.
val takesF32 = (v: Float32): Float32 => v
print(toString(takesF32(0.75)))    // 0.75

// (4) Function return context: a bare float literal body declared Float32.
val g = (): Float32 => 0.125
print(toString(g()))               // 0.125

// A bare literal with no Float32 context still defaults to Float64.
val d = 0.5
print(toString(d))                 // 0.5
"####, &["0.5", "[0.5, 0.25]", "0.75", "0.125", "0.5"]),
        // A multiline JSON object literal passed as an argument is delimited by `{`/`}`/`,`, NOT by the
        // offside column. The column guard must not fire inside a literal (literals have their own
        // parser). Sanity that the offside change didn't disturb ADR-001 multiline literals in parens.
        ("test_multiline_json_literal_in_parens_unaffected", r####"import { print } from "std/io"
import { toString } from "std/string"

val show = (o): Null =>
  print(toString(o["a"] + o["b"]))
show({
  "a": 1,
  "b": 2
})
"####, &["3"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_stdlib_3() {
    run_cases(&[
        ("test_iter_builtin", r####"import { print } from "std/io"
import { toString } from "std/string"
import { iter } from "std/iter"
import { for } from "std/iter"

val myIter = iter(
  () => 0,
  i => i < 3,
  i => i + 1,
  i => i * 10
)
myIter.for(x => print(toString(x)))
"####, &["0", "10", "20"]),
        // ADR-012: an empty literal WITH contextual evidence still works — an annotation on the binding,
        // a typed function parameter (argument position), and a typed function return are all evidence.
        ("test_empty_literal_with_context_still_works", r####"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

// annotation on the binding
val a: Int32[] = []
// annotation on a map binding
val m: { String: Int32 } = {}
// argument position: the typed param supplies the element type
val sized = (xs: Int32[]): Int32 => length(xs)
// return position: the declared return supplies the element type
val mkEmpty = (): Int32[] => []
print(toString(length(a)))
print(toString(length(m)))
print(toString(sized([])))
print(toString(length(mkEmpty())))
"####, &["0", "0", "0", "0"]),
        // Concrete value -> AnyVal (covariant sink) still compiles.
        ("test_concrete_to_json_still_ok", r####"import { print } from "std/io"
val f = (x: AnyVal): AnyVal => x
val p = { "name": "Bob", "age": 30 }
print("${f(p)["name"]}")
"####, &["Bob"]),
        // #277: the decode error's `path` is readable (documented route: view the narrowed `Error` as `AnyVal`).
        ("test_from_json_error_path_readable", r####"import { print } from "std/io"
import { fromJson } from "std/json"
type P = { "x": Int32 }
val r = P.fromJson({ "x": "no" })
match r
  is Error =>
    val raw: AnyVal = r
    print(raw["path"])
  else => print("ok")
"####, &["$.x"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_stdlib_4() {
    run_cases(&[
        // An `i64` suffix pins the literal to Int64 (spec §2.6), so a value beyond Int32's range
        // is preserved exactly rather than truncated. (The suffix used to be lexed then discarded.)
        ("test_i64_suffix_preserves_large_literal", r####"import { print } from "std/io"
import { toString } from "std/string"
print(toString(1705314600000i64))
val x = 1705314600000i64
print(toString(x + 1i64))
"####, &["1705314600000", "1705314600001"]),
        // Regression: a suffixless integer literal returned from an `Int64`-declared function — bare,
        // or in an `if`/`match`/block tail — must adopt the declared width (Int64), not the Int32
        // literal default. The checker accepted the widening but codegen emitted an `i32` value into
        // an `i64`-returning function ("ret i32 … i64" / invalid IR). Covers the bare-literal, the
        // nested-if (the std/time daysInMonth shape), and a block-tail form.
        ("test_int64_return_width_literal", r####"import { print } from "std/io"
import { toString } from "std/string"

val bare = (): Int64 => 28

val nestedIf = (y: Int64, m: Int64): Int64 =>
  return if m == 2 then
    if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 then 29 else 28
  else if m == 4 || m == 6 || m == 9 || m == 11 then 30 else 31

val blockTail = (n: Int64): Int64 =>
  val doubled = n * 2
  return doubled + 1

print(toString(bare()))
print(toString(nestedIf(2024, 2)))
print(toString(nestedIf(2023, 2)))
print(toString(nestedIf(2024, 1)))
print(toString(blockTail(10)))
"####, &["28", "29", "28", "31", "21"]),
    ]);
}

/// `groupBy`'s per-row loop reads its map and grows the groups without taking a reference on the
/// map or boxing the callback's discarded result.
#[test]
fn test_group_by_loop_takes_no_reference_on_its_map() {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_groupby_{}_{id}.lin", std::process::id()));
    let bin_path = src_path.with_extension("");
    fs::write(
        &src_path,
        r#"
import { print } from "std/io"
import { groupBy, length } from "std/array"

val words = ["apple", "avocado", "banana", "cherry", "cantaloupe"]
val groups = words.groupBy(w => if w < "b" then "a" else if w < "c" then "b" else "c")
print("${length(groups["a"] ?? [])} ${length(groups["b"] ?? [])} ${length(groups["c"] ?? [])}")
"#,
    )
    .unwrap();
    let build = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_DUMP_FINAL_IR", "groupBy")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&src_path);
    assert!(build.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&build.stderr));
    let out = Command::new(&bin_path).output().unwrap();
    let _ = fs::remove_file(&bin_path);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "2 1 2");
    let dump = String::from_utf8_lossy(&build.stderr).to_string() + &String::from_utf8_lossy(&build.stdout);
    let body = dump
        .split("=== FINAL fn ")
        .find(|f| f.starts_with("groupBy$"))
        .expect("the specialised groupBy in the IR dump");
    let kept: Vec<&str> = body
        .lines()
        .filter(|l| (l.contains("Retain {") && l.contains("ty: Map")) || (l.contains("Coerce {") && l.contains("to_ty: Union([Array")))
        .filter(|l| !l.contains("from_ty: Union"))
        .collect();
    assert!(kept.is_empty(), "per-row work is back:\n{}", kept.join("\n"));
}

fn stream_lines_program(file: &str, body: &str) -> String {
    let data = scratch(file);
    format!(
        r#"import {{ print }} from "std/io"
import {{ writeFile }} from "std/fs"
import {{ readStream, lines }} from "std/stream"
import {{ while, findMap, map }} from "std/iter"
writeFile("{data}", "a\nbb\nccc\n")
val st = () => lines(readStream("{data}"))
{body}"#,
        data = data.display()
    )
}

#[test]
fn test_while_over_a_stream_stops_at_the_first_false() {
    let out = run_rc_strict(&stream_lines_program("stream_while.txt", r#"print(st().while(x =>
  print(x)
  return x != "bb"
))
st().while((x, i) =>
  print("${i}:${x}")
  return i < 1
)
"#));
    assert_eq!(out, ["a", "bb", "null", "0:a", "1:bb"]);
}

#[test]
fn test_find_map_over_a_stream_returns_the_first_result() {
    let out = run_rc_strict(&stream_lines_program("stream_find_map.txt", r#"print(st().findMap(x => if x == "bb" then 2 else null))
print(findMap(st(), (x, i) => if i == 2 then "${x}@${i}" else null))
print(st().findMap(x => if x == "z" then x else null))
print(st().map(x => { "s": x }).findMap(r => if r["s"] == "ccc" then r else null))
print(lines(readStream("no-such-file")).findMap(x => x))
print(["a", "bb"].findMap(x => if x == "bb" then 2 else null))
"#));
    assert_eq!(out, [
        "2", "ccc@2", "null", r#"{"s": "ccc"}"#,
        r#"{"type": "error", "message": "no-such-file: No such file or directory (os error 2)"}"#, "2",
    ]);
}

#[test]
fn test_flatten_over_a_typed_stream() {
    let out = run_rc_strict(&stream_lines_program("stream_flatten.txt", r#"import { collect } from "std/stream"
import { flatten, sliding } from "std/iter"
print(st().map(x => [x, x]).flatten().collect())
print(st().sliding(2).flatten().collect())
print(flatten([[1], [2]]))
"#));
    assert_eq!(out, [
        r#"["a", "a", "bb", "bb", "ccc", "ccc"]"#,
        r#"["a", "bb", "bb", "ccc"]"#,
        "[1, 2]",
    ]);
}

#[test]
fn test_stream_overloads_leave_dynamic_arguments_to_the_list_form() {
    let out = run(r#"import { print } from "std/io"
import { findMap, flatten } from "std/iter"
val a: AnyVal = [1, 2]
print(a.findMap(x => x))
val nested: AnyVal = [[1], [2]]
print(nested.flatten())
"#);
    assert_eq!(out, ["1", "[1, 2]"]);
}

/// One function per combinator over `SOURCE`, applied by `run` to whatever `make` returns.
fn source_combinators_program(file: &str, param: &str, generics: &str) -> String {
    let ops = [
        ("Find", r#"s.find(x => x == "bb")"#),
        ("Some", r#"s.some(x => x == "bb")"#),
        ("Every", r#"s.every(x => x != "z")"#),
        ("Reduce", r#"s.reduce("", (a, x) => "${a}|${x}")"#),
        ("Map", r#"s.map(x => "${x}!").reduce("", (a, x) => "${a}|${x}")"#),
        ("Filter", r#"s.filter(x => x != "a").reduce("", (a, x) => "${a}|${x}")"#),
        ("FlatMap", r#"s.flatMap(x => [x, x]).reduce("", (a, x) => "${a}|${x}")"#),
        ("For", r#"s.for(x => print(x))"#),
        ("While", r#"s.while(x =>
  print(x)
  return x != "bb"
)"#),
    ];
    let defs: String = ops
        .iter()
        .map(|(n, e)| format!("val g{n} = {generics}(s: {param}) => {e}\n"))
        .collect();
    let calls: String = ops.iter().map(|(n, _)| format!("  print(g{n}(make()))\n")).collect();
    stream_lines_program(
        file,
        &format!(
            r#"import {{ find, some, every, reduce, filter, for, flatMap }} from "std/iter"
type Src = String[] | Stream<String>
{defs}val run = (make: () => {made}) =>
{calls}
"#,
            made = if generics.is_empty() { "Src" } else { "Stream<String>" },
        ),
    )
}

const SOURCE_RESULTS: [&str; 14] = [
    "bb", "true", "true", "|a|bb|ccc", "|a!|bb!|ccc!", "|bb|ccc", "|a|a|bb|bb|ccc|ccc",
    "a", "bb", "ccc", "null", "a", "bb", "null",
];

const EMPTY_RESULTS: [&str; 9] = ["null", "false", "true", "", "", "", "", "null", "null"];

#[test]
fn test_combinators_over_a_value_that_may_be_a_stream() {
    let program = source_combinators_program("source_union.txt", "Src", "")
        + r#"run(() => ["a", "bb", "ccc"])
run(st)
run(() => [])
run(() => st().filter(x => false))
run(() => lines(readStream("no-such-file")))
"#;
    let out = run_rc_strict(&program);
    let full = &SOURCE_RESULTS[..14];
    assert_eq!(out[..14], *full);
    assert_eq!(out[14..28], *full);
    assert_eq!(out[28..37], EMPTY_RESULTS);
    assert_eq!(out[37..46], EMPTY_RESULTS);
    assert_eq!(out.len(), 55);
    assert!(out[46..].iter().all(|l| l.contains(r#""type": "error""#)), "{out:?}");
}

#[test]
fn test_generic_stream_parameter_compiles_and_runs() {
    let program = source_combinators_program("source_generic.txt", "Stream<T>", "<T>")
        + "run(st)\n";
    assert_eq!(run_rc_strict(&program), SOURCE_RESULTS[..14]);
}

#[test]
fn test_stream_parameter_may_return_a_terminal_result() {
    let out = run_rc_strict(&stream_lines_program(
        "stream_param_result.txt",
        r#"import { some, reduce } from "std/iter"
val any = (s: Stream<String>) => s.some(x => x == "bb")
val joined = (s: Stream<String>) => s.reduce("", (a, x) => "${a}${x}")
print(any(st()))
print(joined(st()))
"#,
    ));
    assert_eq!(out, ["true", "abbccc"]);
}

#[test]
fn test_a_source_that_may_be_a_stream_is_evaluated_once() {
    let out = run_rc_strict(&stream_lines_program(
        "source_once.txt",
        r#"import { find, some } from "std/iter"
var calls = 0
val get = (b: Boolean): String[] | Stream<String> =>
  calls = calls + 1
  return if b then st() else ["q"]
print(get(true).find(x => x == "bb"))
print(get(false).some(x => x == "q"))
print(calls)
val first = <T>(s: T[] | Stream<T>) => s.find(x => true)
print(first([1, 2]))
print(first(st()))
"#,
    ));
    assert_eq!(out, ["bb", "true", "2", "1", "a"]);
}

#[test]
fn test_is_stream_tells_a_stream_from_a_list_and_null() {
    let out = run_rc_strict(&stream_lines_program(
        "is_stream.txt",
        r#"val kind = (s: String[] | Stream<String> | Null) => if s is Stream then 1 else 2
print(kind(st()))
print(kind(["a"]))
print(kind(null))
"#,
    ));
    assert_eq!(out, ["1", "2", "2"]);
}

#[test]
fn test_combinator_value_refuses_a_stream() {
    let err = run_expect_err(&stream_lines_program(
        "value_stream.txt",
        r#"import { find } from "std/iter"
val search = find
print(search(st(), x => x == "bb"))
"#,
    ));
    assert!(err.contains("Argument 1 has type Stream<String>"), "{err}");
}

#[test]
fn test_concat_of_a_list_and_a_stream_in_either_order() {
    let out = run_rc_strict(&stream_lines_program(
        "concat_mixed.txt",
        r#"import { concat, for, reduce } from "std/iter"
val join = (s: Stream) => s.reduce("", (a, x) => "${a}|${x}")
print(join(concat(["z", "y"], st())))
print(join(concat(st(), ["z"])))
print(join(["q"].concat(st())))
print(join(concat(st(), st())))
print(join(concat([1, 2], st())))
print(join(concat(st(), [1.5])))
print(join(concat([], st())))
print(join(concat(st(), [])))
print(join(concat([[1], [2]], st())))
print(join(concat([{ "n": 1 }], st())))
val c = (s: Stream<String>) => concat(["z"], s).reduce("", (a, x) => "${a}${x}")
print(c(st()))
"#,
    ));
    assert_eq!(out, [
        "|z|y|a|bb|ccc", "|a|bb|ccc|z", "|q|a|bb|ccc", "|a|bb|ccc|a|bb|ccc", "|1|2|a|bb|ccc", "|a|bb|ccc|1.5",
        "|a|bb|ccc", "|a|bb|ccc", "|[1]|[2]|a|bb|ccc", r#"|{"n": 1}|a|bb|ccc"#, "zabbccc",
    ]);
}

#[test]
fn test_concat_with_a_stream_is_lazy_and_stops_early() {
    let out = run_rc_strict(&stream_lines_program(
        "concat_lazy.txt",
        r#"import { concat, for, take, count, find } from "std/iter"
import { push } from "std/array"
val traced = () => st().map(x =>
  print("read ${x}")
  return x
)
concat(["l"], traced()).take(2).for(x => print(x))
concat(traced(), ["l"]).take(1).for(x => print(x))
concat(["l"], count(7)).take(3).for(x => print(x))
print(concat(traced(), traced()).find(x => x == "a"))
val tail = ["m"]
val pending = concat(st(), tail)
tail.push("n")
pending.for(x => print(x))
"#,
    ));
    assert_eq!(out, [
        "l", "read a", "a", "read a", "a", "l", "7", "8", "read a", "a", "a", "bb", "ccc", "m", "n",
    ]);
}

#[test]
fn test_concat_with_a_stream_passes_on_its_error() {
    let out = run_rc_strict(&stream_lines_program(
        "concat_error.txt",
        r#"import { concat, for, reduce } from "std/iter"
val join = (s: Stream) => s.reduce("", (a, x) => "${a}|${x}")
val missing = () => lines(readStream("no-such-file"))
print(join(concat(["z"], missing())))
print(join(concat(missing(), ["z"])))
print(concat(st(), missing()).for(x => print(x)))
"#,
    ));
    assert!(out[..2].iter().all(|l| l.contains("No such file")), "{out:?}");
    assert_eq!(&out[2..5], ["a", "bb", "ccc"]);
    assert!(out[5].contains("No such file"), "{out:?}");
}

#[test]
fn test_concat_of_values_that_may_be_streams() {
    let out = run_rc_strict(&stream_lines_program(
        "concat_union.txt",
        r#"import { concat, for, reduce } from "std/iter"
type Src = String[] | Stream<String>
val f = (a: Src, b: Src) => concat(a, b).reduce("", (acc, x) => "${acc}|${x}")
print(f(["p"], ["q"]))
print(f(["p"], st()))
print(f(st(), ["q"]))
print(f(st(), st()))
val g = (b: Src) => concat(["z"], b).reduce("", (acc, x) => "${acc}|${x}")
print(g(["q"]))
print(g(st()))
val left = () =>
  print("left")
  return ["l"]
val right = (): Src =>
  print("right")
  return st()
concat(left(), right()).for(x => print(x))
"#,
    ));
    assert_eq!(out, [
        "|p|q", "|p|a|bb|ccc", "|a|bb|ccc|q", "|a|bb|ccc|a|bb|ccc", "|z|q", "|z|a|bb|ccc",
        "left", "right", "l", "a", "bb", "ccc",
    ]);
}

#[test]
fn test_from_iso_returns_an_error_for_non_ascii_text() {
    let src = r##"import { print } from "std/io"
import { fromIso } from "std/time"
import { for } from "std/iter"
["2024-01-0€", "2024-01-01T10:00+é12", "2024-01-01T10:00+1é2"].for(text =>
  val at = fromIso(text)
  if at is Error then print(at["message"]) else print(at)
)
"##;
    assert_eq!(run(src), ["2024-01-0€", "2024-01-01T10:00+é12", "2024-01-01T10:00+1é2"].map(|t| format!("invalid ISO 8601 datetime: {t:?}")));
}

#[test]
fn test_to_iso_before_1970_keeps_the_milliseconds() {
    let src = r##"import { print } from "std/io"
import { toIso, fromIso } from "std/time"
import { for } from "std/iter"
[0, -1, -999, -1000, -1001, -86400001, 1500].for(ms =>
  val text = toIso(ms)
  print(text)
  print(fromIso(text))
)
"##;
    let want = [
        ("1970-01-01T00:00:00.000Z", "0"),
        ("1969-12-31T23:59:59.999Z", "-1"),
        ("1969-12-31T23:59:59.001Z", "-999"),
        ("1969-12-31T23:59:59.000Z", "-1000"),
        ("1969-12-31T23:59:58.999Z", "-1001"),
        ("1969-12-30T23:59:59.999Z", "-86400001"),
        ("1970-01-01T00:00:01.500Z", "1500"),
    ];
    assert_eq!(run(src), want.iter().flat_map(|(a, b)| [*a, *b]).collect::<Vec<_>>());
}

/// The lines `lines()` yields for `text`: split on `\n`, `\r\n` or a lone `\r`, with no line
/// after a final terminator.
fn expected_lines(text: &str) -> Vec<String> {
    let normalised = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<String> = normalised.split('\n').map(str::to_string).collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

#[test]
fn test_stream_lines_across_chunk_boundaries() {
    let long = "x".repeat(200_000);
    let texts = [
        String::new(),
        "\n".to_string(),
        "\n\n\n".to_string(),
        "no terminator".to_string(),
        "a\nbb\n\nccc".to_string(),
        "crlf\r\nand\r\n\r\nlone\rcr\r".to_string(),
        "é€😀é€😀\n€€€€\r\n😀".to_string(),
        format!("short\n{long}\r\n{long}\nend"),
        (0..3000).map(|i| format!("{}{}", "ab".repeat(i % 40), ["\n", "\r\n", "\r"][i % 3])).collect(),
    ];
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = workspace_root().join(format!("target/lin_stream_lines_{id}"));
    fs::create_dir_all(&dir).unwrap();
    let mut src = String::from(
        "import { print } from \"std/io\"\nimport { readStream, chunks, lines, collect } from \"std/stream\"\nimport { for, map } from \"std/iter\"\n\
         val show = (all: String[] | Error) =>\n  if all is Error then\n    print(all[\"message\"])\n  else\n    print(\"count ${all.map(l => 1).for(x => x)}\")\n    all.for(l => print(\"[${l}]\"))\n",
    );
    let mut want = Vec::new();
    for (i, text) in texts.iter().enumerate() {
        let path = dir.join(format!("{i}.txt"));
        fs::write(&path, text).unwrap();
        let path = path.to_str().unwrap();
        let sizes: &[usize] = if text.len() > 100_000 { &[1009, 65536] } else { &[1, 2, 3, 5, 7, 64, 65536] };
        for n in sizes {
            src.push_str(&format!("show(readStream(\"{path}\").chunks({n}).lines().collect())\n"));
            want.push("count null".to_string());
            want.extend(expected_lines(text).iter().map(|l| format!("[{l}]")));
        }
    }
    assert_eq!(run(&src), want);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_stream_buffers_after_early_stop_errors_and_reuse() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = workspace_root().join(format!("target/lin_stream_reuse_{id}"));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("lines.txt");
    fs::write(&path, "one\ntwo\nthree\nfour is much longer than the cap\nfive\n").unwrap();
    let broken = dir.join("broken.gz");
    fs::write(&broken, b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03\xcb\xcf\x4b\xe5\x2a\xff\xff\xff").unwrap();
    let src = r##"import { print } from "std/io"
import { readStream, chunks, lines, linesMax } from "std/stream"
import { gunzip } from "std/compress"
import { for, take } from "std/iter"
import { length } from "std/array"
val path = "PATH"
readStream(path).chunks(4).lines().take(2).for(l => print(l))
val capped = readStream(path).chunks(4).linesMax(10).for(l => print(l))
if capped is Error then print(capped["message"])
val damaged = readStream("BROKEN").gunzip().lines().for(l => print("line ${l}"))
print(damaged is Error)
readStream(path).chunks(16).chunks(5).for(piece => print(length(piece)))
"##
    .replace("PATH", path.to_str().unwrap())
    .replace("BROKEN", broken.to_str().unwrap());
    let mut want = vec!["one", "two", "one", "two", "three", "lines(): a single line exceeded 10 bytes without a newline — refusing to buffer unbounded input", "true"];
    want.extend(["5"; 10]);
    want.push("2");
    assert_eq!(run(&src), want);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn replace_mocks_the_overloads_of_an_export_that_the_mock_fits() {
    let (ok, out) = run_test_human(
        r#"import { sum } from "std/array"
import { map } from "std/iter"
import { toString } from "std/string"
import { expect, toBe, suite, test, run } from "std/test"

replace sum = (arr: Int32[]): Int32 => 42

val xs: Int32[] = [1, 2, 3]
val fs: Float64[] = [1.5, 2.0]
run([suite("mock", [
  test("direct", () => [expect(toString(sum(xs))).toBe("42")]),
  test("after a chain", () => [expect(toString(xs.map(x => x * 2).sum())).toBe("42")]),
  test("other overload", () => [expect(toString(fs.map(x => x * 2.0).sum())).toBe("7.0")])
])])
"#,
    );
    assert!(ok, "got:\n{out}");

    let (ok, out) = check_test_lin("import { sum } from \"std/array\"\nreplace sum = (arr: String[]): String => \"x\"\n");
    assert!(!ok && out.contains("fits none of the overloads") && out.contains("(Int32[]) => Int32"), "got:\n{out}");
}

/// A mocked fold is the one a chain calls; the combinators the compiler lowers inline cannot be
/// mocked, so no chain can bypass a mock of one.
#[test]
fn a_mock_is_honoured_or_refused_at_the_end_of_a_chain() {
    for (export, mock, chain) in [
        ("sum", "(arr: Int32[]): Int32 => 42", "xs.map(x => x * 2).filter(x => x > 0).sum()"),
        ("min", "<T>(arr: T[]): T => arr[2]", "xs.filter(x => x > 0).map(x => x * 14).min()"),
    ] {
        let (ok, out) = run_test_human(&format!(
            r#"import {{ {export} }} from "std/array"
import {{ map, filter }} from "std/iter"
import {{ toString }} from "std/string"
import {{ expect, toBe, suite, test, run }} from "std/test"

replace {export} = {mock}

val xs: Int32[] = [1, 2, 3]
run(suite("mock", [test("chain", () => [expect(toString({chain})).toBe("42")])]))
"#
        ));
        assert!(ok, "{export}: {out}");
    }
    for export in ["some", "find", "reduce", "map", "filter"] {
        let (ok, out) = check_test_lin(&format!("import {{ {export} }} from \"std/iter\"\nreplace {export} = (a, b) => null\n"));
        assert!(!ok && out.contains("lowered inline by the compiler and cannot be mocked"), "{export}: {out}");
    }
}

#[test]
fn a_replace_body_that_names_an_overload_reports_its_own_errors_once() {
    for body in ["(arr: Int32[]): Int32 => arr.lenght()", "(arr) => arr.lenght()"] {
        let (ok, out) = check_test_lin(&format!("import {{ sum }} from \"std/array\"\nreplace sum = {body}\n"));
        assert!(!ok && out.matches("lenght").count() >= 1, "{body}: {out}");
        assert!(!out.contains("fits none of the overloads"), "{body}: {out}");
        assert_eq!(out.matches("Error:").count(), 1, "{body}: {out}");
    }
}

#[test]
fn a_replace_attempt_against_an_overload_that_fails_leaves_nothing_behind() {
    // The `Int32` overload is tried first and fails on the return type.
    let (ok, out) = run_test_human(
        r#"import { sum } from "std/array"
import { map } from "std/iter"
import { toString } from "std/string"
import { expect, toBe, suite, test, run } from "std/test"

var calls = 0
replace sum = (arr): Float64 =>
  calls = calls + 1
  val seen = arr.map(x => x)
  return 2.5

val fs: Float64[] = [1.0]
val ns: Int32[] = [4, 5]
val after = (n: Int32): Int32 => n + calls
run(suite("mock", [
  test("float", () => [expect(toString(fs.sum())).toBe("2.5")]),
  test("int", () => [expect(toString(ns.sum())).toBe("9")]),
  test("state", () => [expect(toString(after(1))).toBe("2")])
]))
"#,
    );
    assert!(ok, "got:\n{out}");
}

/// Builds a `serve` program (`{PORT}` is replaced by a free port), sends it each raw request on its
/// own connection, then requests `/stop`, on which the program calls `exit(0)`. An empty reply means
/// the client hung up without reading it. Returns the replies and the program's stderr.
fn drive_server(source: &str, tag: &str, runtime: Option<&std::path::Path>, requests: &[(&str, bool)]) -> (Vec<String>, String) {
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let src = scratch(&format!("lin_serve_{tag}.lin"));
    let bin = scratch(&format!("lin_serve_{tag}"));
    fs::write(&src, source.replace("{PORT}", &port.to_string())).unwrap();
    let mut build = lin_cmd();
    build.args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(workspace_root());
    if let Some(rt) = runtime {
        build.env("LIN_RUNTIME_LIB", rt).env_remove("LIN_NO_OPT");
    }
    let compile = build.output().expect("failed to invoke lin");
    let _ = fs::remove_file(&src);
    assert!(compile.status.success(), "compile failed: {}", String::from_utf8_lossy(&compile.stderr));
    let child = Command::new(&bin).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    struct Guard(Option<std::process::Child>, PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(mut c) = self.0.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            let _ = fs::remove_file(&self.1);
        }
    }
    let mut guard = Guard(Some(child), bin);
    let connect = || {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match TcpStream::connect(("127.0.0.1", port)) {
                Ok(s) => return s,
                Err(e) => assert!(Instant::now() < deadline, "server never came up: {e}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let mut replies = Vec::new();
    for (raw, hang_up) in requests {
        let mut stream = connect();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut reply = String::new();
        if !hang_up {
            stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            stream.read_to_string(&mut reply).unwrap();
        }
        replies.push(reply);
    }
    connect().write_all(b"GET /stop HTTP/1.1\r\n\r\n").unwrap();
    let out = guard.0.take().unwrap().wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "server failed ({}): {err}", out.status);
    (replies, err)
}

const SERVE_PATHS_PROG: &str = r#"import { serve, json, HttpRequest, HttpResponse } from "std/http"
import { exit } from "std/io"
import { push, length } from "std/array"

var kept: HttpRequest[] = []
val none: Int32[] = [1]

val handler = (req: HttpRequest): HttpResponse =>
  if req["path"] == "/stop" then exit(0)
  if req["path"] == "/fault" then
    return json(200, none[5])
  if req["path"] == "/keep" then
    kept.push(req)
  if req["path"] == "/kept" then
    return { "status": 200, "headers": kept[0]["headers"], "body": "${kept.length()} ${kept[0]["body"]}" }
  if req["path"] == "/echo" then
    return { "status": 200, "headers": req["headers"], "body": req["body"] }
  return json(200, { "path": req["path"] })

handler.serve({PORT})
"#;

fn serve_request(path: &str, body: &str) -> String {
    format!("POST {path} HTTP/1.1\r\nX-Tag: t{path}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len())
}

/// Every way a request can end, on one server: a reply, a reply sharing the request's strings and
/// header map, a faulting handler, a malformed request, a client that hangs up, and a handler that
/// keeps the request and reads it on later ones.
#[test]
fn test_serve_request_lifetimes() {
    let reqs = [
        serve_request("/a", ""),
        serve_request("/echo", "echoed"),
        serve_request("/fault", ""),
        "\r\n\r\n".to_string(),
        serve_request("/gone", ""),
        serve_request("/keep", "first"),
        serve_request("/keep", "second"),
        serve_request("/kept", ""),
        serve_request("/kept", ""),
    ];
    let requests: Vec<(&str, bool)> =
        reqs.iter().map(|r| (r.as_str(), r.starts_with("POST /gone"))).collect();
    let (replies, _) = drive_server(SERVE_PATHS_PROG, "lifetimes", None, &requests);
    assert!(replies[0].contains("\"path\": \"/a\"") || replies[0].contains("\"path\":\"/a\""), "{}", replies[0]);
    assert!(replies[1].ends_with("echoed") && replies[1].contains("X-Tag: t/echo"), "{}", replies[1]);
    assert!(replies[2].starts_with("HTTP/1.1 500"), "{}", replies[2]);
    assert!(replies[3].starts_with("HTTP/1.1 400"), "{}", replies[3]);
    for kept in &replies[7..] {
        assert!(kept.ends_with("2 first") && kept.contains("X-Tag: t/keep"), "{kept}");
    }
}

/// A served request leaves nothing behind.
#[test]
fn test_serve_does_not_leak_per_request() {
    let ws = workspace_root();
    let rt = leak_runtime::fresh_default_runtime().unwrap_or_else(|| ws.join("target/leakcount-runtime/debug/liblin_runtime.a"));
    if !rt.exists() {
        assert!(
            std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_none_or(|v| v != "1"),
            "leak-count runtime not built (scripts/build-leakcount-runtime.sh)"
        );
        return;
    }
    let live = |rounds: usize, tag: &str| -> u64 {
        let round = [
            (serve_request("/a", ""), false),
            (serve_request("/echo", "echoed"), false),
            (serve_request("/fault", ""), false),
            ("\r\n\r\n".to_string(), false),
            (serve_request("/gone", ""), true),
        ];
        let requests: Vec<(&str, bool)> =
            (0..rounds).flat_map(|_| round.iter().map(|(r, h)| (r.as_str(), *h))).collect();
        let (_, err) = drive_server(SERVE_PATHS_PROG, tag, Some(&rt), &requests);
        err.lines()
            .find_map(|l| l.strip_prefix("LEAK_COUNT: live_allocs="))
            .and_then(|l| l.split_whitespace().next()?.parse().ok())
            .unwrap_or_else(|| panic!("no LEAK_COUNT line: {err}"))
    };
    let (few, many) = (live(2, "leak_few"), live(20, "leak_many"));
    assert!(many <= few, "live allocations grew with the number of requests ({few} -> {many})");
}

const STREAM_INDEX_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, filter, reduce, for } from "std/iter"
import { readStream, lines, writeLines, drain } from "std/stream"
import { push, length } from "std/array"
import { writeFile } from "std/fs"
val path = "${"DIR"}/lines.txt"
val body = range(0, 2000).map(i => "l${i}").reduce("", (all, l) => "${all}${l}\n")
writeFile(path, "${body}hé☃\nlast")
var kept: AnyVal[] = []
var later: (() => Int32)[] = []
readStream(path).lines().for((l, i) =>
  if i >= 1998 then
    push(kept, i)
    push(kept, l)
    push(later, () => i)
)
print(toString(kept))
print(toString(later.map(f => f())))
print(toString(readStream(path).lines().map((l, i) => i).filter((n, i) => n == i && n > 1998).reduce([], (acc: Int32[], n, i) =>
  push(acc, n + i)
  return acc
)))
val echoed = readStream(path).lines().map((l, i) => i).reduce(0, (acc, n, i) => i)
print(toString(echoed))
"#;

/// A stream callback's index is lent for the call: keeping or returning it copies it, past the range
/// of the shared small-integer boxes too.
#[test]
fn test_stream_callback_index_outlives_the_call_when_kept() {
    let dir = tempfile::tempdir().unwrap();
    let src = STREAM_INDEX_SRC.replace("${\"DIR\"}", dir.path().to_str().unwrap());
    let want = [
        "[1998, \"l1998\", 1999, \"l1999\", 2000, \"h\u{e9}\u{2603}\", 2001, \"last\"]",
        "[1998, 1999, 2000, 2001]",
        "[1999, 2001, 2003]",
        "2001",
    ];
    assert_eq!(run_rc_strict(&src), want);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn a_generic_replace_body_mocks_every_overload_its_instance_fits() {
    let (ok, out) = run_test_human(
        r#"import { sum } from "std/array"
import { toString } from "std/string"
import { expect, toBe, suite, test, run } from "std/test"

replace sum = <T>(arr: T[]): Int32 => 42

val ints: Int32[] = [1, 2, 3]
val longs: Int64[] = [1i64, 2i64]
val floats: Float64[] = [1.5]
val bytes: UInt8[] = [1u8, 9u8]
run([suite("mock", [
  test("the named type", () => [expect(toString(ints.sum())).toBe("42")]),
  test("wider results", () => [expect("${longs.sum()} ${floats.sum()}").toBe("42 42.0")]),
  test("narrower results keep the real function", () => [expect(toString(bytes.sum())).toBe("10")])
])])
"#,
    );
    assert!(ok, "got:\n{out}");

    let (ok, out) = run_test_human(
        r#"import { sum, length } from "std/array"
import { expect, toBe, suite, test, run } from "std/test"

replace sum = <T>(arr: T[]): T =>
  val last: T = arr[arr.length() - 1]
  return last

val ints: Int32[] = [1, 2, 3]
val floats: Float64[] = [1.5, 2.5]
run([suite("mock", [test("body using T", () => [expect("${ints.sum()} ${floats.sum()}").toBe("3 2.5")])])])
"#,
    );
    assert!(ok, "got:\n{out}");

    let (ok, out) = check_test_lin("import { sum } from \"std/array\"\nreplace sum = <T>(arr: T[]): String => \"x\"\n");
    assert!(!ok && out.contains("fits none of the overloads"), "got:\n{out}");
}

/// The conversions emitted inline give what the runtime's casts give, at every edge, for values known
/// at compile time and values that are not.
#[test]
fn test_numeric_conversions_at_their_edges() {
    let floats: &[(&str, f64)] = &[
        ("0.0", 0.0),
        ("3.9", 3.9),
        ("-2.9", -2.9),
        ("2147483647.0", 2147483647.0),
        ("2147483648.0", 2147483648.0),
        ("-2147483648.0", -2147483648.0),
        ("-2147483649.0", -2147483649.0),
        ("10000000000000000000000.0", 1e22),
        ("-10000000000000000000000.0", -1e22),
        ("NAN", f64::NAN),
        ("INFINITY", f64::INFINITY),
        ("-INFINITY", f64::NEG_INFINITY),
    ];
    let ints: &[i64] = &[
        0, 1, -1, 127, 128, 255, 256, -128, -129, 32767, 32768, -32768, -32769, 65535, 65536,
        2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296,
        9223372036854775807, -9223372036854775807,
    ];
    let signed = |v: i64| {
        format!(
            "{} {} {} {} {} {} {}",
            v as u8, v as i8, v as u16, v as i16, v as u32, v as i32, v as u64
        )
    };
    let unsigned = |v: u64| {
        format!(
            "{} {} {} {} {} {} {}",
            v as u8, v as i8, v as u16, v as i16, v as u32, v as i64, v
        )
    };
    let calls = |v: &str| {
        format!(
            "${{toUInt8({v})}} ${{toInt8({v})}} ${{toUInt16({v})}} ${{toInt16({v})}} ${{toUInt32({v})}}"
        )
    };

    let mut src = String::from(
        r#"import { print } from "std/io"
import { toInt8, toUInt8, toInt16, toUInt16, toUInt32, toInt32, toInt64, toUInt64, toFloat64 } from "std/number"
import { NAN, INFINITY } from "std/math"
import { range, for, reduce } from "std/iter"
import { length } from "std/array"
val signed = (v: Int64): String => "__SIGNED__ ${toInt32(v)} ${toUInt64(v)}"
val unsigned = (v: UInt64): String => "__UNSIGNED__ ${toInt64(v)} ${toUInt64(v)}"
"#,
    )
    .replace("__SIGNED__", &calls("v"))
    .replace("__UNSIGNED__", &calls("v"));
    let mut expected = Vec::new();

    src += &format!("val fs: Float64[] = [{}]\n", floats.iter().map(|f| f.0).collect::<Vec<_>>().join(", "));
    src += "fs.for(f => print(\"${toInt32(f)}\"))\n";
    expected.extend(floats.iter().map(|f| (f.1 as i32).to_string()));
    for (lit, v) in floats {
        src += &format!("print(\"${{toInt32({lit})}}\")\n");
        expected.push((*v as i32).to_string());
    }

    let list = ints.iter().map(|v| format!("{v}i64")).collect::<Vec<_>>().join(", ");
    src += &format!("val ns: Int64[] = [{list}]\n");
    src += "ns.for(n => print(signed(n)))\n";
    expected.extend(ints.iter().map(|&v| signed(v)));
    src += "ns.for(n => print(unsigned(toUInt64(n))))\n";
    expected.extend(ints.iter().map(|&v| unsigned(v as u64)));
    for &v in ints {
        src += &format!("print(\"{} ${{toInt32({v}i64)}} ${{toUInt64({v}i64)}}\")\n", calls(&format!("{v}i64")));
        expected.push(signed(v));
    }

    src += r#"val total = range(0, 1000).reduce(0i64, (acc, i) =>
  acc + toInt64(toUInt64(toInt32(fs[i % length(fs)]))) + toInt64(toUInt64(toUInt8(ns[i % length(ns)]))))
print("${total}")
print("${range(0, 1000).reduce(0.0, (acc, i) => acc + toFloat64(toInt32(ns[i % length(ns)])))}")
"#;
    let total: i64 = (0..1000usize)
        .map(|i| (floats[i % floats.len()].1 as i32) as u64 as i64 + (ints[i % ints.len()] as u8) as i64)
        .fold(0, i64::wrapping_add);
    expected.push(total.to_string());
    let sum: f64 = (0..1000usize).map(|i| (ints[i % ints.len()] as i32) as f64).sum();
    expected.push(format!("{sum:?}"));

    assert_eq!(run(&src), expected);
}

#[test]
fn test_numeric_conversions_are_not_runtime_calls() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toInt32, toUInt8 } from "std/number"
val f = (x: Float64, n: Int64): Int32 => toInt32(x) + toInt32(n) + toInt32(toUInt8(n) + 1)
print("${f(1.5, 2i64)}")
"#,
    );
    let body = ir_function(&ir, "f");
    for call in ["@lin_to_", "@lin_narrow_"] {
        assert!(!body.contains(call), "a conversion is a call:\n{body}");
    }
}

// A runtime function declared `Scalar | Null` or `Scalar | Error` returns a register pair, not a box
// (`lin_ir::repr::has_pair_abi`): the result still behaves wherever it is stored or tested.
#[test]
fn test_runtime_union_results_returned_as_pairs() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map } from "std/iter"
import { push } from "std/array"
import { tryParseInt32, tryParseInt64, tryParseUInt8, tryParseUInt16, tryParseUInt32, tryParseUInt64, tryParseFloat32, tryParseFloat64, parseFloat64, parseFloat32 } from "std/number"
import { fromIso, parse } from "std/time"

val texts = ["0", "-0", "+5", "42", " 42 ", "\t-7\n", "007", "255", "256", "65535", "65536", "4294967295", "4294967296", "2147483647", "2147483648", "-2147483648", "9223372036854775807", "-9223372036854775808", "18446744073709551615", "18446744073709551616", "3.5", " -0.25e3 ", "1e400", "-1e400", "nan", "NaN", "inf", " inf ", "-inf", "infinity", "", " ", "abc", "1 2", "12abc", ".5", "5.", "1_0"]

val show = (s: String): String =>
  "[${s}] ${toString(tryParseInt32(s))} ${toString(tryParseInt64(s))} ${toString(tryParseUInt8(s))} ${toString(tryParseUInt16(s))} ${toString(tryParseUInt32(s))} ${toString(tryParseUInt64(s))} ${toString(tryParseFloat32(s))} ${toString(tryParseFloat64(s))} ${if tryParseFloat64(s) == null then "-" else toString(parseFloat64(s))} ${if tryParseFloat32(s) == null then "-" else toString(parseFloat32(s))}"

texts.for(s => print(show(s)))

var keep: Int32 | Null = null
val run = (s: String): Null =>
  val n = tryParseInt32(s)
  val held: Int32 | String | Null = n
  val list = [tryParseInt32(s), tryParseInt32("x"), tryParseInt32("9")]
  val wide: AnyVal = tryParseInt64(s)
  val f = () => n
  keep = tryParseInt32(s)
  val m: { String: Float64 | Null } = {}
  m["a"] = tryParseFloat64(s)
  val d = tryParseUInt8(s) ?? 3
  val eq = tryParseInt32(s) == 42
  val ne = tryParseInt32(s) != null
  val is32 = if tryParseInt32(s) is Int32 then "int" else "null"
  val got = match tryParseUInt32(s)
    is Null => "none"
    else => "some"
  print("${toString(held)} ${toString(list)} ${toString(wide)} ${toString(f())} ${toString(keep)} ${toString(m)} ${toString(d)} ${toString(eq)} ${toString(ne)} ${is32} ${got}")
  return null

["42", "x", "-1", "300"].for(s => run(s))
print(toString(range(0, 5).map(i => tryParseInt32("${i}") ?? -1)))
val collected: (Int64 | Null)[] = []
["1", "no"].for(s => push(collected, tryParseInt64(s)))
print(toString(collected))

val t = fromIso("2024-01-02T03:04:05Z")
print(toString(t))
val bad = fromIso("nonsense")
print(toString(bad))
val both = (s: String): Null =>
  val r = fromIso(s)
  val stored: AnyVal = r
  val all = [r, fromIso(s)]
  val g = () => r
  val text = match r
    is Int64 => "ms ${toString(r)}"
    else => "err ${r["message"]}"
  print("${text} | ${toString(stored)} | ${toString(all)} | ${toString(g())} | ${toString(r == 0)} ${toString(r is Int64)}")
  return null
both("1970-01-01T00:00:01Z")
both("bad")
print(toString(parse("2024-03-04", "%Y-%m-%d")))
"##;
    let want = vec![
        r#"[0] 0 0 0 0 0 0 0.0 0.0 0.0 0.0"#,
        r#"[-0] 0 0 null null null null -0.0 -0.0 -0.0 -0.0"#,
        r#"[+5] 5 5 5 5 5 5 5.0 5.0 5.0 5.0"#,
        r#"[42] 42 42 42 42 42 42 42.0 42.0 42.0 42.0"#,
        r#"[ 42 ] 42 42 42 42 42 42 42.0 42.0 42.0 42.0"#,
        r#"[	-7"#,
        r#"] -7 -7 null null null null -7.0 -7.0 -7.0 -7.0"#,
        r#"[007] 7 7 7 7 7 7 7.0 7.0 7.0 7.0"#,
        r#"[255] 255 255 255 255 255 255 255.0 255.0 255.0 255.0"#,
        r#"[256] 256 256 null 256 256 256 256.0 256.0 256.0 256.0"#,
        r#"[65535] 65535 65535 null 65535 65535 65535 65535.0 65535.0 65535.0 65535.0"#,
        r#"[65536] 65536 65536 null null 65536 65536 65536.0 65536.0 65536.0 65536.0"#,
        r#"[4294967295] null 4294967295 null null 4294967295 4294967295 4294967300.0 4294967295.0 4294967295.0 4294967300.0"#,
        r#"[4294967296] null 4294967296 null null null 4294967296 4294967300.0 4294967296.0 4294967296.0 4294967300.0"#,
        r#"[2147483647] 2147483647 2147483647 null null 2147483647 2147483647 2147483600.0 2147483647.0 2147483647.0 2147483600.0"#,
        r#"[2147483648] null 2147483648 null null 2147483648 2147483648 2147483600.0 2147483648.0 2147483648.0 2147483600.0"#,
        r#"[-2147483648] -2147483648 -2147483648 null null null null -2147483600.0 -2147483648.0 -2147483648.0 -2147483600.0"#,
        r#"[9223372036854775807] null 9223372036854775807 null null null 9223372036854775807 9223372000000000000 9223372036854776000 9223372036854776000 9223372000000000000"#,
        r#"[-9223372036854775808] null -9223372036854775808 null null null null -9223372000000000000 -9223372036854776000 -9223372036854776000 -9223372000000000000"#,
        r#"[18446744073709551615] null null null null null 18446744073709551615 18446744000000000000 18446744073709552000 18446744073709552000 18446744000000000000"#,
        r#"[18446744073709551616] null null null null null null 18446744000000000000 18446744073709552000 18446744073709552000 18446744000000000000"#,
        r#"[3.5] null null null null null null 3.5 3.5 3.5 3.5"#,
        r#"[ -0.25e3 ] null null null null null null -250.0 -250.0 -250.0 -250.0"#,
        r#"[1e400] null null null null null null inf inf inf inf"#,
        r#"[-1e400] null null null null null null -inf -inf -inf -inf"#,
        r#"[nan] null null null null null null NaN NaN NaN NaN"#,
        r#"[NaN] null null null null null null NaN NaN NaN NaN"#,
        r#"[inf] null null null null null null inf inf inf inf"#,
        r#"[ inf ] null null null null null null inf inf inf inf"#,
        r#"[-inf] null null null null null null -inf -inf -inf -inf"#,
        r#"[infinity] null null null null null null inf inf inf inf"#,
        r#"[] null null null null null null null null - -"#,
        r#"[ ] null null null null null null null null - -"#,
        r#"[abc] null null null null null null null null - -"#,
        r#"[1 2] null null null null null null null null - -"#,
        r#"[12abc] null null null null null null null null - -"#,
        r#"[.5] null null null null null null 0.5 0.5 0.5 0.5"#,
        r#"[5.] null null null null null null 5.0 5.0 5.0 5.0"#,
        r#"[1_0] null null null null null null null null - -"#,
        r#"42 [42, null, 9] 42 42 42 {"a": 42.0} 42 true true int some"#,
        r#"null [null, null, 9] null null null {"a": null} 3 false false null none"#,
        r#"-1 [-1, null, 9] -1 -1 -1 {"a": -1.0} 3 false true int none"#,
        r#"300 [300, null, 9] 300 300 300 {"a": 300.0} 3 false true int some"#,
        r#"[0, 1, 2, 3, 4]"#,
        r#"[1, null]"#,
        r#"1704164645000"#,
        r#"{"type": "error", "message": "invalid ISO 8601 datetime: "nonsense""}"#,
        r#"ms 1000 | 1000 | [1000, 1000] | 1000 | false true"#,
        r#"err invalid ISO 8601 datetime: "bad" | {"type": "error", "message": "invalid ISO 8601 datetime: "bad""} | [{"type": "error", "message": "invalid ISO 8601 datetime: "bad""}, {"type": "error", "message": "invalid ISO 8601 datetime: "bad""}] | {"type": "error", "message": "invalid ISO 8601 datetime: "bad""} | false false"#,
        r#"1709510400000"#,
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_csv_streamed_rows_with_awkward_input() {
    let dir = tempfile::tempdir().unwrap();
    let small = dir.path().join("small.csv");
    std::fs::write(&small, "\u{feff}k,v,w\r\n\"a,b\",\"c\"\"d\",\"e\r\nf\"\r\n\r\ng\r\nh,i,j,extra\né,\"\",\"x\"y").unwrap();
    let semi = dir.path().join("semi.csv");
    std::fs::write(&semi, "k;v\n1,5;\"a;b\"\n").unwrap();
    // Larger than one read chunk, so records and quoted fields straddle chunk boundaries.
    let large = dir.path().join("large.csv");
    let mut text = String::from("k,v,w\n");
    for i in 0..20000 {
        text.push_str(&format!("key{i},\"q\"\"{i}\n\",{i}\n"));
    }
    std::fs::write(&large, text).unwrap();

    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ readStream }} from "std/stream"
import {{ rows, recordRows }} from "std/csv"
import {{ toString, replace }} from "std/string"
import {{ for }} from "std/iter"
import {{ length }} from "std/array"

val show = (s: String): Null => print(s.replace("\r", "R").replace("\n", "N"))

readStream("{small}").rows().for(r => show("${{length(r)}} ${{toString(r)}}"))
readStream("{small}").recordRows().for(r => show(toString(r)))
readStream("{small}").recordRows({{ "columns": ["w", "k", "none"] }}).for(r => show(toString(r)))
readStream("{semi}").recordRows({{ "delimiter": ";" }}).for(r => show(toString(r)))
var count = 0
var chars = 0
readStream("{large}").recordRows({{ "columns": ["k", "v"] }}).for(r =>
  count = count + 1
  chars = chars + length(r["k"] ?? "") + length(r["v"] ?? "")
)
print("${{count}} ${{chars}}")
"#,
        small = small.display(),
        semi = semi.display(),
        large = large.display(),
    );
    let chars: usize = (0..20000).map(|i: usize| 3 + 3 + 2 * i.to_string().len()).sum();
    assert_eq!(
        run(&src),
        vec![
            "3 [\"\u{feff}k\", \"v\", \"w\"]".to_string(),
            "3 [\"a,b\", \"c\"d\", \"eRNf\"]".to_string(),
            "1 [\"\"]".to_string(),
            "1 [\"g\"]".to_string(),
            "4 [\"h\", \"i\", \"j\", \"extra\"]".to_string(),
            "3 [\"é\", \"\", \"xy\"]".to_string(),
            "{\"\u{feff}k\": \"a,b\", \"v\": \"c\"d\", \"w\": \"eRNf\"}".to_string(),
            "{\"\u{feff}k\": \"\"}".to_string(),
            "{\"\u{feff}k\": \"g\"}".to_string(),
            "{\"\u{feff}k\": \"h\", \"v\": \"i\", \"w\": \"j\"}".to_string(),
            "{\"\u{feff}k\": \"é\", \"v\": \"\", \"w\": \"xy\"}".to_string(),
            // The first header name starts with the byte order mark, so no row has a "k".
            "{\"w\": \"eRNf\"}".to_string(),
            "{}".to_string(),
            "{}".to_string(),
            "{\"w\": \"j\"}".to_string(),
            "{\"w\": \"xy\"}".to_string(),
            "{\"k\": \"1,5\", \"v\": \"a;b\"}".to_string(),
            format!("20000 {chars}"),
        ]
    );
}

/// Every way a consumer can keep, share or change a row of `recordRows`, whose map is filled again
/// for the next row when nobody did.
const CSV_ROW_REUSE_PROG: &str = r###"import { print } from "std/io"
import { writeFile } from "std/fs"
import { readStream, collect } from "std/stream"
import { recordRows } from "std/csv"
import { toString, join } from "std/string"
import { length, push } from "std/array"
import { keys } from "std/object"
import { for, range, map, take, takeWhile, sliding } from "std/iter"
import { async, await, frozen } from "std/async"

type Row = { String: String }

val path = "{PATH}"
val lines = range(0, 12).map(i =>
  if i == 7 then "short${i}" else "k${i},value ${i / 3},${i % 2}"
)
writeFile(path, "k,v,w\n${lines.join("\n")}\n")

val source = () => readStream(path).recordRows()

// Kept nothing: each row is itself.
source().for(r => print(toString(r)))

// Kept in a list, a variable, a closure and as AnyVal.
val kept: Row[] = []
source().for(r =>
  if (r["w"] ?? "") == "0" then kept.push(r)
)
print(toString(kept))

var last: Row = {}
var seen = ""
source().for(r =>
  seen = "${seen}${last["k"] ?? "-"};"
  if (r["w"] ?? "") == "1" then last = r
)
print("${seen} ${toString(last)}")

val readers: (() => String)[] = []
source().for(r => readers.push(() => "${r["k"] ?? ""}=${r["v"] ?? ""}"))
print(readers.map(f => f()).join("|"))

val anys: AnyVal[] = []
source().for(r => anys.push(r))
print(toString(anys))

// Kept frozen, and by another thread.
val cold: Row[] = []
source().for(r => cold.push(frozen(r)))
print(toString(cold))

val tasks: Promise<String>[] = []
source().for(r => tasks.push(async(() => "${r["k"] ?? ""}/${r["v"] ?? ""}")))
print(tasks.map(t => toString(await(t))).join("|"))

// Values that leave the row.
val values: String[] = []
source().for(r => values.push(r["v"] ?? "?"))
print(values.join("|"))

// Writes to a row, then drops it: none of it shows in the next one.
source().for(r =>
  print("${toString(r)} ${toString(keys(r))}")
  r["extra"] = "added ${r["k"] ?? ""}"
  r["k"] = "changed"
)
var n = 0
source().for(r =>
  print(toString(r))
  r["v"] = if n % 2 == 0 then "value ${(n + 1) / 3}" else "other ${n}"
  n = n + 1
)

// Projected, kept alternately.
val some: Row[] = []
var m = 0
readStream(path).recordRows({ "columns": ["v", "k"] }).for(r =>
  if m % 3 == 0 then some.push(r) else print(toString(r))
  m = m + 1
)
print(toString(some))

val collected = readStream(path).recordRows().collect()
print(toString(collected))
print(toString(source().sliding(3).take(3).collect()))

// Kept in a map.
val byValue: { String: Row } = {}
source().for(r => byValue[r["v"] ?? "none"] = r)
print(toString(byValue))

// Two streams over the file, one read inside the other: each keeps its own row.
var outerRows = 0
source().for(a =>
  val before = toString(a)
  var inner = ""
  source().take(3).for(b => inner = "${inner}${b["k"] ?? "-"}${a["k"] ?? "-"};")
  if outerRows < 3 || a["k"] == "short7" then print("${before} ${inner} ${toString(a)}")
  outerRows = outerRows + 1
)

// A shorter row after a longer one has none of its values.
source().for(r => print("${r["k"] ?? "-"} ${r["v"] ?? "-"} ${r["w"] ?? "-"} ${length(keys(r))}"))

// A fault halfway through, with a row kept and one not.
val task = async(() =>
  var seenRows = 0
  val outcome = source().for(r =>
    seenRows = seenRows + 1
    val beforeFault: Row[] = [r]
    val one: Int32[] = [1]
    if seenRows == 5 then print("${toString(beforeFault)} ${toString(one[seenRows])}")
  )
  print("finished ${seenRows} ${outcome is Error}")
)
print(if await(task) is Error then "faulted" else "finished")

// Stopped early.
print(toString(source().take(2).collect()))
print(toString(source().takeWhile((r, _) => r["k"] != "k3").collect()))

// Duplicate header names.
writeFile(path, "k,k\n1,2\n3,4\n5,4\n")
source().for(r => print(toString(r)))
"###;

const CSV_ROW_REUSE_OUT: &str = r###"{"k": "k0", "v": "value 0", "w": "0"}
{"k": "k1", "v": "value 0", "w": "1"}
{"k": "k2", "v": "value 0", "w": "0"}
{"k": "k3", "v": "value 1", "w": "1"}
{"k": "k4", "v": "value 1", "w": "0"}
{"k": "k5", "v": "value 1", "w": "1"}
{"k": "k6", "v": "value 2", "w": "0"}
{"k": "short7"}
{"k": "k8", "v": "value 2", "w": "0"}
{"k": "k9", "v": "value 3", "w": "1"}
{"k": "k10", "v": "value 3", "w": "0"}
{"k": "k11", "v": "value 3", "w": "1"}
[{"k": "k0", "v": "value 0", "w": "0"}, {"k": "k2", "v": "value 0", "w": "0"}, {"k": "k4", "v": "value 1", "w": "0"}, {"k": "k6", "v": "value 2", "w": "0"}, {"k": "k8", "v": "value 2", "w": "0"}, {"k": "k10", "v": "value 3", "w": "0"}]
-;-;k1;k1;k3;k3;k5;k5;k5;k5;k9;k9; {"k": "k11", "v": "value 3", "w": "1"}
k0=value 0|k1=value 0|k2=value 0|k3=value 1|k4=value 1|k5=value 1|k6=value 2|short7=|k8=value 2|k9=value 3|k10=value 3|k11=value 3
[{"k": "k0", "v": "value 0", "w": "0"}, {"k": "k1", "v": "value 0", "w": "1"}, {"k": "k2", "v": "value 0", "w": "0"}, {"k": "k3", "v": "value 1", "w": "1"}, {"k": "k4", "v": "value 1", "w": "0"}, {"k": "k5", "v": "value 1", "w": "1"}, {"k": "k6", "v": "value 2", "w": "0"}, {"k": "short7"}, {"k": "k8", "v": "value 2", "w": "0"}, {"k": "k9", "v": "value 3", "w": "1"}, {"k": "k10", "v": "value 3", "w": "0"}, {"k": "k11", "v": "value 3", "w": "1"}]
[{"k": "k0", "v": "value 0", "w": "0"}, {"k": "k1", "v": "value 0", "w": "1"}, {"k": "k2", "v": "value 0", "w": "0"}, {"k": "k3", "v": "value 1", "w": "1"}, {"k": "k4", "v": "value 1", "w": "0"}, {"k": "k5", "v": "value 1", "w": "1"}, {"k": "k6", "v": "value 2", "w": "0"}, {"k": "short7"}, {"k": "k8", "v": "value 2", "w": "0"}, {"k": "k9", "v": "value 3", "w": "1"}, {"k": "k10", "v": "value 3", "w": "0"}, {"k": "k11", "v": "value 3", "w": "1"}]
k0/value 0|k1/value 0|k2/value 0|k3/value 1|k4/value 1|k5/value 1|k6/value 2|short7/|k8/value 2|k9/value 3|k10/value 3|k11/value 3
value 0|value 0|value 0|value 1|value 1|value 1|value 2|?|value 2|value 3|value 3|value 3
{"k": "k0", "v": "value 0", "w": "0"} ["k", "v", "w"]
{"k": "k1", "v": "value 0", "w": "1"} ["k", "v", "w"]
{"k": "k2", "v": "value 0", "w": "0"} ["k", "v", "w"]
{"k": "k3", "v": "value 1", "w": "1"} ["k", "v", "w"]
{"k": "k4", "v": "value 1", "w": "0"} ["k", "v", "w"]
{"k": "k5", "v": "value 1", "w": "1"} ["k", "v", "w"]
{"k": "k6", "v": "value 2", "w": "0"} ["k", "v", "w"]
{"k": "short7"} ["k"]
{"k": "k8", "v": "value 2", "w": "0"} ["k", "v", "w"]
{"k": "k9", "v": "value 3", "w": "1"} ["k", "v", "w"]
{"k": "k10", "v": "value 3", "w": "0"} ["k", "v", "w"]
{"k": "k11", "v": "value 3", "w": "1"} ["k", "v", "w"]
{"k": "k0", "v": "value 0", "w": "0"}
{"k": "k1", "v": "value 0", "w": "1"}
{"k": "k2", "v": "value 0", "w": "0"}
{"k": "k3", "v": "value 1", "w": "1"}
{"k": "k4", "v": "value 1", "w": "0"}
{"k": "k5", "v": "value 1", "w": "1"}
{"k": "k6", "v": "value 2", "w": "0"}
{"k": "short7"}
{"k": "k8", "v": "value 2", "w": "0"}
{"k": "k9", "v": "value 3", "w": "1"}
{"k": "k10", "v": "value 3", "w": "0"}
{"k": "k11", "v": "value 3", "w": "1"}
{"k": "k1", "v": "value 0"}
{"k": "k2", "v": "value 0"}
{"k": "k4", "v": "value 1"}
{"k": "k5", "v": "value 1"}
{"k": "short7"}
{"k": "k8", "v": "value 2"}
{"k": "k10", "v": "value 3"}
{"k": "k11", "v": "value 3"}
[{"k": "k0", "v": "value 0"}, {"k": "k3", "v": "value 1"}, {"k": "k6", "v": "value 2"}, {"k": "k9", "v": "value 3"}]
[{"k": "k0", "v": "value 0", "w": "0"}, {"k": "k1", "v": "value 0", "w": "1"}, {"k": "k2", "v": "value 0", "w": "0"}, {"k": "k3", "v": "value 1", "w": "1"}, {"k": "k4", "v": "value 1", "w": "0"}, {"k": "k5", "v": "value 1", "w": "1"}, {"k": "k6", "v": "value 2", "w": "0"}, {"k": "short7"}, {"k": "k8", "v": "value 2", "w": "0"}, {"k": "k9", "v": "value 3", "w": "1"}, {"k": "k10", "v": "value 3", "w": "0"}, {"k": "k11", "v": "value 3", "w": "1"}]
[[{"k": "k0", "v": "value 0", "w": "0"}, {"k": "k1", "v": "value 0", "w": "1"}, {"k": "k2", "v": "value 0", "w": "0"}], [{"k": "k1", "v": "value 0", "w": "1"}, {"k": "k2", "v": "value 0", "w": "0"}, {"k": "k3", "v": "value 1", "w": "1"}], [{"k": "k2", "v": "value 0", "w": "0"}, {"k": "k3", "v": "value 1", "w": "1"}, {"k": "k4", "v": "value 1", "w": "0"}]]
{"value 0": {"k": "k2", "v": "value 0", "w": "0"}, "value 1": {"k": "k5", "v": "value 1", "w": "1"}, "value 2": {"k": "k8", "v": "value 2", "w": "0"}, "none": {"k": "short7"}, "value 3": {"k": "k11", "v": "value 3", "w": "1"}}
{"k": "k0", "v": "value 0", "w": "0"} k0k0;k1k0;k2k0; {"k": "k0", "v": "value 0", "w": "0"}
{"k": "k1", "v": "value 0", "w": "1"} k0k1;k1k1;k2k1; {"k": "k1", "v": "value 0", "w": "1"}
{"k": "k2", "v": "value 0", "w": "0"} k0k2;k1k2;k2k2; {"k": "k2", "v": "value 0", "w": "0"}
{"k": "short7"} k0short7;k1short7;k2short7; {"k": "short7"}
k0 value 0 0 3
k1 value 0 1 3
k2 value 0 0 3
k3 value 1 1 3
k4 value 1 0 3
k5 value 1 1 3
k6 value 2 0 3
short7 - - 1
k8 value 2 0 3
k9 value 3 1 3
k10 value 3 0 3
k11 value 3 1 3
finished 5 true
finished
[{"k": "k0", "v": "value 0", "w": "0"}, {"k": "k1", "v": "value 0", "w": "1"}]
[{"k": "k0", "v": "value 0", "w": "0"}, {"k": "k1", "v": "value 0", "w": "1"}, {"k": "k2", "v": "value 0", "w": "0"}]
{"k": "2"}
{"k": "4"}
{"k": "4"}
"###;

#[test]
fn test_csv_rows_that_are_kept_or_changed_do_not_leak_into_later_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.csv");
    let src = CSV_ROW_REUSE_PROG.replace("{PATH}", &path.display().to_string());
    let expected: Vec<&str> = CSV_ROW_REUSE_OUT.lines().collect();
    assert_eq!(run(&src), expected);
    if let Some(lines) = run_asan_case(&src, true, true) {
        assert_eq!(lines, expected);
    }
}

#[test]
fn test_csv_reused_rows_do_not_leak() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.csv").display().to_string();
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"import {{ print }} from "std/io"
import {{ writeFile }} from "std/fs"
import {{ readStream }} from "std/stream"
import {{ recordRows }} from "std/csv"
import {{ join }} from "std/string"
import {{ push, length }} from "std/array"
import {{ for, range, map }} from "std/iter"

writeFile("{path}", "k,v\n${{range(0, {n}).map(i => "a${{i % 3}},b").join("\n")}}\n")
var total = 0
range(0, 3).for(_ =>
  val kept: {{ String: String }}[] = []
  var n = 0
  readStream("{path}").recordRows().for(r =>
    if n % 4 == 0 then kept.push(r)
    if n % 4 == 2 then r["extra"] = "x ${{n % 3}}"
    n = n + 1
  )
  total = total + length(kept)
)
print("${{total > 0}}")
"#
            )
        },
        "csv_row_reuse",
    );
}

/// Fields either side of the eight bytes compared and interned as one word, each following one it
/// differs from in one byte or in trailing NULs only.
#[test]
fn test_csv_short_fields_keep_their_exact_bytes() {
    let values = [
        "", "\0", "\0\0", "abcdefg", "abcdefg\0", "abcdefgh", "abcdefgh\0", "abcdefghi",
        "abcdefgi", "a", "a\0", "é", "12345678", "12345679", "",
    ];
    let row = |i: usize| (values[i % values.len()], values[(i + 1) % values.len()]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("short.csv");
    let lines: Vec<String> = (0..4 * values.len()).map(|i| format!("{},{}", row(i / 2).0, row(i / 2).1)).collect();
    std::fs::write(&path, format!("k,v\n{}", lines.join("\n"))).unwrap();

    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ readStream, collect }} from "std/stream"
import {{ recordRows }} from "std/csv"
import {{ toJson }} from "std/json"
import {{ for }} from "std/iter"

val source = () => readStream("{path}").recordRows()
source().for(r => print(toJson(r)))
val kept = source().collect()
if kept is Error then print(kept["message"]) else kept.for(r => print(toJson(r)))
"#,
        path = path.display(),
    );
    let quoted = |s: &str| format!("\"{}\"", s.replace('\0', "\\u0000"));
    let expected: Vec<String> = (0..4 * values.len())
        .map(|i| format!("{{\"k\":{},\"v\":{}}}", quoted(row(i / 2).0), quoted(row(i / 2).1)))
        .collect();
    assert_eq!(run(&src), [&expected[..], &expected[..]].concat());
}

/// A column that is new on every row stops being interned: the values are still right however the
/// rows are consumed, and they are freed, so what is left live stays far below the row count.
#[test]
fn test_csv_unique_column_stops_growing_the_intern_table() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unique.csv");
    let mut text = String::from("id,kind\n");
    for i in 0..100_000 {
        text.push_str(&format!("id-{i},k{}\n", i % 3));
    }
    std::fs::write(&path, text).unwrap();

    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ readStream }} from "std/stream"
import {{ recordRows }} from "std/csv"
import {{ for }} from "std/iter"
import {{ push, length }} from "std/array"

val source = () => readStream("{path}").recordRows()
var n = 0
var wrong = 0
source().for(r =>
  if r["id"] != "id-${{n}}" || r["kind"] != "k${{n % 3}}" then wrong = wrong + 1
  n = n + 1
)
print("${{n}} ${{wrong}}")

val rows: {{ String: String }}[] = []
val ids: String[] = []
var m = 0
source().for(r =>
  if m % 9000 == 0 then rows.push(r)
  if m % 9000 == 1 then ids.push(r["id"] ?? "")
  m = m + 1
)
rows.for(r => print("${{r["id"] ?? ""}},${{r["kind"] ?? ""}}"))
ids.for(id => print(id))
"#,
        path = path.display(),
    );
    let mut expected = vec!["100000 0".to_string()];
    expected.extend((0..100_000).step_by(9000).map(|i| format!("id-{i},k{}", i % 3)));
    expected.extend((0..100_000).skip(1).step_by(9000).map(|i| format!("id-{i}")));
    assert_eq!(run(&src), expected);
    if let Some(live) = live_allocs_with_leak_runtime(&src, "csv_unique_column") {
        // Each of the two readers adds up to 28,928 strings before it stops.
        assert!(live < 80_000, "{live} allocations still live after 100000 unique values");
    }
}

/// Rows and fields of a column that has stopped interning are ordinary counted strings: they are
/// taken across threads in both directions, held in each kind of shared value, used as keys, and
/// read after their reader has gone.
#[test]
fn test_csv_counted_values_cross_threads() {
    let dir = tempfile::tempdir().unwrap();
    // A unique column stops interning at row 28,928, so the later picked rows hold counted strings.
    let path = dir.path().join("unique.csv");
    let mut text = String::from("id,kind\n");
    for i in 0..45_000 {
        text.push_str(&format!("id-{i},k{}\n", i % 3));
    }
    std::fs::write(&path, text).unwrap();

    let program = |rounds: usize| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ readStream, promise }} from "std/stream"
import {{ recordRows }} from "std/csv"
import {{ for, map, filter, range }} from "std/iter"
import {{ push }} from "std/array"
import {{ keys }} from "std/object"
import {{ join }} from "std/string"
import {{ async, await, worker, request, message, close, Worker, shared, get, set, withLock, frozen }} from "std/async"

type Row = {{ String: String }}

val picked = (id: String): Boolean =>
  return id == "id-0" || id == "id-28000" || id == "id-30000" || id == "id-37000" || id == "id-44999"

val show = (r: Row): String => "${{r["id"] ?? ""}},${{r["kind"] ?? ""}}"
val showAll = (rs: Row[]): String => rs.map(show).join(" ")

// Each reader is gone when these return.
val rows = (): Row[] =>
  val out: Row[] = []
  readStream("{path}").recordRows().for(r => if picked(r["id"] ?? "") then out.push(r))
  return out
val ids = (): String[] =>
  val out: String[] = []
  readStream("{path}").recordRows().for(r => if picked(r["id"] ?? "") then out.push(r["id"] ?? ""))
  return out
val byId = (rs: Row[]): {{ String: Row }} =>
  val out: {{ String: Row }} = {{}}
  rs.for(r => out[r["id"] ?? ""] = r)
  return out

val here = rows()
print(showAll(here))

// Made on a thread that has ended.
val madeRows = await(async(() => rows()))
if madeRows is Error then print("failed") else print(showAll(madeRows))
val madeIds = await(async(() => ids()))
if madeIds is Error then print("failed") else print(madeIds.join(" "))
val madeIndex = await(async(() => frozen(byId(rows()))))
if madeIndex is Error then print("failed") else print("${{keys(madeIndex).join(" ")}} ${{showAll(keys(madeIndex).map(k => madeIndex[k] ?? {{}}))}}")
val cell = shared(here)
val stored = await(async(() => set(cell, rows())))
if stored is Error then print("failed") else print(showAll(get(cell)))

// A pipeline driven on its own thread.
val collected = shared([""])
val piped = readStream("{path}").recordRows()
  .map(r => r["id"] ?? "")
  .filter(picked)
  .map(id => collected.withLock(all => all.push(id)))
  .promise()
val done = await(piped)
if done is Error then print("failed") else print(get(collected).join(" "))

// Keeps every row it is sent and answers with all it holds.
val keeping = (): Worker<Row, String> =>
  val held: Row[] = []
  return worker((r: Row): String =>
    if (r["id"] ?? "") != "" then held.push(r)
    return showAll(held)
  , () => null)

// Taken into a thread and back.
val cross = (): Null =>
  val joined = await(async(() => here.map(r => r["id"] ?? "").join(" ")))
  if joined is Error then print("failed") else print(joined)
  val index = byId(here)
  val looked = await(async(() => keys(index).map(k => show(index[k] ?? {{}})).join(" ")))
  if looked is Error then print("failed") else print(looked)

  val echo = worker((r: Row): Row => r, () => null)
  val ask = (r: Row): Null =>
    val back = request(echo, r)
    if back is Error then print("failed") else print(show(back))
  here.for(ask)
  close(echo)
  val keeper = keeping()
  here.for(r => message(keeper, r))
  val all = request(keeper, {{}})
  if all is Error then print("failed") else print(all)
  close(keeper)

  val box = shared(here)
  val read = await(async(() => showAll(get(box))))
  if read is Error then print("failed") else print(read)

range(0, {rounds}).for(_ => cross())

// Freezing makes the values themselves immortal, so it comes last.
val still = frozen(here)
val seen = await(async(() => showAll(still)))
if seen is Error then print("failed") else print(seen)
"#,
            path = path.display(),
        )
    };

    let numbers = [0, 28000, 30000, 37000, 44999];
    let all = numbers.map(|i| format!("id-{i},k{}", i % 3)).join(" ");
    let ids = numbers.map(|i| format!("id-{i}")).join(" ");
    let mut expected = vec![all.clone(), all.clone(), ids.clone(), format!("{ids} {all}"), all.clone(), format!(" {ids}")];
    expected.extend([ids.clone(), all.clone()]);
    expected.extend(numbers.map(|i| format!("id-{i},k{}", i % 3)));
    expected.extend([all.clone(), all.clone(), all.clone()]);

    assert_eq!(run(&program(1)), expected);
    // The same rows are read in both runs, so a value left behind by a crossing shows.
    if let (Some(once), Some(often)) = (
        live_allocs_with_leak_runtime(&program(1), "csv_counted_threads_once"),
        live_allocs_with_leak_runtime(&program(11), "csv_counted_threads_often"),
    ) {
        assert!(often < once + 100, "{once} live after one round, {often} after eleven");
    }
}

#[test]
fn test_csv_row_maps_are_reused_when_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.csv").display().to_string();
    let src = format!(
        r#"import {{ writeFile }} from "std/fs"
import {{ readStream }} from "std/stream"
import {{ recordRows }} from "std/csv"
import {{ join }} from "std/string"
import {{ for, range, map }} from "std/iter"

writeFile("{path}", "k,v\n${{range(0, 2000).map(_ => "a,b").join("\n")}}\n")
readStream("{path}").recordRows().for(r => r["k"])
"#
    );
    let Some((_, total)) = leak_counts_with_leak_runtime_env(&src, "csv_row_map_reuse", &[]) else {
        return;
    };
    // A box for each row and the program around the loop; a map for each row is four more.
    assert!(total < 6000, "{total} allocations for 2000 rows");
}

/// A thunk's captures are copied for its thread when it is spawned, so the row it was given can be
/// filled again while the task runs.
#[test]
fn test_csv_rows_handled_by_async_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.csv").display().to_string();
    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ writeFile }} from "std/fs"
import {{ readStream }} from "std/stream"
import {{ recordRows }} from "std/csv"
import {{ join }} from "std/string"
import {{ push, length }} from "std/array"
import {{ for, range, map, filter }} from "std/iter"
import {{ async, await, frozen }} from "std/async"

writeFile("{path}", "k,v\n${{range(0, 2000).map(i => "key${{i}},value${{i}}").join("\n")}}\n")

val tasks: Promise<String>[] = []
readStream("{path}").recordRows().for(r => tasks.push(async(() => "${{r["k"] ?? ""}},${{r["v"] ?? ""}}")))
val seen = tasks.map(t => await(t))
print("${{length(seen)}} ${{length(range(0, 2000).filter(i => seen[i] == "key${{i}},value${{i}}"))}}")

val held: Promise<{{ String: String }}>[] = []
readStream("{path}").recordRows().for(r => held.push(async(() => r)))
val back = held.map(t => await(t))
val sameValue = (row: {{ String: String }} | Error, i: Int32): Boolean =>
  return if row is Error then false else row["v"] == "value${{i}}"
print("${{length(range(0, 2000).filter(i => sameValue(back[i], i)))}}")
"#
    );
    let expected = vec!["2000 2000".to_string(), "2000".to_string()];
    assert_eq!(run(&src), expected);
    if let Some(lines) = run_asan_case(&src, true, true) {
        assert_eq!(lines, expected);
    }
}

/// `linesMax` limits each line, not the bytes read ahead: lines up to the cap come through wherever
/// the reads end, and those before an over-long line come out before its error.
#[test]
fn test_lines_max_measures_each_line() {
    let dir = workspace_root().join("target");
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let write = |name: &str, content: String| {
        let path = dir.join(format!("lin_lines_max_{id}_{name}"));
        fs::write(&path, content).unwrap();
        path.to_string_lossy().into_owned()
    };
    let x = |n: usize| "x".repeat(n);
    let files = [
        write("short", "ab\ncd\n".repeat(50_000)),
        write("exact", format!("{}\n{}\r\n{}\r{}", x(100), x(100), x(100), x(100))),
        write("over", format!("a\nb\n{}\nc\n", x(101))),
        write("over_last", format!("a\n{}", x(101))),
        write("long", format!("a\n{}\r\nb\n{}", x(200_000), x(200_000))),
        write("long_over", format!("a\n{}\n", x(200_001))),
        write("split_crlf", format!("{}\r\n{}\r\nz", x(65_535), x(65_535))),
    ];
    let caps = [100, 100, 100, 100, 200_000, 200_000, 65_535];
    let calls: String = files.iter().zip(caps).map(|(f, cap)| format!("show(\"{f}\", {cap})\n")).collect();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ length }} from "std/array"
import {{ readStream, linesMax }} from "std/stream"
import {{ for }} from "std/iter"

val show = (path: String, cap: Int32): Null =>
  var n = 0
  var bytes = 0
  val r = readStream(path).linesMax(cap).for(l =>
    n = n + 1
    bytes = bytes + l.length())
  print("${{toString(n)}} ${{toString(bytes)}} ${{if r is Error then "error" else "ok"}}")
  return null

{calls}"#
    ));
    for f in &files {
        let _ = fs::remove_file(f);
    }
    assert_eq!(
        out,
        [
            "100000 200000 ok",
            "4 400 ok",
            "2 2 error",
            "1 1 error",
            "4 400002 ok",
            "1 1 error",
            "3 131071 ok",
        ]
    );
}

// A runtime function declared `Scalar | Null` or `Scalar | Error` returns a register pair, not a box
// (`lin_ir::repr::has_pair_abi`): the result still behaves wherever it is stored or tested.

/// Compiled templates are reused: each render still sees its own template and data, past the number
/// kept, and a template that does not parse reports its error every time.
#[test]
fn test_templates_rendered_repeatedly_and_in_turn() {
    let src = r#"import { print } from "std/io"
import { range, reduce } from "std/iter"
import { renderWith } from "std/template"
val draw = (tpl: String, n: Int32): String =>
  val out = renderWith(tpl, { "n": n })
  return if out is Error then "error" else out
val go = () =>
  val all = range(0, 100).reduce("", (acc: String, i): String => "${acc}${draw("<${i % 20}:{{ n }}>", i)}")
  val same = range(0, 3).reduce("", (acc: String, i): String => "${acc}${draw("{{ n }}", i)}")
  val bad = range(0, 3).reduce("", (acc: String, i): String => "${acc}${draw("{% if %}", i)} ")
  print("${all == range(0, 100).reduce("", (acc: String, i): String => "${acc}<${i % 20}:${i}>")} ${same} ${bad}")
go()
"#;
    assert_eq!(run(src), vec!["true 012 error error error "]);
}

/// A keep-alive HTTP server for the client tests. Returns its port and a log of the requests it
/// received, each as (connection number, request head).
fn spawn_client_test_server() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<(usize, String)>>>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = log.clone();
    std::thread::spawn(move || {
        for (connection, stream) in listener.incoming().flatten().enumerate() {
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut writer = stream;
                for served in 0.. {
                    let mut head = String::new();
                    let mut body_len = 0;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        if line == "\r\n" {
                            break;
                        }
                        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            body_len = n.trim().parse().unwrap();
                        }
                        head.push_str(&line);
                    }
                    let mut body = vec![0; body_len];
                    if reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    let path = head.split(' ').nth(1).unwrap().to_string();
                    let is_head = head.starts_with("HEAD ");
                    seen.lock().unwrap().push((connection, head));
                    // A connection the server gives up on just as a second request arrives.
                    if path == "/drop" && served > 0 {
                        return;
                    }
                    let reply = match path.as_str() {
                        "/big" => format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}", 11 << 20, "x".repeat(11 << 20)),
                        "/headers" => "HTTP/1.1 200 OK\r\nX-Two: a\r\nx-two: b\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n2\r\nhi\r\n0\r\n\r\n".to_string(),
                        "/short" => {
                            let _ = writer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc");
                            let _ = writer.shutdown(std::net::Shutdown::Both);
                            return;
                        }
                        "/missing" => "HTTP/1.1 404 Not Found\r\nX-Why: gone\r\nContent-Length: 2\r\n\r\nno".to_string(),
                        _ if is_head => "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n".to_string(),
                        _ => "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_string(),
                    };
                    if writer.write_all(reply.as_bytes()).is_err() {
                        return;
                    }
                    // Closed without saying so, as a server's idle timeout does.
                    if path == "/close" {
                        let _ = writer.shutdown(std::net::Shutdown::Both);
                        return;
                    }
                }
            });
        }
    });
    (port, log)
}

#[test]
fn test_http_fetch_returns_whole_bodies_and_headers() {
    let (port, _) = spawn_client_test_server();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ fetch, fetchWith }} from "std/http"
import {{ length }} from "std/array"
import {{ keys }} from "std/object"

val base = "http://127.0.0.1:{port}"

val big = fetch("${{base}}/big")
if big is Error then print("error") else print("${{big["status"]}} ${{big["body"].length()}} ${{big["headers"]["content-length"] ?? "-"}}")

val h = fetch("${{base}}/headers")
if h is Error then print("error") else print("${{h["body"]}} ${{h["headers"]["x-two"] ?? "-"}} ${{h["headers"].keys()}}")

val missing = fetch("${{base}}/missing")
if missing is Error then print("error") else print("${{missing["status"]}} ${{missing["body"]}} ${{missing["headers"]["x-why"] ?? "-"}}")

val head = fetchWith("${{base}}/", {{ "method": "HEAD" }})
if head is Error then print("error") else print("${{head["body"].length()}} ${{head["headers"]["content-length"] ?? "-"}}")

val short = fetch("${{base}}/short")
print(if short is Error then short["type"] else "got ${{short["body"]}}")
"#));
    assert_eq!(output, vec![
        "200 11534336 11534336",
        r#"hi a, b ["x-two", "content-type"]"#,
        "404 no gone",
        "0 5",
        "error",
    ]);
}

#[test]
fn test_http_fetch_reuses_connections_only_where_a_request_may_be_sent_again() {
    let (port, log) = spawn_client_test_server();
    let (other_port, other_log) = spawn_client_test_server();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ fetch, fetchWith, postJson }} from "std/http"
import {{ async, await }} from "std/async"
import {{ map, range, reduce }} from "std/iter"
import {{ sleep }} from "std/time"

val base = "http://127.0.0.1:{port}"
val show = (r) => if r is Error then "error" else r["body"]

print(show(fetch("${{base}}/a")))
print(show(fetchWith("${{base}}/b", {{ "headers": {{ "Authorization": "secret" }} }})))
print(show(fetch("http://127.0.0.1:{other_port}/c")))
print(show(fetch("${{base}}/d")))
print(show(postJson("${{base}}/e", {{ "n": 1 }})))

print(show(fetch("${{base}}/close")))
sleep(100)
print(show(fetch("${{base}}/f")))

print(show(fetch("${{base}}/drop")))
print(show(postJson("${{base}}/drop", {{ "n": 2 }})))

val waiting = range(0, 40).map(i => async(() => show(fetch("http://127.0.0.1:{port}/g"))))
print(waiting.reduce(0, (ok, p) => if await(p) == "ok" then ok + 1 else ok))
"#));
    assert_eq!(output, vec!["ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok", "40"]);

    let log = log.lock().unwrap();
    let on = |path: &str| -> Vec<usize> {
        log.iter().filter(|(_, head)| head.split(' ').nth(1) == Some(path)).map(|(c, _)| *c).collect()
    };
    assert_eq!(on("/a"), on("/b"), "a GET reuses the connection");
    assert_eq!(on("/a"), on("/d"), "another host does not disturb it");
    assert_ne!(on("/e"), on("/a"), "a POST opens its own connection");
    assert_ne!(on("/close"), on("/f"), "a closed connection is not used again");
    // The GET is dropped on the reused connection and sent again on a new one; the POST is sent once.
    assert_eq!(on("/drop").len(), 3, "{:?}", on("/drop"));
    assert_eq!(log.iter().filter(|(_, head)| head.contains("secret")).count(), 1);
    assert!(other_log.lock().unwrap().iter().all(|(_, head)| !head.contains("secret")));
}

/// `gzip -n -c` over `bytes`, or `gzip -dc` when `decompress`.
fn system_gzip(bytes: &[u8], decompress: bool) -> Vec<u8> {
    use std::io::Write;
    let mut child = std::process::Command::new("gzip")
        .args(if decompress { ["-d", "-c"] } else { ["-n", "-c"] })
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("gzip");
    let mut input = child.stdin.take().unwrap();
    let out = std::thread::scope(|s| {
        s.spawn(move || input.write_all(bytes).unwrap());
        child.wait_with_output().unwrap()
    });
    assert!(out.status.success(), "gzip failed");
    out.stdout
}

#[test]
fn test_compression_round_trips_at_window_and_buffer_sizes() {
    let dir = TempDirGuard::new("lin_compress_round_trip");
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = move |n: usize| -> Vec<u8> {
        (0..n)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    };
    let repetitive = |n: usize| -> Vec<u8> { b"abcabcabd the same again\n".iter().copied().cycle().take(n).collect() };
    let mut inputs = Vec::new();
    for n in [0, 1, 32_767, 32_768, 32_769, 65_535, 65_536, 65_537, 3_000_000] {
        inputs.push((format!("random{n}"), random(n)));
        inputs.push((format!("repeat{n}"), repetitive(n)));
    }
    let mut src = String::from(
        "import { print } from \"std/io\"\nimport { readStream, writeStream, drain, chunks } from \"std/stream\"\n\
         import { gzip, gunzip, deflate, inflate } from \"std/compress\"\n\n\
         val done = (r: Null | Error): Null =>\n  return match r\n    is Error => print(r[\"message\"])\n    else => null\n\n",
    );
    for (name, bytes) in &inputs {
        let p = dir.0.join(name).display().to_string();
        std::fs::write(&p, bytes).unwrap();
        std::fs::write(format!("{p}.sys.gz"), system_gzip(bytes, false)).unwrap();
        let mut run = |from: &str, step: &str, to: &str| {
            src.push_str(&format!("done(readStream(\"{p}{from}\"){step}.writeStream(\"{p}{to}\").drain())\n"));
        };
        run("", ".gzip()", ".gz");
        run(".gz", ".gunzip()", ".back");
        run("", ".deflate()", ".df");
        run(".df", ".inflate()", ".inflated");
        run(".sys.gz", ".gunzip()", ".sys.back");
        if bytes.len() <= 65_537 {
            run("", ".chunks(13).gzip()", ".small.gz");
            run(".gz", ".chunks(7).gunzip()", ".small.back");
        }
    }
    assert_eq!(run(&src), Vec::<String>::new());
    for (name, bytes) in &inputs {
        let read = |suffix: &str| std::fs::read(format!("{}{suffix}", dir.0.join(name).display())).unwrap();
        for suffix in [".back", ".inflated", ".sys.back"] {
            assert!(read(suffix) == *bytes, "{name}{suffix} differs");
        }
        assert!(system_gzip(&read(".gz"), true) == *bytes, "gzip reads {name}.gz differently");
        if bytes.len() <= 65_537 {
            assert!(read(".small.back") == *bytes, "{name}.small.back differs");
            assert!(system_gzip(&read(".small.gz"), true) == *bytes, "gzip reads {name}.small.gz differently");
        }
    }
}

#[test]
fn test_damaged_compressed_input_reports_the_same_errors() {
    let dir = TempDirGuard::new("lin_compress_damaged");
    let text: Vec<u8> = (0..4000).flat_map(|i| format!("line {i} of the input\n").into_bytes()).collect();
    let g = system_gzip(&text, false);
    let flip = |at: usize, bits: u8| {
        let mut b = g.clone();
        b[at] ^= bits;
        b
    };
    let reserved_block = |mut b: Vec<u8>, at: usize| {
        b[at] |= 0x06;
        b
    };
    let n = g.len();
    let raw = g[10..n - 8].to_vec();
    let checksum = "error: corrupt gzip stream does not have a matching checksum";
    let header = "error: invalid gzip header";
    let block = "error: corrupt deflate stream";
    let whole = text.len().to_string();
    let cut = "error: truncated deflate stream";
    let two = (text.len() + 7).to_string();
    let cases: Vec<(&str, bool, Vec<u8>, &str)> = vec![
        ("ok.gz", false, g.clone(), &whole),
        ("two.gz", false, [g.clone(), system_gzip(b"second\n", false)].concat(), &two),
        ("empty.gz", false, Vec::new(), checksum),
        ("one.gz", false, g[..1].to_vec(), checksum),
        ("half.gz", false, g[..n / 2].to_vec(), checksum),
        ("notrailer.gz", false, g[..n - 8].to_vec(), checksum),
        ("short.gz", false, g[..n - 1].to_vec(), checksum),
        ("crc.gz", false, flip(n - 8, 0xff), checksum),
        ("size.gz", false, flip(n - 1, 0xff), checksum),
        ("magic.gz", false, flip(0, 0xff), header),
        ("method.gz", false, flip(2, 0xff), header),
        ("trailing.gz", false, [g.clone(), b"junk after the member".to_vec()].concat(), header),
        ("block.gz", false, reserved_block(g.clone(), 10), block),
        ("ok.df", true, raw.clone(), &whole),
        ("empty.df", true, Vec::new(), cut),
        ("one.df", true, raw[..1].to_vec(), cut),
        ("half.df", true, raw[..raw.len() / 2].to_vec(), cut),
        ("short.df", true, raw[..raw.len() - 1].to_vec(), cut),
        ("block.df", true, reserved_block(raw.clone(), 0), block),
        ("trailing.df", true, [raw.clone(), b"junk after the stream".to_vec()].concat(), "error: trailing bytes after the end of the deflate stream"),
    ];
    let mut src = String::from(
        "import { print } from \"std/io\"\nimport { readStream, collect, chunks, lines } from \"std/stream\"\n\
         import { gunzip, inflate } from \"std/compress\"\nimport { length } from \"std/array\"\nimport { for, take } from \"std/iter\"\n\n\
         val show = (name: String, bytes: UInt8[] | Error): Null =>\n  return match bytes\n    is Error => print(\"${name} ${bytes[\"type\"]}: ${bytes[\"message\"]}\")\n    else => print(\"${name} ${length(bytes)}\")\n\n",
    );
    let mut want = Vec::new();
    for (name, is_raw, bytes, result) in &cases {
        let p = dir.0.join(name);
        std::fs::write(&p, bytes).unwrap();
        let step = if *is_raw { "inflate()" } else { "gunzip()" };
        for (label, chunking) in [("", ""), ("/7", ".chunks(7)")] {
            src.push_str(&format!("show(\"{name}{label}\", readStream(\"{}\"){chunking}.{step}.collect())\n", p.display()));
            want.push(format!("{name}{label} {result}"));
        }
    }
    // A reader that stops early never reaches the damage at the end.
    src.push_str(&format!("readStream(\"{}\").gunzip().lines().take(2).for(l => print(l))\n", dir.0.join("crc.gz").display()));
    want.extend(["line 0 of the input".to_string(), "line 1 of the input".to_string()]);
    let half = dir.0.join("half.df").display().to_string();
    src.push_str(&format!("readStream(\"{half}\").inflate().lines().take(2).for(l => print(l))\n"));
    src.push_str(&format!("readStream(\"{half}\").chunks(7).inflate().lines().take(1).for(l => print(l))\n"));
    want.extend(["line 0 of the input".to_string(), "line 1 of the input".to_string()]);
    want.push("line 0 of the input".to_string());
    assert_eq!(run(&src), want);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_templates_see_records_as_they_see_the_same_json_maps() {
    let template = r#"{% for r in rows %}{{ r }}|{{ r.id }},{{ r["name"] }},{{ r.score }},{{ r.gone }},{{ r.missing }}|{% for k in r %}{{ k }};{% endfor %}{% for k in r|reverse %}{{ k }};{% endfor %}{% for k, v in r|items %}{{ k }}={{ v }};{% endfor %}{{ r|length }}{% if r %}t{% endif %}{% if "name" in r %}n{% endif %}
{% endfor %}{{ rows }}
{{ rows|length }} {{ rows[-1].name|upper }} {{ rows|map(attribute="id")|join(",") }} {{ (rows|sort(attribute="name"))|map(attribute="name")|join(",") }} {{ rows|selectattr("score")|list|length }}
{{ rows[0] == rows[0] }} {{ rows[0] == rows[1] }} {% for r in rows|sort %}{{ r.id }}{% endfor %} {{ rows|dictsort|length if false else "" }}
{% for r in rows %}{% for t in r.tags %}{{ t.label }}-{{ t }}{% endfor %}{% endfor %}"#;
    let data = r#"[{"id":2,"name":"b","score":1.5,"gone":null,"tags":[{"label":"x","n":-1}]},
        {"id":1,"name":"a","score":2.0,"gone":null,"tags":[]}]"#;
    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ renderWith }} from "std/template"
import {{ fromJson }} from "std/json"
import {{ parseBody }} from "std/http"

type Tag = {{ "label": String, "n": Int32 }}
type Row = {{ "id": Int32, "name": String, "score": Float64, "gone": String | Null, "tags": Tag[] }}
type Data = {{ "rows": Row[] }}

val page = {page:?}
val json = {json:?}
val maps = parseBody({{ "body": json }})
val records = Data.fromJson(parseBody({{ "body": json }}))
val show = (out: String | Error): Null =>
  return if out is Error then print(out["message"]) else print(out)

if maps is Error then print(maps["message"]) else show(renderWith(page, maps))
print("----")
if records is Error then print(records["message"]) else show(renderWith(page, records))
"#,
        page = template,
        json = format!("{{\"rows\":{}}}", data.replace('\n', "")),
    );
    let out = run(&src);
    let middle = out.iter().position(|l| l == "----").expect("separator");
    assert!(out[..middle].len() > 4, "{out:?}");
    assert_eq!(out[..middle], out[middle + 1..]);
    if let Some(sanitised) = run_asan_case(&src, true, true) {
        assert_eq!(sanitised, out);
    }
}

/// Run `bin` with `stdin`, failing if it has not finished in ten seconds.
fn stdout_within_ten_seconds(bin: &std::path::Path, stdin: std::io::PipeReader) -> String {
    let mut child = Command::new(bin).stdin(stdin).stdout(Stdio::piped()).spawn().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("readKey blocked on stdin");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{:?}", out.status);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The same reads on the plain runtime and, from a thread, on the shared-refcount one.
fn read_key_twice_programs() -> [String; 2] {
    let header = r#"import { print } from "std/io"
import { toString } from "std/string"
import { readKey } from "std/tty"
import { async, await } from "std/async"

val twice = (): String => "${toString(readKey())} ${toString(readKey())}"
"#;
    [
        format!("{header}print(twice())\n"),
        format!("{header}val p = async(() => twice())\nprint(toString(await(p)))\n"),
    ]
}

#[test]
fn test_read_key_returns_null_on_a_silent_open_pipe() {
    for src in read_key_twice_programs() {
        let bin = compiled_ok(lin_cmd(), &src);
        let (reader, writer) = std::io::pipe().unwrap();
        assert_eq!(stdout_within_ten_seconds(&bin, reader), "null null");
        drop(writer);
    }
}

#[test]
fn test_read_key_returns_the_byte_waiting_then_null() {
    for src in read_key_twice_programs() {
        let bin = compiled_ok(lin_cmd(), &src);
        for keep_open in [true, false] {
            let (reader, mut writer) = std::io::pipe().unwrap();
            writer.write_all(b"x").unwrap();
            let writer = keep_open.then_some(writer);
            assert_eq!(stdout_within_ten_seconds(&bin, reader), "120 null", "writer open: {keep_open}");
            drop(writer);
        }
    }
}

/// Every way of reading a number gives the double nearest to its text.
#[test]
fn test_json_numbers_are_read_as_the_nearest_double() {
    let dir = TempDirGuard::new("lin_json_floats");
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    // Each text with the value `str::parse` gives it, which is the nearest one.
    let mut texts: Vec<String> = [
        "422.25734186758876", "0.0", "-0.0", "5e-324", "-5e-324", "2.2250738585072009e-308",
        "2.2250738585072011e-308", "2.2250738585072014e-308", "1.7976931348623157e308",
        "-1.7976931348623157e308", "9007199254740993.0", "9007199254740995.0",
        "1.00000000000000011102230246251565404236316680908203125",
        "1.00000000000000011102230246251565404236316680908203126",
        "0.1000000000000000055511151231257827021181583404541015625", "7.2057594037927933e16",
        "123456789012345678901234567890.5", "4.4501477170144023e-308",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    while texts.len() < 1500 {
        let any = f64::from_bits(next());
        let unit = (next() >> 11) as f64 / (1u64 << 53) as f64;
        for v in [any, unit * 1000.0] {
            if v.is_finite() {
                texts.push(format!("{v:?}"));
            }
        }
        texts.push(format!("{}.{:017}", next() % 1000, next() % 100_000_000_000_000_000));
    }
    let want: Vec<u64> = texts.iter().map(|t| t.parse::<f64>().unwrap().to_bits()).collect();
    let path = |name: &str| dir.0.join(name).display().to_string();
    std::fs::write(path("list.json"), format!("[{}]", texts.join(","))).unwrap();
    std::fs::write(path("record.json"), format!("{{\"xs\":[{}]}}", texts.join(","))).unwrap();
    std::fs::write(path("lines.jsonl"), texts.iter().map(|t| format!("{{\"x\":{t}}}\n")).collect::<String>()).unwrap();
    std::fs::write(path("list.csv"), texts.join("\n")).unwrap();
    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ readFile, readJson, writeJson }} from "std/fs"
import {{ fromJson, toJson }} from "std/json"
import {{ parseBody }} from "std/http"
import {{ readStream, lines, collect }} from "std/stream"
import {{ parse as parseYaml, stringify as toYaml }} from "std/yaml"
import {{ parse as parseCsv }} from "std/csv"
import {{ jq }} from "std/jq"
import {{ parseFloat64 }} from "std/number"
import {{ join, substring }} from "std/string"
import {{ length }} from "std/array"
import {{ map, for, range }} from "std/iter"
import {{ toString }} from "std/string"
import {{ parallel }} from "std/async"

type List = Float64[]
type Box = {{ "xs": Float64[] }}
type Line = {{ "x": Float64 }}

val show = (name: String, xs: Float64[]): Null =>
  print("${{name}} ${{xs.map(x => toString(x)).join(" ")}}")

val showAny = (name: String, v: AnyVal | Error): Null =>
  val xs = List.fromJson(v)
  return if xs is Error then print("${{name}} ${{xs["message"]}}") else show(name, xs)

val text = readFile("{list}")
if text is Error then print(text["message"])
else
  showAny("readJson", readJson("{list}"))
  val typed = List.fromJson(readJson("{list}"))
  if !(typed is Error) then show("typed", typed)
  val box = Box.fromJson(readJson("{record}"))
  if !(box is Error) then show("record", box["xs"])
  showAny("parseBody", parseBody({{ "body": text }}))
  val body = List.fromJson(parseBody({{ "body": text }}))
  if !(body is Error) then show("typedBody", body)
  val rows = readStream("{lines}").lines().collect()
  if !(rows is Error) then
    show("jsonLines", rows.map(row =>
      val line = Line.fromJson(parseBody({{ "body": row }}))
      return if line is Error then 0.5 else line["x"]
    ))
  val cells = parseCsv(text.substring(1, text.length() - 1))
  if !(cells is Error) then show("csv", cells[0].map(c => parseFloat64(c)))
  if !(typed is Error) then
    showAny("yaml", parseYaml(toYaml(typed)))
    showAny("jq", jq(typed, ".[]"))
    showAny("written", parseBody({{ "body": toJson(typed) }}))
    writeJson("{back}", {{ "xs": typed }}, {{ "compact": true }})
    val again = Box.fromJson(readJson("{back}"))
    if !(again is Error) then show("file", again["xs"])
  parallel([() => toString(readJson("{list}") == readJson("{list}")), () => toJson(readJson("{list}"))]).for(r =>
    if r is Error then print(r["message"])
    else if r != "true" then showAny("worker", parseBody({{ "body": r }}))
  )
"#,
        list = path("list.json"),
        record = path("record.json"),
        lines = path("lines.jsonl"),
        back = path("back.json"),
    );
    let out = run(&src);
    let names = [
        "readJson", "typed", "record", "parseBody", "typedBody", "jsonLines", "csv", "yaml", "jq", "written",
        "file", "worker",
    ];
    assert_eq!(out.len(), names.len(), "{:.2000}", out.join("\n"));
    for (line, name) in out.iter().zip(names) {
        let mut parts = line.split(' ');
        assert_eq!(parts.next(), Some(name), "{:.500}", line);
        let got: Vec<u64> = parts.map(|p| p.parse::<f64>().map_or(u64::MAX, f64::to_bits)).collect();
        assert_eq!(got.len(), want.len(), "{name}: {:.500}", line);
        let wrong: Vec<_> = (0..want.len()).filter(|&i| got[i] != want[i]).map(|i| (&texts[i], f64::from_bits(got[i]))).collect();
        assert!(wrong.is_empty(), "{name}: {} wrong, such as {:?}", wrong.len(), &wrong[..wrong.len().min(5)]);
    }
}

/// A record written and read again is the record it was, `Float32` fields included.
#[test]
fn test_json_float_records_survive_a_file_round_trip() {
    let dir = TempDirGuard::new("lin_json_float_records");
    let file = dir.0.join("rows.json").display().to_string();
    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ readJson, writeJson }} from "std/fs"
import {{ fromJson }} from "std/json"
import {{ range, map, for, reduce }} from "std/iter"
import {{ sin, exp }} from "std/math"
import {{ toFloat32 }} from "std/number"

type Row = {{ "a": Float64, "b": Float32, "c": Float64[], "d": Float32[] }}
type Rows = Row[]

val rows: Rows = range(0, 3000).map(i =>
  val x = sin(i * 1.0) * exp((i % 600 - 300) * 1.0)
  val y = toFloat32(sin(i * 2.0) * exp((i % 160 - 80) * 1.0))
  return {{ "a": x, "b": y, "c": [x * 3.0, x / 7.0, 1.0 / (i + 1)], "d": [y, y * 3.0f32] }}
)
writeJson("{file}", rows, {{ "compact": true }})
val back = Rows.fromJson(readJson("{file}"))
if back is Error then print(back["message"])
else
  print("${{range(0, 3000).reduce(0, (n, i) => if back[i] == rows[i] then n else n + 1)}}")
"#
    );
    assert_eq!(run(&src), vec!["0"]);
    if let Some(sanitised) = run_asan_case(&src, true, true) {
        assert_eq!(sanitised, vec!["0"]);
    }
}

#[test]
fn test_write_json_of_number_lists_escapes_and_empty_containers() {
    let dir = TempDirGuard::new("lin_write_json_text");
    let path = dir.0.join("out.json");
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readFile, writeJson }} from "std/fs"

val f32s: Float32[] = [1.5, 0.1]
val u64s: UInt64[] = [0, 18446744073709551615]
val i8s: Int8[] = [-128, 127]
val u32s: UInt32[] = [4294967295]
val bools: Boolean[] = [true, false]
val zero = 0.0
val floats: Float64[] = [zero / zero, 1.0 / zero, 1e21, 0.0000001]
val written = writeJson("{p}", [f32s, u64s, i8s, u32s, bools, floats, {{ "b\u{{0008}}\u{{000c}}\u{{001f}}\u{{007f}}": [], "a\n\t\r\"\\é": {{}} }}], {{ "compact": true }})
print(readFile("{p}"))
val pretty = writeJson("{p}", {{ "a": i8s, "e": {{}}, "l": [] }}, null)
print(readFile("{p}"))
"#,
        p = path.display()
    ));
    assert_eq!(
        out.join("\n"),
        "[[1.5,0.1],[0,18446744073709551615],[-128,127],[4294967295],[true,false],[null,null,1e+21,1e-7],\
         {\"a\\n\\t\\r\\\"\\\\é\":{},\"b\\b\\f\\u001f\u{7f}\":[]}]\n\
         {\n  \"a\": [\n    -128,\n    127\n  ],\n  \"e\": {},\n  \"l\": []\n}"
    );
}

const MATH_SPECIALS: &str = r#"
import { print } from "std/io"
import { floor, ceil, round, trunc, sqrt, abs, min, max, INFINITY, NAN } from "std/math"
import { for } from "std/iter"

val bit = (x: Float64): String => "${x}/${1.0 / x}"

val specials = [0.0, -0.0, 0.5, -0.5, 1.5, -2.5, 2.5, 0.49999999999999994, -4503599627370495.5, 1.0e308, 5.0e-324, INFINITY, -INFINITY, NAN]
specials.for(x =>
  print("${bit(x)} ${bit(floor(x))} ${bit(ceil(x))} ${bit(round(x))} ${bit(trunc(x))} ${bit(sqrt(x))} ${bit(abs(x))}")
)

val pairs = [0.0, -0.0, 1.0, -1.0, NAN, INFINITY]
pairs.for(a =>
  pairs.for(b =>
    print("${bit(a)} ${bit(b)} ${bit(min(a, b))} ${bit(max(a, b))}")
  )
)
print("${bit(min(0.0, -0.0))} ${bit(max(-0.0, 0.0))} ${bit(min(NAN, 1.0))} ${bit(round(-2.5))}")
"#;

// The zero `min` and `max` pick of `-0.0` and `0.0` in these rows is x86-64's.
#[cfg(target_arch = "x86_64")]
#[test]
fn test_math_operations_answer_special_values_as_the_runtime_did() {
    let want = [
    "0.0/inf 0.0/inf 0.0/inf 0.0/inf 0.0/inf 0.0/inf 0.0/inf",
    "-0.0/-inf -0.0/-inf -0.0/-inf -0.0/-inf -0.0/-inf -0.0/-inf 0.0/inf",
    "0.5/2.0 0.0/inf 1.0/1.0 1.0/1.0 0.0/inf 0.7071067811865476/1.414213562373095 0.5/2.0",
    "-0.5/-2.0 -1.0/-1.0 -0.0/-inf -1.0/-1.0 -0.0/-inf NaN/NaN 0.5/2.0",
    "1.5/0.6666666666666666 1.0/1.0 2.0/0.5 2.0/0.5 1.0/1.0 1.224744871391589/0.8164965809277261 1.5/0.6666666666666666",
    "-2.5/-0.4 -3.0/-0.3333333333333333 -2.0/-0.5 -3.0/-0.3333333333333333 -2.0/-0.5 NaN/NaN 2.5/0.4",
    "2.5/0.4 2.0/0.5 3.0/0.3333333333333333 3.0/0.3333333333333333 2.0/0.5 1.5811388300841898/0.6324555320336759 2.5/0.4",
    "0.49999999999999994/2.0000000000000004 0.0/inf 1.0/1.0 0.0/inf 0.0/inf 0.7071067811865475/1.4142135623730951 0.49999999999999994/2.0000000000000004",
    "-4503599627370495.5/-0.00000000000000022204460492503136 -4503599627370496/-0.0000000000000002220446049250313 -4503599627370495/-0.00000000000000022204460492503136 -4503599627370496/-0.0000000000000002220446049250313 -4503599627370495/-0.00000000000000022204460492503136 NaN/NaN 4503599627370495.5/0.00000000000000022204460492503136",
    "100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000/0.00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001 100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000/0.00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001 100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000/0.00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001 100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000/0.00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001 100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000/0.00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001 10000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000/0.0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001 100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000/0.00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001",
    "0.000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000005/inf 0.0/inf 1.0/1.0 0.0/inf 0.0/inf 0.0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000022227587494850775/449891379454319640000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000 0.000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000005/inf",
    "inf/0.0 inf/0.0 inf/0.0 inf/0.0 inf/0.0 inf/0.0 inf/0.0",
    "-inf/-0.0 -inf/-0.0 -inf/-0.0 -inf/-0.0 -inf/-0.0 NaN/NaN inf/0.0",
    "NaN/NaN NaN/NaN NaN/NaN NaN/NaN NaN/NaN NaN/NaN NaN/NaN",
    "0.0/inf 0.0/inf 0.0/inf 0.0/inf",
    "0.0/inf -0.0/-inf -0.0/-inf -0.0/-inf",
    "0.0/inf 1.0/1.0 0.0/inf 1.0/1.0",
    "0.0/inf -1.0/-1.0 -1.0/-1.0 0.0/inf",
    "0.0/inf NaN/NaN 0.0/inf 0.0/inf",
    "0.0/inf inf/0.0 0.0/inf inf/0.0",
    "-0.0/-inf 0.0/inf 0.0/inf 0.0/inf",
    "-0.0/-inf -0.0/-inf -0.0/-inf -0.0/-inf",
    "-0.0/-inf 1.0/1.0 -0.0/-inf 1.0/1.0",
    "-0.0/-inf -1.0/-1.0 -1.0/-1.0 -0.0/-inf",
    "-0.0/-inf NaN/NaN -0.0/-inf -0.0/-inf",
    "-0.0/-inf inf/0.0 -0.0/-inf inf/0.0",
    "1.0/1.0 0.0/inf 0.0/inf 1.0/1.0",
    "1.0/1.0 -0.0/-inf -0.0/-inf 1.0/1.0",
    "1.0/1.0 1.0/1.0 1.0/1.0 1.0/1.0",
    "1.0/1.0 -1.0/-1.0 -1.0/-1.0 1.0/1.0",
    "1.0/1.0 NaN/NaN 1.0/1.0 1.0/1.0",
    "1.0/1.0 inf/0.0 1.0/1.0 inf/0.0",
    "-1.0/-1.0 0.0/inf -1.0/-1.0 0.0/inf",
    "-1.0/-1.0 -0.0/-inf -1.0/-1.0 -0.0/-inf",
    "-1.0/-1.0 1.0/1.0 -1.0/-1.0 1.0/1.0",
    "-1.0/-1.0 -1.0/-1.0 -1.0/-1.0 -1.0/-1.0",
    "-1.0/-1.0 NaN/NaN -1.0/-1.0 -1.0/-1.0",
    "-1.0/-1.0 inf/0.0 -1.0/-1.0 inf/0.0",
    "NaN/NaN 0.0/inf 0.0/inf 0.0/inf",
    "NaN/NaN -0.0/-inf -0.0/-inf -0.0/-inf",
    "NaN/NaN 1.0/1.0 1.0/1.0 1.0/1.0",
    "NaN/NaN -1.0/-1.0 -1.0/-1.0 -1.0/-1.0",
    "NaN/NaN NaN/NaN NaN/NaN NaN/NaN",
    "NaN/NaN inf/0.0 inf/0.0 inf/0.0",
    "inf/0.0 0.0/inf 0.0/inf inf/0.0",
    "inf/0.0 -0.0/-inf -0.0/-inf inf/0.0",
    "inf/0.0 1.0/1.0 1.0/1.0 inf/0.0",
    "inf/0.0 -1.0/-1.0 -1.0/-1.0 inf/0.0",
    "inf/0.0 NaN/NaN inf/0.0 inf/0.0",
    "inf/0.0 inf/0.0 inf/0.0 inf/0.0",
    "0.0/inf 0.0/inf 1.0/1.0 -3.0/-0.3333333333333333",
    ];
    assert_eq!(run(MATH_SPECIALS), want);
}

#[test]
fn test_length_and_is_empty_read_a_known_container_and_answer_as_a_dynamic_one() {
    let source = r#"
import { print } from "std/io"
import { length, push } from "std/array"
import { isEmpty, keys } from "std/object"
import { for } from "std/iter"

type R = { "a": Int32, "b": Int32 }
type M = { String: Int32 }

val count = (m: { String: Int32 }): Null => print("${length(m)} ${isEmpty(m)} ${m}")
val loose = (m: { String: AnyVal }): Null => print("${length(m)} ${isEmpty(m)}")
val any = (x: AnyVal): Null =>
  print("${length(x)} ${isEmpty(x)}")
  if x is M then
    print("map ${length(x)} ${isEmpty(x)}")
    count(x)
val rec: R = { "a": 1, "b": 2 }
count({})
count({ "a": 1 })
loose({})
any(rec)
any({})
any({ "a": 1, "b": 2, "c": 3 })
any([])
any([1, 2])
any("")
any("héllo")
any(null)
val ints: Int32[] = []
print("${length(ints)} ${isEmpty(ints)}")
push(ints, 1)
print("${length(ints)} ${isEmpty(ints)}")
val pair: [Int32, String] = [1, "x"]
print("${length(pair)} ${isEmpty(pair)}")
val byInt: { Int32: String } = {}
print("${length(byInt)} ${isEmpty(byInt)}")
byInt[4] = "four"
print("${length(byInt)} ${isEmpty(byInt)}")
val s = "héllo"
print("${length(s)} ${isEmpty(s)} ${isEmpty("")}")
val recs = [rec]
print("${length(recs)} ${isEmpty(recs)}")
val nested: { String: R } = { "x": rec }
print("${length(nested)} ${isEmpty(nested)} ${length(nested["x"])}")
"#;
    let want = [
        r#"0 true {}"#,
        r#"1 false {"a": 1}"#,
        r#"0 true"#,
        r#"2 false"#,
        r#"map 2 false"#,
        r#"2 false {"a": 1, "b": 2}"#,
        r#"0 true"#,
        r#"map 0 true"#,
        r#"0 true {}"#,
        r#"3 false"#,
        r#"map 3 false"#,
        r#"3 false {"a": 1, "b": 2, "c": 3}"#,
        r#"0 true"#,
        r#"2 false"#,
        r#"0 true"#,
        r#"5 false"#,
        r#"0 true"#,
        r#"0 true"#,
        r#"1 false"#,
        r#"2 false"#,
        r#"0 true"#,
        r#"1 false"#,
        r#"5 false true"#,
        r#"1 false"#,
        r#"1 false 2"#,
    ];
    assert_eq!(run_env(source, &[("LIN_VERIFY_RC", "exact")]), want);
}

#[test]
fn test_list_arguments_of_runtime_functions_at_every_reference_count() {
    let dir = TempProject::new("list_args_refcount", &[]);
    let main = format!(
        r#"import {{ print }} from "std/io"
import {{ exec }} from "std/process"
import {{ writeLines, writeFileBytes, readFile }} from "std/fs"
import {{ sha256Hex, constantTimeEqual, hmacSha256Hex }} from "std/crypto"
import {{ hexEncode }} from "std/encoding"
import {{ range, for, map }} from "std/iter"
import {{ push }} from "std/array"
import {{ toUInt8 }} from "std/number"

val wide = (x: Int32): Int64 => x
val args = ["hello"]
val lines = ["a", "b"]
val bytes = range(0, 3).map(i => toUInt8(wide(65 + i)))
var heldArgs: String[][] = []
var heldLines: String[][] = []
var heldBytes: UInt8[][] = []
range(0, 20).for(i =>
  push(heldArgs, args)
  push(heldLines, lines)
  push(heldBytes, bytes)
  writeLines("{lines}", lines)
  writeFileBytes("{bytes}", bytes)
  val ran = exec("echo", args)
  val out = if ran is Error then "failed" else ran["stdout"]
  print("${{out}}${{readFile("{lines}")}}${{readFile("{bytes}")}} ${{hexEncode(bytes)}} ${{sha256Hex(bytes)}} ${{hmacSha256Hex(bytes, bytes)}} ${{constantTimeEqual(bytes, bytes)}}")
)
"#,
        lines = dir.path("lines.txt"),
        bytes = dir.path("bytes.bin"),
    );
    let out = run(&main);
    assert_eq!(out.len(), 20 * 4, "{out:?}");
    for round in out.chunks(4) {
        assert_eq!(round, &out[..4]);
    }
    assert!(out[3].starts_with("ABC 414243 "), "{out:?}");
}

#[test]
fn test_empty_string_arguments_of_runtime_functions_at_every_reference_count() {
    let out = run(r#"import { print } from "std/io"
import { exists } from "std/fs"
import { compile, isMatch } from "std/regex"
import { at } from "std/string"
import { range, for } from "std/iter"
import { push } from "std/array"

val empty = "abc".at(99)
val re = compile("^$")
var held: String[] = []
range(0, 20).for(i =>
  push(held, empty)
  if re is Error then print("bad") else print("${exists(empty)} ${isMatch(re, empty)}")
)
"#);
    assert_eq!(out, vec!["false true"; 20]);
}

#[test]
fn test_template_data_held_as_a_map_at_every_reference_count() {
    let out = run(r#"import { print } from "std/io"
import { renderWith } from "std/template"
import { range, for } from "std/iter"
import { push } from "std/array"

type Box<T> = { "who": T, "extra": { "n": Int32 } }
val mk = (): Box<String> => { "who": "x", "extra": { "n": 1 } }
val data = mk()
var held: Box<String>[] = []
range(0, 40).for(i =>
  push(held, data)
  print("${renderWith("{{ who }}{{ extra.n }}", data)}")
)
"#);
    assert_eq!(out, vec!["x1"; 40]);
}

// BigInts that cross the Int64 range in both directions, held in maps and lists, shared with threads and frozen.
#[test]
fn test_bigint_values_across_the_int64_range() {
    let src = r##"import { print } from "std/io"
import { bigInt, add, sub, mul, div, mod, neg, cmp, toString, toInt64, toFloat64, zero, parseBigInt } from "std/bignum"
import { range, for, map, reduce } from "std/iter"
import { async, await, shared, withLock, get, frozen } from "std/async"

val text = (v: BigInt | Error): String => if v is Error then v["message"] else v.toString()

val walk = (seed: BigInt, n: Int32): String =>
  var x = seed
  var sum = zero
  var kept: { String: BigInt } = {}
  range(0, n).for(i =>
    x = x.mul(bigInt(1000003)).add(bigInt(i))
    if x.cmp(bigInt(1000000000000000000)) > 0 then x = bigInt(i + 1) else null
    sum = sum.add(x).sub(bigInt(i)).neg().neg()
    kept["k${i % 3}"] = (kept["k${i % 3}"] ?? zero).add(x.mul(x))
  )
  val q = sum.div(bigInt(-7))
  val r = sum.mod(bigInt(-7))
  return "${sum.toString()} ${text(q)} ${text(r)} ${kept["k0"]} ${kept["k1"]} ${kept["k2"]} ${sum.toFloat64()}"

val big = frozen([zero, bigInt(9223372036854775807), bigInt(9223372036854775807).add(bigInt(1))])
val cell = shared(bigInt(9223372036854775800))

val main = () =>
  print(walk(bigInt(7), 200))
  val results = range(0, 4).map(t => async(() =>
    range(0, 100).for(i => cell.withLock(v => v.add(bigInt(1))))
    return walk(big[1], 50 + t)
  )).map(p => p.await())
  results.for(r => print("${r}"))
  print(cell.get().toString())
  print(big.reduce(zero, (a, b) => a.add(b)).toString())
  print(text(parseBigInt("-9223372036854775808")))
  print(text(parseBigInt("9223372036854775808")))
  val back = parseBigInt("170141183460469231731687303715884105728")
  if back is Error then print("error")
  else
    print("${back.toInt64()}")
    print(text(back.div(back)))

main()
"##;
    let expected = [
        r#"6640053113099645 -948579016157092 1 882245057820115465 882250351300180261656785266561 882189 6640053113099645"#,
        r#"376003057005804 -53714722429400 4 14297 14297114376228752 11896166544892954170338020216 376003057005804.0"#,
        r#"425003400006392 -60714771429484 4 14297 14297114376228752 14297200159073127608006427260 425003400006392.0"#,
        r#"425003400006393 -60714771429484 5 17001 14297114376228752 14297200159073127608006427260 425003400006393.0"#,
        r#"425003452006549 -60714778858078 3 17001 17001136008272016 14297200159073127608006427260 425003452006549.0"#,
        r#"9223372036854775800"#,
        r#"18446744073709551615"#,
        r#"-9223372036854775808"#,
        r#"9223372036854775808"#,
        r#"{"type": "error", "message": "toInt64: value out of Int64 range"}"#,
        r#"1"#,
    ];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// Operators handed a `BigInt` whose reference ends at the call (they may write the result into its box), a
// `bigInt(n)` passed as `n`, and `var`s updated from their own value: earlier readings keep their values.
#[test]
fn test_bigint_operators_reusing_their_operands() {
    let src = r##"import { print } from "std/io"
import { bigInt, add, sub, mul, div, mod, cmp, toString, zero } from "std/bignum"
import { range, for, reduce } from "std/iter"
import { push } from "std/array"

type Line = { "qty": Int64, "price": Int64 }

val text = (v: BigInt | Error): String => if v is Error then v["message"] else v.toString()

// Every operator with a temporary on each side, with a `bigInt` on each side, and by zero.
val forms = (a: BigInt, n: Int64): String =>
  val sums = "${a.add(bigInt(n))} ${bigInt(n).add(a)} ${a.sub(bigInt(n))} ${bigInt(n).sub(a)}"
  val products = "${a.mul(bigInt(n))} ${bigInt(n).mul(bigInt(n))} ${a.add(a).mul(a.sub(bigInt(1)))}"
  val parts = "${text(a.add(bigInt(1)).div(bigInt(n)))} ${text(a.add(bigInt(1)).mod(bigInt(n)))} ${text(bigInt(n).div(a.sub(a)))} ${text(a.add(a).mod(a.sub(a)))}"
  val order = "${a.cmp(bigInt(n))} ${bigInt(n).cmp(a)} ${a.add(a).cmp(a)}"
  return "${sums} | ${products} | ${parts} | ${order} | ${a}"

// `var`s written from their own value, with earlier readings of them kept.
val vars = (rounds: Int32): String =>
  var total = bigInt(9223372036854775000)
  var product = bigInt(3)
  var kept: BigInt[] = []
  val first = total
  range(0, rounds).for(i =>
    total = total.add(bigInt(500))
    kept.push(total)
    val before = total
    total = bigInt(i).add(total)
    total = total.add(total).sub(before)
    product = bigInt(7).sub(product.mul(product))
  )
  val lines: Line[] = [{ "qty": 3, "price": 9000000000000000000 }, { "qty": 500, "price": 7 }]
  val net = lines.reduce(zero, (sum, l) => sum.add(bigInt(l["qty"]).mul(bigInt(l["price"]))))
  return "${first} ${total} ${product} ${kept[0]} ${kept[1]} ${net.add(net)} ${net} ${zero}"

val main = () =>
  print(forms(bigInt(9223372036854775807), 3))
  print(forms(bigInt(-9223372036854775807).sub(bigInt(1)), -1))
  print(vars(4))

main()
"##;
    let expected = [
        "9223372036854775810 9223372036854775810 9223372036854775804 -9223372036854775804 | 27670116110564327421 9 170141183460469231676347071494755450884 | 3074457345618258602 2 div: division by zero mod: division by zero | 1 -1 1 | 9223372036854775807",
        "-9223372036854775809 -9223372036854775809 -9223372036854775807 9223372036854775807 | 9223372036854775808 1 170141183460469231750134047789593657344 | 9223372036854775807 0 div: division by zero mod: division by zero | -1 1 -1 | -9223372036854775808",
        "9223372036854775000 9223372036854777012 3 9223372036854775500 9223372036854776000 54000000000000007000 27000000000000003500 0",
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
    assert_no_per_call_leak(
        |n| {
            format!(
                r##"import {{ print }} from "std/io"
import {{ bigInt, add, sub, mul, div, mod, cmp, toString, zero }} from "std/bignum"
import {{ range, for, reduce }} from "std/iter"
import {{ push }} from "std/array"

type Line = {{ "qty": Int64, "price": Int64 }}

val text = (v: BigInt | Error): String => if v is Error then v["message"] else v.toString()

// Every operator with a temporary on each side, with a `bigInt` on each side, and by zero.
val forms = (a: BigInt, n: Int64): String =>
  val sums = "${{a.add(bigInt(n))}} ${{bigInt(n).add(a)}} ${{a.sub(bigInt(n))}} ${{bigInt(n).sub(a)}}"
  val products = "${{a.mul(bigInt(n))}} ${{bigInt(n).mul(bigInt(n))}} ${{a.add(a).mul(a.sub(bigInt(1)))}}"
  val parts = "${{text(a.add(bigInt(1)).div(bigInt(n)))}} ${{text(a.add(bigInt(1)).mod(bigInt(n)))}} ${{text(bigInt(n).div(a.sub(a)))}} ${{text(a.add(a).mod(a.sub(a)))}}"
  val order = "${{a.cmp(bigInt(n))}} ${{bigInt(n).cmp(a)}} ${{a.add(a).cmp(a)}}"
  return "${{sums}} | ${{products}} | ${{parts}} | ${{order}} | ${{a}}"

// `var`s written from their own value, with earlier readings of them kept.
val vars = (rounds: Int32): String =>
  var total = bigInt(9223372036854775000)
  var product = bigInt(3)
  var kept: BigInt[] = []
  val first = total
  range(0, rounds).for(i =>
    total = total.add(bigInt(500))
    kept.push(total)
    val before = total
    total = bigInt(i).add(total)
    total = total.add(total).sub(before)
    product = bigInt(7).sub(product.mul(product))
  )
  val lines: Line[] = [{{ "qty": 3, "price": 9000000000000000000 }}, {{ "qty": 500, "price": 7 }}]
  val net = lines.reduce(zero, (sum, l) => sum.add(bigInt(l["qty"]).mul(bigInt(l["price"]))))
  return "${{first}} ${{total}} ${{product}} ${{kept[0]}} ${{kept[1]}} ${{net.add(net)}} ${{net}} ${{zero}}"

var n = 0
range(0, {n}).for(i =>
  n = n + (if forms(bigInt(9223372036854775807), 3) == "" then 0 else 1) + (if vars(4) == "" then 0 else 1)
)
print(n)
"##
            )
        },
        "bigint_reuse",
    );
}

// A map value read into one part of an interpolation is still borrowed while a later part is written out, and
// writing a value out as text changes no map.
#[test]
fn test_a_bigint_read_from_a_map_is_borrowed_across_to_string() {
    let src = r##"import { print } from "std/io"
import { bigInt, add, zero, toFloat64 } from "std/bignum"
import { range, for } from "std/iter"

val show = (n: Int32): String =>
  var kept: { String: BigInt } = {}
  range(0, n).for(i => kept["a"] = (kept["a"] ?? zero).add(bigInt(i)))
  return "${kept["a"]} ${zero.toFloat64()}"

print(show(3))
"##;
    assert_eq!(run_rc_exact(src), vec!["3 0.0"]);
}

/// A folder of the test's own, with `target/keep` in it, for the tests that delete or truncate.
#[cfg(unix)]
fn fs_sandbox() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_string();
    assert!(dir.path().is_absolute() && !root.contains('"') && !root.contains('$'));
    std::fs::create_dir(format!("{root}/target")).unwrap();
    std::fs::write(format!("{root}/target/keep"), "kept").unwrap();
    (dir, root)
}

#[cfg(unix)]
#[test]
fn test_cp_onto_the_source_is_an_error_and_keeps_it() {
    let (_dir, root) = fs_sandbox();
    let file = format!("{root}/x");
    std::fs::write(&file, "data").unwrap();
    std::os::unix::fs::symlink(&file, format!("{root}/soft")).unwrap();
    std::fs::hard_link(&file, format!("{root}/hard")).unwrap();
    std::fs::write(format!("{root}/other"), "old").unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ cp }} from "std/fs"
val show = (r: Null | Error): Null => print(if r is Error then "error" else "ok")
show(cp("{root}/x", "{root}/x"))
show(cp("{root}/x", "{root}/soft"))
show(cp("{root}/x", "{root}/hard"))
show(cp("{root}/soft", "{root}/x"))
show(cp("{root}/x", "{root}/./target/../x"))
show(cp("{root}/missing", "{root}/other"))
show(cp("{root}/x", "{root}/other"))
show(cp("{root}/x", "{root}/new"))
"#
    ));
    assert_eq!(out, vec!["error", "error", "error", "error", "error", "error", "ok", "ok"]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "data");
    assert_eq!(std::fs::read_to_string(format!("{root}/other")).unwrap(), "data");
    assert_eq!(std::fs::read_to_string(format!("{root}/new")).unwrap(), "data");
}

#[cfg(unix)]
#[test]
fn test_rm_of_a_link_to_a_directory_with_a_trailing_slash_removes_only_the_link() {
    for (suffix, opts) in ["", "/", "//", "/.", "/./"].iter().flat_map(|s| [(s, r#"{ "recursive": true }"#), (s, "{}")]) {
        let (_dir, root) = fs_sandbox();
        std::os::unix::fs::symlink(format!("{root}/target"), format!("{root}/link")).unwrap();
        let out = run(&format!(
            r#"import {{ print }} from "std/io"
import {{ rm }} from "std/fs"
val r = rm("{root}/link{suffix}", {opts})
print(if r is Error then r["message"] else "ok")
"#
        ));
        assert_eq!(out, vec!["ok"], "{suffix} {opts}");
        assert!(std::fs::symlink_metadata(format!("{root}/link")).is_err(), "{suffix} {opts}: the link is left");
        assert_eq!(std::fs::read_to_string(format!("{root}/target/keep")).unwrap(), "kept", "{suffix} {opts}");
    }
}

#[cfg(unix)]
#[test]
fn test_rm_removes_a_tree_without_following_the_links_in_it() {
    let (_dir, root) = fs_sandbox();
    std::fs::create_dir_all(format!("{root}/tree/sub")).unwrap();
    std::fs::write(format!("{root}/file"), "f").unwrap();
    std::os::unix::fs::symlink(format!("{root}/target"), format!("{root}/tree/sub/link")).unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ rm, withTempDir, symlink }} from "std/fs"
val show = (r: Null | Error): Null => print(if r is Error then "error" else "ok")
show(rm("{root}/file/", {{}}))
show(rm("{root}/tree/", {{}}))
show(rm("{root}/tree/", {{ "recursive": true }}))
val _ = withTempDir(dir => symlink("{root}/target", "${{dir}}/link"))
"#
    ));
    assert_eq!(out, vec!["error", "error", "ok"]);
    assert!(std::fs::metadata(format!("{root}/tree")).is_err());
    assert!(std::fs::metadata(format!("{root}/file")).is_ok());
    assert_eq!(std::fs::read_to_string(format!("{root}/target/keep")).unwrap(), "kept");
}

#[cfg(unix)]
#[test]
fn test_mv_of_a_link_onto_the_file_it_names_is_an_error() {
    let (_dir, root) = fs_sandbox();
    std::fs::write(format!("{root}/x"), "data").unwrap();
    std::os::unix::fs::symlink("x", format!("{root}/soft")).unwrap();
    std::fs::hard_link(format!("{root}/x"), format!("{root}/hard")).unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ mv }} from "std/fs"
val show = (r: Null | Error): Null => print(if r is Error then "error" else "ok")
show(mv("{root}/soft", "{root}/x"))
show(mv("{root}/x", "{root}/x"))
show(mv("{root}/hard", "{root}/x"))
show(mv("{root}/soft", "{root}/elsewhere"))
"#
    ));
    assert_eq!(out, vec!["error", "ok", "ok", "ok"]);
    assert_eq!(std::fs::read_to_string(format!("{root}/hard")).unwrap(), "data");
    assert_eq!(std::fs::read_link(format!("{root}/elsewhere")).unwrap().to_str(), Some("x"));
    assert_eq!(std::fs::read_to_string(format!("{root}/x")).unwrap(), "data");
}

#[cfg(unix)]
#[test]
fn test_a_stream_does_not_write_over_a_file_it_reads() {
    let (_dir, root) = fs_sandbox();
    let file = format!("{root}/x");
    std::fs::write(&file, "a\nb\n").unwrap();
    std::fs::write(format!("{root}/y"), "c\n").unwrap();
    std::os::unix::fs::symlink(&file, format!("{root}/soft")).unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readStream, lines, writeStream, writeLines, drain }} from "std/stream"
import {{ gzip, gunzip }} from "std/compress"
import {{ map, filter, take, concat }} from "std/iter"
val show = (r: Null | Error): Null => print(if r is Error then "error" else "ok")
show(readStream("{root}/x").writeStream("{root}/x").drain())
show(readStream("{root}/x").writeStream("{root}/soft").drain())
show(readStream("{root}/x").lines().writeLines("{root}/x").drain())
show(readStream("{root}/x").lines().map(l => l).filter(_ => true).take(1).writeLines("{root}/x").drain())
show(readStream("{root}/y").lines().concat(readStream("{root}/x").lines()).take(3).writeLines("{root}/x").drain())
show(readStream("{root}/x").gzip().gunzip().writeStream("{root}/x").drain())
show(readStream("{root}/y").writeStream("{root}/copy").drain())
"#
    ));
    assert_eq!(out, vec!["error", "error", "error", "error", "error", "error", "ok"]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "a\nb\n");
    assert_eq!(std::fs::read_to_string(format!("{root}/copy")).unwrap(), "c\n");
}

#[cfg(unix)]
#[test]
fn test_a_stream_still_writes_to_devices_and_pipes() {
    let (_dir, root) = fs_sandbox();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readStream, writeStream, drain }} from "std/stream"
val show = (r: Null | Error): Null => print(if r is Error then r["message"] else "ok")
show(readStream("/dev/null").writeStream("/dev/null").drain())
show(readStream("{root}/target/keep").writeStream("/dev/null").drain())
"#
    ));
    assert_eq!(out, vec!["ok", "ok"]);
}

#[test]
fn test_a_temp_name_with_a_separator_is_an_error() {
    let out = run(r#"import { print } from "std/io"
import { tempFile, rm } from "std/fs"
val show = (r: String | Error): Null =>
  if r is Error then print("error")
  else
    val _ = rm(r, {})
    print("made")
show(tempFile({ "prefix": "../../x-" }))
show(tempFile({ "prefix": "a/b" }))
show(tempFile({ "suffix": "/../x" }))
show(tempFile({ "prefix": "lin-", "suffix": ".tmp" }))
"#);
    assert_eq!(out, vec!["error", "error", "error", "made"]);
}

#[cfg(unix)]
#[test]
fn test_a_bounded_stream_can_append_to_the_file_it_reads() {
    let (_dir, root) = fs_sandbox();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readStream, lines }} from "std/stream"
import {{ for, take, takeWhile }} from "std/iter"
import {{ writeFile, appendFile, readFile }} from "std/fs"
val x = "{root}/x"
val add = (line: String) =>
  val _ = appendFile(x, "${{line}}\n")
val _a = writeFile(x, "a\nb\nc\nd\n")
val _b = readStream(x).lines().take(2).for(add)
val _c = readStream(x).lines().takeWhile(line => line != "c").for(add)
val text = readFile(x)
if text is String then print(text)
"#
    ));
    assert_eq!(out.join("\n").trim_end(), "a\nb\nc\nd\na\nb\na\nb");
}

/// The file is sparse: it has the length and no blocks.
#[cfg(unix)]
#[test]
fn test_read_file_of_more_than_a_string_holds_is_an_error() {
    let (_dir, root) = fs_sandbox();
    let file = std::fs::File::create(format!("{root}/big")).unwrap();
    file.set_len((4 << 30) + 10).unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readFile }} from "std/fs"
val text = readFile("{root}/big")
if text is Error then print(text["message"]) else print("read")
"#
    ));
    assert_eq!(out, vec![format!("{root}/big: file is larger than 4 GB, the most a String can hold")]);
}

#[cfg(unix)]
#[test]
fn test_glob_ends_on_links_which_loop() {
    let (_dir, root) = fs_sandbox();
    let d = format!("{root}/d");
    std::fs::create_dir(&d).unwrap();
    std::fs::write(format!("{d}/x.lin"), "").unwrap();
    std::os::unix::fs::symlink(".", format!("{d}/l1")).unwrap();
    std::os::unix::fs::symlink(".", format!("{d}/l2")).unwrap();
    let out = run_with_timeout(
        &format!(
            r#"import {{ print }} from "std/io"
import {{ glob }} from "std/fs"
import {{ join }} from "std/string"
val show = (found: String[] | Error) =>
  if found is Error then print("error") else print(found.join(" "))
show(glob("{d}/**/*.lin"))
show(glob("{d}/l1/*.lin"))
"#
        ),
        "glob_loop",
        60,
    );
    assert_eq!(out.trim_end(), format!("{d}/x.lin\n{d}/l1/x.lin"));
}

#[cfg(unix)]
fn set_mode(path: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
const SHOW_PATHS: &str = r#"import { print } from "std/io"
import { ls, rm, readlink, realpath } from "std/fs"
import { join } from "std/string"
import { length } from "std/array"
val show = (found: String[] | Error) =>
  if found is Error then print(found["message"]) else print("${found.length()}")
val done = (r: Null | Error) =>
  if r is Error then print(r["message"]) else print("ok")
val one = (found: String | Error) =>
  if found is Error then print(found["message"]) else print(found)
"#;

#[cfg(unix)]
#[test]
fn test_ls_and_rm_name_the_folder_which_cannot_be_read() {
    let (_dir, root) = fs_sandbox();
    std::fs::create_dir_all(format!("{root}/t/a/locked/below")).unwrap();
    set_mode(&format!("{root}/t/a/locked"), 0);
    let out = run(&format!(
        r#"{SHOW_PATHS}
show(ls("{root}/t", {{ "recursive": true }}))
show(ls("{root}/t/a/locked", {{}}))
done(rm("{root}/t", {{ "recursive": true }}))
done(rm("{root}/absent", {{}}))
"#
    ));
    set_mode(&format!("{root}/t/a/locked"), 0o755);
    let locked = format!("{root}/t/a/locked: Permission denied");
    for line in &out[..3] {
        assert!(line.starts_with(&locked), "{out:?}");
    }
    assert!(out[3].starts_with(&format!("{root}/absent: ")), "{out:?}");
}

/// Deeper than the number of files the process may have open.
#[cfg(unix)]
#[test]
fn test_ls_lists_a_tree_deeper_than_the_open_file_limit() {
    let (_dir, root) = fs_sandbox();
    std::fs::create_dir_all(format!("{root}/deep{}", "/a".repeat(300))).unwrap();
    let bin = compiled_ok(
        lin_cmd(),
        &format!("{SHOW_PATHS}\nshow(ls(\"{root}/deep\", {{ \"recursive\": true }}))\n"),
    );
    let out = Command::new("sh")
        .args(["-c", "ulimit -n 64 && exec \"$0\""])
        .arg(&bin)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "300");
}

#[cfg(target_os = "linux")]
#[test]
fn test_a_name_which_is_not_utf8_is_an_error_not_altered() {
    use std::os::unix::ffi::OsStrExt;
    let (_dir, root) = fs_sandbox();
    let bad = std::ffi::OsStr::from_bytes(b"bad\xff");
    std::fs::create_dir_all(format!("{root}/t/sub")).unwrap();
    std::fs::write(std::path::Path::new(&format!("{root}/t/sub")).join(bad), "").unwrap();
    std::os::unix::fs::symlink(bad, format!("{root}/link")).unwrap();
    std::os::unix::fs::symlink(std::path::Path::new("t/sub").join(bad), format!("{root}/to_bad")).unwrap();
    let out = run(&format!(
        r#"{SHOW_PATHS}
show(ls("{root}/t/sub", {{}}))
show(ls("{root}/t", {{ "recursive": true }}))
one(readlink("{root}/link"))
one(realpath("{root}/to_bad"))
"#
    ));
    let named = format!("{root}/t/sub: the name bad\u{fffd} is not valid UTF-8");
    assert_eq!(out[0], named);
    assert_eq!(out[1], named);
    assert!(out[2].ends_with("the link target bad\u{fffd} is not valid UTF-8"), "{out:?}");
    assert!(out[3].ends_with("/t/sub/bad\u{fffd} is not valid UTF-8"), "{out:?}");
}

#[cfg(unix)]
#[test]
fn test_a_line_which_is_not_utf8_is_an_error_not_replaced() {
    let (_dir, root) = fs_sandbox();
    std::fs::write(format!("{root}/mid"), b"ok\nbad\xff\nlast\n").unwrap();
    std::fs::write(format!("{root}/end"), b"ok\n\xc3").unwrap();
    std::fs::write(format!("{root}/good"), "h\u{e9}\n\u{20ac}").unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readStream, lines }} from "std/stream"
import {{ for }} from "std/iter"
val show = (path: String) =>
  val r = readStream(path).lines().for(line => print(line))
  if r is Error then print(r["message"]) else print("end")
show("{root}/mid")
show("{root}/end")
show("{root}/good")
"#
    ));
    let bad = "stream did not contain valid UTF-8";
    assert_eq!(out, vec!["ok", bad, "ok", bad, "h\u{e9}", "\u{20ac}", "end"]);
}

/// The peak memory of `source`, run alone, in KiB, and what it printed.
#[cfg(target_os = "linux")]
fn peak_of(source: &str) -> (u64, String) {
    let bin = compiled_ok(lin_cmd(), source);
    let out = Command::new("/usr/bin/env")
        .args(["python3", "-I", "-c", "import resource, subprocess, sys\nr = subprocess.run([sys.argv[1]], capture_output=True, text=True)\nprint(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)\nprint(r.stdout, end='')"])
        .arg(&bin)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    let (peak, printed) = out.split_once('\n').unwrap();
    (peak.parse().unwrap(), printed.trim().to_string())
}

#[test]
fn test_reading_and_writing_split_text_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_string();
    // Lines across the 64 KiB buffer, `\r\n`, a lone `\r`, and no end to the last one.
    let long = "y".repeat(70_000);
    let text = format!("a\r\nb\n\nc\rd\r\n{long}\r\n{long}\n\u{e9}\r");
    std::fs::write(dir.path().join("in"), &text).unwrap();
    std::fs::write(dir.path().join("bad"), b"ok\n\xff\n").unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readFile, readLines, writeLines, readFileBytes, writeFileBytes, writeFile }} from "std/fs"
val lines = readLines("{root}/in")
if lines is Error then print(lines["message"]) else
  val _ = writeLines("{root}/lines", lines)
val text = readFile("{root}/in")
if text is Error then print(text["message"]) else
  val _ = writeFile("{root}/text", text)
val bytes = readFileBytes("{root}/in")
if bytes is Error then print(bytes["message"]) else
  val _ = writeFileBytes("{root}/bytes", bytes)
val _n = writeLines("{root}/none", [])
val bad = readLines("{root}/bad")
if bad is Error then print(bad["message"]) else print("read")
val badText = readFile("{root}/bad")
if badText is Error then print(badText["message"]) else print("read")
"#
    ));
    assert_eq!(out, vec![format!("{root}/bad: stream did not contain valid UTF-8"); 2]);
    let read = |name: &str| std::fs::read(dir.path().join(name)).unwrap();
    let want: String = text.lines().map(|line| format!("{line}\n")).collect();
    assert_eq!(read("lines"), want.as_bytes());
    assert_eq!(read("text"), text.as_bytes());
    assert_eq!(read("bytes"), text.as_bytes());
    assert_eq!(read("none"), b"\n");
}

#[cfg(target_os = "linux")]
#[test]
fn test_reading_a_file_holds_it_once() {
    // The sanitiser's own memory would be measured.
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_string();
    let line = "z".repeat(4095) + "\n";
    std::fs::write(dir.path().join("in"), line.repeat(16 * 1024)).unwrap();
    // 64 MiB of text, with room for the program itself but not for a second copy.
    for (name, expr) in [("readFile", "readFile"), ("readFileBytes", "readFileBytes")] {
        let (peak, printed) = peak_of(&format!(
            r#"import {{ print }} from "std/io"
import {{ {name} }} from "std/fs"
val read = {expr}("{root}/in")
if read is Error then print("error") else print("read")
"#
        ));
        assert_eq!(printed, "read");
        assert!(peak < 110 * 1024, "{name}: {peak} KiB");
    }
    let (peak, printed) = peak_of(&format!(
        r#"import {{ print }} from "std/io"
import {{ readLines, writeLines }} from "std/fs"
val lines = readLines("{root}/in")
if lines is Error then print("error") else
  val _ = writeLines("{root}/out", lines)
  print("written")
"#
    ));
    assert_eq!(printed, "written");
    assert!(peak < 120 * 1024, "lines: {peak} KiB");
}

#[test]
fn test_a_csv_field_which_is_not_utf8_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_string();
    let write = |name: &str, text: &[u8]| std::fs::write(dir.path().join(name), text).unwrap();
    write("row", b"k,v\n1,ok\n2,bad\xff\n3,no\n");
    write("quoted", b"k,v\n1,\"a\xc3\n\"\n");
    write("end", b"k,v\n1,\xc3");
    write("header", b"k,\xff\n1,2\n");
    // Larger than one read chunk, so characters straddle chunk boundaries, with ASCII after them.
    let mut text = "k,v\n".to_string();
    text.push_str(&"\u{20ac},h\u{e9}\n".repeat(20_000));
    text.push_str(&"a,b\n".repeat(40_000));
    write("good", text.as_bytes());
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readStream }} from "std/stream"
import {{ rows, recordRows }} from "std/csv"
import {{ for }} from "std/iter"
import {{ toString }} from "std/string"
val end = (r: Null | Error) => if r is Error then print(r["message"]) else print("end")
val show = (name: String) =>
  end(readStream("{root}/${{name}}").rows().for(row => print(toString(row))))
  end(readStream("{root}/${{name}}").recordRows().for(row => print(toString(row))))
  end(readStream("{root}/${{name}}").recordRows({{ "columns": ["k"] }}).for(row => print(toString(row))))
show("row")
show("quoted")
show("end")
show("header")
var count = 0
end(readStream("{root}/good").recordRows().for(row => count = count + 1))
print(toString(count))
"#
    ));
    let bad = "stream did not contain valid UTF-8";
    let head = "[\"k\", \"v\"]";
    let row = ["{\"k\": \"1\", \"v\": \"ok\"}", "{\"k\": \"1\"}"];
    let mut expected = vec![head, "[\"1\", \"ok\"]", bad, row[0], bad, row[1], bad];
    // In "quoted" and "end" the first record after the header is the bad one.
    for _ in 0..2 {
        expected.extend([head, bad, bad, bad]);
    }
    expected.extend([bad, bad, bad, "end", "60000"]);
    assert_eq!(out, expected);
}

#[cfg(unix)]
#[test]
fn test_read_text_of_a_stream_which_is_not_utf8_is_an_error() {
    let (_dir, root) = fs_sandbox();
    std::fs::write(format!("{root}/bad"), b"ok\nbad\xff\n").unwrap();
    std::fs::write(format!("{root}/cut"), b"ok\xc3").unwrap();
    std::fs::write(format!("{root}/good"), "h\u{e9} \u{20ac}").unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readStream, readText }} from "std/stream"
val show = (path: String) =>
  val text = readStream(path).readText()
  if text is Error then print(text["message"]) else print(text)
show("{root}/bad")
show("{root}/cut")
show("{root}/good")
"#
    ));
    let bad = "stream did not contain valid UTF-8";
    assert_eq!(out, vec![bad, bad, "h\u{e9} \u{20ac}"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_glob_of_a_name_which_is_not_utf8_is_an_error() {
    use std::os::unix::ffi::OsStrExt;
    let (_dir, root) = fs_sandbox();
    let bad = std::path::Path::new(std::ffi::OsStr::from_bytes(b"bad\xff"));
    let t = std::path::PathBuf::from(format!("{root}/t"));
    std::fs::create_dir_all(t.join("files")).unwrap();
    std::fs::create_dir_all(t.join("folders").join(bad)).unwrap();
    std::fs::write(t.join("files").join(bad), "").unwrap();
    std::fs::write(t.join("files/ok.lin"), "").unwrap();
    std::fs::write(t.join("folders").join(bad).join("x.lin"), "").unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ glob }} from "std/fs"
import {{ join }} from "std/string"
val show = (found: String[] | Error) =>
  if found is Error then print(found["message"]) else print(found.join(" "))
show(glob("{root}/t/files/*"))
show(glob("{root}/t/**/*.lin"))
show(glob("{root}/t/folders/*/x.lin"))
show(glob("{root}/t/files/*.lin"))
"#
    ));
    let file = format!("{root}/t/files: the name bad\u{fffd} is not valid UTF-8");
    let folder = format!("{root}/t/folders: the name bad\u{fffd} is not valid UTF-8");
    assert_eq!(out, vec![file, folder.clone(), folder, format!("{root}/t/files/ok.lin")]);
}

#[test]
fn test_a_csv_stream_refuses_the_delimiters_parse_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("in.csv");
    std::fs::write(&file, "k\u{e9}v\n\u{e9}\u{e9}1\n").unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readStream }} from "std/stream"
import {{ parse, rows, recordRows, CsvOptions }} from "std/csv"
import {{ for }} from "std/iter"
import {{ toString }} from "std/string"
val end = (r: Null | Error) => if r is Error then print(r["message"]) else print("end")
val show = (delimiter: String) =>
  val parsed = parse("a", {{ "delimiter": delimiter }})
  if parsed is Error then print(parsed["message"]) else print("parsed")
  val opts: CsvOptions = {{ "delimiter": delimiter }}
  end(readStream("{file}").rows(opts).for(row => print(toString(row))))
  end(readStream("{file}").recordRows(opts).for(row => print(toString(row))))
  end(readStream("{file}").recordRows({{ "delimiter": delimiter, "columns": ["k"] }}).for(row => print(toString(row))))
show("\u{{eb}}")
show("")
show(";;")
show("\"")
show("\r")
show("\n")
"#,
        file = file.display()
    ));
    let bad = "csv: delimiter must be a single character that is not '\"', CR, or LF";
    assert_eq!(out, vec![bad; 24]);
}

#[test]
fn test_csv_streams_read_what_parse_reads() {
    const DELIMITERS: [(char, &str); 5] = [(',', ","), (';', ";"), ('\t', "\\t"), (' ', " "), ('\0', "\\u{0}")];
    const PLAIN: [&str; 10] = ["", "a", "abcdefghijklmnopqrstu", "\u{e9}\u{20ac}", " ", "\t", "  b  ", "\t c d \t", "\0", ";"];
    const QUOTED: [&str; 9] = [
        "\"\"", "\" a \"", "\"q,\r\n q\"\"q\t\"", "\" \"", "\"; \t\"",
        // With text after the closing quote.
        "\"a\"b", "\" a \" ", "\"\"x\t ", "\"q\"\"\"yz",
    ];
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_string();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut below = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let mut cases = Vec::new();
    for file in 0..150 {
        let (delimiter, written) = DELIMITERS[file % DELIMITERS.len()];
        let mut text = String::new();
        for _ in 0..below(16) {
            // A quote in a field which did not start with one is refused.
            match below(8) {
                0 | 2 => text.push_str(QUOTED[below(QUOTED.len())]),
                1 if file % 7 == 0 => text.push_str([" \"a\"", "x\"y", "\"a\"b\"", "\"a\"b\"\""][below(4)]),
                _ => text.push_str(&PLAIN[below(PLAIN.len())].replace(delimiter, "")),
            }
            match below(5) {
                0 => text.push('\n'),
                1 => text.push_str("\r\n"),
                _ => text.push(delimiter),
            }
        }
        if below(2) == 0 {
            text.pop();
        }
        std::fs::write(dir.path().join(format!("{file}.csv")), text).unwrap();
        cases.push(format!("\"{written}\""));
    }
    std::fs::write(dir.path().join("header.csv"), " k ,\tv\t,\" w \"\n 1 , 2 ,\" 3 \"\n").unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readFile }} from "std/fs"
import {{ readStream, chunks }} from "std/stream"
import {{ parse, parseWithHeader, rows, recordRows, CsvOptions }} from "std/csv"
import {{ toString }} from "std/string"
import {{ for }} from "std/iter"
import {{ push }} from "std/array"
val check = (file: Int32, delimiter: String, trim: Boolean, size: Int32) =>
  val path = "{root}/${{file}}.csv"
  val text = readFile(path)
  val opts: CsvOptions = {{ "delimiter": delimiter, "trim": trim }}
  if text is Error then print(text["message"]) else
    val streamed: String[][] = []
    val end = readStream(path).chunks(size).rows(opts).for(row => push(streamed, row))
    val parsed = parse(text, opts)
    val eager = if parsed is Error then "error" else toString(parsed)
    val lazy = if end is Error then "error" else toString(streamed)
    if eager != lazy then print("rows ${{file}} ${{trim}} ${{size}}: ${{eager}} ${{lazy}}")
    val records: {{ String: String }}[] = []
    val recordsEnd = readStream(path).chunks(size).recordRows(opts).for(row => push(records, row))
    val keyed = parseWithHeader(text, opts)
    val eagerKeyed = if keyed is Error then "error" else toString(keyed)
    val lazyKeyed = if recordsEnd is Error then "error" else toString(records)
    if eagerKeyed != lazyKeyed then print("records ${{file}} ${{trim}} ${{size}}: ${{eagerKeyed}} ${{lazyKeyed}}")
var file = 0
[{delimiters}].for(delimiter =>
  [false, true].for(trim =>
    [1, 3, 16, 4096].for(size => check(file, delimiter, trim, size)))
  file = file + 1
)
val header = (trim: Boolean) =>
  val _ = readStream("{root}/header.csv").recordRows({{ "trim": trim, "columns": ["k", "v", " w "] }}).for(row => print(toString(row)))
header(true)
header(false)
"#,
        delimiters = cases.join(", ")
    ));
    assert_eq!(
        out,
        vec![r#"{"k": "1", "v": "2", " w ": " 3 "}"#, r#"{" w ": " 3 "}"#]
    );
}

#[cfg(unix)]
#[test]
fn test_environ_leaves_out_a_variable_which_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let bad = std::ffi::OsStr::from_bytes(b"bad\xff");
    let binary = compiled_ok(
        lin_cmd(),
        r#"import { print } from "std/io"
import { environ, getEnv } from "std/env"
val all = environ()
print(all["LIN_GOOD"] ?? "unset")
print(all["LIN_BAD_VALUE"] ?? "unset")
print(getEnv("LIN_BAD_VALUE") ?? "unset")
"#,
    );
    let out = Command::new(&binary)
        .env("LIN_GOOD", "yes")
        .env("LIN_BAD_VALUE", bad)
        .env(bad, "value")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "yes\nunset\nunset\n");
}

#[test]
fn test_csv_parse_keeps_text_after_a_closing_quote_in_the_field() {
    let out = run(r#"import { print } from "std/io"
import { parse } from "std/csv"
import { toString } from "std/string"
val show = (text: String, trim: Boolean) =>
  val parsed = parse(text, { "trim": trim })
  if parsed is Error then print("error") else print(toString(parsed))
show("\"a\"b,c\nd,e\n", false)
show("\"a\" ,c", false)
show("\" a \" , c ", true)
show("\"\"x,\"q\"\"\"y\r\n\"z\"w\rv", false)
show("\"a\"b\"", false)
show("\"a\"b\"\",c", false)
"#);
    assert_eq!(
        out,
        vec![
            r#"[["ab", "c"], ["d", "e"]]"#,
            r#"[["a ", "c"]]"#,
            r#"[[" a  ", "c"]]"#,
            r#"[["x", "q"y"], ["zw"], ["v"]]"#,
            "error",
            "error",
        ]
    );
}

// Passing a stream to a function consumes it (spec 27.9.5), whatever the function is.
#[test]
fn test_a_stream_passed_to_a_function_is_consumed() {
    for after in [
        "val a = peek(s)\nval b = s.collect()",
        "val a = same(s)\nval b = s.collect()",
        "val a = s.same()\nval b = s.peek()",
        "val a = s.peek()\nval b = s.promise()",
        "val fs = [peek]\nval a = fs[0](s)\nval b = s.collect()",
    ] {
        let src = format!(
            r#"import {{ readStream, lines, collect, promise }} from "std/stream"
val peek = (x: Stream<String>) => x.collect()
val same = (x: Stream<String>): Stream<String> => x
val s = readStream("aff.txt").lines()
{after}
"#
        );
        let (ok, out) = check_source(&src);
        assert!(!ok && out.contains("used after it was consumed"), "{after}\n{out}");
    }
}

#[test]
fn test_a_stream_passed_on_once_is_accepted() {
    let path = scratch("stream_passed_once.txt");
    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ writeFile }} from "std/fs"
import {{ readStream, lines, collect }} from "std/stream"
writeFile("{path}", "a\nb\n")
val peek = (x: Stream<String>) => x.collect()
val same = (x: Stream<String>): Stream<String> => x
val s = readStream("{path}").lines()
val t = same(s)
print("${{t}}")
val u = t.same()
print("${{peek(u)}}")
val pick = (first: Boolean) =>
  val a = readStream("{path}").lines()
  return if first then peek(a) else a.collect()
print("${{pick(true)}} ${{pick(false)}}")
"#,
        path = path.display()
    );
    assert_eq!(run(&src), ["[object]", r#"["a", "b"]"#, r#"["a", "b"] ["a", "b"]"#]);
}

#[test]
fn test_numbers_outside_a_functions_domain_are_runtime_errors() {
    let cases = [
        ("clamp(1.0, 2.0, 1.0)", "Runtime error: clamp: lo must not be greater than hi and neither may be NaN (lo = 2.0, hi = 1.0)"),
        ("clamp(1.0, NAN, 1.0)", "Runtime error: clamp: lo must not be greater than hi and neither may be NaN (lo = NaN, hi = 1.0)"),
        ("clamp(1.0, 0.0, NAN)", "Runtime error: clamp: lo must not be greater than hi and neither may be NaN (lo = 0.0, hi = NaN)"),
        ("toFixed(1.0, -1)", "Runtime error: toFixed: decimals must be between 0 and 65535, got -1"),
        ("toFixed(1.0, 65536)", "Runtime error: toFixed: decimals must be between 0 and 65535, got 65536"),
        ("decimalText(add(fromFloat(7.0e28), fromFloat(7.0e28)))", "Runtime error: decimal add: the result is out of range"),
        ("decimalText(sub(neg(fromFloat(7.0e28)), fromFloat(7.0e28)))", "Runtime error: decimal sub: the result is out of range"),
        ("decimalText(mul(fromFloat(7.0e28), fromFloat(7.0e28)))", "Runtime error: decimal mul: the result is out of range"),
        ("toString(div(fromFloat(7.0e28), fromFloat(0.0000000001), 2, 0))", "Runtime error: decimal div: the result is out of range"),
        ("length(arrayAllocate(-1))", "Runtime error: array length -1 is negative"),
        ("length(arrayAllocateFilled(-1, 7))", "Runtime error: array length -1 is negative"),
        ("length(arrayAllocateFilled(-2, true))", "Runtime error: array length -2 is negative"),
        ("length(arrayAllocateFilled(-1, \"x\"))", "Runtime error: array length -1 is negative"),
        ("length(arrayAllocateFilled(-1, 1.5))", "Runtime error: array length -1 is negative"),
    ];
    let imports = r#"import { print } from "std/io"
import { toString } from "std/string"
import { clamp, toFixed, NAN } from "std/math"
import { fromFloat, add, sub, mul, div, neg, toString as decimalText } from "std/decimal"
import { length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { async, await } from "std/async"
"#;
    for (call, message) in cases {
        let err = run_expect_err(&format!("{imports}print({call})\n"));
        assert!(err.contains(message), "{call}: {err}");
        let caught = run(&format!(
            "{imports}val made = await(async(() => {call}))\nif made is Error then print(made[\"message\"]) else print(\"made\")\n"
        ));
        assert_eq!(caught, vec![message], "{call}");
    }
}

#[test]
fn test_numbers_at_the_edge_of_a_functions_domain() {
    let out = run(r#"import { print } from "std/io"
import { toString, lengthBytes } from "std/string"
import { clamp, toFixed, isNaN, NAN, INFINITY } from "std/math"
import { elapsed } from "std/time"
print("${clamp(5.0, 2.0, 2.0)} ${clamp(-1.0, -INFINITY, INFINITY)} ${isNaN(clamp(NAN, 0.0, 1.0))} ${clamp(-0.0, 0.0, 1.0)}")
print("${toFixed(2.0, 0)} ${lengthBytes(toFixed(1.0, 65535))} ${lengthBytes(toFixed(0.1, 1100))}")
val ignored = elapsed(-9223372036854775807)
print("ok")
"#);
    assert_eq!(out, vec!["2.0 -1.0 true 0.0", "2 65537 1102", "ok"]);
}

/// The `std/math` functions built inline, against the same functions written in Lin.
#[test]
fn test_inline_math_functions_agree_with_their_definitions() {
    let source = r#"import { print } from "std/io"
import { for } from "std/iter"
import { clamp, sign, isNaN, isFinite, NAN, INFINITY } from "std/math"

val values = [0.0, -0.0, 1.0, -1.0, 2.5, -2.5, 1.0e308, -1.0e308, 5.0e-324, INFINITY, -INFINITY, NAN]
var wrong = 0
var made = 0
values.for(x =>
  val nan = x != x
  if isNaN(x) != nan then wrong = wrong + 1
  if isFinite(x) != (!nan && x != INFINITY && x != -INFINITY) then wrong = wrong + 1
  val s = if x > 0.0 then 1 else if x < 0.0 then -1 else 0
  if sign(x) != s then wrong = wrong + 1
  values.for(lo =>
    values.for(hi =>
      if lo <= hi then
        made = made + 1
        val got = clamp(x, lo, hi)
        val want = if x < lo then lo else if x > hi then hi else x
        if "${got}" != "${want}" then wrong = wrong + 1
    )
  )
)
print("${wrong} ${made}")
"#;
    let expected = vec!["0 804"];
    assert_eq!(run(source), expected);
    assert_eq!(run_no_opt(source), expected);
}

#[test]
fn test_csv_stringify_records_against_positional_rows() {
    let source = r##"
import { print } from "std/io"
import { stringify, stringifyRecords, CsvOptions } from "std/csv"
import { keys } from "std/object"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"

var seed = 7
val next = (n: Int32): Int32 =>
  seed = (seed * 75 + 74) % 65537
  return seed % n

val pieces = ["", "a", "b c", "x,y", "q\"q", "line\nbreak", "cr\r", "é", "semi;colon", "t\tab"]
val piece = (): String => pieces[next(length(pieces))]

val reference = (records: { String: String }[], columns: String[], opts: CsvOptions): String =>
  if length(records) == 0 then
    return ""
  val header: String[] = []
  val seen: { String: Boolean } = {}
  if length(columns) == 0 then
    records.for(rec => keys(rec).for(k =>
      if seen[k] == null then
        seen[k] = true
        push(header, k)
    ))
  else
    columns.for(c => push(header, c))
  val rows: String[][] = [header]
  records.for(rec => push(rows, header.map(k => rec[k] ?? "")))
  return stringify(rows, opts)

var different = 0
var bytes = 0
range(0, 600).for(round =>
  val records: { String: String }[] = []
  range(0, next(6)).for(r =>
    val rec: { String: String } = {}
    range(0, next(7)).for(f => rec[piece()] = piece())
    if next(4) == 0 then rec[piece()] = piece()
    push(records, rec)
  )
  val columns: String[] = []
  if next(3) == 0 then
    range(0, next(4)).for(c => push(columns, piece()))
  val delimiter = [",", ";", "\t"][next(3)]
  val opts: CsvOptions = if next(2) == 0 then { "delimiter": delimiter, "columns": columns } else { "delimiter": delimiter }
  val used: String[] = opts["columns"] ?? []
  val got = stringifyRecords(records, opts)
  if got != reference(records, used, opts) then different = different + 1
  bytes = bytes + length(keys({ "n": got }))
)
print("${different} ${bytes}")
"##;
    assert_eq!(run(source), vec!["0 600"]);
    let mut unoptimised = lin_cmd();
    unoptimised.env("LIN_NO_OPT", "1");
    let out = Command::new(compiled_ok(unoptimised, source)).output().expect("run the unoptimised build");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "0 600");
}
