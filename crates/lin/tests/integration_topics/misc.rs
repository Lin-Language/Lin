//! Tests that fit no other topic.

#[allow(unused_imports)]
use super::*;

#[test]
fn topic_module_hello_world_prints() {
    let output = run(r#"import { print } from "std/io"
print("hello")
"#);
    assert_eq!(output, vec!["hello".to_string()]);
}

#[test]
fn test_no_avx512_knob_builds_and_runs_a_correct_binary() {
    // `LIN_NO_AVX512=1` retargets the build to x86-64-v3 (see `strip_avx512` for the feature filter); the binary
    // must still build and compute the right answer.
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_noavx_{id}.lin"));
    let bin_path = ws.join(format!("target/lin_test_noavx_{id}"));
    fs::write(
        &src_path,
        r#"import { print } from "std/io"
import { range, reduce } from "std/iter"
print(range(0, 100000).reduce(0i64, (acc, i) => acc + i * 3))
"#,
    )
    .unwrap();
    let compile = lin_cmd()
        .env("LIN_NO_AVX512", "1")
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "{}", String::from_utf8_lossy(&compile.stderr));
    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "14999850000");
    let _ = fs::remove_file(&bin_path);
}

// Regression: a top-level mutable `var` accumulated from inside a `.for` loop body closure.
// The closure can't see main's SSA temps, so the var must be a module global written via
// GlobalValSet and read via GlobalValGet; and `acc + i` must unbox the boxed (TypeVar) loop
// element before the integer add. Previously this crashed in codegen (int op on a null ptr).
#[test]
fn test_loop_accumulates_toplevel_var() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

var total = 0
range(0, 5).for(i => total = total + i)
print(toString(total))
"#);
    assert_eq!(output, vec!["10"]);
}

// Regression (L3 — `map`/`filter` per-element box reclaim): when a combinator is NOT inlined (its
// callback is a closure value, e.g. the compiled stdlib `map`/`filter` wrapper) it reads each source
// element via `lin_array_get_tagged`, which allocates a fresh 16-byte `TaggedVal*` box (and retains
// the inner). The loop body pushed the callback result but never reclaimed that per-element box → the
// shell (always) and, for SKIPPED filter elements, the retained inner leaked every iteration. Fix:
// free the box SHELL after a `map`/`filter` push (the inner was moved/retained into the result), and
// FULLY release a filter-DROPPED element's box. A WRONG fix (full release on the keep/move path)
// double-frees the moved inner (the `filter`-over-`split` UAF). ASan guards the leak/no-double-free;
// this guards that the combinators still compute correctly through the non-inline wrapper.
#[test]
fn test_combinator_elem_box_released_and_correct() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter } from "std/iter"
import { split } from "std/string"
import { length } from "std/array"

// Non-inline filter over a fresh string array (the `filter$String`-over-`split` shape): keeps one,
// drops the rest — the dropped elements' inner strings must be released.
val keep = (only: String, name: String): Int32 =>
  val wanted = split(only, ",").filter(n => n == name)
  return length(wanted)

// Non-inline map over an AnyVal array, callback projects each element.
val sizes = (src: AnyVal): Int32 =>
  val m = map(src, x => x)
  return length(m)

val src: AnyVal = ["aa", "bb", "cc", "dd"]
var total = 0
val loop = (i: Int32, n: Int32): Int32 =>
  return if i >= n then 0
  else
    total = total + keep("a,b,c,d,e", "c")
    total = total + sizes(src)
    loop(i + 1, n)
val _ = loop(0, 50)
print(toString(total))
"#);
    // keep(...) = 1 (one match "c"); sizes(src) = 4. 50 * (1 + 4) = 250.
    assert_eq!(output, vec!["250"]);
}

#[test]
fn test_logical_not_behaviours() {
    // Consolidated logical-`!` behaviours (5 former one-build success tests → one program; each
    // case keeps its own bindings and assertions in order). The non-bool `!5` type error keeps
    // its own `run_expect_err` test below.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

// val_and_if
val ready = true
print(toString(!ready))
val flag = false
if !flag then print("taken") else print("not-taken")

// in_match_guard: `!cond` in a `when` guard
val cond = false
val describe = (n: Int32): String =>
  return match n
    has Int32 when !cond => "guard-true"
    else => "guard-false"
print(describe(1))

// precedence: `!a == b` parses as `(!a) == b`; `!` over index/call/`&&`
print(toString(!true == false))
val obj = { "ok": false }
print(toString(!obj["ok"]))
val isZero = (n: Int32): Boolean => n == 0
print(toString(!isZero(5)))
val pa = false
val pb = true
print(toString(!pa && pb))

// double_negation
val dx = true
print(toString(!!dx == dx))
print(toString(!!false))

// typevar_operand: `!b` where `b` flows through a generic lambda parameter exercises the
// unbox-to-i1 path in IR lowering.
val negate = (b) => !b
print(toString(negate(true)))
print(toString(negate(false)))
"#);
    assert_eq!(
        output,
        vec![
            "false",       // val_and_if: !ready
            "taken",       // val_and_if: if !flag
            "guard-true",  // in_match_guard
            "true",        // precedence: !true == false
            "true",        // precedence: !obj["ok"]
            "true",        // precedence: !isZero(5)
            "true",        // precedence: !pa && pb
            "true",        // double_negation: !!dx == dx
            "false",       // double_negation: !!false
            "false",       // typevar: negate(true)
            "true",        // typevar: negate(false)
        ]
    );
}

#[test]
fn test_logical_operators_short_circuit() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val x = true && true
print(toString(x))
val y = true && false
print(toString(y))
val z = false && true
print(toString(z))
val a = false || true
print(toString(a))
val b = true || false
print(toString(b))
val c = false || false
print(toString(c))
"#);
    assert_eq!(output, vec!["true", "false", "false", "true", "true", "false"]);
}

#[test]
fn test_logical_operators_short_circuit_evaluation() {
    // Spec §8: `&&` / `||` are SHORT-CIRCUITING — the RHS must NOT be evaluated when the LHS
    // already decides the result. This asserts EVALUATION order, not just the boolean value:
    //  - a side-effecting RHS (a print) must be absent from the output when short-circuited;
    //  - the canonical bounds-check guard `i < length(arr) && arr[i] > 0` must not index OOB.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

val boomTrue = (): Boolean =>
  print("BOOM-AND")
  return true
val boomFalse = (): Boolean =>
  print("BOOM-OR")
  return false

// false && _ : RHS must NOT run.
val r1 = false && boomTrue()
print(toString(r1))
// true || _ : RHS must NOT run.
val r2 = true || boomFalse()
print(toString(r2))

// Guard idiom: index is out of bounds, so the LHS is false and arr[i] must not be evaluated.
val arr = [1, 2]
val safeAnd = (i: Int32): Boolean =>
  return if i < length(arr) && arr[i] > 0 then true else false
print(toString(safeAnd(5)))
// `||` guard: LHS true short-circuits, so arr[i] must not be evaluated.
val safeOr = (i: Int32): Boolean =>
  return if i >= length(arr) || arr[i] > 0 then true else false
print(toString(safeOr(5)))

print("end")
"#);
    // No "BOOM-AND" / "BOOM-OR" lines: the side-effecting RHS never ran.
    assert!(!output.contains(&"BOOM-AND".to_string()), "&& RHS was evaluated: {:?}", output);
    assert!(!output.contains(&"BOOM-OR".to_string()), "|| RHS was evaluated: {:?}", output);
    // Guards are safe (no OOB crash) and yield false / true respectively; program reaches "end".
    assert_eq!(output, vec!["false", "true", "false", "true", "end"]);
}

#[test]
fn test_values_entries_return_native_key_and_value_types() {
    // ADR-026: `values`/`entries` are generic over the map's key and value types. A `{ UInt8: Float64 }`
    // map yields `Float64[]` and `[UInt8, Float64][]` — the annotations only type-check because the
    // results really are those types, and the arithmetic reads them natively (flat Float64 values,
    // integer keys that re-index the map). `fromEntries` round-trips the integer-keyed map.
    let output = run(r#"import { print } from "std/io"
import { values, entries, fromEntries } from "std/object"
import { toString } from "std/string"

var m: { UInt8: Float64 } = {}
m[3] = 1.5
m[10] = 2.25
val v: Float64[] = m.values()
val e: [UInt8, Float64][] = m.entries()
print(toString(v[0] + v[1]))
print(toString(e[1][0] + 1))
print(toString(m[e[1][0]] ?? 0.0))
m.entries(([k, x]) => print("${ toString(k * 2) }:${ toString(x * 2.0) }"))
val back: { UInt8: Float64 } = m.entries().fromEntries()
print(toString(back[10] ?? 0.0))

var s: { String: Int32 } = {}
s["a"] = 1
s["b"] = 2
val sv: Int32[] = s.values()
val se: [String, Int32][] = s.entries()
print(toString(sv[0] + sv[1] * 10))
print("${ se[1][0] }=${ toString(se[1][1] + 40) }")

var i: { Int32: String } = {}
i[-5] = "neg"
i[7] = "seven"
i.entries(([k, w]) => print("${ toString(k - 1) } ${ w }"))
"#);
    assert_eq!(
        output,
        vec!["3.75", "11", "2.25", "6:3.0", "20:4.5", "2.25", "21", "b=42", "-6 neg", "6 seven"]
    );
}

#[test]
fn test_values_entries_never_take_boxed_fallback_under_spec_budget() {
    // ADR-026 review regression: with the specialization budget exhausted, a generic falls back to
    // its type-erased body, whose TAGGED `V[]` result a flat `Float64[]` / `Int32[]` reader would
    // misread (it read 0). std/object's array-returning wrappers are exempt from the budget.
    let (_stderr, out) = run_with_spec_budget(r#"import { print } from "std/io"
import { keys, values, entries, fromEntries } from "std/object"
import { toString } from "std/string"

var m: { UInt8: Float64 } = {}
m[3] = 1.5
m[10] = 2.25
val v = m.values()
print(toString(v[0] + 1.0))
val e = m.entries()
print(toString(e[1][0] + 1))
print(toString(m.keys()[0] + 1))
var s: { String: Int32 } = {}
s["a"] = 1
s["b"] = 2
print(toString(s.values()[1] + 40))
val back: { UInt8: Float64 } = m.entries().fromEntries()
print(toString(back[10] ?? 0.0))
m.entries(([k, x]) => print(toString(k * 2)))
"#, "0");
    assert_eq!(out, vec!["2.5", "11", "4", "42", "2.25", "6", "20"]);
}

/// #110 / ADR-020: mutable containers are invariant in their numeric element type.
#[test]
fn test_mutable_containers_invariant_in_numeric_element() {
    let err = run_expect_err(r#"val f = (m: { String: Int32 }): Int32 => 1
val u: { String: UInt8 } = { "a": 1 }
f(u)
"#);
    assert!(err.contains("maps are mutable"), "{err}");
    let err = run_expect_err(r#"val g = (a: Int32[]): Int32 => 1
val b: UInt8[] = [1, 2]
g(b)
"#);
    assert!(err.contains("arrays are mutable"), "{err}");
    // fresh literals are never aliased
    let out = run(r#"import { print } from "std/io"
val g = (a: Int32[]): Int32 => a[1]
val xs: Int64[] = [1, 2]
val m: { String: Int64 } = { "a": 1 }
print(g([5, 6]))
print(xs[1])
print(m["a"])
"#);
    assert_eq!(out, vec!["6", "2", "1"]);
}

#[test]
fn test_from_contextual_keyword_as_identifier() {
    // `from` is a contextual keyword: reserved only as the import separator, usable
    // as an ordinary identifier (parameter, variable, field, function name) elsewhere.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val dist = (from: Int32, to: Int32): Int32 =>
  return to - from

val from = 100
val labelled = { "from": from, "to": 5 }

print(dist(3, 10).toString())
print(toString(from))
print(toString(labelled["from"]))
"#);
    assert_eq!(output, vec!["7", "100", "100"]);
}

#[test]
fn test_continuation_lines_or() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val x = false
val y = true
val result = x
  || y
print(toString(result))
"#);
    assert_eq!(output, vec!["true"]);
}

#[test]
fn test_with_lock_fault_does_not_poison_the_lock() {
    // A fault inside the callback (here a division by zero) unwinds through withLock; the lock must
    // be released cleanly so later callers still work, and the fault must surface as an Error.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { shared, withLock, async, await } from "std/async"
import { length } from "std/array"

val s = shared([1, 2, 3])
val z = 0
val p = async(() => withLock(s, a => 1 / z))
val r = await(p)
print(r["type"])
print(toString(withLock(s, a => length(a))))
"#);
    assert_eq!(output, vec!["error", "3"]);
}

#[test]
fn test_with_lock_result_roundtrip_and_inner_unchanged() {
    // `withLock` copies the callback's result out and releases the callee's +1; a returned alias of
    // the inner value must stay independent of the box.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { shared, get, withLock } from "std/async"
import { push, length } from "std/array"
import { range, for } from "std/iter"

val s = shared([1, 2, 3])
range(0, 20).for(i =>
  val a = withLock(s, x => x)
  push(a, 4)
)
print(toString(length(get(s))))
print(toString(length(withLock(s, x => [9, 9]))))
"#);
    assert_eq!(output, vec!["3", "2"]);
}

#[test]
fn test_stress_pool_many_short_tasks() {
    // Many short tasks on a small pool — exercises queue draining + worker reuse across waves.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { await, threadPool, poolAsync } from "std/async"
import { push, length } from "std/array"
import { for, range } from "std/iter"

val unwrap = (r: Int32 | Error): Int32 =>
  return match r
    is Error => 0
    else => r
val pool = threadPool(3)
var promises: Promise<Int32>[] = []
range(0, 30).for(i => push(promises, pool.poolAsync(() => 1)))
var total = 0
promises.for(p => total = total + unwrap(await(p)))
print(toString(total))
"#);
    assert_eq!(output, vec!["30"]);
}

#[test]
fn test_pool_bounds_concurrency() {
    // 4 tasks of 80ms on a 2-worker pool run in 2 waves → ~160ms (bounded), not ~80ms.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { await, threadPool, poolAsync } from "std/async"
import { sleep, now } from "std/time"

val unwrap = (r: Int32 | Error): Int32 =>
  return match r
    is Error => 0
    else => r
val pool = threadPool(2)
val start = now()
val a = pool.poolAsync(() =>
  sleep(80)
  return 1
)
val b = pool.poolAsync(() =>
  sleep(80)
  return 1
)
val c = pool.poolAsync(() =>
  sleep(80)
  return 1
)
val d = pool.poolAsync(() =>
  sleep(80)
  return 1
)
val total = unwrap(await(a)) + unwrap(await(b)) + unwrap(await(c)) + unwrap(await(d))
val elapsed = now() - start
print(toString(total))
if elapsed >= 140 then print("BOUNDED") else print("UNBOUNDED")
"#);
    assert_eq!(output, vec!["4", "BOUNDED"]);
}

#[test]
fn test_race_first_wins() {
    let output = run(r#"import { print } from "std/io"
import { async, await, race } from "std/async"
import { sleep } from "std/time"

val winner = await(race([
  async(() =>
    sleep(200)
    return "slow"
  ),
  async(() =>
    sleep(10)
    return "fast"
  )
]))
print(winner)
"#);
    assert_eq!(output, vec!["fast"]);
}

#[test]
fn test_retry_succeeds_first_try() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await, retry } from "std/async"

val p = retry(() => 7, 3)
print(toString(await(p)))
"#);
    assert_eq!(output, vec!["7"]);
}

#[test]
fn test_jq_query() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { jq, jqFirst } from "std/jq"

val data = { "users": [{ "name": "Ada", "age": 36 }, { "name": "Bob", "age": 30 }] }
print(toString(jq(data, ".users[] | .name")))
print(toString(jq(data, ".users | map(.age) | add")))
print(toString(jqFirst(data, ".users[] | .name")))
"#);
    assert_eq!(output, vec![r#"["Ada", "Bob"]"#, "[66]", "Ada"]);
}

#[test]
fn test_server_text_helper() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

import { text } from "std/http"
val resp = text(200, "hello world")
print(toString(resp["status"]))
print(resp["body"])
"#);
    assert_eq!(output, vec!["200", "hello world"]);
}

#[test]
fn test_server_parse_body() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

import { parseBody } from "std/http"
val req = { "method": "POST", "path": "/", "query": "", "headers": {}, "body": "{\"x\": 1}" }
val body = parseBody(req)
print(toString(body["x"]))
"#);
    assert_eq!(output, vec!["1"]);
}

#[test]
fn test_io_lines_reads_all_stdin_lines() {
    let output = run_with_stdin(r#"import { print } from "std/io"
import { for } from "std/iter"
import { lines } from "std/io"
val all = lines()
all.for(line => print(line))
"#, "hello\nworld\nfoo\n");
    let parts: Vec<&str> = output.lines().collect();
    assert_eq!(parts, vec!["hello", "world", "foo"],
        "lines() should yield each stdin line, got: {:?}", parts);
}

#[test]
fn test_io_read_all_returns_full_content() {
    let output = run_with_stdin(r#"import { print } from "std/io"

import { readAll } from "std/io"
val content = readAll()
print(content)
"#, "hello world");
    assert_eq!(output, "hello world",
        "readAll() should return all stdin content, got: {:?}", output);
}

#[test]
fn test_io_read_line_null_on_empty_stdin() {
    let output = run_with_stdin(r#"import { print } from "std/io"
import { toString } from "std/string"

import { readLine } from "std/io"
val line = readLine()
print(toString(line))
"#, "");
    assert_eq!(output, "null",
        "readLine() on empty stdin should return null, got: {:?}", output);
}

// End-to-end FFI test

#[test]
fn test_ffi_end_to_end_c_library() {
    // The "your-own-C" FFI mode (a built-from-source static archive) was folded from the old
    // examples/ffi into the sdl project at examples/sdl/clib/. This test builds a small program
    // against that archive and checks the C calls round-trip (int32_t<->Int32, double<->Float64,
    // and libm `sqrt` via magnitude2). The richer vendored-.so FFI mode is covered by the
    // SDL demo tests below; the per-function results are also asserted in examples/sdl/mathffi.test.lin.
    let ws = workspace_root();
    let lin_bin = lin_bin();
    let mathlib_c = ws.join("examples/sdl/clib/mathlib.c");
    // Everything this test produces lives under target/ — it never writes into the examples
    // tree (so the committed examples/sdl/clib/libmathlib.a is untouched and the fmt-corpus
    // test that scans examples/ can't race a transient file). The archive is rebuilt for the
    // CURRENT platform (a committed Linux x86-64 .a won't link on macOS), and the foreign
    // import references that freshly-built target/ archive.
    let mathlib_a = scratch("ffi_c_mathlib.a");
    let obj = scratch("ffi_c_mathlib.o");
    let output_bin = scratch("ffi_c_test");
    let ffi_example = scratch("ffi_c_smoke.lin");

    if !lin_bin.exists() {
        eprintln!("SKIP: lin binary not built; run `cargo build -p lin` first");
        return;
    }
    if !mathlib_c.exists() {
        eprintln!("SKIP: examples/sdl/clib/mathlib.c not present");
        return;
    }

    // Build a platform-correct static archive from the example's C source, into target/.
    let cc_status = Command::new("cc")
        .args(["-c", mathlib_c.to_str().unwrap(), "-o", obj.to_str().unwrap()])
        .status();
    if cc_status.map(|s| !s.success()).unwrap_or(true) {
        eprintln!("SKIP: failed to compile C library");
        return;
    }
    let ar_status = Command::new("ar")
        .args(["rcs", mathlib_a.to_str().unwrap(), obj.to_str().unwrap()])
        .status();
    if ar_status.map(|s| !s.success()).unwrap_or(true) {
        eprintln!("SKIP: failed to create static archive");
        return;
    }

    // A minimal program exercising the C ABI directly (mirrors examples/sdl/mathffi.lin's
    // bindings), linking the freshly-built target/ archive. Built with cwd=ws so the
    // workspace-relative foreign path resolves.
    std::fs::write(&ffi_example, concat!(
        "import { print } from \"std/io\"\n",
        "import { toString } from \"std/string\"\n",
        "import foreign \"{LIB}\"\n",
        "  val add: (Int32, Int32) => Int32\n",
        "  val square: (Float64) => Float64\n",
        "  val magnitude2: (Float64, Float64) => Float64\n",
        "print(\"3 + 4 = ${toString(add(3, 4))}\")\n",
        "print(\"2.5^2 = ${toString(square(2.5))}\")\n",
        "print(\"|3,4| = ${toString(magnitude2(3.0, 4.0))}\")\n",
    ).replace("{LIB}", &format!("target/{}", mathlib_a.file_name().unwrap().to_str().unwrap()))).expect("failed to write ffi smoke source");

    let compile_out = Command::new(&lin_bin)
        .args(["build", ffi_example.to_str().unwrap(), "-o", output_bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to run lin build");
    let _ = std::fs::remove_file(&ffi_example);
    assert!(compile_out.status.success(),
        "lin build failed: {}", String::from_utf8_lossy(&compile_out.stderr));

    let run_out = Command::new(&output_bin).output().expect("failed to run ffi binary");
    assert!(run_out.status.success());
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    assert!(stdout.contains("3 + 4 = 7"), "Expected '3 + 4 = 7', got: {}", stdout);
    assert!(stdout.contains("2.5^2 = 6.25"), "Expected '2.5^2 = 6.25', got: {}", stdout);
    assert!(stdout.contains("|3,4| = 5"), "Expected '|3,4| = 5', got: {}", stdout);
}

// bounce.lin: Ptr handles (window/renderer/surface/pixels) round-trip; a String title marshalled
// via withCstr; an SDL_FRect built in a poked buffer (four f32); a FIXED 60-frame loop that
// self-terminates; and a SDL_RenderReadPixels readback that PROVES real rendering — the pixel at
// the centre of the ball's final rect equals the fill colour (255,128,0) in XRGB8888 B,G,R order.
#[test]
fn test_sdl_bounce_headless() {
    let ws = workspace_root();
    let lin_bin = lin_bin();
    if !lin_bin.exists() {
        eprintln!("SKIP: lin binary not built; run `cargo build -p lin` first");
        return;
    }
    // The committed libSDL3.so is a Linux x86-64 ELF; it will not link/load on macOS. macOS SDL
    // would need a macOS dylib (future enhancement); the rpath MECHANISM itself is covered cross-
    // platform by test_ffi_vendored_shared_lib_relocatable.
    if !cfg!(target_os = "linux") {
        eprintln!("SKIP: committed libSDL3 is a Linux ELF; SDL demo tests run on Linux only");
        return;
    }
    // The real libSDL3.so is committed; skip only if it is somehow absent on this platform.
    if !ws.join("examples/sdl/libs/libSDL3.so").exists() {
        eprintln!("SKIP: examples/sdl/libs/libSDL3.so not present");
        return;
    }
    let stdout = run_sdl_demo(&ws, &lin_bin, "examples/sdl/bounce.lin", "sdl_bounce_test");
    assert!(stdout.contains("window handle non-null: true"), "got: {}", stdout);
    assert!(stdout.contains("renderer handle non-null: true"), "got: {}", stdout);
    // Fixed frame count — the demo self-terminates (real SDL3 emits no QUIT headless).
    assert!(stdout.contains("frames drawn: 60"), "got: {}", stdout);
    // SDL_RenderReadPixels readback proves real software rendering happened: the readback
    // pixel inside the ball's final rect equals the fill colour (255,128,0) in XRGB8888
    // B,G,R order. The ball now follows a vector-velocity path with a per-frame rotation
    // (vector.lin/matrix.lin), so the final rect — and the sampled pixel — sit at [78,193].
    assert!(stdout.contains("pixel[78,193] = 255,128,0"), "got: {}", stdout);
    assert!(stdout.contains("rendered pixel matches fill: true"), "got: {}", stdout);
    // The your-own-C FFI binding (clib/libmathlib.a) is linked into the same binary as the
    // vendored SDL .so: a `magnitude2` (libm sqrt) distance is computed from the final position.
    assert!(stdout.contains("distance to centre (via C magnitude2):"), "got: {}", stdout);
    assert!(stdout.contains("done"), "got: {}", stdout);
}

#[test]
fn test_vulkan_game_headless() {
    let ws = workspace_root();
    let lin_bin = lin_bin();
    if !lin_bin.exists() {
        eprintln!("SKIP: lin binary not built; run `cargo build -p lin` first");
        return;
    }
    if !cfg!(target_os = "linux") {
        eprintln!("SKIP: the vendored libSDL3/libvkshim are Linux ELFs; Vulkan game test runs on Linux only");
        return;
    }
    if !ws.join("examples/vulkan_game/libs/libvkshim.so").exists() || !vulkan_loader_present() {
        eprintln!("SKIP: libvkshim.so not present or no Vulkan loader (libvulkan.so.1) installed");
        return;
    }
    let example_path = ws.join("examples/vulkan_game/main.lin");
    let output_bin = scratch("vulkan_game_test");
    let compile_out = Command::new(&lin_bin)
        .args(["build", example_path.to_str().unwrap(), "-o", output_bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to run lin build");
    assert!(
        compile_out.status.success(),
        "lin build vulkan_game failed: {}",
        String::from_utf8_lossy(&compile_out.stderr)
    );
    let screenshot = scratch("vulkan_game_test.png");
    let _ = fs::remove_file(&screenshot);
    // Run from an unrelated directory: the shaders are found relative to the source and
    // LD_LIBRARY_PATH is cleared to prove the baked-in rpath finds the vendored libSDL3 and libvkshim.
    let run_out = Command::new(&output_bin)
        .args(["--headless", "--frames", "180", "--screenshot", screenshot.to_str().unwrap()])
        .current_dir(std::env::temp_dir())
        .env_remove("LD_LIBRARY_PATH")
        .output()
        .expect("failed to run vulkan_game binary");
    let stdout = String::from_utf8_lossy(&run_out.stdout).into_owned();
    if run_out.status.code() == Some(3) {
        eprintln!("SKIP: no usable Vulkan driver (install mesa-vulkan-drivers for lavapipe): {}", stdout);
        return;
    }
    assert!(
        run_out.status.success(),
        "vulkan_game headless failed: status={} stdout={} stderr={}",
        run_out.status,
        stdout,
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert!(stdout.contains("rendered 180 frames"), "got: {}", stdout);
    assert!(!stdout.contains("FAIL"), "got: {}", stdout);
    for check in [
        "PASS sky colour at the top-left corner",
        "PASS lit green ground fills much of the view",
        "PASS the craft is drawn where the camera projects it",
        "PASS a life pip is drawn in the HUD corner",
        "PASS a score pip is drawn in the opposite HUD corner",
    ] {
        assert!(stdout.contains(check), "missing `{}` in: {}", check, stdout);
    }
    let png = fs::read(&screenshot).expect("screenshot not written");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "screenshot is not a PNG");
}

#[test]
fn test_mixed_integer_width_arithmetic_widens_to_result() {
    // Arithmetic between two DIFFERENT integer widths must widen both operands AND the op to the
    // result width the checker assigned. Under mixed-signedness widening `Int32 + UInt8` (and even
    // `Int32 + UInt32`, both 32-bit) yields Int64, so the add must run at i64 — otherwise codegen
    // emits `add i32` into an i64 box/return slot (LLVM type mismatch / miscompile). Regression
    // guard for the operand-width-reconciliation fix in compile_binary_op_values.
    let out = run(
        "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\n\
         type D = { \"a\": Int32, \"b\": UInt8 }\nval f = (d: D): Int64 => d[\"a\"] * 12 + d[\"b\"]\n\
         print(toString(f({ \"a\": 2024, \"b\": 3 })))\n",
    );
    assert_eq!(out, vec!["24291"], "Int32*12 + UInt8 must compute at the Int64 result width");

    // Mixed-sign same-width: Int32 + UInt32 -> Int64. Unsigned operand must zero-extend (stay
    // positive), not sign-extend into a negative.
    let out = run(
        "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\n\
         type D = { \"a\": Int32, \"b\": UInt32 }\nval f = (d: D): Int64 => d[\"a\"] + d[\"b\"]\n\
         print(toString(f({ \"a\": 1, \"b\": 4000000000 })))\n",
    );
    assert_eq!(out, vec!["4000000001"], "Int32 + UInt32 must widen to i64 and zero-extend the unsigned operand");

    // A UInt8 read mixed with an Int32 literal in a chained bitwise/shift expression (the
    // std/bytes u32FromBe shape) must still compile — the fix must not infinitely recurse when an
    // operand's LLVM value width differs from its static type width.
    let out = run(
        "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\n\
         import { u32FromBe } from \"std/bytes\"\n\
         val bytes: UInt8[] = [255, 255, 255, 255]\nprint(toString(u32FromBe(bytes, 0)))\n",
    );
    assert_eq!(out, vec!["4294967295"], "chained shift/or over UInt8 reads must compile and be correct");
}

#[test]
fn test_suffix_overrides_expected_context_conflict() {
    // A suffix pins the type; assigning an i64-suffixed literal to an Int32 binding is a
    // type error (the suffix wins over context, then compatibility is checked) — not a
    // silent reinterpretation.
    let err = run_expect_err(r#"import { print } from "std/io"
val x: Int32 = 5i64
print("unreachable")
"#);
    assert!(
        err.contains("Int32") && (err.contains("Int64") || err.contains("Expected")),
        "expected a type-mismatch error for i64 suffix into Int32, got:\n{}",
        err
    );
}

#[test]
fn test_append_prepend_basic_and_representation() {
    // append/prepend are runtime intrinsics (lin_array_append_dyn / _prepend_dyn) that
    // PRESERVE the input's representation. AnyVal[] stays AnyVal[]; a flat UInt8[]/Int32[] stays
    // flat (proven byte-level via u32FromBe, which reads `(*arr).data as *const u8` — a tagged
    // result would decode garbage); String[] stays tagged and its strings survive RC retain.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { append, prepend, length } from "std/array"
import { u32FromBe } from "std/bytes"

// AnyVal[] (tagged scalars)
val nums = [1, 2, 3]
print(toString(append(nums, 4)))     // [1, 2, 3, 4]
print(toString(prepend(nums, 0)))    // [0, 1, 2, 3]
print(toString(length(append(nums, 4))))  // 4

// flat UInt8[] — latent-bug check: index AND byte-level read must be correct.
val b: UInt8[] = [170, 187, 204]
val ap: UInt8[] = append(b, 221)     // [170,187,204,221] = 0xAABBCCDD
print(toString(ap[3]))               // 221 (element access)
print(toString(u32FromBe(ap, 0)))    // 2864434397 (packed bytes ⇒ still flat)
val bb: UInt8[] = [187, 204, 221]
val pp: UInt8[] = prepend(bb, 170)   // [170,187,204,221]
print(toString(u32FromBe(pp, 0)))    // 2864434397 (prepend also stays flat)

// flat Int32[]
val ia: Int32[] = [10, 20]
print(toString(append(ia, 30)[2]))   // 30
print(toString(prepend(ia, 5)[0]))   // 5

// String[] (tagged, RC) — strings print correctly after retain.
val ss = ["a", "b"]
print(append(ss, "c")[2])            // c
print(prepend(ss, "z")[0])           // z
"#);
    assert_eq!(
        out,
        vec![
            "[1, 2, 3, 4]", "[0, 1, 2, 3]", "4",
            "221", "2864434397", "2864434397",
            "30", "5",
            "c", "z",
        ]
    );
}

#[test]
fn test_discarded_filter_result_in_loop_correct() {
    // Companion to the map case for `filter` (also returns a fresh `AnyVal` array). Each iteration
    // discards the filtered array; the per-iteration release must reclaim it without corrupting
    // the source literal or the count. 20000 iterations; each filter keeps the 2 elements > 0
    // (1 and 2 are always > i is false for i>=1, so use a fixed predicate): [1,2,3,4] filtered by
    // x > 2 yields [3,4] every time → 20000 * 2 = 40000.
    let out = run(r#"import { length } from "std/array"
import { range, for, filter } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"

var c = 0
range(0, 20000).for(i =>
  val m = [1, 2, 3, 4].filter(x => x > 2)
  c = c + length(m)
)
print(toString(c))
"#);
    assert_eq!(out, vec!["40000"]);
}

#[test]
fn test_tco_loop_fresh_arg_releases_old_slot_value() {
    // Per-iteration TCO param release (fixes the dominant TCO-loop leak class): a tail-recursive
    // function whose recurring arg is a FRESH heap value each iteration must release the PRIOR
    // slot value before the back-edge overwrites it, instead of leaking it (the lowerer's
    // scope-exit release lands in the unreachable `tco_post` block). ASan is the actual leak/
    // double-free guard (see the ci.yml `asan` job + the synthetic repros); this test pins the
    // OBSERVABLE behavior: every aliasing shape computes the correct result and does not crash.
    //
    // Shapes exercised: (a) fresh array threaded as the recurring arg; (b) a SECOND param threaded
    // UNCHANGED alongside the fresh one (must not be released — the alias guard); (c) fresh union/
    // AnyVal box; (d) an array mutated IN PLACE and passed back (new value == old slot — alias guard).
    let out = run(r#"
import { push, length } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"

// (a)+(b): `acc` threaded unchanged, `fresh` rebuilt every round.
val sumFresh = (acc: AnyVal, fresh: AnyVal, k: Int32): Int32 =>
  return if k <= 0 then length(acc)
  else
    var f: AnyVal = []
    push(f, k)
    push(f, k + 1)
    sumFresh(acc, f, k - 1)

// (c): fresh union/AnyVal box every round.
val unionLoop = (m: String | Int32, k: Int32): Int32 =>
  return if k <= 0 then k
  else
    val fresh: String | Int32 = "r${k}"
    unionLoop(fresh, k - 1)

// (d): same array mutated in place and passed back (new == old slot value).
val growInPlace = (acc: AnyVal, k: Int32): Int32 =>
  return if k <= 0 then length(acc)
  else
    push(acc, k)
    growInPlace(acc, k - 1)

val a: AnyVal = [1, 2, 3]
var f0: AnyVal = []
print(toString(sumFresh(a, f0, 50)))
print(toString(unionLoop(0, 50)))
var g: AnyVal = []
print(toString(growInPlace(g, 50)))
"#);
    // sumFresh returns length(acc) = 3 (acc threaded unchanged, never mutated).
    // unionLoop returns k at the base case = 0.
    // growInPlace pushes 50 elements into the same array → length 50.
    assert_eq!(out, vec!["3", "0", "50"]);
}

// D3a: mutation-through-param for both packed and boxed wide records.
#[test]
fn test_d3a_mutation_through_param_packed() {
    let out = run(r#"import { print } from "std/io"
type Wide = { "x": Int32, "y": Int32 }
val setX = (r: { "x": Int32 }) =>
  r["x"] = 99
val main = () =>
  val w: Wide = { "x": 1, "y": 2 }
  setX(w)
  print("x=${w["x"]} y=${w["y"]}")
main()
"#);
    // D3a: packed wide record param is specialised → shared; mutation visible in caller.
    assert_eq!(out, vec!["x=99 y=2"]);
}

#[test]
fn test_d3a_mutation_through_param_boxed() {
    let out = run(r#"import { print } from "std/io"
val setType = (r: { "type": String }) =>
  r["type"] = "changed"
val main = () =>
  val jx: AnyVal = 0
  val w = { "type": "orig", "blob": jx }
  setType(w)
  print("type=${w["type"]}")
main()
"#);
    // Boxed wide records already share through anon params (boxed path unchanged).
    assert_eq!(out, vec!["type=changed"]);
}

// D3a: two different concrete layouts calling the same anon-param function → two specialisations.
#[test]
fn test_d3a_two_different_layouts_two_specs() {
    let out = run(r#"import { print } from "std/io"
type A = { "v": Int32, "a": Int32 }
type B = { "v": Int32, "b": String }
val setV = (r: { "v": Int32 }) =>
  r["v"] = 77
val main = () =>
  val wa: A = { "v": 1, "a": 10 }
  val wb: B = { "v": 2, "b": "hello" }
  setV(wa)
  setV(wb)
  print("a=${wa["v"]} b=${wb["v"]}")
main()
"#);
    // Each layout gets its own specialisation; mutations through both are visible.
    assert_eq!(out, vec!["a=77 b=77"]);
}

#[test]
fn test_tail_call_aliased_and_merged_borrowed_child_args() {
    // Issue #87 / PR #156 review: a borrowed packed child must get one reference PER tail-call slot
    // it fills, however it reaches the call. `w(c, c, n + 1)` (one value, two slots), a `val c = t["c"]`
    // copy, `if left then e["l"] else e["r"]` (a merge of two borrowed SumNode children),
    // `if … then null else t["c"]`, and a nested sealed-record child `o["i"]` each used to leave a
    // slot without its own +1 (use-after-free, then double free). Memory-capped, so a surplus retain
    // would show up as a leak.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type T = { "v": Int32, "c": T | Null }
val w = (a: T | Null, b: T | Null, n: Int32): Int32 => match a
  is T =>
    val c = a["c"]
    w(c, c, n + 1)
  else => n
val w2 = (a: T | Null, b: T | Null, n: Int32): Int32 => match a
  is T => w2(a["c"], a["c"], n + 1)
  else => n
val cnt = (t: T | Null, acc: Int32): Int32 => match t
  is T =>
    val c = t["c"]
    cnt(c, acc + t["v"])
  else => acc
val cnt2 = (t: T | Null, acc: Int32): Int32 => match t
  is T => cnt2(if acc > 100 then null else t["c"], acc + t["v"])
  else => acc
val mkT = (n: Int32, acc: T): T => if n == 0 then acc else mkT(n - 1, { "v": n, "c": acc })
type Num = { "k": "num", "v": Int32 }
type Two = { "k": "two", "l": Ex, "r": Ex }
type Ex = Num | Two
val walk = (e: Ex, left: Boolean, acc: Int32): Int32 => match e
  is Two => walk(if left then e["l"] else e["r"], !left, acc + 1)
  is Num => acc + e["v"]
val mk = (n: Int32, acc: Ex): Ex => if n == 0 then acc else mk(n - 1, { "k": "two", "l": acc, "r": { "k": "num", "v": n } })
type I = { "x": Int32, "s": String }
type O = { "i": I, "n": Int32 }
val f = (i: I, o: O, n: Int32): Int32 => if n == 0 then i["x"] else f(o["i"], o, n - 1)
val mkO = (k: Int32): O => { "i": { "x": k, "s": "hello world string" }, "n": k }
var total = 0
range(0, 50000).for(i =>
  val t = mkT(5, { "v": 0, "c": null })
  total = total + w(t, null, 0) + w2(t, null, 0) + cnt(t, 0) + cnt2(t, 0)
  total = total + walk(mk(6, { "k": "num", "v": 1 }), true, 0) + f({ "x": 0, "s": "a" }, mkO(7), 5)
)
print(total)
print(w(mkT(5, { "v": 0, "c": null }), null, 0))
print(cnt2(mkT(5, { "v": 0, "c": null }), 0))
print(walk(mk(6, { "k": "num", "v": 1 }), true, 0))
print(f({ "x": 0, "s": "a" }, mkO(7), 5))
"#);
    assert_eq!(
        output,
        vec![
            r#"2650000"#,
            r#"6"#,
            r#"15"#,
            r#"4"#,
            r#"7"#,
        ]
    );
}

#[test]
fn test_wavec_find_some_every_direct_call() {
    // Wave C lowerer extension: find/some/every with a BARE named no-capture predicate emit a
    // DIRECT call to the predicate function, not an indirect closure call. Verifies both the
    // IR shape (no %ir_fnp indirect dispatch in the devirted spec) and correct runtime output.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { find, some, every } from "std/iter"

val isEven = (x: Int32) => x % 2 == 0
val isBig = (x: Int32) => x > 100

val xs = [1, 3, 5, 6, 7, 8]
print(toString(find(xs, isEven)))
print(toString(find(xs, isBig)))
print(toString(some(xs, isEven)))
print(toString(every(xs, isEven)))
var threshold = 4
print(toString(find(xs, x => x > threshold)))
"#);
    assert_eq!(output, vec!["6", "null", "true", "false", "5"]);
}

#[test]
fn test_getset_fuse_soundness_call_in_window_disqualifies() {
    // Soundness regression: get-set fusion holds the raw upsert slot pointer across the
    // get→set window. A CALL in that window can grow/realloc the same map, dangling the
    // pointer. `grow` here inserts 2000 keys (several reallocs) BETWEEN the get and the set
    // on key "HELLO"; fusion must be disqualified (call guard) so the final write lands in
    // the live slot. Correct result is 101 (100 + 1); a dangling write would lose it.
    let output = run(r#"import { print } from "std/io"
import { toString, substring } from "std/string"
var m: { String: Int64 } = {}
val grow = (n: Int32): Null =>
  return if n <= 0 then null
  else
    m[toString(n)] = 7i64
    grow(n - 1)
val seq = "HELLOWORLD"
val key = substring(seq, 0, 5)
m[key] = 100i64
val cur = m[key]
val ig = grow(2000)
m[key] = if cur == null then 1i64 else cur + 1i64
print(toString(m[key]))
"#);
    assert_eq!(output, vec!["101"]);
}

#[test]
fn test_file_that_reports_zero_tests_fails() {
    let (ok, stderr) = run_test_human(
        r#"import { suite, run } from "std/test"

run(suite("empty", []))
"#,
    );
    assert!(!ok, "a file that runs zero tests must fail; got:\n{}", stderr);
    assert!(stderr.contains("no tests ran"), "got:\n{}", stderr);
}

#[test]
fn test_file_that_never_calls_run_fails() {
    let (ok, stderr) = run_test_human("import { print } from \"std/io\"\nprint(\"hi\")\n");
    assert!(!ok, "a test file with no run() must fail; got:\n{}", stderr);
    assert!(stderr.contains("no tests ran"), "got:\n{}", stderr);
}

#[test]
fn test_numeric_widening_at_every_value_position() {
    // Narrow signed/unsigned ints flowing into wider declared slots: call args, annotated
    // returns, a lambda passed to a user HOF (callback return widening), array/tuple/record/map
    // literal elements, `if` and `match` arms.
    let output = run(r#"import { print } from "std/io"
val u: UInt8 = 200
val s: Int8 = -100
val takeI64 = (n: Int64): Int64 => n * 2
print(takeI64(u))
print(takeI64(s))
val retU = (x: UInt8): Int32 => x
val retS = (x: Int8): Int64 => x
print(retU(u))
print(retS(s))
val apply = (g: (UInt8) => Int32, v: UInt8): Int32 => g(v)
print(apply(x => x, u))
val arr: Int64[] = [u, s]
print(arr)
val tup: [Int32, Int64] = [u, s]
print(tup)
val obj: { "a": Int32, "b": Int64 } = { "a": u, "b": s }
print(obj)
val mp: { String: Int32 } = { "a": u, "b": s }
print(mp)
val i3 = (b: Boolean): Int32 => if b then u else s
print(i3(true))
print(i3(false))
val m2 = (n: Int32): Int64 => match n
  is 0 => s
  else => u
print(m2(0))
print(m2(1))
"#);
    assert_eq!(output, vec![
        "400", "-200", "200", "-100", "200", "[200, -100]", "[200, -100]",
        r#"{"a": 200, "b": -100}"#, r#"{"a": 200, "b": -100}"#, "200", "-100", "-100", "200",
    ]);
}

#[test]
fn bundled_toolchain_links_fully_static_binary_without_any_c_compiler() {
    let Some(tc) = bundled_toolchain_dir() else { return };
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = workspace_root().join(format!("target/lin_bundled_src_{}.lin", id));
    fs::write(
        &src,
        r#"import { print } from "std/io"
import { map, filter, reduce } from "std/iter"
import { toUpper } from "std/string"

val words = ["the", "quick", "brown", "fox"]
print(words.map(w => w.toUpper()))
print([1, 2, 3, 4, 5, 6].filter(n => n % 2 == 0).reduce(0, (acc, n) => acc + n))
val obj = { "name": "lin", "version": 2 }
print(obj)
print(1.5 * 4.0)
"#,
    )
    .unwrap();
    // DEFAULT selection (no LIN_LINKER) with an EMPTY PATH: the bundled toolchain must be picked
    // automatically and nothing from PATH may be needed.
    let out = assert_bundled_matches_system(&tc, &src, &format!("auto_{}", id), false);
    let _ = fs::remove_file(&src);
    assert!(out.contains("QUICK") && out.contains("lin"), "unexpected output:\n{out}");
}

#[test]
fn test_example_annotated_fn_vals() {
    let out = run(&fs::read_to_string(workspace_root().join("examples/annotated-fn-vals/main.lin")).unwrap());
    assert_eq!(out, vec!["4", "4", "200", "7", "1000000", "1", "a"]);
}

#[test]
fn test_has_arm_does_not_excuse_unaddressed_members() {
    // A `has` arm cannot cover primitives or an unnamed discriminated variant: hard errors.
    for src in [
        "val f = (x: String | Int32 | { \"k\": Int32 }): String =>\n  return match x\n    is String => \"s\"\n    has { \"k\": k } => \"k\"\n",
        "type R = { \"type\": \"a\", \"v\": Int32 } | { \"type\": \"b\", \"w\": String }\nval f = (r: R): String =>\n  return match r\n    has { \"type\": \"a\", v } => \"a\"\n",
    ] {
        let (ok, output) = check_source(src);
        assert!(!ok && output.contains("non-exhaustive"), "expected error for:\n{src}\ngot: {output}");
    }
}

#[test]
fn genuine_tail_recursion_still_loops_no_opt() {
    let out = run_no_opt(r#"import { print } from "std/io"
val viaIf = (n: Int32, acc: Int64): Int64 => if n == 0 then acc else viaIf(n - 1, acc + 1)
print(viaIf(10000000, 0))
val viaMatch = (n: Int32, acc: Int64): Int64 =>
  return match n
    is 0 => acc
    else => viaMatch(n - 1, acc + 2)
print(viaMatch(10000000, 0))
val viaBlock = (n: Int32, acc: Int64): Int64 =>
  return if n == 0 then acc
  else
    val m = n - 1
    viaBlock(m, acc + 1)
print(viaBlock(10000000, 0))
val viaNested = (n: Int32, acc: Int64): Int64 =>
  return if n == 0 then acc
  else
    match n % 2
      is 0 => viaNested(n - 1, acc + 1)
      else => if n > 0 then viaNested(n - 1, acc + 1) else acc
print(viaNested(10000000, 0))
"#);
    assert_eq!(out, vec!["10000000", "20000000", "10000000", "10000000"]);
}

#[test]
fn test_wrapping_div_mod_shift_all_widths() {
    // (type name, bits, signed, min literal expr, base value for shifts)
    let types: [(&str, u32, bool, &str, i128); 7] = [
        ("Int8", 8, true, "-128", -128),
        ("Int16", 16, true, "-32768", -32768),
        ("Int32", 32, true, "-2147483648", -2147483648),
        ("Int64", 64, true, "-9223372036854775808", i64::MIN as i128),
        ("UInt8", 8, false, "200", 200),
        ("UInt16", 16, false, "60000", 60000),
        ("UInt32", 32, false, "4000000000", 4000000000),
    ];
    let norm = |x: i128, bits: u32, signed: bool| -> i128 {
        let m = x & ((1i128 << bits) - 1);
        if signed && m >= (1i128 << (bits - 1)) { m - (1i128 << bits) } else { m }
    };
    let mut src = String::from("import { print } from \"std/io\"\nimport { toString } from \"std/string\"\n");
    let mut expected: Vec<String> = Vec::new();
    for (t, bits, signed, min_expr, base) in types.iter() {
        let (t, bits, signed, base) = (*t, *bits, *signed, *base);
        src += &format!("val div_{t} = (a: {t}, b: {t}): {t} => a / b\n");
        src += &format!("val mod_{t} = (a: {t}, b: {t}): {t} => a % b\n");
        src += &format!("val shl_{t} = (a: {t}, n: Int32): {t} => a << n\n");
        src += &format!("val shr_{t} = (a: {t}, n: Int32): {t} => a >> n\n");
        src += &format!("val m_{t}: {t} = {min_expr}\n");
        src += &format!("val one_{t}: {t} = 1\n");
        src += &format!("val base_{t}: {t} = {min_expr}\n");
        let amounts: Vec<i32> = vec![
            0, 1, bits as i32 - 1, bits as i32, bits as i32 + 1, bits as i32 + 8, -1, -(bits as i32),
        ];
        if signed {
            // runtime operands
            src += &format!("print(toString(div_{t}(m_{t}, -1)))\nprint(toString(mod_{t}(m_{t}, -1)))\n");
            // const-folded operands
            src += &format!("print(toString(m_{t} / -1))\nprint(toString(m_{t} % -1))\n");
            for k in ["div", "mod", "div", "mod"] {
                expected.push(if k == "div" { norm(base, bits, true).to_string() } else { "0".to_string() });
            }
        }
        let shl_base: i128 = if signed { 1 } else { base };
        for n in &amounts {
            let m = ((*n as u32) as u64 & (bits as u64 - 1)) as u32;
            let l = norm(shl_base << m, bits, signed).to_string();
            let r = norm(base >> m, bits, signed).to_string();
            let lb = if signed { format!("one_{t}") } else { format!("base_{t}") };
            let amt = if *n < 0 { format!("0 - {}", -*n) } else { n.to_string() };
            // runtime
            src += &format!("print(toString(shl_{t}({lb}, {amt})))\nprint(toString(shr_{t}(base_{t}, {amt})))\n");
            // const-folded
            src += &format!("print(toString({lb} << ({amt})))\nprint(toString(base_{t} >> ({amt})))\n");
            expected.extend([l.clone(), r.clone(), l, r]);
        }
    }
    let opt = run_env(&src, &[]);
    let noopt = run_env(&src, &[("LIN_NO_OPT", "1")]);
    assert_eq!(opt, noopt, "optimised and LIN_NO_OPT builds disagree");
    assert_eq!(opt, expected);
}

// #275: `==` / `!=` across unrelated runtime kinds (Null / Boolean / Number / String) is `false` /
// `true` (spec section 9) - never a representation-level match, a verifier error, or a panic.
#[test]
fn test_equality_across_unrelated_static_types() {
    let output = run_rc_strict(r#"import { print } from "std/io"
val n: Null = null
val t: Boolean = true
val s: String = "1"
val i: Int32 = 0
val i64: Int64 = 1
val f: Float64 = 0.5
print(null == 0)
print(null == 0.0)
print(n == 0)
print(n == 0.5)
print(i == n)
print(i != n)
print(n == null)
print(n != null)
print(t == 2)
print(t == 1)
print(t == 1.0)
print(t != 1)
print(t == true)
print(s == 1)
print(s != 1)
print(s == 0.5)
print(1 == s)
print(i64 == s)
print(f == n)
print(t == s)
print(n == s)
print(1 == 1.0)
print(i == 0.0)
print(s == "1")
val ua: AnyVal = null
val ub: Int32 | Null = null
val uc: AnyVal = true
val ud: AnyVal = "1"
val ue: Int32 | String = 1
print(ua == 0)
print(ub == 0)
print(uc == 1)
print(ud == 1)
print(ue == "1")
print(ua != 0)
print(ub != 0)
print(uc != 1)
print(ud != 1)
print(ue != "1")
print(0 == ua)
print(1 == uc)
print(uc == 1.0)
print(ua == 0.0)
"#);
    assert_eq!(output, vec![
        "false", "false", "false", "false", "false", "true", "true", "false",
        "false", "false", "false", "true", "true",
        "false", "true", "false", "false", "false", "false", "false", "false",
        "true", "true", "true",
        "false", "false", "false", "false", "false",
        "true", "true", "true", "true", "true",
        "false", "false", "false", "false",
    ]);
}

/// #295 review (5): the tag comes from the module's resolved identity, not its source text, so a
/// comment-only edit to an imported module must not change what its dependents' cache entries were
/// keyed on (their typed modules and signatures stay valid).
#[test]
fn test_comment_edit_does_not_change_declaration_ids_or_dependent_cache_keys() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_tag_cmt_{}", id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("lib.lin"), "export type Node = { \"v\": Int32, \"next\": Node | Null }\nexport val one = (): Node => { \"v\": 1, \"next\": null }\n").unwrap();
    fs::write(dir.join("mid.lin"), "import { Node, one } from \"./lib\"\nexport val head = (): Node => one()\n").unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, "import { print } from \"std/io\"\nimport { head } from \"./mid\"\nprint(head()[\"v\"])\n").unwrap();
    let bin = dir.join("main_bin");
    let build = || {
        let out = lin_cmd()
            .args(["build", main.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    };
    let sigs = || {
        let mut v: Vec<(String, u64)> = fs::read_dir(cache_entry_dir(&dir))
            .map(|rd| rd.filter_map(|e| e.ok()).filter(|e| e.path().extension().map_or(false, |x| x == "sig"))
                .map(|e| (e.file_name().to_string_lossy().to_string(), e.metadata().unwrap().len())).collect())
            .unwrap_or_default();
        v.sort();
        v
    };
    build();
    let mid_sig_before: Vec<String> = sigs().into_iter().map(|(n, _)| n).collect();
    // A comment-only edit of `lib.lin`: `mid`'s cache key folds in lib's SIGNATURE hash, which must
    // not move, so no new `.sig` for `mid` appears (only lib's own key changes).
    fs::write(dir.join("lib.lin"), "// edited comment\nexport type Node = { \"v\": Int32, \"next\": Node | Null }\nexport val one = (): Node => { \"v\": 1, \"next\": null }\n").unwrap();
    build();
    let after: Vec<String> = sigs().into_iter().map(|(n, _)| n).collect();
    let new_sigs = after.iter().filter(|n| !mid_sig_before.contains(n)).count();
    assert_eq!(new_sigs, 1, "only lib.lin's own key may change after a comment edit; before={mid_sig_before:?} after={after:?}");
    let run_out = Command::new(&bin).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "1");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_projection_load_every_source_and_slot_class_stage8() {
    // Stage 8: one projection load (`Codegen::load_projected_field`) serves a known packed source,
    // a boxed record read by name and a map source. A record with a field of every slot class goes
    // through AnyVal, a reordered and a widened layout, nested nullable records, arrays of records
    // written through the index, and int-literal-union / sum-typed fields.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { for, range } from "std/iter"

type Pt = { "x": Int32, "y": Int32 }
type PtR = { "y": Int32, "x": Int32 }
type Wide = { "x": Int32, "y": Int32, "z": String }
type Dice = 1 | 2 | 3
type Shape = { "kind": "c", "r": Int32 } | { "kind": "s", "w": Int32, "h": Int32 }
type Row = { "id": Int32, "name": String, "nick": String | Null, "pt": Pt, "opt": Pt | Null, "tags": String[], "pts": Pt[], "any": AnyVal, "m": { String: Int32 } }

val mk = (n: Int32): Row =>
  return { "id": n, "name": "r${n}", "nick": if n % 2 == 0 then "k${n}" else null, "pt": { "x": n, "y": n + 1 },
    "opt": if n % 3 == 0 then { "x": 9, "y": 8 } else null, "tags": ["a", "b${n}"],
    "pts": [{ "x": 1, "y": 2 }, { "x": n, "y": n }], "any": if n % 2 == 0 then n else "s${n}",
    "m": { "a": n } }

val show = (r: Row): String =>
  return "${r["id"]} ${r["name"]} ${r["nick"] ?? "-"} ${r["pt"]["x"]},${r["pt"]["y"]} ${if r["opt"] == null then "no" else "yes"} ${toString(r["tags"])} ${length(r["pts"])} ${toString(r["any"])} ${r["m"]["a"]}"

// 1. through AnyVal and back to the same type (by-name read of every slot class)
val roundTrip = (r: Row): String =>
  val d: AnyVal = r
  return "${show(r)} | ${toString(d)}"
print(roundTrip(mk(1)))
print(roundTrip(mk(6)))

// 2. a wider record projected into a narrower one, reordered
val w: Wide = { "x": 1, "y": 2, "z": "zz" }
val p: Pt = w
val pr: PtR = p
print("${p["x"]} ${p["y"]} ${pr["x"]} ${pr["y"]}")
val wd: AnyVal = w
print(toString(wd))

// 3. an anonymous literal projected into packed, via a function parameter
val usePt = (q: Pt): String => "dyn ${q["x"]} ${q["y"]}"
print(usePt({ "y": 6, "x": 5 }))

// 4. nested: record holding records, projected from a reordered source
type Outer = { "in": Pt, "n": Pt | Null }
type OuterR = { "n": Pt | Null, "in": PtR }
val o: Outer = { "in": { "x": 1, "y": 2 }, "n": { "x": 3, "y": 4 } }
val od: OuterR = o
print("outer ${od["in"]["x"]} ${od["n"]["y"]}")

// 5. arrays of rows, read back through index after writes (project + alias)
var rows: Row[] = []
range(0, 3).for(i => push(rows, mk(i)))
rows[1]["name"] = "renamed"
rows[2]["opt"] = { "x": 7, "y": 7 }
rows[0]["pts"][1]["x"] = 100
print(show(rows[1]))
print(toString(rows[2]["opt"]))
print(toString(rows[0]["pts"][1]["x"]))

// 6. a record with int-literal-union and sum-typed fields, projected and read (not array-stored: #326)
type Odd = { "d": Dice, "shape": Shape, "n": Int32 }
val od1: Odd = { "d": 3, "shape": { "kind": "s", "w": 4, "h": 5 }, "n": 1 }
val dd: AnyVal = od1
print(toString(dd))
val od2: Odd = { "n": 2, "shape": od1["shape"], "d": 1 }
print("${od2["d"]} ${od2["n"]} ${toString(od2["shape"])}")

// 7. BY-NAME projection: an AnyVal holding a record of ANOTHER layout (extra and reordered fields) narrowed
// back into Row / Odd; every field of the target is read through the descriptor by name.
type RowW = { "extra": Int32, "m": { String: Int32 }, "any": AnyVal, "pts": Pt[], "tags": String[],
              "opt": Pt | Null, "pt": Pt, "nick": String | Null, "name": String, "id": Int32 }
val rw: RowW = { "extra": 99, "m": { "a": 4 }, "any": "wild", "pts": [{ "x": 5, "y": 6 }], "tags": ["t"],
                 "opt": { "x": 1, "y": 1 }, "pt": { "x": 2, "y": 3 }, "nick": "nn", "name": "wide", "id": 42 }
val rwd: AnyVal = rw
val narrowRow = (d: AnyVal): String =>
  return match d
    is Row => show(d)
    else => "not a Row"
print(narrowRow(rwd))
type WideOdd = { "n": Int32, "extra": String, "shape": Shape, "d": Dice, "any": AnyVal, "tag": String | Null }
val probeOdd = (j: AnyVal): String =>
  return match j
    is Odd => "${j["n"]} ${j["d"]} ${toString(j["shape"])}"
    else => "not Odd"
val wo: WideOdd = { "n": 5, "extra": "e", "shape": { "kind": "s", "w": 1, "h": 2 }, "d": 3, "any": 1, "tag": null }
val wod: AnyVal = wo
print(probeOdd(wod))
var oddTotal: Int32 = 0
range(0, 2000).for(i => oddTotal = oddTotal + length(probeOdd(wod)))
print(toString(oddTotal))
"#);
    assert_eq!(
        output,
        vec![
            r#"1 r1 - 1,2 no ["a", "b1"] 2 s1 1 | {"id": 1, "name": "r1", "nick": null, "pt": {"x": 1, "y": 2}, "opt": null, "tags": ["a", "b1"], "pts": [{"x": 1, "y": 2}, {"x": 1, "y": 1}], "any": "s1", "m": {"a": 1}}"#,
            r#"6 r6 k6 6,7 yes ["a", "b6"] 2 6 6 | {"id": 6, "name": "r6", "nick": "k6", "pt": {"x": 6, "y": 7}, "opt": {"x": 9, "y": 8}, "tags": ["a", "b6"], "pts": [{"x": 1, "y": 2}, {"x": 6, "y": 6}], "any": 6, "m": {"a": 6}}"#,
            r#"1 2 1 2"#,
            r#"{"x": 1, "y": 2, "z": "zz"}"#,
            r#"dyn 5 6"#,
            // `in` is `{ x: 1, y: 2 }`; the reordered `PtR` child reads x = 1 (the old expectation, 2, encoded the
            // nested pointer being copied without re-projection: it read the wrong slot).
            r#"outer 1 4"#,
            r#"1 renamed - 1,2 no ["a", "b1"] 2 s1 1"#,
            r#"{"x": 7, "y": 7}"#,
            r#"100"#,
            r#"{"d": 3, "shape": {"kind": "s", "w": 4, "h": 5}, "n": 1}"#,
            r#"1 2 {"kind": "s", "w": 4, "h": 5}"#,
            r#"42 wide nn 2,3 yes ["t"] 1 wild 4"#,
            r#"5 3 {"kind": "s", "w": 1, "h": 2}"#,
            r#"66000"#,
        ]
    );
}

/// Review of #343 (1-3): a clone of a mutable-global union read that is read through
/// an alias (`val y = x`) after the global is reassigned; the same read carried through a loop; and a
/// clone of a clone. Flag off/on x ASan off/on: every run prints the same lines.
#[test]
fn test_clone_elision_sees_aliases_loops_and_chains() {
    let alias = r#"import { print } from "std/io"
var g: String | Int32 = "a${1}"
val reset = () => g = 5
val f = (): Int32 =>
  val x = g
  val y = x
  reset()
  print(y)
  return 0
f()
"#;
    let looped = r#"import { print } from "std/io"
import { for, range } from "std/iter"
var g: String | Int32 = "b${1}"
val reset = () => g = 5
val f = (): Int32 =>
  var acc: String | Int32 = 0
  range(0, 3).for(i =>
    acc = g
    reset()
    print(acc)
  )
  return 0
f()
"#;
    let chain = r#"import { print } from "std/io"
var g: (String | Int32)[] = ["c${1}", 2]
val reset = () => g = [7, 8]
val f = (): Int32 =>
  val a = g[0]
  val b = [a]
  val c = b[0]
  reset()
  print(c)
  print(b)
  return 0
f()
"#;
    for (src, want) in [(alias, vec!["a1"]), (looped, vec!["b1", "5", "5"]), (chain, vec!["c1", "[\"c1\"]"])] {
        for asan in [false, true] {
            if let Some(output) = run_asan_case(src, asan, false) {
                assert_eq!(output, want, " asan={asan}\n{src}");
            }
        }
    }
}

/// #344 (review of #345): the stale read must not survive (1) a local wrapper around an imported closure
/// runner, (2) a read of a sub-object loaded from the slot, or (3) a callee that mutates the shared map /
/// record in place with no slot store. Printed values, ASan off/on.
#[test]
fn test_issue_344_reads_do_not_survive_wrappers_derived_reads_or_in_place_mutation() {
    let lib = r#"export var cb: () => Int64 = () => 0
export val on = (f: () => Int64): Null =>
  cb = f
  null
export val fire = (): Int64 => cb()
"#;
    let wrapper = r#"import { print } from "std/io"
import { on, fire } from "./{LIB}"
var m: { String: Int64 } = {"a": 1}
on(() =>
  m = {"a": 5}
  return 0
)
val doFire = () => fire()
val f = () =>
  val a = m["a"]
  doFire()
  print(a)
  return print(m["a"])
f()
"#;
    let derived = r#"import { print } from "std/io"
var m: { String: { String: Int64 } } = {"inner": {"f": 1}}
val poke = () =>
  m["inner"]["f"] = 5
  return 0
val f = () =>
  val x = m["inner"]
  val a = x["f"]
  poke()
  print(a)
  print(x["f"])
  print(m["inner"]["f"])
f()
"#;
    let in_place = r#"import { print } from "std/io"
var m: { String: Int64 } = {"a": 1}
type P = { "x": Int64, "y": Int64 }
var p: P = { "x": 1, "y": 2 }
val poke = () =>
  m["a"] = 5
  p["x"] = 10
  return 0
val f = () =>
  val a = m["a"]
  val b = p["x"]
  poke()
  print(a)
  print(m["a"])
  print(b)
  print(p["x"])
f()
"#;
    let cases: [(&str, Option<&str>, Vec<&str>); 3] = [
        (wrapper, Some(lib), vec!["1", "5"]),
        (derived, None, vec!["1", "5", "5"]),
        (in_place, None, vec!["1", "5", "1", "10"]),
    ];
    for (src, l, want) in cases {
        for asan in [false, true] {
            if let Some(output) = run_asan_case_lib(src, l, asan, false) {
                assert_eq!(output, want, " asan={asan}\n{src}");
            }
        }
    }
}

#[test]
fn test_zero_arg_call_through_function_typed_value() {
    // The bare `Function` annotation accepts any arity; `f()` on a zero-param lambda must call it
    // directly, not take the default-fill descriptor path (null descriptor => crash).
    let out = run(r#"
import { print } from "std/io"
val run = (f: Function): AnyVal => f()
print("${run(() => 42)}")
val run2 = (f: Function): AnyVal => f(1, 2)
print("${run2((a: Int32, b: Int32) => a + b)}")
"#);
    assert_eq!(out, vec!["42".to_string(), "3".to_string()]);
}

#[test]
fn lin_version_without_argument_prints_the_version() {
    let out = Command::new(lin_bin()).arg("version").output().expect("failed to invoke lin");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let want = format!("lin {}", env!("CARGO_PKG_VERSION"));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), want);
    let flag = Command::new(lin_bin()).arg("--version").output().expect("failed to invoke lin");
    assert_eq!(String::from_utf8_lossy(&flag.stdout).trim(), want);
}

#[test]
fn lin_update_refuses_a_dev_build() {
    // target/debug/lin is a cargo build: both self-update entry points must refuse before any
    // network access, and must not touch the binary.
    for args in [&["update"][..], &["version", "latest"], &["version", "1.2.1"]] {
        let out = Command::new(lin_bin()).args(args).output().expect("failed to invoke lin");
        assert!(!out.status.success(), "{args:?} should fail on a dev build");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("development build") && err.contains("cargo build"), "{args:?}: {err}");
    }
}

/// #473: the rule lives in compat.rs: a source type that CONTAINS a function (record field, array element, nested,
/// via a spread, or through a typed binding) must not widen to `AnyVal`.
#[test]
fn test_a_value_containing_a_function_cannot_widen_to_anyval() {
    let head = "import { print } from \"std/io\"\nval g = (y: Int32): Int32 => y + 1\nval take = (a: AnyVal): AnyVal => a\nval base = { \"f\": g }\n";
    for (case, want) in [
        ("val o = take({ \"f\": g })", "Argument has type { \"f\": (Int32) => Int32 }, expected AnyVal"),
        ("val o = take([g])", "Argument has type ((Int32) => Int32)[], expected AnyVal"),
        ("val o: AnyVal = { ...base }", "Expected type AnyVal, got { \"f\": (Int32) => Int32 }"),
        ("val o: AnyVal = [[g]]", "Expected type AnyVal, got ((Int32) => Int32)[][]"),
        ("val r = { \"f\": g }\nval o: AnyVal = r", "Expected type AnyVal, got { \"f\": (Int32) => Int32 }"),
    ] {
        let err = run_expect_err(&format!("{head}{case}\nprint(\"unreachable\")\n"));
        assert!(err.contains(want), "case `{case}`: unexpected error: {err}");
    }
}

/// #519: a borrowed union read `v = m["a"]` stays valid across a call that stores over `m["a"]` (a module-level `var`
/// assigned by another function, a map handed to a mutator, a closure capturing the map). The read keeps its own box
/// instead of pointing into the slot the call frees.
#[test]
fn test_borrowed_read_survives_a_call_that_changes_its_container() {
    let global = r#"import { print } from "std/io"
import { toString } from "std/string"
var m: { String: String | Int32 } = { "a": "hello${toString(1)}" }
val mutate = (): Null => m["a"] = "bye${toString(2)}"
val run = (): Null =>
  val v = m["a"]
  mutate()
  print(toString(v))
run()
"#;
    let passed = r#"import { print } from "std/io"
import { toString } from "std/string"
val mutate = (mm: { String: String | Int32 }): Null => mm["a"] = "bye${toString(2)}"
val run = (): Null =>
  val m: { String: String | Int32 } = { "a": "hello${toString(1)}" }
  val v = m["a"]
  mutate(m)
  print(toString(v))
run()
"#;
    let captured = r#"import { print } from "std/io"
import { toString } from "std/string"
val run = (): Null =>
  val m: { String: String | Int32 } = { "a": "hello${toString(1)}" }
  val f = (): Null => m["a"] = "bye${toString(2)}"
  val v = m["a"]
  f()
  print(toString(v))
run()
"#;
    for src in [global, passed, captured] {
        assert_eq!(run(src), vec!["hello1"]);
    }
}

/// #527: deep re-projection must not recurse on the stack for any recursive field: a reordered tree
/// with a 300k-node right spine (the non-first recursive field) and a mutually recursive A/B list
/// with 1M links both overflowed it.
#[test]
fn test_deep_reprojection_uses_worklist_not_recursion() {
    let src = r#"import { print } from "std/io"
type T = { "l": T | Null, "r": T | Null, "k": Int32 }
type TR = { "k": Int32, "r": TR | Null, "l": TR | Null }
type A = { "b": B | Null, "a": Int32 }
type B = { "a2": A | Null, "s": String }
type AR = { "a": Int32, "b": BR | Null }
type BR = { "s": String, "a2": AR | Null }
val spine = (n: Int32, acc: TR | Null): TR | Null => if n == 0 then acc else spine(n - 1, { "k": n, "r": acc, "l": null })
val convT = (t: TR | Null): T | Null => t
val spineSum = (t: T | Null, c: Int32): Int32 => if t == null then c else spineSum(t["r"], c + t["k"] % 7)
val chain = (n: Int32, acc: AR | Null): AR | Null =>
  return if n == 0 then acc else chain(n - 1, { "a": n, "b": { "s": "s", "a2": acc } })
val convA = (x: AR | Null): A | Null => x
val links = (x: A | Null, c: Int32): Int32 =>
  return if x == null then c else
    val b = x["b"]
    if b == null then c + 1 else links(b["a2"], c + 2)
print(spineSum(convT(spine(300000, null)), 0))
print(links(convA(chain(500000, null)), 0))
"#;
    let expected = vec!["899998", "1000000"];
    assert_eq!(run(src), expected);
    assert_eq!(run_env(src, &[("LIN_VERIFY_RC", "exact")]), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

/// #501 review: the deep re-projection follows a list's recursive tail field in a loop, so a
/// million-node reordered list converts without exhausting the stack (it overflowed at ~1M before).
#[test]
fn test_million_node_reordered_list_reprojects_without_stack_overflow() {
    let src = r#"import { print } from "std/io"
type Node = { "next": Node | Null, "name": String, "v": Int32 }
type NodeR = { "name": String, "next": NodeR | Null, "v": Int32 }
val mk = (i: Int32, rest: NodeR | Null): NodeR => { "name": "n", "next": rest, "v": i }
val big = (n: Int32, acc: NodeR | Null): NodeR | Null => if n == 0 then acc else big(n - 1, mk(n, acc))
val count = (n: Node | Null, c: Int32, last: Int32): String =>
  return if n == null then "${c} ${last}" else count(n["next"], c + 1, n["v"])
val conv = (r: NodeR | Null): Node | Null => r
val main = (): Null =>
  print(count(conv(big(1000000, null)), 0, 0))
  null
main()
"#;
    assert_eq!(run(src), vec!["1000000 1000000"]);
}

#[test]
fn test_formerly_untaken_shapes_are_managed_by_the_pass_alone() {
    assert_eq!(run(&untaken_shapes_prog(5)), vec!["195", r#"["global-2", "global-2", "global-2x"]"#]);
    if let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&untaken_shapes_prog(300), "untaken708_a"),
        live_allocs_with_leak_runtime(&untaken_shapes_prog(600), "untaken708_b"),
    ) {
        assert_eq!(a, b, "live allocations grew with the iteration count ({a} -> {b})");
    }
    if let Some(out) = run_asan_case_full(&untaken_shapes_prog(20), None, true, true, true) {
        assert_eq!(out, run(&untaken_shapes_prog(20)));
    }
}

/// The typed equality paths allocate nothing per comparison: total allocations of a program that
/// compares heap-field records, sums, record arrays and `String | Null` against a literal do not
/// grow with the comparison count.
#[test]
fn test_typed_equality_does_not_allocate_per_comparison() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ for, range }} from "std/iter"
type P = {{ "name": String, "x": Int64 }}
type Shape = {{ "kind": "circle", "r": Int64 }} | {{ "kind": "square", "side": Int64, "tag": String }}
val p: P = {{ "name": "a", "x": 1 }}
val q: P = {{ "name": "a", "x": 1 }}
val ps: P[] = [p, q]
val qs: P[] = [q, p]
val c: Shape = {{ "kind": "square", "side": 2, "tag": "t" }}
val d: Shape = {{ "kind": "square", "side": 2, "tag": "t" }}
val s: String | Null = "lit"
var hits: Int64 = 0
range(0, {n}).for(i =>
  hits = hits + (if p == q then 1 else 0)
  hits = hits + (if c == d then 1 else 0)
  hits = hits + (if ps == qs then 1 else 0)
  hits = hits + (if s == "lit" then 1 else 0)
)
print(toString(hits))
"#);
    let total = |src: &str, tag: &str| -> Option<u64> {
        let ws = workspace_root();
        let Some(rt) = leak_runtime::fresh_default_runtime() else {
            eprintln!("skipped: leak-count runtime not built");
            return None;
        };
        let src_path = scratch(&format!("lin_leak_{tag}.lin"));
        let bin = scratch(&format!("lin_leak_{tag}"));
        fs::write(&src_path, src).unwrap();
        let compile = lin_cmd()
            .args(["build", src_path.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .env("LIN_RUNTIME_LIB", &rt)
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin");
        let _ = fs::remove_file(&src_path);
        assert!(compile.status.success(), "compile failed: {}", String::from_utf8_lossy(&compile.stderr));
        let out = Command::new(&bin).output().unwrap();
        let _ = fs::remove_file(&bin);
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        let n = err
            .lines()
            .find_map(|l| l.split("total_allocs=").nth(1))
            .and_then(|r| r.split_whitespace().next())
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("no total_allocs in: {err}"));
        Some(n)
    };
    let (Some(a), Some(b)) = (total(&prog(10), "teq_a"), total(&prog(1000), "teq_b")) else { return };
    assert_eq!(a, b, "allocations grew with the comparison count ({a} -> {b})");
}

/// Operands of the same shape but a different declaration order (so a different packed layout)
/// compare by value: the typed paths are taken only for an identical layout.
#[test]
fn test_typed_equality_reordered_layouts_compare_by_value() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
type A = { "k": "x", "a": Int64, "s": String } | { "k": "y" }
type B = { "k": "x", "s": String, "a": Int64 } | { "k": "y" }
val a: A = { "k": "x", "a": 7, "s": "hello" }
val b: B = { "k": "x", "s": "hello", "a": 7 }
val c: B = { "k": "x", "s": "hello", "a": 8 }
print(toString(a == b))
print(toString(a != b))
print(toString(a == c))
print(toString(b == a))
type P = { "name": String, "x": Int64 }
type W = { "x": Int64, "name": String }
val ps: P[] = [{ "name": "a", "x": 1 }, { "name": "b", "x": 2 }]
val ws: W[] = [{ "x": 1, "name": "a" }, { "x": 2, "name": "b" }]
val ws2: W[] = [{ "x": 1, "name": "a" }, { "x": 3, "name": "b" }]
print(toString(ps == ws))
print(toString(ws == ps))
print(toString(ps == ws2))
"#;
    assert_eq!(run(src), vec!["true", "false", "false", "true", "true", "true", "false"]);
}

#[test]
fn test_alias_param_and_return_through_mutual_recursion() {
    for (name, src, expected) in alias_mutual_recursion_cases() {
        assert_eq!(run(&src), vec![expected], "{name}");
        assert_eq!(run_rc_exact(&src), vec![expected], "{name} (exact)");
    }
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_misc_1() {
    run_cases(&[
        // ─────────────────────────────────────────────────────────────────────────────
        // Core language tests
        // ─────────────────────────────────────────────────────────────────────────────
        ("test_arithmetic", r####"import { print } from "std/io"
import { toString } from "std/string"

val x = 1 + 2 * 3
print(toString(x))
val y = 10 / 3
print(toString(y))
val m = 10 % 3
print(toString(m))
"####, &["7", "3", "1"]),
        ("test_unary_negation_numeric_types", r####"import { print } from "std/io"
import { toString } from "std/string"

val a: Int32 = 5
val b: Int64 = 7
val c: Float64 = 2.5
val d: Int8 = 3
val e: Float32 = 1.5
print(toString(-a))
print(toString(-b))
print(toString(-c))
print(toString(-d))
print(toString(-e))
print(toString(-(a + 1)))
print(toString(-(-a)))
print(toString(2 * -a))
print(toString(a - -a))
"####, &["-5", "-7", "-2.5", "-3", "-1.5", "-6", "5", "-10", "10"]),
        ("test_dot_application", r####"import { print } from "std/io"

val greet = (name: String): String => "Hello ${name}"
print("world".greet())
"####, &["Hello world"]),
        ("test_recursion", r####"import { print } from "std/io"
import { toString } from "std/string"

val factorial = (n: Int32): Int32 =>
  return if n == 0 then 1 else n * factorial(n - 1)

print(toString(factorial(5)))
print(toString(factorial(0)))
"####, &["120", "1"]),
        ("test_boolean_negation", r####"import { print } from "std/io"
import { toString } from "std/string"

val ready = true
val notReady = !ready
print(toString(notReady))
val also = false == false
print(toString(also))
"####, &["false", "true"]),
        ("test_numeric_comparison", r####"import { print } from "std/io"
import { toString } from "std/string"

print(toString(1 < 2))
print(toString(2 < 1))
print(toString(5 >= 5))
print(toString(5 > 5))
print(toString(3.14 > 3.0))
print(toString(1 <= 1))
"####, &["true", "false", "true", "false", "true", "true"]),
        ("test_integer_modulo", r####"import { print } from "std/io"
import { toString } from "std/string"

print(toString(7 % 3))
print(toString(-7 % 3))
print(toString(7 % -3))
"####, &["1", "-1", "1"]),
        // Use Int64 to avoid Int32 overflow at 100000 iterations.
        ("test_tail_call_optimization", r####"import { print } from "std/io"
import { toString } from "std/string"

val sum = (n: Int64, acc: Int64): Int64 =>
  return if n == 0 then acc else sum(n - 1, acc + n)

print(toString(sum(100000, 0)))
"####, &["5000050000"]),
        ("test_continuation_lines_and", r####"import { print } from "std/io"
import { toString } from "std/string"

val person = { "age": 25, "name": "Bob", "active": true }
val result = person["age"] >= 18
  && person["name"] == "Bob"
  && person["active"]
print(toString(result))
"####, &["true"]),
        ("test_devirt_keeps_tail_recursion_loops", r####"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
val inc = (v: Int64): Int64 => v + 1
val dbl = (v: Int64): Int64 => v * 2
val applyN = (f: (Int64) => Int64, n: Int64): Int64 =>
  val loop = (i: Int64, acc: Int64): Int64 =>
    return if i >= n then acc else loop(i + 1, f(acc) % 1000003)
  return loop(0, 1)
val go = (f: (Int64) => Int64, g: (Int64) => Int64, n: Int64, acc: Int64): Int64 =>
  return if n <= 0 then acc else go(g, f, n - 1, f(acc) % 1000003)
val skip = (f: (Int64) => Int64, n: Int64, acc: Int64): Int64 =>
  return if n <= 0 then acc else skip(dbl, n - 1, f(acc) % 1000003)
print(toString(applyN(inc, 10000000)))
print(toString(go(inc, dbl, 5000000, 1)))
print(toString(skip(inc, 5000000, 1)))
range(0, 1).for(i => print(toString(i)))
"####, &["999974", "31248", "395509", "0"]),
        ("test_forward_reference_between_functions", r####"import { print } from "std/io"

val isEvenDesc = (n: Int32): String =>
  return if n == 0 then "even"
  else isOddDesc(n - 1)

val isOddDesc = (n: Int32): String =>
  return if n == 0 then "odd"
  else isEvenDesc(n - 1)

print(isEvenDesc(4))
print(isOddDesc(4))
print(isEvenDesc(3))
"####, &["even", "odd", "odd"]),
        ("test_mutual_recursion_via_forward_decl", r####"import { print } from "std/io"
import { toString } from "std/string"

val isEven = (n: Int32): Boolean =>
  return if n == 0 then true
  else isOdd(n - 1)

val isOdd = (n: Int32): Boolean =>
  return if n == 0 then false
  else isEven(n - 1)

print(toString(isEven(4)))
print(toString(isOdd(3)))
"####, &["true", "true"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_misc_2() {
    run_cases(&[
        ("test_equality", r####"import { print } from "std/io"
import { toString } from "std/string"

print(toString(1 == 1))
print(toString("a" == "a"))
print(toString(null == null))
print(toString({ "a": 1, "b": 2 } == { "b": 2, "a": 1 }))
print(toString([1, 2] == [1, 2]))
print(toString([1, 2] == [2, 1]))
"####, &["true", "true", "true", "true", "true", "false"]),
        ("test_chaining", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, reduce } from "std/iter"

val result = [1, 2, 3, 4, 5]
  .map(x => x * x)
  .filter(x => x > 5)
  .reduce(0, (sum, x) => sum + x)
print(toString(result))
"####, &["50"]),
        // Regression: a parenthesised (grouped) function type in RETURN position —
        // `((AnyVal) => AnyVal)` — used to be a parse error ("expected Arrow, got ...") because the
        // type parser greedily consumed the function-BODY `=>`. It must parse, type-check, and run
        // identically to a named-alias / unparenthesised return type.
        ("test_parenthesized_function_return_type", r####"import { print } from "std/io"

val mk = (h: AnyVal): ((AnyVal) => AnyVal) => (x: AnyVal): AnyVal => x

val f = mk({})
print(f(42))
"####, &["42"]),
        ("test_not_equal", r####"import { print } from "std/io"
import { toString } from "std/string"

print(toString(1 != 2))
print(toString(1 != 1))
print(toString("a" != "b"))
print(toString("a" != "a"))
"####, &["true", "false", "true", "false"]),
        ("test_nested_function_calls", r####"import { print } from "std/io"
import { toString } from "std/string"

val double = (x: Int32): Int32 => x * 2
val addOne = (x: Int32): Int32 => x + 1
print(toString(addOne(double(5))))
"####, &["11"]),
        ("test_length_function", r####"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

print(toString(length("hello")))
print(toString(length([1, 2, 3])))
print(toString(length({ "a": 1, "b": 2 })))
"####, &["5", "3", "2"]),
        // A trailing comma requests partial application even when defaults exist,
        // rather than filling the default.
        ("test_default_args_trailing_comma_still_curries", r####"import { print } from "std/io"
import { toString } from "std/string"

val scale = (x: Int32, factor: Int32 = 2) => x * factor
val triple = scale(3,)
print(toString(triple(4)))
"####, &["12"]),
        ("test_keys_values_entries", r####"import { print } from "std/io"
import { toString } from "std/string"
import { keys, values } from "std/object"
import { for } from "std/iter"

val obj = { "a": 1, "b": 2 }
val ks = keys(obj)
ks.for(k => print(k))
val vs = values(obj)
vs.for(v => print(toString(v)))
"####, &["a", "b", "1", "2"]),
        // Regression: `x * 1000003i64` where `x: Int32` used to compute the
        // product in Int32 (overflowing to -194043216) and only THEN widen the result to Int64.
        // The `i64` literal operand was being re-typed DOWN to Int32 to match `x` before the op.
        // A mixed Int32 * Int64 op must now widen the Int32 operand to Int64 so the arithmetic
        // happens at Int64. Cover both operand orders, +, and -. Pure-Int32 arithmetic must STILL
        // wrap (semantics unchanged): 90000 * 50000 = 4_500_000_000 wraps to 205032704 in Int32.
        ("test_mixed_int32_int64_arithmetic_widens_int32_operand", r####"import { print } from "std/io"
import { toString } from "std/string"
val run = (): Null =>
  val x = 90000
  val mulR: Int64 = x * 1000003i64
  val mulL: Int64 = 1000003i64 * x
  val add: Int64 = x + 3000000000i64
  val sub: Int64 = 5000000000i64 - x
  val pureI32 = 90000 * 50000
  print("${toString(mulR)} ${toString(mulL)} ${toString(add)} ${toString(sub)} ${toString(pureI32)}")
run()
"####, &["90000270000 90000270000 3000090000 4999910000 205032704"]),
        // The spec §19 divide()/Result example runs and discriminates both branches at runtime.
        ("test_spec18_divide_discriminates", r####"import { print } from "std/io"
import { toString } from "std/string"
type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }
val divide = (a: Float64, b: Float64): Result<Float64, String> =>
  return if b == 0.0 then { "type": "failure", "error": "Cannot divide by zero" }
  else { "type": "success", "value": a / b }
val message = (r: Result<Float64, String>): String =>
  return match r
    has { "type": "success", value } => "Result: ${toString(value)}"
    has { "type": "failure", error } => "Error: ${error}"
    else => "?"
print(message(divide(10.0, 2.0)))
print(message(divide(1.0, 0.0)))
"####, &["Result: 5.0", "Error: Cannot divide by zero"]),
        // Regression: a top-level function with no return annotation whose body is a side-effecting
        // `.for()`/`.entries()` call (returns Null / void in LLVM) was forward-declared with a fresh
        // TypeVar as its return type. A call to it from a sibling function that appears TEXTUALLY
        // EARLIER in the file recorded that TypeVar as the IR Call's ret_ty. The checker never solved
        // TypeVar -> Null in solved_type_vars, so the zonking pass left it unresolved. Codegen then
        // saw a Direct call whose LLVM function returns void but ret_ty != Null/Never and panicked
        // on unwrap_basic(). Fixed by solving the TypeVar when bind_pattern updates the forward-
        // declared slot with the body's concrete return type.
        //
        // The minimal trigger is: caller (scan) before callee (doSideEffect) in source order, no
        // return annotation on the callee, callee body = side-effecting `.for()` call.
        ("test_forward_declared_void_fn_call_result_type", r####"import { print } from "std/io"
import { for } from "std/iter"

val scan = (items: Int32[]) =>
  doSideEffect(items)
  print("scan done")

val doSideEffect = (items: Int32[]) =>
  items.for(x =>
    print("item")
  )

scan([1, 2])
"####, &["item", "item", "scan done"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_misc_3() {
    run_cases(&[
        ("test_block_expression", r####"import { print } from "std/io"
import { toString } from "std/string"

val result = (a: Int32): Int32 =>
  val doubled = a * 2
  val added = doubled + 1
  return added

print(toString(result(5)))
"####, &["11"]),
        ("test_null_propagation_deep", r####"import { print } from "std/io"
import { toString } from "std/string"

val x = null
print(toString(x["a"]["b"]["c"]["d"]))
val obj = { "a": { "b": null } }
print(toString(obj["a"]["b"]["c"]))
print(toString(obj["missing"]["deep"]["chain"]))
"####, &["null", "null", "null"]),
        // PR #205 review: narrow int arrays decoded from float JSON, underscore/leading-zero/negative
        // wide literals, a > i64::MAX int literal into a float union, same-width union-member ties.
        ("test_numeric_repr_review_fixes_205", r####"import { print } from "std/io"
import { fromJson } from "std/json"

type U8 = UInt8[]
type I16 = Int16[]
type U32 = UInt32[]
type I64A = Int64[]
val u = U8.fromJson([1.0, 2.0])
match u
  is Error => print("ERR")
  is U8 => print(u[1] + 1u8)
val i = I16.fromJson([3.0, -4.0])
match i
  is Error => print("ERR")
  is I16 => print(i[1])
val w = U32.fromJson([5.0, 6.0])
match w
  is Error => print("ERR")
  is U32 => print(w[0])
val l = I64A.fromJson([7, 8])
match l
  is Error => print("ERR")
  is I64A => print(l[1])

val big = 10_000_000_000_000_000_000
print(big)
val z: Int64 = 0000005000000000
print(z)
val nz: Int64 = -0000005000000000
print(nz)
val f: Float64 | Null = 10000000000000000000
print(f)
val s: Int64 | UInt64 | String = 3
print(s is Int64)
val s2: UInt64 | Int64 | String = 3
print(s2 is Int64)
"####, &["3", "-4", "5", "8", "10000000000000000000", "5000000000", "-5000000000", "10000000000000000000", "true", "true"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_misc_4() {
    run_cases(&[
        ("test_comments", r####"import { print } from "std/io"
import { toString } from "std/string"

// This is a comment
val x = 1 // inline comment
// Another comment
val y = 2
print(toString(x + y))
"####, &["3"]),
        // std/bytes: a UInt32 survives a big-endian write then read.
        ("test_u32_be_round_trip", r####"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { u32ToBe, u32FromBe } from "std/bytes"

val v: UInt32 = 0xDEADBEEF
val b: UInt8[] = u32ToBe(v)
print(toString(length(b)))          // 4
print(toString(b[0]))               // 222 (0xDE)
print(toString(u32FromBe(b, 0) == v))   // true
"####, &["4", "222", "true"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_misc_5() {
    run_cases(&[
        ("test_mixed_numeric_operations", r####"import { print } from "std/io"
import { toString } from "std/string"

val x = 5 + 3.0
print(toString(x))
val y = 10.0 - 3
print(toString(y))
val z = 2 * 3.5
print(toString(z))
"####, &["8.0", "7.0", "7.0"]),
        // Widening a signed integer to a wider type must SIGN-extend: `0 - 1` is an Int32 -1
        // (0xFFFFFFFF); storing it into an Int64 slot must give -1, not 4294967295. Regression
        // for a Coerce path that zero-extended unconditionally. Unsigned widening must still
        // zero-extend (a UInt8 200 → UInt32 stays 200), so both directions are checked.
        ("test_signed_widening_sign_extends", r####"import { print } from "std/io"
import { toString } from "std/string"

val a: Int64 = 0 - 1
val b: Int64 = 5 - 10
val c: Int32 = 0 - 1
val big: Int64 = 3000000000

val u8v: UInt8 = 200
val uwide: UInt32 = u8v
val u16v: UInt16 = 65000
val uwide2: UInt64 = u16v

print(toString(a))       // -1
print(toString(b))       // -5
print(toString(c))       // -1
print(toString(big))     // 3000000000 (positive widening unaffected)
print(toString(uwide))   // 200 (unsigned still zero-extends)
print(toString(uwide2))  // 65000
"####, &["-1", "-5", "-1", "3000000000", "200", "65000"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_misc_6() {
    run_cases(&[
        ("test_multiline_chain", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, reduce } from "std/iter"

val nums = [1, 2, 3, 4, 5, 6]
val result = nums
  .filter(x => x % 2 == 0)
  .map(x => x * 10)
  .reduce(0, (sum, x) => sum + x)
print(toString(result))
"####, &["120"]),
        ("test_higher_order_functions", r####"import { print } from "std/io"
import { toString } from "std/string"

val apply = (f: (Int32) => Int32, x: Int32): Int32 => f(x)
val double = (n: Int32): Int32 => n * 2
print(toString(apply(double, 5)))

val adder = (n: Int32) => (x: Int32) => x + n
val add5 = adder(5)
print(toString(add5(10)))
"####, &["10", "15"]),
        ("test_one_body_two_declared_signatures_get_distinct_typed_entries", r####"import { print } from "std/io"
import { toString } from "std/string"
val inc = (x: Int32): Int32 => x + 1
val a: ((Int32) => Int32)[] = [inc]
val b: ((Int32) => Int64)[] = [inc]
print(toString(a[0](41)))
print(toString(b[0](41)))
"####, &["42", "42"]),
        // The observers still take a function-containing value (an array of records with a closure field).
        ("test_std_observers_still_accept_a_function_containing_value", r####"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
type B = { "id": Int32, "f": (Int32) => Int32 }
val bs: B[] = [{ "id": 1, "f": (x: Int32) => x + 1 }]
print(length(bs))
print(toString(bs[0]["id"]))
"####, &["1", "1"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_misc_7() {
    run_cases(&[
        ("test_multi_statement_paren_function", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
import { for } from "std/iter"

val result = [10, 20, 30].map((x) =>
  val y = x + 1
  return y * 2
)
result.for(r => print(toString(r)))
"####, &["22", "42", "62"]),
        // Negative: a Function PARAMETER (unknown lambda set) must stay on the indirect boxed path.
        // `applyFn(f)` receives `f` as a parameter — its lambda set is Top (unknown) — so the combinator
        // must dispatch through the closure struct, not inline.
        ("test_cl4_lss_unknown_function_param_stays_indirect", r####"import { print } from "std/io"
import { map } from "std/iter"

val applyFn = (nums: Int32[], f: (Int32) => Int32): Int32[] =>
  return nums.map(f)

print(applyFn([10, 20, 30], (x: Int32) => x * 2))
"####, &["[20, 40, 60]"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_misc_8() {
    run_cases(&[
        // groupBy now returns a typed index-signature map `{ String: T[] }` (ADR-026): ONE hash lookup
        // per item + push. Grouping by even/odd
        // splits correctly. The map itself stringifies as `{}` (TAG_MAP now has structural toString);
        // the per-key array values print normally.
        ("test_group_by_even_odd_and_empty", r####"import { print } from "std/io"
import { toString } from "std/string"
import { groupBy } from "std/array"

val g = groupBy([1, 2, 3, 4, 5], x => if x % 2 == 0 then "even" else "odd")
print(toString(g["even"]))   // [2, 4]
print(toString(g["odd"]))    // [1, 3, 5]

val empty: Int32[] = []
val ge = groupBy(empty, x => "k")
print(toString(ge))          // [object] (empty map)

// Single bucket: every item lands under one key.
val one = groupBy([7, 9, 11], x => "all")
print(toString(one["all"]))  // [7, 9, 11]
"####, &["[2, 4]", "[1, 3, 5]", "{}", "[7, 9, 11]"]),
        // The supported spelling of #468: bind the function at its own type and pass it to the function-typed parameter.
        ("test_a_typed_function_value_passed_to_a_function_parameter_runs", r####"import { print } from "std/io"
import { toString } from "std/string"

val apply = (f: (AnyVal) => AnyVal, x: AnyVal): AnyVal => f(x)

val f = (x: AnyVal): AnyVal => x
print(toString(apply(f, 5)))
"####, &["5"]),
    ]);
}

/// Emission order of functions and globals (#722) must not depend on per-process HashMap seeds:
/// repeated builds of the same program have to produce byte-identical LLVM IR. The program pulls
/// in several stdlib modules with default-argument functions (default-descriptor globals), a
/// generic instantiated at several types, and closures over imported functions.
#[test]
fn test_emitted_llvm_ir_is_deterministic_across_builds() {
    let src = r#"import { print } from "std/io"
import { toString, padStart, stripMargin, repeat } from "std/string"
import { range, map, filter, reduce, count } from "std/iter"
import { push, length, sort } from "std/array"

val twice = <T>(x: T, f: (T) => T): T => f(f(x))
val id = <T>(x: T): T => x

val fs = [padStart, stripMargin, repeat]
val total = range(0, 10).map(i => twice(i, x => x + 1)).reduce(0, (a, b) => a + b)
val words = ["b", "a", "c"].sort((a, b) => if a < b then -1 else 1)
print("${total}${id(1.5)}${id("s")}${length(words)}${length(fs)}")
"#;
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_test_det_ir_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let src_path = dir.join("det.lin");
    fs::write(&src_path, src).unwrap();
    let build = || {
        let out = lin_cmd()
            .args(["build", src_path.to_str().unwrap(), "-o", dir.join("det").to_str().unwrap()])
            .env("LIN_EMIT_IR", "1")
            .env_remove("LIN_SANITIZE")
            .env_remove("LIN_UNWIND_PADS")
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary");
        assert!(out.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&out.stderr));
        fs::read_to_string(dir.join("det.ll")).expect("LLVM IR .ll not emitted")
    };
    let first = build();
    for round in 1..6 {
        assert!(
            build() == first,
            "LLVM IR differs between builds of the same program (round {round}); some emission order depends on HashMap iteration"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

fn build_test_shared_lib(dir: &Path, name: &str, c_src: &str) -> bool {
    let is_macos = cfg!(target_os = "macos");
    let ext = if is_macos { "dylib" } else { "so" };
    fs::create_dir_all(dir).unwrap();
    let src = dir.join(format!("{name}.c"));
    fs::write(&src, c_src).unwrap();
    let lib = dir.join(format!("lib{name}.{ext}"));
    let mut cmd = Command::new("cc");
    if is_macos {
        cmd.args(["-dynamiclib", "-install_name", &format!("@rpath/lib{name}.dylib")]);
    } else {
        cmd.args(["-shared", "-fPIC"]);
    }
    cmd.arg("-o").arg(&lib).arg(&src);
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

#[test]
fn test_foreign_lib_declared_only_in_imported_module_links_relative_to_it() {
    // The entry module declares no `import foreign`: the wrapper module in a subdirectory owns it,
    // and its path is relative to the wrapper file, not to the working directory.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let tmp = std::env::temp_dir().join(format!("lin_ffi_paths_{}", id));
    let _ = fs::remove_dir_all(&tmp);
    let proj = tmp.join("proj");
    let ext = if cfg!(target_os = "macos") { "dylib" } else { "so" };
    if !build_test_shared_lib(
        &proj.join("wrap/libs"),
        "fpwrap",
        "#include <stdint.h>\nint32_t fp_add(int32_t a, int32_t b){ return a + b; }\n",
    ) {
        eprintln!("SKIP: cc unavailable");
        let _ = fs::remove_dir_all(&tmp);
        return;
    }
    fs::write(
        proj.join("wrap/adder.lin"),
        format!(
            "import foreign \"libs/libfpwrap.{ext}\"\n  val fp_add: (Int32, Int32) => Int32\n\nexport val add = (a: Int32, b: Int32): Int32 =>\n  return fp_add(a, b)\n"
        ),
    )
    .unwrap();
    fs::write(
        proj.join("main.lin"),
        "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\nimport { add } from \"./wrap/adder\"\n\nprint(\"sum: ${toString(add(40, 2))}\")\n",
    )
    .unwrap();
    let bin = tmp.join("prog");
    let other = tmp.join("elsewhere");
    fs::create_dir_all(&other).unwrap();
    let build = lin_cmd()
        .args(["build", proj.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(&other)
        .output()
        .expect("failed to run lin build");
    assert!(build.status.success(), "build failed: {}", String::from_utf8_lossy(&build.stderr));
    let run_out = Command::new(&bin)
        .current_dir(&other)
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("DYLD_LIBRARY_PATH")
        .output()
        .expect("failed to run program");
    let stdout = String::from_utf8_lossy(&run_out.stdout).into_owned();
    assert!(run_out.status.success() && stdout.contains("sum: 42"), "got: {stdout} {}", String::from_utf8_lossy(&run_out.stderr));
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn test_source_dir_is_the_calling_files_directory_regardless_of_cwd() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let tmp = std::env::temp_dir().join(format!("lin_source_dir_{}", id));
    let _ = fs::remove_dir_all(&tmp);
    let make = |root: &Path| {
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(
            root.join("sub/where.lin"),
            "import { sourceDir } from \"std/process\"\n\nexport val here = (): String =>\n  return sourceDir()\n",
        )
        .unwrap();
        fs::write(
            root.join("main.lin"),
            "import { print } from \"std/io\"\nimport { sourceDir, executableDir } from \"std/process\"\nimport { here } from \"./sub/where\"\n\nprint(\"main=${sourceDir()}\")\nprint(\"sub=${here()}\")\nprint(\"exe=${executableDir()}\")\n",
        )
        .unwrap();
    };
    let elsewhere = tmp.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    // The second copy has byte-identical sources: a stale cache entry keyed on source alone would
    // hand it the first copy's directory.
    for name in ["a", "b"] {
        let root = tmp.join(name);
        make(&root);
        let bin = tmp.join(format!("prog_{name}"));
        let build = lin_cmd()
            .args(["build", root.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .current_dir(&elsewhere)
            .output()
            .expect("failed to run lin build");
        assert!(build.status.success(), "build failed: {}", String::from_utf8_lossy(&build.stderr));
        let out = Command::new(&bin).current_dir(&elsewhere).output().expect("failed to run program");
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let canon = root.canonicalize().unwrap();
        assert!(stdout.contains(&format!("main={}\n", canon.display())), "got: {stdout}");
        assert!(stdout.contains(&format!("sub={}\n", canon.join("sub").display())), "got: {stdout}");
        assert!(stdout.contains(&format!("exe={}\n", tmp.canonicalize().unwrap().display())), "got: {stdout}");
    }
    let _ = fs::remove_dir_all(&tmp);
}

/// Builds `source` and returns the built binary's stdout, failing if the compile exceeds `secs`.
fn build_and_run_within(source: &str, tag: &str, secs: u64) -> (String, std::time::Duration) {
    let ws = workspace_root();
    let src = scratch(&format!("lin_ct_{tag}.lin"));
    let bin = scratch(&format!("lin_ct_{tag}"));
    fs::write(&src, source).unwrap();
    let start = std::time::Instant::now();
    let mut child = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(&ws)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to invoke lin");
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if start.elapsed().as_secs() > secs {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_file(&src);
            panic!("compile did not finish within {secs}s");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let elapsed = start.elapsed();
    let _ = fs::remove_file(&src);
    let compile = child.wait_with_output().unwrap();
    assert!(status.success(), "compile failed: {}", String::from_utf8_lossy(&compile.stderr));
    let out = Command::new(&bin).output().expect("failed to run binary");
    let _ = fs::remove_file(&bin);
    (String::from_utf8_lossy(&out.stdout).trim().to_string(), elapsed)
}

// Compile time grows roughly linearly with the number of sequential `if`s in one function (the
// post-dominator and liveness analyses used to be quadratic: 600 ifs took minutes).
#[test]
fn test_compile_time_is_near_linear_in_sequential_ifs() {
    let n = 600;
    let mut src = String::from("import { print } from \"std/io\"\nval f = (x: Int32): Int32 =>\n  var a = 0\n");
    for i in 1..=n {
        src.push_str(&format!("  if x > {i} then a = a + {i}\n"));
    }
    src.push_str("  return a\nprint(\"${f(10)}\")\n");
    let (out, elapsed) = build_and_run_within(&src, "seqifs", 120);
    assert_eq!(out, "45");
    eprintln!("{n} sequential ifs compiled in {elapsed:?}");
}

// The compiler recurses over the syntax tree: deeply nested `if`/`else` must not overflow its stack.
#[test]
fn test_deeply_nested_if_else_compiles() {
    let depth = 1000;
    let mut src = String::from("import { print } from \"std/io\"\nval f = (x: Int32): Int32 =>\n");
    for i in 0..depth {
        let ind = "  ".repeat(i + 1);
        src.push_str(&format!("{ind}if x == {i} then {i}\n{ind}else\n"));
    }
    src.push_str(&format!("{}-1\nprint(\"${{f({})}}\")\n", "  ".repeat(depth + 1), depth - 1));
    let (out, _) = build_and_run_within(&src, "nested", 120);
    assert_eq!(out, (depth - 1).to_string());
}

#[test]
fn test_branch_tail_assignment_to_scalar_var_is_kept() {
    let out = run(r##"import { print } from "std/io"
val f = (c: Int32): Int32 =>
  var t = 0
  if c == 3 then
    print("x")
    t = t + 1
  return t
print("${f(3)}")"##);
    assert_eq!(out, vec!["x", "1"]);
}

#[test]
fn test_branch_tail_assignment_across_join_constructs() {
    let out = run(r##"import { print } from "std/io"
import { for, while } from "std/iter"

val a1 = (c: Int32): Int32 =>
  var t = 0
  if c == 3 then
    print("x")
    t = t + 1
  return t
val a2 = (c: Int32): Int32 =>
  var t = 5
  if c == 3 then
    val k = 4
    t = t + k
  return t
val a3 = (c: Int32): Int32 =>
  var t = 5
  if c != 3 then
    print("y")
  else
    print("z")
    t = 9
  return t
val a4 = (c: Int32): Int32 =>
  var t = 1
  val r = match c
    is 3 =>
      print("m")
      t = t + 10
    else =>
      print("n")
      t = t + 20
  return t
val a5 = (c: Int32): Int32 =>
  var t = 0
  var u = 0
  if c == 3 then
    print("p")
    u = u + 7
  return t + u * 2
val a6 = (c: Int32): Int32 =>
  var t = 0
  if c == 1 then
    print("a")
    t = 1
  else if c == 2 then
    print("b")
    t = 2
  else
    print("c")
    t = 3
  return t
val a7 = (c: Int32): Int32 =>
  var t = 0
  val z = if c == 3 then
    print("blk")
    t = t + 100
  else
    t = t + 1
  return t
val a8 = (c: Int32): Int32 =>
  var t = 0
  val ok = c == 3 && (if true then
    print("and")
    t = t + 3
    true
  else false)
  return t
val a9 = (c: Int32): Int32 =>
  var t = 0
  val n: Int32 | Null = null
  val r = n ?? (if true then
    print("co")
    t = 8
    1
  else 2)
  return t
val a10 = (c: Int32): Int32 =>
  var t = 0
  [1, 2, 3].for(x =>
    print("f")
    t = t + x
  )
  return t
val a11 = (c: Int32): Int32 =>
  var t = 0
  var i = 0
  while(() =>
    print("w")
    t = t + 2
    i = i + 1
    return i < 3
  )
  return t
val a12 = (c: Int32, acc: Int32): Int32 =>
  var t = acc
  return if c > 0 then
    print("r")
    t = t + c
    a12(c - 1, t)
  else
    t
val a13 = (c: Int32): Int32 =>
  var t = 0
  if c > 0 then
    if c > 1 then
      print("n1")
      t = 4
  return t
val a14 = (c: Int32): Int32 =>
  var t = 0
  val q = if true then
    print("v")
    t = t + 6
  else 0
  return t
val a15 = (c: Int32): Int32 =>
  var t = 0
  val r = match c
    else when c > 0 =>
      print("g")
      t = 33
    else =>
      print("h")
      t = 44
  return t
val a16 = (c: Int32): Int32 =>
  var t = 0
  if c == 3 then
    print("x")
    t = t + 1
  return t + 0

print("${a1(3)} ${a2(3)} ${a3(3)} ${a3(1)} ${a4(3)} ${a4(2)} ${a5(3)}")
print("${a6(1)} ${a6(2)} ${a6(9)} ${a7(3)} ${a7(1)} ${a8(3)} ${a9(0)}")
print("${a10(0)} ${a11(0)} ${a12(3, 0)} ${a13(2)} ${a14(0)} ${a15(1)} ${a15(0)} ${a16(3)}")
"##);
    assert_eq!(out, vec!["x", "z", "y", "m", "n", "p", "1 9 9 5 11 21 14", "a", "b", "c", "blk", "and", "co", "1 2 3 100 1 3 8", "f", "f", "f", "w", "w", "w", "r", "r", "r", "n1", "v", "g", "h", "x", "6 6 6 4 6 33 44 1"]);
}

#[test]
fn test_branch_tail_assignment_for_every_var_kind() {
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"

val k_int8 = (c: Int32): Int8 =>
  var t: Int8 = 0
  if c == 3 then
    print("x")
    t = 1
  return t

val k_int16 = (c: Int32): Int16 =>
  var t: Int16 = 0
  if c == 3 then
    print("x")
    t = 1
  return t

val k_int32 = (c: Int32): Int32 =>
  var t: Int32 = 0
  if c == 3 then
    print("x")
    t = 1
  return t

val k_int64 = (c: Int32): Int64 =>
  var t: Int64 = 0
  if c == 3 then
    print("x")
    t = 1
  return t

val k_uint8 = (c: Int32): UInt8 =>
  var t: UInt8 = 0
  if c == 3 then
    print("x")
    t = 1
  return t

val k_uint16 = (c: Int32): UInt16 =>
  var t: UInt16 = 0
  if c == 3 then
    print("x")
    t = 1
  return t

val k_uint32 = (c: Int32): UInt32 =>
  var t: UInt32 = 0
  if c == 3 then
    print("x")
    t = 1
  return t

val k_uint64 = (c: Int32): UInt64 =>
  var t: UInt64 = 0
  if c == 3 then
    print("x")
    t = 1
  return t

val k_float32 = (c: Int32): Float32 =>
  var t: Float32 = 0.0
  if c == 3 then
    print("x")
    t = 1.5
  return t

val k_float64 = (c: Int32): Float64 =>
  var t: Float64 = 0.0
  if c == 3 then
    print("x")
    t = 1.5
  return t

val k_boolean = (c: Int32): Boolean =>
  var t: Boolean = false
  if c == 3 then
    print("x")
    t = true
  return t

val k_null = (c: Int32): Int32 | Null =>
  var t: Int32 | Null = null
  if c == 3 then
    print("x")
    t = 7
  return t
val k_str = (c: Int32): String =>
  var t = "a"
  if c == 3 then
    print("x")
    t = "${t}b"
  return t
type P = { "a": Int32 }
val k_rec = (c: Int32): P =>
  var t: P = { "a": 1 }
  if c == 3 then
    print("x")
    t = { "a": 2 }
  return t
val k_arr = (c: Int32): Int32[] =>
  var t: Int32[] = [1]
  if c == 3 then
    print("x")
    t = [1, 2]
  return t
val k_union = (c: Int32): Int32 | String =>
  var t: Int32 | String = 1
  if c == 3 then
    print("x")
    t = "s"
  return t

print("${k_int8(3)} ${k_int8(1)}")
print("${k_int16(3)} ${k_int16(1)}")
print("${k_int32(3)} ${k_int32(1)}")
print("${k_int64(3)} ${k_int64(1)}")
print("${k_uint8(3)} ${k_uint8(1)}")
print("${k_uint16(3)} ${k_uint16(1)}")
print("${k_uint32(3)} ${k_uint32(1)}")
print("${k_uint64(3)} ${k_uint64(1)}")
print("${k_float32(3)} ${k_float32(1)}")
print("${k_float64(3)} ${k_float64(1)}")
print("${k_boolean(3)} ${k_boolean(1)}")
print("${k_null(3)} ${k_null(1)}")
print("${k_str(3)}${k_str(1)}")
print("${k_rec(3)["a"]} ${k_rec(1)["a"]}")
print("${k_arr(3)} ${k_arr(1)}")
print("${k_union(3)} ${k_union(1)}")
"##);
    assert_eq!(out, vec!["x", "1 0", "x", "1 0", "x", "1 0", "x", "1 0", "x", "1 0", "x", "1 0", "x", "1 0", "x", "1 0", "x", "1.5 0.0", "x", "1.5 0.0", "x", "true false", "x", "7 null", "x", "aba", "x", "2 1", "x", "[1, 2] [1]", "x", "s 1"]);
}

#[test]
fn test_short_circuit_rhs_reassigning_a_var_builds_valid_ir() {
    let out = run(r##"import { print } from "std/io"
val a8 = (c: Int32): Int32 =>
  var t = 0
  val ok = c == 3 && (if c > 0 then
    t = 3
    true
  else false)
  return t
print("${a8(3)}")
"##);
    assert_eq!(out, vec!["3"]);
}

/// Four adjacent field stores the SLP vectoriser would pack into one 256-bit store on AVX2, next
/// to an array sum the loop vectoriser widens.
#[cfg(target_arch = "x86_64")]
#[test]
fn test_slp_vectoriser_is_capped_at_128_bits() {
    if !std::arch::is_x86_feature_detected!("avx2") {
        return;
    }
    let src = r#"
import { print } from "std/io"
import { push } from "std/array"
import { for, range } from "std/iter"

type V = { "a": Float64, "b": Float64, "c": Float64, "d": Float64 }

val step = (p: V, v: V): Null =>
  p["a"] = p["a"] + 0.001 * v["a"]
  p["b"] = p["b"] + 0.001 * v["b"]
  p["c"] = p["c"] + 0.001 * v["c"]
  p["d"] = p["d"] + 0.001 * v["d"]
  null

val p: V = { "a": 1.0, "b": 2.0, "c": 3.0, "d": 4.0 }
val v: V = { "a": 0.5, "b": 0.25, "c": 0.125, "d": 1.5 }
step(p, v)
print("${p["a"]} ${p["b"]} ${p["c"]} ${p["d"]}")

val xs: Int32[] = []
range(0, 1000).for(i => push(xs, i))
var total = 0
range(0, 1000).for(i => total = total + xs[i])
print("${total}")
"#;
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = ws.join(format!("target/lin_test_slp_{}_{id}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let src_path = dir.join("slp.lin");
    fs::write(&src_path, src).unwrap();
    let optimised_ir = |envs: &[(&str, &str)]| {
        let out = lin_cmd()
            .args(["build", src_path.to_str().unwrap(), "-o", dir.join("slp").to_str().unwrap()])
            .env("LIN_EMIT_IR", "1")
            .env_remove("LIN_NO_OPT")
            .env_remove("LIN_NO_AVX512")
            .env_remove("LIN_SANITIZE")
            .env_remove("LIN_LAYOUT_FLAGS")
            .env_remove("LIN_SLP_MAX_BITS")
            .envs(envs.iter().copied())
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary");
        assert!(out.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&out.stderr));
        fs::read_to_string(dir.join("slp.ll")).expect("LLVM IR .ll not emitted")
    };
    let capped = optimised_ir(&[]);
    assert!(!capped.contains("store <4 x double>"), "SLP built a 256-bit store");
    assert!(
        capped.contains("<8 x i32>") || capped.contains("<16 x i32>"),
        "the loop vectoriser must keep its full width"
    );
    // Replacing the layout flags must not drop the cap, including by naming the option itself.
    for layout in ["--align-all-functions=4", "--align-all-functions=4 -slp-max-reg-size=128"] {
        let ir = optimised_ir(&[("LIN_LAYOUT_FLAGS", layout)]);
        assert!(!ir.contains("store <4 x double>"), "LIN_LAYOUT_FLAGS={layout} lost the SLP cap");
    }
    assert!(optimised_ir(&[("LIN_SLP_MAX_BITS", "256")]).contains("store <4 x double>"), "the escape hatch had no effect");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_build_reports_only_the_binary_when_a_bounds_check_is_elided() {
    let ws = workspace_root();
    let src = ws.join("benchmarks/compare/nbody/nbody.lin");
    let bin = ws.join(format!("target/lin_test_{}", TEST_COUNTER.fetch_add(1, Ordering::SeqCst)));
    let build = |debug: bool| {
        let mut cmd = lin_cmd();
        cmd.env_remove("LIN_DEBUG_BOUNDS");
        if debug {
            cmd.env("LIN_DEBUG_BOUNDS", "1");
        }
        let out = cmd.args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws).output().unwrap();
        assert!(out.status.success(), "build failed: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let elided = build(true);
    assert!(elided.lines().any(|l| l.starts_with("[bounds_elide] total") && !l.ends_with(": 0")), "nothing elided: {elided}");
    assert_eq!(build(false), format!("Built: {}\n", bin.display()));
    let _ = fs::remove_file(&bin);
}

const INLINE_ELSE_IF_PROGRAM: &str = r#"import { print } from "std/io"
import { range, for } from "std/iter"

var i = 0

range(0, 3).for(c =>
  if c == 0 then
    print("zero")
  else
    if c == 1 then print("one")
    i = i + 1
  print("c=${c} i=${i}")
)
"#;

#[test]
fn test_statements_after_an_if_opening_an_inline_else_block_run() {
    assert_eq!(run(INLINE_ELSE_IF_PROGRAM), vec!["zero", "c=0 i=0", "one", "c=1 i=1", "c=2 i=2"]);
    let neighbours = r#"import { print } from "std/io"
import { range, for, map } from "std/iter"

var n = 0
val deep = (c: Int32) =>
  [c].for(x =>
    if x == 0 then
      n = n + 1
    else
      // a comment between `else` and its first statement
      if x == 1 then
        n = n + 10
      else
        if x == 2 then n = n + 100
        n = n + 1000
      n = n + 10000
    n = n + 100000
  )

val inThen = (c: Int32) =>
  [c].for(x =>
    if x > 0 then
      if x > 1 then n = n + 1
      n = n + 10
    else
      n = n + 100
  )

val inArm = (c: Int32) =>
  [c].for(x =>
    match x
      is 0 => n = n + 1
      else =>
        if x > 5 then n = n + 10
        n = n + 100
  )

val bound = (c: Int32): Int32[] => [c].map(x =>
  if x == 0 then
    return 1
  else
    if x == 1 then return 2
    val y = x * 10
    return y
)

val boxed = { "f": (c: Int32) =>
  if c == 0 then
    n = n + 1
  else
    if c == 1 then n = n + 2
    n = n + 4
}

val listed = [(c: Int32) =>
  if c == 0 then
    n = n + 1
  else
    if c == 1 then n = n + 2
    n = n + 4
]

val after = (run: () => Null) =>
  n = 0
  run()
  print(n)

[0, 1, 2, 3].for(c => after(() => deep(c)))
[0, 1, 2].for(c => after(() => inThen(c)))
[0, 1, 9].for(c => after(() => inArm(c)))
[0, 1, 2].for(c => print(bound(c)))
[0, 1, 2].for(c => after(() =>
  val f = boxed["f"]
  f(c)
))
[0, 1, 2].for(c => after(() =>
  val f = listed[0]
  f(c)
))
"#;
    let want = [
        "100001", "110010", "111100", "111000", // deep
        "100", "10", "11", // inThen
        "1", "100", "110", // inArm
        "[1]", "[2]", "[20]", // bound
        "1", "6", "4", // boxed
        "1", "6", "4", // listed
    ];
    assert_eq!(run(neighbours), want);
}

#[test]
fn test_fmt_keeps_an_else_block_that_starts_with_an_if() {
    let formatted = fmt(INLINE_ELSE_IF_PROGRAM);
    assert_eq!(formatted, INLINE_ELSE_IF_PROGRAM);
    let chain = r#"val f = (c: Int32) =>
  [c].for(x =>
    if x == 0 then
      print("a")
    else if x == 1 then
      print("b")
    else
      print("c")
  )
"#;
    assert_eq!(fmt(chain), chain);
}

#[test]
fn test_lin_run_reports_the_signal_that_killed_the_program() {
    let dir = TempProject::new("run_signal", &[]);
    let run_program = |name: &str, body: &str| {
        let path = dir.path(&format!("{name}.lin"));
        fs::write(&path, format!("import {{ print }} from \"std/io\"\nimport {{ shell }} from \"std/process\"\n{body}")).unwrap();
        // The program is built without AddressSanitizer, which reports a SIGSEGV itself and exits 1.
        let mut lin = lin_cmd();
        if std::env::var_os("LIN_SANITIZE").is_some() {
            lin.env_remove("LIN_SANITIZE").env_remove("LIN_RUNTIME_LIB");
        }
        let out = lin.args(["run", path.as_str()]).output().expect("failed to invoke lin run");
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let killed = |signal: &str| format!("print(\"before\")\nshell(\"kill -{signal} $PPID\")\nprint(\"after\")\n");
    for (signal, number, message) in [
        ("SEGV", 11, "the program crashed: segmentation fault (signal 11)\n"),
        ("ABRT", 6, "the program crashed: aborted (signal 6)\n"),
        ("INT", 2, ""),
        ("PIPE", 13, ""),
    ] {
        assert_eq!(run_program(signal, &killed(signal)), (Some(128 + number), "before\n".to_string(), message.to_string()), "SIG{signal}");
    }
    let (code, stdout, stderr) = run_program("fault", "print(\"before\")\nval xs = [1]\nprint(xs[3])\n");
    assert_eq!((code, stdout.as_str()), (Some(1), "before\n"), "{stderr}");
    assert!(stderr.ends_with("Runtime error: array index 3 out of bounds (len 1)\n") && !stderr.contains("the program crashed"), "{stderr}");
}

/// Self recursion of every shape the unrolling takes: two calls, one call, a call whose argument calls again,
/// effects in order, and a fault at depth.
#[test]
fn test_self_recursion_unrolling_keeps_meaning() {
    let src = r#"
import { print } from "std/io"
import { push } from "std/array"

val fib = (n: Int32): Int32 => if n < 2 then n else fib(n - 1) + fib(n - 2)
val trace = (seen: Int32[], n: Int32): Int32 =>
  if n == 0 then
    return 0
  push(seen, n)
  val a = trace(seen, n / 2)
  push(seen, -n)
  return a + trace(seen, n / 3) + 1
val ack = (m: Int32, n: Int32): Int32 =>
  if m == 0 then
    return n + 1
  if n == 0 then
    return ack(m - 1, 1)
  return ack(m - 1, ack(m, n - 1))
val depth = (n: Int32): Int32 => if n == 0 then 0 else (depth(n - 1) * 3 + n) % 1000003

val seen: Int32[] = []
print(fib(20))
print(trace(seen, 6))
print(seen)
print(ack(2, 3))
print(depth(100000))
"#;
    let want = ["6765", "6", "[6, 3, 1, -1, -3, 1, -1, -6, 2, 1, -1, -2]", "9", "DEPTH"];
    let out = run(src);
    assert_eq!(out[..4], want[..4]);
    assert_eq!(out, run_env(src, &[("LIN_NO_SELF_UNROLL", "1")]));
    assert_eq!(run_rc_exact(src), out);
}

#[test]
fn test_small_self_recursive_function_is_unrolled() {
    let ir = build_ir(
        r#"
import { print } from "std/io"

val fib = (n: Int32): Int32 => if n < 2 then n else fib(n - 1) + fib(n - 2)

print(fib(20))
"#,
    );
    let fib = ir_function(&ir, "fib");
    assert!(fib.contains("@__lin_fn_") && !fib.contains("call i32 @fib("), "{fib}");
}

/// A self-recursive function with a small constant `range` loop is copied by the recursion unroller and
/// has its loop unrolled; the two together must not multiply the code.
#[test]
fn test_recursion_and_range_loop_unrolling_stay_bounded() {
    let source = r#"
import { print } from "std/io"
import { range, reduce } from "std/iter"

val walk = (n: Int32): Int32 =>
  if n <= 0 then
    return 0
  val row = range(0, 4).reduce(0, (acc, i) => acc + i * n)
  return row + walk(n - 1) + walk(n - 2)

print(walk(20))
"#;
    assert_eq!(run(source), vec!["278070"]);
    let ir = build_ir(source);
    assert!(ir_function(&ir, "walk").contains("@__lin_fn_"), "walk is not unrolled");
    let mut function = "";
    let mut loops = 0;
    for line in ir.lines() {
        if line.starts_with("define ") {
            function = line;
        } else if line.starts_with("reduce_header") && !function.contains("@std_") {
            loops += 1;
        }
    }
    assert_eq!(loops, 3, "the loop of walk and of its two copies");

    let binary_len = |unroll: bool| {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let ws = workspace_root();
        let src_path = ws.join(format!("target/lin_test_size_{id}.lin"));
        let bin_path = ws.join(format!("target/lin_test_size_{id}"));
        fs::write(&src_path, source).unwrap();
        let mut build = lin_cmd();
        build.args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()]).current_dir(&ws);
        if !unroll {
            build.env("LIN_NO_SELF_UNROLL", "1");
        }
        assert!(build.output().expect("failed to invoke lin binary").status.success());
        let len = fs::metadata(&bin_path).unwrap().len();
        let _ = fs::remove_file(&src_path);
        let _ = fs::remove_file(&bin_path);
        len
    };
    let (with, without) = (binary_len(true), binary_len(false));
    assert!(with < without + 64 * 1024, "unrolled {with} bytes, not unrolled {without}");
}

#[test]
fn test_ordering_an_anyval_of_a_kind_with_no_order_is_a_fault() {
    for (left, right, kinds) in [
        ("\"s\"", "1", "String against Int32"),
        ("1.5", "\"s\"", "Float64 against String"),
        ("null", "1", "Null against Int32"),
        ("true", "false", "Boolean against Boolean"),
        ("[1]", "[1]", "an array against an array"),
        ("{ \"a\": 1 }", "2", "an object against Int32"),
    ] {
        for op in ["<", "<=", ">", ">="] {
            let err = run_expect_err(&format!("val a: AnyVal = {left}\nval b: AnyVal = {right}\nval x = a {op} b\n"));
            assert!(err.contains(&format!("cannot order {kinds} with `{op}`")), "{left} {op} {right}: {err}");
        }
    }
    let err = run_expect_err("val a: AnyVal = \"s\"\nval x = 1 < a\n");
    assert!(err.contains("cannot order Int32 against String"), "{err}");
}

#[test]
fn test_ordering_a_bad_anyval_in_a_loop_or_a_combinator_is_catchable() {
    let output = run(r#"import { print } from "std/io"
import { while } from "std/iter"
import { min, sort } from "std/array"
import { async, await } from "std/async"
val any = (v: AnyVal): AnyVal => v
val run = (f: () => String) =>
  val r = f.async().await()
  print(if r is Error then r["message"] else r)

run(() =>
  var i = 0
  while(() =>
    i = i + 1
    return i < any("s")
  )
  return "looped"
)
run(() => "${min([any(1.5), any("a")])}")
run(() => "${sort([any(1), any(null)], (a, b) => if a < b then -1 else 1)}")
"#);
    assert_eq!(output.len(), 3);
    for (line, kinds) in output.iter().zip(["Int32 against String", "String against Float64", "against"]) {
        assert!(line.contains("cannot order") && line.contains(kinds), "{line}");
    }
}

#[test]
fn test_ordering_anyval_numbers_and_strings() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { min, max, sort, sortBy } from "std/array"
val any = (v: AnyVal): AnyVal => v
val xs: AnyVal[] = [any(2), any(1.5), any(3000000000u32), any(-3i16), any(200u8)]
print(toString(sort(xs, (a, b) => if a < b then -1 else 1)))
print("${min(xs)} ${max(xs)}")
val words: AnyVal[] = [any("b"), any("a")]
print("${min(words)} ${max(words)} ${any("a") <= any("a")}")
print(any(18000000000000000000u64) > any(9223372036854775807i64))
val nan = any(0.0 / 0.0)
print([nan < any(1), nan <= any(1), nan > any(1), nan >= any(1), any(1) <= nan, nan >= nan])
print([any("s") == any(1), any("s") != any(1), any(null) == any(null)])
print(toString(sortBy([any("a"), any(1), any(null)], v => v)))
"#);
    assert_eq!(
        output,
        vec![
            "[-3, 1.5, 2, 200, 3000000000]",
            "-3 3000000000",
            "a b true",
            "true",
            "[false, false, false, false, false, false]",
            "[false, true, true]",
            "[null, 1, \"a\"]",
        ]
    );
}

#[test]
fn test_ordering_a_typed_nullable_is_not_an_anyval_fault() {
    let output = run(r#"import { print } from "std/io"
val m: { String: Int32 } = { "a": 1 }
print([m["z"] < 0, m["a"] < m["z"], m["a"] > 0])
"#);
    assert_eq!(output, vec!["[true, false, true]"]);
}

#[test]
fn test_ordering_a_union_holding_nan_is_false() {
    let output = run(r#"import { print } from "std/io"
val nan = 0.0 / 0.0
val all = (a: Float64 | Null, b: Float64 | Null) => [a < b, a <= b, a > b, a >= b]
print(all(nan, 1.0))
print(all(1.0, nan))
print(all(nan, nan))
print(all(null, nan))
print(all(1.0, 1.0))
val small: { String: Float32 } = { "n": 0.0f32 / 0.0f32 }
val whole: { String: Int32 } = { "a": 1 }
print([small["n"] <= 1.0, small["n"] >= 1.0, nan <= whole["a"], whole["a"] >= nan])
val number = (a: Number | Null) => a <= 1
print([number(nan), number(1), number(null)])
"#);
    assert_eq!(
        output,
        vec![
            "[false, false, false, false]",
            "[false, false, false, false]",
            "[false, false, false, false]",
            "[true, true, false, false]",
            "[false, true, false, true]",
            "[false, false, false, false]",
            "[false, true, true]",
        ]
    );
}

#[test]
fn test_ordering_a_bigint_or_decimal_held_as_anyval_names_the_comparison_function() {
    for (module, make, ty) in [("bignum", "bigInt(1)", "BigInt"), ("decimal", "fromInt(1)", "Decimal")] {
        let ctor = make.split('(').next().unwrap();
        for (op, named) in [("<", "lt"), ("<=", "lte"), (">", "gt"), (">=", "gte")] {
            for other in ["xs[0]", "1"] {
                let err = run_expect_err(&format!(
                    "import {{ {ctor} }} from \"std/{module}\"\nval held = [{make}]\nval xs: AnyVal = held\nval x = xs[0] {op} {other}\n"
                ));
                assert!(
                    err.contains(&format!("cannot order a {ty} against"))
                        && err.contains(&format!("compare two with `{named}` from std/{module}")),
                    "{ty} {op} {other}: {err}"
                );
            }
        }
    }
}

#[test]
fn test_search_by_rejects_an_object_key() {
    let (ok, err) = check_source(
        "import { searchBy } from \"std/array\"\nval rows = [{ \"k\": { \"n\": 1 } }]\nval x = searchBy(rows, { \"n\": 1 }, r => r[\"k\"])\n",
    );
    assert!(!ok, "{err}");
    assert!(err.contains("searchBy key must be a number, string, boolean or array"), "{err}");
}

// `has` as an expression and as a match arm are one test: literals compare by value, an object type
// asks for its fields, a union for any member, and any other type for what `is` would.
#[test]
fn test_has_literals_types_and_unions() {
    let src = r#"import { print } from "std/io"
import { length, push } from "std/array"

type Rec = { "n": Int32 }
type Circle = { "kind": "circle", "r": Int32 }
type Rect = { "kind": "rect", "w": Int32 }
type Shape = Circle | Rect
type Either = Rec | String
type Tree = { "left": Tree | Null, "v": Int32 }
type Counts = { String: Int32 }

val calls: Int32[] = []
val make = (): AnyVal =>
  push(calls, 1)
  return { "n": "x" }

val show = (v: AnyVal): String =>
  val a = v has Rec
  val b = v has Shape
  val c = v has Either
  val d = v has Tree
  val e = v has Counts
  val f = v has { "n": "x" }
  val g = v has "x" || v has 1 || v has null
  val h = v has Int32 && !(v has String)
  return "${a} ${b} ${c} ${d} ${e} ${f} ${g} ${h}"

print(show({ "n": "x" }))
print(show({ "kind": "rect" }))
print(show({ "kind": "rect", "w": 1 }))
print(show({ "left": null, "v": 1 }))
print(show("x"))
print(show(1))
print(show(null))
print(show([1]))

val sum = (s: Shape): String =>
  val a = s has Circle
  val b = s has Rect
  val c = s has Shape
  val d = s has "circle"
  return "${a} ${b} ${c} ${d}"
print(sum({ "kind": "circle", "r": 1 }))
print(sum({ "kind": "rect", "w": 1 }))

val maybe = (s: Shape | Null): String =>
  val a = s has Circle
  val b = s has Shape
  val c = s has null
  return "${a} ${b} ${c}"
print(maybe({ "kind": "circle", "r": 1 }))
print(maybe(null))

val arms = (v: AnyVal): String =>
  match v
    has Shape => return "shape"
    has Either => return "either"
    has 1 => return "one"
    has Null => return "null"
    else => return "other"
print("${arms({ "kind": "circle", "r": 1 })} ${arms({ "n": 1 })} ${arms("s")} ${arms(1)} ${arms(2)} ${arms(null)} ${arms({})}")

if make() has Rec then print("yes ${length(calls)}") else print("no")

type Lists = Rec[]
val deep = (v: AnyVal): String =>
  val a = v has Counts
  val b = v is Counts
  val c = v has Lists
  val d = v is Lists
  return "${a} ${b} ${c} ${d}"
print(deep({ "n": 1 }))
print(deep({ "n": "x" }))
print(deep([{ "n": 1 }]))
print(deep([{ "n": "x" }]))
"#;
    assert_eq!(
        run(src),
        [
            "true false true false false true false false",
            "false false false false false false false false",
            "false true false false false false false false",
            "false false false true false false false false",
            "false false true false false false true false",
            "false false false false false false true true",
            "false false false false false false true false",
            "false false false false false false false false",
            "true false true false",
            "false true true false",
            "true true false",
            "false false true",
            "shape either either one other null other",
            "yes 1",
            "true true false false",
            "false false false false",
            "false false true true",
            "false false false false",
        ]
    );
}

/// `has T` with a generic `T` tests what `has` of the concrete record tests (presence), where `is T`
/// tests the field types.
#[test]
fn test_has_a_generic_record_type_tests_presence() {
    let out = run(r#"import { print } from "std/io"

type N = { "n": Int32 }

val hasT = <T>(v: AnyVal, d: T): Boolean => v has T
val hasArm = <T>(v: AnyVal, d: T): Boolean =>
  return match v
    has T => true
    else => false
val isT = <T>(v: AnyVal, d: T): Boolean => v is T

val d: N = { "n": 0 }
val wrongType: AnyVal = { "n": "x" }
val missing: AnyVal = { "q": 5 }
print("${hasT(wrongType, d)} ${hasArm(wrongType, d)} ${isT(wrongType, d)}")
print("${hasT(missing, d)} ${hasArm(missing, d)} ${isT(missing, d)}")
"#);
    assert_eq!(out, ["true true false", "false false false"]);
}

#[test]
fn test_a_union_compared_with_one_of_its_members() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, for } from "std/iter"
type R = { "k": Int32 }
val built = (a: String, b: String): String => "${a}${b}"
val f1 = (): String =>
  val us: (String | Null)[] = [null, "", "a", "ab", built("a","b")]
  val ms: String[] = ["", "a", "ab", built("a","b"), "b"]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f2 = (): String =>
  val us: (Int32 | String)[] = ["", "a", "ab", built("a","b"), 1]
  val ms: String[] = ["", "a", "ab", built("a","b"), "b"]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f3 = (): String =>
  val us: (String | Boolean | R)[] = ["", "a", "ab", built("a","b"), true]
  val ms: String[] = ["", "a", "ab", built("a","b"), "b"]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f4 = (): String =>
  val us: (String | Int32[] | Null)[] = [null, "", "a", "ab", built("a","b")]
  val ms: String[] = ["", "a", "ab", built("a","b"), "b"]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f5 = (): String =>
  val us: (Int32 | Null)[] = [null, 0, 1, -1, 100, 200]
  val ms: Int32[] = [0, 1, -1, 100]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f6 = (): String =>
  val us: (Int32 | String)[] = [0, 1, -1, 100, "1", 200]
  val ms: Int32[] = [0, 1, -1, 100]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f7 = (): String =>
  val us: (Int32 | Int64 | Null)[] = [null, 0, 1, -1, 100, 4294967296, 200]
  val ms: Int32[] = [0, 1, -1, 100]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f8 = (): String =>
  val us: (Int8 | String)[] = [0, 1, -1, 100, "1"]
  val ms: Int32[] = [0, 1, -1, 100]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f9 = (): String =>
  val us: (UInt8 | Null)[] = [null, 0, 1, 100, 200]
  val ms: Int32[] = [0, 1, -1, 100]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f10 = (): String =>
  val us: (Float64 | String)[] = ["1", 1.0, 1.5]
  val ms: Int32[] = [0, 1, -1, 100]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f11 = (): String =>
  val us: (Int64 | Boolean)[] = [0, 1, -1, 100, true, 4294967296, 200]
  val ms: Int32[] = [0, 1, -1, 100]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f12 = (): String =>
  val us: (Int64 | String)[] = [0, -1, 4294967296, "x"]
  val ms: Int64[] = [0, -1, 4294967296]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f13 = (): String =>
  val us: (Int32 | Null)[] = [null, 0, -1]
  val ms: Int64[] = [0, -1, 4294967296]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f14 = (): String =>
  val us: (UInt64 | Null)[] = [null, 0, 4294967296]
  val ms: Int64[] = [0, -1, 4294967296]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f15 = (): String =>
  val us: (UInt8 | String)[] = [0, 1, 200, 255, "x"]
  val ms: UInt8[] = [0, 1, 200, 255]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f16 = (): String =>
  val us: (Int32 | Null)[] = [null, 0, 1, 200, 255, -1]
  val ms: UInt8[] = [0, 1, 200, 255]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f17 = (): String =>
  val us: (Int8 | String)[] = [0, 1, -1, -100, "x"]
  val ms: Int8[] = [0, 1, -1, -100]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f18 = (): String =>
  val us: (Int32 | Null)[] = [null, 0, 1, -1, -100, 156]
  val ms: Int8[] = [0, 1, -1, -100]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f19 = (): String =>
  val us: (Boolean | Null)[] = [null, true, false]
  val ms: Boolean[] = [true, false]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f20 = (): String =>
  val us: (Boolean | String | Int32)[] = [true, false, "true", 1, 0]
  val ms: Boolean[] = [true, false]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f21 = (): String =>
  val us: (Float64 | String)[] = [0.0, -0.0, 1.0, 1.5, "1"]
  val ms: Float64[] = [0.0, -0.0, 1.0, 1.5]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f22 = (): String =>
  val us: (Int32 | Null)[] = [null, 1]
  val ms: Float64[] = [0.0, -0.0, 1.0, 1.5]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
val f23 = (): String =>
  val us: (Float32 | Null)[] = [null, 0.0, -0.0, 1.0, 1.5]
  val ms: Float64[] = [0.0, -0.0, 1.0, 1.5]
  return toString(us.map(u => ms.map(m => "${u == m}${m == u}${u != m}${m != u}")))
print("String String | Null: ${f1()}")
print("String Int32 | String: ${f2()}")
print("String String | Boolean | R: ${f3()}")
print("String String | Int32[] | Null: ${f4()}")
print("Int32 Int32 | Null: ${f5()}")
print("Int32 Int32 | String: ${f6()}")
print("Int32 Int32 | Int64 | Null: ${f7()}")
print("Int32 Int8 | String: ${f8()}")
print("Int32 UInt8 | Null: ${f9()}")
print("Int32 Float64 | String: ${f10()}")
print("Int32 Int64 | Boolean: ${f11()}")
print("Int64 Int64 | String: ${f12()}")
print("Int64 Int32 | Null: ${f13()}")
print("Int64 UInt64 | Null: ${f14()}")
print("UInt8 UInt8 | String: ${f15()}")
print("UInt8 Int32 | Null: ${f16()}")
print("Int8 Int8 | String: ${f17()}")
print("Int8 Int32 | Null: ${f18()}")
print("Boolean Boolean | Null: ${f19()}")
print("Boolean Boolean | String | Int32: ${f20()}")
print("Float64 Float64 | String: ${f21()}")
print("Float64 Int32 | Null: ${f22()}")
print("Float64 Float32 | Null: ${f23()}")
"#);
    assert_eq!(
        output,
        [
            r#"String String | Null: [["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "truetruefalsefalse", "falsefalsetruetrue"]]"#,
            r#"String Int32 | String: [["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"String String | Boolean | R: [["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"String String | Int32[] | Null: [["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "truetruefalsefalse", "falsefalsetruetrue"]]"#,
            r#"Int32 Int32 | Null: [["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Int32 Int32 | String: [["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Int32 Int32 | Int64 | Null: [["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Int32 Int8 | String: [["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Int32 UInt8 | Null: [["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Int32 Float64 | String: [["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Int32 Int64 | Boolean: [["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Int64 Int64 | String: [["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Int64 Int32 | Null: [["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"]]"#,
            r#"Int64 UInt64 | Null: [["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"]]"#,
            r#"UInt8 UInt8 | String: [["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"UInt8 Int32 | Null: [["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Int8 Int8 | String: [["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Int8 Int32 | Null: [["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Boolean Boolean | Null: [["falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse"]]"#,
            r#"Boolean Boolean | String | Int32: [["truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Float64 Float64 | String: [["truetruefalsefalse", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"]]"#,
            r#"Float64 Int32 | Null: [["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"]]"#,
            r#"Float64 Float32 | Null: [["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["truetruefalsefalse", "truetruefalsefalse", "falsefalsetruetrue", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse", "falsefalsetruetrue"], ["falsefalsetruetrue", "falsefalsetruetrue", "falsefalsetruetrue", "truetruefalsefalse"]]"#,
        ]
    );
}

#[test]
fn number_casts_keep_their_edge_results() {
    let signed: [i64; 13] = [0, 1, -1, 127, 128, -129, 255, 256, 65536, i32::MAX as i64 + 1, i32::MIN as i64 - 1, i64::MAX, i64::MIN];
    let unsigned: [u64; 9] = [0, 1, 128, 255, 256, 65535, u32::MAX as u64 + 1, i64::MAX as u64 + 1, u64::MAX];
    let floats = ["0", "-0.0", "3.9", "-3.9", "2147483647.9", "2147483648", "-2147483649", "1e30", "-1e30", "inf", "-inf", "NaN"];
    let ints: [i32; 5] = [0, 1, -1, i32::MAX, i32::MIN];
    let list = |items: Vec<String>| items.iter().map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join(", ");
    let source = format!(
        r#"
import {{ print }} from "std/io"
import {{ for }} from "std/iter"
import {{ parseInt32, parseInt64, parseUInt64, parseFloat64, toInt8, toUInt8, toInt16, toUInt16, toInt32, toUInt32, toInt64, toUInt64, toFloat32, toFloat64 }} from "std/number"
[{}].for(s =>
  val v = parseInt64(s)
  print("${{toInt8(v)}} ${{toUInt8(v)}} ${{toInt16(v)}} ${{toUInt16(v)}} ${{toInt32(v)}} ${{toUInt32(v)}} ${{toUInt64(v)}}")
)
[{}].for(s =>
  val v = parseUInt64(s)
  print("${{toInt8(v)}} ${{toUInt8(v)}} ${{toInt16(v)}} ${{toUInt16(v)}} ${{toUInt32(v)}} ${{toInt64(v)}} ${{toUInt64(v)}}")
)
[{}].for(s => print("${{toInt32(parseFloat64(s))}}"))
[{}].for(s => print("${{toFloat64(parseInt32(s))}}"))
[0.1, 16777217.0, 1e39, -1e39, 1e-46].for(v =>
  val narrow: Float32 = toFloat32(v)
  val wide: Float64 = narrow
  print("${{wide}}")
)
val nan: Float32 = toFloat32(parseFloat64("NaN"))
print("${{nan == nan}}")
val casts = [toFloat64]
casts.for(f => print("${{f(3)}}"))
"#,
        list(signed.iter().map(ToString::to_string).collect()),
        list(unsigned.iter().map(ToString::to_string).collect()),
        list(floats.iter().map(ToString::to_string).collect()),
        list(ints.iter().map(ToString::to_string).collect()),
    );
    let out = run(&source);
    let mut expected: Vec<String> = Vec::new();
    for v in signed {
        expected.push(format!("{} {} {} {} {} {} {}", v as i8, v as u8, v as i16, v as u16, v as i32, v as u32, v as u64));
    }
    for v in unsigned {
        expected.push(format!("{} {} {} {} {} {} {}", v as i8, v as u8, v as i16, v as u16, v as u32, v as i64, v));
    }
    for s in floats {
        expected.push((s.parse::<f64>().unwrap() as i32).to_string());
    }
    let (casts, widened) = out.split_at(expected.len());
    assert_eq!(casts, expected);
    assert_eq!(
        widened,
        [
            "0.0", "1.0", "-1.0", "2147483647.0", "-2147483648.0",
            "0.10000000149011612", "16777216.0", "inf", "-inf", "0.0",
            "false", "3.0",
        ]
    );
}

#[test]
fn test_imported_functions_nothing_reaches_are_not_compiled() {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = ws.join(format!("target/lin_test_prune_{}_{id}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("lib.lin"),
        r#"export val direct = (x: Int32): Int32 => x + 1
export val asValue = (x: Int32): Int32 => x * 10
export val withDefault = (x: Int32, y: Int32 = 5): Int32 => x + y
export val limit = 40 + 2
export val unused = (x: Int32): Int32 => x - 1
"#,
    )
    .unwrap();
    let src = dir.join("main.lin");
    let bin = dir.join("main");
    fs::write(
        &src,
        r#"import { print } from "std/io"
import { trim } from "std/string"
import { direct, asValue, withDefault, limit } from "./lib"
val f = asValue
print(direct(1))
print(f(2))
print(withDefault(1))
print(limit)
print(trim("  hi "))
"#,
    )
    .unwrap();
    let compile = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    assert!(compile.status.success(), "{}", String::from_utf8_lossy(&compile.stderr));
    let run_out = Command::new(&bin).output().expect("failed to run compiled binary");
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "2\n20\n6\n42\nhi");
    let ir = fs::read_to_string(dir.join("main.ll")).unwrap();
    let defines = |name: &str| ir.lines().any(|l| l.starts_with("define ") && l.contains(name));
    assert!(defines("_direct(") && defines("std_string_trim("));
    assert!(!defines("_unused("));
    assert!(!defines("std_string_split("));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_printing_or_comparing_a_value_that_contains_itself_faults() {
    let rings = [
        "val v: AnyVal = { \"c\": null }\nv[\"c\"] = [v]\n",
        "type N = { \"c\": N[] | Null }\nval v: N = { \"c\": null }\nv[\"c\"] = [v]\n",
        "type N = { \"n\": N | Null, \"k\": Int32 }\nval v: N = { \"n\": null, \"k\": 1 }\nv[\"n\"] = v\n",
        "type N = { \"m\": { String: N } }\nval v: N = { \"m\": {} }\nv[\"m\"][\"x\"] = v\n",
        "type L = { \"type\": \"l\" }\ntype P = { \"type\": \"p\", \"n\": T | Null }\ntype T = L | P\nval v: P = { \"type\": \"p\", \"n\": null }\nv[\"n\"] = v\n",
    ];
    let uses = [
        ("print(v)", "cannot be printed"),
        ("print(\"${v}\")", "cannot be printed"),
        ("print(toString(v))", "cannot be printed"),
        ("print(toJson(v))", "cannot be converted to JSON"),
        ("print([v, v].unique().length())", "cannot be compared"),
    ];
    for ring in rings {
        for (use_, message) in uses {
            let err = run_expect_err(&format!(
                "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\nimport {{ toJson }} from \"std/json\"\nimport {{ unique, length }} from \"std/array\"\n{ring}{use_}\n"
            ));
            assert!(err.contains("a value that contains itself") && err.contains(message), "{ring}{use_}: {err}");
        }
        let second = ring.lines().filter(|l| !l.starts_with("type")).map(|l| l.replace("val v", "val w").replace("v[", "w[").replace("= v\n", "= w\n").replace("= v", "= w").replace("[v]", "[w]")).collect::<Vec<_>>().join("\n");
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\n{ring}{second}\nprint(v == w)\n"));
        assert!(err.contains("a value that contains itself cannot be compared"), "{ring}: {err}");
    }
}

#[test]
fn test_a_value_shared_twice_or_very_deep_still_prints_and_compares() {
    let out = run(r#"
import { print } from "std/io"
import { toJson } from "std/json"
import { push, length } from "std/array"
import { range, for } from "std/iter"
val leaf: AnyVal = [1]
val pair: AnyVal = [leaf, leaf]
print(pair)
print(toJson(pair))
print(pair == [[1], [1]])
var a: AnyVal = [1]
var b: AnyVal = [1]
range(0, 200000).for(i =>
  a = [a]
  b = [b]
)
print("${a}".length() > 400000)
print(toJson(a).length() > 400000)
print(a == b)
"#);
    assert_eq!(out, vec!["[[1], [1]]", "[[1],[1]]", "true", "true", "true", "true"]);
}

const ARGS_PROGRAM: &str = r#"import { args, print } from "std/io"
import { length } from "std/array"
val a = args()
print("${length(a)} ${a}")
"#;

#[test]
fn test_args_none_several_and_spaces_and_accents() {
    assert_eq!(run_with_args(ARGS_PROGRAM, &[]), "0 []");
    assert_eq!(
        run_with_args(ARGS_PROGRAM, &["one", "two words é", ""]),
        "3 [\"one\", \"two words é\", \"\"]"
    );
}

#[cfg(unix)]
#[test]
fn test_args_that_are_not_utf8_are_replaced() {
    use std::os::unix::ffi::OsStrExt;
    let bin = compiled_ok(lin_cmd(), ARGS_PROGRAM);
    let out = Command::new(&bin).arg(std::ffi::OsStr::from_bytes(b"x\xffy")).output().unwrap();
    let _ = fs::remove_file(&bin);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1 [\"x\u{fffd}y\"]\n");
}

#[test]
fn bundled_toolchain_program_sees_its_arguments() {
    let Some(tc) = bundled_toolchain_dir() else { return };
    let empty = empty_path_dir();
    let bin = compiled_ok(bundled_lin_cmd(&tc, empty.as_os_str(), true), ARGS_PROGRAM);
    let out = Command::new(&bin).args(["one", "two words é"]).output().unwrap();
    let _ = fs::remove_file(&bin);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "2 [\"one\", \"two words é\"]\n");
}

/// The fault in `body` is reported at `line`:`column` of the program.
fn assert_fault_at(body: &str, line: u32, column: u32) {
    let stderr = run_expecting_fault(body);
    let expected = format!(":{line}:{column}: Runtime error: array index 3 out of bounds (len 3)");
    assert!(stderr.contains(&expected), "expected {expected}\n{stderr}");
}

#[test]
fn test_fault_position_after_a_fused_json_read() {
    let path = scratch("fault_position.json");
    fs::write(&path, r#"{"n": 1}"#).unwrap();
    let source = r#"import { print } from "std/io"
import { readJson } from "std/fs"
type C = { "n": Int32 }
val go = (path: String, ys: Int32[], i: Int32): Int32 =>
  val c = C.fromJson(readJson(path))
  val b = ys[i]
  val d = ys[i + 1]
  if c is Error then return b
  return b + d + c["n"]
print(go("PATH", [1, 2, 3], 2))
"#
    .replace("PATH", path.to_str().unwrap());
    assert_fault_at(&source, 7, 13);
}

#[test]
fn test_fault_position_after_a_fused_substring_parse() {
    assert_fault_at(
        r#"import { print } from "std/io"
import { substring } from "std/string"
import { parseInt32 } from "std/number"
val go = (s: String, ys: Int32[], i: Int32): Int32 =>
  val n = s.substring(0, 2).parseInt32()
  val b = ys[i]
  val d = ys[i + 1]
  if n is Error then return b
  return b + d + n
print(go("12ab", [1, 2, 3], 2))
"#,
        7,
        13,
    );
}

#[test]
fn test_fault_position_after_a_boxed_twin_of_a_union_parameter() {
    assert_fault_at(
        r#"import { print } from "std/io"
val go = (x: Int32 | Error, ys: Int32[], i: Int32): Int32 =>
  val zs: (Int32 | Error)[] = [x]
  val d = ys[i + 1]
  return d
print(go(1, [1, 2, 3], 2))
"#,
        4,
        13,
    );
}

#[test]
fn test_fault_position_before_a_narrowed_value_is_returned_again() {
    assert_fault_at(
        r#"import { print } from "std/io"
import { toString } from "std/string"
val pick = (s: String): String | Error =>
  if s == "" then return { "type": "error", "message": "empty" }
  return s
val go = (s: String, ys: Int32[], i: Int32): String | Error =>
  val v = pick(s)
  match v
    is Error =>
      val d = ys[i + 1] + 0
      return v
    else => return "no"
print(toString(go("", [1, 2, 3], 2)))
"#,
        10,
        17,
    );
}

#[test]
fn test_separate_builds_of_one_program_emit_the_same_ir() {
    let ws = workspace_root();
    let source = scratch("same_ir.lin");
    let binary = scratch("same_ir");
    let ir = scratch("same_ir.ll");
    fs::write(
        &source,
        r#"import { print } from "std/io"
val run = (n: Int32): Int32 =>
  var a = 0
  var b = 0
  var c = 0
  var d = 0
  var e = 0
  var f = 0
  if n % 2 == 0 then
    a = n + 1
    b = n + 2
    c = n + 3
    d = n + 4
    e = n + 5
    f = n + 6
  match n % 3
    is 0 =>
      a = a + b
      c = c + d
      e = e + f
    else =>
      b = b + c
      d = d + e
      f = f + a

  return a + b + c + d + e + f

print("${run(10)}")
"#,
    )
    .unwrap();
    let build = || {
        let out = lin_cmd()
            .args(["build", source.to_str().unwrap(), "-o", binary.to_str().unwrap()])
            .env("LIN_EMIT_IR", "1")
            .env("LIN_NO_OPT", "1")
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        fs::read_to_string(&ir).expect("LLVM IR .ll not emitted")
    };
    let first = build();
    for _ in 0..5 {
        let next = build();
        let differing = first.lines().zip(next.lines()).find(|(a, b)| a != b);
        assert!(first == next, "two builds emitted different IR, first at {differing:?}");
    }
    for file in [source, binary, ir] {
        let _ = fs::remove_file(file);
    }
}

/// Two builds whose output names differ only after a dot share no file, and a build leaves nothing of its
/// own behind, whether it succeeds or not.
#[test]
fn test_builds_beside_each_other_share_no_file() {
    let dir = scratch("builds_beside");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for name in ["a", "b"] {
        let src = format!("import {{ print }} from \"std/io\"\nprint(\"program {name}\")\n");
        fs::write(dir.join(format!("{name}.lin")), src).unwrap();
    }
    fs::write(dir.join("x.o"), "not ours").unwrap();
    let build = |source: &str, output: &str| {
        lin_cmd()
            .args(["build", source, "-o", output])
            .env("LIN_EMIT_IR", "1")
            .current_dir(&dir)
            .spawn()
            .unwrap()
    };
    let says = |output: &str| {
        let out = Command::new(dir.join(output)).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let names = || {
        let mut names: Vec<String> =
            fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.retain(|n| n != ".lin-cache");
        names.sort();
        names
    };
    let expected = ["a.lin", "b.lin", "x.a", "x.a.ll", "x.b", "x.b.ll", "x.o"];
    for _ in 0..6 {
        let mut a = build("a.lin", "x.a");
        let mut b = build("b.lin", "x.b");
        assert!(a.wait().unwrap().success());
        assert!(b.wait().unwrap().success());
        assert_eq!(says("x.a"), "program a\n");
        assert_eq!(says("x.b"), "program b\n");
        assert_eq!(names(), expected);
    }
    assert_eq!(fs::read_to_string(dir.join("x.o")).unwrap(), "not ours");

    let first = fs::read(dir.join("x.a")).unwrap();
    assert!(build("a.lin", "x.a").wait().unwrap().success());
    assert!(fs::read(dir.join("x.a")).unwrap() == first, "the same build gave a different binary");

    let src = "import foreign \"/nonexistent/libnone.so\"\n  val none: () => Int32\nimport { print } from \"std/io\"\nprint(\"${none()}\")\n";
    fs::write(dir.join("a.lin"), src).unwrap();
    assert!(!build("a.lin", "y.a").wait().unwrap().success());
    assert!(!names().iter().any(|n| n.starts_with("y.a") && n.ends_with(".o")), "{:?}", names());
    fs::remove_dir_all(&dir).ok();
}

/// A program calling `half` from a shared library and `twice` from a static one, each in its own
/// folder under `dir`; `missing` also declares a symbol neither has.
#[cfg(target_os = "linux")]
fn write_foreign_link_program(dir: &std::path::Path, missing: bool) -> std::path::PathBuf {
    fs::create_dir_all(dir.join("shared")).unwrap();
    fs::create_dir_all(dir.join("static")).unwrap();
    fs::write(dir.join("shared/half.c"), "int half(int x) { return x / 2; }\n").unwrap();
    fs::write(dir.join("static/twice.c"), "int twice(int x) { return x * 2; }\n").unwrap();
    let cc = |args: &[&str]| assert!(Command::new("cc").args(args).current_dir(dir).status().unwrap().success());
    cc(&["-shared", "-fPIC", "shared/half.c", "-o", "shared/libhalf.so"]);
    cc(&["-c", "static/twice.c", "-o", "static/twice.o"]);
    assert!(Command::new("ar").args(["rcs", "static/libtwice.a", "static/twice.o"]).current_dir(dir).status().unwrap().success());
    let absent = if missing { "  val absent: (Int32) => Int32\n" } else { "" };
    let call = if missing { "print(toString(absent(1)))\n" } else { "" };
    let src = dir.join("main.lin");
    fs::write(
        &src,
        format!(
            "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\n\
import foreign \"shared/libhalf.so\"\n  val half: (Int32) => Int32\n\
import foreign \"static/libtwice.a\"\n  val twice: (Int32) => Int32\n{absent}\
print(toString(half(twice(21))))\n{call}"
        ),
    )
    .unwrap();
    src
}

#[cfg(target_os = "linux")]
fn build_foreign_link_program(src: &std::path::Path, envs: &[(&str, &std::ffi::OsStr)]) -> std::process::Output {
    let mut cmd = lin_cmd();
    cmd.args(["build", src.to_str().unwrap(), "-o", src.with_extension("bin").to_str().unwrap()])
        .env_remove("LIN_LINKER")
        .env_remove("LIN_SANITIZE")
        .env("LIN_BUILD_CACHE", "0")
        .envs(envs.iter().copied());
    cmd.output().unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn test_a_cc_link_uses_lld_when_installed() {
    if super::lld::lld_for_this_host().is_none() {
        return;
    }
    let dir = scratch("cc_link_lld");
    let src = write_foreign_link_program(&dir, false);
    let verbose = ("LIN_LINK_VERBOSE", std::ffi::OsStr::new("1"));
    for (linker, uses_lld) in [("auto", true), ("system", false)] {
        let out = build_foreign_link_program(&src, &[verbose, ("LIN_LINKER", linker.as_ref())]);
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{log}");
        assert_eq!(log.contains("-fuse-ld=lld"), uses_lld, "{linker}: {log}");
        let run = Command::new(src.with_extension("bin")).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&run.stdout), "21\n", "{linker}");
    }
    let _ = fs::remove_dir_all(dir);
}

#[cfg(target_os = "linux")]
#[test]
fn test_a_link_lld_fails_is_made_with_the_system_linker() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("cc_link_broken_lld");
    let src = write_foreign_link_program(&dir, false);
    let broken = dir.join("broken");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join("ld.lld"), "#!/bin/sh\ntouch \"$0.ran\"\necho the-fake-linker-spoke >&2\nexit 1\n").unwrap();
    fs::set_permissions(broken.join("ld.lld"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(broken.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();
    let out = build_foreign_link_program(&src, &[("PATH", &path)]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(broken.join("ld.lld.ran").exists(), "lld was not tried");
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(!log.contains("the-fake-linker-spoke"), "{log}");
    let run = Command::new(src.with_extension("bin")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "21\n");
    let _ = fs::remove_dir_all(dir);
}

#[cfg(target_os = "linux")]
#[test]
fn test_a_missing_foreign_symbol_is_reported_as_the_system_linker_reports_it() {
    let dir = scratch("cc_link_missing_symbol");
    let src = write_foreign_link_program(&dir, true);
    // The object file's name holds the compiler's process id.
    let report = |linker: &str| {
        let out = build_foreign_link_program(&src, &[("LIN_LINKER", linker.as_ref())]);
        assert!(!out.status.success());
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        text.split_whitespace().filter(|w| !w.contains(".o:") && !w.contains(".o)")).collect::<Vec<_>>().join(" ")
    };
    let system = report("system");
    assert!(system.contains("absent"), "{system}");
    assert_eq!(report("auto"), system);
    let _ = fs::remove_dir_all(dir);
}

/// The check in front of a module value is small enough to inline with the function around it: the
/// initialiser itself stays in a function of its own.
#[test]
fn test_a_module_value_initialiser_is_kept_out_of_its_readers() {
    let dir = scratch("once_guard_ir");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("b.lin"),
        r#"val SHIFT: Int32 = 1 << 4
export val scaled = (xs: Int32[], i: Int32): Int32 => (xs[i] + SHIFT) >> 2
"#,
    )
    .unwrap();
    fs::write(
        dir.join("main.lin"),
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, reduce } from "std/iter"
import { scaled } from "./b"
val xs = range(0, 100).map(i => i)
print(toString(range(0, 100).reduce(0, (t, i) => t + scaled(xs, i))))
"#,
    )
    .unwrap();
    let bin = dir.join("m.out");
    let built = lin_cmd()
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env_remove("LIN_SANITIZE")
        .env_remove("LIN_NO_OPT")
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let out = Command::new(&bin).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1600\n");
    let ir = fs::read_to_string(dir.join("m.out.ll")).unwrap();
    let mut function = "";
    for line in ir.lines() {
        if line.starts_with("define") {
            function = line;
        }
        assert!(!line.contains("call i32 @lin_entry_begin") || function.contains("__once"), "initialiser inlined into {function}");
        assert!(!(line.contains("call ") && line.contains("_scaled(")), "not inlined: {line}");
    }
}

/// `lin` turns huge pages off for its own allocator (`src/alloc.rs`); what it runs must not inherit that.
#[cfg(target_os = "linux")]
#[test]
fn test_a_program_run_by_lin_keeps_the_huge_page_setting() {
    let own = |status: &str| status.lines().find(|l| l.starts_with("THP_enabled")).map(str::to_string);
    let Some(expected) = own(&std::fs::read_to_string("/proc/self/status").unwrap()) else {
        return;
    };
    let source = r#"import { print } from "std/io"
import { readFile } from "std/fs"
import { split, startsWith } from "std/string"
import { filter, for } from "std/iter"
val status = readFile("/proc/self/status")
if status is Error then
  print(status["message"])
else
  status.split("\n").filter(l => l.startsWith("THP_enabled")).for(l => print(l))
"#;
    let dir = std::env::temp_dir().join(format!("lin_huge_page_setting_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.lin"), source).unwrap();
    let out = lin_cmd().current_dir(&dir).args(["run", "main.lin"]).output().expect("run lin");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), expected, "{}", String::from_utf8_lossy(&out.stderr));
}

/// `lin args` in `dir`, killed and failed if it has not finished after a minute.
#[cfg(unix)]
fn lin_in(dir: &std::path::Path, args: &[&str]) -> (bool, String) {
    let (stdout, stderr) = (dir.join("stdout"), dir.join("stderr"));
    let mut child = lin_cmd()
        .current_dir(dir)
        .args(args)
        .stdout(std::fs::File::create(&stdout).unwrap())
        .stderr(std::fs::File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("lin {args:?} did not finish");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let out = std::fs::read_to_string(&stdout).unwrap() + &std::fs::read_to_string(&stderr).unwrap();
    (status.success(), out)
}

#[cfg(unix)]
const PASSING_TEST: &str = r#"import { expect, toBe, test, suite, run } from "std/test"
run(suite("s", [test("t", () => return [expect(1).toBe(1)])]))
"#;

/// The test files `output` says passed, by name: they are reported as they finish.
#[cfg(unix)]
fn tested(output: &str) -> Vec<String> {
    let mut names: Vec<String> = output
        .lines()
        .filter_map(|line| line.strip_prefix("PASS  "))
        .map(|rest| rest.split_whitespace().next().unwrap().to_string())
        .collect();
    names.sort();
    names
}

#[cfg(unix)]
#[test]
fn test_walking_packages_which_link_back_to_their_folder_ends() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::create_dir_all(dir.join("tree/src")).unwrap();
    for package in ["a", "b"] {
        let package = dir.join("tree/lin_modules").join(package);
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("own.test.lin"), PASSING_TEST).unwrap();
        symlink("..", package.join("lin_modules")).unwrap();
    }
    // Sorts before `src`, and leads to it.
    symlink("src", dir.join("tree/alias")).unwrap();
    symlink("x.test.lin", dir.join("tree/src/again.test.lin")).unwrap();
    std::fs::write(dir.join("tree/src/x.test.lin"), PASSING_TEST).unwrap();
    std::fs::create_dir(dir.join("tree/.lin-cache")).unwrap();
    let expected = ["lin_modules/a/own.test.lin", "lin_modules/b/own.test.lin", "src/x.test.lin"];
    let from_here: Vec<String> = expected.iter().map(|path| format!("./{path}")).collect();

    let (ok, out) = lin_in(&dir.join("tree"), &["test", "."]);
    assert!(ok, "{out}");
    assert_eq!(tested(&out), from_here, "{out}");
    let (ok, out) = lin_in(&dir.join("tree"), &["test", "**/*.test.lin"]);
    assert!(ok, "{out}");
    assert_eq!(tested(&out), expected, "{out}");
    for args in [["fmt", "--check", "."], ["migrate-return", "--check", "."]] {
        let (ok, out) = lin_in(&dir.join("tree"), &args);
        assert!(ok, "{out}");
    }
    let (ok, out) = lin_in(&dir.join("tree"), &["clean"]);
    assert!(ok, "{out}");
    assert!(!dir.join("tree/.lin-cache").exists(), "{out}");
}

#[cfg(unix)]
#[test]
fn test_tests_in_a_linked_folder_outside_the_tree_are_run() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::create_dir_all(dir.join("tree")).unwrap();
    std::fs::create_dir_all(dir.join("outside/deeper")).unwrap();
    std::fs::write(dir.join("outside/deeper/far.test.lin"), PASSING_TEST).unwrap();
    symlink("../outside", dir.join("tree/linked")).unwrap();
    symlink("../outside", dir.join("tree/twice")).unwrap();
    for args in [&["test", "tree"][..], &["test", "tree/**/*.test.lin"]] {
        let (ok, out) = lin_in(dir, args);
        assert!(ok, "{out}");
        assert_eq!(tested(&out), ["tree/linked/deeper/far.test.lin"], "{out}");
    }
}

/// A program large enough to be emitted as several objects. It runs a fault in an `async` thunk, which
/// unwinds through frames of the parts, and with `foreign` calls into a static library.
#[cfg(target_os = "linux")]
fn write_split_program(dir: &std::path::Path, foreign: bool) -> std::path::PathBuf {
    const FUNCTIONS: usize = 60;
    let mut source = String::from(
        "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\n\
import { range, map, filter, reduce } from \"std/iter\"\nimport { async, await } from \"std/async\"\n",
    );
    if foreign {
        fs::write(dir.join("twice.c"), "int twice(int x) { return x * 2; }\n").unwrap();
        let cc = |program: &str, args: &[&str]| {
            assert!(Command::new(program).args(args).current_dir(dir).status().unwrap().success());
        };
        cc("cc", &["-c", "twice.c", "-o", "twice.o"]);
        cc("ar", &["rcs", "libtwice.a", "twice.o"]);
        source.push_str("import foreign \"libtwice.a\"\n  val twice: (Int32) => Int32\n");
    } else {
        source.push_str("val twice = (x: Int32) => x * 2\n");
    }
    source.push_str("val table = [10, 20, 30]\n");
    for i in 0..FUNCTIONS {
        source.push_str(&format!(
            "val f{i} = (n: Int32) =>\n  val xs = range(0, n).map(k => k * {i}).filter(k => k % 3 != 1)\n  \
return \"f{i}: ${{toString(xs.reduce(table[{i} % 3], (a, b) => a + b))}}\"\n"
        ));
    }
    for i in 0..FUNCTIONS {
        source.push_str(&format!("print(f{i}(twice(7)))\n"));
    }
    source.push_str(
        "val at = (i: Int32) =>\n  val held = [\"${toString(i)} held\"]\n  val x = table[i]\n  \
return \"${held[0]} ${toString(x)}\"\n\
val show = (i: Int32) =>\n  val r = await(async(() => at(i)))\n  match r\n    is Error => print(\"fault\")\n    \
else => print(r)\nshow(1)\nshow(9)\n",
    );
    let path = dir.join("main.lin");
    fs::write(&path, source).unwrap();
    path
}

#[cfg(target_os = "linux")]
#[test]
fn test_a_large_program_emitted_in_parts_behaves_as_one_object() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    write_split_program(dir, true);
    let build = |output: &str, parts: Option<&str>, one_core: bool| {
        let lin = lin_cmd();
        let mut cmd = if one_core {
            let mut pinned = Command::new("taskset");
            pinned.args(["-c", &first_allowed_core()]).arg(lin.get_program());
            pinned.envs(lin.get_envs().filter_map(|(k, v)| Some((k, v?))));
            pinned
        } else {
            lin
        };
        cmd.args(["build", "main.lin", "-o", output]).env("LIN_LINK_VERBOSE", "1").current_dir(dir);
        match parts {
            Some(n) => cmd.env("LIN_CODEGEN_PARTS", n),
            None => cmd.env_remove("LIN_CODEGEN_PARTS"),
        };
        let out = cmd.output().unwrap();
        let log = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{log}");
        let command = log.lines().find(|l| l.contains("main.lin") || l.contains(&format!("{output}."))).unwrap_or("");
        command.split_whitespace().filter(|w| w.trim_matches('"').ends_with(".o")).count()
    };
    let run = |output: &str| {
        let out = Command::new(dir.join(output)).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };

    let whole_objects = build("whole", Some("1"), false);
    let parts = build("split", None, false);
    let again = build("again", None, false);
    let pinned = build("pinned", None, true);

    // A sanitised build keeps one object.
    if std::env::var_os("LIN_SANITIZE").is_none() {
        assert!(parts > whole_objects, "the program was not split: {parts} objects against {whole_objects}");
    }
    assert_eq!((parts, parts), (again, pinned));
    let printed = run("whole");
    assert!(printed.ends_with("1 held 20\nfault\n"), "{printed}");
    assert_eq!(run("split"), printed);
    let split = fs::read(dir.join("split")).unwrap();
    assert!(fs::read(dir.join("again")).unwrap() == split, "the same build gave a different binary");
    assert!(fs::read(dir.join("pinned")).unwrap() == split, "the number of cores changed the binary");

    let exported = Command::new("nm").args(["-g", "--defined-only", "split"]).current_dir(dir).output().unwrap();
    let exported = String::from_utf8_lossy(&exported.stdout);
    assert!(exported.contains("main") && !exported.contains(".lin_local"), "{exported}");
    let left: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with("split.") || n.starts_with("whole."))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn bundled_toolchain_links_a_program_emitted_in_parts() {
    #[cfg(target_os = "linux")]
    {
        let Some(tc) = bundled_toolchain_dir() else { return };
        let temp = tempfile::tempdir().unwrap();
        let main = write_split_program(temp.path(), false);
        assert_bundled_matches_system(&tc, &main, "emitted_in_parts", true);
    }
}

/// A core this process may run on, as `taskset -c` names it.
#[cfg(target_os = "linux")]
fn first_allowed_core() -> String {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let list = status.lines().find_map(|l| l.strip_prefix("Cpus_allowed_list:")).unwrap();
    list.trim().split([',', '-']).next().unwrap().to_string()
}

// Whether a function returns a box or a pair is passed up a chain of callers one function at a time,
// which must not mean looking at the whole program once per link.
#[test]
fn test_compile_time_is_near_linear_in_a_chain_of_union_returns() {
    let n = 2000;
    let mut src = String::from(
        "import { print } from \"std/io\"\ntype A = { \"id\": Int32 }\ntype F = { \"code\": Int32 }\nval m: { String: A | F } = { \"k\": { \"id\": 7 } }\n\
         val f0 = (i: Int32): A | F =>\n  val v = m[\"k\"]\n  if v == null then return { \"code\": i }\n  return v\n",
    );
    for i in 1..n {
        src.push_str(&format!("val f{i} = (i: Int32): A | F =>\n  if i == {i} then return {{ \"code\": i }}\n  return f{}(i + 1)\n", i - 1));
    }
    src.push_str(&format!("print(f{}(5000))\n", n - 1));
    let (out, elapsed) = build_and_run_within(&src, "unionchain", 120);
    assert_eq!(out, "{\"id\": 7}");
    eprintln!("a chain of {n} union returns compiled in {elapsed:?}");
}

/// Every way an unsigned integer reaches a float slot reads it as unsigned; signed ones are controls.
#[test]
fn test_integers_widen_to_floats_by_their_signedness() {
    // Each body is given `u: {T}` and `flag: Boolean` (true), and shows a `{F}`.
    let routes = [
        "val x: {F} = u\n  show(x)",
        "var x: {F} = 0.0\n  x = u\n  show(x)",
        "val g = (a: {F}): {F} => a\n  show(g(u))",
        "val g = (a: {T}): {F} => a\n  show(g(u))",
        "val x: {F} = if flag then u else 1.0\n  show(x)",
        "val x: {F} = match u\n    is {T} => u\n    else => 0.0\n  show(x)",
        "val x: {F}[] = [u, 1.5]\n  show(x[0])",
        "val x: {F}[] = []\n  push(x, u)\n  show(x[0])",
        "val x: {F}[] = [0.0]\n  x[0] = u\n  show(x[0])",
        "val x: Rec = { \"f\": u }\n  show(x[\"f\"])",
        "val x: { String: Rec } = {}\n  x[\"k\"] = { \"f\": u }\n  show((x[\"k\"] ?? { \"f\": 0.0 })[\"f\"])",
        "val x: { String: {F} } = { \"k\": u }\n  show(x[\"k\"] ?? 0.0)",
        "val x: {F} | Null = u\n  show(x ?? 0.0)",
        "val o: {T} | Null = if flag then u else null\n  val x: {F} | Null = o\n  show(x ?? 0.0)",
        "val o: {T} | Null = if flag then u else null\n  if o != null then\n    val x: {F} = o\n    show(x)",
        "val o: {F} | Null = if !flag then 1.0 else null\n  val x: {F} = o ?? u\n  show(x)",
        "val x: {F}[] = same(0.0, u)\n  show(x[1])",
        "val x = [u].map((a: {T}): {F} => a)\n  show(x[0])",
        "val x: {F}[] = [u]\n  val s = shared(x)\n  show(s.get()[0])",
        "val p = async((): {F} => u)\n  val r = await(p)\n  if r is {F} then show(r)",
    ];
    let values: [(&str, u64); 5] = [
        ("UInt8", 200),
        ("UInt16", 60000),
        ("UInt32", 4000000000),
        ("UInt64", u64::MAX),
        ("UInt64", (1 << 53) + 1),
    ];
    let signed: [(&str, i64); 4] = [("Int8", -5), ("Int16", -30000), ("Int32", -2000000000), ("Int64", -9000000000000000001)];
    let mut source = String::from(
        "import { print } from \"std/io\"\nimport { push } from \"std/array\"\nimport { map } from \"std/iter\"\nimport { shared, get, async, await } from \"std/async\"\n\
         val same = <T>(a: T, b: T): T[] => [a, b]\n",
    );
    let mut calls = 0;
    let all = values
        .iter()
        .map(|&(ty, v)| (ty, format!("{v}{}", ty.replace("UInt", "u")), v as f64, v as f32))
        .chain(signed.iter().map(|&(ty, v)| (ty, format!("{v}{}", ty.replace("Int", "i")), v as f64, v as f32)));
    for (n, (ty, literal, wide, narrow)) in all.enumerate() {
        for (float, want) in [("Float64", format!("{wide:.1}")), ("Float32", format!("{:.1}f32", narrow as f64))] {
            let tag = format!("{n}{float}");
            source += &format!("type Rec{tag} = {{ \"f\": {float} }}\nval show{tag} = (x: {float}): Null =>\n  print(if x == {want} then \"ok\" else \"{ty} to {float}: ${{x}}\")\n");
            for (i, body) in routes.iter().enumerate() {
                // A generic `T` and `??` take a `Float64` literal beside them.
                if float == "Float32" && (body.contains("same(0.0") || body.contains("?? u")) {
                    continue;
                }
                let body = body.replace("{T}", ty).replace("{F}", float).replace("Rec", &format!("Rec{tag}")).replace("show(", &format!("show{tag}("));
                source += &format!("val r{tag}_{i} = (u: {ty}, flag: Boolean): Null =>\n  {body}\n  return null\nr{tag}_{i}({literal}, true)\n");
                calls += 1;
            }
        }
    }
    // A number returned as one union and passed on as another is read by its tag.
    source += "val big = (): UInt64 | Error =>\n  if true then\n    return 18446744073709551615u64\n  return { \"type\": \"error\", \"message\": \"no\" }\nval widened = (): Float64 | Error =>\n  val r = big()\n  return r\nval w = widened()\nif w is Float64 then print(if w == 18446744073709551616.0 then \"ok\" else \"union: ${w}\") else print(\"union: not a float\")\n";
    let out = run(&source);
    assert_eq!(out.len(), calls + 1);
    assert_eq!(out.iter().filter(|line| *line != "ok").collect::<Vec<_>>(), Vec::<&String>::new());
}

/// A number entering a union without its type is held as the member it widens to, by every route: a
/// bare number, and one already in another union.
#[test]
fn test_numbers_entering_a_union_are_converted_to_its_member() {
    // Each body is given `u: {S}`, `flag: Boolean` (true) and shows a `{U}`, a union holding `{T}`.
    let routes = [
        "val x: {U} = u\n  show(x)",
        "var x: {U} = \"s\"\n  x = u\n  show(x)",
        "val g = (a: {U}): {U} => a\n  show(g(u))",
        "val g = (n: Int32, a: {U} = u): {U} => a\n  show(g(1))",
        "val g = (a: {S}): {U} => a\n  show(g(u))",
        "val g = (a: {S}): {U} =>\n    val y = a\n    return y\n  show(g(u))",
        "val x: {U} = if flag then u else \"s\"\n  show(x)",
        "val x: {U} = match u\n    is {S} => u\n    else => \"s\"\n  show(x)",
        "val x: ({U})[] = [u, \"s\"]\n  show(x[0])",
        "val x: ({U})[] = []\n  push(x, u)\n  show(x[0])",
        "val x: ({U})[] = [\"s\"]\n  x[0] = u\n  show(x[0])",
        "val x: Rec = { \"f\": u }\n  show(x[\"f\"])",
        "val x: Rec = { \"f\": \"s\" }\n  x[\"f\"] = u\n  show(x[\"f\"])",
        "val x: Rec = { \"f\": u }\n  val y: Rec = { ...x }\n  show(y[\"f\"])",
        "val x: { String: Rec } = {}\n  x[\"k\"] = { \"f\": u }\n  show((x[\"k\"] ?? { \"f\": \"s\" })[\"f\"])",
        "val x: { String: {U} } = { \"k\": u }\n  show(x[\"k\"] ?? \"s\")",
        "val x: { String: {U} } = {}\n  x[\"k\"] = u\n  show(x[\"k\"] ?? \"s\")",
        "val o: {S} | Null = if flag then u else null\n  val x: {U} = o ?? \"s\"\n  show(x)",
        "val x: Rec = { \"f\": u }\n  val { \"f\": a } = x\n  show(a)",
        "val x: ({U})[] = [u]\n  val [a] = x\n  show(a)",
        "val x = [u].map((a: {S}): {U} => a)\n  show(x[0])",
        "val x: ({U})[] = [u]\n  val s = shared(x)\n  show(s.get()[0])",
        "val p = async((): {U} => u)\n  val r = await(p)\n  if r is {T} then show(r)",
        "val g = (): {U} => u\n  show(g())",
        "val o: {S} | Boolean = if flag then u else false\n  val x: {U} | Boolean = o\n  match x\n    is Boolean => print(\"boolean\")\n    else => show(x)",
        "val o: {S} | Boolean = if flag then u else false\n  val g = (a: {U} | Boolean): Null =>\n    match a\n      is Boolean => print(\"boolean\")\n      else => show(a)\n  g(o)",
        "val o: {S} | Boolean = if flag then u else false\n  val xs: ({U} | Boolean)[] = []\n  push(xs, o)\n  val x = xs[0]\n  match x\n    is Boolean => print(\"boolean\")\n    else => show(x)",
    ];
    // Source type, its literal, the union, the member it is held as, and the value shown.
    let cases = [
        ("Int32", "7", "Float64 | String", "Float64", "7.0"),
        ("Int32", "-7", "Int64 | String", "Int64", "-7"),
        ("Int64", "9i64", "Float64 | String", "Float64", "9.0"),
        ("UInt64", "18446744073709551615u64", "Float64 | String", "Float64", "18446744073709552000"),
        ("UInt32", "4000000000u32", "Int64 | String", "Int64", "4000000000"),
        ("UInt8", "200u8", "Int64 | String", "Int64", "200"),
        ("Int8", "-5i8", "Float32 | String", "Float32", "-5.0"),
        ("Float32", "1.5f32", "Float64 | String", "Float64", "1.5"),
        // The narrowest integer member, before a float one.
        ("Int32", "7", "Float64 | Int64 | String", "Int64", "7"),
        ("Int32", "7", "Float32 | Float64 | String", "Float64", "7.0"),
    ];
    let mut source = String::from(
        "import { print } from \"std/io\"\nimport { push } from \"std/array\"\nimport { map } from \"std/iter\"\nimport { shared, get, async, await } from \"std/async\"\n",
    );
    let mut calls = 0;
    for (n, (from, literal, union, member, shown)) in cases.iter().enumerate() {
        source += &format!(
            "type Rec{n} = {{ \"f\": {union} }}\nval show{n} = (x: {union}): Null =>\n  match x\n    is {member} => print(if x.toString() == \"{shown}\" then \"ok\" else \"case {n}: ${{x}}\")\n    else => print(\"case {n}: not a {member}\")\n"
        );
        for (i, body) in routes.iter().enumerate() {
            let body = body.replace("{S}", from).replace("{U}", union).replace("{T}", member).replace("Rec", &format!("Rec{n}")).replace("show(", &format!("show{n}("));
            source += &format!("val r{n}_{i} = (u: {from}, flag: Boolean): Null =>\n  {body}\n  return null\nr{n}_{i}({literal}, true)\n");
            calls += 1;
        }
    }
    source = source.replace("import { print } from \"std/io\"\n", "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\n");
    let out = run(&source);
    assert_eq!(out.iter().filter(|line| *line != "ok").collect::<std::collections::BTreeSet<_>>(), Default::default());
    assert_eq!(out.len(), calls);
}

/// Every number type held in one union entering every union with one number member it widens to
/// (the box of a small unsigned number carries the `Int64` tag).
#[test]
fn test_every_number_in_a_union_is_converted_for_another() {
    let types = ["Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64", "Float32", "Float64"];
    let widens = |from: &str, to: &str| {
        let parts = |t: &str| (t.starts_with("Float"), t.starts_with("UInt"), t.trim_start_matches(|c: char| c.is_alphabetic()).parse::<u32>().unwrap());
        let ((from_float, from_unsigned, from_bits), (to_float, to_unsigned, to_bits)) = (parts(from), parts(to));
        match (from_float, to_float) {
            (true, true) => to_bits >= from_bits,
            (false, true) => true,
            (true, false) => false,
            (false, false) if from_unsigned == to_unsigned => to_bits >= from_bits,
            (false, false) => from_unsigned && to_bits > from_bits,
        }
    };
    let mut source = String::from("import { print } from \"std/io\"\n");
    let mut calls = 0;
    for from in types {
        for to in types.into_iter().filter(|&to| widens(from, to)) {
            for other in ["String", "Null"] {
                let name = format!("f{from}_{to}_{other}");
                source += &format!(
                    "val {name} = (x: {from}): Null =>\n  val o: {from} | {other} = x\n  val w: {to} | {other} = o\n  val g = (q: {from} | {other}): {to} | {other} => q\n  print(if w is {to} && g(o) is {to} && w == x && g(x) == x then \"ok\" else \"{from} to {to} beside {other}: ${{w}}\")\n{name}(7)\n"
                );
                calls += 1;
            }
        }
    }
    let out = run(&source);
    assert_eq!(out.iter().filter(|line| *line != "ok").collect::<Vec<_>>(), Vec::<&String>::new());
    assert_eq!(out.len(), calls);
}

/// A number keeps no type of its own wherever a value of one type is used as a union: in a binding, a
/// returned or passed value, a closure over it, and each branch of a choice written there.
#[test]
fn test_numbers_are_converted_wherever_a_union_takes_them() {
    // Each body is given `w: {N}`, `o: {N} | String` holding the same number, `flag` (true) and `i` (1).
    let routes = [
        "val x: U = o\n  show(x)",
        "val x: U = if flag then o else \"s\"\n  show(x)",
        "val x: U = if flag then w else \"s\"\n  show(x)",
        "val x: U = match i\n    is 1 => w\n    else => \"s\"\n  show(x)",
        "val x: Float64 | Null = if flag then w else null\n  show(x ?? \"s\")",
        "val f = (): U => o\n  show(f())",
        "val f = (): U => if flag then w else \"s\"\n  show(f())",
        "val f = (): U =>\n    if flag then return o\n    return \"s\"\n  show(f())",
        "val f = (n: Int32): U => o\n  show(f(1))",
        "val g: () => U = () => o\n  show(g())",
        "show(call(() => o))",
        "show([1].map((n: Int32): U => o)[0])",
        "show([1].reduce(keep(\"s\"), (a: U, n: Int32): U => o))",
        "val p = async((): U => o)\n  val r = await(p)\n  if r is Error then print(\"error\") else show(r)",
        "val n: Float64 | String | Null = if !flag then \"s\" else null\n  val x: U = n ?? o\n  show(x)",
        "val x = [keep(\"s\"), o]\n  show(x[1])",
        "var x: U = \"s\"\n  x = if flag then w else \"s\"\n  show(x)",
        "show(keep(if flag then w else \"s\"))",
        "val x: U[] = []\n  push(x, o)\n  show(x[0])",
        "show([o].map(keep)[0])",
        "show([o].map((u: U) => u)[0])",
        "val f: (U) => U = keep\n  show(f(o))",
    ];
    let numbers = [("Int32", "7i32"), ("UInt8", "7u8"), ("Int64", "7i64"), ("Float32", "7.0f32")];
    let mut source = String::from(
        "import { print } from \"std/io\"\nimport { map, reduce } from \"std/iter\"\nimport { push } from \"std/array\"\nimport { async, await } from \"std/async\"\n\
         type U = Float64 | String\nval keep = (u: U): U => u\nval call = (f: () => U): U => f()\n\
         val show = (x: U | Null): Null =>\n  print(if x is Float64 then \"ok\" else \"not a float: ${x}\")\n",
    );
    for (n, (ty, literal)) in numbers.iter().enumerate() {
        for (i, body) in routes.iter().enumerate() {
            source += &format!("val r{n}_{i} = (w: {ty}, o: {ty} | String, flag: Boolean, i: Int32): Null =>\n  {body}\n  return null\nr{n}_{i}({literal}, {literal}, true, 1)\n");
        }
    }
    let out = run(&source);
    assert_eq!(out.len(), numbers.len() * routes.len());
    assert_eq!(out.iter().enumerate().filter(|(_, line)| *line != "ok").collect::<Vec<_>>(), Vec::<(usize, &String)>::new());
}

/// Choices whose union the program does not write keep each branch's number as it is, also on the
/// way into `AnyVal`.
#[test]
fn test_numbers_at_an_inferred_join_keep_their_type() {
    let source = r#"import { print } from "std/io"
import { toJson } from "std/json"
val c1 = (i: Int32): AnyVal => if i == 1 then 7 else if i == 2 then 2.5 else "str"
val c2 = (i: Int32): AnyVal => if i == 1 then 7 else 2.5
val c3 = (i: Int32): AnyVal => if i == 1 then 7 else if i == 2 then 2.5 else null
val c4 = (i: Int32): AnyVal => if i == 0 then "str" else if i == 1 then 7 else 2.5
val c5 = (i: Int32): AnyVal => match i
  is 1 => 7
  is 2 => 2.5
  else => "str"
val c6 = (i: Int32): AnyVal =>
  if i == 1 then return 7
  if i == 2 then return 2.5
  return "str"
val c7 = (i: Int32) => if i == 1 then 7 else if i == 2 then 2.5 else "str"
val c8 = (i: Int32) =>
  if i == 1 then return 7
  if i == 2 then return 2.5
  return "str"
print("anyval chain ${toJson(c1(1))} ${c1(1) is Int32}")
print("anyval two ${toJson(c2(1))} ${c2(1) is Int32}")
print("anyval null ${toJson(c3(1))} ${c3(1) is Int32}")
print("anyval last ${toJson(c4(1))} ${c4(1) is Int32}")
print("anyval match ${toJson(c5(1))} ${c5(1) is Int32}")
print("anyval returns ${toJson(c6(1))} ${c6(1) is Int32}")
val i = 1
val r: AnyVal = { "x": if i == 1 then 7 else if i == 2 then 2.5 else "str" }
print("anyval field ${toJson(r)}")
val v = if i == 1 then 7 else if i == 2 then 2.5 else "str"
print("inferred ${v} ${v is Float64}")
print("inferred fn ${c7(1)} ${c8(1)}")
print("text ${if i == 1 then 7 else if i == 2 then 2.5 else "str"}")
val l = [if i == 1 then 7 else if i == 2 then 2.5 else "str"]
print("list ${l}")
val n: Int64 = 5000000000i64
val w = if i == 1 then 7 else if i == 2 then n else "str"
print("ints ${w} ${w is Int64}")
"#;
    assert_eq!(run(source), vec![
        r#"anyval chain 7 true"#,
        r#"anyval two 7.0 false"#,
        r#"anyval null 7 true"#,
        r#"anyval last 7.0 false"#,
        r#"anyval match 7 true"#,
        r#"anyval returns 7 true"#,
        r#"anyval field {"x":7}"#,
        r#"inferred 7 false"#,
        r#"inferred fn 7 7"#,
        r#"text 7"#,
        r#"list [7]"#,
        r#"ints 7 false"#,
    ]);
}

/// `if a <= b && a <= c then a else <min of b and c>` is rewritten as two choices between two values;
/// every spelling gives the smallest (or largest) of the three, ties and signs included.
#[test]
fn test_minimum_and_maximum_of_three_written_as_a_chain() {
    let src = r#"import { print } from "std/io"
import { range, for, map } from "std/iter"

val low = (a: Int32, b: Int32, c: Int32): Int32 => if a <= b && a <= c then a else if b <= c then b else c
val low2 = (a: Int32, b: Int32, c: Int32): Int32 => if b > a && c >= a then a else if c < b then c else b
val high = (a: Int32, b: Int32, c: Int32): Int32 => if a >= b && c < a then a else if b >= c then b else c
val unsigned = (a: UInt32, b: UInt32, c: UInt32): UInt32 => if a < b && a < c then a else if b < c then b else c
val four = (a: Int64, b: Int64, c: Int64, d: Int64): Int64 =>
  return if a <= b && a <= c then a else if b <= d && b <= c then b else if c <= d then c else d
val mixed = (a: Int32, b: Int32, c: Int32): Int32 => if a <= b && a >= c then a else if b <= c then b else c

val values = [-2147483648, -7, -1, 0, 1, 7, 2147483647]
var wrong = 0
values.for(a => values.for(b => values.for(c =>
  val least = if a < b then (if a < c then a else c) else (if b < c then b else c)
  val most = if a > b then (if a > c then a else c) else (if b > c then b else c)
  if low(a, b, c) != least then wrong = wrong + 1
  if low2(a, b, c) != least then wrong = wrong + 1
  if high(a, b, c) != most then wrong = wrong + 1
  val x = a <= b
  val y = a >= c
  val model = if x && y then a else if b <= c then b else c
  if mixed(a, b, c) != model then wrong = wrong + 1
)))
val big: UInt32 = 4000000000
print("${wrong} ${unsigned(big, 1, 2)} ${unsigned(3, big, 2)} ${unsigned(1, 1, big)}")
print("${four(4i64, 3i64, 2i64, 1i64)} ${four(1i64, 2i64, 3i64, 4i64)} ${four(9i64, 5i64, 7i64, 6i64)}")
"#;
    let out = run(src);
    let expected = ["0 1 2 1", "1 1 5"];
    assert_eq!(out, expected);
    if let Some(sanitized) = run_asan_case(src, true, true) {
        assert_eq!(sanitized, expected);
    }
}

#[test]
fn test_bare_lambda_outside_an_argument_says_to_parenthesise_the_parameter() {
    let bare = "val over = (limit: Int32): (Int32) => Boolean => t => t > limit\n";
    let (ok, out) = check_source(bare);
    assert!(!ok && out.contains("`(t) => ...`"), "{out}");
    let (ok, out) = check_source(&bare.replace("t => t >", "(t) => t >"));
    assert!(ok, "{out}");
}

// Comparing a float with a list or a map panicked in code generation, or failed LLVM's verifier.
#[test]
fn test_equality_between_values_of_different_kinds_is_false() {
    let src = r#"import { print } from "std/io"
val m: { String: Int32 } = { "p": 1 }
val xs = [1]
val f = 2.5
val s = "a"
val r = { "a": 1 }
print("${f == m} ${m == f} ${f != m} ${f == xs} ${xs == f} ${s == m} ${m == s} ${s == xs} ${xs == s}")
print("${1 == r} ${r != 1} ${true == xs} ${xs == true} ${m == xs} ${xs == m} ${s == 1} ${1 == s}")
"#;
    assert_eq!(run(src), ["false false true false false false false false false", "false true false false false false false false"]);
}

// A signed operand against an unsigned one at least as wide was compared bit for bit (`-1i8 == 255u8`), and
// two integers of different types behind `AnyVal` were compared as `f64`. Every pair compares by value;
// an integer against a float still compares as floats (spec §21).
#[test]
fn test_numbers_of_every_pair_of_types_compare_by_value() {
    #[derive(Clone, Copy)]
    enum Value {
        Int(i128),
        Float(f64),
    }
    fn order(a: Value, b: Value) -> std::cmp::Ordering {
        let float = |v| match v {
            Value::Int(i) => i as f64,
            Value::Float(f) => f,
        };
        match (a, b) {
            (Value::Int(a), Value::Int(b)) => a.cmp(&b),
            _ => float(a).partial_cmp(&float(b)).unwrap(),
        }
    }
    let ints = |name: &'static str, lo: i128, hi: i128| {
        let mut values = vec![lo, hi, 0, 1];
        if lo < 0 {
            values.push(-1);
        }
        if hi > 1 << 53 {
            values.extend([1 << 53, (1 << 53) + 1]);
        }
        values.sort();
        values.dedup();
        (name, values.into_iter().map(Value::Int).collect::<Vec<_>>())
    };
    let floats = |name: &'static str, values: [f64; 5]| (name, values.into_iter().map(Value::Float).collect::<Vec<_>>());
    let types = [
        ints("Int8", i8::MIN.into(), i8::MAX.into()),
        ints("Int16", i16::MIN.into(), i16::MAX.into()),
        ints("Int32", i32::MIN.into(), i32::MAX.into()),
        ints("Int64", i64::MIN.into(), i64::MAX.into()),
        ints("UInt8", 0, u8::MAX.into()),
        ints("UInt16", 0, u16::MAX.into()),
        ints("UInt32", 0, u32::MAX.into()),
        ints("UInt64", 0, u64::MAX.into()),
        floats("Float32", [-1.0, 0.0, 1.0, 255.0, 16777216.0]),
        floats("Float64", [-1.0, 0.0, 1.0, 9007199254740992.0, 18446744073709551616.0]),
    ];
    let bits = ["==", "!=", "<", "<=", ">", ">="]
        .map(|op| format!("${{if a {op} b then 1 else 0}}"))
        .concat();
    let mut src = String::from("import { print } from \"std/io\"\nimport { map } from \"std/iter\"\nimport { join } from \"std/string\"\n");
    src += &format!("val any = (a: AnyVal, b: AnyVal) => \"{bits}\"\n");
    for (name, values) in &types {
        let literals: Vec<String> = values
            .iter()
            .map(|v| match v {
                Value::Int(i) => i.to_string(),
                Value::Float(f) => format!("{f:.1}"),
            })
            .collect();
        src += &format!("val of{name}: {name}[] = [{}]\n", literals.join(", "));
    }
    let mut expected = Vec::new();
    for (a, left) in &types {
        for (b, right) in &types {
            src += &format!("val typed{a}{b} = (a: {a}, b: {b}) => \"{bits}\"\n");
            src += &format!("val mixed{a}{b} = (a: {a}, b: AnyVal) => \"{bits}\"\n");
            src += &format!("val nullable{a}{b} = (a: {a} | Null, b: {b} | Null) => \"{bits}\"\n");
            src += &format!(
                "print(of{a}.map((a: {a}) => of{b}.map((b: {b}) => \"${{typed{a}{b}(a, b)}} ${{any(a, b)}} ${{mixed{a}{b}(a, b)}} ${{nullable{a}{b}(a, b)}}\").join(\",\")).join(\",\"))\n"
            );
            let row: Vec<String> = left
                .iter()
                .flat_map(|&x| {
                    right.iter().map(move |&y| {
                        let o = order(x, y);
                        let bits: String = [o.is_eq(), o.is_ne(), o.is_lt(), o.is_le(), o.is_gt(), o.is_ge()]
                            .map(|r| if r { '1' } else { '0' })
                            .iter()
                            .collect();
                        [bits.as_str(); 4].join(" ")
                    })
                })
                .collect();
            expected.push(row.join(","));
        }
    }
    assert_eq!(run(&src), expected);
}

// Lists were compared at the left list's element type, and integers held as `AnyVal` as `f64`.
#[test]
fn test_lists_and_records_of_different_number_types_compare_by_value() {
    let src = r#"import { print } from "std/io"
import { indexOf } from "std/array"
val n: Int64 = -1
val u: UInt64 = 18446744073709551615
val i8: Int8 = -1
val u8: UInt8 = 255
val a: Int64 = 9007199254740993
val b: UInt64 = 9007199254740992
val signed: Int64[] = [n]
val unsigned: UInt64[] = [u]
val small: Int8[] = [i8]
val bytes: UInt8[] = [u8]
val narrow: Int32[] = [1, 2]
val wide: Int64[] = [1, 2]
val floats: Float64[] = [1.0, 2.0]
val dynamic: AnyVal[] = [n]
val mixed: (Int64 | String)[] = [n]
print([signed == unsigned, small == bytes, narrow == wide, wide == narrow, floats == narrow, narrow == floats])
print([signed == dynamic, dynamic == signed, signed == mixed, mixed == signed, signed == [-1], unsigned == [-1]])
val x: AnyVal = [a]
val y: AnyVal = [b]
val p: AnyVal = { "v": a }
val q: AnyVal = { "v": b }
print([x == y, x != y, p == q])
val both: AnyVal = [a, b]
if both is AnyVal[] then print(indexOf(both, b))
val minusOne = (v: UInt64) => [v == -1, v != -1, v > -1, -1 < v]
print(minusOne(u))
val s8: Int8[] = [-1]
val s16: Int16[] = [255]
val w8: UInt8[] = [1]
val w16: UInt16[] = [257]
val s32: Int32[] = [-1]
print([s8 == s16, s16 == s8, w8 == w16, w16 == w8, s8 == s32, s32 == s8])
"#;
    let expected = [
        "[false, false, true, true, true, true]",
        "[true, true, true, true, true, false]",
        "[false, true, false]",
        "1",
        "[false, true, true, true]",
        "[false, false, false, false, true, true]",
    ];
    assert_eq!(run(src), expected);
    if let Some(sanitized) = run_asan_case(src, true, true) {
        assert_eq!(sanitized, expected);
    }
}

// A sanitiser has an allocator of its own, and reports this itself.
#[cfg(target_os = "linux")]
#[test]
fn test_running_out_of_memory_says_so() {
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let bin_path = compiled_ok(
        lin_cmd(),
        r#"import { print } from "std/io"
import { range, for } from "std/iter"
var seen: { String: Int32 } = {}
print("start")
range(0, 100000000).for(i => seen["k${i}"] = i)
"#,
    );
    let out = std::process::Command::new("bash")
        .args(["-c", "ulimit -v 300000 && exec \"$0\""])
        .arg(&bin_path)
        .output()
        .expect("failed to run binary");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.starts_with("Runtime error: out of memory ("), "{stderr}");
    assert!(stderr.ends_with(" bytes asked for)\n"), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "start\n");
}

#[test]
fn test_conversion_and_record_write_faults_name_their_line() {
    for (source, at, what) in [
        (
            "val data: AnyVal = { \"name\": \"x\" }\nval n: Int32 = data[\"age\"]\nprint(n)\n",
            ".lin:3:",
            "an AnyVal value used as Int32 is Null",
        ),
        (
            "type K = \"a\" | \"b\"\nval load = (s: AnyVal): K => s\nprint(load(\"zzz\"))\n",
            ".lin:3:",
            "got \"zzz\"",
        ),
        (
            "type A = { \"n\": Int32 }\nval items: { String: A } = { \"x\": { \"n\": 1 } }\nval view: AnyVal = items[\"x\"]\nview[\"n\"] = \"two\"\n",
            ".lin:5:",
            "the value written to the record field `n`",
        ),
        (
            "type A = { \"n\": Int32 }\nval items: { String: A } = { \"x\": { \"n\": 1 } }\nval view: AnyVal = items[\"x\"]\nview[\"m\"] = 2\n",
            ".lin:5:",
            "cannot add the field `m`",
        ),
    ] {
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\n{source}"));
        let line = err.lines().find(|l| l.contains("Runtime error:")).unwrap_or_else(|| panic!("{err}"));
        assert!(line.contains(at) && line.contains(what), "{err}");
    }
}

// A sanitiser has an allocator of its own, and reports this itself.
#[cfg(target_os = "linux")]
#[test]
fn test_running_out_of_memory_keeps_output_and_leaves_fallible_reads_an_error() {
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let bin_path = compiled_ok(
        lin_cmd(),
        r#"import { print } from "std/io"
import { writeFile, readJson, readFileBytes } from "std/fs"
import { readStream, lines, writeLines, drain } from "std/stream"
import { map } from "std/iter"
import { arrayAllocateFilled, length } from "std/array"
val big = readJson("big")
print(if big is Error then "readJson: Error" else "read")
val bytes = readFileBytes("big")
print(if bytes is Error then "readFileBytes: Error" else "read")
writeFile("in", "a\nb\nc\n")
lines(readStream("in")).map(l =>
  return if l == "c" then "${length(arrayAllocateFilled(2000000000, 7))}" else l
).writeLines("out").drain()
"#,
    );
    let dir = std::path::PathBuf::from(format!("{}.dir", bin_path.display()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::File::create(dir.join("big")).unwrap().set_len(3 << 30).unwrap();
    let out = std::process::Command::new("bash")
        .args(["-c", "ulimit -v 1000000 && exec \"$0\""])
        .arg(std::env::current_dir().unwrap().join(&bin_path))
        .current_dir(&dir)
        .output()
        .expect("failed to run binary");
    let written = std::fs::read_to_string(dir.join("out")).unwrap_or_default();
    std::fs::remove_dir_all(&dir).unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.starts_with("Runtime error: out of memory ("), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "readJson: Error\nreadFileBytes: Error\n");
    assert_eq!(written, "a\nb\n");
}

#[test]
fn test_file_errors_name_the_path() {
    let out = run(r#"import { print } from "std/io"
import { readFile, writeFile, appendFile, readFileBytes, readLines, readJson, stat, mkdir, rm, mv, cp, touch } from "std/fs"
val report = (r: AnyVal | Error): Null => if r is Error then print(r["message"]) else print("no error")
report(readFile("no/a"))
report(writeFile("no/b", ""))
report(appendFile("no/c", ""))
report(readFileBytes("no/d"))
report(readLines("no/e"))
report(readJson("no/f"))
report(stat("no/g"))
report(mkdir("no/h", null))
report(rm("no/i", null))
report(mv("no/j", "no/k"))
report(cp("no/l", "no/m"))
report(touch("no/n"))
"#);
    let paths = ["no/a", "no/b", "no/c", "no/d", "no/e", "no/f", "no/g", "no/h", "no/i", "no/j to no/k", "no/l to no/m", "no/n"];
    assert_eq!(out.len(), paths.len(), "{out:?}");
    for (line, path) in out.iter().zip(paths) {
        assert!(line.starts_with(&format!("{path}: ")), "{line}");
    }
}

/// A value with a member the wanted union has no place for is refused, although its number members
/// could be converted.
#[test]
fn test_a_union_with_a_member_left_over_is_refused_wherever_it_is_wanted() {
    let left_over = [
        ("Int32 | Null", "if k == 1 then k else null"),
        ("Int32 | { \"q\": Int32 }", "if k == 1 then k else { \"q\": 1 }"),
        ("Int32 | Error", "if k == 1 then k else { \"type\": \"error\", \"message\": \"m\" }"),
        ("Int32 | Int32[]", "if k == 1 then k else [k]"),
        ("Int32 | Boolean", "if k == 1 then k else true"),
    ];
    let positions = [
        "val x: {W} = v",
        "val f = (): {W} => v",
        "val f = (): {W} =>\n  if k == 5 then return v\n  return v",
        "val f = (x: {W}): Int32 => 1\nval y = f(v)",
        "val x: { \"a\": {W} } = { \"a\": v }",
        "val x: ({W})[] = [v]",
        "val x: { String: {W} } = { \"a\": v }",
        "val x: ({W})[] = []\npush(x, v)",
        "val f = (x: {W} = v): Int32 => 1",
        "val x: {W} = if k == 1 then v else 3",
        "val x: {W} = match k\n  is 1 => 3\n  else => v",
        "val f = (): {W} =>\n  val z = 1\n  return if k == z then k else v",
        "val x: ({W})[] = [1].map(i => v)",
    ];
    for (ty, value) in left_over {
        for position in positions {
            let source = format!(
                "import {{ map }} from \"std/iter\"\nimport {{ push }} from \"std/array\"\nval pick = (): Int32 => 1\nval k = pick()\nval v: {ty} = {value}\n{}\n",
                position.replace("{W}", "Float64 | String")
            );
            let (ok, out) = check_source(&source);
            assert!(!ok && out.contains("Error"), "accepted:\n{source}\n{out}");
        }
    }
}

/// A number crossing into a union one value at a time is converted as it crosses: an argument or
/// result of a function value, a generic call, an iterator's item and a spread element.
#[test]
fn test_numbers_are_converted_as_they_cross_into_a_union() {
    let src = r#"import { print } from "std/io"
import { map, range, for, filter, reduce, iterOf, iter } from "std/iter"
import { length } from "std/array"
import { async, await, parallel, race, timeout } from "std/async"

type U = Float64 | String
type H = { "f": (Int32) => String }
val show = (v: U): String => if v is Float64 then "decimal ${v}" else "text ${v.length()}"
val two = (v: U, n: Int32 = 1): String => show(v)
val apply = (f: (Int32) => String, n: Int32): String => f(n)
val again = (f: (Int32) => String, n: Int32): String => if n == 0 then f(7) else again(f, n - 1)
val result = (f: () => U): String => show(f())
val pick = <T>(a: T, b: T): T => b
val second = <T>(a: T[], b: T): T => b
val make = (): () => U =>
  val n: Int32 = 4
  return () => n

val k: Int32 = 3
val u: U = "s"
print(apply(show, k))
print(again(show, 1000))
val named: (Int32) => String = show
print(again(named, 3))
val fewer: (Int32) => String = two
print(fewer(k))
val literal: (Int32) => String = (v: U): String => show(v)
print(literal(k))
val kept: (Int32) => U = (n: Int32): Int32 =>
  if n > 0 then return n
  return k
print(show(kept(1)))
print(show(kept(0)))
val answer = (): Int32 => k
print(result(answer))
print(result(() => k))
print(show(make()()))
val returned = (): (Int32) => String => show
print(returned()(k))
val held: H = { "f": show }
print(held["f"](k))
val listed: ((Int32) => String)[] = [show]
listed.for(f => print(f(k)))
val maybe: ((Int32) => String) | Null = show
if maybe != null then print(maybe(k))
var changed: (Int32) => String = (n: Int32): String => "int ${n}"
changed = show
print(changed(k))
val twice = (n: Int32): Int32 => n * 2
val mapped: U[] = [1, 2].map(twice)
mapped.for(v => print(show(v)))

print(show(pick(u, k)))
print(show(second([u], k)))
print(show([1].filter(x => x > 9).reduce(k, (a: U, x: Int32): U => a)))

val spread: U[] = [...[k], u]
spread.for(v => print(show(v)))
val halves: Float32[] = [1.5]
val wide: (Float64 | Null)[] = [...halves]
if wide[0] is Float64 then print("decimal ${wide[0]}")
val bytes: UInt8[] = [200]
val mixed: (Int64 | String)[] = [...bytes]
if mixed[0] is Int64 then print("int ${mixed[0]}")

val items = (xs: Iterator<U>): Null => xs.for(v => print(show(v)))
val first = (xs: U[]): String => show(xs[0])
items(range(k, 5))
print(first(range(k, 5)))
items(iterOf([k]))
print(first(iter(() => 0, s => s < 1, s => s + 1, s => s)))

range(0, 200).for(i =>
  val f: (Int32) => String = show
  val h: H = { "f": f }
  val s = h["f"](i)
  val xs: U[] = [...[i]]
  if i == 199 then print("${s} ${show(xs[0])}")
)
val done = await(async((): String => apply(named, 9)))
print("${done}")
val count: Promise<Int32> = async((): Int32 => k)
val late: Promise<U> = count
val got = await(late)
if got is Error then print("error") else print(show(got))
val both: Promise<U>[] = [count, async((): Int32 => 4)]
val results: (U | Error)[] = parallel(both)
results.for(r => if r is Error then print("error") else print(show(r)))
val first_of: Promise<U> = race([late])
val won = await(first_of)
if won is Error then print("error") else print(show(won))
val timed: Promise<U | Null> = timeout(count, 5000)
val in_time = await(timed)
if in_time is Float64 then print("decimal ${in_time}")
"#;
    let out = run(src);
    let expected = [
        "decimal 3.0", "decimal 7.0", "decimal 7.0", "decimal 3.0", "decimal 3.0", "decimal 1.0", "decimal 3.0",
        "decimal 3.0", "decimal 3.0", "decimal 4.0", "decimal 3.0", "decimal 3.0", "decimal 3.0", "decimal 3.0",
        "decimal 3.0", "decimal 2.0", "decimal 4.0",
        "decimal 3.0", "decimal 3.0", "decimal 3.0",
        "decimal 3.0", "text 1", "decimal 1.5", "int 200",
        "decimal 3.0", "decimal 4.0", "decimal 3.0", "decimal 3.0", "decimal 0.0",
        "decimal 199.0 decimal 199.0", "decimal 9.0",
        "decimal 3.0", "decimal 3.0", "decimal 4.0", "decimal 3.0", "decimal 3.0",
    ];
    assert_eq!(out, expected);
    if let Some(sanitized) = run_asan_case(src, true, true) {
        assert_eq!(sanitized, expected);
    }
}

/// A union inferred from branches keeps each branch's number, so what its type holds stays as it
/// is. A variable's type is fixed where it is declared: a number stored later that the type has no
/// member for is converted, as into a written union; so is one passed where a generic parameter has
/// been fixed to the union by another argument.
#[test]
fn test_numbers_and_the_slots_of_an_inferred_union() {
    let src = r#"import { print } from "std/io"
import { map, reduce } from "std/iter"
import { push } from "std/array"

val pick = (): Int32 => 1
val k = pick()
val n: Int64 = 5000000000
val u = if k == 2 then 2.5 else "s"

val pickOf = <T>(a: T, b: T): T => b
val early = (j: Int32) =>
  if j == 1 then return n
  return u
print(if k == 1 then n else u)
print([u, n])
print({ "a": u, "b": n })
print(early(1))
print([1].map(x => if x == 1 then n else u))

print(pickOf(u, n))
var held = u
held = n
print(held)
val at = [u]
at[0] = n
print(at)
val pushed = [u]
pushed.push(n)
print(pushed)
val field = { "a": u }
field["a"] = n
print(field)
print([1, 2].reduce(u, (acc, x) => if x == 1 then n else acc))
"#;
    assert_eq!(run(src), [
        "5000000000", r#"["s", 5000000000]"#, r#"{"a": "s", "b": 5000000000}"#, "5000000000", "[5000000000]",
        "5000000000.0", "5000000000.0", "[5000000000.0]", r#"["s", 5000000000.0]"#, r#"{"a": 5000000000.0}"#, "5000000000.0",
    ]);
}

/// A list or map of numbers is not read as one of a union that lacks their type, and the ways the
/// error gives of making one compile and convert.
#[test]
fn test_a_list_of_numbers_is_not_viewed_as_a_list_of_a_union() {
    let header = r#"import { print } from "std/io"
import { map } from "std/iter"
import { entries, fromEntries } from "std/object"
type U = Float64 | String
val list = (xs: U[]): Null => print(xs)
val dict = (m: { String: U }): Null => print(m)
val ints = [3, 4]
val m: { String: Int32 } = { "a": 3 }
"#;
    for (body, way_out) in [("list(ints)", "xs.map((x): Float64 | String => x)"), ("dict(m)", "fromEntries(m.entries().map(([k, v]): [String, Float64 | String] => [k, v]))")] {
        let (ok, out) = check_source(&format!("{header}{body}\n"));
        assert!(!ok && out.contains(way_out), "{body}: {out}");
    }
    let source = format!(
        "{header}list(ints.map((x): Float64 | String => x))\nlist([...ints])\ndict(fromEntries(m.entries().map(([k, v]): [String, Float64 | String] => [k, v])))\n"
    );
    assert_eq!(run(&source), ["[3.0, 4.0]", "[3.0, 4.0]", r#"{"a": 3.0}"#]);
}

/// A callback whose parameter is a list or map of another number type is refused: a converted copy
/// would lose what the callback writes into it.
#[test]
fn test_a_callback_is_never_given_a_converted_copy_of_a_list() {
    let head = "import { print } from \"std/io\"\nimport { map, for, filter, reduce } from \"std/iter\"\nimport { push, length } from \"std/array\"\nval rows: Int32[][] = [[1, 2], [3]]\nval w = (row: (Float64 | String)[]): Null => row.push(\"x\")\n";
    let each = "val each = <T>(xs: T[], g: (T) => Null): Null => xs.for(g)\n";
    for body in [
        "rows.map((row: (Float64 | String)[]) => row.length())",
        "rows.for((row: (Float64 | String)[]) => row.push(\"x\"))",
        "rows.for(w)",
        "rows.map(w)",
        "rows.map(x => x).for(w)",
        "print(rows.filter((row: (Float64 | String)[]) => true))",
        "print(rows.reduce(0, (n, row: (Float64 | String)[]) => n))",
        "w(rows[0])",
        "val f: (Int32[]) => Null = w",
        "val held: { \"f\": (Int32[]) => Null } = { \"f\": w }",
        &format!("{each}each(rows, w)"),
        "val maps: { String: Int32 }[] = [{ \"a\": 1 }]\nmaps.for((m: { String: Float64 | String }) => m[\"b\"] = \"x\")",
    ] {
        let source = format!("{head}{body}\n");
        let (ok, out) = check_source(&source);
        assert!(!ok && out.contains("Error"), "accepted:\n{source}\n{out}");
    }
}

/// Converting a function for a union signature does not hide what it reaches from a thread: it is
/// refused exactly as the function is under its own type.
#[test]
fn test_a_converted_function_is_refused_on_a_thread_like_the_function() {
    let head = "import { print } from \"std/io\"\nimport { async, await } from \"std/async\"\nvar n: Int32 = 1\nval f = (): Int32 => n\ntype R = { \"g\": () => U }\n";
    for body in [
        "val t: () => U = f\nprint(await(async(t)))",
        "val t: () => U = f\nval r = { \"g\": t }\nprint(await(async(r[\"g\"])))",
        "val r: R = { \"g\": f }\nprint(await(async(r[\"g\"])))",
        "val r: R = { \"g\": f }\nprint(await(async(() => r[\"g\"]())))",
        "val fs: (() => U)[] = [f]\nprint(await(async(() => fs[0]())))",
        "val r: R = { \"g\": f }\nval { \"g\": g } = r\nprint(await(async(g)))",
    ] {
        let message = |u: &str| {
            let source = format!("{head}type U = {u}\n{body}\n");
            let (ok, out) = check_source(&source);
            assert!(!ok, "accepted:\n{source}\n{out}");
            out.lines().find(|l| l.contains("another thread")).unwrap_or_else(|| panic!("{source}\n{out}")).to_string()
        };
        assert_eq!(message("Float64 | String"), message("Int32"), "{body}");
    }
}

/// A list function given a callback whose parameter is a union the items are not converted to yet:
/// the list keeps its type, and the items are converted as they reach the callback.
#[test]
fn test_list_functions_take_callbacks_over_a_wider_union() {
    let defs = r#"val show = (v: U): String => if v is String then "s" else "n${v}"
val keep = (v: U): Boolean => !(v is String)
val many = (v: U): String[] => [show(v)]
val say = (v: U): Null => print(show(v))
val join = (a: String, v: U): String => "${a}${show(v)}"
val pre = (p: String, v: U): String => "${p}${show(v)}"
val preKeep = (n: Int32, v: U): Boolean => !(v is String)
val preMany = (n: Int32, v: U): String[] => [show(v)]
val preSay = (p: String, v: U): Null => print("${p}${show(v)}")
val preJoin = (p: String, a: String, v: U): String => "${a}${p}${show(v)}"
val xs: N[] = [1, 2]
val one: { String: N } = { "a": 1 }
val handed = (f: (U) => String): String[] => xs.map(f)
"#;
    let calls = r#"print(xs.map(show))
print(xs.map(x => show(x)))
print(xs.map(pre("p",)))
print(map(xs, show))
print(xs.filter(keep))
print(xs.filter(preKeep(0,)))
print(xs.some(keep))
print(xs.every(preKeep(0,)))
print(xs.find(keep))
print(xs.findMap(show))
print(xs.findMap(pre("p",)))
print(xs.flatMap(many))
print(xs.flatMap(preMany(0,)))
xs.for(say)
xs.for(preSay("p",))
print(xs.sortBy(show))
print(xs.sortBy(pre("p",)))
print(xs.groupBy(show))
print(xs.reduce("", join))
print(xs.reduce("", preJoin("p",)))
print(each(xs, show))
print(first(show, xs))
print(both(xs, show, keep))
print(iterOf(xs).map(show))
print(mapped(one, show))
print(handed(show))
"#;
    let head = r#"import { print } from "std/io"
import { map, for, reduce, filter, find, some, every, findMap, flatMap, iterOf } from "std/iter"
import { sortBy, groupBy } from "std/array"
import { values } from "std/object"
type U = W | String
val each = <T>(ys: T[], f: (T) => String): String[] => ys.map(f)
val first = <T>(f: (T) => String, ys: T[]): String => f(ys[0])
val both = <T>(ys: T[], f: (T) => String, g: (T) => Boolean): String[] => ys.filter(g).map(f)
val mapped = <V>(m: { String: V }, f: (V) => String): String[] => m.values().map(f)
"#;
    for (held, wanted, one, two) in [("Int32", "Float64", "1.0", "2.0"), ("UInt8", "Int64", "1", "2"), ("Int32", "Float64 | Null", "1.0", "2.0")] {
        let list = format!(r#"["n{one}", "n{two}"]"#);
        let prefixed = format!(r#"["pn{one}", "pn{two}"]"#);
        let expected: Vec<String> = [
            &list, &list, &prefixed, &list, "[1, 2]", "[1, 2]", "true", "true", "1", &format!("n{one}"), &format!("pn{one}"),
            &list, &list, &format!("n{one}"), &format!("n{two}"), &format!("pn{one}"), &format!("pn{two}"), "[1, 2]", "[1, 2]",
            &format!(r#"{{"n{one}": [1], "n{two}": [2]}}"#), &format!("n{one}n{two}"), &format!("pn{one}pn{two}"),
            &list, &format!("n{one}"), &list, &list, &format!(r#"["n{one}"]"#), &list,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let fill = |s: &str| s.replace("W | String", &format!("{wanted} | String")).replace("N[]", &format!("{held}[]")).replace(": N }", &format!(": {held} }}"));
        let indent = |s: &str| s.lines().map(|l| format!("  {l}\n")).collect::<String>();
        let top = fill(&format!("{head}{defs}{calls}"));
        let local = fill(&format!("{head}val run = (): Null =>\n{}{}run()\n", indent(defs), indent(calls)));
        assert_eq!(run(&top), expected, "{held} into {wanted}");
        assert_eq!(run(&local), expected, "{held} into {wanted}, local functions");
    }
}

/// The refusal of a list says what to write, and that works also where one type parameter is shared
/// with another list.
#[test]
fn test_the_way_out_of_a_refused_list_of_numbers_works() {
    let head = "import { print } from \"std/io\"\nimport { map } from \"std/iter\"\nval two = <T>(xs: T[], ys: T[]): Null =>\n  print(xs)\n  print(ys)\nval a: Int32[] = [1]\nval c: (Float64 | String)[] = [3.5]\n";
    let (ok, out) = check_source(&format!("{head}two(a, c)\n"));
    assert!(!ok && out.contains("xs.map((x): Float64 | String => x)"), "{out}");
    let fixed = format!("{head}two(a.map((x): Float64 | String => x), c)\n");
    assert_eq!(run(&fixed), ["[1.0]", "[3.5]"]);
}

/// A union that includes `AnyVal` has a place for every number: nothing is converted on the way in,
/// and a join with one adds no number type to it.
#[test]
fn test_a_number_enters_a_union_with_any_val_as_it_is() {
    let cases = [
        "print(i8s.reduce(s, (acc, x) => if x == 1 then x else acc))",
        "print(xs.reduce(s, (acc, x) => x))",
        "print(pick(true, xs[0], s))",
        "var v = s\n  v = xs[0]\n  print(v)",
        "val l = [s]\n  l.push(xs[0])\n  print(l[1])",
        "val f = (a: U): U => a\n  print(f(xs[0]))",
        "xs.map((x): U => x).for(x => print(x))",
        "val g = (a: U): Null => print(a)\n  xs.for(g)",
        "val r: { \"a\": U } = { \"a\": xs[0] }\n  print(r[\"a\"])",
        "val h: U = i8s[0]\n  print(h)",
    ];
    let printed = ["4.0", "1", "1", "1", "1", "1", "1", "1", "1", "-5"];
    for union in [
        "AnyVal",
        "AnyVal | Null",
        "AnyVal | Error",
        "AnyVal | String",
        "Float64 | AnyVal",
        "Int64 | AnyVal",
        "Float64[] | Int64 | AnyVal",
        "Loose | Float64",
    ] {
        let number = if union == "Int64 | AnyVal" { "4i64" } else { "4.0" };
        let mut source = format!(
            "import {{ print }} from \"std/io\"\nimport {{ reduce, map, for }} from \"std/iter\"\nimport {{ push }} from \"std/array\"\ntype Loose = AnyVal\ntype U = {union}\nval xs: Int32[] = [1]\nval i8s: Int8[] = [-5, 127]\nval pick = <T>(c: Boolean, a: T, b: T): T => if c then a else b\nval mk = (): U => {number}\n"
        );
        let mut expected: Vec<String> = Vec::new();
        for (n, (case, out)) in cases.iter().zip(printed).enumerate() {
            source.push_str(&format!("val case{n} = (s: U): Null =>\n  {case}\ncase{n}(mk())\n"));
            let out = if n == 0 && number == "4i64" { "4" } else { out };
            expected.push(out.to_string());
        }
        assert_eq!(run(&source), expected, "{union}");
    }
}

// A test with an early return in front of a worker with a loop: the guard is inlined into its
// callers first, so LLVM judges the worker at each of them.
const GUARD_AND_WORKER_SRC: &str = r#"
import { arrayAllocateFilled } from "std/array"
import { print } from "std/io"
import { for, range, while } from "std/iter"

type Queue = { "from": Int32[], "to": Int32[], "board": Int32[], "parent": Int32[] }

val enqueue = (queue: Queue, size: Int32, reached: Int32[], key: Int32, position: Int32): Int32 =>
  return if position < reached[key] then
    append(queue, size, reached, key, position)
  else
    size

val append = (queue: Queue, size: Int32, reached: Int32[], key: Int32, position: Int32): Int32 =>
  queue["from"][size] = position
  queue["to"][size] = reached[key]
  queue["board"][size] = position - 1
  queue["parent"][size] = key
  queue["from"][size + 1] = (position * 31 + reached[key]) % 1009 + position / 7 + key * position % 13
  queue["to"][size + 1] = (position * 37 + reached[key]) % 1013 + position / 11 + key * position % 17
  queue["board"][size + 1] = (position * 41 + reached[key]) % 1019 + position / 13 + key * position % 19
  queue["parent"][size + 1] = (position * 43 + reached[key]) % 1021 + position / 17 + key * position % 23
  var later = key
  while(() =>
    if later >= length(reached) || reached[later] <= position then
      return false

    reached[later] = position
    later = later + 1
    return true
  )
  return size + 1

val main = (): Null =>
  val reached = arrayAllocateFilled(64, 100)
  val queue: Queue = {
    "from": arrayAllocateFilled(1024, 0),
    "to": arrayAllocateFilled(1024, 0),
    "board": arrayAllocateFilled(1024, 0),
    "parent": arrayAllocateFilled(1024, 0)
  }
  var size = enqueue(queue, 0, reached, 3, 90)
  range(0, 256).for(i =>
    size = enqueue(queue, size, reached, (i * 7) % 64, 50 + (i & 31))
  )
  print("${size} ${reached[0]} ${reached[63]}")

main()
"#;

// A worker small enough to be inlined wherever its guard is.
const GUARD_AND_SMALL_WORKER_SRC: &str = r#"
import { arrayAllocateFilled } from "std/array"
import { print } from "std/io"
import { for, range } from "std/iter"

val walk = (a: Int32[], i: Int32, n: Int32): Int32 =>
  var sum = 0
  range(0, n).for(j =>
    val v = a[(i + j) & 63]
    if v > 50 then
      sum = sum + v
    else
      sum = sum + 1
  )
  return sum

val visit = (a: Int32[], i: Int32, n: Int32): Int32 =>
  if a[i] < 0 then
    return 0
  return walk(a, i, n)

val main = (): Null =>
  val a = arrayAllocateFilled(64, 100)
  var total = 0
  range(0, 256).for(k =>
    total = total + visit(a, k & 63, 2)
    total = total + visit(a, (k + 7) & 63, 2)
  )
  print(total)

main()
"#;

/// Build `source` optimised, check what it prints, and return which functions its IR still defines.
fn defined_after_optimisation(tag: &str, source: &str, expected: &str) -> impl Fn(&str) -> bool {
    let ws = workspace_root();
    let src = scratch(&format!("{tag}.lin"));
    let bin = scratch(tag);
    let ll_path = scratch(&format!("{tag}.ll"));
    fs::write(&src, source).unwrap();
    let out = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env_remove("LIN_NO_OPT")
        .env_remove("LIN_SANITIZE")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ll = fs::read_to_string(&ll_path).unwrap();
    let ran = Command::new(&bin).output().expect("failed to run");
    for path in [&src, &bin, &ll_path] {
        let _ = fs::remove_file(path);
    }
    assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), expected);
    move |name: &str| ll.lines().any(|l| l.starts_with("define ") && l.contains(&format!("@{name}(")))
}

#[test]
fn test_guard_is_inlined_before_its_large_worker() {
    let source = GUARD_AND_WORKER_SRC.replace("import { arrayAllocateFilled }", "import { arrayAllocateFilled, length }");
    let defined = defined_after_optimisation("lin_guard_worker", &source, "2 50 50");
    assert!(defined("append"), "the worker must stay a function");
    assert!(!defined("enqueue"), "the guard must be inlined into its callers");
}

#[test]
fn test_small_worker_behind_a_guard_is_still_inlined() {
    let defined = defined_after_optimisation("lin_guard_small_worker", GUARD_AND_SMALL_WORKER_SRC, "102400");
    assert!(!defined("walk"), "the worker must be inlined with its guard");
    assert!(!defined("visit"), "the guard must be inlined into its callers");
}

#[test]
fn a_line_indented_further_than_the_statement_before_it_is_refused() {
    let top = r#"import { print } from "std/io"

val f = (x: Int32): Int32 =>
  var n = 0
      if x > 5 then
    n = n + 1
  return n

print(f(1))
"#;
    let in_parentheses = r#"import { print } from "std/io"
import { for } from "std/iter"

val f = (xs: Int32[]): Int32 =>
  var n = 0
  xs.for(x =>
    val y = x
          if y > 5 then
      n = n + 1
  )
  return n

print(f([1, 2, 3]))
"#;
    for (source, message, position) in [
        (top, "indented further than the one before it", ":5:7"),
        (in_parentheses, "indented further than the block under it", ":8:11"),
    ] {
        let (ok, output) = check_source(source);
        assert!(!ok, "accepted:\n{source}");
        assert!(output.contains(message), "{output}");
        assert!(output.contains(position), "expected {position} in:\n{output}");

        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = workspace_root().join(format!("target/lin_test_indent_{id}.lin"));
        fs::write(&path, source).unwrap();
        let out = lin_cmd().arg("fmt").arg(&path).output().unwrap();
        assert!(!out.status.success(), "lin fmt accepted:\n{source}");
        assert_eq!(fs::read_to_string(&path).unwrap(), source, "lin fmt rewrote the file");
        let _ = fs::remove_file(&path);
    }
}

#[test]
fn layouts_that_read_as_laid_out_still_run_before_and_after_lin_fmt() {
    let cases: [(&str, &str, &[&str]); 9] = [
        ("value on the next line", r#"import { print } from "std/io"
import { for } from "std/iter"
val x =
5
print(x)
"#, &["5"]),
        ("value on the next line of a block", r#"import { print } from "std/io"
import { for } from "std/iter"
val g = (a: Int32): Int32 =>
  val y =
  a + 1
  return y
print(g(1))
"#, &["2"]),
        ("function body on the next line", r#"import { print } from "std/io"
import { for } from "std/iter"
val f = () =>
print("body")
print("after")
f()
"#, &["after", "body"]),
        ("lambda body level with its call", r#"import { print } from "std/io"
import { for } from "std/iter"
[1].for(x =>
print(x)
)
"#, &["1"]),
        ("match arm body level with its arm", r#"import { print } from "std/io"
import { for } from "std/iter"
var n = 0
val f = (x: Int32) =>
  match x
    is 2 => n = 1
    else =>
    n = n + 5
  n = n + 1
f(1)
print(n)
"#, &["6"]),
        ("else indented further than its if", r#"import { print } from "std/io"
import { for } from "std/iter"
var n = 0
[1].for(x =>
    val y = x
    if y > 5 then
        n = 1
      else
        n = 2
)
print(n)
"#, &["2"]),
        ("lines indented further inside brackets", r#"import { print } from "std/io"
import { for } from "std/iter"
var n = 0
[1].for(x =>
    n = 1
        n = n + 2
    if x > 5 then n = 0
          n = n + 10
)
print(n)
"#, &["3"]),
        ("dedent within a branch", r#"import { print } from "std/io"
import { for } from "std/iter"
var n = 0
[1].for(x =>
    if x > 5 then
          n = 1
      n = n + 2
    n = n + 4
)
print(n)
"#, &["4"]),
        ("branch with only a comment", r#"import { print } from "std/io"
import { for } from "std/iter"
var n = 0
[1].for(x =>
    if x > 0 then
      if x > 5 then
        // nothing
    n = 7
)
print(n)
"#, &["7"]),
    ];
    for (name, source, expected) in cases {
        assert_eq!(run(source), expected, "{name}");
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = workspace_root().join(format!("target/lin_test_layout_{id}.lin"));
        fs::write(&path, source).unwrap();
        let out = lin_cmd().arg("fmt").arg(&path).output().unwrap();
        assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        let formatted = fs::read_to_string(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert_eq!(run(&formatted), expected, "{name}, formatted:\n{formatted}");
    }
}

#[test]
fn a_comment_only_body_stays_empty_before_and_after_lin_fmt() {
    let cases = [
        ("then", r#"import { print } from "std/io"
import { for } from "std/iter"
val a = false
if a then
  // todo
print("next")
"#),
        ("then in a function", r#"import { print } from "std/io"
import { for } from "std/iter"
val a = false
val f = () =>
  if a then
    // todo
  print("next")
f()
"#),
        ("else", r#"import { print } from "std/io"
import { for } from "std/iter"
val a = false
if a then
  print("no")
else
  // todo
print("next")
"#),
        ("match arm", r#"import { print } from "std/io"
import { for } from "std/iter"
val a = false
match 1
  is 1 =>
    // todo
  else => print("no")
print("next")
"#),
        ("last match arm", r#"import { print } from "std/io"
import { for } from "std/iter"
val a = false
match 2
  is 1 => print("no")
  else =>
    // todo
print("next")
"#),
        ("then in brackets", r#"import { print } from "std/io"
import { for } from "std/iter"
val a = false
[1].for(x =>
  if a then
    // todo
  print("next")
)
"#),
        ("else in brackets", r#"import { print } from "std/io"
import { for } from "std/iter"
val a = false
[1].for(x =>
  if a then
    print("no")
  else
    // todo
  print("next")
)
"#),
        ("match arm in brackets", r#"import { print } from "std/io"
import { for } from "std/iter"
val a = false
[1].for(x =>
  match x
    is 2 => print("no")
    else =>
      // todo
  print("next")
)
"#),
    ];
    for (name, source) in cases {
        assert_eq!(run(source), vec!["next".to_string()], "{name}");
        let once = lin_fmt(source);
        assert_eq!(lin_fmt(&once), once, "{name}: not stable");
        assert_eq!(run(&once), vec!["next".to_string()], "{name}, formatted:\n{once}");
        // The comment is still the body: indented further than the line that opens it.
        let lines: Vec<&str> = once.lines().collect();
        let at = lines.iter().position(|l| l.trim() == "// todo").unwrap_or_else(|| panic!("{name}: comment lost:\n{once}"));
        let indent = |line: &str| line.len() - line.trim_start().len();
        assert!(indent(lines[at]) > indent(lines[at - 1]), "{name}: comment moved:\n{once}");
        assert_eq!(once.matches("// todo").count(), 1, "{name}:\n{once}");
    }
}

/// `source` as `lin fmt` writes it.
fn lin_fmt(source: &str) -> String {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = workspace_root().join(format!("target/lin_test_fmt_{id}.lin"));
    fs::write(&path, source).unwrap();
    let out = lin_cmd().arg("fmt").arg(&path).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let formatted = fs::read_to_string(&path).unwrap();
    let _ = fs::remove_file(&path);
    formatted
}

#[test]
fn layouts_that_would_be_read_differently_are_refused() {
    let cases = [
        (r#"import { print } from "std/io"
import { for } from "std/iter"
var n = 0
val g = (a: Boolean) =>
  if a then
  n = 1
  n = n + 10
g(false)
print(n)
"#, "not indented further than the line that opens its block"),
        (r#"import { print } from "std/io"
import { for } from "std/iter"
var n = 0
[1].for(x =>
    if x > 0 then
      n = 1
    else
    n = n + 2
)
print(n)
"#, "not indented further than the line that opens its block"),
        (r#"import { print } from "std/io"
import { for } from "std/iter"
var n = 0
[1].for(x =>
    if x > 0 then
        if x > 5 then
          n = 1
      else
        n = 2
)
print(n)
"#, "does not line up with the `if`"),
        (r#"import { print } from "std/io"
import { for } from "std/iter"
val f = () =>
    print("a")
  print("b")
f()
"#, "matches no block above it"),
        (r#"import { print } from "std/io"
import { for } from "std/iter"
var n = 0
[1].for(x =>
    if x > 0 then
      return
        n = 9
)
print(n)
"#, "`return` ends the line above"),
        (r#"import { print } from "std/io"
val a = false
if a then
// note
print("next")
"#, "not indented further than the line that opens its block"),
    ];
    for (source, message) in cases {
        let (ok, output) = check_source(source);
        assert!(!ok, "accepted:\n{source}");
        assert!(output.contains(message), "expected `{message}` in:\n{output}");
    }
}

#[test]
fn lin_fmt_keeps_a_comment_above_its_chain_step() {
    let source = r#"import { print } from "std/io"
import { map, filter } from "std/iter"

val b = [1, 5, 9]
  .map(x => x + 1) // add one
  // only the large ones
  .filter(x => x > 5)

print(b)
"#;
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = workspace_root().join(format!("target/lin_test_chain_comment_{id}.lin"));
    fs::write(&path, source).unwrap();
    let out = lin_cmd().arg("fmt").arg(&path).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    let _ = fs::remove_file(&path);
    assert_eq!(run(source), vec!["[6, 10]".to_string()]);
}
