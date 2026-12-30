//! Refcount, leak-count, and ASan regression tests.

#[allow(unused_imports)]
use super::*;

/// As `assert_no_per_call_leak`, tolerating the few allocations a worker thread's startup and teardown
/// add or drop between runs; a per-call leak over the 210 extra calls would dwarf the slack.
fn assert_no_per_call_leak_with_slack(prog: impl Fn(u32) -> String, tag: &str) {
    let a = live_allocs_with_leak_runtime(&prog(30), &format!("{tag}_a"));
    let b = live_allocs_with_leak_runtime(&prog(240), &format!("{tag}_b"));
    let (Some(a), Some(b)) = (a, b) else {
        assert!(
            std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_none_or(|v| v != "1"),
            "leak-count runtime not built (scripts/build-leakcount-runtime.sh)"
        );
        return;
    };
    assert!(b <= a + 4, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

#[test]
fn test_emitter_send_of_unsealed_envelope_does_not_leak_per_call() {
    // `send` builds an unsealed `{ kind, value }` envelope; `message` boxes it for the runtime and the
    // 16-byte box shell (borrowing the map) must be freed after the call.
    assert_no_per_call_leak_with_slack(|n| format!(r#"import {{ emitter, send, drain, stop }} from "std/event"
import {{ range, for }} from "std/iter"

val sink = emitter((x: Int32, sum: Int32): Int32 => sum + x, 0, 0)
range(0, {n}).for(i => send(sink, i))
val total: Int32 | Error = drain(sink, 0)
stop(sink)
"#), "emitter_send");
}

#[test]
fn test_emitter_request_of_unsealed_envelope_does_not_leak_per_call() {
    assert_no_per_call_leak_with_slack(|n| format!(r#"import {{ emitter, request, stop }} from "std/event"
import {{ range, for }} from "std/iter"

val sink = emitter((x: Int32, sum: Int32): Int32 => sum + x, 0, 0)
range(0, {n}).for(i =>
  val r: Int32 | Error = request(sink, i)
)
stop(sink)
"#), "emitter_request");
}

fn leak_growth_prog(n: u32, body: &str) -> String {
    format!(
        "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\nimport {{ range, for }} from \"std/iter\"\nrange(0, {n}).for(i =>\n  {body}\n)\n"
    )
}

// Interpolating a flat scalar array converts it to a tagged array first; that temporary was never
// released.
#[test]
fn test_flat_scalar_array_interpolation_does_not_leak() {
    let body = "print(\"${[i, 2, 3]}\")";
    let few = live_allocs_with_leak_runtime(&leak_growth_prog(6, body), "flat_interp_a");
    let many = live_allocs_with_leak_runtime(&leak_growth_prog(600, body), "flat_interp_b");
    if std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_some() {
        assert!(few.is_some() && many.is_some(), "LIN_REQUIRE_LEAKCOUNT_RUNTIME is set but the leak-count runtime is not built");
    }
    if let (Some(few), Some(many)) = (few, many) {
        assert_eq!(few, many, "interpolating a flat scalar array leaked per call");
    }
}

const ANYVAL_SUM_PRELUDE: &str = r#"type Cfg = { "host": String, "port": Int32 }
type Ok = { "type": "success", "value": Cfg }
type Bad = { "type": "failure", "error": String }
type Res = Ok | Bad
val mk = (raw: AnyVal): AnyVal => raw
val check = (raw: AnyVal): Int32 => 0
val tag = (r: Res): Int32 =>
  return match r
    is Ok => 1
    is Bad => 2
"#;

#[test]
fn test_anyval_into_sum_variant_sealed_record_field_does_not_leak_per_call() {
    // An `AnyVal` stored in a sealed-record field of a sum variant is projected into a fresh struct
    // that the node adopts; retaining it again leaked one struct per call.
    assert_no_per_call_leak(|n| format!(r#"import {{ range, for }} from "std/iter"
{ANYVAL_SUM_PRELUDE}
val load = (raw: AnyVal): Res =>
  val cfg = mk(raw)
  val n = check(cfg)
  return match cfg
    is Cfg when n == 0 => {{ "type": "success", "value": cfg }}
    else => {{ "type": "failure", "error": "bad" }}
val success = [0]
range(0, {n}).for(i =>
  val r = load({{ "host": "h", "port": i }})
  return success[tag(r) - 1]
)
"#), "anyval_sum_field");
}

#[test]
fn test_anyval_object_projected_into_sum_with_sealed_record_field_does_not_leak_per_call() {
    // A boxed object narrowed to a sum type projects each variant field; the sealed-record field is a
    // fresh struct the projector must release once the node holds its own reference.
    assert_no_per_call_leak(|n| format!(r#"import {{ range, for }} from "std/iter"
{ANYVAL_SUM_PRELUDE}
val load = (raw: AnyVal): Res =>
  val boxed: AnyVal = {{ "type": "success", "value": mk(raw) }}
  return match boxed
    is Res => boxed
    else => {{ "type": "failure", "error": "bad" }}
val success = [0]
range(0, {n}).for(i =>
  val r = load({{ "host": "h", "port": i }})
  return success[tag(r) - 1]
)
"#), "anyval_sum_proj");
}

const ANYVAL_SUM_READ_PRELUDE: &str = r#"import { print } from "std/io"
import { range, for } from "std/iter"
type Cfg = { "host": String, "port": Int32 }
type Ok = { "type": "success", "value": Cfg }
type Bad = { "type": "failure", "error": String }
type Res = Ok | Bad
val mk = (raw: AnyVal): AnyVal => raw
val check = (raw: AnyVal): Int32 => 0
val tag = (r: Res): Int32 =>
  return match r
    is Ok => 1
    is Bad => 2
val host = (r: Res): String =>
  return match r
    is Ok => r["value"]["host"]
    is Bad => r["error"]
"#;

// An `AnyVal` is narrowed before it goes into a record field.
#[test]
fn test_an_anyval_call_result_is_refused_as_a_sum_variant_record_field() {
    let err = run_expect_err(&format!(
        "{ANYVAL_SUM_PRELUDE}val load = (raw: AnyVal): Res =>\n  val cfg = mk(raw)\n  return {{ \"type\": \"success\", \"value\": cfg }}\n"
    ));
    assert!(err.contains("got AnyVal") && err.contains("is not converted to"), "{err}");
}

#[test]
fn test_anyval_sum_field_projection_is_readable_after_the_node_is_used_under_asan() {
    // Reading the projected record after another use of the node would show an over-release as a
    // use-after-free; the leak detector shows an under-release.
    let construct = format!(r#"{ANYVAL_SUM_READ_PRELUDE}
val load = (raw: AnyVal): Res =>
  val cfg = mk(raw)
  val n = check(cfg)
  return match cfg
    is Cfg when n == 0 => {{ "type": "success", "value": cfg }}
    else => {{ "type": "failure", "error": "bad" }}
range(0, 3).for(i =>
  val r = load({{ "host": "h${{i}}", "port": i }})
  val t = tag(r)
  return print("${{t}} ${{host(r)}} ${{r["value"]["port"] ?? 0}}")
)
"#);
    let projector = format!(r#"{ANYVAL_SUM_READ_PRELUDE}
val load = (raw: AnyVal): Res =>
  val boxed: AnyVal = {{ "type": "success", "value": mk(raw) }}
  return match boxed
    is Res => boxed
    else => {{ "type": "failure", "error": "bad" }}
range(0, 3).for(i =>
  val r = load({{ "host": "h${{i}}", "port": i }})
  val t = tag(r)
  return print("${{t}} ${{host(r)}}")
)
"#);
    if let Some(out) = run_asan_case(&construct, true, true) {
        assert_eq!(out, vec!["1 h0 0", "1 h1 1", "1 h2 2"]);
    }
    if let Some(out) = run_asan_case(&projector, true, true) {
        assert_eq!(out, vec!["1 h0", "1 h1", "1 h2"]);
    }
}

// Immortal caches (the small-int string cache) are excluded from the leak counts, so the live
// count of a program that stringifies a few ints equals that of one that stringifies many.
#[test]
fn test_leak_count_excludes_immortal_int_string_cache() {
    let prog = |n: u32| {
        format!(
            "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\nimport {{ range, for }} from \"std/iter\"\nrange(0, {n}).for(i =>\n  print(toString(i))\n)\n"
        )
    };
    let few = live_allocs_with_leak_runtime(&prog(6), "immortal_cache_a");
    let many = live_allocs_with_leak_runtime(&prog(600), "immortal_cache_b");
    if std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_some() {
        assert!(few.is_some() && many.is_some(), "LIN_REQUIRE_LEAKCOUNT_RUNTIME is set but the leak-count runtime is not built");
    }
    if let (Some(few), Some(many)) = (few, many) {
        assert_eq!(few, many);
        assert!(few < 100, "the immortal cache is counted as live: {few}");
    }
}

#[test]
fn test_union_array_or_int_map_heap_writes_do_not_leak_per_call_in_either_state() {
    assert_no_per_call_leak_with_slack(|n| format!(r#"import {{ toString }} from "std/string"
import {{ range, for }} from "std/iter"

var h: String[] | {{ Int32: String }} = ["a", "b"]
range(0, {n}).for(i => h[0] = "x${{toString(i)}}")
"#), "union_arr_heap_write_array");
    assert_no_per_call_leak_with_slack(|n| format!(r#"import {{ toString }} from "std/string"
import {{ range, for }} from "std/iter"

val e: {{ Int32: String }} = {{}}
var h: String[] | {{ Int32: String }} = e
range(0, {n}).for(i => h[0] = "y${{toString(i)}}")
"#), "union_arr_heap_write_map");
}

const ASYNC_FAULT_SHAPES_SRC: &str = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { map, for, range } from "std/iter"
import { push, length } from "std/array"

val depth3 = (xs: Int32[], tag: String): Int32 =>
  val label = "depth3-${tag}"
  val pts = [{ "x": 1, "y": 2 }, { "x": 3, "y": 4 }]
  val bag = { "k": label, "n": tag }
  return xs[50] + length(label) + pts[0]["x"] + length(bag["k"])

val depth2 = (xs: Int32[], tag: String): Int32 =>
  val label = "depth2-${tag}"
  val names = [label, tag, "z"]
  return depth3(xs, label) + length(names)

val depth1 = (xs: Int32[]): Int32 =>
  val tag = "t-${xs[0]}"
  val m = xs.map(v => v * 2)
  return depth2(m, tag) + length(m)

val a = async(() => depth1([1, 2, 3, 4]))
val b = async(() =>
  val f = (i: Int32): Int32 => [i, i + 1][i + 5]
  val parts = ["a", "b", "c"]
  val out = [1, 2, 3].map(i => f(i) + length(parts))
  return length(out)
)
val c = async(() =>
  val acc: String[] = []
  range(0, 10).for(i =>
    val s = "item-${i}"
    acc.push(s)
    if i == 7 then
      val w: Int32[] = [1]
      print("${w[9]}")
  )
  return length(acc)
)
print(if await(a) is Error then "a-error" else "a-ok")
print(if await(b) is Error then "b-error" else "b-ok")
print(if await(c) is Error then "c-error" else "c-ok")
print("done")
"#;

#[test]
fn test_async_fault_releases_the_owned_values_of_every_unwound_frame() {
    // A fault deep in a call chain, inside a closure called through a combinator and inside a loop body
    // unwinds through frames that own strings, arrays, records and maps: the cleanup of each frame releases them
    // (LeakSanitizer on).
    if let Some(out) = run_asan_case(ASYNC_FAULT_SHAPES_SRC, true, true) {
        assert_eq!(out, vec!["a-error", "b-error", "c-error", "done"]);
    }
}

#[test]
fn test_async_fault_cleanup_does_not_leak_per_fault() {
    assert_no_per_call_leak_with_slack(
        |n| {
            r#"import { print } from "std/io"
import { async, await } from "std/async"
import { for, range } from "std/iter"
import { length } from "std/array"

val inner = (xs: Int32[], tag: String): Int32 =>
  val label = "inner-${tag}"
  val parts = [label, tag]
  return xs[100] + length(parts)

range(0, {N}).for(i =>
  val p = async(() =>
    val big = [1, 2, 3, 4, 5, 6, 7, 8]
    val s = "tag-${i}"
    return inner(big, s)
  )
  val r = await(p)
  return if !(r is Error) then print("no fault")
)
print("done")
"#
            .replace("{N}", &n.to_string())
        },
        "async_fault_cleanup",
    );
}

#[test]
fn test_async_fault_in_a_macro_generated_flat_accessor_releases_the_frame() {
    // `lin_flat_array_get_u8` is generated by a runtime macro: its call site must still unwind through the cleanup.
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length } from "std/array"

val read = (n: UInt8, j: Int32): UInt8 =>
  val keep = ["a${n}", "b", "c"]
  val ys: UInt8[] = [n, n, n]
  val r = ys[j]
  return if length(keep) > 9 then 0 else r

val q = async((): UInt8 => read(3, -9))
print(if await(q) is Error then "q-error" else "q-ok")
"#;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["q-error"]);
    }
}

#[test]
fn test_async_fault_in_a_sum_projection_releases_the_frame_and_the_forced_map() {
    // The sum projector (`lin_sumproj_*`, emitted by codegen) faults on a value matching no variant; the narrowing
    // frame owns a string array and the forced map of the AnyVal.
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length } from "std/array"

type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Ex = Num | Neg

val narrow = (raw: AnyVal, n: Int32): Int32 =>
  val keep = ["tag-${n}", "b", "c"]
  val e: Ex = raw
  return length(keep) + (if e["k"] == "num" then 1 else 2)

val p = async((): Int32 =>
  val raw: AnyVal = { "k": "bogus" }
  return narrow(raw, 4)
)
print(if await(p) is Error then "p-error" else "p-ok")
"#;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["p-error"]);
    }
}

#[test]
fn test_async_fault_releases_phi_inputs_and_values_joined_by_a_copy() {
    // `a`'s only later use is the value of the `if` (a phi input); `b` is an alias of `a`.
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length } from "std/array"

val pick = (c: Boolean, xs: Int32[], j: Int32): String[] =>
  val a = ["p${j}", "q", "r"]
  return if c then
    val k = xs[j]
    a
  else
    ["z${length(a)}"]

val alias = (xs: Int32[], j: Int32): Int32 =>
  val a = ["p${j}", "q", "r"]
  val b = a
  val k = xs[j]
  return length(b) + k

val t1 = async((): Int32 => length(pick(true, [1, 2, 3], 9)))
val t2 = async((): Int32 => alias([1, 2, 3], 9))
print(if await(t1) is Error then "t1-error" else "t1-ok")
print(if await(t2) is Error then "t2-error" else "t2-ok")
"#;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["t1-error", "t2-error"]);
    }
}

#[test]
fn test_unwind_cleanup_is_emitted_only_for_programs_that_reach_a_spawn() {
    let imports_only = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length } from "std/array"

val f = (n: Int32): Int32 =>
  val xs = ["a${n}", "b"]
  return length(xs) + n
print("${f(3)}")
"#;
    let spawns = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length } from "std/array"

val f = (xs: Int32[], n: Int32): Int32 =>
  val keep = ["a${n}", "b"]
  return xs[n] + length(keep)
val p = async((): Int32 => f([1, 2], 5))
print(if await(p) is Error then "error" else "ok")
"#;
    let a = build_ir(imports_only);
    assert!(!a.contains("invoke ") && !a.contains("landingpad"), "a program that never spawns must not get cleanup blocks");
    let b = build_ir(spawns);
    assert!(b.contains("landingpad"), "a program that spawns an async boundary gets cleanup blocks");
}

#[test]
fn test_a_cleanup_block_releases_each_value_with_one_call() {
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length } from "std/array"
import { keys } from "std/object"

type P = { "name": String, "tags": String[] }

val f = (xs: Int32[], n: Int32): Int32 =>
  val text = "a${n}"
  val list = [text, "b"]
  val map: { String: Int32 } = { "k": n }
  val record: P = { "name": text, "tags": list }
  val shift = (x: Int32): Int32 => x + length(list)
  val item = xs[n]
  return shift(item) + length(record["tags"]) + length(keys(map)) + length(text)
val p = async((): Int32 => f([1, 2], 5))
print(if await(p) is Error then "error" else "ok")
"#;
    let ir = build_ir(src);
    let pads: Vec<&str> = ir.split("= landingpad ").skip(1).map(|rest| rest.split("  resume ").next().unwrap()).collect();
    assert!(!pads.is_empty());
    for pad in pads {
        for line in pad.lines().skip(1).map(str::trim).filter(|l| !l.is_empty()) {
            assert!(line == "cleanup" || line.contains("call void @"), "a cleanup block holds more than calls:\n{pad}");
        }
    }
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["error"]);
    }
}

#[test]
fn test_async_fault_releases_a_scalar_box_that_is_returned_or_stored() {
    // A boxed scalar with no `Release` in the function: it is returned, stored into a module `var`, pushed into an
    // array or stored into an object. The model owns it until one of those takes it, so a
    // fault before that point must free it.
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { push } from "std/array"

val mkBad = (): AnyVal => "text"

val returned = (a: AnyVal): AnyVal =>
  val x: AnyVal = 123456
  val y = a + x
  return x

val toGlobal = (a: AnyVal): AnyVal =>
  var g: AnyVal = 0
  val x: AnyVal = 123456
  g = x
  val y = a + 1
  return x

val toArray = (a: AnyVal, c: Boolean): AnyVal =>
  val x: AnyVal = 123456
  val arr: AnyVal[] = []
  if c then
    arr.push(x)
  else
    print("no")
  val y = a + 1
  return arr

val toObject = (a: AnyVal): AnyVal =>
  val x: AnyVal = 123456
  val o = { "k": x }
  val y = a + 1
  return o

print(if await(async((): AnyVal => returned(mkBad()))) is Error then "e1" else "ok1")
print(if await(async((): AnyVal => toGlobal(mkBad()))) is Error then "e2" else "ok2")
print(if await(async((): AnyVal => toArray(mkBad(), true))) is Error then "e3" else "ok3")
print(if await(async((): AnyVal => toArray(mkBad(), false))) is Error then "e4" else "ok4")
print(if await(async((): AnyVal => toObject(mkBad()))) is Error then "e5" else "ok5")
"#;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["e1", "e2", "e3", "no", "e4", "e5"]);
    }
}

#[test]
fn test_async_fault_releases_the_contents_of_a_captured_var_cell() {
    // A `var` a closure captures lives in a heap cell owned by the declaring frame: a fault inside the closure
    // unwinds through that frame, which must drop its reference to the cell and so the value the cell holds.
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length, push } from "std/array"
import { range, for } from "std/iter"

val boxed = (a: AnyVal, n: Int32): AnyVal =>
  var acc: AnyVal = 0
  range(0, n).for(i =>
    val x: AnyVal = 123456
    acc = acc + x
    acc = acc + a
  )
  return acc

val strings = (n: Int32, xs: Int32[]): Int32 =>
  var s = "start${n}"
  val parts: String[] = ["a${n}"]
  range(0, 3).for(i =>
    s = "${s}-${i}"
    parts.push(s)
    val oob = xs[i + 5]
  )
  return length(s) + length(parts)

print(if await(async((): AnyVal =>
  val bad: AnyVal = "text"
  return boxed(bad, 3)
)) is Error then "e1" else "ok1")
print(if await(async((): Int32 => strings(4, [1, 2, 3]))) is Error then "e2" else "ok2")
"#;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["e1", "e2"]);
    }
}

#[test]
fn test_async_fault_inside_a_tail_call_loop_releases_the_loop_owned_value() {
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length } from "std/array"

val walk = (acc: String, i: Int32, xs: Int32[]): String =>
  return if i == 10 then acc else walk("${acc}${xs[i]}", i + 1, xs)

val t = async((): Int32 => length(walk("s", 0, [1, 2, 3])))
print(if await(t) is Error then "t-error" else "t-ok")
"#;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["t-error"]);
    }
}

#[test]
fn test_async_fault_in_dynamic_arithmetic_releases_the_boxed_scalar_operand() {
    // The literal operand of a dynamic `AnyVal` operation is boxed into a real allocation (outside the small-int
    // cache); the fault unwinds before the operation releases it.
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"

val mkBad = (): AnyVal => "text"
val addInt = (a: AnyVal): AnyVal => a + 123456
val mulFloat = (a: AnyVal): AnyVal => a * 3.5
val subBig = (a: AnyVal): AnyVal => a - 9999999999

val p1 = async((): AnyVal => addInt(mkBad()))
val p2 = async((): AnyVal => mulFloat(mkBad()))
val p3 = async((): AnyVal => subBig(mkBad()))
print(if await(p1) is Error then "e1" else "ok1")
print(if await(p2) is Error then "e2" else "ok2")
print(if await(p3) is Error then "e3" else "ok3")
"#;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["e1", "e2", "e3"]);
    }
}

#[test]
fn test_sum_read_back_from_an_untyped_object_does_not_leak_per_call() {
    // `cursor["node"]` reads a sum out of a record held as a boxed map: a new +1 node per read.
    assert_no_per_call_leak(|n| format!(r#"import {{ range, for }} from "std/iter"
type Num = {{ "kind": "num", "value": Int32 }}
type Add = {{ "kind": "add", "l": Expr, "r": Expr }}
type Expr = Num | Add
val run = (i: Int32): Int32 =>
  val tree: Expr = {{ "kind": "add", "l": {{ "kind": "num", "value": i }}, "r": {{ "kind": "num", "value": 1 }} }}
  val cursor = {{ "node": tree, "pos": i }}
  val back: Expr = cursor["node"]
  return match back
    is Num => back["value"]
    is Add => 2
range(0, {n}).for(i => run(i))
"#), "sum_untyped_obj");
}

#[test]
fn test_sum_node_stored_into_a_map_does_not_leak_per_call() {
    // `m[k] = node` materialises the node into a map; the node itself stays owned by the caller.
    assert_no_per_call_leak(|n| format!(r#"import {{ range, for }} from "std/iter"
type Sh = {{ "k": "c", "r": Int32 }} | {{ "k": "s", "w": Int32, "h": Int32 }}
val mkSh = (i: Int32): Sh => if i % 2 == 0 then {{ "k": "c", "r": i }} else {{ "k": "s", "w": i, "h": 2 }}
val area = (s: Sh | Null): Int32 =>
  return match s
    is {{ "k": "c" }} => 1
    else => 2
var m: {{ String: Sh }} = {{ "a": mkSh(1) }}
range(0, {n}).for(i =>
  m["a"] = mkSh(i)
  val back = m["a"]
  return area(back)
)
"#), "sum_into_map");
}

#[test]
fn test_anyval_record_narrowed_into_a_typed_map_does_not_leak_per_call() {
    // A packed record held in an `AnyVal` reaches a `{ String: Int32 } | Null` parameter through `lin_to_map`,
    // a fresh map the narrowed read must own; a real map payload is retained, not borrowed.
    assert_no_per_call_leak(|n| format!(r#"import {{ range, for }} from "std/iter"
type Q = {{ "a": Int32, "b": Int32 }}
val q: Q = {{ "a": 1, "b": 2 }}
val j: AnyVal = q
val f = (mm: {{ String: Int32 }} | Null): Int32 =>
  val m = mm ?? {{}}
  return m["a"] ?? 0
range(0, {n}).for(i => f(j))
"#), "anyval_to_map");
}

#[test]
fn test_keyed_store_into_a_non_object_anyval_releases_the_value() {
    // The receiver of `a["k"] = v` is a string or a number at runtime: the write is dropped, and the store's
    // reference on a concrete heap value must still be released. A real map receiver and a borrowed string value
    // keep their behaviour.
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"

val text: AnyVal = "text"
val num: AnyVal = 5
val obj: AnyVal = { "a": 1 }

val setk = (a: AnyVal, s: String, n: Int32): Int32 =>
  a["k"] = s
  a["j"] = "v${n}"
  a["l"] = ["x${n}", "y"]
  return n

print("${setk(text, "borrowed", 3)} ${setk(num, "borrowed", 4)} ${setk(obj, "borrowed", 5)}")
print(toString(obj["j"]))
"#;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["3 4 5", "v5"]);
    }
}

// #836: a module-level `var` reassigned inside the callback of a loop that iterates the value it held when the loop
// started. The read of the slot is borrowed, so the store inside the loop freed the array under the iteration.
#[test]
fn test_global_var_reassigned_inside_the_loop_over_its_old_value() {
    let array = r#"import { print } from "std/io"
import { for } from "std/iter"
import { length } from "std/array"
type Trip = { "id": Int32, "name": String }
val mk = (i: Int32): Trip => { "id": i, "name": "t${i}" }
var trips: Trip[] = [mk(1), mk(2), mk(3)]
var total = 0
trips.for(tr =>
  trips = [mk(100)]
  total = total + tr["id"] + length(tr["name"])
)
print(total)
print(trips[0]["id"])
"#;
    let scalars = r#"import { print } from "std/io"
import { for } from "std/iter"
var xs: Int32[] = [1, 2, 3, 4]
var sum = 0
xs.for(x =>
  xs = [x * 10]
  sum = sum + x
)
print(sum)
print(xs[0])
"#;
    let strings = r#"import { print } from "std/io"
import { for } from "std/iter"
import { length } from "std/array"
var names: String[] = ["a", "bb", "ccc"]
var total = 0
names.for(n =>
  names = ["z"]
  total = total + length(n)
)
print(total)
"#;
    let map = r#"import { print } from "std/io"
import { for } from "std/iter"
import { keys } from "std/object"
type Row = { "n": Int32, "label": String }
var m: { String: Row } = { "a": { "n": 1, "label": "x" }, "b": { "n": 2, "label": "y" } }
var total = 0
keys(m).for(k =>
  val r = m[k]
  m = { "c": { "n": 3, "label": "z" } }
  total = total + (r["n"] ?? 0)
)
print(total)
"#;
    let record = r#"import { print } from "std/io"
import { for } from "std/iter"
import { length } from "std/array"
type Box = { "items": String[], "tag": String }
var b: Box = { "items": ["p", "qq", "rrr"], "tag": "one" }
var total = 0
b["items"].for(s =>
  b = { "items": ["new"], "tag": "two" }
  total = total + length(s)
)
print(total)
print(b["tag"])
"#;
    let cell = r#"import { print } from "std/io"
import { for } from "std/iter"
import { length } from "std/array"
val f = (): Int32 =>
  var xs: String[] = ["a", "bb", "ccc"]
  var total = 0
  xs.for(x =>
    xs = ["z"]
    total = total + length(x)
  )
  return total + length(xs)
print(f())
"#;
    let cases: [(&str, &str, Vec<&str>); 6] = [
        ("array", array, vec!["12", "100"]),
        ("scalars", scalars, vec!["10", "40"]),
        ("strings", strings, vec!["6"]),
        ("map", map, vec!["1"]),
        ("record", record, vec!["6", "two"]),
        ("cell", cell, vec!["7"]),
    ];
    for (name, src, expected) in cases {
        assert_eq!(run(src), expected, "{name}");
        assert_eq!(run_rc_exact(src), expected, "{name} under the exact verifier");
        if let Some(out) = run_asan_case_full(src, None, true, true, true) {
            assert_eq!(out, expected, "{name} under ASan");
        }
    }
}

// #836 adversarial follow-ups: deeper views, a callee that reassigns the global, `while`/`reduce`/`map` callbacks,
// map and sum-typed globals.
#[test]
fn test_global_var_reassigned_inside_the_loop_variants() {
    let cases: Vec<(&str, &str, Vec<&str>)> = vec![
        (
            "deep_view",
            r#"import { print } from "std/io"
import { for, reduce, map, while } from "std/iter"
import { length } from "std/array"
type In = { "y": String[], "n": Int32 }
type B = { "x": In, "t": String }
val mkb = (i: Int32): B => { "x": { "y": ["a${i}", "bb${i}", "ccc${i}"], "n": i }, "t": "t${i}" }
var b: B = mkb(1)
var total = 0
b["x"]["y"].for(s =>
  b = mkb(2)
  total = total + length(s)
)
print(total)
print(b["t"])
"#,
            vec!["9", "t2"],
        ),
        (
            "closure_clobbers",
            r#"import { print } from "std/io"
import { for } from "std/iter"
import { length } from "std/array"
var xs: String[] = ["a", "bb", "ccc", "dddd"]
var total = 0
val clobber = (): Int32 =>
  xs = ["z"]
  return 0
xs.for(x =>
  val z = clobber()
  total = total + length(x) + z
)
print(total)
"#,
            vec!["10"],
        ),
        (
            "while_reduce_map",
            r#"import { print } from "std/io"
import { for, while, reduce, map } from "std/iter"
import { length } from "std/array"
var xs: String[] = ["a", "bb", "ccc", "dddd"]
var total = 0
xs.while(x =>
  xs = ["z"]
  total = total + length(x)
  return total < 5
)
print(total)
var ys: String[] = ["a", "bb", "ccc", "dddd"]
val r = ys.reduce(0, (acc, y) =>
  ys = ["q"]
  return acc + length(y)
)
print(r)
var zs: String[] = ["a", "bb", "ccc", "dddd"]
val m = zs.map(z =>
  zs = ["q"]
  return "${z}!"
)
print(m)
"#,
            vec!["6", "10", "[\"a!\", \"bb!\", \"ccc!\", \"dddd!\"]"],
        ),
        (
            "sum_typed",
            r#"import { print } from "std/io"
import { for } from "std/iter"
import { length } from "std/array"
type Shape = { "kind": "circle", "r": Int32, "name": String } | { "kind": "sq", "s": Int32, "name": String }
var shapes: Shape[] = [{ "kind": "circle", "r": 1, "name": "c1" }, { "kind": "sq", "s": 2, "name": "s1" }]
var total = 0
shapes.for(s =>
  shapes = [{ "kind": "sq", "s": 9, "name": "new" }]
  total = total + length(s["name"])
)
print(total)
var one: Shape = { "kind": "circle", "r": 1, "name": "hello" }
val items: String[] = ["a", "b"]
items.for(i =>
  val n = one["name"]
  one = { "kind": "sq", "s": 3, "name": "world!" }
  print(n)
)
"#,
            vec!["4", "hello", "world!"],
        ),
        (
            "map_and_nested",
            r#"import { print } from "std/io"
import { for, find, some, range } from "std/iter"
import { length } from "std/array"
import { keys } from "std/object"
type Row = { "n": Int32, "label": String }
var m: { String: Row } = { "a": { "n": 1, "label": "x" }, "b": { "n": 2, "label": "y" } }
var total = 0
val r = keys(m).find(k =>
  val row = m[k]
  m = { "c": { "n": 3, "label": "zzz" } }
  total = total + length(row["label"])
  return total > 0
)
print(r)
print(total)
var tbl: { String: String[] } = { "a": ["p", "qq"], "b": ["r"] }
tbl["a"].for(s =>
  tbl = { "z": ["new"] }
  print(s)
)
var nested: { String: { String: Row } } = { "a": { "b": { "n": 5, "label": "deep" } } }
val inner = nested["a"]
keys(nested["a"] ?? {}).for(k =>
  nested = {}
  print(k)
)
nested = { "a": { "b": { "n": 5, "label": "deep" } } }
val row2 = nested["a"]["b"]
nested = {}
print(row2["label"])
"#,
            vec!["a", "1", "p", "qq", "b", "deep"],
        ),
    ];
    for (name, src, expected) in cases {
        assert_eq!(run(src), expected, "{name}");
        assert_eq!(run_rc_exact(src), expected, "{name} under the exact verifier");
        if let Some(out) = run_asan_case_full(src, None, true, true, true) {
            assert_eq!(out, expected, "{name} under ASan");
        }
    }
}

/// A heap field projected out of a locally bound `AnyVal` and returned (`s["blocks"]`) stays alive
/// for the caller. The container used to be released before the projection was cloned for the
/// result, so the array read back with length 0 (formerly docs-site KNOWN_ISSUES #2; the docs
/// builder's `parseBlocks` returned `concat([], ...)` to avoid it).
#[test]
fn test_returned_projection_of_local_anyval_outlives_its_container() {
    let src = r##"import { print } from "std/io"
import { length } from "std/array"
import { range, for } from "std/iter"
val mk = (i: Int32): AnyVal => { "blocks": [{ "k": "a${i}" }, { "k": "b${i}" }], "tag": "t${i}" }
val blocks = (i: Int32): AnyVal =>
  val s = mk(i)
  return s["blocks"]
var total = 0
range(0, 2000).for(i =>
  val b = blocks(i)
  total = total + length(b)
)
print(total)
print(blocks(7)[1]["k"])
"##;
    let expected = vec!["4000", "b7"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

/// A recursive call inside a string interpolation keeps its sibling substring locals alive (the
/// docs builder's `processLinks` shape; it used to bind the recursive result to a `val` first).
#[test]
fn test_recursive_call_inside_interpolation_keeps_sibling_locals() {
    let src = r##"import { print } from "std/io"
import { substring, indexOf } from "std/string"
import { length } from "std/array"
import { range, for } from "std/iter"
val links = (text: String): String =>
  val mid = indexOf(text, "](")
  return if mid == -1 then
    text
  else
    val before = substring(text, 0, mid)
    val after = text.substring(mid + 2, text.length())
    val open = indexOf(before, "[")
    val close = indexOf(after, ")")
    if open == -1 || close == -1 then
      text
    else
      val prefix = substring(before, 0, open)
      val label = before.substring(open + 1, before.length())
      val url = substring(after, 0, close)
      val rest = after.substring(close + 1, after.length())
      "${prefix}<a href=\"${url}\">${label}</a>${links(rest)}"
var n = 0
range(0, 500).for(i =>
  n = n + links("x [a${i}](u${i}) y [b](v) z [c${i}](w)").length()
)
print(n)
print(links("see [one](1) and [two](2)!"))
"##;
    let expected = vec!["33670", "see <a href=\"1\">one</a> and <a href=\"2\">two</a>!"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

/// `for` over an array of heap elements releases them: each iteration builds two computed strings,
/// pushes them and walks the array (formerly docs-site KNOWN_ISSUES #3, a leak of every element).
#[test]
fn test_for_over_heap_element_array_does_not_leak_per_iteration() {
    assert_no_per_call_leak(|n| format!(r#"import {{ range, for }} from "std/iter"
import {{ push, length }} from "std/array"
import {{ print }} from "std/io"
var total = 0
range(0, {n}).for(i =>
  var parts: String[] = []
  push(parts, "${{i}}x")
  push(parts, "${{i}}y")
  var acc = ""
  parts.for(s => acc = "${{acc}}${{s}}")
  total = total + acc.length()
)
print(total)
"#), "for_heap_elems");
}

// Arrays whose ELEMENTS are heap values (strings, nested arrays, objects) must compare
// STRUCTURALLY, like the top-level object/array equality above. `lin_array_eq`
// (lin-runtime/src/array.rs) now recurses via `lin_tagged_eq` per element, so two
// distinct-but-equal heap elements (e.g. two "a" strings) compare equal. Scalar-element
// arrays are unaffected (their payloads are inline values, compared by value).
#[test]
fn test_array_equality_with_heap_elements() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

print(toString(["a", "b"] == ["a", "b"]))
print(toString(["a", "b"] == ["a", "c"]))
print(toString([[1, 2], [3]] == [[1, 2], [3]]))
print(toString([[1], [2, 3]] == [[1], [2, 4]]))
print(toString([{ "k": 1 }] == [{ "k": 1 }]))
print(toString([{ "k": 1 }] == [{ "k": 2 }]))
"#);
    assert_eq!(output, vec!["true", "false", "true", "false", "true", "false"]);
}

// Regression: a fresh-alloc heap literal (array/object) passed to an AnyVal/union parameter,
// where the call RESULT ESCAPES (is returned / outlives the literal), must NOT have its
// backing store released at the caller's scope exit while the escaping result still aliases
// it. The lowerer registers the literal as owned in the caller scope and would release it on
// exit; ownership must instead transfer into the escaping result (the eventual owner releases
// it). Previously the premature scope-release fired, corrupting the array's length header and
// crashing the returned value's later use with `capacity overflow` (a use-after-free).
// Covers the array passthrough (identity `(acc) => acc`) and the accumulator-threading idiom
// (recursive `build(i, n, acc)` returning the threaded `acc`).
#[test]
fn test_fresh_heap_arg_to_json_param_escapes_no_uaf() {
    // Array passthrough: `id([1, 2])` returned out of `wrap`.
    let passthrough = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val id = (acc: AnyVal): AnyVal => acc
val wrap = (): AnyVal => id([1, 2])
print(toString(wrap()))
"#);
    assert_eq!(passthrough, vec!["[1, 2]"]);

    // Accumulator-threading: `build(0, n, [])` returns the threaded `acc`.
    let accumulator = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"

val build = (i: Int32, n: Int32, acc: AnyVal): AnyVal =>
  return if i >= n then acc
  else
    push(acc, i * i)
    build(i + 1, n, acc)
val squares = (n: Int32): AnyVal => build(0, n, [])
print(toString(squares(4)))
"#);
    assert_eq!(accumulator, vec!["[0, 1, 4, 9]"]);

    // Result BOUND to a `val` and then returned (block-scope escape, not just direct return) —
    // the literal is owned in the block scope, so the block's own scope-release must also
    // transfer ownership into the escaping result, not just the function-return release.
    let bound = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val id = (acc: AnyVal): AnyVal => acc
val wrap = (): AnyVal =>
  val x = id([1, 2])
  return x
print(toString(wrap()))
"#);
    assert_eq!(bound, vec!["[1, 2]"]);

    // INDIRECT (closure-value) call: the literal escapes through a call whose callee is a
    // closure value (`f`), not a statically-known function.
    let indirect = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val makeId = () => (acc: AnyVal): AnyVal => acc
val wrap = (): AnyVal =>
  val f = makeId()
  return f([1, 2])
print(toString(wrap()))
"#);
    assert_eq!(indirect, vec!["[1, 2]"]);

    // Fresh object literal carrying a nested array, passed through and returned — the nested
    // payload must survive too (a shallow box-aliasing guard would free the inner array early).
    let nested = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val id = (acc: AnyVal): AnyVal => acc
val wrap = (): AnyVal => id({ "items": [1, 2, 3] })
print(toString(wrap()))
"#);
    assert_eq!(nested, vec![r#"{"items": [1, 2, 3]}"#]);

    // TRANSIENT result (consumed, not escaped) must still be released normally — guards against
    // the keep-expansion over-suppressing the literal release and leaking.
    let transient = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

val id = (acc: AnyVal): AnyVal => acc
val use = (): Int32 =>
  val x = id([1, 2])
  return length(x)
print(toString(use()))
"#);
    assert_eq!(transient, vec!["2"]);
}

// Regression (captured-cell free): `map` uses a `var i` cell captured by its inner `.for`
// closure. The cell + its value were leaked on every `map` call (a per-call ~31 B leak; in a
// hot loop, unbounded RSS growth). The lowerer now frees provably-non-escaping captured cells
// at the creating function's scope exit (the closure is a synchronous, non-retained combinator
// callback argument, so it can't outlive the call). This is the discarded-map-in-loop leak
// case: it must still produce the CORRECT count, and a wrong (over-eager) free would be a
// use-after-free crashing or corrupting `map`'s accumulator.
#[test]
fn test_map_in_loop_discarded_cell_free() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map } from "std/iter"

val outer = range(0, 5000)
var c = 0
outer.for(i =>
  val m = [1, 2, 3].map(x => x + 1)
  c = c + 1
)
print(toString(c))
"#);
    assert_eq!(output, vec!["5000"]);
}

// Regression (captured-cell free correctness): every combinator whose stdlib body uses a `var`
// cell (map/filter/reduce/find/some/every) must still produce correct results after the cell
// free is applied — a wrong free would corrupt or crash them.
#[test]
fn test_combinators_with_var_cells_correct_after_free() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, reduce, find, some, every } from "std/iter"

print(toString([1, 2, 3].map(x => x * 2)))
print(toString([1, 2, 3, 4].filter(x => x > 2)))
print(toString([1, 2, 3, 4].reduce(0, (a, b) => a + b)))
print(toString([1, 2, 3, 4].find(x => x > 2)))
print(toString([1, 2, 3].some(x => x > 2)))
print(toString([1, 2, 3].every(x => x > 0)))
"#);
    assert_eq!(output, vec!["[2, 4, 6]", "[3, 4]", "10", "3", "true", "true"]);
}

// Regression (nested-combinator-in-closure iterable leak): a FRESH combinator iterable
// (`range`/`map`/…) consumed by `.for`/`.while` INSIDE A CLOSURE BODY — e.g. the inner
// `range(0,50).for(...)` of `range(0,30).for(round => range(0,50).for(...))` — was never
// released. The fresh inner array was registered owned in the closure body scope, but the
// `for` result's transfer-on-escape alias (recorded for ANY boxed fresh-alloc arg) wrongly
// added it to the body-scope keep-set whenever the inner `for` was the closure's return
// expression — so the body-scope pop SKIPPED its release and the array leaked every outer
// iteration (~456 KB / 50 scans in the RAPTOR repro). Fix: only record the transfer-on-escape
// alias when the call RESULT is a union/AnyVal (the only thing a borrowed AnyVal param can be
// returned as) — `for`/`while` return `Null` and never hand the iterable back, so its box is a
// pure borrow already balanced by the shell free + arg-scope release. ASan is the leak guard
// (this asserts the nested loop still computes correctly — no over-release / double-free).
#[test]
fn test_nested_combinator_iterable_in_closure_no_leak() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, while, map, range } from "std/iter"

val scan = (): Int32 =>
  var acc = 0
  range(0, 30).for(round =>
    range(0, 50).for(stop => acc = acc + stop)
  )
  return acc

// fresh `map` inner iterable
val scanMap = (): Int32 =>
  var acc = 0
  range(0, 30).for(round =>
    range(0, 50).map(x => x + 1).for(stop => acc = acc + stop)
  )
  return acc

// `.while` inner over a fresh range
val scanWhile = (): Int32 =>
  var acc = 0
  range(0, 30).for(round =>
    range(0, 50).while(stop =>
      acc = acc + stop
      return true
    )
  )
  return acc

print(toString(scan()))
print(toString(scanMap()))
print(toString(scanWhile()))
"#);
    // scan: 30 * sum(0..49) = 30 * 1225 = 36750
    // scanMap: 30 * sum(1..50) = 30 * 1275 = 38250
    // scanWhile: same as scan = 36750
    assert_eq!(output, vec!["36750", "38250", "36750"]);
}

// Path-8 Step 8.1: a heap-FIELD (String) record fused chain — the per-element materialize retains the
// String field and `lin_sealed_release` releases it; the fused path must keep that RC balanced. id>1
// keeps trips 2,3 → dist 4,6 → 10. (ASan scaling is the leak guard; this pins
// the value, which a wrong heap-field RC free would corrupt.)
#[test]
fn test_fused_heap_field_record_chain() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, reduce } from "std/iter"

type Trip = { "id": Int32, "name": String, "dist": Int32 }
val trips: Trip[] = [
  { "id": 0, "name": "a", "dist": 0 },
  { "id": 1, "name": "b", "dist": 2 },
  { "id": 2, "name": "c", "dist": 4 },
  { "id": 3, "name": "d", "dist": 6 }
]
val total = trips.filter(t => t["id"] > 1).map(t => t["dist"]).reduce(0, (a, x) => a + x)
print(toString(total))
"#);
    assert_eq!(output, vec!["10"]);
}

#[test]
fn test_dynamic_json_arith_cmp_eq_operand_box_no_leak() {
    // RAPTOR leak #4: the TaggedVal* OPERAND shell freshly boxed to dispatch a tagged
    // arith/cmp/eq op (`lin_tagged_arith` / `lin_tagged_cmp` / `lin_tagged_eq`) — which only
    // READ their operands — was never reclaimed, leaking one 16-byte shell per op in hot loops.
    // The fix reclaims the shell (shell-only `lin_tagged_free_box` / IR `FreeBoxShell`); a WRONG
    // free would double-free the operand's inner (e.g. the borrowed string literal `"pass"`) and
    // crash. ASan (CI asan leg) is the leak/double-free guard; this asserts the arithmetic and
    // comparison results stay correct under the new frees. Covers: union+concrete arith (acc +
    // literal, grows past the small-int cache), dynamic float arith, union < concrete cmp, and
    // union == string-literal eq (the borrowed-string operand-shell case).
    let output = run(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { toString } from "std/string"
val rec: AnyVal = { "f": 2.5, "status": "pass" }
val arith = (): AnyVal =>
  var acc: AnyVal = 0
  range(0, 50).for(_ => acc = acc + 100000)
  return acc
val floats = (): AnyVal =>
  var f: AnyVal = rec["f"]
  range(0, 4).for(_ => f = f + 1.5)
  return f
val cmp = (): Int32 =>
  var hits: Int32 = 0
  range(0, 50).for(_ => if rec["f"] < 999999 then hits = hits + 1 else hits = hits)
  return hits
val eqstr = (): Int32 =>
  var c: Int32 = 0
  range(0, 50).for(_ => if rec["status"] == "pass" then c = c + 1 else c = c)
  return c
print(toString(arith()))
print(toString(floats()))
print("${cmp()}")
print("${eqstr()}")
"#);
    assert_eq!(output, vec!["5000000", "8.5", "50", "50"]);
}

#[test]
fn test_index_place_narrowing_else_branch_and_no_leak() {
    // Two soundness facets of index-place narrowing:
    //   (a) `== null` narrows the ELSE branch to non-null: `if m[k] == null then [] else m[k]`
    //       reads `m[k]` as `Int32[]` in the else arm.
    //   (b) the narrowing does NOT leak past the `if` — a bare `m[k]` afterwards is still
    //       `Int32[] | Null`, which the `length` arg accepts (length is total) but a `T[]`-typed
    //       binding would reject. Here we just confirm the else-branch read compiles + runs.
    let output = run(r#"import { length } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"

var m: { String: Int32[] } = {}
m["x"] = [9, 8, 7]
val a: Int32[] = if m["x"] == null then [] else m["x"]
print(toString(length(a)))
"#);
    assert_eq!(output, vec!["3"]);
}

#[test]
fn test_index_place_narrowing_does_not_leak_past_if() {
    // The narrowing must be scoped to the matched branch: a read of `m[k]` OUTSIDE the `if` keeps
    // its `T | Null` type, so assigning it to a `T[]` binding is still a type error. Guards against
    // the index narrowing leaking into following statements.
    let err = run_expect_err(r#"import { print } from "std/io"
var m: { String: Int32[] } = {}
val a: Int32[] = if m["x"] != null then m["x"] else []
val b: Int32[] = m["x"]
print(toString(a))
"#);
    assert!(
        err.contains("Int32[] | Null") || err.contains("got Int32[] | Null"),
        "expected a non-narrowed `Int32[] | Null` error outside the if, got:\n{err}"
    );
}

#[test]
fn test_assign_narrowing_does_not_leak_past_block() {
    // Soundness: an assignment-narrowing established INSIDE an `if` block must not leak past it. A
    // read of `m[k]` after the block re-widens to `String[] | Null`.
    let err = run_expect_err(r#"import { push } from "std/array"
val f = (m: { String: String[] }, k: String): String[] =>
  if k != "" then
    m[k] = m[k] ?? []
    m[k].push("inside")
  val b: String[] = m[k]
  return b
"#);
    assert!(
        err.contains("String[] | Null"),
        "expected re-widened `String[] | Null` after the block, got:\n{err}"
    );
}

#[test]
fn test_missing_foreign_library_gives_jargon_free_build_error() {
    // A foreign import of a library file that does not exist must fail with a clean, user-facing
    // message that NAMES the missing library and contains NO linker/`ld:` jargon.
    let dir = std::env::temp_dir().join(format!("lin_missing_foreign_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(
        dir.join("main.lin"),
        concat!(
            "import { print } from \"std/io\"\n",
            "import foreign \"./libnope_does_not_exist.so\"\n",
            "  val nope: (Int32) => Int32\n",
            "print(nope(1))\n",
        ),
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
    let lowered = combined.to_lowercase();
    assert!(
        !lowered.contains("linker") && !lowered.contains("ld:") && !lowered.contains("collect2"),
        "build error must be free of linker jargon, got: {combined}"
    );
    assert!(
        combined.contains("could not build your program"),
        "expected the jargon-free top line, got: {combined}"
    );
}

// ADR-012: an evidence-free empty array literal (no annotation, no contextual type, no contents)
// cannot infer its element type and must be a compile error pointing the user at an annotation.
#[test]
fn test_context_free_empty_array_errors() {
    let err = run_expect_err(r#"import { print } from "std/io"
val xs = []
print("unreachable")
"#);
    assert!(
        err.contains("cannot infer the element type of an empty array literal"),
        "expected the empty-array annotation error, got: {err}"
    );
}

// ADR-012: same for an evidence-free empty map/object literal.
#[test]
fn test_context_free_empty_object_errors() {
    let err = run_expect_err(r#"import { print } from "std/io"
val m = {}
print("unreachable")
"#);
    assert!(
        err.contains("cannot infer the value type of an empty map/object literal"),
        "expected the empty-map annotation error, got: {err}"
    );
}

// ADR-012: a `var` (mutable) evidence-free empty literal must error the same way.
#[test]
fn test_context_free_empty_var_errors() {
    let err = run_expect_err(r#"import { print } from "std/io"
var xs = []
print("unreachable")
"#);
    assert!(
        err.contains("cannot infer the element type of an empty array literal"),
        "expected the empty-array annotation error for a var, got: {err}"
    );
}

#[test]
fn test_array_allocate_filled_concrete_heap_no_double_free() {
    // Regression (heap UAF): `arrayAllocateFilled(n, <heap value>)` stores the SAME heap value
    // into all n slots, so each slot needs its own reference — else releasing the result frees
    // the shared value n times (double-free / heap-use-after-free, caught by ASan, intermittent
    // under cargo test). When the wrapper became generic, a CONCRETE heap fill (`[1,2]`, a
    // `String`) monomorphized to a non-union element type and bypassed the per-slot retain that
    // the old `fill: AnyVal` path always took. The fix retains per slot for any heap-payload fill
    // (`ty_is_concrete_rc` || boxed union). This builds and DROPS such arrays in a loop so a
    // missing retain corrupts the heap; correctness of the printed values is the visible check.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { arrayAllocateFilled } from "std/array"
import { range, for } from "std/iter"

val make = (): Null =>
  val arrs = arrayAllocateFilled(3, [1, 2])
  val strs = arrayAllocateFilled(2, "shared")
  print("${arrs[0].toString()} ${strs[1]}")

range(0, 4).for(_ => make())
print("ok")
"#);
    assert_eq!(
        output,
        vec!["[1, 2] shared", "[1, 2] shared", "[1, 2] shared", "[1, 2] shared", "ok"]
    );
}

#[test]
fn test_iterator_arg_to_array_param_free_call() {
    // Regression: the free-function form `map(range(0,n), f)` rejected a `range` result
    // (`Iterator<Int32>`) against `map`'s `T[]` param with "Argument 1 has type Iterator<Int32>,
    // expected Int32[]" (and a spurious "Undefined variable" cascade from the dropped binding),
    // even though the equivalent dot form `range(0,n).map(f)` was accepted and the spec (§17.6)
    // says the iterator functions accept "an array or an Iterator<T>". A function call argument
    // of `Iterator<T>` is now accepted where an `Array<U>` param is expected, so `f(x,y)` and
    // `x.f(y)` agree. Plain assignment (`val a: Int32[] = range(..)`) still rejects.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { map, filter, reduce, range } from "std/iter"

val a = map(range(0, 5), i => i * 10)
print("${toString(length(a))} ${toString(a[0])} ${toString(a[4])}")

val b = filter(range(0, 6), i => i % 2 == 0)
print("${toString(length(b))} ${toString(b[0])} ${toString(b[2])}")

val s = reduce(range(1, 5), 0, (acc, i) => acc + i)
print(toString(s))
"#);
    assert_eq!(output, vec!["5 0 40", "3 0 4", "10"]);
}

#[test]
fn test_typed_closure_entry_does_not_leak() {
    // Live allocations must not grow with the number of calls (the program has a fixed one-off
    // overhead independent of the loop count).
    let few = live_allocs_with_leak_runtime(&TYPED_CLOSURE_SRC, "typed_closure_a");
    let many = live_allocs_with_leak_runtime(&TYPED_CLOSURE_SRC.replace("range(0, 6)", "range(0, 600)"), "typed_closure_b");
    if std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_some() {
        assert!(few.is_some() && many.is_some(), "LIN_REQUIRE_LEAKCOUNT_RUNTIME is set but the leak-count runtime is not built");
    }
    if let (Some(few), Some(many)) = (few, many) {
        assert_eq!(few, many, "typed closure calls leaked per call");
    }
}

#[test]
fn test_map_overwrite_with_own_sole_owned_value_asan() {
    // `m[k] = m[k]` on a map that is the sole owner of a runtime-built String: the overwrite must
    // retain the new payload before releasing the old, and a value read from the map itself must
    // survive growth and the MIXED switch.
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
var m: { String: String | Null } = {}
m["k"] = "heap-${toString(12345)}"
m["k"] = m["k"]
range(0, 100).for(i =>
  m["n${toString(i)}"] = m["k"]
)
print(m["k"])
print(m["n99"])
"#;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(output, vec!["heap-12345", "heap-12345"]);
    }
}

#[test]
fn test_typed_map_string_values_rc() {
    // String (heap) values exercise the map's value retain/release discipline (mirrors
    // lin_object_set's). Building/freeing many maps with heap values that share a string would
    // surface an RC imbalance as a crash; a stable checksum confirms balance.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val loop = (i: Int64, acc: Int64): Int64 =>
  return if i == 0i64 then acc
  else
    var m: { String: String } = {}
    m["k"] = "value"
    m["k2"] = "value2"
    val a = m["k"]
    val n = match a
      is String => if a == "value" then 1i64 else 0i64
      else => 0i64
    loop(i - 1i64, acc + n)

print(toString(loop(20000i64, 0i64)))
"#);
    // Each iter contributes 1 when m["k"] reads back "value"; 20000 iters -> 20000.
    assert_eq!(output, vec!["20000"]);
}

#[test]
fn test_inline_object_rc_field_construction() {
    // Phase 2 of the static-record optimization: a no-spread object literal whose fields are
    // all scalar OR concrete heap (Str/Array/Object) is constructed via INLINE entry stores
    // (key/tag/payload + one lin_rc_retain per heap field) instead of per-field
    // lin_object_set_fresh. The retain must EXACTLY mirror retain_tagged_payload, or a value
    // stored into the object is over-/under-counted → use-after-free or double-free.
    //
    // This builds 50k objects in a tail-recursive loop, each holding the SAME shared string in
    // two slots (refcount +2 per object, -2 on free) plus a fresh array and a nested object.
    // It reads every field back and folds them into a checksum. If the inline retain count were
    // wrong the shared string or a freed array element would corrupt long before the loop ends;
    // a stable, correct checksum across 50k build/free cycles confirms the RC accounting.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

val shared = "shared-string-value"
val loop = (i: Int64, acc: Int64): Int64 =>
  return if i == 0i64 then acc
  else
    val rec = { "a": shared, "b": shared, "tags": [i, i + 1i64], "n": i }
    loop(i - 1i64, acc + rec["n"] + length(rec["tags"]))

print(toString(loop(50000i64, 0i64)))
"#);
    // sum_{i=1..50000} (i + 2) = (50000*50001/2) + 2*50000 = 1250025000 + 100000 = 1250125000
    assert_eq!(output, vec!["1250125000"]);
}

/// The CSV field intern table's immortal strings are reachable only through a thread-local table, so
/// the ASan runtime must register them as roots or LeakSanitizer reports them at exit.
#[test]
fn test_csv_interned_fields_are_not_reported_as_a_leak() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { recordRows } from "std/csv"
import { readStream } from "std/stream"
import { writeFile } from "std/fs"
import { reduce } from "std/iter"

val run = (path: String): String =>
  writeFile(path, "a,b\nx1,y1\nx2,y2\nx1,y3\n")
  val outcome = readStream(path)
    .recordRows()
    .reduce("", (acc, rec) => "${acc}${rec["a"]}${rec["b"]};")
  return match outcome
    is Error => "ERR"
    else => outcome
print(run("{CSV}"))
"#;
    let require = std::env::var_os("LIN_REQUIRE_ASAN_RUNTIME").is_some();
    assert!(!require || leak_runtime::fresh_asan_runtime().is_some(), "LIN_REQUIRE_ASAN_RUNTIME is set but the ASan runtime is not built");
    let csv = workspace_root().join(format!("target/lin_csv_intern_leak_{}.csv", TEST_COUNTER.fetch_add(1, Ordering::SeqCst)));
    let result = run_asan_case(&src.replace("{CSV}", csv.to_str().unwrap()), true, true);
    let _ = fs::remove_file(&csv);
    if let Some(output) = result {
        assert_eq!(output, vec!["x1y1;x2y2;x1y3;"]);
    }
}

// #510: `make_response_object` stored a fresh empty `headers` map in the response with `lin_map_set`
// (which retains it) and never dropped its own +1, so every `fetch`/`fetchWith`/`fetchJson`/
// `postJson` response leaked that map (2 allocations). Live allocations must not grow with the
// number of requests. A loopback server answers every request (blocking accept, no timeout).
#[test]
fn test_http_responses_do_not_leak_per_call() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            // Read the head and any Content-Length body before answering, so the client never
            // sees a reset.
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..i]).to_ascii_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= i + 4 + len {
                        break;
                    }
                }
            }
            let body = r#"{"ok": 1}"#;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    let prog = |n: u32| format!(r#"import {{ fetch, fetchWith, fetchJson, postJson }} from "std/http"
import {{ range, for }} from "std/iter"

val url = "http://127.0.0.1:{port}/x"
range(0, {n}).for(i => fetch(url))
range(0, {n}).for(i => fetchWith(url, {{ "method": "PUT", "headers": {{}}, "body": "x" }}))
range(0, {n}).for(i => fetchJson(url))
range(0, {n}).for(i => postJson(url, {{ "a": 1 }}))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(2), "http_resp_a"),
        live_allocs_with_leak_runtime(&prog(8), "http_resp_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with request count ({a} -> {b}): per-response leak");
}

// #500: `json_to_tagged` copied each array element into the array and leaked the element's 16-byte
// box shell, one allocation per element per parse. Live allocations must not grow with the number
// of parses. This covers top-level arrays, arrays in record fields, nested arrays and null elements.
#[test]
fn test_parse_json_with_arrays_does_not_leak_per_call() {
    let prog = |n: u32| format!(r#"import {{ parseBody }} from "std/http"
import {{ range, for }} from "std/iter"

range(0, {n}).for(i => parseBody({{ "body": "{{\"y\": [1, 2], \"z\": [[\"a\", null], [{{\"k\": [true]}}]]}}" }}))
range(0, {n}).for(i => parseBody({{ "body": "[1, \"b\", null, [2.5]]" }}))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "json_arr_a"),
        live_allocs_with_leak_runtime(&prog(500), "json_arr_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with parse count ({a} -> {b}): per-call JSON array leak");
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { parseBody } from "std/http"

print(toString(parseBody({ "body": "{\"y\": [1, \"a\", null, [2, 3], {\"k\": [true]}]}" })))
print(toString(parseBody({ "body": "[[1, 2], [], [null]]" })))
"#);
    assert_eq!(out, vec![r#"{"y": [1, "a", null, [2, 3], {"k": [true]}]}"#, "[[1, 2], [], [null]]"]);
}

// Stream `sliding`/`pairwise` build each window with `window_array_from`, which pushed a clone of
// every held item and never freed the clone's box shell: one leaked box per item per window. Live
// allocations must not grow with the number of lines.
#[test]
fn test_stream_sliding_and_pairwise_do_not_leak_per_window() {
    for (op, tag) in [("sliding(3)", "sliding"), ("pairwise()", "pairwise")] {
        let prog = |n: u32| {
            let path = scratch(&format!("lin_leak_stream_{tag}_{n}.txt"));
            let text: Vec<String> = (0..n).map(|i| format!("line{i}")).collect();
            fs::write(&path, text.join("\n")).unwrap();
            format!(r#"import {{ readStream, lines, drain }} from "std/stream"
import {{ sliding, pairwise }} from "std/iter"

readStream("{}").lines().{op}.drain()
"#, path.display())
        };
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime(&prog(5), &format!("stream_{tag}_a")),
            live_allocs_with_leak_runtime(&prog(50), &format!("stream_{tag}_b")),
        ) else {
            return;
        };
        assert_eq!(a, b, "{op}: live allocations grew with line count ({a} -> {b}): per-window leak");
    }
}

#[test]
fn test_boxed_function_values_do_not_leak_per_iteration() {
    for (body, tag) in [(BOXED_FN_UNION_BODY, "union"), (BOXED_FN_PARTIAL_BODY, "partial"), (BOXED_FN_UNION_PARTIAL_BODY, "union_partial")] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime(&boxed_function_leak_prog(body, 50), &format!("boxfn_a_{tag}")),
            live_allocs_with_leak_runtime(&boxed_function_leak_prog(body, 400), &format!("boxfn_b_{tag}")),
        ) else { return };
        assert_eq!(a, b, "{tag}: live allocations grew with iteration count ({a} -> {b}): a boxed function leaked its closure");
    }
}

#[test]
fn test_boxed_function_values_under_asan_and_leak_detector() {
    for body in [BOXED_FN_UNION_BODY, BOXED_FN_PARTIAL_BODY, BOXED_FN_UNION_PARTIAL_BODY] {
        for asan in [false, true] {
            if let Some(out) = run_asan_case(&boxed_function_leak_prog(body, 200), asan, asan) {
                assert_eq!(out, vec!["true"], "asan={asan}");
            }
        }
    }
}

#[test]
fn test_stream_repeat_and_intersperse_sealed_record_do_not_leak_per_call() {
    assert_no_per_call_leak(|n| format!(r#"import {{ range, for, repeat, intersperse }} from "std/iter"
import {{ collect }} from "std/stream"

range(0, {n}).for(i =>
  collect(repeat({{ "x": i, "name": "a" }}, 2))
  return collect(intersperse(repeat({{ "x": i, "name": "a" }}, 3), {{ "x": 0, "name": "sep" }}))
)
"#), "stream_sealed");
}

#[test]
fn test_sealed_record_through_generic_and_anyval_paths_keeps_caller_value_under_asan() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { Worker, shared, get, set, worker, message, close } from "std/async"
import { range, for } from "std/iter"

type P = { "x": Int32, "name": String }

val setIt = <T>(sp: Shared<T>, v: T): Null =>
  set(sp, v)

val msgIt = <T>(w: Worker<AnyVal, AnyVal>, v: T): Null =>
  message(w, v)

val anyOf = (i: Int32): AnyVal => { "x": i, "name": "a" }

val sp = shared({ "x": 1, "name": "a" })
val sa = shared(anyOf(1))
val w = worker((m: AnyVal): AnyVal => m, () => null)
val rec: P = { "x": 5, "name": "keep" }
range(0, 50).for(i =>
  setIt(sp, rec)
  setIt(sa, anyOf(i))
  msgIt(w, rec)
  val a = anyOf(i)
  set(sa, a)
  message(w, a)
)
close(w)
print(toString(rec["name"]))
print(toString(get(sp)["x"]))
"#;
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, vec!["keep", "5"]);
    }
}

#[test]
fn test_value_key_and_to_json_arg_box_does_not_leak_per_call() {
    // `hash` (`lin_value_key`) and `toJson` borrow their boxed argument; the box made for the call
    // (shell for a string/array, materialised map for a sealed record) must be released after it.
    assert_no_per_call_leak(|n| format!(r#"import {{ hash }} from "std/encoding"
import {{ toJson }} from "std/json"
import {{ range, for }} from "std/iter"

range(0, {n}).for(i =>
  hash("abc")
  hash([1, 2, 3])
  hash({{ "x": i, "name": "a" }})
  toJson("abc")
  toJson([1, 2, 3])
  return toJson({{ "x": i, "name": "a" }})
)
"#), "value_key_box");
}

#[test]
fn test_value_key_boxed_args_are_asan_leak_clean() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { hash } from "std/encoding"
import { toJson } from "std/json"

val run = (): Int32 =>
  val a = hash("abc")
  val b = hash([1, 2, 3])
  val c = hash({ "x": 1, "y": 2 })
  val rec = { "x": 5, "name": "keep" }
  val d = hash(rec)
  val e = toJson("abc")
  val f = toJson([1, 2, 3])
  val g = toJson(rec)
  print(toString(rec["name"]))
  return 1
print(toString(run()))
"#;
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, vec!["keep", "1"]);
    }
}

#[test]
fn test_value_key_and_to_json_of_nullable_record_and_sum_keep_caller_value_under_asan() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { hash } from "std/encoding"
import { toJson } from "std/json"

type Shape = { "kind": "circle", "r": Int32 } | { "kind": "rect", "w": Int32, "h": Int32 }
type P = { "x": Int32 }

val mkMaybe = (i: Int32): P | Null => if i > 0 then { "x": i } else null
val mkShape = (): Shape => { "kind": "rect", "w": 2, "h": 3 }

val run = (): Int32 =>
  val some = mkMaybe(1)
  val none = mkMaybe(0)
  val shape = mkShape()
  val h1 = hash(some)
  val h2 = hash(none)
  val h3 = hash(shape)
  val j1 = toJson(some)
  val j2 = toJson(none)
  val j3 = toJson(shape)
  print(toString(some["x"]))
  print(toString(shape["w"]))
  print(j1)
  print(j2)
  print(j3)
  print(toString(h1 == hash(mkMaybe(1))))
  return 1
print(toString(run()))
"#;
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, vec!["1", "2", "{\"x\":1}", "null", "{\"kind\":\"rect\",\"w\":2,\"h\":3}", "true", "1"]);
    }
}

#[test]
fn test_repeat_with_sum_value_does_not_leak_per_call() {
    // The runtime clones its own reference to the value, so the box materialised for the call must be
    // released (same for intersperse / zipWith / cycle).
    let prog = |n: u32| format!(r#"import {{ range, for, repeat }} from "std/iter"
import {{ collect }} from "std/stream"

type Num = {{ "k": "num", "v": Int32 }}
type Neg = {{ "k": "neg", "x": Ex }}
type Add = {{ "k": "add", "l": Ex, "r": Ex }}
type Ex = Num | Neg | Add
val t: Ex = {{ "k": "add", "l": {{ "k": "num", "v": 3 }}, "r": {{ "k": "neg", "x": {{ "k": "num", "v": 1 }} }} }}
range(0, {n}).for(i =>
  val st = repeat(t, 2)
  return collect(st)
)
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "repeat_sum_a"),
        live_allocs_with_leak_runtime(&prog(240), "repeat_sum_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

#[test]
fn test_reading_a_sum_out_of_a_record_slot_does_not_leak_per_read() {
    // A sum read out of a RECORD's tagged slot is a fresh node (`sumnode_project_from_boxed`), not a borrow of a sum
    // node's child slot: the pass must not model it as a view (it would leak one node per read).
    let prog = |n: u32| format!(r#"import {{ range, for }} from "std/iter"

type Num = {{ "k": "num", "v": Int32 }}
type Neg = {{ "k": "neg", "x": Ex }}
type Add = {{ "k": "add", "l": Ex, "r": Ex }}
type Ex = Num | Neg | Add
type Box = {{ "e": Ex, "n": Int32 | Null, "f": (Int32) => Int32 }}
val ev = (e: Ex): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
val b: Box = {{ "e": {{ "k": "add", "l": {{ "k": "num", "v": 3 }}, "r": {{ "k": "neg", "x": {{ "k": "num", "v": 1 }} }} }}, "n": null, "f": (x: Int32) => x }}
val rd = (x: Box): Int32 =>
  val e = x["e"]
  return ev(e)
range(0, {n}).for(i => rd(b))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "sum_slot_read_a"),
        live_allocs_with_leak_runtime(&prog(240), "sum_slot_read_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-read leak");
}

#[test]
fn test_entries_of_an_anyval_map_neither_double_frees_nor_leaks_per_call() {
    // `entries$String_AnyVal` boxes a key/value pair per entry and hands the callee a guarded shell free whose `other` is a scalar:
    // the pass and the lowerer must not both free that alias box (a double free), and nothing may leak per call.
    let prog = |n: u32| format!(r#"import {{ range, for }} from "std/iter"
import {{ entries }} from "std/object"
import {{ length }} from "std/array"

val m: {{String: AnyVal}} = {{ "a": 1, "b": "two", "c": [3] }}
range(0, {n}).for(i => length(entries(m)))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "entries_anyval_a"),
        live_allocs_with_leak_runtime(&prog(240), "entries_anyval_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

#[test]
fn test_a_sum_literal_that_falls_back_to_a_boxed_object_does_not_leak_its_children() {
    // With a spread the literal cannot be a `*SumNode` (`make_object_repr`): it is a boxed object that RETAINS what it
    // stores, so a sum child must not be treated as consumed.
    let prog = |n: u32| format!(r#"import {{ range, for }} from "std/iter"

type Num = {{ "k": "num", "v": Int32 }}
type Neg = {{ "k": "neg", "x": Ex }}
type Ex = Num | Neg
val t: Ex = {{ "k": "num", "v": 3 }}
val base: Neg = {{ "k": "neg", "x": t }}
val mk = (e: Ex): Ex => {{ ...base, "x": e }}
range(0, {n}).for(i =>
  val r = mk(t)
  return match r
    is Num => 0
    else => 1
)
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "sum_spread_a"),
        live_allocs_with_leak_runtime(&prog(240), "sum_spread_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

#[test]
fn test_narrowing_anyval_to_a_sum_checks_heap_payload_tags() {
    // #412 review: array / object payload fields are tag-checked too.
    let hdr = r#"import { print } from "std/io"

type Arr = { "k": "arr", "xs": String[] }
type Obj = { "k": "obj", "o": { "a": Int32 } }
type S = Arr | Obj
"#;
    let bad_arr = run_expect_err(&format!("{hdr}val j: AnyVal = {{ \"k\": \"arr\", \"xs\": 5 }}\nval s: S = j\nprint(\"unreachable\")\n"));
    assert!(bad_arr.contains("expected an array at $.xs"), "unexpected error: {bad_arr}");
    let bad_obj = run_expect_err(&format!("{hdr}val j: AnyVal = {{ \"k\": \"obj\", \"o\": \"x\" }}\nval s: S = j\nprint(\"unreachable\")\n"));
    assert!(bad_obj.contains("expected an object at $.o"), "unexpected error: {bad_obj}");
}

#[test]
fn test_with_lock_forwarding_callback_does_not_leak() {
    // A callback returning the borrowed inner value forwards the same shell with its payload
    // retained; that reference and the unboxed result shell must both be reclaimed.
    let prog = |n: u32| format!(r#"import {{ shared, withLock }} from "std/async"
import {{ range, for }} from "std/iter"

val s = shared([1, 2, 3])
range(0, {n}).for(i => withLock(s, x => x))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(50), "wl_fwd_a"),
        live_allocs_with_leak_runtime(&prog(400), "wl_fwd_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

// std/iter unification (Stage 3/4): a lazy stream chain using the NET-NEW combinators that now
// dispatch to the `lin_stream_*` backend on a stream receiver. drop + take + reduce on a 5-line
// file: drop 1 → take 2 → fold count = 2.
#[test]
fn test_stream_iter_drop_take_reduce() {
    let inp = std::env::temp_dir().join(format!("lin_ctest_dtr_{}.txt", std::process::id()));
    let _ = fs::remove_file(&inp);
    fs::write(&inp, "l0\nl1\nl2\nl3\nl4\n").unwrap();
    let inp_s = inp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, lines }} from "std/stream"
import {{ drop, take, reduce }} from "std/iter"

val r = readStream("{inp_s}")
val out = match r
  is Error => "open-error"
  else =>
    val total = r.lines().drop(1).take(2).reduce(0, (acc, line) => acc + 1)
    match total
      is Error => "drive-error"
      else => "count=${{total}}"
print(out)
"#));
    let _ = fs::remove_file(&inp);
    assert_eq!(output, vec!["count=2"]);
}

// std/iter unification (Stage 3/4): takeWhile + dropWhile over a stream. Lines "aa\nbb\nc\ndd":
// takeWhile(len==2) → 2 items; dropWhile(len==2) → 2 items (c, dd).
#[test]
fn test_stream_iter_take_while_drop_while() {
    let inp = std::env::temp_dir().join(format!("lin_ctest_twdw_{}.txt", std::process::id()));
    let _ = fs::remove_file(&inp);
    fs::write(&inp, "aa\nbb\nc\ndd").unwrap();
    let inp_s = inp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, lines }} from "std/stream"
import {{ takeWhile, dropWhile, reduce }} from "std/iter"
import {{ length }} from "std/array"

val tw = match readStream("{inp_s}")
  is Error => -1
  else => unwrapTw(readStream("{inp_s}").lines().takeWhile(l => length(l) == 2).reduce(0, (a, l) => a + 1))
val dw = match readStream("{inp_s}")
  is Error => -1
  else => unwrapTw(readStream("{inp_s}").lines().dropWhile(l => length(l) == 2).reduce(0, (a, l) => a + 1))
print("tw=${{tw}} dw=${{dw}}")

val unwrapTw = (r: Int32 | Error): Int32 =>
  return match r
    is Error => -1
    else => r
"#));
    let _ = fs::remove_file(&inp);
    assert_eq!(output, vec!["tw=2 dw=2"]);
}

// Regression: pushing record elements into a PACKED sealed-record array (elem_tag 0xFE) whose
// STATIC repr is not proven Packed — the map-value fetch/push shape. `byKey["a"] = []` under a
// `{ String: Pt[] }` annotation allocates a PACKED sealed array (lin_sealed_array_alloc, stride 8)
// and stores it as the map value; `get(byKey, "a", [])` returns it through the generic
// `get<T, D>(m, k, default): T | D` seam, where T's instantiation loses the `sealed` bit (seal is
// deliberately NOT part of type identity — types.rs: `Object{sealed:true} == Object{sealed:false}`)
// — so `push` monomorphizes to the TAGGED body, whose runtime sink (`lin_array_push`, TAG_OBJECT)
// blind-wrote 16-byte TaggedVal slots into the 8-byte-stride packed buffer. Two pushes exactly
// filled the 4×8-byte initial buffer (silent garbage); the THIRD wrote past the end → glibc
// `double free or corruption (out)` / SIGABRT at exit when the buffer was freed. The dynamic sink
// (`lin_push_dyn`) instead fell into the flat-coercion `_ => {}` arm → the push was SILENTLY LOST.
// Root fix: the dynamic/tagged array WRITE sinks (`lin_array_push`, `lin_array_push_tagged`,
// `lin_push_dyn`, `lin_array_set`) now dispatch on `elem_tag == 0xFE` and PACK the boxed LinObject
// element into a fresh packed slot via the array's NAMED descriptor (`pack_named_payload_from_object`
// — the exact WRITE-direction inverse of `lin_array_get_tagged`'s 0xFE materialize-on-read branch,
// PERFORMANCE.md § Representation is determined by the type mechanism (i)). `run()` asserts a clean exit, so this test guards both halves: correct
// values AND no heap corruption at drop. Kept UN-batched (heap-corruption isolation test).
#[test]
fn test_sealed_record_array_as_map_value_push_no_heap_corruption() {
    // The original repro: packed Pt[] map value, fetched + pushed INSIDE a closure, 3 pushes
    // (one past the 2-push buffer-exact boundary). Also reads elements back through the
    // materialize-on-read path to prove the packed bytes are real field values, not tagged slots.
    let closure = run(r#"import { for } from "std/iter"
import { push, length } from "std/array"
import { get } from "std/object"
import { print } from "std/io"
import { toString } from "std/string"
type Pt = { "x": Int32, "y": Int32 }
val run = (): Null =>
  var byKey: { String: Pt[] } = {}
  byKey["a"] = []
  [1, 2, 3].for(i =>
    push(get(byKey, "a", []), { "x": i, "y": i * 10 })
  )
  val pts = get(byKey, "a", [])
  print("len=${toString(length(pts))}")
  print(toString(pts[0]["x"]))
  print(toString(pts[1]["x"]))
  print(toString(pts[2]["y"]))
run()
"#);
    assert_eq!(closure, vec!["len=3", "1", "2", "30"]);

    // Straight-line variant (no closure): same seam, 5 pushes — crosses the doubling boundary so
    // the sealed grow path (realloc by stride, not by TaggedVal size) is exercised too.
    let straight = run(r#"import { push, length } from "std/array"
import { get } from "std/object"
import { print } from "std/io"
import { toString } from "std/string"
type Pt = { "x": Int32, "y": Int32 }
val run = (): Null =>
  var byKey: { String: Pt[] } = {}
  byKey["a"] = []
  push(get(byKey, "a", []), { "x": 1, "y": 1 })
  push(get(byKey, "a", []), { "x": 2, "y": 2 })
  push(get(byKey, "a", []), { "x": 3, "y": 3 })
  push(get(byKey, "a", []), { "x": 4, "y": 4 })
  push(get(byKey, "a", []), { "x": 5, "y": 5 })
  val pts = get(byKey, "a", [])
  print("len=${toString(length(pts))}")
  print(toString(pts[4]["x"]))
run()
"#);
    assert_eq!(straight, vec!["len=5", "5"]);

    // Control: the direct-capture shape (no map seam) stays on the proven-Packed sealed push.
    let direct = run(r#"import { for } from "std/iter"
import { push, length } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"
type Pt = { "x": Int32, "y": Int32 }
val run = (): Null =>
  var arr: Pt[] = []
  [1, 2, 3].for(i =>
    push(arr, { "x": i, "y": i })
  )
  print("len=${toString(length(arr))}")
run()
"#);
    assert_eq!(direct, vec!["len=3"]);
}

#[test]
fn test_rc_balance_tail_call_else_branch_array_release() {
    // Regression for the tail-call/else-branch RC under-release the RC verifier caught in the RAPTOR
    // searchDay recursion. The former lowerer's tail-call release deduped non-arg owned temps to a SINGLE
    // Release, but a concrete-rc `Array` from a call accrues genuine multi-retains — the call's +1
    // (the `val` binding) PLUS an owning-read Retain when read (`results.length()` in the
    // condition). On a tail-call (recursive) else branch the dedup released only one, leaking the
    // surplus each recursion (the `Return` then-branch released per-registration). Fix: concrete-rc
    // arrays release per-registration like sealed records / Strings.
    //
    // Build under LIN_VERIFY_RC=strict — the static RC-balance verifier fails the build on any
    // imbalance. Pre-fix this exited non-zero (rc-leak on the tail-call branch); post-fix it builds.
    let source = "\
import { print } from \"std/io\"
import { length, push } from \"std/array\"
type R = { \"v\": Int32 }
val makeResults = (i: Int32): R[] =>
  val a: R[] = []
  if i >= 3 then a.push({ \"v\": i })
  return a
val rec = (i: Int32): R[] =>
  val results: R[] = makeResults(i)
  return if results.length() > 0 || i >= 5 then
    results
  else
    rec(i + 1)
val main = () =>
  print(\"${ rec(0).length() }\")
main()
";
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
    let _ = fs::remove_file(&bin_path);
    assert!(
        compile.status.success(),
        "RC-balance verifier (strict) flagged an imbalance — the tail-call/else branch under-releases \
         a concrete-rc Array:\nstderr: {}",
        String::from_utf8_lossy(&compile.stderr),
    );
}

#[test]
fn test_concrete_rc_cell_reassignment_in_loop() {
    // Regression: reassigning a concrete reference-counted (here String) `var` inside a
    // closure must release the cell's OLD value and retain the NEW one, so refcounts stay
    // balanced over many reassignments. Before the fix the old value's reference was dropped
    // on the floor (leak) and the cell aliased a scope-released value (use-after-free /
    // garbage output). A 5000-iteration loop would corrupt or leak; with the fix it runs
    // cleanly and yields the final value deterministically.
    let output = run(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { trim, repeat } from "std/string"

val build = (): String =>
  var acc = "seed"
  range(0, 5000).for(i =>
    acc = trim(repeat("x", 3))
    return 0
  )
  return acc

print(build())
"#);
    assert_eq!(output, vec!["xxx"]);
}

#[test]
fn test_concrete_rc_global_var_reassignment_in_loop() {
    // Same fix, exercised through the top-level `var` (module-global) path: a concrete-rc
    // global reassigned inside a closure must release its old value and retain the new one.
    let output = run(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { repeat } from "std/string"

var acc = "seed"
range(0, 5000).for(i =>
  acc = repeat("y", 2)
  return 0
)
print(acc)
"#);
    assert_eq!(output, vec!["yy"]);
}

#[test]
fn test_json_var_object_reassign_loop_no_uaf() {
    // Regression for the union var-cell use-after-free: a captured `var` of union (AnyVal) type
    // reassigned to a freshly-allocated OBJECT literal each iteration. Before the owning model
    // (clone-on-store/read, release-old, balanced teardown) the cell aliased a temp object that
    // was freed at closure-scope exit, so the final read saw freed/garbage memory.
    let out = run(r#"import { range, for } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"

var acc: AnyVal = { "v": 0 }
range(0, 2000).for(i => acc = { "v": i })
print(toString(acc["v"]))
"#);
    assert_eq!(out, vec!["1999"]);
}

#[test]
fn test_json_var_array_reassign_loop_no_uaf() {
    // Same bug, ARRAY literal variant: a captured `var: AnyVal` reassigned to a fresh array each
    // iteration. A use-after-free here corrupted the length read (or crashed).
    let out = run(r#"import { length } from "std/array"
import { range, for } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"

var acc: AnyVal = [0, 0, 0]
range(0, 2000).for(i => acc = [i, i, i])
print(toString(length(acc)))
"#);
    assert_eq!(out, vec!["3"]);
}

#[test]
fn test_reduce_minby_maxby_churn_no_double_free() {
    // Exercises the stdlib `reduce` AnyVal accumulator cell plus the pass-through reducers used
    // by `minBy`/`maxBy` (which return a borrowed argument). The earlier half-fix (owning store
    // but borrowing read) double-freed these borrowed values. With the symmetric clone-based
    // owning model the accumulator cell owns its own box and never frees the borrowed inputs.
    // 2000 iterations of sum/min/max over churned arrays — a double-free corrupts results or
    // aborts the process.
    let out = run(r#"import { minBy, maxBy, length } from "std/array"
import { range, for, map, reduce } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"

var total: AnyVal = 0
range(0, 2000).for(i =>
  val xs = [i, i + 1, i + 2, i - 5]
  val s = xs.reduce(0, (acc, x) => acc + x)
  total = s
)
print(toString(total))

val pairs = range(0, 2000).map(i => { "k": i, "w": (i * 7) % 13 })
val lo = pairs.minBy(p => p["w"])
val hi = pairs.maxBy(p => p["w"])
print(toString(lo["w"]))
print(toString(hi["w"]))
"#);
    // Last iter i=1999: 1999 + 2000 + 2001 + 1994 = 7994.
    // minBy/maxBy over (i*7)%13: minimum weight 0, maximum weight 12.
    assert_eq!(out, vec!["7994", "0", "12"]);
}

#[test]
fn test_concat_fresh_strings_no_use_after_free() {
    // Regression: `lin_array_concat_dyn`'s tagged path copied each element's TaggedVal WITHOUT
    // retaining its heap payload, so `acc = concat(acc, [freshString])` in a loop left the result
    // and the freed temp/old-acc sharing one payload at refcount 1 → use-after-free / heap
    // corruption (only masked when the elements are interned string literals). The tagged-source
    // copy now retains; the result owns its elements independently. Uses interpolated (non-interned
    // per-iteration) strings so the elements are genuinely heap-owned and a missing retain faults.
    let out = run(r#"import { print } from "std/io"
import { length } from "std/array"
import { concat, range, for } from "std/iter"
import { toString } from "std/string"
val mk = (n: Int32): String => "item-${n}-${n * 13}"
var acc: String[] = []
range(0, 40).for(n =>
  acc = concat(acc, [mk(n)])
)
print(toString(length(acc)))
print(acc[0])
print(acc[39])
"#);
    assert_eq!(out, vec!["40", "item-0-0", "item-39-507"]);
}

#[test]
fn test_flat_array_arg_used_twice_no_double_free() {
    // Regression: a flat scalar array (Float64[]) passed in two argument positions, or two
    // separate flat-array literals, must not be released more times than it was retained.
    // The callee `dot` reads each heap parameter twice (`a[0]`, `a[1]`); each read lowered to
    // a Retain + a scope-exit Release. The RC-elision pass paired BOTH Retains to the SAME
    // first Release (a HashSet deduped the second elision), eliding two Retains but only one
    // Release — leaving one extra Release and a heap-use-after-free in lin_array_release. The
    // functional guard here (prints 25.0 instead of crashing) catches it deterministically;
    // the ASan CI leg surfaces the underlying UAF.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val dot = (a: Float64[], b: Float64[]): Float64 => a[0] * b[0] + a[1] * b[1]
val v: Float64[] = [3.0, 4.0]
print(toString(dot(v, v)))
"#);
    assert_eq!(out, vec!["25.0"]);

    // Two separate flat-array literals exercise the same balance (each callee param read twice,
    // distinct caller-owned allocations).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val dot = (a: Float64[], b: Float64[]): Float64 => a[0] * b[0] + a[1] * b[1]
print(toString(dot([3.0, 4.0], [3.0, 4.0])))
"#);
    assert_eq!(out, vec!["25.0"]);

    // A single flat-array argument whose parameter is read more than once is the minimal form
    // of the same bug (one alloc, callee consumes one extra reference).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val sum2 = (a: Float64[]): Float64 => a[0] + a[1]
val v: Float64[] = [3.0, 4.0]
print(toString(sum2(v)))
"#);
    assert_eq!(out, vec!["7.0"]);
}

#[test]
fn test_union_projection_returned_no_double_free() {
    // Regression: an AnyVal/union projection (`obj[k]` / `obj.field`) RETURNED from a function
    // double-freed. `lin_object_get` hands back a BORROWED INTERIOR `*TaggedVal` pointing into
    // the container's entry array — NOT an ownable heap box. The lowerer deliberately does not
    // own a union projection (correct for transient in-place use), but the uniform call
    // convention has the caller treat a function result as OWNED (+1) and release it. When such
    // a projection ESCAPES as the return value, the container release frees the interior value
    // AND the caller's release frees it again → `free(): invalid pointer`. The fix clones a
    // borrowed union projection (`CloneBox` → `lin_tagged_clone`) at the function return
    // boundary so the result is a genuine owned +1 box. Each case below crashed with exit 1
    // before the fix; the `run` harness asserts a successful exit, so a relapse fails the test.

    // Projection returned directly from a named function (the minimal `pluck` repro).
    let out = run(r#"import { print } from "std/io"
val pluck = (x: AnyVal): AnyVal => x["name"]
print(pluck({ "name": "Alice" }))
"#);
    assert_eq!(out, vec!["Alice"]);

    // Projection returned from a map CALLBACK closure, result stored into an array then iterated:
    // each element must be an owned box the array releases exactly once.
    let out = run(r#"import { print } from "std/io"
import { for, map } from "std/iter"
val records = [{ "name": "Alice" }, { "name": "Bob" }]
records.map(r => r["name"]).for(n => print(n))
"#);
    assert_eq!(out, vec!["Alice", "Bob"]);

    // Nested projection (`r["value"]["name"]`) through a map callback: the inner projection is a
    // transient read, the outer escapes — only the escaping result is cloned.
    let out = run(r#"import { print } from "std/io"
import { map, for } from "std/iter"
val records = [{ "value": { "name": "Alice" } }, { "value": { "name": "Bob" } }]
val names = records.map(r => r["value"]["name"])
names.for(n => print(n))
"#);
    assert_eq!(out, vec!["Alice", "Bob"]);

    // Projection bound to a `val` and THEN returned (a different escape route into the return
    // boundary than a bare projection expression): the bound borrowed projection must still be
    // cloned to an owned box before it leaves the scope.
    let out = run(r#"import { print } from "std/io"
val pluck = (x: AnyVal): AnyVal =>
  val n = x["name"]
  return n
print(pluck({ "name": "Carol" }))
"#);
    assert_eq!(out, vec!["Carol"]);

    // Calling the projection-returning function many times in a loop must stay balanced (the
    // per-call clone is released each iteration; a relapse to the borrowed-return double-free,
    // or a per-iteration over-clone leak, would surface here / under the ASan CI leg).
    let out = run(r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"
val pluck = (x: AnyVal): AnyVal => x["v"]
var c = 0
range(0, 2000).for(i =>
  c = c + 1
  print(toString(pluck({ "v": "x" })))
)
print(toString(c))
"#);
    assert_eq!(out.last().map(|s| s.as_str()), Some("2000"));
}

// Regression: the error-propagation idiom `val r = <owned AnyVal call result>; if cond then r
// else <fresh value>` returned from a function. When one branch yields the owned union local
// `r` and the merge is unified to a CONCRETE representation, the then-branch used to UNBOX `r`
// (`lin_unbox_ptr`) into an INTERIOR pointer aliasing `r`'s box payload WITHOUT a reference.
// At the merge, the scope-release of `r` (`lin_tagged_release`) then freed that payload while
// the merged result still aliased it — re-boxing the freed inner produced a box around freed
// memory (a use-after-free; later reads crashed with a misaligned/null deref). The fix has the
// escaping branch take an INDEPENDENT reference (clone-then-unbox, or clone the box when the
// merge stays boxed) so the result owns its payload, and propagates that +1 up through the
// block scope so the function-return path does not re-clone (which would leak per call).
#[test]
fn test_if_branch_returns_owned_json_local_no_uaf() {
    // Minimal: then-branch returns the owned local `r`, else-branch is a fresh object.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val deep = (): AnyVal => { "type": "failure" }
val top = (b: Boolean): AnyVal =>
  val r = deep()
  return if b then r else { "type": "ok" }
print(toString(top(true)))
print(toString(top(false)))
"#);
    assert_eq!(out, vec![r#"{"type": "failure"}"#, r#"{"type": "ok"}"#]);

    // The actual `if isFailure(r) then r else { ... }` idiom: the condition reads `r`, the
    // failure path returns `r` unchanged, the success path projects from `r`.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val deep = (): AnyVal => { "type": "failure", "error": "eof" }
val top = (): AnyVal =>
  val r = deep()
  return if r["type"] == "failure" then r
  else { "type": "success", "value": r["node"] }
print(toString(top()))
"#);
    // Phase 2: open objects use LinMap (hash-ordered keys → alphabetical in toString).
    assert_eq!(out, vec![r#"{"type": "failure", "error": "eof"}"#]);

    // Both branches are union (`r` and another call result `mk()`): the merge stays boxed and
    // must clone the borrowed `r` so the scope-release of `r` does not dangle the result.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val mk = (): AnyVal => { "type": "failure", "k": "v" }
val pick = (i: Int32): AnyVal =>
  val r = mk()
  return if i > 0 then r else mk()
print(toString(pick(5)))
print(toString(pick(0)))
"#);
    // Phase 2: open objects use LinMap (hash-ordered → sorted alphabetical in toString). k < t.
    assert_eq!(out, vec![r#"{"type": "failure", "k": "v"}"#, r#"{"type": "failure", "k": "v"}"#]);

    // Multi-level propagation: `mid` returns `r` (from `deep`) on failure, `top` returns `r`
    // (from `mid`) on failure — the owned union local is forwarded through two `if`-branches.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
val isFailure = (x: AnyVal): Boolean => x["type"] == "failure"
val deep = (arr: AnyVal, pos: Int32): AnyVal =>
  return if pos >= length(arr) then { "type": "failure", "error": "eof" }
  else { "node": arr[pos], "pos": pos + 1 }
val mid = (arr: AnyVal, pos: Int32): AnyVal =>
  val r = deep(arr, pos)
  return if isFailure(r) then r
  else { "node": r["node"], "pos": r["pos"] }
val top = (arr: AnyVal): AnyVal =>
  val r = mid(arr, 5)
  return if isFailure(r) then r
  else { "type": "success", "value": r["node"] }
print(toString(top([1, 2])))
"#);
    // Phase 2: open objects use LinMap (hash-ordered keys → alphabetical in toString).
    assert_eq!(out, vec![r#"{"type": "failure", "error": "eof"}"#]);

    // Returned-in-a-loop with the result discarded: a per-call leak (the if-branch clone
    // re-cloned by the function return) would surface here under the ASan CI leg; functionally
    // it must just run to completion.
    let out = run(r#"import { print } from "std/io"
import { for, range } from "std/iter"
val mk = (): AnyVal => { "type": "failure", "k": "v" }
val pick = (i: Int32): AnyVal =>
  val r = mk()
  return if i > 0 then r else mk()
val main = (): Null =>
  range(0, 2000).for(i =>
    val x = pick(i)
    null
  )
  print("done")
main()
"#);
    assert_eq!(out, vec!["done"]);
}

#[test]
fn test_tostring_of_boxed_nullable_record_then_reuse_no_uaf() {
    // Regression (use-after-free): `toString(v)` (or any AnyVal-coercing call) on a `T | Null`
    // NullableRecord that is PHYSICALLY BOXED — e.g. bound to a union field-index result
    // (`r["value"]`) — then reusing `v`. `is_union_ty` reports a NullableRecord `false` (it is a
    // raw-pointer repr), so the arg slipped through `arg_box_is_caller_owned_scalar_shell`'s
    // "not-union, not-heap → scalar-like" gate and got a `FreeBoxShellIfDistinct` after the call.
    // But the box→AnyVal coerce of an already-boxed value is an IDENTITY sharing the box, so freeing
    // the "shell" freed the live `v` → the later reuse read freed memory (hang/crash). Fix: exclude
    // NullableRecord from the scalar-shell predicate. Here `v` is boxed (union-index result), passed
    // to `toString`, then reused via a field read AND another `toString`.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Record = { "name": String, "score": Int32 }
type Success = { "type": "success", "value": Record }
type Failure = { "type": "failure", "error": String }
type Parsed = Success | Failure
val parse = (ok: Boolean): Parsed =>
  return if ok then { "type": "success", "value": { "name": "Alice", "score": 85 } }
  else { "type": "failure", "error": "bad" }
val main = () =>
  val v = parse(true)["value"]
  print(toString(v))
  print(v["name"])
  print(toString(v))
main()
"#);
    assert_eq!(
        out,
        vec!["{\"name\": \"Alice\", \"score\": 85}", "Alice", "{\"name\": \"Alice\", \"score\": 85}"]
    );
}

#[test]
fn test_generic_nested_generics_no_param_leak() {
    // A generic whose body uses another generic, at multiple types — confirms nested generic
    // param bindings don't leak and both instantiations work.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val id = <T>(x: T): T => x
val twice = <U>(y: U): U => id(id(y))
print(toString(twice(10)))
print(twice("hi"))
"#);
    assert_eq!(out, vec!["10", "hi"]);
}

#[test]
fn test_filter_object_array_no_double_free() {
    // PERFORMANCE.md § Combinator inlining and fusion regression: `filter` over an array of OBJECTS pushes each kept element (BORROWED
    // from the source array) into the result array. The tagged push (`lin_array_push_tagged`) MOVES
    // the TaggedVal without bumping the inner refcount, so the kept element must be RETAINED first —
    // otherwise both the source and the filtered array reference the same object at refcount 1 and
    // releasing both double-frees it (heap-use-after-free at teardown — caught by ASan, manifested
    // as the `examples/codec/bits.test.lin` etc. segfault). The source must also stay intact and
    // usable after the filter. Exercised both as a freshly-built source and re-read afterwards.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { filter } from "std/iter"
type Item = { "type": String, "v": Int32 }
val items: Item[] = [
  { "type": "a", "v": 1 },
  { "type": "b", "v": 2 },
  { "type": "a", "v": 3 }
]
val kept = items.filter(i => i["type"] == "a")
print(toString(length(kept)))
print(toString(kept[0]["v"]))
print(toString(kept[1]["v"]))
print(toString(length(items)))
print(toString(items[1]["type"]))
"#);
    assert_eq!(out, vec!["2", "1", "3", "3", "b"]);
}

// ───────────────────── Sealed records with HEAP fields (Stage 2) ─────────────────────
// String / Array / nested-sealed fields are stored as 8-byte owned pointer slots; per-field
// retain on construct/projection-copy, descriptor-driven release on drop. See §5 Stage 2.

#[test]
fn test_sealed_heap_string_field_construct_read_drop() {
    // A sealed record with a String field: construct, read the string and a scalar back, drop.
    let out = run(r#"
import { print } from "std/io"
type User = { "id": Int32, "name": String }
val u: User = { "id": 7, "name": "ada" }
print("${u["id"]} ${u["name"]}")
print("${u["name"]} ${u["name"]}")
"#);
    assert_eq!(out, vec!["7 ada", "ada ada"]);
}

#[test]
fn test_sealed_heap_array_field() {
    // A sealed record with an Array field: construct, read the array back, index into it.
    let out = run(r#"
import { print } from "std/io"
import { length } from "std/array"
type Bag = { "tag": Int32, "items": Int32[] }
val b: Bag = { "tag": 1, "items": [10, 20, 30] }
print("${b["tag"]} ${length(b["items"])}")
print("${b["items"][0]} ${b["items"][2]}")
"#);
    assert_eq!(out, vec!["1 3", "10 30"]);
}

// Regression (record-with-RECORD-ARRAY-field construction leak): a sealed record `T` whose field
// is itself an array OF sealed records (`type Leg = {d}; type T = {legs: Leg[], a}`) — the RAPTOR
// `Trip { stopTimes: StopTime[] }` shape. Building such a value into a `T[]` (push/index-set/map/
// drop) routes the element through the sealed→boxed materializer (`sealed_materialize_to_object` /
// `sealed_array_elem_materializer`), where `box_value` of the `legs` field MATERIALISES a FRESH +1
// tagged `Object[]` (via `sealed_array_to_tagged`) — not a borrowed pointer. The materializer used
// to free only the box SHELL (`lin_tagged_free_box`) for any non-Object heap field, leaking the
// whole fresh `legs` array (header + every `Leg` element) at ~176 B/element on every operation
// (ASan-confirmed linear; sealed harness `record_array` push_read/index_set/array_drop/map_field).
// Fixed by `tagged_release`-ing the field when `box_value_yields_fresh_owned` (sealed Object OR
// sealed-record array). The matching retain is object_set_fresh's, so the count stays balanced — an
// over-release here would corrupt/crash the read-back. cargo test can't see the leak; this guards
// the result is correct (no double-free) across a loop; the ASan harness guards the leak itself.
#[test]
fn test_sealed_record_array_field_build_push_drop_in_loop() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { map } from "std/iter"

type Leg = { "d": Int32 }
type T = { "legs": Leg[], "a": Int32 }

val once = (i: Int32): Int32 =>
  var ts: T[] = []
  push(ts, { "legs": [{ "d": i }], "a": i })
  push(ts, { "legs": [{ "d": i + 1 }, { "d": i + 2 }], "a": i + 10 })
  val ds: Int32[] = map(ts, (x) => x["a"])
  return ds[0] + ds[1] + length(ts[1]["legs"])

val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc
  else loop(i + 1, n, acc + once(i))

print(toString(loop(0, 1000, 0)))
"#);
    // per i: ds[0]=i, ds[1]=i+10, legs(ts[1])=2  => 2*i + 12
    // sum over i in 0..1000 = 2*sum(0..999) + 12*1000 = 999000 + 12000 = 1011000
    assert_eq!(out, vec!["1011000"]);
}

#[test]
fn test_sealed_heap_projection_drops_extras_source_untouched() {
    // Projection of a WIDER concrete object with a String field into a sealed type: extras dropped
    // from the copy, the source keeps them, no leak. The projected param sees only its own fields.
    let out = run(r#"
import { print } from "std/io"
type Person = { "name": String, "age": Int32 }
val greet = (p: Person): String => "${p["name"]}=${p["age"]}"
val wide = { "name": "bob", "age": 30, "email": "b@x.io" }
print(greet(wide))
print("${wide["email"]}")
print("${wide["name"]}")
"#);
    assert_eq!(out, vec!["bob=30", "b@x.io", "bob"]);
}

#[test]
fn test_sealed_heap_equality_and_to_json() {
    // Equality crosses representations for heap-field records (deep, order-independent), and
    // sealed→AnyVal materialization serializes the heap fields correctly.
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
type User = { "id": Int32, "name": String }
val a: User = { "id": 1, "name": "ada" }
val b: User = { "id": 1, "name": "ada" }
val c: User = { "id": 1, "name": "bob" }
val anon = { "id": 1, "name": "ada" }
print("${a == b} ${a == c} ${a == anon}")
val j: AnyVal = a
print(toString(j))
"#);
    assert_eq!(out, vec!["true false true", r#"{"id": 1, "name": "ada"}"#]);
}

#[test]
fn test_sealed_heap_captured_by_closure() {
    // A sealed-with-String record captured by a closure: the env owns it (retained on capture),
    // released via the descriptor-driven sealed self-release on teardown (frees the String too).
    let out = run(r#"
import { print } from "std/io"
type User = { "id": Int32, "name": String }
val make = (): String =>
  val u: User = { "id": 5, "name": "zoe" }
  val get = (): String => "${u["id"]}:${u["name"]}"
  return get()
print(make())
"#);
    assert_eq!(out, vec!["5:zoe"]);
}

#[test]
fn test_sealed_heap_var_reassign_releases_old() {
    // A var of sealed-with-String type reassigned: each old struct's String field released exactly
    // once via the descriptor walk (ASan-gated in CI). Functional check here.
    let out = run(r#"
import { print } from "std/io"
type Box = { "k": Int32, "s": String }
var v: Box = { "k": 0, "s": "a" }
v = { "k": 1, "s": "bb" }
v = { "k": 2, "s": "ccc" }
print("${v["k"]} ${v["s"]}")
"#);
    assert_eq!(out, vec!["2 ccc"]);
}

#[test]
fn test_sealed_heap_in_loop_construct_drop() {
    // Construct/read/drop a heap-field sealed record in a loop — exercises repeated alloc + String
    // retain/release. The accumulated result proves each iteration's value was read before drop.
    let out = run(r#"
import { print } from "std/io"
import { range, reduce } from "std/iter"
type Item = { "v": Int32, "label": String }
val total = range(0, 100).reduce(0, (acc: Int32, i: Int32): Int32 =>
  val it: Item = { "v": i, "label": "x" }
  return acc + it["v"]
)
print("${total}")
"#);
    assert_eq!(out, vec!["4950"]);
}

#[test]
fn test_sealed_heap_field_array_build_drop_loop_released_and_correct() {
    // REGRESSION (boxed heap-field-record array leak): a `Trip[]` (sealed record WITH a String
    // heap field — represented as a BOXED `Object[]`, the packed-array gate is scalar-only) built
    // by `push` then read via `ts[i]["field"]` and dropped each iteration. The element-read path
    // (`ts[i]` over the boxed array) PROJECTS the boxed element into a FRESH +1 sealed struct; the
    // lowerer used to add a spurious second `Retain` that was never released → a per-iteration leak
    // of the reconstructed struct (+ its heap fields). ASan is the leak guard (asan CI job over a
    // build/drop loop like this); here we assert the values are correct across many iterations (an
    // over-eager free would corrupt or crash). Covers BOTH the literal-in-push and the val-bound
    // element-push shapes.
    let out = run(r#"
import { print } from "std/io"
import { push, length } from "std/array"
type Trip = { "id": String, "dep": Int32, "arr": Int32 }
val build = (): Int32 =>
  var ts: Trip[] = []
  push(ts, { "id": "a", "dep": 1, "arr": 2 })
  val t: Trip = { "id": "b", "dep": 3, "arr": 4 }
  push(ts, t)
  return ts[0]["dep"] + ts[1]["arr"] + length(ts)
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc else loop(i + 1, n, acc + build())
print("${loop(0, 200, 0)}")
"#);
    // each build() = 1 (dep) + 4 (arr) + 2 (len) = 7; 200 iterations = 1400.
    assert_eq!(out, vec!["1400"]);
}

#[test]
fn test_sealed_heap_field_array_index_set_released_and_correct() {
    // REGRESSION (boxed heap-field-record array `set`): `set(ts, i, {literal})` over a BOXED
    // `Trip[]` used to CRASH (the monomorphized set stored the raw packed-struct pointer under
    // TAG_OBJECT → the runtime read the packed bytes as a LinObject header → heap-buffer-overflow).
    // Now `emit_array_set` MATERIALIZES the sealed value to a boxed LinObject (mirroring the push
    // path), `lin_array_set` RELEASES the displaced old element, and the IndexSet lowerer skips the
    // spurious source-retain for a sealed elem into a tagged array. ASan-gated for leak/double-free
    // (asan CI job); here we assert correctness: the set must replace the element and read it back.
    let out = run(r#"
import { print } from "std/io"
import { push, set } from "std/array"
type Trip = { "id": String, "dep": Int32, "arr": Int32 }
val build = (): Int32 =>
  var ts: Trip[] = []
  push(ts, { "id": "a", "dep": 1, "arr": 2 })
  set(ts, 0, { "id": "bb", "dep": 9, "arr": 8 })
  return ts[0]["dep"] + ts[0]["arr"]
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc else loop(i + 1, n, acc + build())
print("${loop(0, 200, 0)}")
"#);
    // each build() = 9 (dep) + 8 (arr) = 17 after the set; 200 iterations = 3400.
    assert_eq!(out, vec!["3400"]);
}

#[test]
fn test_sealed_heap_field_array_nested_array_field_build_drop() {
    // A heap-field sealed record whose field is itself a nested ARRAY (`Route = {name, legs:Int32[]}`)
    // used as a boxed `Route[]`: build/read/drop in a loop. Exercises the element projection over a
    // record with a heap (Array) field. ASan-gated for leaks; correctness asserted here.
    let out = run(r#"
import { print } from "std/io"
import { push, length } from "std/array"
type Route = { "name": String, "legs": Int32[] }
val build = (): Int32 =>
  var rs: Route[] = []
  push(rs, { "name": "r1", "legs": [1, 2, 3] })
  push(rs, { "name": "r2", "legs": [4, 5] })
  return length(rs[0]["legs"]) + length(rs[1]["legs"])
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc else loop(i + 1, n, acc + build())
print("${loop(0, 200, 0)}")
"#);
    // each build() = 3 + 2 = 5; 200 iterations = 1000.
    assert_eq!(out, vec!["1000"]);
}

#[test]
fn test_sealed_record_array_field_in_outer_array_build_drop() {
    // REGRESSION (monomorphization symbol collision → misaligned-pointer deref / abort): an outer
    // `Route[]` whose element `Route = {id:String, legs: Leg[]}` has a field that is itself an
    // ARRAY OF SEALED RECORDS (`Leg = {name:String, d:Int32}`). Pushing a `Route` and a `Leg` both
    // go through the generic `push<T>(T[], T)`; the specialization name mangled `Type::Object` to a
    // single literal `"Object"`, so `push$Route` and `push$Leg` COLLIDED on the symbol `push$Object`.
    // The monomorphizer minted two distinct specializations but under one name, so codegen emitted
    // both materialize bodies into one LLVM function — only the first (Route's) reachable. A
    // `push(Leg)` call then ran the Route body, reading the Leg struct's scalar `d` field at the
    // `legs`-pointer offset and boxing it as an array (`lin_box_array(0x1)`) → `retain_tagged_payload`
    // dereferenced the bogus pointer (`object.rs:281`, misaligned 0x1) and aborted. Fixed by mangling
    // `Type::Object` by field SHAPE so structurally-distinct records get distinct specialization
    // names. ASan (CI job over a build/drop loop) is the corruption/leak guard; here we assert the
    // length is correct across many iterations (the abort would otherwise crash the run).
    let out = run(r#"
import { print } from "std/io"
import { push, length } from "std/array"
type Leg = { "name": String, "d": Int32 }
type Route = { "id": String, "legs": Leg[] }
val build = (): Int32 =>
  var rs: Route[] = []
  var legs: Leg[] = []
  push(legs, { "name": "x", "d": 1 })
  push(rs, { "id": "r", "legs": legs })
  return length(rs)
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc else loop(i + 1, n, acc + build())
print("${loop(0, 300, 0)}")
"#);
    // each build() pushes exactly one Route → length 1; 300 iterations = 300.
    assert_eq!(out, vec!["300"]);
}

#[test]
fn test_sealed_heap_field_factory_return_literal_released_and_correct() {
    // REGRESSION (return-position sealed-literal leak): a factory function whose BODY is a sealed
    // heap-field record LITERAL returned directly (`mk = (x): Trip => { "id": "t", "dep": x }`).
    // The body-return lowering used to lower the literal as a BOXED `lin_object_alloc`, then emit a
    // project-into-sealed `Coerce` at the return site; the boxed `LinObject` intermediate (+ its
    // String field) was ORPHANED (kept by `pop_scope_releasing_keep(&[ret_temp, raw_ret])` but not
    // the actual return value) → ~88 B leaked PER CALL. The fix routes the body literal through the
    // packed-construction fast path (`try_lower_sealed_literal`) when the effective return target is
    // a sealed scalar record, so no box is built. ASan (the asan CI job over a call-in-loop like
    // this) is the leak guard — a real per-call leak SCALES with N; here we assert correctness
    // (a reordered-field literal must still read by name, and an over-eager free would crash/garble).
    let out = run(r#"
import { print } from "std/io"
type Trip = { "id": String, "dep": Int32, "arr": Int32 }
val mk = (x: Int32): Trip => { "arr": x + 1, "id": "t", "dep": x }
val build = (): Int32 =>
  val t = mk(5)
  return t["dep"] * 100 + t["arr"]
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc else loop(i + 1, n, build())
print("${loop(0, 5000, 0)}")
"#);
    // mk(5): dep=5, arr=6; build() = 5*100 + 6 = 506 (constant); loop returns the last build() = 506.
    // The literal is written in REORDERED field order ({arr, id, dep}) to assert the packed
    // construction normalizes to declaration order and reads correctly by name.
    assert_eq!(out, vec!["506"]);
}

#[test]
fn test_sealed_stack_tco_loop_ir_has_no_rc_or_heap_alloc() {
    // RC-emission SUPPRESSION (this milestone): the records-style hot loop builds a fresh all-scalar
    // sealed State each iteration that is PROVEN stack-resident. The emitted IR for that loop must
    // contain NO heap allocation of the State (lin_sealed_alloc) AND NO refcount traffic on it
    // (lin_rc_retain / lin_sealed_release) — those are the calls the Stage-4-without-suppression
    // prototype still emitted (~140 retain / ~37 release) that made it 12% slower than heap. We
    // assert they are GONE so the alloca can SROA-promote to registers.
    let ir = build_ir(r#"
import { print } from "std/io"
import { toString } from "std/string"
type State = { "a": Int64, "b": Int64, "c": Int64 }
val MOD = 2147483647i64
val step = (i: Int64, s: State): State =>
  return if i == 0i64 then
    s
  else
    val a = (s["a"] * 7i64 + s["c"] + 1i64) - (s["a"] * 7i64 + s["c"] + 1i64) / MOD * MOD
    val b = (s["b"] + s["a"] * 3i64) - (s["b"] + s["a"] * 3i64) / MOD * MOD
    val c = (s["c"] + s["b"] + 5i64) - (s["c"] + s["b"] + 5i64) / MOD * MOD
    step(i - 1i64, { "a": a, "b": b, "c": c })
val init: State = { "a": 1i64, "b": 2i64, "c": 3i64 }
val final = step(50i64, init)
print("${toString(final["a"] + final["b"] + final["c"])}")
"#);
    // Scope the IR check to the `@step` function (the hot TCO loop). Other functions (stdlib, main)
    // legitimately use RC; what matters is the loop that rebuilds State every iteration.
    let step = ir_function(&ir, "step");
    // The hot-loop construction must use a stack alloca (named "sealed_stack" by
    // sealed_construct_stack), proving the non-escaping State is NOT heap-allocated there.
    assert!(step.contains("sealed_stack"), "expected a stack alloca for the non-escaping State:\n{step}");
    // The TCO loop must carry NO refcount traffic on the State after RC suppression. (The only
    // remaining @lin_sealed_alloc in `step` is the base-case `return s` materialization, which
    // correctly escapes and stays heap — so we do NOT forbid lin_sealed_alloc outright, only RC.)
    assert!(
        !step.contains("@lin_rc_retain"),
        "stack State hot loop must carry NO lin_rc_retain after RC suppression:\n{step}"
    );
    assert!(
        !step.contains("@lin_sealed_release"),
        "stack State hot loop must carry NO lin_sealed_release after RC suppression:\n{step}"
    );
}

#[test]
fn test_tco_typed_record_array_param_no_per_iteration_leak() {
    // A TYPED sealed-record array (`Transfer[]`, currently a boxed `Object[]` with heap fields)
    // threaded UNCHANGED through a TAIL-recursive parameter and grown via `push` must not leak a
    // reference per iteration. The concrete-rc param read takes a `Retain`-in-place on every use
    // (the `push` receiver AND the tail-call arg), and the matching scope-exit releases land in the
    // dead `tco_post` block — so without releasing every read-retain on the live back-edge block
    // of a PASS-THROUGH param, the array (header + element buffer + ~20 element records) leaked
    // once per outer `build()` call (~2800 B/call; 8.4 MB at n=3000). An `AnyVal[]` tail-param is fine
    // (no read-retain) and a non-tail typed array is fine (scope-exit release runs) — the leak fired
    // only at the intersection. ASan (ci.yml `asan` leg + the synthetic repro) is the actual leak/
    // double-free guard; this test pins the OBSERVABLE behavior: correct length + value, no crash.
    let out = run(r#"
import { push, length } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"
type Transfer = { "origin": String, "destination": String, "dur": Int32 }
val makeTransfer = (o: String, d: String, dur: Int32): Transfer =>
  return { "origin": o, "destination": d, "dur": dur }
// `ts` threaded UNCHANGED through every tail call (same array, grown in place).
val fill = (ts: Transfer[], i: Int32, n: Int32): Int32 =>
  return if i >= n then length(ts)
  else
    push(ts, makeTransfer("A", "B", i))
    fill(ts, i + 1, n)
val build = (): Int32 =>
  var ts: Transfer[] = []
  return fill(ts, 0, 20)
// Outer loop: every iteration builds a fresh 20-element Transfer[]. A per-iteration leak would
// scale RSS with the outer count; the result is invariant.
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc else loop(i + 1, n, build())
print(toString(loop(0, 50, 0)))
"#);
    // Every build() fills 20 elements; the loop returns the last build()'s length = 20.
    assert_eq!(out, vec!["20"]);
}

#[test]
fn test_sealed_record_union_tail_param_no_per_iteration_leak() {
    // A `Trip | Null` (sealed-record | Null union) threaded through a TAIL-recursive parameter —
    // the exact shape of RAPTOR's `scanRouteAt` `trip: Trip | Null` forward-scan param. Each tail
    // iteration binds a fresh `cur: Trip` (here a literal; the array-projection `arr[i]` form is
    // exercised by the second function) and passes it as the union arg, which codegen MATERIALIZES
    // into a boxed object. The per-iteration `cur` source packed struct must be released on the live
    // back-edge — it accrues TWO genuine owned references (the alloc/projection +1 AND
    // the owning-store retain at the `val` binding +1), and the former lowerer's
    // one-per-temp tail-call dedup released it ONCE, leaking the surplus
    // packed struct (+ its heap "id" string) every tail iteration. Releasing sealed-record temps
    // per registration balances it. (The `match trip is Trip => trip["dep"]` arm-narrowing
    // projection — a fresh `sealed_project_from` struct — also leaked every base-case read until the
    // narrowed-union→sealed read stopped double-retaining it.) ASan (the synthetic repro + ci.yml
    // asan leg) is the actual leak/double-free guard; this test pins the observable result.
    let out = run(r#"
import { push } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"
type Trip = { "id": String, "dep": Int32 }
// Fresh-literal form: each tail iteration threads a freshly-built sealed record into Trip | Null.
val scanFresh = (i: Int32, n: Int32, trip: Trip | Null): Int32 =>
  return if i >= n then
    match trip
      is Trip => trip["dep"]
      else => -1
  else
    val cur: Trip = { "id": "x", "dep": i }
    scanFresh(i + 1, n, cur)
// Array-projection form: each tail iteration threads arr[i] (a projected sealed record).
val scanProj = (arr: AnyVal, i: Int32, n: Int32, trip: Trip | Null): Int32 =>
  return if i >= n then
    match trip
      is Trip => trip["dep"]
      else => -1
  else
    // ADR-009: an `AnyVal` element is narrowed to the record before it is bound to a `Trip` slot.
    val e = arr[i]
    match e
      is Trip =>
        val cur: Trip = e
        scanProj(arr, i + 1, n, cur)
      else => -2
val build = (): Int32 =>
  var arr: AnyVal = []
  arr.push({ "id": "a", "dep": 7 })
  // scanFresh recurses 20 deep returning the last dep (19); scanProj reads the single element (7).
  return scanFresh(0, 20, null) + scanProj(arr, 0, 1, null)
// Outer loop: a per-iteration leak inside scan would scale RSS with the outer count; result is
// invariant (19 + 7 = 26 every time).
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc else loop(i + 1, n, build())
print(toString(loop(0, 50, 0)))
"#);
    assert_eq!(out, vec!["26"]);
}

#[test]
fn test_sealed_escaping_returned_uses_heap() {
    // A constructed sealed record that is RETURNED out of the function ESCAPES → must stay heap
    // (NOT stack-allocated, which would be a use-after-return). Functional check that the returned
    // record's fields are intact after the call returns.
    let out = run(r#"
import { print } from "std/io"
type Pt = { "x": Int32, "y": Int32 }
val make = (a: Int32, b: Int32): Pt => { "x": a, "y": b }
val p = make(11, 22)
print("${p["x"]} ${p["y"]}")
val q = make(3, 4)
print("${q["x"] + q["y"]}")
print("${p["x"] + q["x"]}")
"#);
    assert_eq!(out, vec!["11 22", "7", "14"]);
}

#[test]
fn test_sealed_escaping_returned_ir_uses_heap_alloc() {
    // The returned-record escape case must STILL heap-allocate (a named `%sealed_obj` lin_obj_alloc present) — verify
    // the suppression did not over-reach and stack-allocate an escaping value.
    let ir = build_ir(r#"
import { print } from "std/io"
type Pt = { "x": Int32, "y": Int32 }
val make = (a: Int32, b: Int32): Pt => { "x": a, "y": b }
val p = make(11, 22)
print("${p["x"]} ${p["y"]}")
"#);
    assert!(
        ir.contains("%sealed_obj = call ptr @lin_obj_alloc("),
        "a RETURNED sealed record must remain heap-allocated:\n{ir}"
    );
}

#[test]
fn test_sealed_escaping_stored_in_array_uses_heap() {
    // A constructed sealed record STORED into an array container ESCAPES the constructing scope →
    // heap. (Stack-allocating it would leave the array holding a dangling stack pointer.)
    let out = run(r#"
import { print } from "std/io"
import { length } from "std/array"
type Pt = { "x": Int32, "y": Int32 }
val build = (): Pt[] =>
  val a: Pt = { "x": 1, "y": 2 }
  val b: Pt = { "x": 3, "y": 4 }
  return [a, b]
val arr = build()
print("${length(arr)}")
print("${arr[0]["x"]} ${arr[1]["y"]}")
"#);
    assert_eq!(out, vec!["2", "1 4"]);
}

#[test]
fn test_sealed_escaping_captured_by_closure_uses_heap() {
    // A sealed record CAPTURED by a closure that escapes (returned as a value) must stay heap — the
    // closure's env holds the record past the constructing frame.
    let out = run(r#"
import { print } from "std/io"
type Pt = { "x": Int32, "y": Int32 }
val makeAdder = () =>
  val p: Pt = { "x": 10, "y": 20 }
  return () => p["x"] + p["y"]
val f = makeAdder()
print("${f()}")
print("${f()}")
"#);
    assert_eq!(out, vec!["30", "30"]);
}

#[test]
fn test_sealed_stack_local_dies_in_frame_and_heap_escape_mixed() {
    // MIXED in one program: a purely-local sealed record (constructed, fields read, dies in frame →
    // stack candidate) alongside one that is returned (→ heap). Both produce correct values.
    let out = run(r#"
import { print } from "std/io"
type Pt = { "x": Int32, "y": Int32 }
val compute = (n: Int32): Int32 =>
  val local: Pt = { "x": n, "y": n * 2 }
  return local["x"] + local["y"]
val makeEscape = (n: Int32): Pt => { "x": n, "y": n }
print("${compute(5)}")
val e = makeEscape(9)
print("${e["x"] + e["y"]}")
"#);
    assert_eq!(out, vec!["15", "18"]);
}

#[test]
fn test_sealed_array_in_loop_build_drop() {
    // Build + read + drop a fresh sealed array each iteration of a non-tail-recursive driver: the
    // array drop is a single free (scalar-only record). ASan-gated in CI; functional + deterministic
    // here. (Exercises lin_sealed_array_alloc + per-element struct release + lin_array_release.)
    let out = run(r#"
import { print } from "std/io"
type Point = { "x": Int32, "y": Int32 }
val build = (i: Int32): Int32 =>
  val pts: Point[] = [{ "x": i, "y": i + 1 }, { "x": i + 2, "y": i + 3 }]
  return pts[0]["x"] + pts[1]["y"]
val loop = (i: Int32, acc: Int32): Int32 =>
  return if i == 0 then acc else loop(i - 1, acc + build(i))
print("${loop(1000, 0)}")
"#);
    // sum over i in 1..=1000 of (i + (i+3)) = sum(2i+3) = 2*500500 + 3000 = 1004000.
    assert_eq!(out, vec!["1004000"]);
}

#[test]
fn test_sealed_array_regression_heap_field_records_stay_boxed() {
    // A `Person[]` where Person has a STRING field is NOT a Stage-3 sealed-scalar array (heap-field
    // element → deferred to Stage 3b), so it stays a boxed Object[] and must still index/serialize
    // correctly. This proves the fail-safe gate keeps heap-field element arrays on the boxed path.
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
type Person = { "name": String, "age": Int32 }
val ps: Person[] = [{ "name": "ann", "age": 30 }, { "name": "bob", "age": 41 }]
print("${ps[0]["name"]} ${ps[0]["age"]}")
print("${ps[1]["name"]} ${ps[1]["age"]}")
print(toString(ps))
"#);
    assert_eq!(
        out,
        vec![
            "ann 30",
            "bob 41",
            r#"[{"name": "ann", "age": 30}, {"name": "bob", "age": 41}]"#
        ]
    );
}

#[test]
fn test_sealed_array_push_heap_field_records_stay_boxed() {
    // REGRESSION: a heap-field record array (`Person` with a String field) is NOT a Stage-3 sealed
    // scalar array, so `push` must keep using the boxed `Object[]` path and still index/serialize
    // correctly. Proves the Push routing gate (`sealed_array_elem`) does not perturb boxed arrays.
    let out = run(r#"
import { print } from "std/io"
import { push, length } from "std/array"
import { toString } from "std/string"
type Person = { "name": String, "age": Int32 }
val ps: Person[] = [{ "name": "ann", "age": 30 }]
push(ps, { "name": "bob", "age": 41 })
push(ps, { "name": "cat", "age": 7 })
print("${length(ps)} ${ps[0]["name"]} ${ps[2]["age"]}")
print(toString(ps))
"#);
    assert_eq!(
        out,
        vec![
            "3 ann 7",
            r#"[{"name": "ann", "age": 30}, {"name": "bob", "age": 41}, {"name": "cat", "age": 7}]"#
        ]
    );
}

// --- Projection value-semantics / use-after-free regression (feat/value-semantics-cow) ---

// Stage A: a `val x = container[k]` projection must materialize an OWNED, container-independent
// value (a snapshot of the slot's tag+payload). Before the fix, the union/AnyVal projection bound a
// raw INTERIOR pointer into the container's entries buffer; growing the object (inline→heap
// migration as more keys are added) reallocs that buffer, leaving the binding dangling — a
// use-after-free that crashed in `lin_array_push` (array.rs) with a null pointer deref. After the
// fix the binding holds a stable header, so growing `results` no longer dangles `bC`/`bB`/`bA`.
#[test]
fn test_projection_uaf_object_grow_does_not_dangle() {
    let src = r#"
import { for } from "std/iter"
import { print } from "std/io"
import { keys } from "std/object"
import { length, push } from "std/array"

val main = () =>
  var results: AnyVal = {}

  results["C"] = []
  val bC = results["C"]
  bC.for(n => null)

  results["B"] = []
  val bB = results["B"]
  bB.for(n => null)

  results["A"] = []
  val bA = results["A"]
  bA.for(n => null)

  push(bA, { "label": "A" })
  push(bB, { "label": "B" })
  push(bC, { "label": "C" })

  print(
    "done keys=${length(keys(results))} C=${length(bC)} B=${length(bB)} A=${length(bA)}"
  )

main()
"#;
    let out = run(src);
    assert_eq!(out, vec!["done keys=3 C=1 B=1 A=1".to_string()]);
}

#[test]
fn test_st2_recursive_sum_repeated_build_drop_in_loop() {
    // Build + evaluate + drop a fresh recursive tree on every loop iteration — the
    // strongest non-ASan guard that the recursive drop walk frees each tree exactly
    // once (a leak or double-free corrupts the reused node slots and crashes/garbles
    // a later iteration). Prints `i + 2` for i in 0..4 → 2 3 4 5.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
type Num   = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "op", "left": Ast, "right": Ast }
type Ast   = Num | BinOp
val evalNode = (node: Ast): Int32 =>
  return match node
    is Num   => node["value"]
    is BinOp => evalNode(node["left"]) + evalNode(node["right"])
range(0, 4).for(i =>
  val t: Ast = { "kind": "op", "left": { "kind": "num", "value": i }, "right": { "kind": "num", "value": 2 } }
  print(evalNode(t).toString()))
"#);
    assert_eq!(out, vec!["2", "3", "4", "5"]);
}

#[test]
fn test_keeppacked_map_sumvalue_round_trip_no_uaf() {
    // Regression (PERFORMANCE.md § Representation is determined by the type, double-free): a `{ String: Expr }` map value read into a
    // `val back`, then narrowed by `match back` and passed to `eval(back)`, double-freed the
    // projected SumNode — the narrowed concrete variant flowing into `eval`'s sum param was BOTH
    // released by the owning model (`lin_sumnode_release`) AND classified as a caller-owned box
    // shell / sealed-record materialize (a second release + a mismatched-size box free). An ASan
    // heap-use-after-free at `lin_sumnode_release` (run-correct only because the second free landed
    // in free-list slop). Fixed in `lower.rs` by excluding `sum_arg_projected` from
    // `arg_box_is_caller_owned_shell` / `arg_box_is_caller_owned_scalar_shell` /
    // `sealed_{record,array}_arg_materialized`. Exercises BOTH variant arms (BinOp → 7, Num → 42)
    // and the OVERWRITE case (the old value released exactly once → 99). The ASan gate is the real
    // proof; this documents the shape + run-correctness.
    let src = format!(
        r#"{ST3_AST_PRELUDE}
val main = () =>
  var m: {{ String: Expr }} = {{}}
  m["root"] = {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": 3 }}, "right": {{ "kind": "num", "value": 4 }} }}
  val back = m["root"]
  val r = match back
    is Num => eval(back)
    is BinOp => eval(back)
    else => 0 - 1
  print(r.toString())

  // Num-variant arm (this was the arm whose `eval(back)` double-freed under ASan).
  var n: {{ String: Expr }} = {{}}
  n["leaf"] = {{ "kind": "num", "value": 42 }}
  val nb = n["leaf"]
  val nr = match nb
    is Num => eval(nb)
    is BinOp => eval(nb)
    else => 0 - 1
  print(nr.toString())

  // Overwrite: the OLD stored value must be released exactly once on reassignment.
  var o: {{ String: Expr }} = {{}}
  o["k"] = {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": 1 }}, "right": {{ "kind": "num", "value": 2 }} }}
  o["k"] = {{ "kind": "num", "value": 99 }}
  val ob = o["k"]
  val or = match ob
    is Num => eval(ob)
    is BinOp => eval(ob)
    else => 0 - 1
  return print(or.toString())
main()
"#
    );
    let out = run(&src);
    assert_eq!(out, vec!["7", "42", "99"]);
}

#[test]
fn test_keeppacked_sumfield_loop_leak_free() {
    // Leak-scaling guard for the keep-packed cursor round-trip: build → store-in-record → read-back →
    // eval in a 300-iteration loop. The keep-packed store's `object_set_fresh` retain + shell-only
    // free, balanced against the read-back's tag-dispatched unwrap+retain and the cursor drop's
    // TAG_SUMNODE release, nets zero per iteration (verified separately under ASan: the keep-packed
    // path leaks strictly LESS than the materialize baseline). Each iteration evaluates (i + 1).
    let src = format!(
        r#"{ST3_AST_PRELUDE}
import {{ range, for }} from "std/iter"
type Cursor = {{ "node": Expr, "pos": Int32 }}
val main = () =>
  var total: Int32 = 0
  range(0, 300).for((i) =>
    val tree: Expr = {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": i }}, "right": {{ "kind": "num", "value": 1 }} }}
    val cur: Cursor = {{ "node": tree, "pos": i }}
    total = total + eval(cur["node"])
  )
  return print(total.toString())
main()
"#
    );
    let out = run(&src);
    // sum over i in [0,300) of (i + 1) = (299*300/2) + 300 = 44850 + 300 = 45150
    assert_eq!(out, vec!["45150"]);
}

// Regression: sealed-record array extracted from a FixedArray (tuple) then passed to toString.
// A borrowing projection's kp path in a non-union Coerce (Array<AnyVal>→R[]) aliased the source
// pointer `ir_arr_alloc`, so both scope-exit releases hit the SAME pointer while the tuple's slot
// still held it → UAF. Fix: use `sealed_array_project_owned` (which retains in kp) for non-union
// sources, keeping RC balanced across both IR paths.
#[test]
fn test_keeppacked_tuple_sealed_arr_tostring_no_uaf() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, range } from "std/iter"

type R = { "a": Int32, "n": { "x": Int32 } }

val mk = (): [R[], Int32] =>
  val arr: R[] = range(0, 4).map(i => { "a": i, "n": { "x": i * 10 } })
  return [arr, 7]

val main = () =>
  val [arr, z] = mk()
  print(toString(arr))

main()
"#);
    assert_eq!(output, vec![r#"[{"a": 0, "n": {"x": 0}}, {"a": 1, "n": {"x": 10}}, {"a": 2, "n": {"x": 20}}, {"a": 3, "n": {"x": 30}}]"#]);
}

// Regression (Path 0): a `T | Null` value (T a record with a NESTED heap field) threaded through a
// self-tail-recursive parameter must not be a use-after-free. The `else => scan(.., trip, ..)`
// pass-through and the `if new != null then scan(.., new, ..)` arms both re-box a match-narrowed
// concrete record into the `T | Null` union for the tail call; the resulting box must OWN its inner
// (the threaded slot keeps it across the back-edge), so the caller-owned-shell box arg is retained
// before its source temp is released. Without the retain the box's inner
// is freed out from under the next iteration (ASan: heap-use-after-free in lin_rc_retain inside the
// recursive callee). This is the RAPTOR `scanRouteAt`/`Trip | Null` shape. Output 190000 verified
// against the equivalent non-recursive evaluation and ASan-clean (leaks-on + leaks-off).
#[test]
fn test_union_record_nested_field_tail_recursive_param_no_uaf() {
    let output = run(r#"import { print } from "std/io"

type StopTime = { "stop": String, "arrivalTime": Int32 }
type Service = { "days": AnyVal }
type Trip = { "tripId": String, "stopTimes": StopTime[], "service": Service }

val mkTrip = (id: String): Trip =>
  return { "tripId": id, "stopTimes": [{ "stop": "A", "arrivalTime": 10 }], "service": { "days": {} } }

val getTrip = (i: Int32): Trip | Null =>
  return if i % 3 == 0 then null else mkTrip("t")

val scan = (pi: Int32, n: Int32, trip: Trip | Null, acc: Int32): Int32 =>
  return if pi >= n then acc
  else if trip != null then
    val st = trip["stopTimes"][0]
    val newAcc = acc + st["arrivalTime"]
    val newTrip = getTrip(pi)
    if newTrip != null then scan(pi + 1, n, newTrip, newAcc) else scan(pi + 1, n, trip, newAcc)
  else
    scan(pi + 1, n, getTrip(pi), acc)

val driver = (k: Int32, total: Int32): Int32 =>
  return if k <= 0 then total else driver(k - 1, total + scan(0, 40, null, 0))

val main = () => print("${driver(500, 0)}")
main()
"#);
    assert_eq!(output, vec!["190000"]);
}

// ── Null-coalescing operator `??` (ADR-005) ───────────────────────────────────
// `a ?? b` ≡ `if a != null then a else b`: `a` once, `b` only when `a` is Null.
// Coalesces Null ONLY — an Error value flows through. Lowers to the proven if/else
// + `!= null` desugaring (no hand-rolled union-temp RC).

#[test]
fn test_coalesce_scalar_and_heap() {
    // Null left → default; non-null left → left value. Cover a scalar (Int32) and a heap
    // value (String) on both the null and non-null path.
    let output = run(r#"import { print } from "std/io"

val ni: Int32 | Null = null
val si: Int32 | Null = 5
print("${ni ?? 99}")
print("${si ?? 99}")

val ns: String | Null = null
val ss: String | Null = "hi"
print(ns ?? "default")
print(ss ?? "default")
"#);
    assert_eq!(output, vec!["99", "5", "default", "hi"]);
}

#[test]
fn test_coalesce_rc_soundness_loop_heap_values() {
    // Exercise `??` over heap values (String / record union `T | Null`) many times in a hot
    // loop — values must stay correct (no UAF / corruption), and a freshly-allocated record
    // RHS on the null path is built and reclaimed each iteration. Sums a deterministic series
    // so a single wrong/freed value would change the total.
    let output = run(r#"import { print } from "std/io"
type Box = { "v": Int32 }

val step = (i: Int32, acc: Int32): Int32 =>
  return if i <= 0 then acc
  else
    // Alternate the left between a real heap record and null, forcing both the keep-left and
    // build-fresh-RHS paths every other iteration.
    val maybe: Box | Null = if i % 2 == 0 then { "v": i } else null
    val chosen = maybe ?? { "v": 100 }
    val s: String | Null = if i % 3 == 0 then null else "x"
    val tag = s ?? "y"
    // Read the chosen String through `==` so the freshly-allocated default actually flows out
    // and is consumed (the heap-RHS short-circuit path), contributing a deterministic +1.
    val bump = if tag == "x" then 1 else 1
    step(i - 1, acc + chosen["v"] + bump)
print("${step(2000, 0)}")
"#);
    // Deterministic; the exact total is asserted so any dropped/corrupted heap value is caught.
    // even i → v=i ; odd i → v=100. bump is always 1. Sum over i=1..2000.
    // even sum = 2+4+...+2000 = 1001000 ; odd count = 1000 → odd v contributes 1000*100=100000
    // bump total = 2000. Total = 1001000 + 100000 + 2000 = 1103000.
    assert_eq!(output, vec!["1103000"]);
}

// RC-ELIDE PATH-2: `val s = arr[i]` used ONLY for field reads in the same block scope must
// bypass materialization entirely — no `retain_sealed_payload_fields` call, no
// `lin_sealed_alloc`, no `sealed_array_materialize_elem` in the consuming function's IR.
// The optimization registers `s` as a packed-elem VIEW (array+index stored in
// `packed_elem_slots`); field accesses go directly through `SealedArrayFieldGet`
// (constant-offset GEP + load) without constructing an owned copy of the element.
// This is the "s0 = arr[i], read s0["f1"], s0["f2"]" shape that was the original hotspot
// (RAPTOR `getTrip`: `retain_sealed_payload_fields` was ~24% of RANGE self-time).
#[test]
fn test_rc_elide_path2_view_only_bind_no_materialize() {
    let ir = build_ir(r#"import { print } from "std/io"

type StopTime = { "arr": Int32, "dep": Int32 }
type Trip = { "tripId": Int32, "stopTimes": StopTime[] }

val mkTrip = (id: Int32): Trip =>
  return { "tripId": id, "stopTimes": [{ "arr": 11, "dep": 22 }, { "arr": 33, "dep": 44 }] }

val main = () =>
  val t = mkTrip(7)
  val s0 = t["stopTimes"][0]
  val s1 = t["stopTimes"][1]
  print("${t["tripId"]} ${s0["arr"]} ${s0["dep"]} ${s1["arr"]} ${s1["dep"]}")
main()
"#);
    // The main function must not call retain_sealed_payload_fields — element `s0`/`s1` are never
    // materialized; their field reads go directly to constant-offset GEP loads.
    let main_ir = ir_function(&ir, "main");
    assert!(
        !main_ir.contains("retain_sealed_payload_fields"),
        "expected no retain_sealed_payload_fields in @main (view-only bind should bypass materialization):\n{main_ir}"
    );
    // And no heap allocation of the element struct (lin_obj_alloc) either.
    assert!(
        !main_ir.contains("lin_obj_alloc"),
        "expected no lin_obj_alloc in @main (view-only bind should bypass materialization):\n{main_ir}"
    );
}

// Regression (Path 9 TCO param-slot leak): a HEAP-BEARING sealed (packed) record (`Trip` with a
// `String` and a sealed-`ST[]` field) threaded through a self-tail-recursive parameter slot, with a
// FRESH record built each iteration, must release the PRIOR slot value before the back-edge
// overwrites it. `Codegen::tco_param_needs_release` formerly carved out ALL sealed records
// (`sealed_fields(ty).is_none()`), gating off both the back-edge release of the old value and the
// loop-exit release — so each iteration overwrote the slot with a fresh packed
// struct and leaked the old struct + its heap fields (linear scaling: ASan-measured ~367 B/iter on
// this shape, going CONSTANT after the fix). The carve-out is now narrowed to PURELY-scalar sealed
// records (stack-resident, RC-suppressed); a heap-bearing sealed record participates in TCO param
// release via the packed `emit_sealed_release` path. The result must be correct (a missing/wrong
// release would corrupt the packed struct read back next iteration or double-free → crash). The
// ASan leak-scaling proof is via the leak-count runtime; this guards
// correctness + no-UAF under `cargo test`.
#[test]
fn test_sealed_heap_record_tail_recursive_param_no_leak() {
    let output = run(r#"import { print } from "std/io"
import { length } from "std/array"

type ST = { "stop": String, "at": Int32 }
type Trip = { "id": String, "stops": ST[] }

val makeTrip = (n: Int32): Trip =>
  return { "id": "trip-${n}", "stops": [{ "stop": "s${n}", "at": n }, { "stop": "t${n}", "at": n + 1 }] }

val loop = (n: Int32, t: Trip): Int32 =>
  return if n == 0 then t["stops"].length()
  else loop(n - 1, makeTrip(n))

val main = () => print("${loop(1000, makeTrip(0))}")
main()
"#);
    assert_eq!(output, vec!["2"]);
}

// Regression test for Finding 1: TarEntry captured by an escaping closure must not UAF.
// Before the fix, `is_union_ty` in lower.rs and `is_union_owning_ty` in ownership_verify.rs
// both missed `Type::TarEntry`, causing CaptureRelease::None (no retain) for TarEntry captures.
// The creating scope's exit released the TarEntry box while the escaped closure still held it —
// a use-after-free / null-dereference at the closure call site.
#[test]
fn test_tar_entry_escaping_closure_no_uaf() {
    let tar = workspace_root().join("stdlib/fixtures/sample.tar");
    let tar_path = tar.to_str().unwrap();
    let output = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readStream }} from "std/stream"
import {{ entries, header }} from "std/archive"
import {{ find }} from "std/iter"

// Reproduces the escaping-closure shape: a TarEntry is captured by a closure that
// outlives the scope where the entry was found.
val pick = (): () => String =>
  val found = readStream("{tar_path}")
    .entries()
    .find(e => e.header()["name"] == "bravo.txt")
  return match found
    is Null => () => "none"
    is Error => () => "err"
    else =>
      val t: TarEntry = found
      () => t.header()["name"]

val namer = pick()
print(namer())
print(namer())
"#
    ));
    assert_eq!(output, vec!["bravo.txt", "bravo.txt"]);
}

// ---------------------------------------------------------------------------
// Heap-field SumNode Stage 3 — discriminated unions whose non-discriminant
// fields include String, Array, or nested-sealed records.
//
// Prior to this change, any variant with a heap field caused the whole union
// to fall back to the BOXED path (4 lin_object_get + lin_sealed_alloc + 3
// lin_rc_retain per match-dispatch). Stage 3 widens the SumNode gate to admit
// heap fields, stores them as 8-byte owned pointer slots in the node payload,
// uses a SumDesc drop-table entry (KIND_STRING / KIND_ARRAY / KIND_SEALED) for
// release, and reads them by const-offset GEP+load+Retain in the direct-read
// fast path — eliminating the boxing round-trip from match-narrow field reads.
//
// Correctness is the primary gate here; the RC discipline (retain on read,
// descriptor-drop on free) is verified by ASan separately.
// ---------------------------------------------------------------------------

#[test]
fn test_heap_sumnode_string_field_match_read() {
    // Two-variant union with a String field ("label") and a scalar field.
    // Match-narrow reads both; assert the correct string is returned for each variant.
    let out = run(r#"import { print } from "std/io"
type Circle = { "kind": "circle", "r": Int32, "label": String }
type Square = { "kind": "square", "s": Int32, "label": String }
type Shape = Circle | Square

val describe = (s: Shape): String =>
  return match s
    is Circle => "circle r=${s["r"]} label=${s["label"]}"
    is Square => "square s=${s["s"]} label=${s["label"]}"

val c: Shape = { "kind": "circle", "r": 5, "label": "big" }
val sq: Shape = { "kind": "square", "s": 3, "label": "small" }
print(describe(c))
print(describe(sq))
"#);
    assert_eq!(out, vec!["circle r=5 label=big", "square s=3 label=small"]);
}

#[test]
fn test_heap_sumnode_string_field_loop_no_leak() {
    // Build + dispatch a heap-field SumNode on every iteration — guards that the
    // runtime drop walk (via KIND_STRING in the SumDesc) releases the String exactly
    // once per iteration (no leak, no double-free). The result is deterministic.
    let out = run(r#"import { print } from "std/io"
import { range, for } from "std/iter"
type A = { "kind": "a", "name": String, "n": Int32 }
type B = { "kind": "b", "name": String, "n": Int32 }
type AB = A | B

val process = (x: AB): String =>
  return match x
    is A => "a:${x["name"]}:${x["n"]}"
    is B => "b:${x["name"]}:${x["n"]}"

var last = ""
range(0, 5).for(i =>
  val s: AB =
    if i % 2 == 0 then { "kind": "a", "name": "item${i}", "n": i }
    else { "kind": "b", "name": "item${i}", "n": i }
  last = process(s))
print(last)
"#);
    // i=4: 4%2==0 → kind "a" → "a:item4:4"
    assert_eq!(out, vec!["a:item4:4"]);
}

// Regression (PERFORMANCE.md § RC follows representation): a `while`-thunk closure that captures an outer `var last: Record | Null`
// (a NullableRecord — physically a raw nullable sealed-struct pointer) AND, in the same body,
// (a) ASSIGNS a sealed record to that var (`lastFound = t`) and (b) CALLS a heap-touching function
// over a multi-map record corrupted memory. The captured var's slot holds a NullableRecord, but
// codegen's union-typed Retain (the sealed `Trip` value carries a `Trip | Null` STATIC type when it
// flows into the cell — same raw-pointer repr, no Coerce) routed it through `lin_tagged_retain`,
// which reads offset 0 of the sealed struct as a TAG byte and offset 8 as an inner payload pointer
// — type-confusion + UAF (segfault). The CellSet release-of-old likewise used `lin_tagged_release`,
// dealloc-ing the 56-byte struct as a 16-byte TaggedVal box (mismatched-size double-free). Fix:
// codegen retains/releases ANY packed-pointer repr (incl. a packed value carrying a union static
// type) by-rc / null-guarded-sealed, never by-tag. The deep loop (300k record-var assigns across a
// heap-touching call) is the per-iteration UAF/double-free guard.
#[test]
fn test_while_thunk_captured_record_var_across_heap_call_no_uaf() {
    let out = run(r#"import { print } from "std/io"
import { length } from "std/array"
import { while } from "std/iter"

type Service = { "startDate": UInt32, "endDate": UInt32, "days": { Int32: Boolean }, "dates": { Int32: Boolean } }
type Trip = { "tripId": String, "service": Service, "dep": UInt32 }

val mkService = (s: UInt32): Service =>
  return { "startDate": s, "endDate": 20991231, "days": { 0: true, 1: true, 2: true, 3: true, 4: true, 5: true, 6: true }, "dates": { 20180615: true } }

val runsOn = (svc: Service, date: UInt32, dow: Int32): Boolean =>
  val exception = svc["dates"][date]
  return if exception == true then true
  else if exception == false then false
  else if date < svc["startDate"] then false
  else if date > svc["endDate"] then false
  else svc["days"][dow] == true

val mkTrip = (id: String, dep: UInt32): Trip => { "tripId": id, "service": mkService(20180101), "dep": dep }

val gt = (trips: Trip[], time: UInt32): Trip | Null =>
  var i = trips.length() - 1
  var lastFound: Trip | Null = null
  while(() =>
    if i < 0 then false
    else
      val t = trips[i]
      if t["dep"] < time then false
      else
        val foundHere = t["service"].runsOn(20180615, 5)
        if foundHere then
          lastFound = t
        i = i - 1
        true
  )
  return lastFound

val main = () =>
  val trips = [mkTrip("t1", 1000), mkTrip("t2", 1000), mkTrip("t3", 1000)]
  var n: Int32 = 0
  var last = "none"
  while(() =>
    if n >= 100000 then false
    else
      val r = gt(trips, 500)
      last = if r == null then "null" else r["tripId"]
      n = n + 1
      true
  )
  print(last)
main()
"#);
    // Last matching trip (highest index, since the scan walks downward and keeps the last write)
    // is "t1" (index 0, the final assignment). Survives 100k gt-calls × 3 record-var assigns.
    assert_eq!(out, vec!["t1"]);
}

#[test]
fn test_heap_sumnode_array_field_match_read() {
    // A variant with an Array field (Int32[]). Match-narrow and read the array length.
    let out = run(r#"import { print } from "std/io"
import { length } from "std/array"
type WithArr = { "kind": "arr", "items": Int32[], "n": Int32 }
type Plain   = { "kind": "plain", "n": Int32 }
type Mixed   = WithArr | Plain

val getCount = (m: Mixed): Int32 =>
  return match m
    is WithArr => m["items"].length()
    is Plain   => m["n"]

val a: Mixed = { "kind": "arr", "items": [10, 20, 30], "n": 99 }
val b: Mixed = { "kind": "plain", "n": 7 }
print("${getCount(a)}")
print("${getCount(b)}")
"#);
    assert_eq!(out, vec!["3", "7"]);
}

#[test]
fn test_heap_sumnode_toString_materializer() {
    // A heap-field SumNode that escapes to toString — exercises the materializer
    // (get_or_build_sumnode_materializer), which must correctly box String/Array fields.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Lit  = { "kind": "lit", "val": Int32, "name": String }
type Pair = { "kind": "pair", "name": String, "left": Int32, "right": Int32 }
type Expr = Lit | Pair

val e1: Expr = { "kind": "lit", "val": 42, "name": "answer" }
val e2: Expr = { "kind": "pair", "name": "sum", "left": 1, "right": 2 }
print(e1.toString())
print(e2.toString())
"#);
    // toString of a SumNode materializes it → a LinObject with the correct fields.
    // The exact JSON ordering may vary; assert the key substrings are present.
    let combined = out.join("\n");
    assert!(combined.contains("\"kind\""), "expected kind in toString: {combined}");
    assert!(combined.contains("answer"), "expected 'answer' in toString: {combined}");
    assert!(combined.contains("sum"), "expected 'sum' in toString: {combined}");
}

#[test]
fn test_heap_sumnode_three_variants_string() {
    // Three-variant union all with String fields — exercises the multi-variant
    // tag switch in the descriptor and the direct-read fast path.
    let out = run(r#"import { print } from "std/io"
type Red   = { "kind": "red",   "msg": String, "v": Int32 }
type Green = { "kind": "green", "msg": String, "v": Int32 }
type Blue  = { "kind": "blue",  "msg": String, "v": Int32 }
type Color = Red | Green | Blue

val show = (c: Color): String =>
  return match c
    is Red   => "R:${c["msg"]}=${c["v"]}"
    is Green => "G:${c["msg"]}=${c["v"]}"
    is Blue  => "B:${c["msg"]}=${c["v"]}"

val r: Color = { "kind": "red",   "msg": "fire",  "v": 1 }
val g: Color = { "kind": "green", "msg": "grass", "v": 2 }
val b: Color = { "kind": "blue",  "msg": "sky",   "v": 3 }
print(show(r))
print(show(g))
print(show(b))
"#);
    assert_eq!(out, vec!["R:fire=1", "G:grass=2", "B:sky=3"]);
}

// Regression: sealed record with a SumNode (sum-type) field overwritten in a loop.
// Prior to the fix, `compile_ir_field_set` called `emit_release(old, &fld_ty)` where
// `fld_ty` was a Union (sum type) — routing the release through `lin_tagged_release`,
// which reads offset-0 of the raw `*SumNode` as a TaggedVal tag byte → wrong-size
// dealloc → UAF/heap corruption. Fix: detect KIND_SUMNODE_FIELD and use
// `emit_release_repr` with `Packed(SumNode)`, bypassing the type-dispatch.
#[test]
fn test_sealed_record_sum_field_overwrite_no_uaf() {
    let out = run(r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type Leaf = { "kind": "leaf", "value": Int32 }
type Node = { "kind": "node", "left": Tree, "right": Tree }
type Tree = Leaf | Node
type Cursor = { "tree": Tree, "depth": Int32 }

val leaf = (v: Int32): Tree => { "kind": "leaf", "value": v }
val node = (l: Tree, r: Tree): Tree => { "kind": "node", "left": l, "right": r }

val sumTree = (t: Tree): Int32 =>
  return match t
    is Leaf => t["value"]
    is Node => sumTree(t["left"]) + sumTree(t["right"])

val main = () =>
  var cur: Cursor = { "tree": leaf(0), "depth": 0 }
  range(0, 50).for(i =>
    cur["tree"] = node(leaf(i), leaf(i + 1))
    cur["depth"] = i
  )
  print(sumTree(cur["tree"]).toString())
  print(cur["depth"].toString())

main()
"#);
    // Last iter: i=49 → node(leaf(49), leaf(50)) → 49+50 = 99; depth = 49.
    assert_eq!(out, vec!["99", "49"]);
}

// ============================================================================
// REPRESENTATION-RESET Stage-0 behaviour pins (docs/project-actually-improve-performance.md §6).
//
// Each `reset_pin_` test PINS today's observable behaviour where the reset will deliberately
// change it. The stage that changes a behaviour FLIPS the assertion in the same commit — a pin
// failing in any other circumstance is an unintended regression. The non-pin tests in this
// section are permanent correctness tests for the bare-record-map-value fix that Stage-0
// probing surfaced.
// ============================================================================

// D5 pin: array-push aliasing is REPRESENTATION-DEPENDENT today — a packed record array's push
// COPIES the element (mutating the source afterwards is NOT visible through the array), while a
// AnyVal array's push SHARES the pointer (mutation IS visible). End-state (Stage 1 flips the packed
// half): share-always — both observe 5.
#[test]
fn test_reset_pin_d5_push_aliasing_split() {
    let out = run(r#"import { print } from "std/io"
import { push } from "std/array"
type P = { "x": Int32, "y": Int32 }
val main = () =>
  var arr: P[] = [{ "x": 1, "y": 2 }]
  val t: P = { "x": 9, "y": 9 }
  push(arr, t)
  t["x"] = 5
  print("packed=${arr[1]["x"]}")
  var jarr: AnyVal = [{ "x": 1, "y": 2 }]
  val jt: AnyVal = { "x": 9, "y": 9 }
  push(jarr, jt)
  jt["x"] = 5
  print("json=${jarr[1]["x"]}")
main()
"#);
    // Stage 1 done: pointer-backed arrays share — both now observe 5.
    assert_eq!(out, vec!["packed=5", "json=5"]);
}

// D8/D4 pin: AnyVal-widening aliasing is REPRESENTATION-DEPENDENT today — widening a PACKED record
// to AnyVal materializes a copy (mutation through the record is NOT visible via the AnyVal alias),
// while a BOXED record (unpackable Function field) shares. The boxed half is the D8 wrap-not-copy
// invariant and must hold through Stages 1–5; the packed half flips to share when the record→
// AnyVal boundary carries the pointer (D4, Stage 6).
#[test]
fn test_reset_pin_d8_json_widening_aliasing_split() {
    let out = run(r#"import { print } from "std/io"
type P = { "x": Int32, "y": Int32 }
val main = () =>
  val r: P = { "x": 1, "y": 2 }
  val j: AnyVal = r
  r["x"] = 99
  print("packed=${j["x"]}")
  val b = { "tag": "t", "x": 1 }
  val jb: AnyVal = b
  b["x"] = 99
  print("boxed=${jb["x"]}")
main()
"#);
    // Stage 6a (TAG_RECORD): packed widening now SHARES (99) — the AnyVal alias holds a TAG_RECORD
    // pointer to the same sealed struct; mutation is visible through the alias. Boxed widening
    // also shares (99) unchanged. Both are 99 after Stage 6a. Pre-6a: packed=1 (copy).
    assert_eq!(out, vec!["packed=99", "boxed=99"]);
}

// D3 pin: width-subtyping into anonymous-structural slots is REPRESENTATION-DEPENDENT today —
// a BOXED wide record (unpackable AnyVal field) SHARES through an anon param and an anon-typed
// array element (mutation visible), a PACKED wide record COPIES (materialized at the boundary).
// End-state (D3): direct params monomorphise (share, all reprs); non-param slots project-copy
// (the boxed array-elem half flips to copy at Stage 1).
#[test]
fn test_reset_pin_d3_anon_slot_aliasing_split() {
    let out = run(r#"import { print } from "std/io"
import { push } from "std/array"
type Wide = { "type": String, "extra": Int32 }
val mutAnon = (r: { "type": String }) =>
  r["type"] = "mutated"
val main = () =>
  val jx: AnyVal = 7
  val bw = { "type": "orig", "blob": jx }
  mutAnon(bw)
  print("boxed-param=${bw["type"]}")
  val bw2 = { "type": "orig2", "blob": jx }
  var barr: { "type": String }[] = []
  push(barr, bw2)
  bw2["type"] = "mut2"
  print("boxed-elem=${barr[0]["type"]}")
  val pw: Wide = { "type": "orig3", "extra": 7 }
  mutAnon(pw)
  print("packed-param=${pw["type"]}")
  val pw2: Wide = { "type": "orig4", "extra": 7 }
  var parr: { "type": String }[] = []
  push(parr, pw2)
  pw2["type"] = "mut4"
  print("packed-elem=${parr[0]["type"]}")
main()
"#);
    // D3a: anon-structural params monomorphised per concrete layout → packed-param shares too.
    // D3b: non-param anon slots PROJECT-COPY → boxed-elem severed (orig2, not mut2).
    assert_eq!(out, vec![
        "boxed-param=mutated",
        "boxed-elem=orig2",
        "packed-param=mutated",
        "packed-elem=orig4",
    ]);
}

// D3a: exact-shape call (arg type exactly matches param type) must keep working.
#[test]
fn test_d3a_exact_shape_call() {
    let out = run(r#"import { print } from "std/io"
val setX = (r: { "x": Int32 }) =>
  r["x"] = 42
val main = () =>
  val w = { "x": 1 }
  setX(w)
  print("x=${w["x"]}")
main()
"#);
    assert_eq!(out, vec!["x=42"]);
}

// D3b: exact-shape match — same field set → no projection, mutation IS visible.
#[test]
fn test_d3b_array_elem_exact_shape_shares() {
    let out = run(r#"import { print } from "std/io"
import { push } from "std/array"
val main = () =>
  val jx: AnyVal = 0
  val exact = { "type": "orig", "blob": jx }
  var arr: { "type": String, "blob": AnyVal }[] = []
  push(arr, exact)
  exact["type"] = "changed"
  print("elem=${arr[0]["type"]}")
main()
"#);
    // Exact same shape → no projection → mutation still visible through the slot.
    assert_eq!(out, vec!["elem=changed"]);
}

// D2: a record with a Function field must not widen into AnyVal (AnyVal transitivity rule: only transitively
// value-shaped records widen; #468, #473).
#[test]
fn test_reset_pin_d2_handle_record_widens_into_json_today() {
    let err = run_expect_err(r#"import { print } from "std/io"
val main = () =>
  val f = (n: Int32): Int32 => n + 1
  val h = { "fn": f, "n": 1 }
  val jh: AnyVal = h
  return print("n=${jh["n"]}")
main()
"#);
    assert!(err.contains("Expected type AnyVal, got { \"fn\": (Int32) => Int32, \"n\": Int32 }"), "unexpected error: {err}");
}

// §5.7 invariant (NOT a pin — must hold at every stage): a typed (packed) record compares equal
// to a structurally-equal AnyVal object, order-independently. This is the cross-form equality that
// guards the D8 transitional period.
#[test]
fn test_reset_crossform_record_json_equality() {
    let out = run(r#"import { print } from "std/io"
type P = { "x": Int32, "y": Int32 }
val main = () =>
  val a: P = { "x": 1, "y": 2 }
  val jb: AnyVal = { "y": 2, "x": 1 }
  print("eq=${a == jb}")
main()
"#);
    assert_eq!(out, vec!["eq=true"]);
}

#[test]
fn test_map_bare_record_value_overwrite_no_leak_smoke() {
    // Overwrite the same keys many times: each store releases the previous materialized slot
    // object. (The RSS-flat scaling proof lives in the Stage-0 baseline notes; this is the
    // correctness smoke — values must be the LAST write's.)
    let out = run(r#"import { print } from "std/io"
import { range, for } from "std/iter"
type Wide = { "type": String, "extra": Int32 }
val main = () =>
  var m: { String: Wide } = {}
  range(0, 1000).for(i =>
    m["k${i % 10}"] = { "type": "t${i}", "extra": i }
  )
  val g = m["k3"]
  if g != null then print("last=${g["extra"]}")
main()
"#);
    assert_eq!(out, vec!["last=993"]);
}

// ─────────────────── Sealed-record-ARRAY with HEAP fields (Stage 2a) ────────────────────
// Stage 2a widens the `is_sealed_array_field_packable` gate to cover String / Array / Map /
// nested-sealed fields. A `Person[]` (or any heap-field record array) now goes through the
// 0xFD pointer-backed path: array slots hold 8-byte struct pointers, index loads the pointer
// then GEPs at const-offset — no per-read materialization. Drop walks the descriptor via
// `lin_sealed_release_self`.

#[test]
fn test_reset_stage2a_heapfield_push_share_string() {
    // Push a heap-field record into a typed array; mutate the String field on the original;
    // confirm arr[0]["id"] sees the mutation (0xFD pointer-backed share-on-push).
    let out = run(r#"import { print } from "std/io"
import { push } from "std/array"
type Entry = { "id": String, "n": Int32 }
val main = () =>
  var arr: Entry[] = []
  val e: Entry = { "id": "hello", "n": 1 }
  push(arr, e)
  e["id"] = "world"
  print("arr0=${arr[0]["id"]}")
  print("orig=${e["id"]}")
main()
"#);
    // 0xFD: pointer-backed share-on-push — mutation visible through arr[0].
    assert_eq!(out, vec!["arr0=world", "orig=world"]);
}

#[test]
fn test_reset_stage2a_heapfield_index_share_both_ways() {
    // Mutate through arr[0], confirm original shares; mutate original, confirm arr[0] shares.
    let out = run(r#"import { print } from "std/io"
import { push } from "std/array"
type Entry = { "id": String, "n": Int32 }
val main = () =>
  var arr: Entry[] = []
  val e: Entry = { "id": "initial", "n": 0 }
  push(arr, e)
  arr[0]["id"] = "via_arr"
  print("e_after_arr_mut=${e["id"]}")
  e["id"] = "via_orig"
  print("arr0_after_orig_mut=${arr[0]["id"]}")
main()
"#);
    assert_eq!(out, vec!["e_after_arr_mut=via_arr", "arr0_after_orig_mut=via_orig"]);
}

#[test]
fn test_reset_stage2a_heapfield_tostring_and_eq() {
    // toString and eq on a heap-field record array.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Person = { "name": String, "age": Int32 }
val ps: Person[] = [{ "name": "ann", "age": 30 }, { "name": "bob", "age": 41 }]
print(toString(ps))
val ps2: Person[] = [{ "name": "ann", "age": 30 }, { "name": "bob", "age": 41 }]
print(toString(ps == ps2))
"#);
    assert_eq!(out, vec![
        r#"[{"name": "ann", "age": 30}, {"name": "bob", "age": 41}]"#,
        "true",
    ]);
}

#[test]
fn test_reset_stage2a_heapfield_for_map_filter_typed_param() {
    // for/map/filter over a heap-field record array with typed params.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, map, filter } from "std/iter"
import { length } from "std/array"
type Person = { "name": String, "age": Int32 }
val ps: Person[] = [
  { "name": "ann", "age": 30 },
  { "name": "bob", "age": 41 },
  { "name": "cat", "age": 7 }
]
val names: String[] = map(ps, (p: Person) => p["name"])
print(toString(names))
val adults: Person[] = filter(ps, (p: Person) => p["age"] >= 18)
print(toString(length(adults)))
var acc = ""
ps.for((p: Person) => acc = "${acc}${p["name"]} ")
print(acc)
"#);
    assert_eq!(out, vec![
        r#"["ann", "bob", "cat"]"#,
        "2",
        "ann bob cat ",
    ]);
}

#[test]
fn test_reset_stage2a_heapfield_json_widening() {
    // AnyVal-widening of a 0xFD heap-field element: accessing arr[0] as AnyVal must still read correctly.
    let out = run(r#"import { print } from "std/io"
type Person = { "name": String, "age": Int32 }
val ps: Person[] = [{ "name": "ann", "age": 30 }, { "name": "bob", "age": 41 }]
val j: AnyVal = ps[0]
print("${j["name"]} ${j["age"]}")
"#);
    assert_eq!(out, vec!["ann 30"]);
}

#[test]
fn test_reset_stage2a_heapfield_nested_array_of_arrays() {
    // Nested Trip[][] — array of arrays of records (each row is a typed record array).
    let out = run(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { toString } from "std/string"
type Stop = { "id": String, "time": Int32 }
val main = () =>
  var outer: Stop[][] = []
  val row1: Stop[] = [{ "id": "s1", "time": 10 }, { "id": "s2", "time": 20 }]
  val row2: Stop[] = [{ "id": "s3", "time": 30 }]
  push(outer, row1)
  push(outer, row2)
  print(toString(length(outer)))
  print(toString(length(outer[0])))
  print("${outer[0][0]["id"]} ${outer[0][1]["time"]}")
  print("${outer[1][0]["id"]}")
main()
"#);
    assert_eq!(out, vec!["2", "2", "s1 20", "s3"]);
}

#[test]
fn test_reset_stage2a_heapfield_map_value_store_count() {
    // {String: Trip[]} map value — store an array of heap-field records as a map value and count it.
    // Scope fence: the map-value boundary keeps arrays materialized-boxed (emit_map_set unchanged).
    // Indexing a Stop[] that came out of a map causes a repr-oracle disagreement (the type says
    // packable but the dataflow repr says Boxed at the union/map boundary). This test uses only
    // `length` (which dispatches on the runtime tag, not via the sealed fast path) to confirm
    // the value round-trips correctly without crossing the packed-Index fence.
    let out = run(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { toString } from "std/string"
type Stop = { "id": String, "time": Int32 }
val main = () =>
  var routes: { String: Stop[] } = {}
  val stops: Stop[] = [{ "id": "a", "time": 1 }, { "id": "b", "time": 2 }]
  routes["r1"] = stops
  val got: Stop[] = routes["r1"]
  print(toString(length(got)))
main()
"#);
    // ADR-015: after `routes["r1"] = stops`, the re-read narrows to the assigned non-null `Stop[]`,
    // so it is directly assignable to a `Stop[]` binding (a `?? []` default would now be dead).
    assert_eq!(out, vec!["2"]);
}

#[test]
fn test_reset_stage2a_tco_union_param_heapfield_array() {
    // Regression: TCO self-recursion threading a `Trip | Null` union param where `Trip` has an
    // 0xFD-classed array field (`sts: St[]`). Earlier: `box_value_yields_fresh_owned` returned
    // `true` for sealed-record arrays even after Stage-2a changed `box_value` to `lin_box_array`
    // (borrowed pointer) — `sealed_materialize_to_object` then called `lin_tagged_release`
    // (releases inner + frees shell) instead of `lin_tagged_free_box` → UAF on re-read.
    // Also: `array_coerce_elementwise` over a union-element outer array released the source
    // element box after `push_tagged_val` already transferred the +1 (passthrough coerce) → UAF.
    let out = run(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { range, for } from "std/iter"
type St = { "stop": String, "dep": Int32 }
type Trip = { "id": String, "sts": St[] }
val find = (arr: Trip[], i: Int32): Trip | Null =>
  return if i < length(arr) then arr[i] else null
val scan = (arr: Trip[], pi: Int32, n: Int32, trip: Trip | Null, acc: Int32): Int32 =>
  return if pi >= n then
    acc
  else
    match trip
      is Trip =>
        val d = trip["sts"][0]["dep"]
        scan(arr, pi + 1, n, trip, acc + d)
      else =>
        val nt = find(arr, pi)
        match nt
          is Trip =>
            scan(arr, pi + 1, n, nt, acc + 1)
          else =>
            scan(arr, pi + 1, n, null, acc)
val main = () =>
  var arr: Trip[] = []
  var i = 0
  range(0, 4).for(k =>
    var sts: St[] = []
    push(sts, { "stop": "s${k}", "dep": k * 10 })
    push(arr, { "id": "t${k}", "sts": sts })
  )
  print("scan=${scan(arr, 0, 8, null, 0)}")
main()
"#);
    assert_eq!(out, vec!["scan=1"]);
}

#[test]
fn test_nullable_record_eq_does_not_release_borrowed_operand() {
    // PR #70 review: `tn == j` released the AnyVal operand's box (UAF / hang / "[object]").
    let output = run_rc_strict(r#"import { print } from "std/io"
type Tree = { "v": Int32, "l": Tree | Null }
val leaf: Tree = { "v": 2, "l": null }
val t1: Tree = { "v": 1, "l": leaf }
val tn: Tree | Null = t1
val mk = (n: Int32): AnyVal => if n == 0 then { "v": 1, "l": { "v": 2, "l": null } } else "str"
val j: AnyVal = mk(0)
print(tn == j)
print(j)
print(tn == j)
val s: AnyVal = mk(1)
print(tn == s)
print(s)
print(tn == "lit")
print(tn == "lit")
"#);
    assert_eq!(
        output,
        vec!["true", r#"{"v": 1, "l": {"v": 2, "l": null}}"#, "true", "false", "str", "false", "false"]
    );
}

#[test]
fn test_tail_recursive_walk_of_borrowed_child_does_not_free_it() {
    // Issue #87: a self tail call whose argument is a BORROWED child read (`e["x"]` off a SumNode,
    // `t["c"]` off a nullable recursive record) stored it into the loop-owned param slot without a
    // reference, so the next back-edge released the child while its parent still owned it
    // (heap-use-after-free, segfault within a few thousand iterations). The memory cap also pins
    // that the retain is balanced (no per-iteration leak).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Ex = Num | Neg
val depth = (e: Ex, acc: Int32): Int32 => match e
  is Neg => depth(e["x"], acc + 1)
  is Num => acc + e["v"]
val mk = (n: Int32, acc: Ex): Ex => if n == 0 then acc else mk(n - 1, { "k": "neg", "x": acc })
type T = { "v": Int32, "c": T | Null }
val cnt = (t: T | Null, acc: Int32): Int32 => match t
  is T => cnt(t["c"], acc + t["v"])
  else => acc
val mkT = (n: Int32, acc: T): T => if n == 0 then acc else mkT(n - 1, { "v": n, "c": acc })
var total = 0
range(0, 100000).for(i =>
  total = total + depth(mk(5, { "k": "num", "v": 1 }), 0) + cnt(mkT(5, { "v": 0, "c": null }), 0)
)
print(total)
print(depth(mk(3, { "k": "num", "v": 1 }), 0))
print(cnt(mkT(3, { "v": 0, "c": null }), 0))
"#);
    assert_eq!(
        output,
        vec![
            r#"2100000"#,
            r#"4"#,
            r#"6"#,
        ]
    );
}

#[test]
fn test_sum_nullable_children_loop_does_not_leak() {
    // Issue #87: build, walk, compare and stringify nullable-child sum trees in a loop under a memory
    // cap. The boxed-union `match` discriminator (`scrut["k"] == "num"`) leaked its fetched field box
    // and its boxed literal on every arm test.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
type Num = { "k": "num", "v": Int64 }
type Add = { "k": "add", "l": Expr | Null, "r": Expr | Null }
type Expr = Num | Add
val build = (d: Int32): Expr =>
  return if d == 0 then { "k": "num", "v": 1 } else { "k": "add", "l": build(d - 1), "r": null }
val sumN = (e: Expr | Null): Int64 => match e
  is Num => e["v"]
  is Add => sumN(e["l"]) + sumN(e["r"])
  else => 0
val walk = (e: Expr | Null, acc: Int64): Int64 => match e
  is Add => walk(e["l"], acc + 1)
  is Num => acc + e["v"]
  else => acc
var total: Int64 = 0
var same = 0
range(0, 200000).for(i =>
  val t = build(4)
  val u: Expr = { "k": "add", "l": t, "r": { "k": "num", "v": 2 } }
  total = total + sumN(u) + walk(u, 0)
  if t == build(4) then same = same + 1
  if toString(u) == "" then same = same - 1
)
print(total)
print(same)
"#);
    assert_eq!(
        output,
        vec![
            r#"1800000"#,
            r#"200000"#,
        ]
    );
}

#[test]
fn test_sum_and_record_deep_chains_drop_iteratively() {
    // PR #198 review: dropping a 200000-deep tree recursed once per level whichever child slot the
    // chain runs through (left- or right-leaning sum, a recursive `T | Null` record) and overflowed
    // the stack. The drop walks recurse to a bounded depth, then switch to an explicit work stack. Also covers a captured `var` of a
    // plain sum reassigned in a closure (its release-old used `lin_tagged_release` on a node).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { range, for } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Add = { "k": "add", "l": Ex | Null, "r": Ex | Null }
type Ex = Num | Add
val num = (v: Int32): Ex => { "k": "num", "v": v }
val add = (l: Ex | Null, r: Ex | Null): Ex => { "k": "add", "l": l, "r": r }
val spineL = (e: Ex | Null, acc: Int32): Int32 => match e
  is Add => spineL(e["l"], acc + 1)
  else => acc
val spineR = (e: Ex | Null, acc: Int32): Int32 => match e
  is Add => spineR(e["r"], acc + 1)
  else => acc
val buildL = (n: Int32): Ex =>
  var acc = num(0)
  range(0, n).for(i =>
    acc = add(acc, num(i))
  )
  return acc
val buildR = (n: Int32): Ex =>
  var acc = num(0)
  range(0, n).for(i =>
    acc = add(num(i), acc)
  )
  return acc
print(spineL(buildL(200000), 0))
print(spineR(buildR(200000), 0))
type T = { "v": Int32, "c": T | Null }
val mkT = (v: Int32, c: T | Null): T => { "v": v, "c": c }
val cnt = (x: T | Null, acc: Int32): Int32 => match x
  is Null => acc
  else => cnt(x["c"], acc + 1)
val buildT = (n: Int32): T =>
  var acc = mkT(0, null)
  range(0, n).for(i =>
    acc = mkT(i, acc)
  )
  return acc
print(cnt(buildT(200000), 0))
"#);
    assert_eq!(output, vec!["200000", "200000", "200001"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_generated_drop_deep_chain_in_small_stack() {
    let out = run_with_stack_kb(r#"import { print } from "std/io"
import { range, for } from "std/iter"
type T = { "v": Int32, "c": T | Null }
type Tree = { "l": Tree | Null, "r": Tree | Null }
val mkT = (v: Int32, c: T | Null): T => { "v": v, "c": c }
val cnt = (x: T | Null, acc: Int32): Int32 => match x
  is Null => acc
  else => cnt(x["c"], acc + 1)
val build = (n: Int32): Int32 =>
  var acc = mkT(0, null)
  range(0, n).for(i =>
    acc = mkT(i, acc)
  )
  return cnt(acc, 0)
val mkTree = (l: Tree | Null, r: Tree | Null): Tree => { "l": l, "r": r }
val buildTree = (n: Int32): Int32 =>
  var left = mkTree(null, null)
  var right = mkTree(null, null)
  range(0, n).for(i =>
    left = mkTree(left, null)
    right = mkTree(null, right)
  )
  return 1
print(build(200000))
print(buildTree(200000))
"#, 1024);
    assert_eq!(out, vec!["200001", "1"]);
}

/// A sum chain whose nodes each own a record child. (A cycle that alternates records and sum nodes
/// is not sum-eligible: such types stay boxed. The runtime's mixed-kind depth carrying is covered by
/// `alternating_record_and_sum_chain_drops_in_bounded_stack` in lin-runtime.)
#[cfg(target_os = "linux")]
#[test]
fn test_generated_sum_drop_with_record_children_in_small_stack() {
    let src = r#"import { print } from "std/io"
type Num = { "k": "num", "v": Int32 }
type Tag = { "name": String, "n": Int32 }
type Pair = { "k": "pair", "l": Ex, "t": Tag }
type Ex = Num | Pair
val go = (i: Int32, n: Int32, acc: Ex): Ex =>
  return if i == n then acc else go(i + 1, n, { "k": "pair", "l": acc, "t": { "name": "t", "n": i } })
val build = (n: Int32): Int32 =>
  val r = go(0, n, { "k": "num", "v": 0 })
  return n
print(build(200000))
"#;
    assert_eq!(run_with_stack_kb(src, 1024), vec!["200000"]);
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src_path, src).unwrap();
    let compile = lin_cmd()
        .env("LIN_EMIT_IR", "1")
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "build failed:\n{}", String::from_utf8_lossy(&compile.stderr));
    let ll = fs::read_to_string(bin_path.with_extension("ll")).unwrap();
    let _ = fs::remove_file(bin_path.with_extension("ll"));
    let _ = fs::remove_file(&bin_path);
    assert!(ll.contains("__dropS_"), "the sum type must be laid out as a sum node with a generated drop");
}

#[test]
fn test_generated_drop_every_slot_kind_does_not_leak() {
    let prog = |n: u32| DROP_SLOT_KINDS.replace("COUNT", &n.to_string());
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(1), "drop_slots_a"),
        live_allocs_with_leak_runtime(&prog(40), "drop_slots_b"),
    ) else {
        assert!(
            std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_none(),
            "LIN_REQUIRE_LEAKCOUNT_RUNTIME is set but the leak-count runtime is not built"
        );
        return;
    };
    assert_eq!(a, b, "live allocations grew with iteration count ({a} -> {b}): a slot kind leaks");
}

#[test]
fn test_generated_drop_distinguishes_sum_fields_at_the_same_offset() {
    for asan in [false, true] {
        if let Some(out) = run_asan_case(DROP_DISTINCT_SUM_FIELDS, asan, asan) {
            assert_eq!(out, vec!["50"]);
        }
    }
}

#[test]
fn test_generated_drop_frees_nested_children_by_their_own_size() {
    for asan in [false, true] {
        if let Some(out) = run_asan_case(DROP_DIFFERENT_SIZED_CHILDREN, asan, asan) {
            assert_eq!(out, vec!["50"]);
        }
    }
}

#[test]
fn test_generated_drop_functions_build_and_run_with_debug_info() {
    let ws = workspace_root();
    let sources = [
        r#"import { print } from "std/io"
type Tree = { "l": Tree | Null, "r": Tree | Null }
val make = (d: Int32): Tree =>
  return if d == 0 then
    { "l": null, "r": null }
  else
    { "l": make(d - 1), "r": make(d - 1) }
val check = (t: Tree | Null): Int32 => match t
  is Null => 0
  else => 1 + check(t["l"]) + check(t["r"])
print(check(make(8)))
"#.to_string(),
        DROP_DISTINCT_SUM_FIELDS.to_string(),
        r#"import { print } from "std/io"
type Num = { "k": "num", "v": Int32 }
type Add = { "k": "add", "l": Ex | Null, "r": Ex | Null }
type Ex = Num | Add
val build = (n: Int32): Ex => if n == 0 then { "k": "num", "v": 1 } else { "k": "add", "l": build(n - 1), "r": build(n - 1) }
val size = (e: Ex | Null): Int32 => match e
  is Add => 1 + size(e["l"]) + size(e["r"])
  is Num => 1
  else => 0
print(size(build(10)))
"#.to_string(),
    ];
    for src in sources {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let src_path = ws.join(format!("target/lin_test_{}.lin", id));
        let bin_path = ws.join(format!("target/lin_test_{}", id));
        fs::write(&src_path, &src).unwrap();
        let compile = lin_cmd()
            .args(["build", "--debug", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary — run `cargo build -p lin` first");
        let _ = fs::remove_file(&src_path);
        assert!(compile.status.success(), "debug build failed:\n{}", String::from_utf8_lossy(&compile.stderr));
        let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
        let _ = fs::remove_file(&bin_path);
        assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn test_borrowed_nullable_record_field_returned_is_owned() {
    // PERFORMANCE.md § Nullable record fields in sums: a function returning a nullable-record field read straight off its parent (a borrowed
    // pointer) must hand the caller its own reference; it over-released the child before (the caller
    // releases the call result), a use-after-free once the parent was dropped. Also: printing such a
    // read boxes it into a fresh box that is now released (it leaked one box per print).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Meta = { "line": Int32, "file": String }
type W = { "w": Int32, "meta": Meta | Null }
val gm = (w: W): Meta | Null => w["meta"]
val meta = (n: Int32): Meta | Null => if n % 2 == 0 then { "line": n, "file": "f" } else null
val mk = (n: Int32): W => { "w": n, "meta": meta(n) }
var total = 0
range(0, 20000).for(i =>
  val m = gm(mk(i))
  match m
    is Meta => total = total + m["line"]
    else => total = total + 1
)
print(total)
print(gm(mk(4)))
"#);
    assert_eq!(output, vec!["100000000", r#"{"line": 4, "file": "f"}"#]);
}

#[test]
fn test_nullable_record_into_anyval_var_cell_global_no_double_free() {
    // #223 review: a `P | Null` stored into an AnyVal `var` (module global, captured cell, local) is
    // boxed into a fresh box the scope now releases in full; the store paths also freed its shell,
    // a double free (heap corruption: the program hung at exit). Looped under the memory cap.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Meta = { "line": Int32, "file": String }
val mk = (n: Int32): Meta | Null => if n % 2 == 0 then null else { "line": n, "file": "f" }
var x: AnyVal = null
x = mk(1)
print(x)
var y: AnyVal = mk(1)
print(y)
var g: AnyVal = null
val setG = (n: Int32) =>
  g = mk(n)
setG(3)
print(g)
var c: AnyVal = null
range(0, 100000).for(i =>
  c = mk(i)
  return setG(i)
)
print(c)
print(g)
val f = (n: Int32) =>
  var z: AnyVal = mk(n)
  val h = () =>
    z = mk(n + 2)
  h()
  return z
print(f(5))
"#);
    assert_eq!(
        output,
        vec![
            r#"{"line": 1, "file": "f"}"#,
            r#"{"line": 1, "file": "f"}"#,
            r#"{"line": 3, "file": "f"}"#,
            r#"{"line": 99999, "file": "f"}"#,
            r#"{"line": 99999, "file": "f"}"#,
            r#"{"line": 7, "file": "f"}"#,
        ]
    );
}

/// Narrowing an `Ex` to the sub-union `Op` re-projects the node into `Op`'s layout; the `Ex`-typed child slots
/// are projected fresh (+1) and owned by the new node. Checked under the ASan leak detector and by
/// live-allocation count (the count must not grow with the number of narrowings).
#[test]
fn test_recursive_sub_union_narrowing_does_not_leak_children() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, reduce }} from "std/iter"
{SUB_UNION_163_PRELUDE}val opS = (o: Op): Int32 => match o
  is Neg => 1000 + ev(o["x"])
  is Add => 2000 + ev(o["l"])
val route = (e: Ex): Int32 => match e
  is Num => e["v"]
  else => opS(e)
val t: Ex = {{ "k": "add", "l": {{ "k": "num", "v": 3 }}, "r": {{ "k": "neg", "x": {{ "k": "num", "v": 1 }} }} }}
print(range(0, {n}).reduce(0, (acc, i) => acc + route(t)))
"#);
    if let Some(output) = run_asan_case(&prog(3), true, true) {
        assert_eq!(output, vec!["6009"]);
    }
    if let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(60), "sub_union_narrow_a"),
        live_allocs_with_leak_runtime(&prog(120), "sub_union_narrow_b"),
    ) {
        assert_eq!(a, b, "live allocations grow with the number of narrowings ({a} -> {b})");
    }
}

#[test]
fn test_nullable_sumnode_closure_capture_does_not_leak() {
    // #162 review: a captured `S | Null` (a raw nullable `*SumNode`) is retained on capture and must
    // be released by `lin_closure_release` (`CaptureRelease::SumNode`); it fell to `None` and leaked
    // the node on every closure creation.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
val evN = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - evN(e["x"])
  is Add => evN(e["l"]) + evN(e["r"])
  else => 0
val build = (d: Int32): Ex => if d == 0 then { "k": "num", "v": 1 } else { "k": "add", "l": build(d - 1), "r": build(d - 1) }
val pick = (b: Boolean, e: Ex): Ex | Null => if b then e else null
var total = 0
range(0, 6000).for(i =>
  val e = pick(i % 2 == 0, build(8))
  val f = () => evN(e)
  total = total + f()
)
print(total)
"#);
    assert_eq!(output, vec!["768000"]);
}

#[test]
fn test_nullable_sumnode_if_null_merge_does_not_leak() {
    // #162 review: `if c then e else null` into an `S | Null` binding — the null branch counts as
    // owned, so the merge stays registered and the node is released.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
val evN = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - evN(e["x"])
  is Add => evN(e["l"]) + evN(e["r"])
  else => 0
val build = (d: Int32): Ex => if d == 0 then { "k": "num", "v": 1 } else { "k": "add", "l": build(d - 1), "r": build(d - 1) }
var total = 0
range(0, 6000).for(i =>
  val t = build(8)
  val x: Ex | Null = if i % 2 == 0 then t else null
  total = total + evN(x)
)
print(total)
"#);
    assert_eq!(output, vec!["768000"]);
}

#[test]
fn test_nullable_sumnode_into_boxed_union_does_not_leak() {
    // #162 review: an `S | Null` merged into a wider boxed union (`if f then e else "none"`, and the
    // `match` form) is boxed into an independent copy; the merge owns the box and the raw node is
    // released (both used to leak the whole subtree).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { toString } from "std/string"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
val build = (d: Int32): Ex => if d == 0 then { "k": "num", "v": 1 } else { "k": "add", "l": build(d - 1), "r": build(d - 1) }
val pick = (b: Boolean, e: Ex): Ex | Null => if b then e else null
var total = 0
range(0, 6000).for(i =>
  val e = pick(i % 2 == 0, build(5))
  val y = if i % 3 == 0 then e else "none"
  val z = match i % 2
    is 0 => e
    else => "none"
  total = total + (if toString(y) == "none" then 1 else 2) + (if toString(z) == "none" then 1 else 2)
)
print(total)
"#);
    assert_eq!(output, vec!["17000"]);
}

#[test]
fn test_nullable_sumnode_loop_does_not_leak() {
    // PERFORMANCE.md § Nullable sums: every `S | Null` producer / consumer in a loop under a 70 MB cap — projections,
    // boxes and retains must all balance (each iteration materializes a 511-node tree).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { for, range, map } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
val ev = (e: Ex): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
val evN = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - evN(e["x"])
  is Add => evN(e["l"]) + evN(e["r"])
  else => 0
val pick = (b: Boolean, e: Ex): Ex | Null => if b then e else null
val mk = (n: Int32): Ex | Null => match n % 3
  is 0 => null
  is 1 => { "k": "num", "v": n }
  else => { "k": "add", "l": { "k": "num", "v": n }, "r": { "k": "neg", "x": { "k": "num", "v": 1 } } }
val depth = (e: Ex | Null, acc: Int32): Int32 => match e
  is Neg => depth(e["x"], acc + 1)
  is Add => depth(e["l"], acc + 1)
  else => acc
val build = (d: Int32): Ex => if d == 0 then { "k": "num", "v": 1 } else { "k": "add", "l": build(d - 1), "r": build(d - 1) }
val tree = build(8)
var total = 0
var slot: Ex | Null = null
var m: { String: Ex } = {}
range(0, 4000).for(i =>
  val e = mk(i)
  total = total + evN(e) + evN(pick(i % 2 == 0, tree)) + depth(e, 0)
  slot = e
  m["k"] = tree
  total = total + evN(m["k"]) + evN(m["missing"]) + evN(slot)
  val xs: (Ex | Null)[] = [e, null, tree]
  total = total + evN(xs[0]) + length(xs.map(x => evN(x)))
  if e != null then total = total + 1 else total = total - 1
)
print(total)
"#);
    assert_eq!(output, vec!["17538667"]);
}

// Regression: `coerce_if_branch` concrete-concrete arm returned `owned=false` unconditionally,
// so a narrowed-union LocalGet in an `if` branch (emitted Coerce+Retain, owned in the branch
// scope) was never owned in the parent scope — the kept Retain was orphaned, leaking
// +1 per branch-taken iteration. At extreme iteration counts (u32 wrap) this causes a premature
// free → UAF. Fix: return `owned=is_rc_type(result_type)` so RC types register the phi result in
// the enclosing scope, balancing the branch Retain via the normal scope-exit Release.
//
// This test exercises the exact `String | Null` narrowed-LocalGet path that triggered the leak:
// `val current: String | Null = acc[key]` → then-branch reads `current` narrowed to String
// (Coerce+Retain) and uses it as the `if` result. In a hot loop the +1 orphan
// accumulates; output is correct regardless (the leak just inflates the refcount — objects are
// never freed), so this test guards behavioral correctness while the coerce.rs fix guards the
// actual leak. Verified: LIN_VERIFY_RC=strict clean before AND after the fix (the static verifier
// doesn't track Retain-seeded balance, only owning-producer-seeded balance; the leak is a
// runtime-detectable RC inflation, not a static-graph imbalance).
#[test]
fn test_coerce_if_branch_narrowed_union_localget_rc_balanced() {
    let output = run(r#"import { reduce } from "std/iter"
import { range } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"
type Q = { String: String }
// Build a lookup: each key maps to its stringified index, or inherits from an existing entry.
// The reducer's body is an `if` whose then-branch reads `current` (type String | Null, narrowed
// to String) — the exact narrowed-union LocalGet path that leaked an RC reference per iteration.
val build = (n: Int32): Q =>
  val seed: Q = {}
  return range(0, n).reduce(seed, (acc, i) =>
    val key = toString(i)
    val current: String | Null = acc[key]
    val chosen = if current != null then current else key
    acc[key] = chosen
    return acc
  )
val m = build(500)
print(m["0"] ?? "miss")
print(m["499"] ?? "miss")
"#);
    assert_eq!(output, vec!["0", "499"],
        "coerce_if_branch narrowed-union LocalGet: if-result must be correct and RC-balanced");
}

// RC balance variant: confirm the coerce_if_branch fix builds clean under the static RC verifier.
// The narrowed-union LocalGet leak is a runtime RC inflation (not detectable by the static verifier
// which only tracks owning-producer-seeded balance), so this test gates on compilation succeeding
// under LIN_VERIFY_RC=strict rather than on a static balance failure. It exercises an `if` expression
// that returns a narrowed String from a `String | Int32` param on the then-branch and a fresh
// String call result on the else-branch — both paths go through the concrete-concrete arm of
// `coerce_if_branch`. Pre-fix this built cleanly too (the static verifier cannot detect the
// runtime Retain-leak); post-fix it still builds cleanly, confirming the fix emits no spurious
// over-releases that would break compilation.
#[test]
fn test_coerce_if_branch_concrete_str_result_rc_verifier_clean() {
    let source = r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

val extractStr = (v: String | Int32): String =>
  return if v is String then v else toString(0)

var count = 0
range(0, 1000).for(i =>
  val s = extractStr("hello")
  count = count + 1
)
print(count)
"#;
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
    let _ = fs::remove_file(&bin_path);
    assert!(
        compile.status.success(),
        "RC-balance verifier (strict) must accept coerce_if_branch concrete-str result — \
         the fix must not introduce spurious over-releases:\nstderr: {}",
        String::from_utf8_lossy(&compile.stderr),
    );
}

// ---------------------------------------------------------------------------
// CLOS2: heap-accumulator reduce inline path (ReleaseRawIfDistinct RC gate)
// ---------------------------------------------------------------------------

/// Identity reducer: body returns the same accumulator pointer each iteration.
/// `ReleaseRawIfDistinct` must be a no-op (same ptr) — no double-free.
#[test]
fn test_heap_acc_reduce_identity_no_double_free() {
    let output = run(r#"import { print } from "std/io"
import { reduce } from "std/iter"
type Q = { String: Int32 }
val stops: String[] = ["stop1", "stop2", "stop3"]
val result: Q = stops.reduce({}, (queue: Q, stop: String): Q => queue)
if result["stop1"] == null then print("null-ok") else print("unexpected")
"#);
    assert_eq!(output, vec!["null-ok"]);
}

/// Non-identity reducer: body creates a new map each iteration via spread.
/// `ReleaseRawIfDistinct` must release the old map exactly once per iteration — no UAF, no leak.
#[test]
fn test_heap_acc_reduce_nonidentity_spread() {
    let output = run(r#"import { print } from "std/io"
import { reduce } from "std/iter"
type M = { String: Int32 }
val keys = ["alpha", "beta", "gamma"]
val result: M = keys.reduce({}, (acc: M, x: String): M => { ...acc, [x]: 1 })
print("${result["alpha"] ?? -1}")
print("${result["beta"] ?? -1}")
print("${result["gamma"] ?? -1}")
print("${result["missing"] ?? -1}")
"#);
    assert_eq!(output, vec!["1", "1", "1", "-1"]);
}

/// Capturing reducer: closure captures an outer val.
/// Confirms captured slots resolve correctly through the inlined body scope.
#[test]
fn test_heap_acc_reduce_capturing_outer_val() {
    let output = run(r#"import { print } from "std/io"
import { reduce } from "std/iter"
type M = { String: Int32 }
val weight = 5
val keys = ["a", "b", "c"]
val result: M = keys.reduce({}, (acc: M, x: String): M => { ...acc, [x]: weight })
print("${result["a"] ?? -1}")
print("${result["b"] ?? -1}")
print("${result["c"] ?? -1}")
"#);
    assert_eq!(output, vec!["5", "5", "5"]);
}

#[test]
fn test_sumnode_heap_field_materializer_double_free_regression() {
    // Regression: when a SumNode with a String heap field (Kind=KIND_STRING in SumDesc) was
    // materialized via `lin_summat_*` to read a field, the materializer used `lin_tagged_release`
    // after `lin_map_set`, which undid the map's retain on the inner String. The map then released
    // the String (RC→0, freed). The subsequent `lin_sumnode_release` SumDesc walk attempted a
    // second `lin_string_release` → refcount underflow (double free). Fix: use `lin_tagged_free_box`
    // (shell-only) in the materializer for fields where `box_value` doesn't yield a fresh owned
    // value (String/Array/Map fields), so the map and SumDesc each hold one RC reference.
    let out = run(r#"import { print } from "std/io"
type Config = { "host": String, "port": Int32 }
type Success = { "type": "success", "value": Config }
type Failure = { "type": "failure", "error": String }
type LoadResult = Success | Failure
val load = (input: String): LoadResult =>
  return if input == "ok" then
    { "type": "success", "value": { "host": "localhost", "port": 8080 } }
  else
    { "type": "failure", "error": "bad input: ${input}" }
val r1 = load("ok")
val r2 = load("nope")
print(r1["type"])
print(r2["type"])
print(r2["error"])
"#);
    assert_eq!(out, vec!["success", "failure", "bad input: nope"]);
}

/// Conversion-table ownership cross-check (stage 5): a generic `Result<Int32, ?E>` call result bound
/// to a `Result<Int32, String>` slot is re-projected into a fresh `*SumNode` (`ConvKind::SumReproject`
/// is `Fresh`); the bind used not to register it, leaking one node per evaluation.
#[cfg(target_os = "linux")]
#[test]
fn test_sum_reproject_bind_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"

type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }

val ok = <T, E>(v: T): Result<T, E> =>
  return { "type": "success", "value": v }

val once = (i: Int32): Int32 =>
  val r: Result<Int32, String> = ok(i)
  return if r["type"] == "success" then 1 else 0

var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["3000000"]);
}

/// Conversion-table ownership cross-check (stage 5c): an unsealed object bound to a sealed record slot is projected into a fresh struct. The conversion result is a fresh +1 the
/// bind did not register, so every evaluation leaked one allocation; at the 60 MB cap a leak over
/// 3M iterations aborts the program.
#[cfg(target_os = "linux")]
#[test]
fn test_unsealed_object_bound_to_record_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
type Person = { "name": String, "age": Int32 }
val once = (i: Int32): Int32 =>
  val wide = { "name": "Doris", "age": i, "wisdom": true }
  val p: Person = wide
  return p["age"] % 2
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc
  else loop(i + 1, n, acc + once(i))
print(loop(0, 3000000, 0))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["1500000"]);
}

/// Conversion-table ownership cross-check (stage 5c): an `AnyVal` array element bound to a record slot (`val nx: T = arr[j]`) is projected into a fresh struct. The conversion result is a fresh +1 the
/// bind did not register, so every evaluation leaked one allocation.
#[cfg(target_os = "linux")]
#[test]
fn test_anyval_element_bound_to_record_does_not_leak() {
    let prog = |calls: u32| {
        r##"import { print } from "std/io"
import { push } from "std/array"
type T = { "a": Int32, "b": Int32 }
val scan = (arr: AnyVal, j: Int32, n: Int32, cur: T | Null): Int32 =>
  return if j >= n then
    match cur
      is T => cur["a"]
      else => -1
  else
    // ADR-009: an `AnyVal` element is narrowed to the record before it is bound to a `T` slot.
    val e = arr[j]
    match e
      is T =>
        val nx: T = e
        scan(arr, j + 1, n, nx)
      else => -2
val once = (i: Int32): Int32 =>
  var arr: AnyVal = []
  push(arr, { "a": i, "b": 0 })
  return scan(arr, 0, 1, null) % 2
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc
  else loop(i + 1, n, acc + once(i))
print(loop(0, CALLS, 0))
"##
        .replace("CALLS", &calls.to_string())
    };
    assert_eq!(run(&prog(1000)), vec!["500"]);
    assert_no_per_call_leak(prog, "anyval_element_bound_to_record");
}

/// Conversion-table ownership cross-check (stage 5c): a `{v, s} | Null` record bound to a `{s} | Null` slot is re-laid-out into a fresh struct. The conversion result is a fresh +1 the
/// bind did not register, so every evaluation leaked one allocation; at the 60 MB cap a leak over
/// 3M iterations aborts the program.
#[cfg(target_os = "linux")]
#[test]
fn test_nullable_record_reproject_bind_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
type P = { "v": Int32, "s": String }
type Q = { "s": String }
val once = (i: Int32): Int32 =>
  val p: P = { "v": i, "s": "q" }
  val pn: P | Null = p
  val qn: Q | Null = pn
  return if qn == null then 0 else 1
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc
  else loop(i + 1, n, acc + once(i))
print(loop(0, 3000000, 0))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["3000000"]);
}

/// Conversion-table ownership cross-check (stage 5c): an empty object literal bound to a record whose only field is nullable is projected into a fresh struct. The conversion result is a fresh +1 the
/// bind did not register, so every evaluation leaked one allocation; at the 60 MB cap a leak over
/// 3M iterations aborts the program.
#[cfg(target_os = "linux")]
#[test]
fn test_empty_object_bound_to_record_with_nullable_field_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
type MyType = { "level1": { "level2": String } | Null }
val once = (i: Int32): Int32 =>
  val obj2: MyType = { }
  return if obj2["level1"] == null then 1 else 0
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc
  else loop(i + 1, n, acc + once(i))
print(loop(0, 3000000, 0))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["3000000"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_if_merge_of_boxed_generic_results_into_sum_type_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"

type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }

val ok = <T, E>(v: T): Result<T, E> =>
  return { "type": "success", "value": v }

val err = <T, E>(e: E): Result<T, E> =>
  return { "type": "failure", "error": e }

val once = (i: Int32): Int32 =>
  val r: Result<Int32, String> = if i % 2 == 0 then ok(i) else err("bad")
  return if r["type"] == "success" then 1 else 0

var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["1500000"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_flat_nullable_no_leak_arg() {
    // A flat nullable call result passed as an argument in a loop must not allocate per call.
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val show = (v: Int32 | Null): Int32 => if v is Null then 0 else 1
val f = (n: Int32): Int32 =>
  var t = 0
  range(0, n).for(i =>
    t = t + show(pick(i)))
  return t
print(toString(f(20000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["13333333"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_flat_nullable_no_leak_cmp() {
    // A flat nullable call result compared with `==` in a loop must not allocate per call.
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val f = (n: Int32): Int32 =>
  var t = 0
  range(0, n).for(i =>
    t = t + (if pick(i) == 400000 then 1 else 0))
  return t
print(toString(f(20000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["1"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_flat_nullable_no_leak_interp() {
    // A flat nullable call result passed to toString in a loop must not allocate per call.
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val f = (n: Int32): Int32 =>
  var t = 0
  range(0, n).for(i =>
    val s = toString(pick(i))
    t = t + length([s]))
  return t
print(toString(f(5000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["5000000"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_flat_nullable_no_leak_null_test() {
    // A flat nullable call result tested with `!= null` and `??` in a loop must not allocate per call.
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for, find } from "std/iter"
import { at, push } from "std/array"
import { toString } from "std/string"

val pick = (xs: Int32[], i: Int32): Int32 | Null =>
  val v = xs[i & 1023]
  return if v % 3 == 0 then null else v

val run = (xs: Int32[], n: Int32): Int32 =>
  var total = 0
  range(0, n).for(i =>
    val r = pick(xs, i)
    if r != null then total = total + r % 5
    total = total + (pick(xs, i + 7) ?? 2)
  )
  return total

var xs: Int32[] = []
range(0, 1024).for(i => xs.push((i * 7919 + 13) % 100003))
print(toString(run(xs, 20000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["637472399"]);
}

// -----------------------------------------------------------------------------
// Issue #53: union/AnyVal-key indexing (owned/borrowed mismatch leak, union with an array arm),
// and concrete-key index dispatch.
// -----------------------------------------------------------------------------

#[test]
fn test_anyval_key_index_both_arms_owned_in_loop() {
    // `j[k]` with `j`, `k` both `AnyVal`: the int arm returns an owned box, the string arm used to
    // return a borrowed slot (and the convention said Borrow), leaking the int arm's box per call.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { range, for } from "std/iter"
val get = (j: AnyVal, k: AnyVal): AnyVal => j[k]
val arr: AnyVal = ["abcdefgh", "ijklmnop"]
val obj: AnyVal = { "a": "xyz" }
var n = 0
range(0, 200000).for(i =>
  val v = get(arr, 1)
  val w = get(obj, "a")
  n = n + 1
)
print("${n}")
print("${ get(arr, 1) } ${ get(obj, "a") } ${ get(obj, "zz") } ${ get(null, "a") }")
"#);
    assert_eq!(output, vec!["200000", "ijklmnop xyz null null"]);
}

#[test]
fn test_anyval_key_string_index_concrete_result_and_record_no_leak() {
    // Concrete (non-union) results from the owned-box dispatch must release the box; a sealed record
    // boxed in an AnyVal is readable by string key.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { range, for } from "std/iter"
val gs = (j: AnyVal, k: AnyVal): String | Null => j[k]
val obj: AnyVal = { "a": "xyz" }
var n = 0
range(0, 200000).for(i =>
  val w = gs(obj, "a")
  n = n + 1
)
print("${n}")
type R = { "a": String, "b": Int32 }
val r: R = { "a": "q", "b": 2 }
val ra: AnyVal = r
val get = (j: AnyVal, k: AnyVal): AnyVal => j[k]
print("${ get(ra, "b") } ${ get(ra, "zz") }")
"#);
    assert_eq!(output, vec!["200000", "2 null"]);
}

#[test]
fn test_string_map_match_arm_sealed_record_owned() {
    // PR #93 review: a match-arm binding over `{ String: Rec }` owns its reference, so returning it
    // or storing it in an array outlives the (temporary) scrutinee. Exercised under strict RC.
    let out = run_rc_strict(r#"import { print } from "std/io"
type Rec = { "name": String, "n": Int32 }
val ret = (s: { String: Rec }): Rec | Null => match s
  is { "k": a } => a
  else => null
val st = (s: { String: Rec }): Rec[] => match s
  is { "k": a } => [a, a]
  else => []
print(ret({ "k": { "name": "bob", "n": 3 } }))
print(st({ "k": { "name": "al", "n": 4 } }))
"#);
    assert_eq!(
        out,
        vec![
            r#"{"name": "bob", "n": 3}"#,
            r#"[{"name": "al", "n": 4}, {"name": "al", "n": 4}]"#
        ]
    );
}

#[test]
fn test_match_is_error_on_closure_call_does_not_leak() {
    // Issue #232: `match f() is Error` on the result of a closure call leaked the 16-byte result box
    // (an indirect call's union result was not registered as owned).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
val mk = (n: Int32) => (): String | Error => if n < 0 then { "type": "error", "message": "x" } else "s"
var total = 0
range(0, 4000000).for(i =>
  val g = mk(i)
  total = total + (match g()
    is Error => 1
    else => 2)
)
print(total)
"#);
    assert_eq!(output, vec!["8000000"]);
}

#[test]
fn test_nullable_record_push_does_not_leak() {
    // Issue #103 review: pushing a `T | Null` record must be a consuming insert (no surplus ref).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { push } from "std/array"
import { for, range } from "std/iter"
type T = { "v": Int32, "w": Int32, "s": String }
var n = 0
range(0, 3000000).for(i =>
  var out: (T | Null)[] = []
  val r: T | Null = { "v": i, "w": 2, "s": "hello world this is a long string payload" }
  out.push(r)
  out.push(null)
  n = n + 1
)
print(n)
"#);
    assert_eq!(output, vec!["3000000"]);
}

#[test]
fn test_nullable_record_map_read_does_not_leak() {
    // Issue #103 review: `m[k]` reads of `T | Null` (string key, int key, nested/union receiver)
    // yield a fresh +1 struct that must be registered owned.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { values } from "std/object"
import { length } from "std/array"
import { for, range } from "std/iter"
type T = { "v": Int32, "w": Int32, "s": String }
val m: { String: T | Null } = { "a": { "v": 1, "w": 2, "s": "hello world this is a long string payload" } }
val im: { Int32: T | Null } = { 1: { "v": 1, "w": 2, "s": "hello world this is a long string payload" } }
val o: { String: { Int32: T | Null } } = { "m": { 2: { "v": 7, "w": 8, "s": "hello world this is a long string payload" } } }
var n = 0
range(0, 2000000).for(i =>
  val a = m["a"]
  val b = im[1]
  val c = o["m"][2]
  if a != null then n = n + 1
  if b != null then n = n + 1
  if c != null then n = n + 1
  n = n + im.values().length()
)
print(n)
"#);
    assert_eq!(output, vec!["8000000"]);
}

#[test]
fn test_nested_literal_in_recursive_record_array_field_depth3_no_double_free() {
    // #165: an array literal of `N` records (N recursive through `kids: N[]`) keeps a `Named`
    // element slot, so the container-insert rule must still give the array its own reference to each
    // pushed record. Skipping it let the scope-exit release free the element while the array still
    // held it, so dropping the array released it a second time (ASan: heap-use-after-free).
    let output = run_rc_strict(r#"import { print } from "std/io"
type N = { "v": String, "kids": N[] }
val t: N = { "v": "a", "kids": [{ "v": "b", "kids": [{ "v": "c", "kids": [] }] }] }
print(t)
val u: N = { "v": "x", "kids": [{ "v": "y", "kids": [] }, { "v": "z", "kids": [] }] }
print(u)
"#);
    assert_eq!(
        output,
        vec![
            r#"{"v": "a", "kids": [{"v": "b", "kids": [{"v": "c", "kids": []}]}]}"#,
            r#"{"v": "x", "kids": [{"v": "y", "kids": []}, {"v": "z", "kids": []}]}"#,
        ]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn test_nullable_record_if_else_no_leak() {
    // #123: `val r: T | Null = if c then { .. } else null` projected the boxed branch union into
    // a fresh sealed struct that was never released (~56 B per record).
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type P = { "x": Int32, "y": Int32 }

val f = (n: Int32): Int32 =>
  var t = 0
  range(0, n).for(i =>
    val r: P | Null = if i % 2 == 0 then { "x": i, "y": i } else null
    t = t + (if r == null then 0 else 1))
  return t
print(toString(f(20000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["10000000"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_array_pattern_match_no_leak() {
    // #126: `match a is [x, y]` boxed the scrutinee into a transient 16-byte box that was never
    // reclaimed, leaking per match.
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

val a: Int32[] = [1, 2]
val f = (n: Int32): Int32 =>
  var t = 0
  range(0, n).for(i =>
    val r = match a
      is [x, y] => x + y
      else => 0
    t = t + r)
  return t
print(toString(f(20000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["60000000"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_nullable_record_match_no_leak() {
    // `match r is P` over a `P | Null` scrutinee boxes it with `lin_box_record` (retains); the box
    // must be fully released, not just its shell.
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type P = { "x": Int32, "y": Int32 }

val f = (n: Int32): Int32 =>
  var t = 0
  range(0, n).for(i =>
    val r: P | Null = if i % 2 == 0 then { "x": i, "y": i } else null
    val k = match r
      is P => 1
      else => 0
    t = t + k)
  return t
print(toString(f(20000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["10000000"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_nullable_record_captured_var_assign_no_leak() {
    // A `T | Null` var captured by a closure, reassigned from an if/else record-or-null.
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type P = { "x": Int32, "y": Int32 }

val f = (n: Int32): Int32 =>
  var r: P | Null = null
  var t = 0
  range(0, n).for(i =>
    r = if i % 2 == 0 then { "x": i, "y": i } else null
    t = t + (if r == null then 0 else 1))
  return t
print(toString(f(20000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["10000000"]);
}

#[test]
fn test_named_nullable_union_val_bind_no_double_release() {
    // `val nx: Node | Null = n["next"]` (Named|Null source: codegen forwards the raw pointer) must
    // not be registered for release a second time; `n` stays in use afterwards.
    let out = run(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type Node = { "v": Int32, "next": Node | Null }

val f = (n: Int32): Int32 =>
  var s = 0
  range(0, n).for(i =>
    val node: Node = { "v": i, "next": { "v": i + 1, "next": null } }
    val nx: Node | Null = node["next"]
    s = s + (if nx == null then 0 else 1) + node["v"] % 3)
  return s
print(toString(f(100000)))
"##);
    assert_eq!(out, vec!["199999"]);
}

#[test]
fn test_named_narrowed_rebind_to_nullable_no_double_release() {
    // `is m` over a `Node | Null` narrows `m` to `Named("Node")`; rebinding it to a
    // `Node | Null` slot forwards the raw pointer (no projection), so it must not be registered
    // for release again while the parent still owns the node.
    let out = run(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type Node = { "v": Int32, "next": Node | Null }

val f = (n: Int32): Int32 =>
  var s = 0
  range(0, n).for(i =>
    val p: Node | Null = { "v": i, "next": { "v": i + 1, "next": null } }
    val k = match p
      is m =>
        val c: Node | Null = m
        if c == null then 0 else 1
      else => 0
    s = s + k + (if p == null then 0 else 1))
  return s
print(toString(f(50000)))
"##);
    assert_eq!(out, vec!["100000"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_nullable_record_var_reassign_tail_recursive_no_leak() {
    // Reassigning a `var r: P | Null` from a record-or-null before a self tail call: the
    // projected struct must be released on every tail-call back-edge.
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { toString } from "std/string"

type P = { "x": Int32, "y": Int32 }

val go = (i: Int32, n: Int32, acc: Int32): Int32 =>
  var r: P | Null = null
  r = if i % 2 == 0 then { "x": i, "y": i } else null
  val a = acc + (if r == null then 0 else 1)
  return if i >= n then a else go(i + 1, n, a)
print(toString(go(0, 20000000, 0)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["10000001"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_object_pattern_match_no_leak() {
    // #132: field-value object patterns fetched the field (+1 box) and boxed the literal without
    // reclaiming either, leaking per match.
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type S = { "k": String, "n": Int32 }

val a: S = { "k": "ab", "n": 70000 }
val f = (n: Int32): Int32 =>
  var t = 0
  range(0, n).for(i =>
    val r = match a
      is { "k": "ab", "n": 70000 } => 1
      else => 0
    t = t + r)
  return t
print(toString(f(20000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["20000000"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_nullable_record_call_arg_no_leak() {
    // A boxed record-or-null value passed to a `T | Null` param is projected into a fresh struct
    // that the call's arg scope must release.
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type P = { "x": Int32, "y": Int32 }

val inc = (r: P | Null): Int32 => if r == null then 0 else 1
val f = (n: Int32): Int32 =>
  var t = 0
  range(0, n).for(i =>
    t = t + inc(if i % 2 == 0 then { "x": i, "y": i } else null))
  return t
print(toString(f(20000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["10000000"]);
}

#[test]
fn test_nullable_record_identity_call_returns_owned() {
    // #136: returning a `T | Null` sealed-record param was an unretained borrowed pointer, so the
    // caller's release of the result freed the producer's record (segfault).
    let out = run(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type P = { "x": Int32, "y": Int32 }

val mk = (i: Int32): P | Null => if i % 2 == 0 then { "x": i, "y": i } else null
val id = (r: P | Null): P | Null => r
val f = (n: Int32): Int32 =>
  var s = 0
  range(0, n).for(i =>
    val q: P | Null = id(mk(i))
    s = s + (if q == null then 0 else 1))
  return s
print(toString(f(1000)))
"##);
    assert_eq!(out, vec!["500"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_nullable_record_match_binding_no_leak() {
    // #137: `match p is m` over a self-recursive `Node | Null` projected a fresh struct for `m`
    // and then retained it again, leaking one record per match.
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type Node = { "v": Int32, "next": Node | Null }

val f = (n: Int32): Int32 =>
  var s = 0
  range(0, n).for(i =>
    val p: Node | Null = { "v": i, "next": null }
    val k = match p
      is m => if m == null then 0 else 1
      else => 0
    s = s + k)
  return s
print(toString(f(20000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["20000000"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_nullable_record_inline_for_elem_binding_no_leak() {
    // A tagged-array element bound to a `T | Null` sealed-record callback param is a fresh
    // projection; the inline body scope must release it (leaked one record per element).
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { length } from "std/array"
import { toString } from "std/string"

type P = { "x": Int32, "y": Int32 }

val show = (r: P | Null): Null => null
val mkOpt = (i: Int32): P | Null => if i % 2 == 0 then { "x": i, "y": i } else null
val xs: (P | Null)[] = range(0, 1000).map(mkOpt)
range(0, 60000).for(k => xs.for(show))
print(toString(xs.length()))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["1000"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_nullable_record_boxed_return_no_leak() {
    // `(r: P | Null): AnyVal => r` boxes with `lin_box_record` (retains); the owned read of the
    // param must be released, not kept (leaked one reference per call).
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type P = { "x": Int32, "y": Int32 }

val g = (r: P | Null): AnyVal => r
val f = (n: Int32): Int32 =>
  var s = 0
  range(0, n).for(i =>
    val r: P | Null = if i % 2 == 0 then { "x": i, "y": i } else null
    val j = g(r)
    s = s + (if j == null then 0 else 1))
  return s
print(toString(f(20000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["10000000"]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_nullable_record_match_arm_yields_scrutinee_no_leak() {
    // `else => r` over a `T | Null` scrutinee: the arm re-reads the scrutinee slot; transferring
    // (unregistering) its registrations leaked a reference per match.
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type P = { "x": Int32, "y": Int32 }

val f = (n: Int32): Int32 =>
  var s = 0
  range(0, n).for(i =>
    val r: P | Null = if i % 2 == 0 then { "x": i, "y": i } else null
    val y = match r
      is P => 1
      else => r
    s = s + (if y == null then 0 else 1))
  return s
print(toString(f(20000000)))
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["10000000"]);
}

#[test]
fn test_nullable_record_array_set_overwrite_and_sort_no_uaf() {
    // Review of #140: overwriting a record element, and `sort` over a `(T | Null)[]` (the
    // combinator's own copy-in/merge IndexSets must NOT get the dynamic-slot boxing).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { sort } from "std/array"
type Z = { "z": Int32 }
val mk = (b: Boolean): Z | Null => if b then { "z": 5 } else null
val s = [mk(true), mk(false)].sort((a, b) => 0)
print(s)
val ha: AnyVal[] = [1, 2]
ha[0] = mk(true)
ha[0] = mk(true)
ha[0] = mk(false)
ha[1] = mk(true)
print(ha)
"#);
    assert_eq!(output, vec![r#"[{"z": 5}, null]"#, r#"[null, {"z": 5}]"#]);
}

#[test]
fn test_nullable_record_set_into_anyval_array_loop_no_leak() {
    // Review of #140: `ha[0] = o["i"]` in a hot loop must not leak a shell/struct per store.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type O = { "i": { "z": Int32, "s": String } | Null }
val o: O = { "i": { "z": 1, "s": "a fairly long payload string for the record" } }
val ha: AnyVal[] = [1, 2]
var n = 0
range(0, 3000000).for(i =>
  ha[0] = o["i"]
  ha[1] = null
  n = n + 1
)
print(n)
print(ha)
"#);
    assert_eq!(output, vec!["3000000".to_string(), r#"[{"z": 1, "s": "a fairly long payload string for the record"}, null]"#.to_string()]);
}

#[test]
fn test_nullable_record_set_into_flat_and_sealed_no_leak() {
    // Re-review of #140: `lin_array_set` only MOVES a box into a tagged (0xFF) in-range slot. A flat
    // scalar buffer and a sealed record array must not leak the box's struct
    // reference (the runtime-decided `lin_array_set_owned`).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Z = { "z": Int32, "s": String }
val mk = (b: Boolean): Z | Null => if b then { "z": 5, "s": "a fairly long payload string for the record" } else null
val zs: Z[] = [{ "z": 1, "s": "a" }, { "z": 2, "s": "b" }]
var sealed: AnyVal = zs
var n = 0
range(0, 1000000).for(i =>
  sealed[0] = mk(true)
  sealed[1] = mk(true)
  n = n + 1
)
print(n)
"#);
    assert_eq!(output, vec!["1000000"]);
}

// ── #149: nested index writes through a map read write through to the stored container ──

#[test]
fn test_nested_array_write_through_map_read_exact() {
    // `m[k][i] = v` over `{ K: T[] }` wrote into the boxed clone the map read produced, so the stored
    // array never changed (and a flat `Int32[]` crashed). It must update the stored array; an absent
    // key stays a silent no-op (arrays are not vivified, spec §7.1).
    let output = run_rc_strict(r#"import { print } from "std/io"
type R = { "a": Int32, "s": String }
val m: { String: Int32[] } = { "k": [1, 2] }
m["k"][0] = 9
m["missing"][0] = 5
print(m)
val ms: { String: String[] } = { "k": ["a", "b"] }
ms["k"][1] = "z"
ms["nope"][1] = "z"
print(ms)
val mi: { Int32: String[] } = { 1: ["x", "y"] }
mi[1][1] = "q"
mi[2][0] = "q"
print(mi)
val mn: { String: Int32[][] } = { "k": [[1, 2], [3]] }
mn["k"][0][1] = 8
print(mn)
val mr: { String: R[] } = { "k": [{ "a": 1, "s": "x" }, { "a": 2, "s": "y" }] }
mr["k"][1] = { "a": 7, "s": "zz" }
mr["k"][0] = { "a": 5, "s": "q" }
print(mr)
"#);
    assert_eq!(output, vec![
        r#"{"k": [9, 2]}"#,
        r#"{"k": ["a", "z"]}"#,
        r#"{"1": ["x", "q"]}"#,
        r#"{"k": [[1, 8], [3]]}"#,
        r#"{"k": [{"a": 5, "s": "q"}, {"a": 7, "s": "zz"}]}"#,
    ]);
}

#[test]
fn test_nested_write_maps_arrays_of_maps_exact() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { push } from "std/array"
val nn: { String: { String: Int32 } } = { "k": { "a": 1 } }
nn["k"]["a"] = 5
nn["k"]["b"] = 6
print(nn)
val am: { String: Int32 }[] = [{ "a": 1 }]
am[0]["a"] = 8
am[0]["c"] = 3
print(am)
val mm: { String: { String: Int32 }[] } = { "k": [{ "a": 1 }] }
mm["k"][0]["a"] = 4
mm["k"][0]["b"] = 5
print(mm)
val ma: { String: Int32[] }[] = [{ "k": [1, 2] }]
ma[0]["k"][1] = 6
print(ma)
val deep: { String: { String: String[] } } = { "o": { "i": ["p"] } }
deep["o"]["i"][0] = "w"
print(deep)
val mp: { String: Int32[] } = { "k": [1] }
mp["k"] = mp["k"] ?? []
mp["k"].push(5)
print(mp)
"#);
    assert_eq!(output, vec![
        r#"{"k": {"a": 5, "b": 6}}"#,
        r#"[{"a": 8, "c": 3}]"#,
        r#"{"k": [{"a": 4, "b": 5}]}"#,
        r#"[{"k": [1, 6]}]"#,
        r#"{"o": {"i": ["w"]}}"#,
        r#"{"k": [1, 5]}"#,
    ]);
}

#[test]
fn test_nested_array_write_through_map_read_no_leak() {
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
var n = 0
val big: { String: String[] } = { "k": ["a", "b"] }
range(0, 1000000).for(i =>
  big["k"][0] = "a fairly long payload string for the record"
  big["nope"][0] = "x"
  n = n + 1
)
print(n)
print(big)
"#);
    assert_eq!(output, vec![
        "1000000".to_string(),
        r#"{"k": ["a fairly long payload string for the record", "b"]}"#.to_string(),
    ]);
}

#[test]
fn test_anyval_int_key_union_value_set_balanced_no_leak() {
    // A concrete or runtime-typed int key with a UNION value on an AnyVal container: the runtime
    // decides move vs copy+release (`lin_array_set_owned`), so the IR's retain stays balanced for
    // tagged and flat destinations.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
val un: Int32 | String = "u"
var j5: AnyVal = [1, "x"]
j5[0] = un
j5[1] = un
print(j5)
val k: AnyVal = 1
var j6: AnyVal = ["a", "b"]
j6[k] = un
print(j6)
val mk = (b: Boolean): String | Int32 => if b then "a fairly long payload string for the record" else 5
var n = 0
var j7: AnyVal = [1, "x"]
var j8: AnyVal = ["x", "y"]
range(0, 1000000).for(i =>
  j7[0] = mk(true)
  j7[1] = mk(false)
  j8[0] = mk(true)
  j8[k] = mk(true)
  n = n + 1
)
print(n)
print(j7)
print(j8)
"#);
    assert_eq!(output, vec![
        r#"["u", "u"]"#.to_string(),
        r#"["a", "u"]"#.to_string(),
        "1000000".to_string(),
        r#"["a fairly long payload string for the record", 5]"#.to_string(),
        r#"["a fairly long payload string for the record", "a fairly long payload string for the record"]"#.to_string(),
    ]);
}

#[test]
fn test_nested_write_through_map_filled_from_json_no_leak() {
    // #149 review: `{ String: R[] }` produced by `fromJson` (stored layout may differ from a literal's)
    // must still be written through, and the retain taken for the write must be balanced.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { fromJson } from "std/json"
import { for, range } from "std/iter"
type R = { "a": Int32, "s": String }
type M = { String: R[] }
type N = { String: Int32[] }
val j: AnyVal = { "k": [{ "a": 1, "s": "x" }, { "a": 2, "s": "y" }] }
val m = fromJson(M, j)
val r: R = { "a": 9, "s": "a fairly long payload string for the record" }
m["k"][0] = r
print(m)
val jn: AnyVal = { "k": [1, 2, 3] }
val n = fromJson(N, jn)
n["k"][1] = 7
print(n)
var c = 0
range(0, 1000000).for(i =>
  m["k"][0] = r
  n["k"][2] = i
  c = c + 1
)
print(c)
print(n)
"#);
    assert_eq!(output, vec![
        r#"{"k": [{"a": 9, "s": "a fairly long payload string for the record"}, {"a": 2, "s": "y"}]}"#.to_string(),
        r#"{"k": [1, 7, 3]}"#.to_string(),
        "1000000".to_string(),
        r#"{"k": [1, 7, 999999]}"#.to_string(),
    ]);
}

#[test]
fn test_nullable_sum_param_does_not_leak() {
    // Issue #159: reading a child off a boxed sum arm and passing it to an `S | Null` param leaked a
    // whole subtree per call (the projected SumNode children and the materialized box were never
    // released). Under the 70 MB cap the leak aborts the run.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Num = { "k": "num", "v": Int64 }
type Add = { "k": "add", "l": Expr, "r": Expr }
type Expr = Num | Add
val build = (d: Int32): Expr =>
  return if d == 0 then { "k": "num", "v": 1 } else { "k": "add", "l": build(d - 1), "r": build(d - 1) }
val sumOpt = (e: Expr | Null): Int64 => match e
  is Num => e["v"]
  is Add => sumOpt(e["l"]) + sumOpt(e["r"])
  else => 0
val t = build(8)
var total: Int64 = 0
range(0, 3000).for(i =>
  total = total + sumOpt(t)
)
print(total)
"#);
    assert_eq!(output, vec!["768000"]);
}

/// #158: a transferred tail-call arg that equals the param slot's old value (`f(o["i"], o, n - 1)`
/// re-reading the same child), and a loop-owned param returned at loop exit (`acc` returned after
/// being replaced by a projected sum / fresh sealed record), each leaked one 40-byte node per
/// call. The static strict verifier cannot see it, so run a loop of calls under the memory cap
/// (3M leaked 40-byte nodes would be ~120 MB).
#[test]
fn test_tail_call_arg_leak_158_sealed_and_projected() {
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type I = { "x": Int32, "s": String }
type O = { "i": I, "n": Int32 }
val f = (i: I, o: O, n: Int32): Int32 => if n == 0 then i["x"] else f(o["i"], o, n - 1)
val mkO = (k: Int32): O => { "i": { "x": k, "s": "hello world string" }, "n": k }
val g = (n: Int32, acc: I): I => if n == 0 then acc else g(n - 1, { "x": n, "s": "hello world string" })
type Num = { "k": "num", "v": Int32 }
type Two = { "k": "two", "l": Ex, "r": Ex }
type Ex = Num | Two
val walk = (e: Ex, left: Boolean, acc: Int32): Int32 => match e
  is Two => walk(if left then e["l"] else e["r"], !left, acc + 1)
  is Num => acc + e["v"]
val mk = (n: Int32, acc: Ex): Ex => if n == 0 then acc else mk(n - 1, { "k": "two", "l": acc, "r": { "k": "num", "v": n } })
var total = 0
range(0, 3000000).for(i =>
  total = total + f({ "x": 0, "s": "a" }, mkO(7), 2)
  total = total + g(2, { "x": 1, "s": "a" })["x"]
  total = total + walk(mk(1, { "k": "num", "v": 1 }), true, 0)
)
print(total)
"#);
    assert_eq!(output, vec!["30000000"]);
}

#[test]
fn test_reduce_heap_seed_does_not_leak() {
    // Issue #189: `reduce` with a heap seed (`{}` / `[]` / record) leaked the whole accumulator on
    // every call. Mutating-and-returning-acc, spread-rebuild and array/record accumulators all run
    // under the 70 MB cap; results must stay correct and owned.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { reduce, for, range } from "std/iter"
import { keys } from "std/object"
import { length, push } from "std/array"

val emptyI = (): Int32[] => []
val freq = (nums: Int32[]) =>
  return nums.reduce({}, (acc: { Int32: UInt8 }, id) => { ...acc, [id]: if acc[id] != null then acc[id] + 1 else 1 })

var sink = 0
range(0, 400000).for(i =>
  val m = [1, 2, 3].reduce({}, (acc: { String: Int32 }, k) =>
    acc["k${k}"] = k
    return acc
  )
  sink = sink + keys(m).length()
  val f = freq([1, 2, 2, 3, 3, 3])
  sink = sink + keys(f).length()
  val arr = [1, 2, 3].reduce(emptyI(), (acc: Int32[], k) =>
    acc.push(k)
    return acc
  )
  sink = sink + arr.length()
  val r = [1, 2, 3].reduce({ "x": 0, "s": "" }, (acc, k) => { "x": acc["x"] + k, "s": "${acc["s"]}${k}" })
  sink = sink + r["x"] + r["s"].length()
)
print(sink)
val f = freq([5, 5, 7, 5])
print(f)
print([1, 2, 3].reduce({}, (acc: { String: Int32 }, k) =>
  acc["k${k}"] = k * 2
  return acc
))
"#);
    assert_eq!(output, vec!["7200000", "{\"5\": 3, \"7\": 1}", "{\"k1\": 2, \"k2\": 4, \"k3\": 6}"]);
}

#[test]
fn test_recursive_record_array_field_index_does_not_leak() {
    // Issue #173: indexing an array field of a recursive record (`t["kids"][0]["v"]`, `val ks = ...`,
    // and a recursive tree walk over `t["kids"]`) leaked the whole tree on each use.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range, map, reduce } from "std/iter"
import { length } from "std/array"

type Tree = { "v": Int32, "kids": Tree[] }

val mkTree = (d: Int32): Tree =>
  return if d == 0 then { "v": 1, "kids": [] } else { "v": d, "kids": [mkTree(d - 1), mkTree(d - 1)] }

val two = (t: Tree): Int32 => t["kids"][0]["v"]
val total = (t: Tree): Int32 =>
  return t["v"] + t["kids"].map(k => total(k)).reduce(0, (a, b) => a + b)
val walk = (t: Tree): Int32 =>
  var n = 1
  t["kids"].for(k => n = n + walk(k))
  return n

var s = 0
range(0, 60000).for(i =>
  val t = mkTree(4)
  s = s + t["kids"][0]["v"]
  s = s + two(t)
  val ks = t["kids"]
  s = s + ks[1]["kids"][0]["v"]
  s = s + total(t) + walk(t)
  val k0 = t["kids"][0]
  s = s + k0["v"] + k0["kids"].length()
)
print(s)
"#);
    assert_eq!(output, vec!["5160000"]);
}

#[test]
fn test_local_closure_capturing_loop_var_does_not_leak() {
    // Issue #179: a local closure capturing a loop variable leaked a 16-byte boxed return / arg
    // shell per call (once the value exceeded the small-int box cache).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { toInt32 } from "std/number"

var big = 0
range(0, 7000000).for(i =>
  val f = (x: Int32) => x + i
  big = big + f(1) % 7
  val d = (x: Float64) => x * 2.5 + i
  big = big + d(1.5).toInt32() % 7
)
print(big)
"#);
    assert_eq!(output.len(), 1);
}

/// PR #203 review: heap `var`s reassigned in match arms / if branches (cell-backed) must neither
/// leak the superseded value nor double-own the join result.
#[test]
fn test_match_arm_heap_var_reassign_no_double_own_no_leak() {
    let output = run_rc_strict(r#"import { print } from "std/io"
val b0 = 7
val f1 = (x: Int32 | Null): String =>
  var s = "init"
  match x
    is Null => s = "n${x}"
    is Int32 => s = "v${x}"
  return s
print(f1(null))
print(f1(4))
val f2 = (x: Int32 | Null): String =>
  var s = "a${b0}b"
  match x
    is Null => s = "z${x}"
    else => print("k")
  return s
print(f2(null))
print(f2(3))
val f3 = (b: Boolean): String =>
  var s = "a${b0}b"
  if b then s = "q${b0}r" else print("e")
  return s
print(f3(true))
print(f3(false))
"#);
    assert_eq!(output, vec!["nnull", "v4", "znull", "k", "a7b", "q7r", "e", "a7b"]);
}

// #207: `is <Record>` converts nothing, so a Float64 field requires a float-tagged value
// (consistent with string-keyed maps, #148).
#[test]
fn test_is_record_requires_exact_float_tag_issue_207() {
    let out = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
type Item = { "name": String, "price": Float64 }
val check = (x: AnyVal): String =>
  return match x
    is Item => "item ${toString(x["price"])}"
    else => "other"
val a: AnyVal = { "name": "a", "price": 3 }
val b: AnyVal = { "name": "b", "price": 2.5 }
print(check(a))
print(check(b))
"#);
    assert_eq!(out, vec!["other", "item 2.5"]);
}

#[test]
fn test_nullable_record_boundaries_do_not_leak() {
    // Per-iteration leak guard (70 MB cap) over the boundaries above: array element -> param,
    // closure-ABI params (inline lambda + bare fn), map store / literal, interpolation, async result.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { length } from "std/array"
import { async, await } from "std/async"
import { map, for, range } from "std/iter"
type T = { "v": Int32, "s": String }
val mk = (i: Int32): T | Null => if i % 3 == 0 then null else { "v": i, "s": "hello world this is a long string payload" }
val isT = (p: T | Null): Boolean => p != null
val score = (p: T | Null): Int32 =>
  return match p
    is T => p["v"]
    else => 1
var total = 0
var chars = 0
range(0, 1000000).for(i =>
  val arr: (T | Null)[] = [mk(i), null, mk(i + 1)]
  total = total + arr.map(p => p != null).length() + arr.map(isT).length() + score(arr[0]) % 2 + score(arr[1])
  var m: { String: T | Null } = {}
  m["a"] = mk(i)
  val m2: { String: T | Null } = { "a": mk(i), "b": null }
  chars = chars + "${m["a"]}".length() % 2 + "${m2}".length() % 2 + "${arr}".length() % 2 + "${mk(i)}".length() % 2
)
var got = 0
range(0, 20000).for(i =>
  val r = await(async(() => mk(i)))
  match r
    is T => got = got + 1
    else => got = got
)
print(total > 0)
print(chars > 0)
print(got)
"#);
    assert_eq!(output, vec!["true", "true", "13333"]);
}

#[test]
fn test_recursive_nullable_record_container_stores_do_not_leak() {
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Node = { "v": Int64, "s": String, "next": Node | Null }
var total = 0
range(0, 1000000).for(i =>
  val n: Node | Null = { "v": i, "s": "hello world this is a long string payload", "next": { "v": 1, "s": "x", "next": null } }
  var l: (Node | Null)[] = [null, null]
  l[0] = n
  l[1] = n["next"]
  var m: { String: Node | Null } = {}
  m["a"] = n
  val lit: { String: Node | Null } = { "x": n, "y": null }
  total = total + 1
)
print(total)
"#);
    assert_eq!(output, vec!["1000000"]);
}

#[test]
fn test_indirect_int64_closure_call_does_not_leak() {
    // Issue #185 (already fixed on master by #199's indirect-call arg/result shell reclaim; this
    // pins it): 3M indirect `(Int64) => Int64` calls with values outside the small-int cache used
    // to leak ~32 B per call (~98 MB), tripping the 70 MB cap.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
val g = (x: Int64): Int64 => x + 1
val h = (f: (Int64) => Int64, x: Int64): Int64 => f(x)
var total: Int64 = 0
range(0, 3000000).for(i =>
  total = total + h(g, i + 100000)
)
print(toString(total))
"#);
    assert_eq!(output, vec!["4800001500000"]);
}

#[test]
fn test_reduce_named_record_accumulator_typed_lambda_does_not_leak() {
    // Issue #201: `reduce` with a named sealed-record accumulator through a typed lambda param
    // leaked ~4 allocations per reducer call (the closure wrapper's projected arg struct was never
    // released, and the callee's boxed return left its retained struct behind). Even an identity
    // reducer leaked.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { toString } from "std/string"
import { reduce, for, range } from "std/iter"
import { length } from "std/array"
type Rec = { "x": Int64, "s": String }
val step = (acc: Rec, k: Int32): Rec => { "x": acc["x"] + k, "s": "${acc["s"]}${k}" }
val seed: Rec = { "x": 0, "s": "" }
val fold = (f: (Rec, Int32) => Rec, xs: Int32[]): Rec => xs.reduce(seed, f)
var sink: Int64 = 0
range(0, 600000).for(i =>
  val r = [1, 2, 3].reduce({ "x": 0, "s": "" }, (acc: Rec, k) => acc)
  val q = [1, 2, 3].reduce({ "x": 0, "s": "" }, (acc: Rec, k) => { "x": acc["x"] + k, "s": "${acc["s"]}${k}" })
  val w = fold(step, [1, 2, 3])
  sink = sink + r["x"] + q["x"] + q["s"].length() + w["x"] + w["s"].length()
)
print(toString(sink))
"#);
    assert_eq!(output, vec!["10800000"]);
}

#[test]
fn test_reduce_sealed_record_literal_seed_does_not_leak() {
    // Issue #220: a `reduce` whose accumulator is a sealed record and whose seed is a FRESH literal
    // leaked one sealed struct per call (40 B): the generic boxed path boxed the seed
    // (`lin_box_record` retains), then cloned the box and freed only its shell, stranding the retain.
    // Covers the inline lambda, the generic boxed path (`fold` through a function-typed param),
    // an empty iteration, an identity reducer, a rebuilding reducer, and a local (non-global) seed.
    // 3M iterations x 40 B would blow the 70 MB cap if any one case leaked.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { toString } from "std/string"
import { reduce, for, range } from "std/iter"
type Acc = { "n": Int32, "s": Int64 }
val step = (acc: Acc, x: Int32): Acc => ({ "n": acc["n"] + 1, "s": acc["s"] + x })
val fold = (f: (Acc, Int32) => Acc, xs: Int32[]): Acc => xs.reduce({ "n": 0, "s": 0 }, f)
var sink: Int64 = 0
range(0, 3000000).for(i =>
  val em: Int32[] = []
  val xs: Int32[] = [1, 2, 3]
  val local: Acc = { "n": 10, "s": 0 }
  val a: Acc = em.reduce({ "n": 0, "s": 0 }, (acc: Acc, x) => acc)
  val b: Acc = xs.reduce({ "n": 0, "s": 0 }, (acc: Acc, x) => acc)
  val c: Acc = xs.reduce({ "n": 0, "s": 0 }, (acc: Acc, x) => ({ "n": acc["n"] + 1, "s": acc["s"] + x }))
  val d: Acc = fold(step, xs)
  val e: Acc = xs.reduce(local, step)
  sink = sink + a["n"] + b["n"] + c["s"] + d["n"] + e["n"]
)
print(toString(sink))
"#);
    // per iteration: 0 + 0 + 6 + 3 + 13
    assert_eq!(output, vec!["66000000"]);
}

#[test]
fn test_generic_filter_does_not_leak_per_element() {
    // Issue #202: the non-inlined generic `filter` leaked one reference per kept element (the
    // per-element box's inner was only shell-freed although the retaining push had already taken its
    // own reference), and a monomorphised `filter` called through a closure param leaked the
    // per-call boxed element shell. Sealed-record elements and String elements.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { toString } from "std/string"
import { filter, for, range } from "std/iter"
import { length } from "std/array"
type P = { "a": Int32, "s": String }
val gen = <T>(a: T[], k: (T) => Boolean): T[] => a.filter(k)
var sink = 0
range(0, 300000).for(i =>
  val ps: P[] = [{ "a": 1, "s": "x${i}" }, { "a": 2, "s": "y${i}" }, { "a": 3, "s": "z${i}" }]
  val qs = ps.filter(p => p["a"] > 1)
  val xs: String[] = ["a${i}", "bb${i}", "c", "dddd"]
  val ys = gen(xs, s => s.length() > 1)
  val zs = gen(ps, p => p["a"] > 2)
  sink = sink + qs.length() + ys.length() + zs.length()
)
print(toString(sink))
"#);
    assert_eq!(output, vec!["1800000"]);
}

#[test]
fn test_map_over_sum_array_does_not_leak() {
    // Issue #170 (map half; already fixed on master by #198): `map` over an `S[]` array leaked the
    // per-element boxes. (The `async()` half — an unfreed 32 B `LinPromise` per spawn — remains.)
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map } from "std/iter"
import { length } from "std/array"
type Num = { "kind": "num", "value": Int32 }
type Neg = { "kind": "neg", "inner": Int32 }
type S = Num | Neg
var t = 0
range(0, 500000).for(i =>
  val xs: S[] = [{ "kind": "num", "value": i }, { "kind": "neg", "inner": i }]
  val ys = xs.map(x => x)
  val zs = xs.map(x => match x
    is Num => x["value"]
    is Neg => x["inner"])
  t = t + ys.length() + zs.length()
)
print(toString(t))
"#);
    assert_eq!(output, vec!["2000000"]);
}

/// The flat `Int32[]` permutation from `lin_sort_perm` is read and released without a per-element box;
/// ASan and the exact ownership verifier see no leak or invalid access over flat Int32/Int64/Float64 keys
/// and an empty array.
#[test]
fn test_sort_by_flat_permutation_is_leak_free() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { sortBy } from "std/array"
val ids: Int32[] = [0, 1, 2, 3]
val wide: Int64[] = [7, -5000000000, 7, 0]
val halves: Float64[] = [1.5, -0.5, 1.5, -3.5]
val none: Int32[] = []
print(toString(ids.sortBy(i => wide[i])))
print(toString(ids.sortBy(i => halves[i])))
print(toString([3, 1, 3, 2].sortBy(x => x)))
print(toString(none.sortBy(x => x)))
"##;
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, vec!["[1, 3, 0, 2]", "[3, 1, 0, 2]", "[1, 2, 3, 3]", "[]"]);
    }
}

#[test]
fn test_match_returning_narrowed_sum_scrutinee_does_not_leak() {
    // Issue #213: `match e | is Num => e | else => e` (e: a sum) lowered the narrowing Coerce and
    // re-projected it back into the sum, leaking fresh nodes on every call.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Ex = Num | Neg
val ident = (e: Ex): Ex => match e
  is Num => e
  else => e
val mk = (n: Int32): Ex => if n == 0 then { "k": "num", "v": 1 } else { "k": "neg", "x": mk(n - 1) }
val depth = (e: Ex): Int32 => match e
  is Num => 0
  is Neg => 1 + depth(e["x"])
var t = 0
range(0, 100000).for(i =>
  t = t + depth(ident(mk(3))) + depth(ident(mk(0)))
)
print(t)
"#);
    assert_eq!(output, vec!["300000"]);
}

#[test]
fn test_partial_application_sealed_param_and_return_do_not_leak() {
    // Issue #214: the `__papp_*` wrapper projected a sealed-record remaining param into a fresh +1
    // struct and never released it, nor the original sealed return after boxing it.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range, reduce } from "std/iter"
type Rec = { "a": Int32, "b": Int32 }
val step = (n: Int32, acc: Rec, k: Int32): Rec => { "a": acc["a"] + n, "b": acc["b"] + k }
var t = 0
range(0, 100000).for(i =>
  val xs = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
  val seed: Rec = { "a": 0, "b": 0 }
  val r = xs.reduce(seed, step(1,))
  t = t + r["a"] + r["b"]
)
print(t)
"#);
    assert_eq!(output, vec!["6500000"]);
}

#[test]
fn test_non_inline_map_union_param_callback_does_not_leak() {
    // Issue #214: `call_body_closure` freed its per-element arg boxes only for a Bool result, so a
    // non-inline `map` whose callback takes a union param leaked a box per element (and, for a sealed
    // element, the struct the box retained).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range, map } from "std/iter"
type P = { "a": Int32, "b": Int32 }
val h = (p: P | String): Int32 => match p
  is String => 0
  else => 1
val runP = (f: (P | String) => Int32, ps: P[]): Int32[] => ps.map(f)
var t = 0
range(0, 1000000).for(i =>
  val ps: P[] = [{ "a": 1, "b": 2 }, { "a": 3, "b": 4 }, { "a": 5, "b": 6 }, { "a": 7, "b": 8 }]
  val zs = runP(h, ps)
  t = t + zs[0]
)
print(t)
"#);
    assert_eq!(output, vec!["1000000"]);
}

#[test]
fn test_keys_of_sum_does_not_leak_materialised_map() {
    // Issue #224 (5): `keys(sum)` materialises the node into a fresh map that was never released.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { keys } from "std/object"
import { length } from "std/array"
import { for, range } from "std/iter"
type A = { "k": "a", "n": Int32 }
type B = { "k": "b", "l": E | Null, "n": Int32 }
type E = A | B
var total = 0
range(0, 400000).for(i =>
  val x: E = { "k": "b", "l": { "k": "a", "n": i }, "n": 2 }
  total = total + keys(x).length()
)
print(total)
"#);
    assert_eq!(output, vec!["1200000"]);
}

#[test]
fn test_nullable_record_string_field_in_match_arm_does_not_leak() {
    // Issue #224 (6): `e["meta"]["file"]` over a boxed union receiver leaked the intermediate and the
    // final box (the IR cloned codegen's already-owned result and never released the nullable box).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Meta = { "file": String, "line": Int32 }
type Num = { "k": "num", "v": Int64, "meta": Meta | Null }
type Add = { "k": "add", "l": Expr, "r": Expr }
type Expr = Num | Add
val f = (x: Expr): Int32 => match x
  is Num =>
    val s = x["meta"]["file"]
    match s
      is String => 1
      else => 0
  else => 0
var total = 0
range(0, 300000).for(i =>
  val e: Expr = { "k": "num", "v": i, "meta": { "file": "abcdefghijklmnopqrstuvwxyz", "line": 1 } }
  total = total + f(e)
)
print(total)
val e0: Expr = { "k": "num", "v": 7, "meta": { "file": "abc", "line": 1 } }
print(e0["meta"]["file"])
"#);
    assert_eq!(output, vec!["300000", "abc"]);
}

/// #245: `x has { name }` as a boolean expression does not bind `name` in the enclosing scope.
#[test]
fn test_has_expression_does_not_leak_bindings() {
    let out = run(r#"import { print } from "std/io"
val r: AnyVal = { "k": "br", "l": null }
print(r has { l })
val f = (x: AnyVal): Int32 =>
  val l = 3
  return l
print(f(r))
"#);
    assert_eq!(out, vec!["true", "3"]);
}

#[test]
fn test_record_literal_with_nullable_field_does_not_leak() {
    // Issue #250: a record literal with a non-null value in a `T | Null` field (not packable, so the
    // record is a boxed map) leaked the materialized map at the bind, the return and the call-arg
    // boundary (~260 B each). Build/drop them in a loop under a memory cap.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { length } from "std/array"
type R = { "v": Int32, "n": Int32 | Null }
type Addr = { "city": String, "zip": String | Null }
val mk = (i: Int32): Addr => { "city": "c", "zip": "z" }
val use = (a: Addr): Int32 => a["city"].length
var t = 0
range(0, 600000).for(i =>
  val a: R = { "v": i, "n": 3 }
  val b = mk(i)
  t = t + a["v"] - i + use(b) + use({ "city": "Q", "zip": "w" })
)
print(t)
"#);
    assert_eq!(output, vec!["1200000"]);
}

#[test]
fn test_reverse_sort_of_record_array_does_not_leak() {
    // Issue #240: `reverse`/`sort` on `{..}[]` leaked the per-element box shell of the generic
    // `arr.for(item => ..)` body (an un-substituted `T` lambda param bound to a borrowed object).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { reverse, sort } from "std/array"
var t = 0
range(0, 1500000).for(i =>
  val a: { "v": Int32 }[] = [{ "v": 7 }, { "v": 5 }, { "v": 5 }, { "v": 5 }]
  val b = reverse(a)
  val c = sort(a, (x, y) => x["v"] - y["v"])
  t = t + b[0]["v"] + c[3]["v"]
)
print(t)
"#);
    assert_eq!(output, vec!["18000000"]);
}

#[test]
fn test_find_on_record_array_does_not_leak() {
    // Issue #242: `find` returned its matched element box without owning it, leaking every hit.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range, find } from "std/iter"
var t = 0
range(0, 600000).for(i =>
  val qs: { "c": String }[] = [{ "c": "X" }, { "c": "Y" }]
  val z = qs.find(p => p["c"] == "Y")
  t = t + 1
)
print(t)
"#);
    assert_eq!(output, vec!["600000"]);
}

#[test]
fn test_map_over_nullable_record_array_does_not_leak() {
    // Issue #243: `map` over `(P | Null)[]` freed only the element box SHELL, leaking the retained
    // inner record per call.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range, map } from "std/iter"
type Addr = { "city": String, "zip": String | Null }
var t = 0
range(0, 600000).for(i =>
  val qs: (Addr | Null)[] = [{ "city": "X", "zip": null }, null]
  val r = qs.map(p => 1)
  val s = qs.map(p => p)
  t = t + 1
)
print(t)
"#);
    assert_eq!(output, vec!["600000"]);
}

// #263: `zip` of two sealed-record arrays returned tuples whose records were released twice
// (the boxed-fallback result coerce released the element box after the push had already taken
// its +1), corrupting the source array so repeated calls use-after-freed / segfaulted.
#[test]
fn test_zip_sealed_record_arrays_does_not_over_release() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { zip, length } from "std/array"
type Row = { "name": String, "pay": Int32 }
val rows: Row[] = [{ "name": "a", "pay": 10 }, { "name": "b", "pay": 20 }]
val f = (): Int32 =>
  return rows.zip(rows).length()
print(f())
print(f())
print(f())
print(f())
print(rows)
"#);
    assert_eq!(output, vec![
        "2", "2", "2", "2",
        r#"[{"name": "a", "pay": 10}, {"name": "b", "pay": 20}]"#,
    ]);
}

#[test]
fn test_indirect_closure_sealed_arg_does_not_leak() {
    // #262: an indirect call of a closure PARAMETER with a sealed-record arg materialises the arg to
    // a boxed map for the boxed closure ABI; that temporary was never released (~370 B per call).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { length } from "std/array"
type Row = { "name": String, "pay": Int32 }
val rows: Row[] = [{ "name": "a", "pay": 10 }, { "name": "b", "pay": 20 }]
val app = (arr: Row[], kf: (Row) => String): Int32 =>
  return kf(arr[0]).length()
val f = (): Int32 =>
  return rows.app(r => r["name"])
var t = 0
range(0, 1000000).for(i => t = t + f())
print(t)
"#);
    assert_eq!(output, vec!["1000000"]);
}

#[test]
fn test_callback_combinators_over_sealed_records_do_not_leak() {
    // #262: countBy/groupBy/scan/takeWhile/dropWhile/zipWith/findMap over sealed-record elements
    // leaked per element (the generic lambda param re-projected the boxed element into a fresh
    // sealed struct that nothing released, and the inline element box kept its retained struct).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { range, for, takeWhile, dropWhile, zipWith, findMap } from "std/iter"
import { scan, length, groupBy, countBy } from "std/array"
import { keys } from "std/object"
type Row = { "name": String, "pay": Int32 }
val rows: Row[] = [{ "name": "a", "pay": 10 }, { "name": "b", "pay": 20 }, { "name": "c", "pay": 5 }]
val f = (): Int32 =>
  val a = rows.countBy(r => r["name"]).keys().length()
  val b = rows.groupBy(r => r["name"]).keys().length()
  val c = rows.scan(0, (acc, r) => acc + r["pay"]).length()
  val d = rows.takeWhile(r => r["pay"] > 7).length()
  val e = rows.dropWhile(r => r["pay"] > 7).length()
  val g = rows.zipWith(rows, (x, y) => x["pay"] + y["pay"]).length()
  val h = match rows.findMap(r => if r["pay"] > 7 then r["name"] else null)
    is String => 1
    else => 0
  return a + b + c + d + e + g + h
var t = 0
range(0, 300000).for(i => t = t + f())
print(t)
"#);
    assert_eq!(output, vec!["5100000"]);
}

#[test]
fn test_iter_object_helpers_over_sealed_records_do_not_leak() {
    // #273: drop/pairwise/sliding/entries/merge/omit/minBy/maxBy/find leaked per call over sealed
    // records (a nullable-record array element, an un-registered sealed-array projection, a raw
    // nullable record stored into a map slot, an unowned union `reduce` result, ...).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { range, for, drop, pairwise, sliding, find } from "std/iter"
import { length, minBy, maxBy } from "std/array"
import { entries, merge, omit, keys } from "std/object"
type Row = { "name": String, "pay": Int32 }
val rows: Row[] = [{ "name": "a", "pay": 10 }, { "name": "b", "pay": 20 }, { "name": "c", "pay": 5 }]
val m: { String: Row } = { "a": { "name": "a", "pay": 10 }, "b": { "name": "b", "pay": 20 } }
val f = (): Int32 =>
  val a = rows.drop(1).length() + rows.pairwise().length() + rows.sliding(2).length()
  val b = m.entries().length() + m.merge(m).keys().length() + m.omit(["a"]).keys().length()
  val c = match rows.minBy(r => r["pay"])
    is Row => 1
    else => 0
  val d = match rows.maxBy(r => r["pay"])
    is Row => 1
    else => 0
  val e = match rows.find(r => r["pay"] > 15)
    is Row => 1
    else => 0
  return a + b + c + d + e
var t = 0
range(0, 300000).for(i => t = t + f())
print(t)
"#);
    assert_eq!(output, vec!["4200000"]);
}

#[test]
fn test_read_stream_pipelines_do_not_leak_stream_node() {
    // #272: `readStream(..)` pipelines leaked the stream node (box shell + StreamBox, ~80 B on success)
    // and, for a failed open, the in-band Error box (~430 B+): the lowering unregistered every stream
    // call arg ("moved into the callee") although every runtime stream op only borrows it. Also covers
    // the generic `collect`'s `match r is Error => r else => out` result (an unowned match-merge box
    // plus an unbalanced cross-block RC-elision) on both the Ok and Error paths.
    let prog = |calls: u32| {
        r#"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { readStream, collect, readText, lines, drain } from "std/stream"
import { length } from "std/array"
val f1 = (): Int32 =>
  val r = readStream("does-not-exist.txt").collect()
  return match r
    is Error => 1
    else => 0
val f2 = (): Int32 =>
  val r = readStream("Cargo.toml").readText()
  return match r
    is Error => 1
    else => 0
val f3 = (): Int32 =>
  val s = readStream("Cargo.toml")
  val r = s.drain()
  return match r
    is Error => 1
    else => 0
val f4 = (): Int32 =>
  val r = readStream("does-not-exist.txt").lines().map(l => l.length()).collect()
  return match r
    is Error => 1
    else => 0
val f5 = (): Int32 =>
  val r = readStream("Cargo.toml").lines().map(l => l.length()).collect()
  return match r
    is Error => 1
    else => 0
var t = 0
range(0, CALLS).for(i => t = t + f1() + f2() + f3() + f4() + f5())
print(t)
"#
        .replace("CALLS", &calls.to_string())
    };
    assert_eq!(run_rc_strict(&prog(100)), vec!["200"]);
    assert_no_per_call_leak(prog, "read_stream_pipelines");
}

// --- Stage 6 (PERFORMANCE.md § Captured var cells): captured-var cells are refcounted; closure env / branch / reduce leaks ---

/// A `var` captured by a closure that escapes (bound to a `val`, called later) used to leak its heap
/// cell on every call of the creating function; the cell is now refcounted. Capped memory: 3M calls
/// abort on a leak.
#[cfg(target_os = "linux")]
#[test]
fn test_captured_var_cell_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
val once = (i: Int32): Int32 =>
  var t = i
  val g = () => t
  return g() % 2
var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["1500000"]);
}

/// A `Map` captured by a closure was retained into the env but never released
/// (`CaptureRelease::None`).
#[cfg(target_os = "linux")]
#[test]
fn test_map_captured_by_closure_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
val once = (i: Int32): Int32 =>
  val m: { String: Int32 } = { "a": i, "b": 2 }
  val f = () => m
  return (f()["a"] ?? 0) % 2
var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["1500000"]);
}

/// `val v: P | Null = if c then x else x` merged an owned nullable record without registering it.
#[cfg(target_os = "linux")]
#[test]
fn test_nullable_record_if_merge_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
type P = { "x": Int32, "name": String }
val once = (i: Int32): Int32 =>
  val v0: P | Null = { "x": i, "name": "q" }
  val v1: P | Null = if i >= 0 then v0 else v0
  return 1
var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["3000000"]);
}

/// A record `reduce` initial value read from a `val` slot dropped the binding's own reference.
#[cfg(target_os = "linux")]
#[test]
fn test_reduce_record_init_from_val_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for, reduce } from "std/iter"
type N = { "x": Int32, "tag": String | Null }
val once = (i: Int32): Int32 =>
  val v0: N = { "x": i, "tag": "t" }
  val v1: N = [v0].reduce(v0, (acc, x) => x)
  return 1
var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["3000000"]);
}

/// A nullable record (`R | Null`) captured by a closure was retained into the env and never released.
#[cfg(target_os = "linux")]
#[test]
fn test_nullable_record_captured_by_closure_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
type P = { "x": Int32, "name": String }
val once = (i: Int32): Int32 =>
  val v0: P | Null = { "x": i, "name": "q" }
  val f = () => v0
  val v1: P | Null = f()
  return 1
var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["3000000"]);
}

/// A sum value returned through a closure's boxed ABI is re-projected into a fresh node the call
/// site must own.
#[cfg(target_os = "linux")]
#[test]
fn test_sum_closure_result_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Add = { "k": "add", "l": E, "r": E }
type E = Num | Add
val once = (i: Int32): Int32 =>
  val v0: E = { "k": "num", "v": i }
  val f = () => v0
  val v1: E = f()
  return 1
var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["3000000"]);
}

/// `--debug` build of a program whose heap `var` cell has drop glue (`lin_celldrop_*`): the glue is
/// emitted mid-function and must not inherit the current function's `DILocation` (the verifier
/// rejects a `!dbg` scoped to another subprogram).
#[test]
fn test_debug_build_of_refcounted_cell_drop_glue() {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src_path, r#"import { print } from "std/io"
import { length, push } from "std/array"
val mk = (): (() => Int32) =>
  var xs = [1, 2]
  var n = 0
  val f = (): Int32 =>
    n = n + 1
    xs = [n, n, n]
    return length(xs) + n
  return f
val f = mk()
print(f())
print(f())
"#).unwrap();
    let compile = lin_cmd()
        .args(["build", "--debug", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "debug build failed:\nstderr: {}", String::from_utf8_lossy(&compile.stderr));
    let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
    let _ = fs::remove_file(&bin_path);
    assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
    let lines: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect();
    assert_eq!(lines, vec!["4", "5"]);
}

/// KNOWN LEAK (PERFORMANCE.md § Captured var cells): a closure stored in the `var` it captures forms a reference cycle
/// (cell -> closure -> env -> cell) that refcounting alone cannot free. Run with `--ignored` to
/// see it; fixing it needs a weak reference from the env to its own cell.
#[cfg(target_os = "linux")]
#[test]
#[ignore]
fn test_recursive_closure_through_captured_var_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
val total = (n: Int32): Int32 =>
  var f = (k: Int32): Int32 => 0
  f = (k: Int32): Int32 => if k == 0 then 0 else k + f(k - 1)
  return f(n)
var acc = 0
range(0, 3000000).for(i => acc = acc + total(3) % 2)
print(acc)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["0"]);
}

/// #292: `[xs].filter(..)` over an array of sum-typed arrays routes through the boxed fallback and
/// re-projects the result element-wise. The element unbox of `E[]` (E a sum) is a bare alias, but the
/// loop released the element box as if it had been projected, freeing the inner array twice; the
/// second call of the function corrupted the heap.
#[test]
fn test_filter_over_array_of_sum_arrays_does_not_double_free() {
    let out = run(r##"import { print } from "std/io"
import { for, range, filter } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Add = { "k": "add", "l": E, "r": E }
type E = Num | Add
val once = (i: Int32): Int32 =>
  val v0: E[] = [{ "k": "num", "v": 1 }, { "k": "add", "l": { "k": "num", "v": 1 }, "r": { "k": "num", "v": 2 } }]
  val m1: (E[])[] = [v0].filter(x => true)
  val v1: E[] = m1[0]
  return 1
var total = 0
range(0, 50).for(i => total = total + once(i))
print(total)
"##);
    assert_eq!(out, vec!["50"]);
}

/// A sealed-record array result of the boxed-accumulator `reduce` is projected out of the phi's box
/// as a fresh +1; neither it nor the box was released (one array per call leaked).
#[cfg(target_os = "linux")]
#[test]
fn test_reduce_sealed_array_result_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for, reduce } from "std/iter"
type P = { "x": Int32, "name": String }
val once = (i: Int32): Int32 =>
  val v0: P[] = [{ "x": i, "name": "a" }, { "x": 2, "name": "b" }]
  val v1: P[] = [v0].reduce(v0, (acc, x) => x)
  return 1
var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["3000000"]);
}

/// `R | Null` result of the boxed-accumulator `reduce` (and its boxed init) leaked a struct per call.
#[cfg(target_os = "linux")]
#[test]
fn test_reduce_nullable_record_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for, reduce } from "std/iter"
type P = { "x": Int32, "name": String }
val once = (i: Int32): Int32 =>
  val v0: P | Null = if i % 2 == 0 then { "x": i, "name": "q" } else null
  val v1: P | Null = [v0].reduce(v0, (acc, x) => x)
  return if v1 == null then 0 else 1
var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["1500000"]);
}

/// A sealed record pushed into a map's result array is boxed with `lin_box_record`, which RETAINS: the
/// pushed element's own reference was never given up (one record per element leaked).
#[cfg(target_os = "linux")]
#[test]
fn test_map_over_sealed_records_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { length } from "std/array"
type P = { "x": Int32, "name": String }
val once = (i: Int32): Int32 =>
  val v0: P = { "x": i, "name": "q" }
  val m1: P[] = [v0, v0].map(x => x)
  return length(m1) - 1
var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["3000000"]);
}

/// `m[k] ?? v` over a map of maps: the null-narrowing `{..} | Null -> {..}` goes through
/// `lin_to_map`, which retains, while the narrowed read already retains; both maps leaked.
#[cfg(target_os = "linux")]
#[test]
fn test_map_of_maps_null_narrowing_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
val once = (i: Int32): Int32 =>
  val v0: { String: Int32 } = { "a": i, "b": 2 }
  val m1: { String: { String: Int32 } } = { "k": v0 }
  val v1: { String: Int32 } = m1["k"] ?? v0
  return 1
var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["3000000"]);
}

/// A union narrowed to a sealed-record ARRAY (`m[k] ?? v` over `{ String: P[] }`) is a fresh +1
/// projection; the narrowed read also retained it, leaking one array per read.
#[cfg(target_os = "linux")]
#[test]
fn test_sealed_array_null_narrowing_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
type P = { "x": Int32, "name": String }
val once = (i: Int32): Int32 =>
  val v0: P[] = [{ "x": i, "name": "a" }, { "x": 2, "name": "b" }]
  val m1: { String: P[] } = { "k": v0 }
  val v1: P[] = m1["k"] ?? v0
  return 1
var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["3000000"]);
}

/// The element-wise re-projection of a boxed `filter` result into an array of MAPS: `lin_to_map`
/// retains, so the element box must be released in full (it was treated as an alias).
#[cfg(target_os = "linux")]
#[test]
fn test_filter_over_array_of_maps_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for, filter } from "std/iter"
type P = { "x": Int32, "name": String }
val once = (i: Int32): Int32 =>
  val v0: { String: P } = { "a": { "x": i, "name": "m" } }
  val m1: ({ String: P })[] = [v0].filter(x => true)
  val v1: { String: P } = m1[0]
  return 1
var total = 0
range(0, 1000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["1000000"]);
}

/// A nullable SUM (`E | Null`) pushed by `map` and reduced: the box takes its own copy, so the
/// element's reference (and the reduce init's) had to be released too.
#[cfg(target_os = "linux")]
#[test]
fn test_map_and_reduce_over_nullable_sum_do_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for, map, reduce } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Add = { "k": "add", "l": E, "r": E }
type E = Num | Add
val once = (i: Int32): Int32 =>
  val v0: E | Null = { "k": "num", "v": i }
  val m1: (E | Null)[] = [v0].map(x => x)
  val v1: E | Null = [v0].reduce(v0, (acc, x) => x)
  return if m1[0] == null then 0 else 1
var total = 0
range(0, 1000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["1000000"]);
}

/// The exact verifier accepts the ownership shapes the lowerer produces for a mixed program.
#[test]
fn test_exact_ownership_verifier_accepts_a_mixed_program() {
    let out = run_rc_exact(r##"import { print } from "std/io"
import { map, reduce, for } from "std/iter"
import { length, push } from "std/array"
import { toString } from "std/string"

type P = { "name": String, "n": Int32 }
val mk = (s: String, k: Int32): P => { "name": s, "n": k }

val total = (xs: P[]): Int32 => xs.reduce(0, (acc, p) => acc + p["n"])
val names = (xs: P[]): String[] => xs.map(p => p["name"])

val ps = [mk("a", 1), mk("b", 2), mk("c", 3)]
val out: String[] = []
names(ps).for(s => push(out, s))
print(total(ps).toString())
print(length(out).toString())
"##);
    assert_eq!(out, vec!["6", "3"]);
}

/// `xs.map(f => f["message"])` over `AnyVal` elements returns a fresh +1 box per element that the loop
/// kept pushing and never released (one box per element per call).
#[cfg(target_os = "linux")]
#[test]
fn test_map_returning_anyval_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { map, range, for } from "std/iter"
import { length } from "std/array"

val data: AnyVal = [{ "message": "alpha" }, { "message": "beta" }, { "message": "gamma" }]
val once = (i: Int32): Int32 =>
  val ms = data.map(f => f["message"])
  return length(ms)

var total = 0
range(0, 4000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["12000000"]);
}

/// `max`/`min` over a generic `T[]` reduce through a boxed element read and a boxed accumulator
/// result; both boxes leaked every iteration.
#[cfg(target_os = "linux")]
#[test]
fn test_generic_max_min_do_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { max, min } from "std/array"

val once = (i: Int32): Int32 =>
  val xs: Int32[] = [100000, 2000000, 30000000, 400000000, i]
  return max(xs) - min(xs)

var total = 0
range(0, 2000000).for(i => total = total + once(i) % 7)
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out.len(), 1);
}

/// `iterOf` / `iter` build their array through boxed state; the per-element result box and every
/// intermediate state box leaked.
#[cfg(target_os = "linux")]
#[test]
fn test_iter_of_strings_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for, iterOf } from "std/iter"
import { length } from "std/array"

val once = (i: Int32): Int32 =>
  val xs: String[] = ["alpha", "beta", "gamma", "delta"]
  return length(iterOf(xs))

var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["12000000"]);
}

/// An `AnyVal[]` literal of call results copies each box into the array and left the source shell
/// behind.
#[cfg(target_os = "linux")]
#[test]
fn test_anyval_array_literal_of_call_results_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { length } from "std/array"

val mk = (s: String): AnyVal => { "name": s, "n": 1 }
val once = (i: Int32): Int32 =>
  val a: AnyVal[] = [mk("a"), mk("b"), mk("c")]
  return length(a)

var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["9000000"]);
}

/// `val [k, v] = pair` with a union `v` read a fresh +1 box out of the tuple that nothing owned.
#[cfg(target_os = "linux")]
#[test]
fn test_array_destructure_union_element_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { length } from "std/array"

val firstOf = (pair: [String, AnyVal]): Int32 =>
  val [k, v] = pair
  return length(k)

val once = (i: Int32): Int32 =>
  val p: [String, AnyVal] = ["alpha", ["x", "y", "z"]]
  return firstOf(p)

var total = 0
range(0, 3000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["15000000"]);
}

/// `x is Error` over a concrete value boxes it for the test; the transient box leaked.
#[cfg(target_os = "linux")]
#[test]
fn test_is_test_over_concrete_value_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { error } from "std/object"

val once = (i: Int32): Int32 =>
  val e = error("boom")
  return if e is Error then 1 else 0

var total = 0
range(0, 4000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["4000000"]);
}

/// Decoding a literal with `fromJson` boxes it as the runtime's input; the box leaked per call.
#[cfg(target_os = "linux")]
#[test]
fn test_from_json_of_a_literal_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { fromJson } from "std/json"

type Person = { "name": String, "age": Int32 }
val once = (i: Int32): Int32 =>
  val p = Person.fromJson({ "name": "Bob", "age": i })
  return 1

var total = 0
range(0, 4000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["4000000"]);
}

/// A literal-pattern `match` over a boxed scrutinee boxes the literal for the comparison; that box
/// leaked per evaluation.
#[cfg(target_os = "linux")]
#[test]
fn test_match_literal_over_boxed_scrutinee_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"

val classify = (m: AnyVal): Int32 =>
  return match m["kind"]
    is "drain" => 1
    is "fill" => 2
    else => 0

val msg: AnyVal = { "kind": "fill" }
var total = 0
range(0, 4000000).for(i => total = total + classify(msg))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["8000000"]);
}

// ---- #308 review: over-releases in the first cut of the leak fixes ----

/// `map` whose callback returns a BORROWED union box (a parameter, a typed-null param) must not
/// release it: it belongs to the caller.
#[test]
fn test_map_returning_borrowed_union_does_not_over_release() {
    let out = run(r##"import { print } from "std/io"
import { map } from "std/iter"
import { length } from "std/array"

val f = (d: Int32 | String, xs: Int32[]): Int32 =>
  val r = xs.map(x => d)
  return length(r)

val g = (xs: String[]): Int32 =>
  val r = xs.map((x: String | Null) => x)
  return length(r)

val s = "heap${length([1, 2, 3])}string"
print(f(s, [1, 2, 3]))
print(f(s, [1, 2, 3]))
print(g([s, s]))
print(g([s, s]))
print(s)
"##);
    assert_eq!(out, vec!["3", "3", "2", "2", "heap3string"]);
}

/// `has`/`is`/`fromJson` over a concrete packed record box it with a retaining `lin_box_record`; the
/// box must be released in full.
#[cfg(target_os = "linux")]
#[test]
fn test_has_test_over_sealed_record_does_not_leak() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"

type P = { "name": String, "n": Int32 }
val once = (i: Int32): Int32 =>
  val p: P = { "name": "x${i}", "n": i }
  return if p has { "name" } then 1 else 0

var total = 0
range(0, 4000000).for(i => total = total + once(i))
print(total)
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["4000000"]);
}

#[test]
fn test_s7_tagged_record_fields_do_not_leak_under_a_memory_cap() {
    // Build, read, overwrite, copy through a closure / array and drop records with tagged fields in a
    // loop under the memory cap: a leaked box, payload or record would exhaust it.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { length } from "std/array"
type Row = { "id": Int32, "nick": String | Null, "tags": String[] | Null, "extra": AnyVal, "f": (Int32) => Int32 }
val inc = (x: Int32): Int32 => x + 1
val mk = (i: Int32): Row => { "id": i, "nick": "n${i}", "tags": ["a${i}", "b"], "extra": [i, i], "f": inc }
var total = 0
range(0, 40000).for(i =>
  val r = mk(i)
  r["nick"] = "z${i}"
  r["tags"] = null
  r["extra"] = "e${i}"
  val c: Row = (() => r)()
  val rows: Row[] = [r, c]
  val ids = rows.map(x => x["id"])
  total = total + length(r["nick"] ?? "") + r["f"](ids[1])
)
print(total > 0)
"#);
    assert_eq!(output, vec!["true"]);
}

#[test]
fn test_map_closure_returning_nullable_record_literal_does_not_leak() {
    // Issue #281: a `map` callback `(i): R | Null => if .. then { record literal } else null` pushed
    // the merged `Coerce`d box into the result array but never released the callback's own +1 box
    // (the phi of two fresh boxes was not recognised as an owned box). ~25 allocations per call.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range, map } from "std/iter"
import { length } from "std/array"
type R = { "a": Int32, "b": String }
var n = 0
val run = (k: Int32): Int32 =>
  val rs = range(0, 10).map((i: Int32): R | Null => if i % 2 == 0 then { "a": i, "b": "hi there, a long enough string" } else null)
  return rs.length()
range(0, 300000).for(i => n = n + run(i % 3))
print(n)
"#);
    assert_eq!(output, vec!["3000000"]);
}

#[test]
fn test_map_callback_returning_borrowed_record_as_nullable_does_not_over_release() {
    // #311 review: a map callback returning a BORROWED record (a captured val, a parameter, an array
    // element) as `R | Null` must not release it; only a fresh coerced box (or Null) is given up.
    let output = run_rc_strict(r##"import { print } from "std/io"
import { for, range, map } from "std/iter"
import { length } from "std/array"

type R = { "a": Int32, "n": String | Null, "f": AnyVal }

val base: R = { "a": 7, "n": "hello", "f": [1, 2] }
val keep = (i: Int32): R | Null => if i % 2 == 0 then base else null
val viaMap = (k: Int32): Int32 =>
  val rs = range(0, 3).map((i: Int32): R | Null => if i % 2 == 0 then base else null)
  return rs.length() + k
val viaParam = (r: R, k: Int32): Int32 =>
  val rs = range(0, 3).map((i: Int32): R | Null => if i % 2 == 0 then r else null)
  return rs.length() + k
val arr: R[] = [base, base]
var total = 0
range(0, 50).for(i =>
  total = total + viaMap(i) + viaParam(base, i)
  val ys = arr.map((x: R): R | Null => x)
  total = total + ys.length()
  val zs = range(0, 2).map((j: Int32): R | Null => keep(j))
  total = total + zs.length()
)
print(total)
print(base["a"])
print(base["n"])
print(arr[0]["n"])
print(arr[1]["f"])
"##);
    assert_eq!(output, vec!["2950", "7", "hello", "hello", "[1, 2]"]);
}

#[test]
fn test_s7_nested_record_into_a_narrower_named_record_does_not_leak() {
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { range, for } from "std/iter"
type N = { "a": Int32 }
type S = { "n": N, "tag": String, "extra": Int32 | Null }
type T = { "n": { "a": Int32 }, "tag": String }
val f = (t: T): Int32 => t["n"]["a"]
val s: S = { "n": { "a": 4 }, "tag": "t", "extra": null }
var total = 0
range(0, 60000).for(i =>
  total = total + f(s)
)
print(total)
"#);
    assert_eq!(output, vec!["240000"]);
}

#[test]
fn test_anyval_to_flat_array_param_does_not_leak() {
    // #309: an `AnyVal` argument coerced to a flat-array parameter (`lin_array_as_flat`: a +1
    // reference, or a converted copy when the element kind differs) was never released, leaking one
    // array per call. The Int32[] -> UInt8[] conversion builds a 2000-byte copy each call.
    let prog = |calls: u32| {
        r#"import { print } from "std/io"
import { map, for, range } from "std/iter"
val total = (b: UInt8[]): Int32 => b[0] + b[1999]
val big: AnyVal = range(0, 2000).map(i => i % 200)
var acc = 0
range(0, CALLS).for(i =>
  acc = acc + total(big)
)
print(acc)
"#
        .replace("CALLS", &calls.to_string())
    };
    assert_eq!(run_rc_strict(&prog(100)), vec!["19900"]);
    assert_no_per_call_leak(prog, "anyval_to_flat_array_param");
}

#[test]
fn test_anyval_to_map_param_does_not_leak() {
    // #309 follow-up: an `AnyVal` argument unboxed to a `{ String: AnyVal }` map parameter goes
    // through `lin_to_map`, which returns an independent +1 the callee only borrows. It was never
    // released, leaking one map per call.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { keys } from "std/object"
import { length } from "std/array"
val mk = (): AnyVal => { "a": 1, "b": "some padding text to make the map non-trivial" }
var acc = 0
range(0, 300000).for(i =>
  val v: AnyVal = mk()
  acc = acc + v.keys().length()
)
print(acc)
"#);
    assert_eq!(output, vec!["600000"]);
}

#[test]
fn test_self_tail_call_anyval_to_flat_array_does_not_leak() {
    // #309 follow-up: a self-tail-call passing a fresh `AnyVal` to a flat-array parameter recorded
    // an escape alias between the converted array and the source box, so the box was kept across the
    // back-edge and leaked every iteration.
    let prog = |calls: u32| {
        r#"import { print } from "std/io"
import { map, range } from "std/iter"
val mkAny = (): AnyVal => range(0, 2000).map(i => i % 200)
val go = (b: UInt8[], n: Int32): Int32 =>
  return if n == 0 then b[0] else go(mkAny(), n - 1)
print(go(mkAny(), CALLS))
"#
        .replace("CALLS", &calls.to_string())
    };
    assert_eq!(run_rc_strict(&prog(100)), vec!["0"]);
    assert_no_per_call_leak(prog, "self_tail_call_anyval_to_flat_array");
}

#[test]
fn test_s7b_set_and_sort_of_packed_record_arrays_do_not_leak() {
    // `set` discarded its materialised result (a map per call) and the inline merge sort never released
    // its element reads: ~1 KB per `set`, ~130 B per sort (also on master, for named records).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { set, sort } from "std/array"
type V = { "v": Int32 }
val cp = (src: V[], dst: V[], k: Int32, n: Int32): Null =>
  return if k >= n then
    null
  else
    set(dst, k, src[k])
    cp(src, dst, k + 1, n)
var t = 0
range(0, 1500000).for(i =>
  val a: { "v": Int32 }[] = [{ "v": 7 }, { "v": 5 }, { "v": 5 }, { "v": 5 }]
  val b: V[] = [{ "v": 1 }, { "v": 1 }, { "v": 1 }, { "v": 1 }]
  cp(a, b, 0, 4)
  val c = sort(a, (x, y) => x["v"] - y["v"])
  t = t + b[0]["v"] + c[3]["v"]
)
print(t)
"#);
    assert_eq!(output, vec!["21000000"]);
}

#[test]
fn test_s7b_record_store_into_a_record_field_keeps_the_source_owned() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type P = { "x": Int32 }
type H = { "p": P }
val h: H = { "p": { "x": 1 } }
val q: P = { "x": 2 }
h["p"] = q
q["x"] = 3
print(h["p"]["x"])
"#);
    assert_eq!(output, vec!["3"]);
}

// ── #320 second review ──────────────────────────────────────────────────────────────────────

#[test]
fn test_s7b_record_boxed_into_a_union_of_another_layout_is_heap_allocated() {
    // Codegen boxes a packed record BY POINTER into any union that passes `union_keeps_record_packed`,
    // whatever the source's layout; the escape analysis shares that gate, so `{a, b}` returned as
    // `{a} | String` must not be stack allocated.
    let src = r#"import { print } from "std/io"
val f = (n: Int32): { "a": Int32 } | String =>
  val r = { "a": n, "b": n }
  return r
val x = f(3)
match x
  is String => print("s")
  else => print(x["a"])
"#;
    let ir = build_ir(src);
    let f = ir_function(&ir, "f");
    assert!(!f.contains("sealed_stack"), "the escaping record must not live on the stack:\n{f}");
    assert_eq!(run_rc_strict(src), vec!["3"]);
}

/// Stage 8 review (#325): a FIELD WRITE whose value needs a representation change must not take an
/// extra reference. `AnyVal` into a `Pt | Null` slot (project) and `AnyVal` into a flat `Int32[]` slot
/// (restride) both return a fresh +1; the store used to retain them again (one leak per write).
#[cfg(target_os = "linux")]
#[test]
fn test_field_write_repr_change_does_not_leak_stage8() {
    let prog = |calls: u32| {
        r##"import { print } from "std/io"
import { range, for } from "std/iter"

type Pt = { "x": Int32, "y": Int32 }
type N = { "opt": Pt | Null, "xs": Int32[], "name": String }

val n: N = { "opt": null, "xs": [1], "name": "a" }
val j: AnyVal = { "x": 1, "y": 2 }
val a: AnyVal = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]
val s: AnyVal = "str"
var t = 0
range(0, CALLS).for(i =>
  if j is Pt then
    n["opt"] = j
  n["xs"] = a
  t = t + 1
)
print(t)
"##
        .replace("CALLS", &calls.to_string())
    };
    assert_eq!(run(&prog(1000)), vec!["1000"]);
    assert_no_per_call_leak(prog, "field_write_repr_change");
}

/// Stage 8 (#327 review): the by-name projection of a sum-typed field (`sumnode_project_from_boxed`)
/// returns a fresh +1 node the new struct takes verbatim; it was marked borrowed and leaked one
/// `*SumNode` per narrowing.
#[cfg(target_os = "linux")]
#[test]
fn test_by_name_projection_of_a_sum_field_does_not_leak_stage8() {
    let prog = |calls: u32| {
        r##"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

type Dice = 1 | 2 | 3
type Shape = { "kind": "c", "r": Int32 } | { "kind": "s", "w": Int32, "h": Int32 }
type Odd = { "d": Dice, "shape": Shape, "n": Int32 }
type Wide = { "n": Int32, "extra": String, "shape": AnyVal, "d": Dice, "any": AnyVal, "tag": String | Null }

val probe = (j: AnyVal): Int32 =>
  return match j
    is Odd => j["n"] + (if j["d"] == 3 then 10 else 0) + (if j["shape"]["kind"] == "c" then 1 else 2)
    else => 0

val w: Wide = { "n": 5, "extra": "e", "shape": { "kind": "s", "w": 1, "h": 2 }, "d": 3, "any": 1, "tag": null }
val jw: AnyVal = w
print(probe(jw))
var t: Int32 = 0
range(0, CALLS).for(i => t = t + probe(jw))
print(t)
"##
        .replace("CALLS", &calls.to_string())
    };
    assert_eq!(run(&prog(1000)), vec!["17", "17000"]);
    assert_no_per_call_leak(prog, "by_name_sum_field");
}

/// #326: writes through `rows[i]` in a loop (strings, sums, nullable records, AnyVal, int-literal unions,
/// nested record fields) do not leak.
#[cfg(target_os = "linux")]
#[test]
fn test_array_element_field_writes_in_a_loop_do_not_leak_326() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { for, range } from "std/iter"

type Pt = { "x": Int32, "y": Int32 }
type Dice = 1 | 2 | 3
type Shape = { "kind": "c", "r": Int32 } | { "kind": "s", "w": Int32, "h": Int32 }
type B = { "id": Int32, "name": String, "d": Dice, "shape": Shape, "pt": Pt, "opt": Pt | Null, "any": AnyVal }

val mk = (n: Int32): B =>
  return { "id": n, "name": "b${n}", "d": 1, "shape": { "kind": "c", "r": n }, "pt": { "x": n, "y": n }, "opt": null, "any": n }

var bs: B[] = []
range(0, 4).for(i => push(bs, mk(i)))
var t = 0
range(0, 2000000).for(i =>
  bs[1]["name"] = "n${i % 7}"
  bs[2]["shape"] = if i % 2 == 0 then { "kind": "c", "r": i } else { "kind": "s", "w": i, "h": 1 }
  bs[3]["opt"] = if i % 3 == 0 then null else { "x": i, "y": 1 }
  bs[0]["any"] = if i % 2 == 0 then "s" else i
  bs[1]["d"] = if i % 2 == 0 then 2 else 3
  bs[0]["pt"]["x"] = i
  t = t + 1
)
print(t)
print(toString(bs[0]["pt"]))
print(bs[1]["name"])
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["2000000", r#"{"x": 1999999, "y": 0}"#, "n1"]);
}

#[test]
fn test_boxed_array_field_read_of_null_or_foreign_element_and_heap_kinds_330() {
    // #331 review: Map / FixedArray / unsealed Object fields read through the fused path. A Null element or a
    // record of another shape is refused at the write, as by any list of records.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { for, range } from "std/iter"

type A = { "v": Int32, "f": Float64, "ok": Boolean, "name": String, "m": { String: Int32 }, "fx": [Int32, String], "o": { "k": AnyVal }, "b": Bb | Null }
type Bb = { "w": Int32, "a": A | Null }

val mk = (i: Int32): A =>
  return { "v": i, "f": 2.5, "ok": true, "name": "a${i}", "m": { "k": i }, "fx": [i, "z"], "o": { "k": i }, "b": null }

var xs: A[] = []
range(0, 3).for(i => push(xs, mk(i)))
var j: AnyVal = xs
j[2] = mk(20)
val show = (k: Int32): String =>
  return "${xs[k]["v"]} ${xs[k]["f"]} ${xs[k]["ok"]} ${xs[k]["name"]} ${toString(xs[k]["m"])} ${toString(xs[k]["fx"])} ${toString(xs[k]["o"])}"
range(0, 3).for(k => print(show(k)))
"#);
    assert_eq!(
        output,
        vec![
            r#"0 2.5 true a0 {"k": 0} [0, "z"] {"k": 0}"#,
            r#"1 2.5 true a1 {"k": 1} [1, "z"] {"k": 1}"#,
            r#"20 2.5 true a20 {"k": 20} [20, "z"] {"k": 20}"#,
        ]
    );
    for (write, refusal) in [("j[0] = null", "not of the list's element type"), (r#"j[0] = { "w": 3, "a": null }"#, "is not of the field's type")] {
        let err = run_expecting_fault(&format!(
            r#"type A = {{ "v": Int32, "b": Bb | Null }}
type Bb = {{ "w": Int32, "a": A | Null }}
var xs: A[] = [{{ "v": 1, "b": null }}]
var j: AnyVal = xs
{write}
"#
        ));
        assert!(err.contains(refusal), "{write}: {err}");
    }
}

/// Review of #335 (1, 2, 5): a self tail call hands a parameter to a DIFFERENT slot (a swap), passes one
/// through and replaces it later, replaces it with a literal, and mixes all of these in one loop. Every
/// slot is checked under ASan with the leak detector (a swapped-in parameter used to leak at loop exit, a
/// passed-through-then-replaced entry string was released at the caller's expense).
#[test]
fn test_rc_insert_tail_call_swap_pass_through_and_replace() {
    let swap = r#"import { print } from "std/io"
val pp = (a: String, b: String, n: Int32): String =>
  return if n == 0 then a else pp(b, a, n - 1)
val mk = (n: Int32): String => "s${n}"
print(pp(mk(1), mk(2), 3))
print(pp(mk(1), mk(2), 4))
"#;
    let pass_then_replace = r#"import { print } from "std/io"
val f = (s: String, n: Int32): String =>
  return if n == 0 then s
  else if n == 1 then f("${s}x", n - 1)
  else f(s, n - 1)
val mk = (n: Int32): String => "s${n}"
print(f(mk(1), 3))
"#;
    let mixed = r#"import { print } from "std/io"
import { length } from "std/array"
val mk = (n: Int32): String => "s${n}"
val g = (a: String, b: String, c: String, n: Int32): String =>
  return if n == 0 then "${a}|${b}|${c}"
  else if n % 5 == 1 then g(b, a, c, n - 1)
  else if n % 5 == 2 then g(a, "${b}z", c, n - 1)
  else if n % 5 == 3 then g(a, "lit", c, n - 1)
  else if n % 5 == 4 then g(c, b, a, n - 1)
  else g(a, b, c, n - 1)
print(g(mk(1), mk(2), mk(3), 11))
print(g(mk(1), mk(2), mk(3), 0))
print(g(mk(1), mk(2), mk(3), 4))
val h = (xs: Int32[], ys: Int32[], n: Int32): Int32 =>
  return if n == 0 then length(xs) * 100 + length(ys)
  else if n % 2 == 0 then h(ys, xs, n - 1)
  else h(xs, [n, n], n - 1)
print(h([1, 2, 3], [4], 5))
print(h([1, 2, 3], [4], 4))
"#;
    let cases: [(&str, Vec<&str>); 3] = [
        (swap, vec!["s2", "s1"]),
        (pass_then_replace, vec!["s1x"]),
        (mixed, vec!["litz|s2|litz", "s1|s2|s3", "litz|s3|s1", "202", "202"]),
    ];
    for (src, want) in cases {
        for asan in [false, true] {
            if let Some(output) = run_asan_case(src, asan, asan) {
                assert_eq!(output, want, "{src}");
            }
        }
    }
}

/// Review of #335 (3): a union element read narrowed by `is` and used while the container is live; the
/// unboxed alias must not outlive the container's release.
#[test]
fn test_rc_insert_union_read_narrowed_stays_valid() {
    let src = r#"import { print } from "std/io"
val mk = (n: Int32): (String | Int32)[] => ["a${n}", n]
val f = (n: Int32): Int32 =>
  val xs = mk(n)
  val v = xs[0]
  match v
    is String => print(v)
    else => print("int")
  return 0
f(1)
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, vec!["a1"]);
        }
    }
}

#[test]
fn test_rc_insert_view_live_across_a_callback_intrinsic_is_pinned() {
    // Review of #332/#333: a closure run by `for` writes through an alias of a TAKEN record (a parameter,
    // not a captured `var` cell) a borrowed view was read from; the view must pin its own reference.
    // Without the pin the old name is freed by the first write and `nm` is a use-after-free under ASan.
    let src = r#"import { print } from "std/io"
import { for, count, take } from "std/iter"
type Rec = { "name": String }
val run = (r: Rec): String =>
  val nm = r["name"]
  count(0).take(3).for(i => r["name"] = "new${i}")
  return nm
val rec: Rec = { "name": "old${7}" }
print(run(rec))
"#;
    for asan in [false, true] {
        if let Some(output) = run_rc_insert(src, asan) {
            assert_eq!(output, vec!["old7"]);
        }
    }
    // The original review repro: the record is a captured `var` (a cell), not a parameter.
    let cell = r#"import { print } from "std/io"
import { for, count, take } from "std/iter"
type Rec = { "name": String }
val run = (n: Int32): String =>
  var rec: Rec = { "name": "old${n}" }
  val r = rec
  val nm = r["name"]
  count(0).take(3).for(i => rec["name"] = "new${i}")
  return nm
print(run(7))
"#;
    for asan in [false, true] {
        if let Some(output) = run_rc_insert(cell, asan) {
            assert_eq!(output, vec!["old7"]);
        }
    }
}

/// Review of #336 (4): a union element read narrowed to `s` whose unbox alias is then captured by
/// a closure; the container must not be released at the read's last use.
#[test]
fn test_rc_insert_narrowed_union_read_captured_by_a_closure() {
    let src = r#"import { print } from "std/io"
val mk = (n: Int32): (String | Int32)[] => ["a${n}", n]
val f = (n: Int32): () => Null =>
  val xs = mk(n)
  val v = xs[0]
  return match v
    is String =>
      val s = v
      () => print(s)
    else => () => print("int")
val g = f(1)
g()
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, vec!["a1"]);
        }
    }
}

/// Stage 9b-4: strings, arrays and maps boxed into a union that then escapes (returned, phi'd, stored in a
/// container) own their payload; the pass supplies the payload's reference at the box. Under ASan with the
/// leak detector.
#[test]
fn test_rc_insert_escaping_alias_boxes_own_their_payload() {
    let src = r#"import { print } from "std/io"
import { length } from "std/array"
val pick = (n: Int32): String | Int32 =>
  val s = "s${n}"
  return if n > 1 then s else n
val wrap = (n: Int32): (String | Int32)[] =>
  val s = "w${n}"
  val a = [s, n]
  print(length(s))
  return a
val arr = (n: Int32): String[] | Int32 =>
  val xs = ["x${n}", "y"]
  return if n > 1 then xs else n
val total = (n: Int32): Int32 =>
  val a = pick(n)
  val b = wrap(n)
  val c = arr(n)
  print(a)
  print(b)
  print(c)
  return 0
total(2)
total(1)
"#;
    let want: Vec<String> = vec!["2", "s2", "[\"w2\", 2]", "[\"x2\", \"y\"]", "2", "1", "[\"w1\", 1]", "1"].iter().map(|s| s.to_string()).collect();
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, want, "asan={asan}");
        }
    }
}

/// #337: a self tail call that moves a BORROWED entry value into another slot
/// (swap, 3-way rotation, pass-through next to a replaced slot, mixed tail sites; string, record and union
/// slots) must never release the caller's value on a later back-edge. Run under ASan.
#[test]
fn test_tail_call_slot_permutations_never_free_a_borrowed_entry() {
    let swap_arrays = r#"import { print } from "std/io"
import { length } from "std/array"
val h = (xs: Int32[], ys: Int32[], n: Int32): Int32 =>
  return if n == 0 then length(xs) * 100 + length(ys)
  else if n % 2 == 0 then h(ys, xs, n - 1)
  else h(xs, [n, n], n - 1)
print(h([1, 2, 3], [4], 5))
print(h([1, 2, 3], [4], 4))
val s = (xs: Int32[], ys: Int32[], n: Int32): Int32 =>
  return if n == 0 then length(xs) * 100 + length(ys) else s(ys, xs, n - 1)
print(s([1, 2, 3], [4], 5))
print(s([1, 2, 3], [4], 4))
"#;
    let rotate = r#"import { print } from "std/io"
import { length } from "std/array"
val r = (a: Int32[], b: Int32[], c: Int32[], n: Int32): Int32 =>
  return if n == 0 then length(a) * 10000 + length(b) * 100 + length(c)
  else if n % 4 == 0 then r(b, c, a, n - 1)
  else if n % 4 == 1 then r(a, [n], c, n - 1)
  else if n % 4 == 2 then r(c, b, [n, n], n - 1)
  else r(a, b, c, n - 1)
print(r([1], [2, 2], [3, 3, 3], 3))
print(r([1], [2, 2], [3, 3, 3], 7))
print(r([1], [2, 2], [3, 3, 3], 12))
"#;
    let strings = r#"import { print } from "std/io"
val mk = (n: Int32): String => "s${n}"
val g = (a: String, b: String, c: String, n: Int32): String =>
  return if n == 0 then "${a}|${b}|${c}"
  else if n % 5 == 1 then g(b, a, c, n - 1)
  else if n % 5 == 2 then g(a, "${b}z", c, n - 1)
  else if n % 5 == 3 then g(a, c, b, n - 1)
  else if n % 5 == 4 then g(c, b, a, n - 1)
  else g(a, "lit${n}", c, n - 1)
print(g(mk(1), mk(2), mk(3), 11))
print(g(mk(1), mk(2), mk(3), 4))
print(g(mk(1), mk(2), mk(3), 9))
"#;
    let records_unions = r#"import { print } from "std/io"
type Rec = { "name": String, "n": Int32 }
val mkRec = (n: Int32): Rec => { "name": "r${n}", "n": n }
val rr = (a: Rec, b: Rec, n: Int32): String =>
  return if n == 0 then "${a["name"]}/${b["name"]}"
  else if n % 3 == 0 then rr(b, a, n - 1)
  else if n % 3 == 1 then rr(a, { "name": "new${n}", "n": n }, n - 1)
  else rr(b, b, n - 1)
print(rr(mkRec(1), mkRec(2), 5))
print(rr(mkRec(1), mkRec(2), 6))
val mkU = (n: Int32): String | Int32 => if n % 2 == 0 then "u${n}" else n
val uu = (a: String | Int32, b: String | Int32, n: Int32): String =>
  return if n == 0 then "${a}/${b}"
  else if n % 2 == 0 then uu(b, a, n - 1)
  else uu(a, mkU(n + 2), n - 1)
print(uu(mkU(2), mkU(4), 5))
print(uu(mkU(2), mkU(4), 6))
"#;
    let cases: [(&str, &[&str]); 4] = [
        (swap_arrays, &["202", "202", "103", "301"]),
        (rotate, &["30102", "30102", "10102"]),
        (strings, &["s2zz|lit10|lit5", "s1z|s3|s2", "s1zz|s2|lit5"]),
        (records_unions, &["r2/new1", "r1/new1", "5/3", "5/3"]),
    ];
    for (src, want) in cases {
        let want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
        for asan in [false, true] {
            if let Some(output) = run_asan_case(src, asan, false) {
                assert_eq!(output, want, "asan={asan}\n{src}");
            }
        }
    }
}

/// #338: shapes the exact ownership verifier used to reject on the RAPTOR port, each one either a real leak or a gap
/// in the verifier's model. Built with `LIN_VERIFY_RC=exact` (a violation fails
/// the build), then run.
#[test]
fn test_exact_verifier_accepts_the_raptor_ownership_shapes() {
    // a packed record stored into a map slot of a union value type: the slot materialises its own box
    let record_into_union_map = r#"import { print } from "std/io"
type Transfer = { "to": Int32, "d": Int32 }
type Conn = [Int32, Int32]
type CI = { Int32: { UInt8: Conn | Transfer } }
val setT = (r: CI, s: Int32, tr: Transfer, k: UInt8): Null =>
  r[s] = r[s] ?? {}
  r[s][k] = tr
val run = (n: Int32): Int32 =>
  val r: CI = {}
  val t: Transfer = { "to": n, "d": 2 }
  setT(r, 3, t, 0)
  setT(r, 3, t, 1)
  print("${t["to"]}")
  return n
run(7)
"#;
    // `m[k].push(x)` over a map of packed-record arrays: the read is a fresh +1, not a borrow
    let push_through_map_of_arrays = r#"import { print } from "std/io"
import { push, length } from "std/array"
import { parseUInt16 } from "std/number"
type Tr = { "origin": String, "duration": UInt16 }
val run = (n: Int32): Int32 =>
  val transfers: { String: Tr[] } = {}
  val addT = (row: AnyVal) =>
    transfers[row["from"]] = transfers[row["from"]] ?? []
    transfers[row["from"]].push({ "origin": row["from"], "duration": row["d"].parseUInt16() })
  addT({ "from": "a${n}", "d": "5" })
  addT({ "from": "a${n}", "d": "6" })
  return length(transfers["a${n}"] ?? [])
print("${run(1)}")
"#;
    // `m[k] ?? default` over a map of packed records: the narrowing alias is released after the merge
    let nullish_default_of_a_record = r#"import { print } from "std/io"
type Svc = { "startDate": UInt32, "endDate": UInt32, "name": String }
val emptySvc: Svc = { "startDate": 0, "endDate": 0, "name": "e" }
val run = (n: Int32): UInt32 =>
  val services: { String: Svc } = {}
  services["a${n}"] = { "startDate": 1, "endDate": 2, "name": "n${n}" }
  val a = services["a${n % 2}"] ?? emptySvc
  val b = services["zz${n}"] ?? emptySvc
  return a["endDate"] + b["endDate"]
print("${run(3)}")
"#;
    // a self tail call in a closure after assigning a captured `var` from a call: both references of the call result
    // (its own and the assignment expression's) are released before the back-edge
    let var_assigned_before_tail_call = r#"import { print } from "std/io"
import { push, length } from "std/array"
import { keys } from "std/object"
import { for } from "std/iter"
type CI = { Int32: { UInt8: Int32[] | Int32 } }
val scan = (o: { Int32: Int32 }, d: Int32): [CI, Int32[]] =>
  val c: CI = {}
  c[d] = {}
  return [c, [d, d]]
val found = (c: CI, b: Int32[]): { Int32: Int32 } =>
  val r: { Int32: Int32 } = {}
  c.keys().for(s => r[s] = b[0])
  return r
val run = (n: Int32): Int32 =>
  var origins: { Int32: Int32 } = {}
  val step = (i: Int32): Int32 =>
    val [kc, ba] = scan(origins, i)
    return if i >= 3 then
      length(origins.keys())
    else
      origins = found(kc, ba)
      step(i + 1)
  return step(0)
print("${run(1)}")
"#;
    let ws = workspace_root();
    for (idx, src) in [record_into_union_map, push_through_map_of_arrays, nullish_default_of_a_record, var_assigned_before_tail_call].iter().enumerate() {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let src_path = ws.join(format!("target/lin_test_{}.lin", id));
        let bin_path = ws.join(format!("target/lin_test_{}", id));
        fs::write(&src_path, src).unwrap();
        let mut cmd = lin_cmd();
        cmd.env("LIN_VERIFY_RC", "exact");
        let compile = cmd
            .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary — run `cargo build -p lin` first");
        let _ = fs::remove_file(&src_path);
        let stderr = String::from_utf8_lossy(&compile.stderr).to_string();
        assert!(compile.status.success(), "case {idx}: the exact verifier rejected it:\n{stderr}");
        let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
        let _ = fs::remove_file(&bin_path);
        assert!(out.status.success(), "case {idx}: binary failed");
    }
}

/// Review of #340 (5): every `IndexSet` carve-out that leaves the source owned (packed record into a boxed slot,
/// raw nullable record into a dynamic slot) is one shared predicate for the lowering, the exact verifier and the
/// insertion pass. Built under the exact verifier and run under ASan with the leak detector.
#[test]
fn test_index_set_source_ownership_carve_outs_share_one_model() {
    let nullable_into_dynamic = r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Rec = { "a": Int32, "s": String }
val mk = (n: Int32): Rec | Null => if n % 2 == 0 then { "a": n, "s": "s${n}" } else null
val run = (n: Int32): Int32 =>
  val arr: AnyVal[] = [1, 2]
  val m: { String: AnyVal } = {}
  val r = mk(n)
  arr[0] = r
  m["k"] = r
  return n
range(0, 200).for(i => run(i))
print("done")
"#;
    let nullable_typed = r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Row = { "a": Int32, "s": String }
val run = (n: Int32): Int32 =>
  val a: { String: Row } = {}
  a["x${n}"] = { "a": n, "s": "s${n}" }
  val res: { String: Row | Null } = {}
  res["k"] = a["x${n}"]
  val arr: (Row | Null)[] = [null, null]
  arr[1] = a["x${n}"]
  arr[0] = a["zz"]
  return n
range(0, 200).for(i => run(i))
print("done")
"#;
    let ws = workspace_root();
    for src in [nullable_into_dynamic, nullable_typed] {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let src_path = ws.join(format!("target/lin_test_{}.lin", id));
        fs::write(&src_path, src).unwrap();
        let mut cmd = lin_cmd();
        cmd.env("LIN_VERIFY_RC", "exact");
        let out = cmd
            .args(["check", src_path.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary");
        let _ = fs::remove_file(&src_path);
        assert!(out.status.success(), "check failed: {}", String::from_utf8_lossy(&out.stderr));
        if let Some(output) = run_asan_case(src, true, true) {
            assert_eq!(output, vec!["done"], "\n{src}");
        }
    }
}

/// Review of #339: an alias box is an owner only when it, or an alias of it, positively reaches a full
/// release, a return or a store, and is never shell-freed. Leak detector on; each case must print
/// the expected lines.
#[test]
fn test_rc_insert_box_ownership_is_a_positive_property() {
    // (1) a phi of a box and a scalar whose result is shell-freed by the caller (`if c then s else 0`)
    let phi = r#"import { print } from "std/io"
val pick = (c: Boolean, n: Int32): String | Int32 =>
  val s = "p${n}"
  return if c then s else 0
val use = (c: Boolean, n: Int32): Int32 =>
  val r = pick(c, n)
  print(r)
  return 0
use(true, 1)
use(false, 2)
use(true, 3)
"#;
    // (2) the identity function over a union parameter, called with a string boxed at the call site, and a
    // box passed to a call whose result is shelled
    let identity = r#"import { print } from "std/io"
val idu = (x: String | Int32): String | Int32 => x
val twice = (x: String | Int32): (String | Int32)[] => [x, x]
val use = (n: Int32): Int32 =>
  val s = "i${n}"
  val a = idu(s)
  val b = twice(s)
  print(a)
  print(b)
  print(s)
  return 0
use(1)
use(2)
"#;
    // (3) a box that is only read (printed through a union parameter), never returned or stored
    let read_only = r#"import { print } from "std/io"
val show = (x: String | Int32): Null =>
  print(x)
val use = (n: Int32): Int32 =>
  val s = "r${n}"
  val xs = ["a${n}", "b"]
  show(s)
  show(xs[0])
  show(n)
  return 0
use(1)
use(2)
"#;
    let cases: [(&str, &[&str]); 3] = [
        (phi, &["p1", "0", "p3"]),
        (identity, &["i1", "[\"i1\", \"i1\"]", "i1", "i2", "[\"i2\", \"i2\"]", "i2"]),
        (read_only, &["r1", "a1", "1", "r2", "a2", "2"]),
    ];
    for (src, want) in cases {
        let want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
        for asan in [false, true] {
            if let Some(output) = run_asan_case(src, asan, asan) {
                assert_eq!(output, want, "asan={asan}\n{src}");
            }
        }
    }
}

/// Stage 9c: the word-count loop over a module-level `var` map (the `micro_map_rmw` shape) and the same read
/// with the variable reassigned by a closure while the old map is still in use. Flag off/on x ASan off/on,
/// leak detector on: every run prints the same lines.
#[test]
fn test_rc_insert_mutable_global_map_reads_across_writes_and_reassignment() {
    let rmw = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { for, range } from "std/iter"
val keys: String[] = []
range(0, 20).for(i =>
  push(keys, "key-${toString(i)}")
)
var m: { String: Int64 } = {}
range(0, 50).for(r =>
  range(0, 20).for(j =>
    val k = keys[j]
    val cur = m[k]
    match cur
      is Int64 => m[k] = cur + 1
      else => m[k] = 1
  )
)
print(toString(m["key-7"]))
"#;
    let reassign = r#"import { print } from "std/io"
import { toString } from "std/string"
var m: { String: Int64 } = { "a": 1 }
val swap = (): Int64 =>
  m = { "a": 5 }
  return 0
val f = (): Int32 =>
  val old = m
  val before = old["a"]
  swap()
  print(toString(before))
  print(toString(old["a"]))
  return 0
f()
"#;
    for (src, want) in [(rmw, vec!["50"]), (reassign, vec!["1", "1"])] {
        for asan in [false, true] {
            if let Some(output) = run_asan_case(src, asan, asan) {
                assert_eq!(output, want, " asan={asan}\n{src}");
            }
        }
    }
}

/// Boxed unions as classes: a union parameter returned / stored / passed on, alias boxes of heap payloads returned and
/// phi'd, owned call results, a union accumulator written from a loop callback.
#[test]
fn test_rc_insert_union_boxes_borrows_phis_and_returns() {
    assert_union_case(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length, push } from "std/array"
import { range, for, map, filter, reduce } from "std/iter"

type V = Int32 | String

val id = (x: V): V => x
val first = (a: V, b: V): V => a
val second = (a: V, b: V): V => b
val mk = (n: Int32): V => if n > 0 then "pos${n}" else n
val pick = (a: V, b: V, c: Boolean): V => if c then a else b
val twice = (x: V): V[] => [x, x]
val three = (n: Int32): V[] =>
  val v = mk(n)
  return [v, v, id(v)]
val boxThenReturn = (s: String): V => s
val boxLater = (s: String): V =>
  val t = "${s}!"
  val v: V = t
  print(t)
  return v
val phiBox = (c: Boolean, s: String): V => if c then s else "lit"
val passBox = (s: String): String => toString(id(s))
val loopAcc = (n: Int32): V =>
  var acc: V = "start"
  range(0, n).for(i => acc = if i % 2 == 0 then first(acc, i) else second(acc, "x${i}"))
  return acc

print(toString(id(mk(3))))
print(toString(pick(mk(1), mk(-1), true)))
print(toString(pick(mk(1), mk(-1), false)))
print(toString(length(twice(mk(2)))))
print(toString(length(three(5))))
print(toString(boxThenReturn("heap${length([1,2])}")))
print(toString(boxLater("abc")))
print(toString(phiBox(true, "q${length([1])}")))
print(toString(phiBox(false, "q")))
print(passBox("zz${length([1,2,3])}"))
print(toString(loopAcc(5)))
print(toString(loopAcc(0)))
"#, &["pos3", "pos1", "-1", "2", "3", "heap2", "abc!", "abc!", "q1", "lit", "zz3", "x3", "start"]);
}

/// Boxed unions as classes: closures returning their union parameters (indirect calls), `reduce` with identity / element /
/// mixed reducers over a union accumulator, captured union `var`s written by closures, partial application, pushes.
#[test]
fn test_rc_insert_union_indirect_calls_combinators_and_closures() {
    assert_union_case(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length, push, sort } from "std/array"
import { range, for, map, filter, reduce } from "std/iter"

type V = Int32 | String

val id = (x: V): V => x
val second = (a: V, b: V): V => b
val first = (a: V, b: V): V => a
val show = (x: V): String => toString(x)
val twiceV = (f: (V) => V, x: V): V => f(f(x))
val applyBoth = (f: (V, V) => V, a: V, b: V): V => f(a, b)
val addOne = (a: V): V => if a == 0 then 1 else a

// closures returning their union params, called indirectly
val viaIndirect = (xs: V[]): V[] =>
  val keep = (x: V): V => x
  return xs.map(keep)

// reduce with identity / element-returning reducers over unions
val reduceIdentity = (xs: V[]): V =>
  val init: V = "init"
  return xs.reduce(init, (acc, x) => acc)
val reduceElem = (xs: V[]): V =>
  val init: V = "init"
  return xs.reduce(init, (acc, x) => x)
val reduceMix = (xs: V[]): V =>
  val init: V = 0
  return xs.reduce(init, (acc, x) => if acc == 0 then x else acc)

// a closure capturing and writing a union var
val capturedWrite = (n: Int32): V =>
  var cur: V = "a"
  val set = (v: V) => cur = v
  range(0, n).for(i => set("s${i}"))
  set(n)
  return cur

// union var used by two closures
val twoClosures = (n: Int32): String =>
  var cur: V = "x"
  val bump = (k: Int32) => cur = "b${k}"
  val read = (): String => toString(cur)
  bump(n)
  return read()

// partial application of a union function
val partial = (n: Int32): V =>
  val f = applyBoth(first,)
  return f("p${n}", 7)

// a union array built from owned and borrowed boxes, read back
val build = (n: Int32): V[] =>
  var out: V[] = []
  range(0, n).for(i => push(out, if i % 2 == 0 then "e${i}" else i))
  push(out, id("tail"))
  return out

val sorted = (xs: String[]): String[] => xs.sort((a, b) => if a < b then -1 else 1)

print(toString(length(viaIndirect(["a", 1, "b"]))))
print(toString(reduceIdentity(["a", 1, "b"])))
print(toString(reduceElem(["a", 1, "b"])))
print(toString(reduceMix([0, "m", 3])))
print(toString(capturedWrite(3)))
print(twoClosures(4))
print(toString(partial(9)))
print(toString(length(build(5))))
print(toString(twiceV(addOne, 0)))
print(toString(twiceV(id, "w${length([1])}")))
print(toString(applyBoth(second, "l", "r${length([1,2])}")))
print(toString(applyBoth(first, "l${length([1,2])}", 2)))
print(show(build(3)[0]))
print(toString(length(sorted(["b", "a"]))))
"#, &["3", "init", "b", "m", "3", "b4", "p9", "6", "1", "w1", "r2", "l2", "e0", "2"]);
}

/// Boxed unions as classes: a mutable union global, a self tail call over union parameters, union record fields, `match`
/// on a union, `find` / `some` / `every` over union arrays, nested combinators with union rows.
#[test]
fn test_rc_insert_union_globals_records_matches_and_tail_calls() {
    assert_union_case(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length, push } from "std/array"
import { range, for, map, filter, reduce, find, some, every } from "std/iter"
import { keys } from "std/object"

type V = Int32 | String
type Rec = { "name": String, "tag": V }

var gv: V = "g0"
var gcount = 0

val setG = (v: V) =>
  gv = v
  gcount = gcount + 1
val getG = (): V => gv

// self tail call with union params, swap + pass through + replace
val mkS = (n: Int32): V => if n > 100 then n else "t${n}"
val tc = (a: V, b: V, n: Int32): V =>
  return if n == 0 then a
  else if n % 3 == 0 then tc(b, a, n - 1)
  else if n % 3 == 1 then tc(a, mkS(n), n - 1)
  else tc(a, b, n - 1)

val mkRec = (s: String, v: V): Rec => { "name": s, "tag": v }
val recTag = (r: Rec): V => r["tag"]

val classify = (v: V): String =>
  return match v
    is String => "str:${v}"
    is Int32 => "int"

val firstOf = (xs: V[]): V => xs[0]
val lastOf = (xs: V[]): V => xs[length(xs) - 1]

val sameTwice = (x: V, y: String): String => "${toString(x)}${toString(x)}${y}"

val findS = (xs: V[]): V | Null => find(xs, x => x == "needle")
val anyInt = (xs: V[]): Boolean => some(xs, x => x == 7)
val allStr = (xs: V[]): Boolean => every(xs, x => x != 0)

val nested = (n: Int32): Int32 =>
  var total = 0
  range(0, n).for(i =>
    val row: V[] = [i, "r${i}", i]
    total = total + length(row) + length(map(row, x => x))
  )
  return total

val mapOfV = (n: Int32): Boolean =>
  val m: { String: V } = { "a": "x${n}", "b": n }
  return m["a"] == null

setG("set1")
setG(5)
print(toString(getG()))
setG("heap${length([1,2,3])}")
print(toString(getG()))
print(toString(gcount))
print(toString(tc("A", 2, 7)))
print(toString(tc("A${length([1])}", "B", 10)))
print(toString(recTag(mkRec("n", "tg${length([1])}"))))
print(toString(recTag(mkRec("n", 4))))
print(classify("z"))
print(classify(3))
print(toString(firstOf(["q", 1])))
print(toString(lastOf(["q", 1, "end${length([1])}"])))
print(sameTwice("rep${length([1])}", "!"))
print(toString(findS(["a", "needle", 3])))
print(toString(anyInt(["a", 7])))
print(toString(allStr(["a", 7])))
print(toString(nested(4)))
print(toString(length(keys({ "a": 1, "b": 2 }))))
"#, &["5", "heap3", "3", "t4", "t4", "tg1", "4", "str:z", "int", "q", "end1", "rep1rep1!", "needle", "true", "true", "24", "2"]);
}

/// Boxed unions as classes: a `reduce` over an empty-array seed boxes the accumulator; the unboxed result is an alias of
/// the box's payload that is stored in an immutable global (a class the pass leaves to the lowerer), so the accumulator
/// box must stay with the lowerer too (it used to be released before the alias's last use).
#[test]
fn test_rc_insert_union_unbox_alias_of_an_untaken_result_keeps_the_box() {
    assert_union_case(r#"import { print } from "std/io"
import { reduce } from "std/iter"
import { push, length } from "std/array"
val nums = ["a", "b", "b"]
val out = nums.reduce([], (acc: String[], x) =>
  acc.push("${x}!")
  return acc
)
print(out)
val ints = [1, 2, 3].reduce([], (acc: Int64[], x) =>
  acc.push(x * 2)
  return acc
)
print(length(ints))
print(ints[2])
"#, &["[\"a!\", \"b!\", \"b!\"]", "3", "6"]);
}

/// Boxed unions as classes in self-tail-calling functions: swapped parameters, a parameter passed through then
/// replaced, an alias box of a fresh string as an argument, scalar boxes and
/// owned call results as arguments, a read-and-pass-on loop. Differential against the default build under ASan + leaks.
#[test]
fn test_rc_insert_union_tail_calls() {
    assert_union_case(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

type V = Int32 | String

val mk = (n: Int32): V => if n > 100 then n else "m${n}"

// swap two union params
val swap = (a: V, b: V, n: Int32): V =>
  return if n == 0 then a else swap(b, a, n - 1)

// pass one through, replace the other with an alias box of a fresh string
val replB = (a: V, b: V, n: Int32): V =>
  return if n == 0 then b else replB(a, "t${n}", n - 1)

// pass through then replace later
val late = (a: V, n: Int32): V =>
  return if n == 0 then a
  else if n == 1 then late("x${length([n])}", n - 1)
  else late(a, n - 1)

// scalar boxes and owned call results as arguments
val mix = (a: V, b: V, n: Int32): V =>
  return if n == 0 then b
  else if n % 3 == 0 then mix(mk(n), a, n - 1)
  else if n % 3 == 1 then mix(a, n, n - 1)
  else mix(b, mk(200 + n), n - 1)

// union param used by a read and then passed on
val reads = (a: V, acc: Int32, n: Int32): Int32 =>
  return if n == 0 then acc
  else reads(if a == "q" then "r" else "q", acc + (if a == "q" then 1 else 2), n - 1)

print(toString(swap("A", mk(3), 5)))
print(toString(swap("A", mk(3), 4)))
print(toString(replB("keep", "init", 6)))
print(toString(late("start", 4)))
print(toString(mix("a", "b", 7)))
print(toString(reads("q", 0, 5)))
"#, &["m3", "A", "t1", "x1", "1", "7"]);
}

/// The same alias box passed to two tail-call slots: the loop-back used to double-free / hang under the lowerer's hand-placed RC; run with the exact
/// verifier, ASan and the leak detector.
#[test]
fn test_rc_insert_union_tail_call_same_alias_box_in_two_slots() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"

type V = Int32 | String

// the same alias box passed to two slots
val dup = (a: V, b: V, n: Int32): V =>
  return if n == 0 then b
  else
    val s: V = "d${n}"
    dup(s, s, n - 1)

print(toString(dup("p", "q", 3)))
print(toString(dup("p", "q", 0)))
"#;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["d1", "q"]);
    }
    assert_eq!(run_asan_case(src, false, false).expect("build"), vec!["d1", "q"]);
}

/// Union `var` cells and a mutable union global: a cell read before and after a write through a closure, a read in a
/// loop that overwrites the cell, a value read from the cell and stored after the cell is overwritten, a global read
/// across a call that assigns it, and two closures sharing a cell.
#[test]
fn test_rc_insert_union_cells_and_mutable_globals() {
    assert_union_case(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length, push } from "std/array"
import { range, for, map } from "std/iter"

type V = Int32 | String

var gv: V = "g0"
val setG = (v: V) => gv = v
val getG = (): V => gv
val mk = (n: Int32): V => if n % 2 == 0 then "s${n}" else n

// read a union cell, write it (through a closure), then use the value read before the write
val readThenWrite = (n: Int32): String =>
  var cur: V = "start"
  val bump = (k: Int32) => cur = mk(k)
  val before = cur
  bump(n)
  val after = cur
  return "${toString(before)}|${toString(after)}"

// a union var read in a loop body, compared, and overwritten by the loop
val loopCell = (n: Int32): V =>
  var cur: V = "init"
  range(0, n).for(i =>
    if cur == "init" then cur = mk(i + 1)
    else cur = mk(i)
  )
  return cur

// the value read from the cell escapes (returned / stored in an array) after the cell is overwritten
val escapes = (n: Int32): V[] =>
  var cur: V = mk(n)
  var out: V[] = []
  range(0, 3).for(i =>
    push(out, cur)
    cur = mk(n + i + 1)
  )
  push(out, cur)
  return out

// mutable global union read across a call that assigns it
val globalAcross = (n: Int32): String =>
  setG(mk(n))
  val seen = getG()
  setG(mk(n + 1))
  return "${toString(seen)}|${toString(getG())}"

// two closures sharing a union cell, one reads and returns, one writes
val shared = (n: Int32): V =>
  var cur: V = "a"
  val w = (v: V) => cur = v
  val r = (): V => cur
  w("w${n}")
  val x = r()
  w(n)
  return x

print(readThenWrite(3))
print(readThenWrite(4))
print(toString(loopCell(4)))
print(toString(length(escapes(2))))
print(toString(escapes(2)[0]))
print(toString(escapes(2)[3]))
print(globalAcross(5))
print(toString(shared(7)))
"#, &["start|3", "start|s4", "3", "4", "s2", "5", "5|s6", "w7"]);
}

/// Review of #358: a union cell read that is RETURNED (directly, through a narrowing `match` arm, through a phi, or inside an
/// array) must not take its clone after the scope-exit `FreeCell` released the cell's box. Differential under ASan + leaks.
#[test]
fn test_rc_insert_union_cell_read_returned_after_the_cell_is_freed() {
    assert_union_case(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

type V = Int32 | String

val mk = (n: Int32): V => if n % 2 == 0 then "s${n}" else n

// the cell's value is the function's result: read, then the cell is freed at scope exit
val retCell = (n: Int32): V =>
  var cur: V = mk(n)
  val w = (v: V) => cur = v
  w(mk(n + 1))
  return cur

// the same through a narrowing match (the arm returns the narrowed alias of the read)
val retNarrow = (n: Int32): V =>
  var cur: V = mk(n)
  val w = (v: V) => cur = v
  w(mk(n + 2))
  return match cur
    is String => cur
    else => cur

// the read feeds a phi that is returned
val retPhi = (n: Int32): V =>
  var cur: V = mk(n)
  val w = (v: V) => cur = v
  w(mk(n + 3))
  return if n > 2 then cur else mk(n)

// the read is stored into an array that escapes, then the cell goes away
val retArr = (n: Int32): V[] =>
  var cur: V = mk(n)
  val w = (v: V) => cur = v
  w(mk(n + 1))
  return [cur, cur]

// a loop overwrites the cell; the last read is returned
val retLoop = (n: Int32): V =>
  var cur: V = "init"
  range(0, n).for(i => cur = mk(i))
  return cur

print(toString(retCell(4)))
print(toString(retCell(5)))
print(toString(retNarrow(4)))
print(toString(retNarrow(5)))
print(toString(retPhi(4)))
print(toString(retPhi(1)))
print(toString(retArr(2)[1]))
print(toString(retLoop(5)))
"#, &["5", "s6", "s6", "7", "7", "1", "3", "s4"]);
}

/// #354: a generic wrapper `{ "v": T }` instantiated with a packed record: the read of `w["v"]` projects a fresh +1 sealed struct out of the boxed map field. ASan with the leak detector (reps = 1: one leaked record is a failure).
#[test]
fn test_leak_generic_wrapper_of_a_record_is_released() {
    const SRC: &str = r#"import { print, args } from "std/io"
import { length } from "std/array"
import { range, for } from "std/iter"

type P = { "x": Int32, "name": String }
val wrap = <T>(x: T): { "v": T } => { "v": x }

val body = (i: Int32): Null =>
  val v0: P = { "x": 1, "name": "p" }
  val w = wrap(v0)
  val v1: P = w["v"]
  null

val reps = if length(args()) == 0 then 1 else length(args()[0])
range(0, reps).for(i => body(i))
"#;
    if let Some(out) = run_asan_case(SRC, true, true) {
        let _ = out;
    }
}

/// #355: `match v0 else => v0` over a `P | Null` re-reads the scrutinee with its own owning retain, which the match result must own. ASan with the leak detector (reps = 1: one leaked record is a failure).
#[test]
fn test_leak_catch_all_match_over_nullable_record_is_released() {
    const SRC: &str = r#"import { print, args } from "std/io"
import { length } from "std/array"
import { range, for } from "std/iter"

type P = { "x": Int32, "name": String }

val body = (i: Int32): Null =>
  val v0: P | Null = { "x": 2, "name": "q" }
  val v1: P | Null = match v0
    else => v0
  null

val reps = if length(args()) == 0 then 1 else length(args()[0])
range(0, reps).for(i => body(i))
"#;
    if let Some(out) = run_asan_case(SRC, true, true) {
        let _ = out;
    }
}

/// #348: `get<T, D>` over a map of records (the second `m[key]` read is boxed into the `T | D` result by the retaining `lin_box_record`). ASan with the leak detector (reps = 1: one leaked record is a failure).
#[test]
fn test_leak_object_get_with_a_present_record_is_released() {
    const SRC: &str = r#"import { print, args } from "std/io"
import { length } from "std/array"
import { range, for } from "std/iter"
import { get } from "std/object"

type P = { "x": Int32, "name": String }

val o: { String: P } = { "a": { "x": 1, "name": "a" } }
val reps = if length(args()) == 0 then 1 else length(args()[0])
range(0, reps).for(i =>
  val r = get(o, "a", 5)
  null
)
"#;
    if let Some(out) = run_asan_case(SRC, true, true) {
        let _ = out;
    }
}

/// #349: `map` over an array of closures . ASan with the leak detector (reps = 1: one leaked record is a failure).
#[test]
fn test_leak_map_over_an_array_of_closures_is_released_with_the_pass() {
    const SRC: &str = r#"import { print, args } from "std/io"
import { length } from "std/array"
import { map, filter, range, for } from "std/iter"

val body = (i: Int32): Null =>
  val k = 3 + i
  val f = (p: Int32) => p + k
  val fs = [1, 2].map(j => f)
  null

val reps = if length(args()) == 0 then 1 else length(args()[0])
range(0, reps).for(i => body(i))
"#;
    if let Some(out) = run_asan_case(SRC, true, true) {
        let _ = out;
    }
}

/// #370: an `Error` (a sealed record) boxed into the `Int32 | Error` result of an `if`: the box owns its own +1 (`lin_box_record` retains), the branch's own reference is released with the branch. ASan with the leak detector.
#[test]
fn test_leak_error_returned_through_int_or_error_is_released() {
    const SRC: &str = r#"import { args } from "std/io"
import { length } from "std/array"
import { range, for } from "std/iter"
import { error } from "std/object"

val safeDiv = (a: Int32, b: Int32): Int32 | Error =>
  return if b == 0 then error("div0") else a / b

val body = (i: Int32): Null =>
  val r = safeDiv(100, 0)
  null

val reps = if length(args()) == 0 then 1 else length(args()[0])
range(0, reps).for(i => body(i))
"#;
    let _ = run_asan_case(SRC, true, true);
}

/// #368: `([a, b]: [P, P])`: the sealed-record elements of a boxed tuple are projected into fresh +1 structs the bindings own. ASan with the leak detector.
#[test]
fn test_leak_tuple_destructuring_parameter_of_records_is_released() {
    const SRC: &str = r#"import { print, args } from "std/io"
import { length } from "std/array"
import { range, for } from "std/iter"

type P = { "x": Int32, "name": String }

val swap = ([a, b]: [P, P]): [P, P] => [b, a]

val body = (i: Int32): Null =>
  val p1: P = { "x": 1, "name": "a" }
  val p2: P = { "x": 2, "name": "b" }
  val r = swap([p1, p2])
  null

val reps = if length(args()) == 0 then 1 else length(args()[0])
range(0, reps).for(i => body(i))
"#;
    let _ = run_asan_case(SRC, true, true);
}

/// Review of #358: `w["v"]["x"]` with `w: { "v": T }` and `T = P | Null`: the inner read is a raw nullable struct (#371), so the chained read takes the null-guarded offset path and is not registered a second time as a box (a double release / use after free). ASan with the leak detector.
#[test]
fn test_leak_chained_read_through_an_open_record_nullable_field() {
    const SRC: &str = r#"import { print, args } from "std/io"
import { length } from "std/array"
import { range, for } from "std/iter"

type P = { "x": Int32, "name": String }
val wrap = <T>(x: T): { "v": T } => { "v": x }

val body = (i: Int32): Null =>
  val v0: P | Null = { "x": 2, "name": "q" }
  val w = wrap(v0)
  val x = w["v"]["x"]
  null

val reps = if length(args()) == 0 then 1 else length(args()[0])
range(0, reps).for(i => body(i))
"#;
    let _ = run_asan_case(SRC, true, true);
}

/// Review of #358: an open-record `P | Null` field read through a literal-union key (`k: "a" | "b"`) projects a fresh +1 like a `String` key; the lowering and the exact model agree on the key set (one record leaked per call). ASan with the leak detector.
#[test]
fn test_leak_open_record_nullable_field_read_with_a_literal_union_key() {
    const SRC: &str = r#"import { print, args } from "std/io"
import { length } from "std/array"
import { range, for } from "std/iter"

type P = { "x": Int32, "name": String }
type K = "a" | "b"
val wrap = <T>(x: T): { "a": T, "b": T } => { "a": x, "b": x }

val body = (i: Int32): Null =>
  val v0: P | Null = { "x": 2, "name": "q" }
  val w = wrap(v0)
  val k: K = "a"
  val r = w[k]
  null

val reps = if length(args()) == 0 then 1 else length(args()[0])
range(0, reps).for(i => body(i))
"#;
    let _ = run_asan_case(SRC, true, true);
}

/// #377: the same shapes under the exact ownership verifier and the leak detector.
#[test]
fn test_nullable_record_same_value_on_both_arms_of_null_join_exact_and_leaks() {
    let src = r#"import { print } from "std/io"
type P = { "x": Int32, "name": String }
val viaMatch = (): Null =>
  val u: P | Null = { "x": 3, "name": "r" }
  val v: P | Null = match u
    is Null => u
    else => u
  print(v["x"])
  null
viaMatch()
"#;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["3".to_string()]);
    }
}

/// #395: a union-receiver read with a dynamic (literal-union or `String`) key bound to an `Addr | Null` is a fresh +1 box on
/// every arm; the lowerer used to treat a literal-union key as a borrow, clone the box and leak the original per read.
#[test]
fn test_union_receiver_dynamic_key_nullable_record_no_leak() {
    let src = r#"import { print } from "std/io"
import { range, for } from "std/iter"
type Addr = { "street": String }
type NP = { "name": String, "addr": Addr | Null }
type Err = { "error": String }
val lit = (person: NP | Err, k: "addr" | "name"): Null =>
  val a: Addr | Null = person[k]
  match a
    is Null => print("null")
    else => print(a["street"])
  null
val dyn = (person: NP | Err, k: String): Null =>
  val a: Addr | Null = person[k]
  match a
    is Null => print("null")
    else => print(a["street"])
  null
val p: NP | Err = { "name": "n", "addr": { "street": "s1" } }
val e: NP | Err = { "error": "e" }
range(0, 3).for(i => lit(p, "addr"))
range(0, 3).for(i => dyn(p, "addr"))
lit(e, "addr")
dyn(e, "addr")
"#;
    let want: Vec<String> = ["s1", "s1", "s1", "s1", "s1", "s1", "null", "null"].iter().map(|s| s.to_string()).collect();
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

/// A self-tail-calling function with function-typed parameters is taken by the insertion pass: the entry reference
/// (owned by the callee) is dropped by the back edge or the loop exit (`tco_entry_owned`). Pass-through, swapped,
/// freshly built, returned and early-returned callbacks; exact verifier, ASan and the leak detector.
#[test]
fn test_rc_insert_tail_call_with_function_parameters() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
type F = (Int32) => Int32
val passThrough = (f: F, n: Int32, acc: Int32): Int32 =>
  return if n == 0 then acc else passThrough(f, n - 1, acc + f(n))
val swap = (f: F, g: F, n: Int32, acc: Int32): Int32 =>
  return if n == 0 then acc + f(100) else swap(g, f, n - 1, acc + f(n))
val fresh = (f: F, n: Int32, acc: Int32): Int32 =>
  return if n == 0 then f(acc) else fresh(x => f(x) + n, n - 1, acc + 1)
val giveBack = (f: F, n: Int32): F =>
  return if n == 0 then f else giveBack(f, n - 1)
val early = (f: F, n: Int32): Int32 =>
  return if n < 0 then f(0) else if n == 0 then 7 else early(f, n - 1)
val k = 3
print(toString(passThrough(x => x * k, 10, 0)))
print(toString(swap(x => x + 1, x => x * 2, 5, 0)))
print(toString(fresh(x => x, 4, 0)))
print(toString(giveBack(x => x + k, 3)(1)))
print(toString(early(x => x, 4)))
print(toString(early(x => x + 1, -1)))
"#;
    let want: Vec<String> = ["165", "224", "14", "4", "7", "1"].iter().map(|s| s.to_string()).collect();
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, asan) {
            assert_eq!(out, want, "asan={asan}");
        }
    }
}

/// Stage 9j: the concurrency intrinsics (`async`, `await`, `timeout`, `shared`, `get`, `withLock`, `request`) and
/// `lin_string_from_utf8` are audited to return a fresh box, so they no longer make every indirect call in a program
/// that uses them an unknown. Exact verifier + ASan (the leak detector is off: the thread runtime itself leaves
/// per-thread allocations that are identical on master).
#[test]
fn test_rc_insert_concurrency_intrinsic_results_are_fresh() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await, shared, get, withLock, worker, request, close, timeout } from "std/async"
import { push, length } from "std/array"
import { for, range } from "std/iter"
val body = (i: Int32): Int32 =>
  val p = async(() => i * 2)
  val r = await(timeout(p, 1000))
  val s = shared([i, i + 1])
  val g = get(s)
  val n = withLock(s, a => length(a))
  val w = worker((m: String): String => m, () => null)
  val e = request(w, "x")
  close(w)
  return match r
    is Int32 => r + length(g) + n
    else => 0
var total = 0
range(0, 6).for(i => total = total + body(i))
print(toString(total))
"#;
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, false) {
            assert_eq!(out, vec!["54".to_string()], "asan={asan}");
        }
    }
}

// ADR-010: a narrowed `Int32` read at a literal union (`n is Port => n` with `Port = 80000 | 90000`)
// boxes the integer into a fresh shell (only small integers come from the immortal cache). The
// box is owned by the read, so it moves into the result instead of being cloned and orphaned
// (the old shape, `lin_tagged_clone` of an unfreed box, leaked 16 B per call).
#[test]
fn test_narrowed_int_literal_union_read_does_not_leak_box() {
    let src = r#"
import { print } from "std/io"
import { range, for } from "std/iter"
type Port = 80000 | 90000
val f = (n: Int32): Port | Null => if n is Port then n else null
var hits = 0
range(0, 1000).for(i =>
  if f(80000 + (i % 3) * 10000) != null then hits = hits + 1
)
print(hits)
"#;
    assert_eq!(run(src), vec!["667"]);
    let ll = build_ir(src);
    let start = ll.find("define internal ptr @f(").expect("missing f");
    let body = &ll[start..];
    let body = &body[..body.find("\n}").map(|e| e + 2).unwrap_or(body.len())];
    assert!(!body.contains("lin_tagged_clone"), "the narrowed read's box must move, not be cloned:\n{body}");
}

/// Stage 9l: the generic array functions (`slice`, `unique`, `append`, `prepend`, `sort`) unbox a fresh runtime box
/// whose shell the lowerer frees alone (the payload's reference moves to the result). The result is now a view of the
/// box, which the pass keeps alive to its last use and then releases in full, so the class is taken. Exact verifier,
/// ASan and the leak detector.
#[test]
fn test_rc_insert_unbox_of_a_shell_freed_box_is_a_view_of_the_box() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { slice, unique, append, prepend, sort, length } from "std/array"
import { for, range } from "std/iter"
val body = (i: Int32): Int32 =>
  val xs = [i + 3, i, i + 3, i + 1]
  val a = slice(xs, 1, 3)
  val b = unique(xs)
  val c = append(xs, 9)
  val d = prepend(xs, 8)
  val e = sort(xs, (p: Int32, q: Int32): Int32 => p - q)
  return length(a) + length(b) + length(c) + length(d) + length(e)
var total = 0
range(0, 50).for(i => total = total + body(i))
print(toString(total))
"#;
    let want: Vec<String> = ["950"].iter().map(|s| s.to_string()).collect();
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, asan) {
            assert_eq!(out, want, "asan={asan}");
        }
    }
}

/// Stage 9m: a module-level `val` takes over the reference it is given (codegen is a plain store; the entry scope
/// outlives the program, so it is never released), so the store is a CONSUME for the insertion pass. Top-level
/// strings, arrays, records and a union, read by functions, closures and the entry code itself; exact verifier, ASan
/// and the leak detector.
#[test]
fn test_rc_insert_module_level_vals_take_over_the_reference_they_are_given() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length, push } from "std/array"
import { for, range } from "std/iter"
type P = { "x": Int32, "name": String }
type V = Int32 | String
val base = "b${length([1, 2])}"
val xs = [3, 4, 5]
val p: P = { "x": 7, "name": "p${length(xs)}" }
val v: V = "v${length(xs)}"
val ys = xs
val pick = (n: Int32): String => "${base}${xs[n]}${p["name"]}${toString(v)}${length(ys)}"
val total = (n: Int32): Int32 => length(xs) + p["x"] + n
var acc = 0
range(0, 3).for(i => acc = acc + total(i))
print(pick(1))
print(toString(acc))
print(base)
"#;
    let want: Vec<String> = ["b24p3v33", "33", "b2"].iter().map(|s| s.to_string()).collect();
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, asan) {
            assert_eq!(out, want, "asan={asan}");
        }
    }
}

#[test]
fn test_iterator_union_narrow_rebox_and_borrow_are_clean_under_asan() {
    // An `Iterator` (lin_range's flat array or a lin_iter LinArray*) boxes as TAG_ARRAY without taking a
    // reference, so unboxing a union narrowed to `Iterator` must hand back the payload pointer (not the
    // box), the borrowed-box shell must be freed, and re-boxing must not nest a box in an array. Covers
    // returned, stored and borrowed boxes under ASan + LSan.
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, iter, map } from "std/iter"
import { push, length } from "std/array"

val count = (it: Iterator): Int32 =>
  var n = 0
  it.for(x => n = n + 1)
  return n

val viaUnion = (src: Int32[] | Iterator): Int32 =>
  return if src is Iterator then count(src) else 0

// narrow to Iterator, then re-box into a union (returned) and use it
val rebox = (src: Int32[] | Iterator): Int32[] | Iterator =>
  return if src is Iterator then src else src

val gen = (n: Int32): Iterator => iter(() => 0, (s: Int32) => s < n, (s: Int32) => s + 1, (s: Int32) => s * 2)

// AnyVal consumer: borrowed
val anyLen = (v: AnyVal): Int32 => 1

// stored into a container of unions
val store = (n: Int32): Int32 =>
  val box: (Int32[] | Iterator)[] = []
  box.push(gen(n))
  box.push(range(0, n))
  var t = 0
  box.for(u => t = t + viaUnion(u))
  return t

var total = 0
range(0, 50).for(i =>
  total = total + viaUnion(rebox(gen(i % 7)))
  total = total + viaUnion(rebox(range(0, i % 5)))
  total = total + anyLen(gen(3))
  total = total + anyLen(range(0, 4))
  total = total + store(i % 6)
)
print(toString(total))
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, vec!["589"]);
        }
    }
}

/// #460: `entries(...)` over a typed map walks the slots with `lin_map_raw_key_at`/`lin_map_raw_value_at`; the pair
/// takes each box's payload, so the two 16-byte box shells must be freed (they leaked per iteration). Covers the
/// closure, destructured, named-function and integer-key callbacks plus `keys`/`values`/`entries()`/`mapValues`.
#[test]
fn test_typed_map_entries_callbacks_free_raw_box_shells() {
    let src = r#"import { print } from "std/io"
import { entries, keys, values, mapValues } from "std/object"
import { push, length } from "std/array"
val m: { String: String } = { "a": "1", "b": "2" }
val im: { UInt8: Int32 } = { 1: 10, 2: 20 }
val seen: String[] = []
m.entries(kv => seen.push("${kv[0]}=${kv[1]}"))
m.entries(([k, v]) => seen.push("${k}:${v}"))
val show = (kv: [String, String]): Null => seen.push("${kv[0]}/${kv[1]}")
m.entries(show)
var total = 0
im.entries(kv => total = total + kv[1])
im.entries(([k, v]) => total = total + v)
print(seen)
print("${total}")
print(m.keys())
print(m.values())
print(im.keys())
print(im.values())
print(m.entries())
print(m.mapValues(v => v))
"#;
    let expected = vec![
        r#"["a=1", "b=2", "a:1", "b:2", "a/1", "b/2"]"#,
        "60",
        r#"["a", "b"]"#,
        r#"["1", "2"]"#,
        "[1, 2]",
        "[10, 20]",
        r#"[["a", "1"], ["b", "2"]]"#,
        r#"{"a": "1", "b": "2"}"#,
    ];
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, expected);
        }
    }
}

#[test]
fn test_sealed_record_array_conversions_are_clean_under_asan() {
    // Packed sealed-record arrays crossing to and from their boxed-element form (`SealedArrayBox`):
    // reverse / partition / chunk / concat / slice build new arrays or pass the same one through. The
    // ownership pass models these conversions (a fresh +1, or a pinned alias for an `AnyVal[]` target) and
    // the exact verifier follows them; ASan + LSan catch a leak or double free.
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, reduce, concat } from "std/iter"
import { push, length, reverse, partition, chunk, slice } from "std/array"

type Pt = { "x": Int32, "y": Int32 }

val mk = (n: Int32): Pt[] =>
  var a: Pt[] = []
  range(0, n).for(i => a.push({ "x": i, "y": i * 2 }))
  return a

val store = (i: Int32): Int32 =>
  val ps = mk(i % 5 + 1)
  val r = reverse(ps)
  val parts = partition(ps, (p: Pt, k: Int32) => p["x"] % 2 == 0)
  val chunks = chunk(ps, 2)
  val both = concat(ps, r)
  val sl = slice(both, 0, 2)
  val kept: Pt[][] = []
  kept.push(ps)
  kept.push(r)
  return length(r) + length(parts[0]) + length(parts[1]) + length(chunks) + length(both) + length(sl) + length(kept) + r.reduce(0, (s: Int32, p: Pt, k: Int32) => s + p["y"])
var t = 0
range(0, 40).for(i => t = t + store(i))
print(toString(t))
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, vec!["1032"]);
        }
    }
}

/// #453: the same spread-literal repro under ASan's leak detector. The leak-count variant
/// (`test_a_sum_literal_that_falls_back_to_a_boxed_object_does_not_leak_its_children`) skips when the counting runtime is
/// not built, which CI only builds AFTER the workspace test step; CI's ASan leg builds the ASan runtime first and runs this.
#[test]
fn test_a_spread_sum_literal_return_is_leak_free_under_asan() {
    let src = r#"import { range, for } from "std/iter"
import { print } from "std/io"

type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Ex = Num | Neg
val t: Ex = { "k": "num", "v": 3 }
val base: Neg = { "k": "neg", "x": t }
val mk = (e: Ex): Ex => { ...base, "x": e }
var total = 0
range(0, 100).for(i =>
  val r = mk(t)
  match r
    is Num => total = total + 0
    else => total = total + 1
)
print("${total}")
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, vec!["100"]);
        }
    }
}

/// #459: a sealed record read through a runtime key returns a fresh +1 box (codegen clones the slot of the
/// materialised map). The exact ownership verifier must model it as owned, and the box must not leak. Every key is a
/// genuine runtime value (a parameter or a `var`), so each read stays an `Index` through to codegen
/// (`LIN_DUMP_FINAL_IR=read` shows `Index` for them); a union-result read and a concrete-result read are both covered.
#[test]
fn test_sealed_dynamic_key_index_is_owned_under_exact_and_asan() {
    let src = r#"import { range, for } from "std/iter"
import { print } from "std/io"
type Person = { "name": String, "age": Int32 }
val wide = { "name": "Doris", "age": 70, "wisdom": true }
val p: Person = wide
val read = (r: Person, k: String): AnyVal => r[k]
type Tag = { "a": String, "b": String }
val tag: Tag = { "a": "x", "b": "y" }
val readTag = (r: Tag, k: String): String | Null => r[k]
var key = "name"
var missing = "wisdom"
print(read(p, key))
print(if read(p, missing) == null then "dyn-absent" else "dyn-present")
print(readTag(tag, "b"))
print(readTag(tag, key))
var n = 0
range(0, 20).for(i => n = n + (if read(p, "age") == 70 then 1 else 0))
print("${n}")
"#;
    let expected = vec!["Doris", "dyn-absent", "y", "null", "20"];
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, expected);
        }
    }
}

/// #472: a function returning `AnyVal` whose match arms are object literals of different shapes coerced into a boxed
/// union result leaked the arm's raw record (the retaining boxer takes its own reference, so the arm must release its own).
/// Also covers an arm that returns an existing record (borrowed, must not be freed) alongside the literal arms.
#[test]
fn test_anyval_match_with_object_literal_arms_does_not_leak() {
    let Some(out) = run_asan_case(r#"import { print } from "std/io"
type P = { "x": Int32 }
type T2 = { "kind": "a", "v": Int32 } | { "kind": "b", "s": String } | Null
val g = (n: Int32, r: P): AnyVal =>
  return match n
    is 1 => r
    is 2 => { "x": n }
    else => { "y": "s" }
val h = (p: T2): AnyVal =>
  return match p
    is Null => { "x": p }
    else => { "x": 1 }
val base: P = { "x": 7 }
print(g(1, base))
print(g(2, base))
print(g(3, base))
print(g(1, base))
print(h(null))
print(h({ "kind": "a", "v": 1 }))
print(base)
"#, true, true) else { return };
    assert_eq!(out, vec![r#"{"x": 7}"#, r#"{"x": 2}"#, r#"{"y": "s"}"#, r#"{"x": 7}"#, r#"{"x": null}"#, r#"{"x": 1}"#, r#"{"x": 7}"#]);
}

// #484: the (since removed) runtime literal-intern table was a thread-local map that was dropped at thread exit, which
// orphaned the immortal strings it held; LeakSanitizer reported the field-name keys that
// `pack_named_payload_from_map` interns at run time (pushing a record into a recursive-alias array).
#[test]
fn test_runtime_interned_field_names_do_not_leak_under_asan() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"

type L = { "v": Int32, "next": L | Null }

val main = (): Null =>
  val r: L = { "v": 1, "next": null }
  var ls: L[] = []
  push(ls, r)
  print(toString(ls))
  null
main()
"#;
    let expected = vec!["[{\"v\": 1, \"next\": null}]"];
    assert_eq!(run(src), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

// #492 / ADR-021: EXACT sources still fill missing optional fields with null: a record literal
// (empty or not, as an argument, a default, or an annotated binding) and a sealed record (a
// literal-typed `val`, a named record type), which holds exactly its type's fields.
#[test]
fn test_exact_records_fill_missing_optional_fields() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Opt = { "a": Int32 | Null, "b": Int32 }
type Only = { "b": Int32 }
val f = (m: { "a": Int32 | Null, "b": Int32 }): Int32 => (m["a"] ?? 100) + m["b"]
val g = (m: Opt = { "b": 5 }): Int32 => (m["a"] ?? 100) + m["b"]
val k = (m: { "a": Int32 | Null } = {}): Int32 => m["a"] ?? 7
print(toString(f({ "b": 1 })))
val o = { "b": 2 }
print(toString(f(o)))
print(toString(g(o)))
print(toString(g()))
print(toString(k()))
print(toString(k({})))
val p: Opt = { "b": 3 }
print(toString(f(p)))
val q: Only = { "a": "wide", "b": 4 }
print(toString(f(q)))
"#);
    assert_eq!(out, vec!["101", "102", "102", "105", "7", "7", "103", "104"]);
}

/// #488: the materialised box behind `x is R` over a raw sum value is released (no per-call leak).
#[test]
fn test_is_expression_over_a_sum_value_does_not_leak_per_call() {
    let prog = |n: u32| format!(r#"import {{ range, for }} from "std/iter"
type Pass = {{ "type": "pass" }}
type Fail = {{ "type": "fail", "message": String, "expected": AnyVal }}
type A = Pass | Fail
type TP = {{ "type": "pass", "name": String }}
type TF = {{ "type": "fail", "name": String, "failures": A[] }}
type R = TP | TF
val mk = (i: Int32): R =>
  return if i > 1000000 then {{ "type": "pass", "name": "x" }} else {{ "type": "fail", "name": "y", "failures": [{{ "type": "fail", "message": "m", "expected": null }}] }}
range(0, {n}).for(i =>
  val r = mk(i)
  val b = r is TF
  return b
)
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "is488_a"),
        live_allocs_with_leak_runtime(&prog(240), "is488_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

// #481 review: a NESTED narrower child (`{ v, next: { v, next: null } }`) stored into a record field typed
// `L`, a `T | Null` field, a `T | Null` binding, a call argument and a field READ returning `L | Null`
// must be re-projected child-and-all (heap overflow / `{}` before), with each reprojection owning exactly
// one reference (the field-read case leaked one struct per call). Looped so a leak shows under ASan.
#[test]
fn test_nested_narrower_child_is_reprojected_and_owned() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

type L = { "v": Int32, "next": L | Null }
type W = { "w": L, "tag": String }
type M = { "m": L | Null, "tag": String }

val takeN = (a: L | Null): String => toString(a)
val getN = (o: { "v": Int32, "next": { "v": Int32, "next": Null } }): L | Null => o["next"]
val getL = (o: { "v": Int32, "next": { "v": Int32, "next": Null } }): L => o

val build = (j: Int32): String =>
  val inner = { "v": j, "next": null }
  val outer = { "v": 1, "next": inner }
  val w: W = { "w": outer, "tag": "t" }
  val m: M = { "m": inner, "tag": "t" }
  val m2: M = { "m": outer, "tag": "u" }
  val n: L | Null = inner
  return "${toString(w)} ${toString(m)} ${toString(m2)} ${takeN(inner)} ${takeN(n)} ${toString(getN(outer))} ${toString(getL(outer))}"

val main = (): Null =>
  print(build(3))
  range(0, 500).for(j =>
    val s = build(j)
    null
  )
  null
main()
"#;
    let expected = vec![
        "{\"w\": {\"v\": 1, \"next\": {\"v\": 3, \"next\": null}}, \"tag\": \"t\"} {\"m\": {\"v\": 3, \"next\": null}, \"tag\": \"t\"} {\"m\": {\"v\": 1, \"next\": {\"v\": 3, \"next\": null}}, \"tag\": \"u\"} {\"v\": 3, \"next\": null} {\"v\": 3, \"next\": null} {\"v\": 3, \"next\": null} {\"v\": 1, \"next\": {\"v\": 3, \"next\": null}}",
    ];
    assert_eq!(run(src), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

/// #490: the re-projected record and the merged source are both released (no per-call leak). The
/// source is wider than the target; a record that only differs in field order is not re-projected.
#[test]
fn test_reordered_nullable_record_reprojection_does_not_leak_per_call() {
    let prog = |n: u32| format!(r#"import {{ range, for }} from "std/iter"
type Pt = {{ "x": Int32, "y": Int32 }}
type PtR = {{ "y": Int32, "x": Int32, "z": Int32 }}
val pick = (c: Boolean, r: PtR): Pt | Null => if c then r else null
val pickM = (c: Int32, r: PtR): Pt | Null =>
  return match c
    is 1 => r
    else => null
range(0, {n}).for(i =>
  val r: PtR = {{ "y": 1, "x": 2, "z": i }}
  val a = pick(i % 2 == 0, r)
  val b = pickM(i % 3, r)
  return a == null && b == null
)
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "nrr490_a"),
        live_allocs_with_leak_runtime(&prog(240), "nrr490_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

/// A map narrowed out of a `Map | Object` union (e.g. `E | Error` from `fromJson`) goes through `lin_to_map`, which
/// returns a +1 map. The exact verifier modelled it as a borrow of the union, so a merge of that branch with a fresh
/// `{}` was flagged as path-dependent (std/env `environ`).
#[test]
fn test_exact_verifier_models_a_union_to_map_narrowing_as_owned() {
    let src = r#"import { fromJson } from "std/json"
import { print } from "std/io"
import { for, range } from "std/iter"
type E = { String: String }
val raw: AnyVal = { "a": "b" }
val f = (bad: Boolean): E =>
  val vars = E.fromJson(if bad then 1 else raw)
  return if vars is Error then {} else vars
range(0, 50).for(i => f(i % 2 == 0))
print(f(false))
print(f(true))
"#;
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src_path, src).unwrap();
    let mut cmd = lin_cmd();
    cmd.env("LIN_VERIFY_RC", "exact");
    let compile = cmd
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    let stderr = String::from_utf8_lossy(&compile.stderr).to_string();
    assert!(compile.status.success(), "the exact verifier rejected it:\n{stderr}");
    let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
    let _ = fs::remove_file(&bin_path);
    assert!(out.status.success(), "binary failed");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "{\"a\": \"b\"}\n{}\n");
}

/// #525 review: diagnostics never show internal type-variable ids.
#[test]
fn test_generic_diagnostics_do_not_leak_type_var_ids() {
    let cases = [
        "import { print } from \"std/io\"\nval f = <T>(x: T, y: Int32): Int32 => x ?? y\nprint(f(1, 2))\n",
        "import { print } from \"std/io\"\nval f = <T>(x: T): { \"a\": Int32 } => { \"a\": 1, \"b\": x }\nval g: String = f(1)\n",
        "import { print } from \"std/io\"\nval f = <T>(x: T): T[] => [x]\nval g: String = f(1)\n",
    ];
    for src in cases {
        let err = run_expect_err(src);
        assert!(!err.contains("?T"), "raw type-variable id in:\n{err}");
    }
}

/// #495: the re-projected records (call argument, record field, field set) are released (no per-call leak).
#[test]
fn test_reordered_nullable_record_arg_and_field_reprojection_does_not_leak_per_call() {
    let prog = |n: u32| format!(r#"import {{ range, for }} from "std/iter"
type P = {{ "name": String, "n": Int32 }}
type PR = {{ "n": Int32, "name": String }}
type Node = {{ "v": Int32, "name": String, "next": Node | Null }}
type NodeR = {{ "name": String, "next": Node | Null, "v": Int32 }}
val mkP = (i: Int32): PR | Null => if i % 3 > 0 then {{ "n": i, "name": "nm${{i}}" }} else null
val takeP = (p: P | Null): Int32 => if p == null then 0 else p["n"]
val mkN = (i: Int32): NodeR | Null => if i % 3 > 0 then {{ "name": "n${{i}}", "next": null, "v": i }} else null
val len = (n: Node | Null, acc: Int32): Int32 => if n == null then acc else len(n["next"], acc + n["v"])
val chain = (i: Int32): Node => {{ "v": 1, "name": "c", "next": {{ "v": 2, "name": "m", "next": mkN(i) }} }}
val asField = (i: Int32): Int32 =>
  var h: Node = {{ "v": 1, "name": "h", "next": null }}
  h["next"] = mkN(i)
  return len(h, 0)
range(0, {n}).for(i => takeP(mkP(i)) + len(mkN(i), 0) + len(chain(i), 0) + asField(i))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "nrr495_a"),
        live_allocs_with_leak_runtime(&prog(240), "nrr495_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

// #523: an `if` merging a borrowed `Node | Null` field read with a `NodeR | Null` call result (a
// different record layout, so the merge is a boxed union) kept the call result's +1 next to the
// retaining box it was wrapped in: one record leaked per evaluation of the call arm.
#[test]
fn test_if_merge_of_nullable_record_call_result_into_boxed_union_does_not_leak() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
type Node = {{ "v": Int32, "next": Node | Null }}
type NodeR = {{ "next": NodeR | Null, "v": Int32 }}
val mkN = (i: Int32): NodeR | Null => if i < 0 then null else {{ "next": null, "v": i }}
val head: Node = {{ "v": 0, "next": {{ "v": 1, "next": null }} }}
var acc = 0
range(0, {n}).for(i =>
  val x = if i % 2 == 0 then head["next"] else mkN(i)
  acc = acc + (if x == null then 0 else x["v"]))
print(acc)
"#);
    assert_eq!(run_rc_exact(&prog(4)), vec!["6"]);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "if_merge_nr_a"),
        live_allocs_with_leak_runtime(&prog(30), "if_merge_nr_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with iterations ({a} -> {b}): the call arm leaks");
}

/// #501: the deep re-projection of a list releases every copied node (no per-call leak), walked each time.
#[test]
fn test_deep_recursive_reprojection_does_not_leak_per_call() {
    let prog = |n: u32| format!(r#"import {{ range, for }} from "std/iter"
type Node = {{ "next": Node | Null, "name": String, "v": Int32 }}
type NodeR = {{ "name": String, "next": NodeR | Null, "v": Int32 }}
val mk = (i: Int32, rest: NodeR | Null): NodeR => {{ "name": "n${{i}}", "next": rest, "v": i }}
val conv = (r: NodeR | Null): Node | Null => r
val count = (n: Node | Null, c: Int32): Int32 => if n == null then c else count(n["next"], c + n["v"])
val l = mk(1, mk(2, mk(3, null)))
range(0, {n}).for(i => count(conv(l), 0) + count(conv(mk(i, l)), 0))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "nrr501_a"),
        live_allocs_with_leak_runtime(&prog(240), "nrr501_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

/// #507: the specialisation's boxed result and each sealed-slot projection of it are released.
#[test]
fn test_open_record_result_stored_into_sealed_slots_does_not_leak_per_call() {
    let prog = |n: u32| format!(r#"import {{ range, for }} from "std/iter"
import {{ push }} from "std/array"
type P = {{ "b": Int32 }}
val id = (o: {{ "b": Int32 }}) => o
var g: P = {{ "b": 0 }}
val m: {{ String: P }} = {{}}
range(0, {n}).for(i =>
  var l: P = {{ "b": 0 }}
  l = id({{ "b": i, "a": "s" }})
  g = id({{ "b": i, "a": "s" }})
  val set = () =>
    l = id({{ "b": i, "a": "s" }})
  set()
  val j: P = if i % 2 == 0 then id({{ "b": i, "a": "s" }}) else {{ "b": 0 }}
  val arr: P[] = [{{ "b": 0 }}, id({{ "b": i, "a": "s" }})]
  m["k"] = id({{ "b": i, "a": "s" }})
  val ps: P[] = []
  ps.push(id({{ "b": i, "a": "s" }}))
  return l["b"] + j["b"] + arr[1]["b"] + ps[0]["b"] + g["b"]
)
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "open507_a"),
        live_allocs_with_leak_runtime(&prog(240), "open507_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

/// #507: the open records the call sites read off a specialisation's result are released: an element
/// of an array result and a field of a record result (both unboxed into a fresh map, but modelled as
/// borrowed views), and the result of a returned closure called inline (#516). Live allocations must
/// not grow with the number of calls.
#[test]
fn test_anon_layout_specialisation_result_reads_do_not_leak_per_call() {
    let prog = |n: u32| format!(r#"import {{ range, for }} from "std/iter"
val id = (o: {{ "b": Int32 }}) => o
val wrapA = (o: {{ "b": Int32 }}) => [o]
val wrapO = (o: {{ "b": Int32 }}) => {{ "x": o }}
val mk = (o: {{ "b": Int32 }}) => () => o
val bump = (o: {{ "b": Int32 }}): Int32 => o["b"] + 1
range(0, {n}).for(i =>
  val r = {{ "b": i, "a": "s" }}
  val arr = [id(r)]
  return wrapA(r)[0]["b"] + wrapO(r)["x"]["b"] + wrapO({{ "b": i }})["x"]["b"] + mk(r)()["b"] + mk({{ "b": i }})()["b"] + arr[0]["b"] + bump(id(r))
)
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "anon507_reads_a"),
        live_allocs_with_leak_runtime(&prog(240), "anon507_reads_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

/// #539: array patterns over a boxed scrutinee (`AnyVal`, `String[]`, a record array) with `_` and
/// `...rest` elements. An element read at a concrete heap type is a fresh +1 (the owned box's payload),
/// not a borrow, and a record element is not retained twice. Checked under ASan's leak detector.
#[test]
fn test_array_patterns_over_boxed_scrutinee_do_not_leak() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
type P = { "s": String }
val f = (c: AnyVal): String =>
  return match c
    is [_] => "one"
    is [x, _] => "two"
    is [_, y, z] => "${toString(y)}${toString(z)}"
    is [a, b, c2, ...rest] => "${toString(a)}${toString(rest)}"
    else => "rest"
val g = (xs: String[]): String =>
  return match xs
    is [] => "e"
    is [a] => a
    is [a, _] => "${a}!"
    is [_, _, c] => c
    else => "many"
val h = (xs: P[]): String =>
  return match xs
    is [p] => p["s"]
    is [_, q] => q["s"]
    else => "-"
range(0, 2).for(i =>
  print(f([1]))
  print(f(["a${toString(i)}", "b"]))
  print(f([[1], "x${toString(i)}", { "k": "v" }]))
  print(f([1, 2, 3, 4, 5]))
  print(f("s"))
  print(g(["a${toString(i)}"]))
  print(g(["a${toString(i)}", "b"]))
  print(g(["a", "b", "c${toString(i)}"]))
  print(h([{ "s": "p${toString(i)}" }]))
  print(h([{ "s": "p" }, { "s": "q${toString(i)}" }])))
"#;
    let expected: Vec<String> = (0..2)
        .flat_map(|i| {
            vec![
                "one".to_string(),
                "two".to_string(),
                format!("x{i}{{\"k\": \"v\"}}"),
                "1[4, 5]".to_string(),
                "rest".to_string(),
                format!("a{i}"),
                format!("a{i}!"),
                format!("c{i}"),
                format!("p{i}"),
                format!("q{i}"),
            ]
        })
        .collect();
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
    assert_eq!(run(src), expected);
}

/// `LIN_SANITIZE=address` must never silently link the uninstrumented runtime: with no ASan runtime
/// found (here an explicit override at a nonexistent path, built from a temp cwd) the build fails and
/// says how to fix it.
#[test]
fn test_asan_missing_runtime_is_an_error() {
    let dir = std::env::temp_dir().join(format!("lin_asan_missing_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("x.lin"),
        "import { print } from \"std/io\"\nprint(\"hi\")\n",
    )
    .unwrap();
    let out = lin_cmd()
        .env("LIN_SANITIZE", "address")
        .env_remove("LIN_RUNTIME_LIB")
        .env(
            "LIN_ASAN_RUNTIME_LIB",
            dir.join("nonexistent/liblin_runtime.a"),
        )
        .env("LIN_LINKER", "system")
        .args(["build", "x.lin", "-o", "x"])
        .current_dir(&dir)
        .output()
        .expect("failed to invoke lin binary");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let _ = fs::remove_dir_all(&dir);
    assert!(
        !out.status.success(),
        "build must fail without the ASan runtime"
    );
    assert!(
        stderr.contains("scripts/build-asan-runtime.sh"),
        "unhelpful error: {stderr}"
    );
}

// #556: a `: Null` function whose body ends in a sum value discards it (an owned call result, or a
// borrowed parameter). Codegen materialized the `*SumNode` into a fresh map for the `Coerce` to
// `Null` and never released it. The discard now
// yields the null constant (the source keeps its own Release), as it already did for a sealed record.
#[test]
fn test_sum_value_discarded_into_null_does_not_leak() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
type Num = {{ "k": "num", "n": Int32 }}
type Neg = {{ "k": "neg", "e": E }}
type E = Num | Neg
val mkE = (i: Int32): E => if i % 2 == 0 then {{ "k": "num", "n": i }} else {{ "k": "neg", "e": {{ "k": "num", "n": i }} }}
val discard = (i: Int32): Null => mkE(i)
val discardP = (e: E): Null => e
range(0, {n}).for(i => discard(i))
range(0, {n}).for(i =>
  val e = mkE(i)
  return discardP(e))
print("done")
"#);
    assert_eq!(run_rc_exact(&prog(3)), vec!["done"]);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "sum_discard_null_a"),
        live_allocs_with_leak_runtime(&prog(30), "sum_discard_null_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with iterations ({a} -> {b})");
}

// Stage 9 (PERFORMANCE.md § Ownership insertion): the three shapes the insertion pass now owns: an object rest (`{ a, ...rest }`, a new boxed map
// that only reads its source), a boxed union stored into an `AnyVal` container by an int key (the runtime clones it,
// the caller keeps its box) and the generic `max` / `min` merge (a guarded shell free against a merge of fresh
// clones). Live allocations must not grow with the iteration count.
#[test]
fn test_rest_anyval_union_store_and_generic_max_min_do_not_leak_per_iteration() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ max, min, length }} from "std/array"
import {{ toString }} from "std/string"

// (`...others` alone: a field bound next to it, `{{ "a": x, ...others }}`, is a borrowed union read of its own that
// the lowerer does not release either, a separate leak)
val rest = (o: AnyVal): AnyVal =>
  val {{ ...others }} = o
  return others
val mk = (b: Boolean): String | Int32 => if b then "a payload string long enough to be heap allocated" else 5
var j: AnyVal = [1, "x"]
var t = 0
val warm = toString(length(j))
range(0, {n}).for(i =>
  val r = rest({{ "a": i, "b": "kept", "c": [i] }})
  j[0] = mk(true)
  j[1] = mk(false)
  val xs: Int32[] = [3, i, 7]
  val ss: String[] = ["p", "q${{i}}", "r"]
  t = t + max(xs) - min(xs) + (if max(ss) == min(ss) then 1 else 0) + (if r == null then 1 else 0)
)
print(t)
print(j)
"#);
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("rest_max_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(400), &format!("rest_max_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

// Stage 9 (PERFORMANCE.md § Ownership insertion): a read of an int-literal union field out of a record (`mk(i)["status"]`) is a fresh
// `lin_box_int32` box (`rc_exact::field_get_fresh`), whether the record is packed, a non-null nullable record or a
// sealed record held boxed. The insertion pass and the exact model must both own it.
#[test]
fn test_int_literal_union_field_read_is_an_owned_box_per_iteration() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"

type Job = {{ "name": String, "status": 0 | 1 | 2 }}
val mk = (i: Int32): Job => {{ "name": "job-${{i}}", "status": if i % 3 == 0 then 0 else if i % 3 == 1 then 1 else 2 }}
val find = (i: Int32): Job | Null => if i % 2 == 0 then mk(i) else null
var t = 0
range(0, {n}).for(i =>
  val s = mk(i)["status"]
  val j = find(i)
  val u = if j != null then j["status"] else 0
  t = t + (if s == 2 then 1 else 0) + (if u == 1 then 1 else 0)
)
print(t)
"#);
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("ilu_fg_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(300), &format!("ilu_fg_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

/// #554: a field destructured or matched out of an `AnyVal` value is the fresh +1 box codegen's
/// tag-dispatch read hands back; it must be released (it leaked one box per read).
#[test]
fn test_anyval_destructure_and_match_fields_do_not_leak() {
    let src = r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { toString } from "std/string"
val f = (o: AnyVal) =>
  val { "a": x, "b": s } = o
  return "${x.toString()}${s.toString()}"
val g = (o: AnyVal) => match o
  has { "a": y, "b": t } => "${y.toString()}${t.toString()}"
  else => "none"
range(0, 3).for(i =>
  val o: AnyVal = { "a": i, "b": "s${i}", "c": [i] }
  print(f(o))
  print(g(o)))
"#;
    let expected = vec!["0s0", "0s0", "1s1", "1s1", "2s2", "2s2"];
    assert_eq!(run(src), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

// #561: `m[k] ?? { "b": 0 }` merges the record read out of the map with a fallback literal in one phi. Escape analysis
// put both in one carry class, stack-allocated the literal and deleted every retain/release on the class, including the
// release the map read needs: one record leaked per hit. A class with a member some other instruction defined now
// escapes. Live allocations must not grow with the iteration count.
#[test]
fn test_nullable_record_read_with_literal_fallback_does_not_leak() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
val get = (m: {{ String: {{ "b": Int32 }} | Null }}, k: String): Int32 =>
  val v = m[k] ?? {{ "b": 0 }}
  return v["b"]
val m: {{ String: {{ "b": Int32 }} | Null }} = {{ "k": {{ "b": 7 }} }}
var t = 0
range(0, {n}).for(i =>
  t = t + get(m, "k") + get(m, "z")
)
print(t)
"#);
    assert_eq!(run_rc_exact(&prog(3)), vec!["21"]);
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("nr_fallback_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(300), &format!("nr_fallback_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

// `it[1][2]` over `type ITree = { Int32: ITree }`: the inner read goes through the `{ Int32: ITree } | Null` box to the
// map's slot (`lin_map_get_int`, borrowed: `index_result_convention`). Codegen cloned that slot and the lowerer cloned
// it again, leaking one box per read. With only the pass's RC, the outer read's clone was never released.
#[test]
fn test_int_keyed_map_read_through_union_box_does_not_leak() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
type ITree = {{ Int32: ITree }}
val it: ITree = {{ 1: {{ 2: {{}}, 3: {{ 4: {{}} }} }} }}
var t = 0
range(0, {n}).for(i =>
  val a = it[1][2]
  val b = it[1][5]
  t = t + (if a == null then 0 else 1) + (if b == null then 1 else 0)
)
print(t)
print(it[1][3])
"#);
    assert_eq!(run_rc_exact(&prog(3)), vec!["6", r#"{"4": {}}"#]);
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("itree_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(300), &format!("itree_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

// #578: an element read out of a boxed `R[] | Null` (`f(i)[0]`) or out of a union's array field (`g(i)["rs"][0]`) is a
// fresh box typed `R | Null`. Narrowed into `R`, codegen projects a fresh struct (`sealed_project_from_hint`) and the
// box keeps its own reference, but the type table calls the crossing the identity, so the box was never released
// (`nullable_record_projection_is_fresh`). Live allocations must not grow.
#[test]
fn test_boxed_nullable_record_narrowed_to_record_does_not_leak() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
type R = {{ "name": String, "n": Int32 }}
type Err = {{ "error": String }}
type W = {{ "rs": R[] }}
val f = (i: Int32): R[] | Null => if i % 3 == 0 then null else [{{ "name": "r${{i}}", "n": i }}]
val g = (i: Int32): W | Err => if i % 3 == 0 then {{ "error": "e" }} else {{ "rs": [{{ "name": "g${{i}}", "n": i }}] }}
var t = 0
range(0, {n}).for(i =>
  val r = f(i)[0]
  val s = g(i)["rs"][0]
  t = t + (if r == null then 0 else r["n"]) + (if s == null then 0 else s["n"])
)
print(t)
"#);
    assert_eq!(run_rc_exact(&prog(6)), vec!["24"]);
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("bnr_narrow_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(300), &format!("bnr_narrow_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

// #613: a `Tree | Null` element read out of a boxed `Tree[]` (a fresh box) stored into a global `var` (r1: the slot is
// read back as the raw nullable pointer, so the box is projected on the store), read through twice (r2), put into an
// array literal twice and read back (r3: the slots copy the payload, the shell is freed) and narrowed by a match (q3).
// The output and live allocations must not change with the iteration count.
#[test]
fn test_boxed_tree_element_reads_stored_nested_and_narrowed_do_not_leak() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ fromJson }} from "std/json"
type Tree = {{ "value": Int32, "children": Tree[] }}
var last: Tree | Null = null
var t = 0
range(0, {n}).for(i =>
  val tr = Tree.fromJson({{ "value": 1, "children": [{{ "value": i, "children": [{{ "value": 7, "children": [] }}] }}] }})
  last = tr["children"][0]
  val g = tr["children"][0]["children"][0]
  val c = tr["children"][0]
  val xs = [c, c]
  val d = xs[1]
  val c2 = tr["children"][0]
  match c2
    is Null => t = t + 0
    else => t = t + c2["value"]
  t = t + (if g == null then 0 else g["value"]) + (if d == null then 0 else d["value"])
)
print(t)
print(last)
"#);
    assert_eq!(run_rc_exact(&prog(3)), vec!["27", r#"{"value": 2, "children": [{"value": 7, "children": []}]}"#]);
    // Both counts are over the trip count at which the loop is unrolled: under it the program keeps a fixed ~65k
    // allocations alive on purpose (a trivial `range(0, 10).for(i => t = t + i)` keeps the same ones), and the
    // leak-count oracle only cancels what BOTH runs keep (see `leak_count.rs`), so straddling that point compares
    // two different baselines. A per-iteration leak still shows: it would grow by 300 between these two.
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(300), &format!("tree613_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(600), &format!("tree613_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

/// Record-array literals, push and slice over a record with heap fields and one without.
#[test]
fn test_record_array_static_heap_descriptor() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length, push, slice } from "std/array"
import { for, range } from "std/iter"

type S = { "a": Int64, "b": Int64 }
type H = { "n": String, "xs": Int64[] }
range(0, 3).for(i =>
  val ss: S[] = [{ "a": i, "b": 1 }, { "a": 2, "b": i }]
  val hs: H[] = [{ "n": "x${i}", "xs": [i] }, { "n": "y", "xs": [1, 2] }]
  push(ss, { "a": 9, "b": 9 })
  push(hs, { "n": "z${i}", "xs": [] })
  val s2 = slice(ss, 1, 3)
  val h2 = slice(hs, 0, 2)
  print("${toString(length(ss))} ${toString(ss[2]["a"])} ${toString(s2[0]["b"])} ${hs[2]["n"]} ${h2[0]["n"]}"))
"#;
    assert_eq!(run(src), vec!["3 9 0 z0 x0", "3 9 1 z1 x1", "3 9 2 z2 x2"]);
}

/// #588: the by-pointer record box is released by the caller (arguments) and after projection
/// (returns); live allocations must not grow with the call count.
#[test]
fn test_closure_record_abi_does_not_leak_per_call() {
    let prog = |n: u32| format!(r#"import {{ for, range }} from "std/iter"
import {{ length }} from "std/array"
import {{ print }} from "std/io"
import {{ toString }} from "std/string"

type P = {{ "x": Int64, "y": Int64 }}
type W = {{ "x": Int64, "y": Int64, "z": Int64 }}
type R = {{ "y": Int64, "x": Int64 }}
type N = {{ "name": String, "p": P }}

val sum = (a1: P): Int64 => a1["y"] + a1["x"]
val dbl = (a2: P): Int64 => a2["y"] * 2 + a2["x"]
val p0: P = {{ "x": 5, "y": 1 }}
val w0: W = {{ "x": 1, "y": 2, "z": 3 }}
val r0: R = {{ "y": 10, "x": 20 }}
val n0: N = {{ "name": "abc", "p": {{ "x": 7, "y": 8 }} }}
val cap: P = {{ "x": 40, "y": 2 }}
val getcap = (a6: P): P => cap
val ident = (a4: P): P => a4
val mk = (a5: P): P => {{ "x": a5["y"] + 1, "y": a5["x"] }}
val nm = (n1: N): String => "${{n1["name"]}}${{n1["p"]["x"]}}"
val bump = (a3: P): Int64 =>
  a3["x"] = a3["x"] + 1
  return a3["x"]
val add3 = (k: Int64, a7: P): Int64 => k + a7["x"]
val fs: ((P) => Int64)[] = [sum, dbl, bump]
val rs: ((P) => P)[] = [ident, mk, getcap]
val gs: ((N) => String)[] = [nm]
val ps: ((Int64, P) => Int64)[] = [add3]
val warm = toString(length(gs))
var acc: Int64 = 0
range(0, {n}).for(i =>
  val q: P = {{ "x": i, "y": 2 }}
  acc = acc + fs[i % 3](p0) + fs[0](w0) + fs[1](r0) + fs[2](q) + ps[0](1, q)
  val a = rs[i % 3](q)
  acc = acc + a["x"] + a["y"] + length(gs[0](n0))
)
print(toString(acc))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(100), "closure_rec_a"),
        live_allocs_with_leak_runtime(&prog(1000), "closure_rec_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with the call count ({a} -> {b})");
}

#[test]
fn test_closure_record_abi_union_paths_do_not_leak() {
    let prog = |n: u32| format!(r#"import {{ for, range }} from "std/iter"
import {{ print }} from "std/io"
import {{ toString }} from "std/string"

type P = {{ "x": Int64, "y": Int64 }}
val cap: P = {{ "x": 40, "y": 2 }}
val getcap = (a: P): P => cap
val cs: ((P) => AnyVal)[] = [getcap]
val g = (m: AnyVal): Int64 =>
  return m["x"]
val hs: ((P) => Int64)[] = [g]
val bumpk = (a: P, k: Int64): Int64 =>
  a["x"] = a["x"] + k
  return a["x"]
val bs: ((P, Int64) => Int64)[] = [bumpk]
var acc: Int64 = 0
range(0, {n}).for(i =>
  val q: P = {{ "x": i, "y": 2 }}
  val r = cs[0](q)
  val part = bs[0](q,)
  acc = acc + hs[0](q) + r["x"] + part(1)
)
print(toString(acc))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(500), "closure_rec_u_a"),
        live_allocs_with_leak_runtime(&prog(2000), "closure_rec_u_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with the call count ({a} -> {b})");
}

#[test]
fn test_closure_record_abi_matrix_does_not_leak() {
    let prog = |n: u32| format!(r#"import {{ for, range }} from "std/iter"
import {{ print }} from "std/io"
import {{ toString }} from "std/string"

type P = {{ "x": Int64, "y": Int64 }}
type W = {{ "x": Int64, "y": Int64, "z": Int64 }}
type N = {{ "x": Int64 }}

val fa = (m: P, k: Int64): Int64 => m["x"] + k
val fn = (m: N, k: Int64): Int64 => m["x"] + k
val fv = (m: AnyVal, k: Int64): Int64 => m["x"] + k
val fu = (m: P | Null, k: Int64): Int64 => if m is Null then k else m["x"] + k
val sa: ((P, Int64) => Int64)[] = [fa, fn, fv, fu]
val sv: ((AnyVal, Int64) => Int64)[] = [fv]
val cw: W = {{ "x": 1, "y": 2, "z": 3 }}
val fw = (a: P): W => cw
val sw: ((P) => W)[] = [fw]
val sp: ((P) => P)[] = [fw]
val sy: ((P) => AnyVal)[] = [fw]
val sn: ((P) => N)[] = [fw]
var acc: Int64 = 0
range(0, {n}).for(i =>
  val q: P = {{ "x": i, "y": 2 }}
  val part = sa[i % 4](q,)
  val w: W = sw[0](q)
  val p: P = sp[0](q)
  val nn: N = sn[0](q)
  val y = sy[0](q)
  acc = acc + sa[0](q, 1) + sa[1](q, 1) + sa[2](q, 1) + sa[3](q, 1) + sv[0](q, 1) + part(1) + w["x"] + p["x"] + nn["x"] + y["x"] + fa(q, 1)
)
print(toString(acc))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(500), "closure_rec_m_a"),
        live_allocs_with_leak_runtime(&prog(2000), "closure_rec_m_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with the call count ({a} -> {b})");
}

// A variant whose field is itself a sum type (not a recursive self-child) owns the child node's
// reference: the child is released exactly once, when the parent node dies.
#[test]
fn test_sum_variant_with_sum_typed_field_does_not_leak_under_asan() {
    let src = format!(
        r#"{SUM_FIELD_IN_VARIANT_DECLS}
val run = (): Int32 =>
  val ast: Ast = {{ "kind": "num", "value": 42 }}
  val step: Step = {{ "type": "cursor", "node": ast, "pos": 1 }}
  val inner: Ast = {{ "kind": "binop", "op": "+", "left": ast, "right": {{ "kind": "num", "value": 1 }} }}
  val step2: Step = {{ "type": "cursor", "node": inner, "pos": 2 }}
  return pos(step) + pos(step2)
print(run())
"#
    );
    if let Some(output) = run_asan_case(&src, true, true) {
        assert_eq!(output, vec!["3"]);
    }
}

#[test]
fn test_sum_variant_with_sum_typed_field_does_not_leak_per_construct() {
    let prog = |n: u32| {
        format!(
            r#"{SUM_FIELD_IN_VARIANT_DECLS}
range(0, {n}).for(i =>
  val ast: Ast = {{ "kind": "num", "value": i }}
  val step: Step = {{ "type": "cursor", "node": ast, "pos": 1 }}
  val q = pos(step)
)
"#
        )
    };
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "sumfield_a"),
        live_allocs_with_leak_runtime(&prog(500), "sumfield_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with construct count ({a} -> {b}): sum-typed variant field leaks its child");
}

// A sub-union (`Op`, whose variant tags differ from `Ex`'s) stored into an `Ex`-typed field is converted
// to `Ex`'s layout, so a match on the field dispatches the right variant.
#[test]
fn test_sum_variant_field_stores_converted_sub_union_under_asan() {
    let src = format!(
        r#"{SUM_FIELD_CONVERSION_DECLS}val n: Ex = {{ "k": "num", "v": 1 }}
val neg: Ex = {{ "k": "neg", "x": n }}
val add: Ex = {{ "k": "add", "l": n, "r": neg }}
print(route(n))
print(route(neg))
print(route(add))
"#
    );
    if let Some(output) = run_asan_case(&src, true, true) {
        assert_eq!(output, vec!["num", "neg", "add"]);
    }
}

#[test]
fn test_sum_variant_field_converted_sub_union_does_not_leak_per_construct() {
    let prog = |n: u32| {
        format!(
            r#"import {{ for, range }} from "std/iter"
{SUM_FIELD_CONVERSION_DECLS}
val n: Ex = {{ "k": "num", "v": 1 }}
val add: Ex = {{ "k": "add", "l": n, "r": n }}
range(0, {n}).for(i =>
  val s = route(add)
)
"#
        )
    };
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "sumconv_a"),
        live_allocs_with_leak_runtime(&prog(500), "sumconv_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with construct count ({a} -> {b}): converted sum field leaks");
}

// A nullable sub-union (`Op | Null`) stored into an `Ex | Null` field is converted to `Ex`'s tag layout, and a
// sealed variant record stored into an `Ex` field is converted too; the match on the field dispatches the
// right variant.
#[test]
fn test_sum_variant_field_stores_converted_nullable_sub_union_and_variant_under_asan() {
    let src = format!(
        r#"{SUM_NULLABLE_FIELD_DECLS}val n: Ex = {{ "k": "num", "v": 1 }}
val neg: Ex = {{ "k": "neg", "x": n }}
val add: Ex = {{ "k": "add", "l": n, "r": neg }}
print(inner(wrapN(pick(n))))
print(inner(wrapN(pick(neg))))
print(inner(wrapN(pick(add))))
print(inner(wrapNum({{ "k": "num", "v": 4 }})))
"#
    );
    if let Some(output) = run_asan_case(&src, true, true) {
        assert_eq!(output, vec!["null", "neg", "add", "num"]);
    }
}

#[test]
fn test_sum_variant_field_converted_nullable_and_variant_do_not_leak_per_construct() {
    let prog = |n: u32| {
        format!(
            r#"import {{ for, range }} from "std/iter"
{SUM_NULLABLE_FIELD_DECLS}
val neg: Ex = {{ "k": "neg", "x": {{ "k": "num", "v": 1 }} }}
range(0, {n}).for(i =>
  val a = inner(wrapN(pick(neg)))
  val b = inner(wrapNum({{ "k": "num", "v": i }}))
)
"#
        )
    };
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "sumnullconv_a"),
        live_allocs_with_leak_runtime(&prog(500), "sumnullconv_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with construct count ({a} -> {b}): converted sum field leaks");
}

// A sum value stored into a variant field of a boxed-union type (`Ex | String`) is released exactly once:
// nothing is left behind per construction and nothing is freed early.
#[test]
fn test_sum_value_into_boxed_variant_field_does_not_leak_under_asan() {
    let src = format!(
        r#"{SUM_INTO_BOXED_SLOT_DECLS}val n: Ex = {{ "k": "num", "v": 1 }}
val neg: Ex = {{ "k": "neg", "x": n }}
print(describe(hold(n)))
print(describe(hold(neg)))
"#
    );
    if let Some(output) = run_asan_case(&src, true, true) {
        assert_eq!(output, vec![r#"{"k": "num", "v": 1}"#, r#"{"k": "neg", "x": {"k": "num", "v": 1}}"#]);
    }
}

#[test]
fn test_sum_value_into_boxed_variant_field_does_not_leak_per_construct() {
    let prog = |n: u32| {
        format!(
            r#"import {{ for, range }} from "std/iter"
{SUM_INTO_BOXED_SLOT_DECLS}
val n: Ex = {{ "k": "num", "v": 1 }}
range(0, {n}).for(i =>
  val s = describe(hold(n))
)
"#
        )
    };
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "sumbox_a"),
        live_allocs_with_leak_runtime(&prog(500), "sumbox_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with construct count ({a} -> {b}): boxed variant field leaks its sum operand");
}

// Stage 9 (PERFORMANCE.md § Ownership insertion): `rc_insert` owns the result of a stream TERMINAL whose boxed `U | Error` outcome is
// produced while the stream and the reducer closure are still live. `lin_stream_reduce` returns
// `make_error_tagged`, the value its reducer returned, or -- for an empty stream -- the `init` accumulator it
// consumed; never the stream's or the closure's box. Until the pass modelled that, the result counted as an
// unmanaged borrowed read of its arguments, so the stream, the closure AND the outcome were all left to the
// lowerer's hand-placed RC, which the flip no longer emits (12 exact-leaks in `stdlib/csv.test.lin`).
#[test]
fn test_stream_reduce_outcome_and_its_stream_are_owned_per_iteration() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for, count, take, reduce }} from "std/iter"

val joined = (k: Int32): String =>
  val outcome = count(0).take(k).reduce("", (acc, x) => if acc == "" then "${{x}}" else "${{acc}}-${{x}}")
  return match outcome
    is Error => "ERR"
    else => outcome
var t = 0
range(0, {n}).for(i =>
  t = t + (if joined(4) == "0-1-2-3" then 1 else 0)
)
print(t)
"#
        )
    };
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("sreduce_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(400), &format!("sreduce_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

// Stage 9 (PERFORMANCE.md § Ownership insertion): the boxed union result of a stream intrinsic that only BORROWS its stream and closure
// (`find` -> `T | Null | Error`, `some` / `every` -> `Boolean | Error`) is an owned +1 of the caller's: the
// runtime returns `make_error_tagged`, a cached `lin_box_bool` static, null, or the item it pulled (owned +1).
#[test]
fn test_stream_find_and_some_union_results_are_owned_per_iteration() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for, count, take, find, some, every }} from "std/iter"

val probe = (k: Int32): String =>
  val hit = count(0).take(k).find(x => x > 2)
  val any = count(0).take(k).some(x => x > 1)
  val all = count(0).take(k).every(x => x >= 0)
  return "${{hit}}/${{any}}/${{all}}"
var t = 0
range(0, {n}).for(i =>
  t = t + (if probe(5) == "3/true/true" then 1 else 0)
)
print(t)
"#
        )
    };
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("sfind_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(400), &format!("sfind_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

// Stage 9 (PERFORMANCE.md § Ownership insertion): a boxed union handed to a runtime FFI symbol audited to only READ it
// (`rc_insert::RUNTIME_BORROWS_UNION_ARGS`): the `Decimal` / `BigInt` operators read their operands through
// `borrow` and return a new box, and `sortBy`'s key comparison (`lin_array_elem_sort_cmp`) only reads the key
// array. The operand classes are the pass's.
#[test]
fn test_union_arguments_of_audited_runtime_symbols_do_not_leak() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ sortBy }} from "std/array"
import {{ decimal, add, mul, cmp, toString }} from "std/decimal"
import {{ parseBigInt, add as badd, mul as bmul, cmp as bcmp, toString as btoString }} from "std/bignum"

val money = (i: Int32): String =>
  val a = decimal("1.25")
  val b = decimal("2.50")
  return match a
    is Error => "ERR"
    else =>
      match b
        is Error => "ERR"
        else => "${{toString(add(a, b))}}:${{cmp(mul(a, b), a)}}"

val big = (i: Int32): String =>
  val a = parseBigInt("123456789012345678901234567890")
  val b = parseBigInt("987654321")
  return match a
    is Error => "ERR"
    else =>
      match b
        is Error => "ERR"
        else => "${{bcmp(badd(a, b), a)}}:${{bcmp(bmul(a, b), a)}}"

var t = 0
range(0, {n}).for(i =>
  val keyed = sortBy([{{ "k": "c${{i}}" }}, {{ "k": "a" }}, {{ "k": "b" }}], r => r["k"])
  t = t + (if money(i) == "3.75:1" then 1 else 0) + (if big(i) == "1:1" then 1 else 0) + (if keyed[0]["k"] == "a" then 1 else 0)
)
print(t)
"#
        )
    };
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("ffiunion_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(400), &format!("ffiunion_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

// PERFORMANCE.md § Ownership insertion (stage 9, the flip): an imported module `val` is read through its `{key}_{name}__valref` wrapper,
// which returns the module global BORROWED. `rc_insert` treated that `Return` as a consume, so a boxed union
// global (a `Decimal` / `BigInt` constant, a `Weekday`) was left untaken ("cell read that is consumed") and a
// plain one took a reference on every read that nothing released. Each is read here in consumed positions
// (array and object elements, a returned `if` merge, a `var` accumulator): the live allocations must not grow
// with the iteration count, in either mode.
#[test]
fn test_imported_union_vals_read_through_borrowed_wrappers_do_not_leak() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ length }} from "std/array"
import {{ zero, one, add, toString }} from "std/decimal"
import {{ zero as bzero, one as bone, add as badd, toString as btoString }} from "std/bignum"
import {{ Weekday, Mon, Fri }} from "std/datetime"

val pickD = (i: Int32): Decimal => if i % 2 == 0 then zero else one
val pickB = (i: Int32): BigInt => if i % 2 == 0 then bzero else bone
val day = (i: Int32): Weekday => if i % 2 == 0 then Mon else Fri

var t = 0
var keep: Decimal = zero
range(0, {n}).for(i =>
  val ds = [zero, one, pickD(i)]
  val bs = {{ "z": bzero, "o": bone, "p": pickB(i) }}
  keep = add(keep, one)
  t = t + length(ds) + (if btoString(badd(bs["o"], pickB(i))) == "1" then 1 else 0) + (if day(i) == Fri then 1 else 0)
)
print(t)
print(toString(zero))
"#
        )
    };
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("valref_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(400), &format!("valref_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

/// #565 review follow-ups: a field bound next to `...rest` over `AnyVal` / a union, `has` over `AnyVal`, `has` on
/// typed heap fields of a boxed union (`R | Int32`, `P | Q`, `P | Q | Null`) and `has` on a nullable sum all read
/// through the owned `scrut["k"]`: live allocations must not grow with the iteration count, in either RC mode.
#[test]
fn test_rest_and_has_field_reads_over_boxed_scrutinees_do_not_leak_per_iteration() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ for, range }} from "std/iter"
import {{ keys }} from "std/object"
import {{ length }} from "std/array"
type U = {{ "a": Int32, "b": String, "c": Int32[] }} | String
type P = {{ "k": "p", "a": String, "r": Int32[] }}
type Q = {{ "k": "q", "b": String }}
type Num = {{ "k": "num", "n": Int32 }}
type Add = {{ "k": "add", "l": Expr, "r": Expr }}
type Expr = Num | Add
val r1 = (o: AnyVal): Int32 =>
  val {{ "a": x, ...rest }} = o
  return rest.keys().length()
val r2 = (o: U): Int32 =>
  val {{ "a": x, ...rest }} = o
  return rest.keys().length()
val r3 = (o: AnyVal): Int32 => match o
  has {{ "a": x, ...rest }} => rest.keys().length()
  else => -1
val h1 = (o: AnyVal): Int32 => match o
  has {{ "b": b }} => 1
  else => 0
val h2 = (x: {{ "a": String, "r": Int32[] }} | Int32): Int32 => match x
  has {{ "a": s, "r": r }} => r.length()
  else => 0
val h3 = (x: P | Q): Int32 => match x
  has {{ "a": s, "r": r }} => r.length()
  has {{ "b": b }} => 1
  else => 0
val h4 = (x: P | Q | Null): Int32 => match x
  is P => 1
  has {{ "b": b }} => 2
  else => 0
val h5 = (e: Expr | Null): Int32 => match e
  has {{ "n": n }} => n
  has {{ "l": l }} => 1
  else => 0
var t = 0
range(0, {n}).for(i =>
  val o: AnyVal = {{ "a": i, "b": "s${{i}}", "c": [i] }}
  val u: U = {{ "a": i, "b": "t${{i}}", "c": [i, i] }}
  val e: Expr | Null = {{ "k": "add", "l": {{ "k": "num", "n": i }}, "r": {{ "k": "num", "n": 1 }} }}
  t = t + r1(o) + r2(u) + r3(o) + h1(o) + h2({{ "a": "a${{i}}", "r": [i] }}) + h2(i)
    + h3({{ "k": "p", "a": "p${{i}}", "r": [i] }}) + h3({{ "k": "q", "b": "q${{i}}" }}) + h4({{ "k": "q", "b": "h${{i}}" }}) + h4(null)
    + h5(e) + h5(null))
print(t)
"#);
    for (mode, envs) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("rest_has_{mode}_a"), envs),
            live_allocs_with_leak_runtime_env(&prog(200), &format!("rest_has_{mode}_b"), envs),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

/// #699: repeated field writes to a node, with the old heap values released, do not leak.
#[test]
fn test_narrowed_sum_field_write_does_not_leak() {
    let program = |n: u32| {
        format!(
            r##"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ for, range }} from "std/iter"
type Nil = {{ "k": "nil" }}
type Cons = {{ "k": "cons", "v": Int64, "name": String, "rest": L }}
type L = Nil | Cons
val once = (i: Int32): Int64 =>
  var a: L = {{ "k": "cons", "v": 1, "name": "n${{i}}", "rest": {{ "k": "nil" }} }}
  if a is Cons then
    a["name"] = "m${{i}}"
    a["rest"] = {{ "k": "cons", "v": i, "name": "t", "rest": {{ "k": "nil" }} }}
    a["v"] = a["v"] ?? 0
  return match a
    is Cons => a["v"]
    else => 0
var total: Int64 = 0
range(0, {n}).for(i => total = total + once(i))
print(toString(total))
"##
        )
    };
    let small = live_allocs_with_leak_runtime(&program(1000), "sumwrite_a");
    let big = live_allocs_with_leak_runtime(&program(3000), "sumwrite_b");
    match (small, big) {
        (Some(a), Some(b)) => assert_eq!(a, b, "live allocations grew with the iteration count ({a} -> {b})"),
        _ => eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)"),
    }
}

#[test]
fn test_sum_chain_through_var_and_reduce_does_not_leak() {
    let tail = "print(toString(viaVar(N) + viaReduce(N)))";
    let small = leak_counts_with_leak_runtime_env(&sum_chain_program(500, tail), "sumchain_a", &[]);
    let big = leak_counts_with_leak_runtime_env(&sum_chain_program(3000, tail), "sumchain_b", &[]);
    let (Some((live_a, total_a)), Some((live_b, total_b))) = (small, big) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh); set LIN_REQUIRE_LEAKCOUNT_RUNTIME=1 to make this fatal");
        return;
    };
    assert_eq!(live_a, live_b, "live allocations grew with chain length: {live_a} -> {live_b}");
    // 6x the chain length: a linear build allocates about 6x as much, a per-step re-projection far more.
    assert!(total_b < total_a * 12, "allocations grew superlinearly with chain length: {total_a} -> {total_b}");
}

// The wrapper of a partial application boxes the callee's owned return for the uniform closure ABI and
// must drop the callee's reference when boxing copies (a sum node is materialized into a fresh map).
#[test]
fn test_partial_application_sum_return_does_not_leak_under_asan() {
    let src = format!(
        r#"{PAPP_FIXTURE_PROG}val r = withConn("a", db => [expect(db["conn"]).toBe(7)])
print(r["type"])
"#
    );
    if let Some(output) = run_asan_case(&src, true, true) {
        assert_eq!(output, vec!["pass"]);
    }
}

#[test]
fn test_partial_application_sum_return_does_not_leak_per_call() {
    let prog = |n: u32| {
        format!(
            r#"import {{ for, range }} from "std/iter"
{PAPP_FIXTURE_PROG}
range(0, {n}).for(i =>
  val r = withConn("a", db => [expect(db["conn"]).toBe(7)])
  val t = r["type"]
)
"#
        )
    };
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "papp_sum_a"),
        live_allocs_with_leak_runtime(&prog(500), "papp_sum_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): partial-application wrapper leaks its sum result");
}

// A partially applied function that returns one of its sum-typed parameters or a global sum constant
// returns a reference it owns, so the wrapper's release must not over-decrement it.
#[test]
fn test_partial_application_sum_returning_param_and_global_under_asan() {
    let src = format!(
        r#"{PAPP_SUM_DECLS}print(tagOf(kept(g)))
print(tagOf(kept(g)))
print(tagOf(fromGlobal(0)))
print(tagOf(fromGlobal(0)))
print(tagOf(kept({{ "k": "num", "v": 2 }})))
print(tagOf(g))
"#
    );
    if let Some(output) = run_asan_case(&src, true, true) {
        assert_eq!(output, vec!["neg", "neg", "neg", "neg", "num", "neg"]);
    }
}

// `S | Null` and `Record | Null` returns through a partial application, for null and non-null results.
#[test]
fn test_partial_application_nullable_returns_do_not_leak_under_asan() {
    let src = format!(
        r#"{PAPP_SUM_DECLS}print(tagOf(finder(0)))
print(tagOf(finder(5)))
val l0 = leafer(0)
val l5 = leafer(5)
print(match l0
  is Null => "null"
  else => "leaf")
print(match l5
  is Null => "null"
  else => "leaf ${{l5["n"]}}")
"#
    );
    if let Some(output) = run_asan_case(&src, true, true) {
        assert_eq!(output, vec!["null", "num", "null", "leaf 5"]);
    }
}

#[test]
fn test_partial_application_nullable_returns_do_not_leak_per_call() {
    let prog = |n: u32| {
        format!(
            r#"import {{ for, range }} from "std/iter"
{PAPP_SUM_DECLS}
range(0, {n}).for(i =>
  val a = tagOf(finder(i % 2))
  val b = leafer(i % 2)
  val c = tagOf(kept(g))
)
"#
        )
    };
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "papp_null_a"),
        live_allocs_with_leak_runtime(&prog(500), "papp_null_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): partial-application wrapper leaks a nullable return");
}

// A freshly built sum node pushed into an `Ex[]` result (the rebuilding `map` callback) is handed to the
// array: the slot keeps its own reference and the caller's is consumed, so the node is freed with the array.
#[test]
fn test_push_of_fresh_sum_node_into_sum_array_under_asan() {
    let src = format!(
        r#"{SUM_PUSH_DECLS}val xs: Ex[] = [add(num(1), null), num(2), add(add(num(3), num(4)), null)]
print(xs.map(x => add(x, null)))
print(xs.map(x => add(x, null)).map(y => ev(y)))
"#
    );
    if let Some(output) = run_asan_case_full(&src, None, true, true, false) {
        assert_eq!(
            output,
            vec![
                r#"[{"k": "add", "l": {"k": "add", "l": {"k": "num", "v": 1}, "r": null}, "r": null}, {"k": "add", "l": {"k": "num", "v": 2}, "r": null}, {"k": "add", "l": {"k": "add", "l": {"k": "add", "l": {"k": "num", "v": 3}, "r": {"k": "num", "v": 4}}, "r": null}, "r": null}]"#,
                "[1, 2, 7]"
            ]
        );
    }
}

#[test]
fn test_push_of_fresh_sum_node_into_sum_array_does_not_leak_per_call() {
    let prog = |n: u32| {
        format!(
            r#"import {{ for, range }} from "std/iter"
{SUM_PUSH_DECLS}val xs: Ex[] = [num(1), add(num(2), null)]
var total = 0
range(0, {n}).for(i =>
  val ys = xs.map(x => add(x, null))
  total = total + ev(ys[1])
)
print(total)
"#
        )
    };
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "sumpush_a"),
        live_allocs_with_leak_runtime(&prog(500), "sumpush_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): pushing a fresh sum node leaks it");
}

// The push drops the caller's reference to a sum node the ownership pass consumes into it. (The legs that skipped
// the pass for `push` / `rebuild` to exercise the lowerer's scope-exit Release went with the lowerer's RC: a skipped
// function now has no RC at all, PERFORMANCE.md § Ownership insertion.) The `AnyVal[]` array stores a materialized copy, so a consumed node must
// be released there too.
#[test]
fn test_push_of_sum_node_matches_the_ownership_passs_accounting_under_asan() {
    let src = format!("{SUM_PUSH_DECLS}{SUM_PUSH_REBUILD_PROG}");
    let expected = vec![
        "[1, 7]".to_string(),
        r#"[{"k": "num", "v": 5}, {"k": "add", "l": {"k": "num", "v": 5}, "r": null}]"#.to_string(),
    ];
    if let Some(output) = run_asan_case_full_env(&src, None, true, true, false, &[]) {
        assert_eq!(output, expected);
    }
}

/// PR #726 review: a value `rc_insert` does not model is an internal compiler error that fails ONLY the file it is in
/// (a `CompileError`, not a panic): `lin build` exits 1 with the function, type and reason, and `lin test` over a
/// directory still runs and reports the other files. (`LIN_RC_INSERT_FORCE_UNTAKEN` makes every class of the matching
/// functions unmodelled, which stands in for a real gap in the tables.)
#[test]
fn test_an_untaken_ownership_class_fails_only_its_own_file() {
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = Dir(std::env::temp_dir().join(format!("lin_untaken_ice_{}_{}", std::process::id(), id)));
    fs::create_dir_all(&dir.0).unwrap();
    let case = |name: &str| {
        format!(
            "import {{ expect, toBe, test, suite, run }} from \"std/test\"\n\
             val {name} = (s: String): String => \"<${{s}}>\"\n\
             val s = suite(\"{name}\", [\n  test(\"wraps\", () => [expect({name}(\"a\")).toBe(\"<a>\")])\n])\nrun(s)\n"
        )
    };
    fs::write(dir.0.join("good.test.lin"), case("goodWrap")).unwrap();
    fs::write(dir.0.join("bad.test.lin"), case("badWrap")).unwrap();
    let build = lin_cmd()
        .env("LIN_RC_INSERT_FORCE_UNTAKEN", "badWrap")
        .args(["build", dir.0.join("bad.test.lin").to_str().unwrap(), "-o", dir.0.join("bad").to_str().unwrap()])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&build.stderr);
    assert_eq!(build.status.code(), Some(1), "an ICE is a compile error, not a panic:\n{err}");
    assert!(!err.contains("panicked"), "{err}");
    assert!(err.contains("internal compiler error") && err.contains("function `badWrap`") && err.contains("forced by LIN_RC_INSERT_FORCE_UNTAKEN"), "{err}");
    let test = lin_cmd()
        .env("LIN_RC_INSERT_FORCE_UNTAKEN", "badWrap")
        .args(["test", dir.0.to_str().unwrap()])
        .current_dir(workspace_root())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let all = format!("{}{}", String::from_utf8_lossy(&test.stdout), String::from_utf8_lossy(&test.stderr));
    assert_ne!(test.status.code(), Some(101), "`lin test` must not die on one file's ICE:\n{all}");
    assert!(!test.status.success(), "the bad file fails the run:\n{all}");
    assert!(all.contains("PASS") && all.contains("good.test.lin") && all.contains("FAIL (compile)") && all.contains("function `badWrap`"), "the good file still runs and the bad one is reported:\n{all}");
}

#[test]
fn test_iter_of_local_heap_arrays_keeps_its_elements_737() {
    let prog = |k: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ iterOf, for, range }} from "std/iter"
import {{ length }} from "std/array"
type P = {{ "s": String, "n": Int32 }}
type Tree = {{ "v": Int32, "kids": Tree[] }}
val sumKids = (x: Tree): Int32 =>
  var s = 0
  iterOf(x["kids"]).for(k => s = s + k["v"] + length(k["kids"]))
  return s
range(0, {k}).for(i =>
  val ss: String[] = ["a${{i}}", "b${{i}}"]
  iterOf(ss).for(p => print(p))
  val ps: P[] = [{{ "s": "p${{i}}", "n": i }}]
  iterOf(ps).for(p => print(p["s"]))
  val t = Tree.fromJson({{ "v": i, "kids": [{{ "v": 2, "kids": [] }}, {{ "v": 3, "kids": [{{ "v": 4, "kids": [] }}] }}] }})
  return if t is Tree then print(sumKids(t))
)
"#
        )
    };
    assert_looped_program_sound(&prog, &["a0", "b0", "p0", "6", "a1", "b1", "p1", "6"], "iter_of_local_737");
}

#[test]
fn test_generated_array_elem_drop_does_not_leak() {
    let prog = |n: u32| DROP_RECORD_ARRAYS.replace("COUNT", &n.to_string());
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(1), "drop_arr_a"),
        live_allocs_with_leak_runtime(&prog(40), "drop_arr_b"),
    ) else {
        assert!(
            std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_none(),
            "LIN_REQUIRE_LEAKCOUNT_RUNTIME is set but the leak-count runtime is not built"
        );
        return;
    };
    assert_eq!(a, b, "live allocations grew with iteration count ({a} -> {b}): an array element drop leaks");
}

#[test]
fn test_generated_array_elem_drop_under_asan() {
    for asan in [false, true] {
        if let Some(out) = run_asan_case(&DROP_RECORD_ARRAYS.replace("COUNT", "30"), asan, asan) {
            assert_eq!(out, vec!["1470"]);
        }
    }
}

#[test]
fn test_imported_module_repeated_map_reads_are_owned() {
    for asan in [false, true] {
        if let Some(out) = run_asan_case_lib(IMPORTED_REPEATED_READ_MAIN, Some(IMPORTED_REPEATED_READ_LIB), asan, asan) {
            assert_eq!(out, vec!["13", "0", "16"]);
        }
    }
}

#[test]
fn test_exact_scalar_global_store_does_not_clobber_a_view_into_a_container() {
    exact_precision_case(
        r##"import { print } from "std/io"
import { for } from "std/iter"
type St = { "arr": Int32 }
type Trip = { "sts": St[] }
val trips: Trip[] = [{ "sts": [{ "arr": 1 }, { "arr": 2 }] }, { "sts": [{ "arr": 4 }] }]
var total: Int32 = 0
trips.for(t => t["sts"].for(st => total = total + st["arr"]))
print(total)
"##,
        &["7"],
    );
}

#[test]
fn test_exact_record_stored_into_a_nullable_record_array_literal_moves() {
    exact_precision_case(
        r##"import { print } from "std/io"
import { range, for } from "std/iter"
type T = { "v": Int32, "kids": (T | Null)[] }
range(0, 3).for(i =>
  val leaf: T = { "v": i, "kids": [] }
  val n: T = { "v": 100, "kids": [leaf, null] }
  print("${n["v"]}"))
"##,
        &["100", "100", "100"],
    );
}

#[test]
fn test_exact_sum_constructor_adopts_nullable_sum_params() {
    exact_precision_case(
        r##"import { print } from "std/io"
type Num = { "k": "num", "v": Int32 }
type Add = { "k": "add", "l": Ex | Null, "r": Ex | Null }
type Ex = Num | Add
val add = (l: Ex | Null, r: Ex | Null): Ex => { "k": "add", "l": l, "r": r }
val e = add({ "k": "num", "v": 1 }, null)
print(e["k"])
"##,
        &["add"],
    );
}

#[test]
fn test_exact_binding_pattern_over_an_index_read() {
    exact_precision_case(
        r##"import { print } from "std/io"
val classify = (req: AnyVal): String =>
  return match req["kind"]
    is "a" => "is-a"
    is other => "bound-other"
print(classify({ "kind": "a" }))
print(classify({ "kind": "z" }))
"##,
        &["is-a", "bound-other"],
    );
}

#[test]
fn test_exact_loop_carried_map_returned_or_spread_by_a_reduce_callback() {
    exact_precision_case(
        r##"import { print } from "std/io"
import { reduce } from "std/iter"
val nums: Int32[] = [5, 3, 5]
val f = nums.reduce({}, (acc: { Int32: UInt8 }, id) =>
  if id > 3 then { ...acc, [id]: 1 } else acc)
print(f[5])
"##,
        &["1"],
    );
}

#[test]
fn test_exact_tagged_sum_field_read_is_owned() {
    exact_precision_case(
        r##"import { print } from "std/io"
type Z1 = { "k": "a", "z": Int32 }
type Z2 = { "k": "b", "w": Int32 }
type U = { "i": Z1 | Z2 | Null }
val u: U = { "i": { "k": "a", "z": 1 } }
if u["i"] != null then
  match u["i"]
    is Z1 => print(u["i"]["z"])
    else => print("other")
"##,
        &["1"],
    );
}

#[test]
fn test_exact_is_not_run_when_rc_insert_classes_are_cut_off() {
    let ws = workspace_root();
    let src = scratch("lin_exact_classes.lin");
    let bin = scratch("lin_exact_classes");
    fs::write(&src, "import { print } from \"std/io\"\nimport { find } from \"std/iter\"\nprint(find([1, 2, 3], x => x > 1))\n").unwrap();
    let out = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_RC_INSERT_CLASSES", "0")
        .env("LIN_VERIFY_RC", "exact")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&bin);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn test_alias_param_and_return_through_mutual_recursion_under_asan() {
    for (name, src, expected) in alias_mutual_recursion_cases() {
        for asan in [false, true] {
            if let Some(out) = run_asan_case(&src, asan, asan) {
                assert_eq!(out, vec![expected], "{name}");
            }
        }
    }
}

#[test]
fn test_recursive_record_tail_walk_frees_the_narrowed_child_read() {
    // `t["l"]` re-read after `t["l"] == null` is narrowed non-null: the read is the child record's raw pointer, not a
    // box the read leaves behind (#548 item 1: two 16-byte boxes leaked under ASan).
    let src = r#"import { print } from "std/io"
type Tree = { "v": Int32, "l": Tree | Null, "r": Tree | Null }
val leftmost = (t: Tree | Null): Tree | Null =>
  return if t == null then null else (if t["l"] == null then t else leftmost(t["l"]))
val tree: Tree = { "v": 1, "l": { "v": 2, "l": { "v": 3, "l": null, "r": null }, "r": null }, "r": null }
val lm = leftmost(tree)
print(lm)
"#;
    let expected = vec![r#"{"v": 3, "l": null, "r": null}"#.to_string()];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_boxed_tree_or_null_element_slot_store_array_literal_and_capture() {
    // (#707 items 1, 2, 3, 5) a boxed `Tree | Null` element stored to a var, put twice into an array literal, captured
    // by a closure and returned in `[c, c]`.
    let src = r#"import { print } from "std/io"
import { fromJson } from "std/json"
import { range, for } from "std/iter"
type Tree = { "value": Int32, "children": Tree[] }
var last: Tree | Null = null
var t = 0
range(0, 50).for(i =>
  val tr = Tree.fromJson({ "value": 1, "children": [{ "value": i, "children": [] }] })
  val c = tr["children"][0]
  last = c
  t = t + (if c == null then 0 else c["value"])
)
print(last)
print(t)
val tr = Tree.fromJson({ "value": 1, "children": [{ "value": 7, "children": [] }] })
val c = tr["children"][0]
val xs = [c, c]
print(xs)
print(c)
var cur: Tree | Null = tr["children"][0]
val get = () => cur
print(get())
val two = (e: Tree | Null): (Tree | Null)[] => [e, e]
print(two(c))
"#;
    let expected = vec![
        r#"{"value": 49, "children": []}"#.to_string(),
        "1225".to_string(),
        r#"[{"value": 7, "children": []}, {"value": 7, "children": []}]"#.to_string(),
        r#"{"value": 7, "children": []}"#.to_string(),
        r#"{"value": 7, "children": []}"#.to_string(),
        r#"[{"value": 7, "children": []}, {"value": 7, "children": []}]"#.to_string(),
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// A `var` cell captured by a `.for` callback and created after an `if`-valued `val` in a branch is
// freed at the end of that branch (no leak under ASan or the exact RC verifier).
#[test]
fn test_var_cell_after_if_valued_val_in_a_branch_is_freed_956() {
    let src = r##"import { print } from "std/io"
import { range, for } from "std/iter"
val rb = (block: AnyVal): String =>
  return if block["kind"] == "list" then
    val tag = if block["ordered"] then "ol" else "ul"
    var items = ""
    block["items"].for(item => items = "${items}${item}")
    "${tag}${items}"
  else
    ""
val fixed: AnyVal = { "kind": "list", "ordered": false, "items": ["a", "b"] }
range(0, 3).for(i => print(rb(fixed)))
"##;
    let want = vec!["ulab", "ulab", "ulab"];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, want);
    }
}

// A record field of a recursive sum type read through a union receiver that `if x is T` does not narrow
// (`first["node"]` on `Cursor | Failure`) is projected into a fresh `*SumNode`; the owned box it was read
// from must be released.
#[test]
fn test_if_is_narrowed_union_field_read_of_recursive_sum_does_not_leak_per_call() {
    assert_no_per_call_leak_with_slack(|n| format!(r#"import {{ range, for }} from "std/iter"
import {{ print }} from "std/io"

type Failure = {{ "type": "failure", "error": String }}
type Num = {{ "kind": "num", "value": Int32 }}
type BinOp = {{ "kind": "binop", "op": "+" | "*", "left": Ast, "right": Ast }}
type Ast = Num | BinOp
type Cursor = {{ "type": "cursor", "node": Ast, "pos": Int32 }}
type Step = Cursor | Failure

val factor = (pos: Int32): Step =>
  return if pos > 100 then
    {{ "type": "failure", "error": "end" }}
  else if pos % 3 == 1 then
    val inner = expr(pos + 1)
    if inner is Failure then
      inner
    else
      {{ "type": "cursor", "node": inner["node"], "pos": inner["pos"] + 1 }}
  else
    {{ "type": "cursor", "node": {{ "kind": "num", "value": pos }}, "pos": pos + 1 }}

val termLoop = (left: Ast, pos: Int32): Step =>
  return if pos >= 8 then
    {{ "type": "cursor", "node": left, "pos": pos }}
  else
    val right = factor(pos + 1)
    if right is Failure then
      right
    else
      val node: Ast = {{ "kind": "binop", "op": "*", "left": left, "right": right["node"] }}
      termLoop(node, right["pos"])

val term = (pos: Int32): Step =>
  val first = factor(pos)
  return if first is Failure then first else termLoop(first["node"], first["pos"])

val exprLoop = (left: Ast, pos: Int32): Step =>
  return if pos >= 8 then
    {{ "type": "cursor", "node": left, "pos": pos }}
  else
    val right = term(pos + 1)
    if right is Failure then
      right
    else
      val node: Ast = {{ "kind": "binop", "op": "+", "left": left, "right": right["node"] }}
      exprLoop(node, right["pos"])

val expr = (pos: Int32): Step =>
  val first = term(pos)
  return if first is Failure then first else exprLoop(first["node"], first["pos"])

range(0, {n}).for(i =>
  val r = expr(0)
  if r is Failure then print("fail")
)
"#), "if_is_sum_field");
}

// ---------------------------------------------------------------------------------------------
// Arrays of a sum type (see `sums.rs`): each slot owns one reference to its node, whether it was
// pushed, written by index, built into a literal, copied by slice, or pushed through an `AnyVal` view.
// ---------------------------------------------------------------------------------------------

fn sum_array_programs() -> Vec<(&'static str, String)> {
    use super::sums::*;
    vec![
        ("share", sum_array_src(SUM_ARRAY_SHARE)),
        ("view", sum_array_src(SUM_ARRAY_VIEW)),
        ("grow", sum_array_src(SUM_ARRAY_GROW)),
        ("ops", sum_array_src(SUM_ARRAY_OPS)),
        ("nullable", sum_array_src(SUM_ARRAY_NULLABLE)),
        ("rec", SUM_ARRAY_REC.to_string()),
        ("dropview", sum_array_src(SUM_ARRAY_DROPVIEW)),
        ("thread", sum_array_src(SUM_ARRAY_THREAD)),
    ]
}

#[test]
fn test_sum_array_programs_do_not_leak_or_touch_freed_nodes_under_asan() {
    for (name, src) in sum_array_programs() {
        let want = run(&src);
        if let Some(out) = run_asan_case(&src, true, true) {
            assert_eq!(out, want, "{name}");
        }
    }
}

#[test]
fn test_sum_array_fault_part_way_through_building_touches_no_freed_node_under_asan() {
    let src = super::sums::sum_array_src(super::sums::SUM_ARRAY_FAULT);
    for env in [&[][..], &[("LIN_UNWIND_PADS", "1")][..]] {
        if let Some(out) = run_asan_case_full_env(&src, None, true, false, true, env) {
            assert_eq!(out, vec!["a-ok", "b-error", "done"], "{env:?}");
        }
    }
}

#[test]
fn test_sum_array_fault_part_way_through_building_releases_every_node_under_asan() {
    let src = super::sums::sum_array_src(super::sums::SUM_ARRAY_FAULT);
    for env in [&[][..], &[("LIN_UNWIND_PADS", "1")][..]] {
        if let Some(out) = run_asan_case_full_env(&src, None, true, true, true, env) {
            assert_eq!(out, vec!["a-ok", "b-error", "done"], "{env:?}");
        }
    }
}

/// One function per way a frame can hold a sum value across a fault (#1016), each run in a thunk that faults and in
/// one that does not, with every cleanup block emitted (`LIN_UNWIND_PADS`) and without.
#[test]
fn test_a_sum_value_held_while_a_thread_faults_is_released_under_asan() {
    let want: Vec<String> = super::sums::SUM_FAULT_CASES.iter().map(|i| format!("c{i} error ok")).collect();
    for env in [&[][..], &[("LIN_UNWIND_PADS", "1")][..]] {
        if let Some(out) = run_asan_case_full_env(&super::sums::sum_fault_matrix(), None, true, true, true, env) {
            let got: Vec<String> = out.into_iter().filter(|l| l.starts_with('c') && (l.ends_with(" ok") || l.ends_with(" error"))).collect();
            assert_eq!(got, want, "{env:?}");
        }
    }
}

/// A closure called through the boxed ABI (here by `withLock`) gets its sealed, open and nullable record arguments
/// projected out of their boxes by the wrapper, which owns the projections: a fault in the body releases them.
#[test]
fn test_boxed_abi_wrapper_releases_projected_arguments_when_a_thread_faults_under_asan() {
    let src = r#"import { print } from "std/io"
import { async, await, shared, withLock } from "std/async"
import { length } from "std/array"
type P = { "x": Int32, "name": String }
val boom = (n: Int32): Int32 =>
  val w: Int32[] = [1]
  return w[n]
val sealedCb = (n: Int32): Int32 =>
  val sh = shared({ "x": 1, "name": "ab" })
  return sh.withLock((p: P) => boom(n) + length(p["name"]))
val openCb = (n: Int32): Int32 =>
  val sh = shared({ "x": 1, "name": "ab" })
  return sh.withLock((p: { "x": Int32 }) => boom(n) + p["x"])
val nullCb = (n: Int32): Int32 =>
  val sh = shared(if n > 100 then null else { "x": 1, "name": "ab" })
  return sh.withLock((q: P | Null) => boom(n) + (if q is Null then 0 else 1))
val p1 = async(() => sealedCb(9))
val p2 = async(() => openCb(9))
val p3 = async(() => nullCb(9))
print("${if await(p1) is Error then "e" else "ok"}${if await(p2) is Error then "e" else "ok"}${if await(p3) is Error then "e" else "ok"}")
"#;
    for env in [&[][..], &[("LIN_UNWIND_PADS", "1")][..]] {
        if let Some(out) = run_asan_case_full_env(src, None, true, true, true, env) {
            assert_eq!(out, vec!["eee"], "{env:?}");
        }
    }
}

/// A self tail call stores its argument into the parameter slot, which then owns it. A fault in a later iteration
/// unwinds with nothing else held, and the slot's value must still be released.
#[test]
fn test_a_tail_call_slot_is_released_when_a_thread_faults_under_asan() {
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length } from "std/array"
val boom = (n: Int32): Int32 =>
  val w: Int32[] = [1]
  return w[n]
val loop = (s: Int32[], i: Int32, n: Int32): Int32 =>
  if i == 0 then
    return boom(n) + length(s)
  return loop([i, i, i], i - 1, n)
val p = async(() => loop([1], 5, 9))
val q = async(() => loop([1], 5, 0))
print(if await(p) is Error then "p-error" else "p-ok")
print(if await(q) is Error then "q-error" else "q-ok")
"#;
    for env in [&[][..], &[("LIN_UNWIND_PADS", "1")][..]] {
        if let Some(out) = run_asan_case_full_env(src, None, true, true, true, env) {
            assert_eq!(out, vec!["p-error", "q-ok"], "{env:?}");
        }
    }
}

/// A value whose only later use is a merge two blocks further on (both arms of the `if` are empty blocks) is still
/// held at the faulting call before the branch.
#[test]
fn test_a_value_held_for_a_later_merge_is_released_when_a_thread_faults_under_asan() {
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
val boom = (n: Int32): Int32 =>
  val w: Int32[] = [1]
  return w[n]
val str = (n: Int32): Int32 =>
  val v: String = "s${n}"
  val x = boom(n)
  val w: String = if n > 4 then v else v
  print(w)
  return x
val r = async(() => str(9))
val t = async(() => str(0))
print(if await(r) is Error then "r-error" else "r-ok")
print(if await(t) is Error then "t-error" else "t-ok")
"#;
    for env in [&[][..], &[("LIN_UNWIND_PADS", "1")][..]] {
        if let Some(out) = run_asan_case_full_env(src, None, true, true, true, env) {
            let got: Vec<&str> = out.iter().map(String::as_str).filter(|l| l.ends_with("-error") || l.ends_with("-ok")).collect();
            assert_eq!(got, vec!["r-error", "t-ok"], "{env:?}");
        }
    }
}

/// The boxes an indirect closure call makes for its arguments (a shell around a borrowed string, a boxed record) belong
/// to the caller, so a fault inside the callee must free them on the way out.
#[test]
fn test_boxed_call_arguments_are_released_when_the_callee_faults_under_asan() {
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length } from "std/array"
type P = { "x": Int32, "name": String }
val boom = (n: Int32): Int32 =>
  val w: Int32[] = [1]
  return w[n]
val withRec = (n: Int32, p: P): Int32 =>
  val x = boom(n)
  return x + length(p["name"])
val withStr = (n: Int32, s: String, k: Int32): Int32 =>
  val x = boom(n)
  return x + length(s) + k
val viaRecord = (n: Int32): Int32 =>
  val f = withRec(n,)
  val pr: P = { "x": 1, "name": "abc" }
  val r = f(pr)
  print(pr["name"])
  return r
val viaScalars = (n: Int32): Int32 =>
  val f = withStr(n,)
  val s = "s${n}"
  val r = f(s, 4)
  print(s)
  return r
val p = async(() => viaRecord(9))
val q = async(() => viaRecord(0))
val r = async(() => viaScalars(9))
val t = async(() => viaScalars(0))
print("${if await(p) is Error then "error" else "ok"} ${if await(q) is Error then "error" else "ok"} ${if await(r) is Error then "error" else "ok"} ${if await(t) is Error then "error" else "ok"}")
"#;
    for env in [&[][..], &[("LIN_UNWIND_PADS", "1")][..]] {
        if let Some(out) = run_asan_case_full_env(src, None, true, true, true, env) {
            assert!(out.iter().any(|l| l == "error ok error ok"), "{env:?}: {out:?}");
        }
    }
}

/// An element store whose index is out of range faults before it has taken the value, so the value it was about to
/// consume is still the function's to release.
#[test]
fn test_a_value_stored_past_the_end_of_an_array_is_released_when_a_thread_faults_under_asan() {
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length } from "std/array"
import { map } from "std/iter"
import { join } from "std/string"
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "s": String, "xs": Int32[] }
type S = A | B
type P = { "x": Int32, "name": String }
val str = (n: Int32): Int32 =>
  val arr: String[] = ["a", "b"]
  val s: String = "x${n}"
  arr[n] = s
  return length(arr)
val arrs = (n: Int32): Int32 =>
  val arr: Int32[][] = [[1], [2]]
  val s: Int32[] = [n, n]
  arr[n] = s
  return length(arr)
val any = (n: Int32): Int32 =>
  val arr: AnyVal[] = [1, "b"]
  val s: AnyVal = "x${n}"
  arr[n] = s
  return length(arr)
val un = (n: Int32): Int32 =>
  val arr: (Int32 | String)[] = [1, "b"]
  val s: Int32 | String = "x${n}"
  arr[n] = s
  return length(arr)
val sumAt = (n: Int32): Int32 =>
  val arr: S[] = [{ "k": "a", "v": 1 }]
  val s: S = { "k": "b", "s": "x${n}", "xs": [n] }
  arr[n] = s
  return length(arr)
val recAt = (n: Int32): Int32 =>
  val arr: P[] = [{ "x": 1, "name": "a" }]
  val p: P = { "x": n, "name": "x${n}" }
  arr[n] = p
  return length(arr)
val bad1 = async(() => str(9))
val bad2 = async(() => arrs(9))
val bad3 = async(() => any(9))
val bad4 = async(() => un(9))
val bad5 = async(() => sumAt(9))
val bad6 = async(() => recAt(9))
val good = async(() => str(0) + arrs(0) + any(0) + un(0) + sumAt(0) + recAt(0))
print("${[bad1, bad2, bad3, bad4, bad5, bad6].map(p => if await(p) is Error then "e" else "ok").join("")} ${await(good)}")
"#;
    for env in [&[][..], &[("LIN_UNWIND_PADS", "1")][..]] {
        if let Some(out) = run_asan_case_full_env(src, None, true, true, true, env) {
            assert!(out.iter().any(|l| l == "eeeeee 10"), "{env:?}: {out:?}");
        }
    }
}

/// Two closures that capture the same freshly built sum node and are dropped at once: LLVM must not assume the
/// node's count survives the first `lin_closure_release`, which drops the capture.
#[test]
fn test_two_closures_capturing_one_sum_node_release_it_under_asan() {
    let src = r#"import { print } from "std/io"
import { length } from "std/array"
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "s": String }
type S = A | B
val mk = (i: Int32): S =>
  return if i % 2 == 0 then { "k": "a", "v": i } else { "k": "b", "s": "s${i}" }
val describe = (s: S): String =>
  return match s
    is A => "a${s["v"]}"
    is B => s["s"]
val run = (n: Int32): Int32 =>
  val v2: S = mk(0)
  val v3 = (k: Int32): Int32 => k + length(describe(v2))
  val v4 = (k: Int32): Int32 => k + length(describe(v2))
  print(describe(v2))
  return n
print("${run(0)}")
"#;
    if let Some(out) = run_asan_case_full_env(src, None, true, true, true, &[]) {
        assert_eq!(out, vec!["a0", "0"]);
    }
}

#[test]
fn test_sum_array_nodes_owned_only_by_the_array_are_released_when_a_thread_faults_under_asan() {
    let src = super::sums::sum_array_src(
        r#"import { async, await } from "std/async"
val build = (n: Int32): Int32 =>
  val arr: S[] = []
  range(0, n).for(i =>
    push(arr, { "k": "a", "v": i })
    push(arr, { "k": "b", "s": "s${i}", "xs": [i] })
    if i == 7 then
      val w: Int32[] = [1]
      print("${w[9]}")
  )
  return length(arr)
val a = async(() => build(5))
val b = async(() => build(12))
print(if await(a) is Error then "a-error" else "a-ok")
print(if await(b) is Error then "b-error" else "b-ok")
"#,
    );
    for env in [&[][..], &[("LIN_UNWIND_PADS", "1")][..]] {
        if let Some(out) = run_asan_case_full_env(&src, None, true, true, true, env) {
            assert_eq!(out, vec!["a-ok", "b-error"], "{env:?}");
        }
    }
}

#[test]
fn test_sum_array_build_write_copy_and_drop_does_not_leak_per_call() {
    assert_no_per_call_leak_with_slack(
        |n| {
            super::sums::sum_array_src(&format!(r#"
val keep: S = {{ "k": "b", "s": "kept", "xs": [1] }}
var total = 0
range(0, {n}).for(i =>
  val arr: S[] = []
  push(arr, keep)
  push(arr, {{ "k": "a", "v": i }})
  push(arr, {{ "k": "b", "s": "s${{i}}", "xs": [i, i] }})
  push(arr, {{ "k": "c" }})
  arr[1] = {{ "k": "b", "s": "set${{i}}", "xs": [] }}
  val lit: S[] = [keep, {{ "k": "a", "v": i }}]
  push(lit, arr[2])
  val view: AnyVal = arr
  push(view, "x${{i}}")
  val sl = slice(arr, 1, 3)
  val both = concat(lit, sl)
  total = total + length(both) + length(sl)
)
print(total)
"#))
        },
        "sum_array_build_write_copy_drop",
    );
}

/// Record elements read only for their fields are read in place (no reference on the element). Every
/// field must then survive whatever the code after the read does to the array: a closure that
/// overwrites the slot it came from and grows the array, stores through another name for it, a
/// reassigned `var`, and a `frozen()` array, whose elements are inline.
const ELEMENT_FIELD_DEFS: &str = r#"import { print } from "std/io"
import { push, length, set } from "std/array"
import { for, range, reduce } from "std/iter"
import { toString } from "std/string"
import { frozen } from "std/async"

type Pt = { "x": Int32 }
type H = { "name": String, "run": (Int32) => Int32, "tags": String[], "at": Pt, "seen": { String: Int32 } }

var hs: H[] = []

val mk = (i: Int32): H =>
  val label = "h-${i}"
  val bias = [i, i + 1]
  return {
    "name": label,
    "run": (x: Int32): Int32 => x + bias[0] + length(label),
    "tags": [label, "t-${i}"],
    "at": { "x": i * 10 },
    "seen": { "k-${i}": i }
  }

val clobber = (n: Int32): H =>
  val label = "c-${n}"
  return {
    "name": label,
    "run": (x: Int32): Int32 =>
      set(hs, 0, mk(n + 100))
      set(hs, 1, mk(n + 101))
      range(0, 40).for(i => push(hs, mk(i)))
      return x + length(label),
    "tags": [label],
    "at": { "x": n },
    "seen": { "c": n }
  }

val reset = (): Null =>
  hs = []
  push(hs, clobber(1))
  push(hs, clobber(2))
  null

val callEach = (list: H[]): Int32 => list.reduce(0, (acc, h) => h["run"](acc))

val first = (list: H[], other: H[]): String =>
  val h = list[0]
  val name = h["name"]
  val tags = h["tags"]
  val at = h["at"]
  val seen = h["seen"]
  set(other, 0, mk(7))
  return "${name} ${tags[0]} ${at["x"]} ${toString(seen)}"

val closureThenOverwrite = (list: H[]): Int32 =>
  val f = list[0]["run"]
  val g = list[1]["run"]
  set(list, 0, mk(8))
  set(list, 1, mk(9))
  return f(1) + g(1)

val fieldOverwrite = (list: H[]): String =>
  val h = list[0]
  val name = h["name"]
  list[0]["name"] = "replaced-${length(name)}"
  list[0]["run"] = (x: Int32): Int32 => x
  return "${name} ${list[0]["name"]}"

var cur: H[] = []

val viaVar = (): String =>
  val h = cur[0]
  val name = h["name"]
  cur = []
  return name

val names = (list: H[]): String => list.reduce("", (acc, h) => "${acc}${h["name"]}${h["tags"][1]}${h["at"]["x"]};")
"#;

const ELEMENT_FIELD_MAIN: &str = r#"reset()
print(toString(callEach(hs)))
reset()
print(first(hs, hs))
reset()
print(toString(closureThenOverwrite(hs)))
reset()
print(fieldOverwrite(hs))
val reassigning: H[] = []
push(reassigning, mk(3))
cur = reassigning
print(viaVar())
val inline: H[] = []
push(inline, mk(4))
push(inline, mk(5))
val sealedInline = frozen(inline)
print(names(sealedInline))
print(toString(callEach(sealedInline)))
"#;

#[test]
fn test_fields_read_in_place_from_a_record_element_outlive_the_element() {
    assert_eq!(
        run(&format!("{ELEMENT_FIELD_DEFS}{ELEMENT_FIELD_MAIN}")),
        ["110", "c-1 c-1 1 {\"c\": 1}", "8", "c-1 replaced-3", "h-3", "h-4t-440;h-5t-550;", "15"]
    );
}

#[test]
fn test_fields_read_in_place_from_a_record_element_do_not_leak_per_call() {
    assert_no_per_call_leak(
        |n| format!(
            r#"{ELEMENT_FIELD_DEFS}
range(0, {n}).for(i =>
  reset()
  val a = callEach(hs)
  reset()
  val b = first(hs, hs)
  val c = closureThenOverwrite(hs)
  val d = fieldOverwrite(hs)
  cur = [mk(i)]
  val e = viaVar()
  null
)
reset()
"#
        ),
        "elem_field",
    );
}

#[test]
fn test_calling_a_closure_field_takes_no_reference_on_the_record() {
    let ir = build_ir(
        r#"
import { print } from "std/io"
import { push } from "std/array"
import { reduce } from "std/iter"
import { toString } from "std/string"

type Handler = { "kind": Int32, "run": (Int32) => Int32 }

val applyAll = (handlers: Handler[], x: Int32): Int32 =>
  handlers.reduce(x, (acc, h) => h["run"](acc))

val handlers: Handler[] = []
push(handlers, { "kind": 0, "run": (x: Int32): Int32 => x + 1 })
print(toString(applyAll(handlers, 1)))
"#,
    );
    let start = ir
        .match_indices("\ndefine ")
        .map(|(i, _)| i)
        .find(|&i| ir[i + 1..].lines().next().is_some_and(|l| l.contains("applyAll(")))
        .expect("a definition of applyAll");
    let end = start + ir[start..].find("\n}").unwrap();
    let body = &ir[start..end];
    assert!(body.contains("sarr_fld"), "expected the field to be read out of the array:\n{body}");
    assert!(!body.contains("smat_") && !body.contains("lin_sealed_alloc"), "the element is still materialised:\n{body}");
}

#[test]
fn test_record_returned_by_a_function_value_does_not_leak_its_box() {
    assert_no_per_call_leak_with_slack(
        |n| {
            r#"import { print } from "std/io"
import { map, range, for } from "std/iter"

type R = { "a": String, "b": Int32 }
type T = { "v": Int32, "kids": T[] }
val cb = (x: Int32): R => { "a": "s${x}", "b": x }
val tree = (x: Int32): T => { "v": x, "kids": [] }
val pick = (b: Boolean) => if b then cb else cb
val pickTree = (b: Boolean) => if b then tree else tree
val st = pick(true)
val tr = pickTree(true)
val xs: Int32[] = [1, 2, 3, 4]
val many = (f: (Int32) => R, ys: Int32[]) => ys.map(f)
range(0, {N}).for(i =>
  val a = xs.map(st)
  val b = range(0, 4).map(st)
  val c = many(st, xs)
  val d = xs.map(tr)
)
print("done")
"#
            .replace("{N}", &n.to_string())
        },
        "fnvalue_record",
    );
}

const SUM_FUNCTION_VALUES_SRC: &str = r#"import { print } from "std/io"
import { map, range, for } from "std/iter"

type A = { "t": "a", "v": Int32 }
type B = { "t": "b", "s": String }
type S = A | B
val cb = (x: Int32): S => if x > 1 then { "t": "a", "v": x } else { "t": "b", "s": "s${x}" }
val mk = (x: Int32): S | Null => if x > 1 then { "t": "a", "v": x } else null
val id = (v: S): S => v
val nid = (v: S | Null): S | Null => v
val show = (v: S): String => "${v}"
val pick = <F>(b: Boolean, f: F) => if b then f else f
val global = cb(7)
val get = (x: Int32): S => global
val xs: Int32[] = [1, 2]
val many = (f: (Int32) => S, ys: Int32[]) => ys.map(f)
range(0, {N}).for(i =>
  val made = xs.map(pick(true, cb))
  val same = made.map(pick(true, id))
  made.map(pick(true, show))
  made.for(pick(true, show))
  val passed = many(pick(true, cb), xs)
  val held = xs.map(pick(true, get))
  val maybe = xs.map(x => mk(x))
  val kept = maybe.map(pick(true, nid))
  if i == 0 then print("${same} ${made.map(pick(true, show))} ${passed} ${held} ${kept} ${global}")
)
"#;

#[test]
fn test_sum_values_to_and_from_a_function_value_are_converted_and_released() {
    let want = r#"[{"t": "b", "s": "s1"}, {"t": "a", "v": 2}] ["{"t": "b", "s": "s1"}", "{"t": "a", "v": 2}"] [{"t": "b", "s": "s1"}, {"t": "a", "v": 2}] [{"t": "a", "v": 7}, {"t": "a", "v": 7}] [null, {"t": "a", "v": 2}] {"t": "a", "v": 7}"#;
    let src = |n: u32| SUM_FUNCTION_VALUES_SRC.replace("{N}", &n.to_string());
    if let Some(out) = run_asan_case(&src(3), true, true) {
        assert_eq!(out, vec![want]);
    }
    assert_no_per_call_leak_with_slack(src, "fnvalue_sum");
}

#[test]
fn test_async_fault_in_map_join_frees_the_string_builder() {
    assert_no_per_call_leak_with_slack(
        |n| {
            r#"import { print } from "std/io"
import { map, range, for } from "std/iter"
import { join } from "std/string"
import { async, await } from "std/async"

val boom = (n: Int32): Int32 =>
  val two = [1, 2]
  return two[n]
val calls = (xs: Int32[]): Null => print(xs.map(x => "j${x + boom(x)}").join(";"))
val nested = (xs: Int32[]): Null =>
  print(xs.map(x => xs.map(y => if boom(y) > 0 then "a" else "b").join(",")).join(";"))
range(0, {N}).for(i =>
  val a = await(async(() => calls([1, 2, 3])))
  val b = await(async(() => nested([1, 2, 3])))
  return if !(a is Error) || !(b is Error) then print("no fault")
)
print("done")
"#
            .replace("{N}", &n.to_string())
        },
        "async_fault_map_join",
    );
}

#[test]
fn test_appending_to_strings_does_not_leak_per_call() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"import {{ print }} from "std/io"
import {{ range, for, reduce, length }} from "std/iter"

type R = {{ "s": String }}

val tail = (s: String, i: Int32): String =>
  if i == 5 then s
  else tail("${{s}}t${{i}}", i + 1)

var g = ""
val step = (i: Int32) =>
  var s = "s"
  val before = s
  range(0, 3).for(j => s = "${{s}}${{j}}")
  var r: R = {{ "s": before }}
  r["s"] = "${{r["s"]}}${{s}}"
  val folded = range(0, 3).reduce(s, (a, j) => "${{a}}${{j}}")
  g = "${{tail(folded, 0)}}${{r["s"]}}"
  g = "${{g}}${{i}}"
  var u: String | Null = null
  range(0, 3).for(j => u = "${{u ?? ""}}${{j}}")
  val m: {{ String: String }} = {{}}
  range(0, 3).for(j => m["k"] = "${{m["k"] ?? ""}}${{j}}")

range(0, {n}).for(i => step(i))
print("${{length(g)}}")
"#
            )
        },
        "string_append",
    );
}

// Every way of writing a reducer, faulting on the second element so the accumulator being held is one the first
// call made.
const REDUCE_FAULT_SRC: &str = r#"import { print } from "std/io"
import { map, filter, range, for, reduce } from "std/iter"
import { async, await } from "std/async"

type R = { "n": Int32, "s": String }
val boom = (n: Int32): Int32 =>
  val two = [1, 2]
  return two[n - 1]
val pick = <F>(b: Boolean, f: F, g: F) => if b then f else g
val step = (a: {T}, x: Int32): {T} => {STEP}
val other = (a: {T}, x: Int32): {T} => a

val lambda = (xs: Int32[]): Null => print(xs.reduce({INIT}, (a, x) => {STEP}))
val indexed = (xs: Int32[]): Null => print(xs.reduce({INIT}, (a, x, i) => {STEP}))
val named = (xs: Int32[]): Null => print(xs.reduce({INIT}, step))
val value = (xs: Int32[]): Null => print(xs.reduce({INIT}, pick(true, step, other)))
val counted = (): Null => print(range(1, 4).reduce({INIT}, (a, x) => {STEP}))
val fused = (xs: Int32[]): Null => print(xs.map(x => x).filter(x => x > 0).reduce({INIT}, (a, x) => {STEP}))
val variable = (xs: Int32[]): Null =>
  val init: {T} = {INIT}
  print(xs.reduce(init, step))
  print(init)

range(0, {N}).for(i =>
  val a = await(async(() => lambda([1, 2, 3])))
  val b = await(async(() => indexed([1, 2, 3])))
  val c = await(async(() => named([1, 2, 3])))
  val d = await(async(() => value([1, 2, 3])))
  val e = await(async(() => counted()))
  val f = await(async(() => fused([1, 2, 3])))
  val g = await(async(() => variable([1, 2, 3])))
  return if !(a is Error && b is Error && c is Error && d is Error && e is Error && f is Error && g is Error) then
    print("no fault")
)
print("done")
"#;

fn assert_faulting_reduce_releases_its_accumulator(ty: &str, init: &str, step: &str, tag: &str) {
    let src = |n: u32| {
        REDUCE_FAULT_SRC.replace("{T}", ty).replace("{INIT}", init).replace("{STEP}", step).replace("{N}", &n.to_string())
    };
    if let Some(out) = run_asan_case(&src(3), true, true) {
        assert_eq!(out, vec!["done"]);
    }
    assert_no_per_call_leak_with_slack(src, tag);
}

#[test]
fn test_async_fault_in_reducer_frees_a_string_accumulator() {
    assert_faulting_reduce_releases_its_accumulator("String", r#""""#, r#""${a}${boom(x)}""#, "reduce_fault_string");
}

#[test]
fn test_async_fault_in_reducer_frees_a_record_accumulator() {
    assert_faulting_reduce_releases_its_accumulator(
        "R",
        r#"{ "n": 0, "s": "" }"#,
        r#"{ "n": boom(x), "s": "${a["s"]}x" }"#,
        "reduce_fault_record",
    );
}

#[test]
fn test_async_fault_in_reducer_frees_an_array_accumulator() {
    assert_faulting_reduce_releases_its_accumulator("String[]", r#"["z"]"#, r#"["${boom(x)}${a[0]}"]"#, "reduce_fault_array");
}

#[test]
fn test_async_fault_after_a_union_value_merged_from_branches_frees_it() {
    let src = |n: u32| {
        r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { async, await } from "std/async"

type U = String | Int32
val two = [1, 2]
val mk = (n: Int32): U => "u${n}"
val run = (at: Int32): Null =>
  val init: U = mk(at)
  val merged: U = if at % 2 == 0 then init else mk(at + 1)
  print(two[9])
  print("${init} ${merged}")
range(0, {N}).for(i =>
  val a = await(async(() => run(i)))
  return if !(a is Error) then print("no fault")
)
print("done")
"#
        .replace("{N}", &n.to_string())
    };
    if let Some(out) = run_asan_case(&src(3), true, true) {
        assert_eq!(out, vec!["done"]);
    }
    assert_no_per_call_leak_with_slack(src, "fault_merged_union");
}

fn assert_fault_after_releases_everything(body: &str, tag: &str) {
    let src = |n: u32| {
        r#"import { print } from "std/io"
import { range, for, reduce } from "std/iter"
import { async, await } from "std/async"

type R = { "n": Int32, "s": String }
type U = String | Int32
val two = [1, 2]
val mk = (n: Int32): U => "u${n}"
val global: U = mk(7)
val run = (at: Int32): Null =>
{BODY}
range(0, {N}).for(i =>
  val a = await(async(() => run(i)))
  return if !(a is Error) then print("no fault")
)
print("done")
"#
        .replace("{BODY}", body)
        .replace("{N}", &n.to_string())
    };
    if let Some(out) = run_asan_case(&src(3), true, true) {
        assert_eq!(out, vec!["done"]);
    }
    assert_no_per_call_leak_with_slack(src, tag);
}

#[test]
fn test_async_fault_while_a_boxed_record_is_still_in_use_frees_both_references() {
    assert_fault_after_releases_everything(
        r#"  val init: R = { "n": at, "s": "i${at}" }
  val boxed: AnyVal = init
  print(two[9])
  print("${boxed} ${init}")"#,
        "fault_boxed_record",
    );
    assert_fault_after_releases_everything(
        r#"  val init: R = { "n": at, "s": "i${at}" }
  val v = [1].reduce(init, (a, x) => a)
  print(two[9])
  print("${v} ${init}")"#,
        "fault_record_after_reduce",
    );
}

#[test]
fn test_async_fault_after_a_branch_copies_a_union_value_frees_it() {
    assert_fault_after_releases_everything(
        r#"  val init: U = mk(at)
  val picked: U = if at > 2 then init else global
  print(two[9])
  print("${picked} ${init}")"#,
        "fault_branch_copy",
    );
}

// A directly called reducer that takes the accumulator under its own type: the loop releases the old one
// through that renaming, and a fault inside the reducer must release it too.
#[test]
fn test_fault_in_a_directly_called_reducer_releases_the_accumulator_it_takes_by_another_type() {
    let src = r#"import { print } from "std/io"
import { reduce } from "std/iter"
import { async, await } from "std/async"
val two = [1, 2]
val boom = (x: Int32): Int32 => if x == 9 then two[9] else x
val fold = <T>(ys: Int32[], init: T, f: (T, Int32) => T): T => ys.reduce(init, f)
val run = (ys: Int32[]): Null =>
  val init: Float64 | Null = 2.5
  val r: Float64 | Null = fold(ys, init, (a: Float64 | Null, x0: Int32): Float64 | Null =>
      val x = boom(x0)
      return 1.5)
  print("${r} ${init}")
run([1, 2])
val faulted = await(async(() => run([1, 2, 9])))
print(if faulted is Error then "faulted" else "no fault")
"#;
    let want: Vec<String> = ["1.5 2.5", "faulted"].iter().map(|s| s.to_string()).collect();
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
    assert_eq!(run_asan_case(src, false, false), Some(want));
}

// A record array converts the value stored through an `AnyVal` view, so it must release the value it
// was handed.
#[test]
fn test_set_through_an_anyval_view_of_a_record_array_does_not_leak_per_call() {
    assert_no_per_call_leak(|n| format!(r#"import {{ print }} from "std/io"
import {{ set }} from "std/array"
import {{ range, for }} from "std/iter"
type Heap = {{ "n": Int64[] }}
type Flat = {{ "a": Int32, "b": Int32 }}
val once = (i: Int64): Null =>
  val heap: Heap[] = [{{ "n": [7, 8] }}]
  val view: AnyVal = heap
  set(view, 0, {{ "n": [i] }})
  view[0] = {{ "n": [i, i] }}
  val item: Heap = {{ "n": [i] }}
  set(view, 0, item)
  val flat: Flat[] = [{{ "a": 1, "b": 2 }}]
  val flatView: AnyVal = flat
  set(flatView, 0, {{ "a": 3, "b": 4 }})
  val wide = {{ "b": 6, "a": 5 }}
  set(flatView, 0, wide)
  print("${{heap}} ${{flat}} ${{item}} ${{wide}}")
range(0, {n}).for(i => once(i))
"#), "anyview_set_record");
}

// Decoding builds the typed value and releases every intermediate one (#1089).
#[test]
fn test_from_json_typed_result_does_not_leak_per_call() {
    assert_no_per_call_leak(|n| format!(r#"import {{ print }} from "std/io"
import {{ push }} from "std/array"
import {{ range, for }} from "std/iter"
import {{ fromJson }} from "std/json"
import {{ parseBody }} from "std/http"
type Row = {{ "id": Int32, "name": String }}
type Circle = {{ "kind": "circle", "r": Int32 }}
type Square = {{ "kind": "square", "side": Int32 }}
type Shape = Circle | Square
type Tree = {{ "v": Int32, "kids": Tree[] }}
type Doc = {{ "rows": Row[], "m": {{ String: Row[] }}, "ids": {{ Int32: String }}, "n": Int64[], "pair": [Row, String[]], "shapes": Shape[], "tree": Tree, "other": Row | String, "raw": AnyVal[] }}
val text = "{{\"rows\":[{{\"id\":1,\"name\":\"a\"}}],\"m\":{{\"k\":[{{\"id\":2,\"name\":\"b\"}}]}},\"ids\":{{\"3\":\"c\"}},\"n\":[1,2],\"pair\":[{{\"id\":4,\"name\":\"d\"}},[\"e\"]],\"shapes\":[{{\"kind\":\"circle\",\"r\":1}}],\"tree\":{{\"v\":1,\"kids\":[{{\"v\":2,\"kids\":[]}}]}},\"other\":{{\"id\":5,\"name\":\"f\"}},\"raw\":[[1],{{\"x\":\"y\"}}]}}"
val once = (i: Int32): Null =>
  val doc = Doc.fromJson(parseBody({{ "body": text }}))
  if doc is Error then print(doc)
  else
    push(doc["rows"], {{ "id": i, "name": "new" }})
    print("${{doc}}")
  val bad = Doc.fromJson(parseBody({{ "body": "{{\"rows\":[1]}}" }}))
  print("${{bad}}")
range(0, {n}).for(i => once(i))
"#), "from_json_typed");
}

#[test]
fn test_list_of_records_narrowed_by_is_does_not_leak_per_call() {
    assert_no_per_call_leak(|n| format!(r#"import {{ print }} from "std/io"
import {{ push }} from "std/array"
import {{ range, for, map }} from "std/iter"
import {{ toJson }} from "std/json"
import {{ parseBody }} from "std/http"
import {{ async, await }} from "std/async"
type P = {{ "id": Int32, "name": String }}
type L = P[]
type Doc = {{ "rows": L, "m": {{ String: L }} }}
val text = "{{\"rows\":[{{\"name\":\"a\",\"id\":1}}],\"m\":{{\"k\":[{{\"id\":2,\"name\":\"b\"}}]}}}}"
val extra = "{{\"rows\":[{{\"id\":1,\"name\":\"a\",\"x\":[1]}}],\"m\":{{}}}}"
val pushIt = (l: L): Null => push(l, {{ "id": 9, "name": "n" }})
val use = (s: String): Null =>
  val r = parseBody({{ "body": s }})
  if r is Error then print(r)
  else
    val d: AnyVal = r
    match d
      is Doc =>
        print("${{d["rows"][0]["id"]}} ${{toJson(d["rows"].map(p => p["name"]))}}")
        pushIt(d["rows"])
      else => print("not Doc")
    print(toJson(d))
range(0, {n}).for(i =>
  use(text)
  print("${{await(async(() => use(extra)))}}")
)
"#), "is_record_list");
}

const DIRECT_COMBINATORS_SRC: &str = r#"import { print } from "std/io"
import { some, every, find, filter, findMap, takeWhile, dropWhile, take, drop, flatMap, flatten, dedup, pairwise, sliding, zipWith, intersperse, range, map, for, iterOf } from "std/iter"
import { findLast, findIndex, indexOf, zip, push } from "std/array"
type R = { "n": Int32, "s": String }
val strings = (xs: String[], want: String): Null =>
  val a = xs.some(x => x == want)
  val b = xs.every(x => x != want)
  val c = xs.find(x => x == want)
  val d = xs.findLast(x => x == want)
  val e = xs.findMap(x => if x == want then "${x}!" else null)
  val f = [xs.takeWhile(x => x != want), xs.dropWhile(x => x != want), xs.take(2), xs.drop(2), xs.dedup()]
  val g = xs.flatMap(x => [x, "${x}?"])
  val h = [xs.pairwise(), xs.zip(xs), xs.zipWith(xs, (p, q) => "${p}${q}")]
  val i = [xs.sliding(2), [xs, xs].flatten(), [xs.intersperse(want)]]
  val j = [xs.iterOf().sliding(2), xs.iterOf().pairwise()]
  val k = xs.filter(x => x != want).indexOf(want)
val records = (rs: R[]): Null =>
  val a = rs.filter(r => r["n"] > 1)
  val b = rs.find(r => r["n"] == 2)
  val c = rs.flatMap(r => [r, r])
  val d = [rs.takeWhile(r => r["n"] < 3), rs.drop(1), rs.dedup()]
  val e = [rs.pairwise(), rs.sliding(2), rs.zip(rs)]
val mixed = (us: (Int32 | String)[]): Null =>
  val a = us.find(x => x == "b")
  val b = [us.takeWhile(x => x != "b"), us.dedup(), us.flatMap(x => [x, x])]
  val c = [us.pairwise(), us.sliding(2)]
range(0, {N}).for(i =>
  val xs = range(0, 6).map(n => "s${n / 2}")
  strings(xs, "s1")
  records(range(0, 4).map((n): R => { "n": n, "s": "r${n}" }))
  mixed([1, 1, "b", "b", 2])
)
print("done")
"#;

#[test]
fn test_direct_combinators_over_heap_elements_release_everything() {
    let src = |n: u32| DIRECT_COMBINATORS_SRC.replace("{N}", &n.to_string());
    if let Some(out) = run_asan_case(&src(3), true, true) {
        assert_eq!(out, vec!["done"]);
    }
    assert_no_per_call_leak(src, "direct_combinators");
}

#[test]
fn test_fault_in_a_direct_combinator_callback_releases_everything() {
    assert_no_per_call_leak(
        |n| {
            r#"import { print } from "std/io"
import { some, find, filter, flatMap, takeWhile, findMap, dedup, range, map, for } from "std/iter"
import { async, await } from "std/async"
val run = (which: Int32): Int32 =>
  val xs = range(0, 5).map(i => "s${i}")
  val at = (x: String): Int32 => if x == "s2" then 9 else 0
  if which == 0 then print(xs.some(x => xs[at(x)] == "z"))
  else if which == 1 then print(xs.find(x => xs[at(x)] == "z"))
  else if which == 2 then print(xs.flatMap(x => ["${x}a", xs[at(x)]]))
  else if which == 3 then print(xs.filter(x => xs[at(x)] == x))
  else if which == 4 then print(xs.takeWhile(x => xs[at(x)] != "z"))
  else print(xs.findMap(x => if xs[at(x)] == "z" then x else null))
  return 0
range(0, {N}).for(i =>
  range(0, 6).for(which =>
    val r = await(async(() => run(which)))
    return if !(r is Error) then print("no fault")
  )
)
print("done")
"#
            .replace("{N}", &n.to_string())
        },
        "direct_combinator_fault",
    );
}

#[test]
fn test_destructuring_a_record_of_a_type_parameter_does_not_leak() {
    let src = r#"import { print } from "std/io"
type R = { "n": Int32 }
val g = <T>(a: T, b: T): Null =>
  val h = { "p": a, "q": b }
  val { "p": x, "q": y } = h
  print([x, y])
val r: R = { "n": 1 }
g(r, { "n": 2 })
"#;
    let want = vec![r#"[{"n": 1}, {"n": 2}]"#.to_string()];
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_pushing_a_field_of_a_nullable_record_of_a_type_parameter_does_not_leak() {
    let src = r#"import { print } from "std/io"
import { push } from "std/array"
type R = { "n": Int32 }
val g = <T>(a: T): Null =>
  val m: { String: { "p": T } } = {}
  m["k"] = { "p": a }
  val e = m["k"]
  val l: T[] = []
  if e != null then l.push(e["p"])
  print(l)
  null
val r: R = { "n": 1 }
g(r)
g(r)
"#;
    let want = vec![r#"[{"n": 1}]"#.to_string(); 2];
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_destructuring_an_array_of_records_out_of_a_generic_object_does_not_leak() {
    let src = r#"import { print } from "std/io"
type R = { "n": Int32, "s": String }
val g = <T>(a: T): Null =>
  val h = { "p": { "r": a }, "q": [a, a] }
  val { "p": t, "q": v } = h
  print(t)
  print(v)

val r: R = { "n": 1, "s": "x" }
g(r)
g(r)
"#;
    let line = r#"[{"n": 1, "s": "x"}, {"n": 1, "s": "x"}]"#;
    let want = vec![r#"{"r": {"n": 1, "s": "x"}}"#.to_string(), line.to_string(), r#"{"r": {"n": 1, "s": "x"}}"#.to_string(), line.to_string()];
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

/// A stream callback's position is boxed for the call. Past the cached small integers the box is
/// allocated, so it has to be freed after the callback returns.
#[test]
fn stream_callback_positions_do_not_leak() {
    let source = r#"import { print } from "std/io"
import { count, map, filter, take, reduce, for } from "std/iter"
var seen = 0
count(0).map((x, i) => i).filter(x => x % 2 == 0).take(40000).for((x, i) => seen = seen + 1)
val total = count(0).take(80000).reduce(0, (acc, x) => acc + 1)
print("${seen} ${total}")
"#;
    let Some((live, _)) = leak_counts_with_leak_runtime_env(source, "stream_positions", &[]) else { return };
    assert!(live < 16, "stream pipeline leaks per element: live_allocs={live}");
    assert_eq!(run(source), vec!["40000 80000"]);
}

const STREAM_FOLD_ACCUMULATORS: &str = r##"import { print } from "std/io"
import { range, count, take, map, reduce, for } from "std/iter"
type R = { "a": Int32 }
type T = { "k": "leaf", "v": Int32 } | { "k": "node", "l": T, "r": T }
val leaf: T = { "k": "leaf", "v": 7 }
val anySeed: AnyVal = [1, "x"]
val unionSeed: Int32 | String = "s${1}"
val rec: R | Null = { "a": 5 }
val none: R | Null = null
val xs: Int32[] = [9]

val run = (leafP: T, a: AnyVal, u: Int32 | String, r: R | Null, l: Int32[]) =>
  print(count(0).take(2).reduce(leafP, (acc: T, x: AnyVal): T => { "k": "node", "l": acc, "r": leafP }))
  print(count(0).take(0).reduce(leafP, (acc: T, x: AnyVal): T => acc))
  print(count(0).take(2).reduce(a, (acc: AnyVal, x: AnyVal): AnyVal => [acc, x]))
  print(count(0).take(0).reduce(a, (acc: AnyVal, x: AnyVal): AnyVal => acc))
  print(count(0).take(2).reduce(u, (acc: Int32 | String, x: AnyVal): Int32 | String => "${acc}+"))
  print(count(0).take(0).reduce(u, (acc: Int32 | String, x: AnyVal): Int32 | String => acc))
  print(count(0).take(2).reduce(r, (acc: R | Null, x: AnyVal): R | Null => acc))
  print(count(0).take(2).reduce(r, (acc: R | Null, x: AnyVal): R | Null => { "a": 1 }))
  print(count(0).take(2).reduce(l, (acc: Int32[], x: AnyVal): Int32[] => [...acc, 1]))
  print("${leafP} ${a} ${u} ${r} ${l}")
  return null

range(0, 3).for(i => run(leaf, anySeed, unionSeed, rec, xs))
run(leaf, anySeed, unionSeed, none, xs)
print("${leaf} ${anySeed} ${unionSeed} ${rec} ${xs}")
print(count(0).take(2).reduce(rec, (acc: R | Null, x: AnyVal): R | Null => acc))
var keep: AnyVal = anySeed
keep = count(0).take(2).reduce(keep, (acc: AnyVal, x: AnyVal): AnyVal => keep)
print("${keep} ${anySeed}")

val tnone: T | Null = null
print(count(0).take(1).reduce(tnone, (acc: T | Null, x: AnyVal): T | Null => leaf))
print(count(0).take(2).reduce(leaf, (acc: T, x: AnyVal): T => acc))
print(count(0).take(2).reduce(unionSeed, (acc: Int32 | String, x: AnyVal): Int32 | String => 3))
print([1].map(i => count(0).take(i).reduce(anySeed, (acc: AnyVal, x: AnyVal): AnyVal => x)))
"##;

/// A stream `reduce` takes its initial accumulator's box whole: an `AnyVal`, union, nullable or sum
/// seed, borrowed from a parameter or a module binding, is still intact afterwards.
#[test]
fn stream_reduce_takes_a_union_accumulator() {
    let out = run_rc_strict(STREAM_FOLD_ACCUMULATORS);
    let want = [
        r##"{"k": "node", "l": {"k": "node", "l": {"k": "leaf", "v": 7}, "r": {"k": "leaf", "v": 7}}, "r": {"k": "leaf", "v": 7}}"##,
        r##"{"k": "leaf", "v": 7}"##,
        r##"[[[1, "x"], 0], 1]"##,
        r##"[1, "x"]"##,
        r##"s1++"##,
        r##"s1"##,
        r##"{"a": 5}"##,
        r##"{"a": 1}"##,
        r##"[9, 1, 1]"##,
        r##"{"k": "leaf", "v": 7} [1, "x"] s1 {"a": 5} [9]"##,
        r##"{"k": "node", "l": {"k": "node", "l": {"k": "leaf", "v": 7}, "r": {"k": "leaf", "v": 7}}, "r": {"k": "leaf", "v": 7}}"##,
        r##"{"k": "leaf", "v": 7}"##,
        r##"[[[1, "x"], 0], 1]"##,
        r##"[1, "x"]"##,
        r##"s1++"##,
        r##"s1"##,
        r##"{"a": 5}"##,
        r##"{"a": 1}"##,
        r##"[9, 1, 1]"##,
        r##"{"k": "leaf", "v": 7} [1, "x"] s1 {"a": 5} [9]"##,
        r##"{"k": "node", "l": {"k": "node", "l": {"k": "leaf", "v": 7}, "r": {"k": "leaf", "v": 7}}, "r": {"k": "leaf", "v": 7}}"##,
        r##"{"k": "leaf", "v": 7}"##,
        r##"[[[1, "x"], 0], 1]"##,
        r##"[1, "x"]"##,
        r##"s1++"##,
        r##"s1"##,
        r##"{"a": 5}"##,
        r##"{"a": 1}"##,
        r##"[9, 1, 1]"##,
        r##"{"k": "leaf", "v": 7} [1, "x"] s1 {"a": 5} [9]"##,
        r##"{"k": "node", "l": {"k": "node", "l": {"k": "leaf", "v": 7}, "r": {"k": "leaf", "v": 7}}, "r": {"k": "leaf", "v": 7}}"##,
        r##"{"k": "leaf", "v": 7}"##,
        r##"[[[1, "x"], 0], 1]"##,
        r##"[1, "x"]"##,
        r##"s1++"##,
        r##"s1"##,
        r##"null"##,
        r##"{"a": 1}"##,
        r##"[9, 1, 1]"##,
        r##"{"k": "leaf", "v": 7} [1, "x"] s1 null [9]"##,
        r##"{"k": "leaf", "v": 7} [1, "x"] s1 {"a": 5} [9]"##,
        r##"{"a": 5}"##,
        r##"[1, "x"] [1, "x"]"##,
        r##"{"k": "leaf", "v": 7}"##,
        r##"{"k": "leaf", "v": 7}"##,
        r##"3"##,
        r##"[0]"##,
    ];
    assert_eq!(out, want);
    let Some((live, _)) = leak_counts_with_leak_runtime_env(STREAM_FOLD_ACCUMULATORS, "stream_fold", &[]) else { return };
    assert!(live < 64, "stream reduce leaks: live_allocs={live}");
}

/// A union element read that never leaves the function is read into stack storage, which holds its own
/// reference: it survives a write to its slot, a value that is kept is cloned, and nothing leaks.
#[test]
fn test_union_list_element_read_into_stack_storage() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for, map, reduce }} from "std/iter"
import {{ push, length }} from "std/array"

type R = {{ "n": Int32, "name": String }}

val kind = (v: R | String): Int32 =>
  return match v
    has {{ n }} => n
    else => 1

val keep = (v: R | String): R | String => v

val round = (i: Int32): Int32 =>
  val xs: (R | String)[] = [{{ "n": i, "name": "a${{i}}" }}, "s${{i}}"]
  val fs: (Float64 | Null)[] = [1.5, null]
  val anys: AnyVal[] = ["t${{i}}", 70000 + i, [i]]
  var total = 0
  val kept: (R | String)[] = []
  range(0, 2).for(k =>
    total = total + kind(xs[k])
    kept.push(keep(xs[k]))
    if fs[k] is Float64 then
      total = total + 1
  )
  range(0, 3).for(k => total = total + (if anys[k] is String then 1 else 2))
  val rs: (R | Null)[] = [{{ "n": i, "name": "r${{i}}" }}, null]
  range(0, 2).for(k => total = total + (if rs[k] is Null then 1 else 0))
  xs[0] = "gone"
  return total + kept.length()

print("${{range(0, {n}).reduce(0, (a, i) => (a + round(i)) % 100000)}}")
"#
        )
    };
    assert_eq!(run(&prog(4)), vec!["46"]);
    assert!(build_ir(&prog(4)).contains("@lin_array_get_value("), "the element read no longer uses stack storage");
    assert_no_per_call_leak(prog, "union_elem_stack");
}

/// A list element read into stack storage does not depend on its slot: the list is overwritten, grown
/// past its capacity and emptied while the element is in use, the element is written through, and an
/// element that is stored, returned or captured outlives the list.
#[test]
fn test_union_list_element_outlives_a_change_to_its_slot() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for, map, reduce }} from "std/iter"
import {{ toString }} from "std/string"
import {{ push, reverse, length }} from "std/array"

type R = {{ "n": Int32, "name": String }}
type P = {{ "x": String }}
type U = R | P
type S = R | String

val text = (v: S): String =>
  return match v
    has {{ name }} => name
    else => "${{v}}"

val grow = (xs: S[], v: S, i: Int32): String =>
  xs[0] = "gone${{i}}"
  range(0, 40).for(k => xs.push("g${{k}}"))
  return text(v)

val moved = (xs: S[], v: S): String =>
  xs.reverse()
  xs[0] = 1.toString()
  xs[1] = 2.toString()
  return text(v)

val write = (v: U): Null =>
  match v
    has {{ n }} => v["n"] = n + 1
    else => v["x"] = "w"

val same = (v: S): S => v

val fresh = (i: Int32): S[] => [{{ "n": i, "name": "r${{i}}" }}, "s${{i}}"]

val round = (i: Int32): Int32 =>
  val a = fresh(i)
  val g = grow(a, a[0], i)
  val b = fresh(i)
  val e = moved(b, b[1])
  val us: U[] = [{{ "n": i, "name": "u${{i}}" }}, {{ "x": "p${{i}}" }}]
  write(us[0])
  write(us[1])
  val stored: S[] = []
  var held: S = "none"
  var later: (() => String)[] = []
  val c = fresh(i)
  range(0, 2).for(k =>
    stored.push(c[k])
    held = same(c[k])
    val v = c[k]
    later.push(() => text(v))
    c[k] = "over"
  )
  val anys: (String | Int32 | Null)[] = ["a${{i}}", 70000 + i, null]
  val floats: (Float64 | Null)[] = [2.5, null]
  val maybe: (R | Null)[] = [{{ "n": i, "name": "m${{i}}" }}, null]
  val m = maybe[0]
  maybe[0] = null
  val first = anys[0]
  anys[0] = 1
  if i == 0 then
    print("${{g}} ${{e}} ${{us}}")
    print("${{stored}} ${{held}} ${{later[0]()}} ${{later[1]()}} ${{c}}")
    print("${{m}} ${{first}} ${{anys}} ${{floats[0]}} ${{floats[1]}}")
  return g.length() + e.length() + stored.length() + later.length() + (if anys[1] is Int32 then 1 else 0)

print("${{range(0, {n}).reduce(0, (acc, i) => (acc + round(i)) % 100000)}}")
"#
        )
    };
    let want = [
        r#"r0 s0 [{"n": 1, "name": "u0"}, {"x": "w"}]"#,
        r#"[{"n": 0, "name": "r0"}, "s0"] s0 r0 s0 ["over", "over"]"#,
        r#"{"n": 0, "name": "m0"} a0 [1, 70000, null] 2.5 null"#,
        "36",
    ];
    assert_eq!(run(&prog(4)), want);
    assert!(build_ir(&prog(4)).contains("@lin_array_get_value("), "the element reads no longer use stack storage");
    assert_no_per_call_leak(prog, "union_elem_slot");
}

/// `values(m)` and `entries(m)` loops over union values read the map as they go, into stack storage,
/// and a value the body stores or returns keeps its own reference.
#[test]
fn test_union_map_values_loop_reads_the_map_without_a_list() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for, map, filter, reduce, some, every, find }} from "std/iter"
import {{ values, entries }} from "std/object"
import {{ push, length }} from "std/array"

type R = {{ "n": Int32, "name": String }}

val show = (v: R | String): String => if v is String then v else v["name"]
val size = (v: R | String): Int32 => if v is String then 1 else v["n"]

val keep = (m: {{ String: R | String }}): R | String | Null => m.values().find(v => v is R)

val round = (i: Int32): String =>
  val m: {{ String: R | String }} = {{ "a": "s${{i}}", "b": {{ "n": i, "name": "r${{i}}" }} }}
  val kept: (R | String)[] = []
  m.values().for(v => kept.push(v))
  m.entries().for(([k, v]) => kept.push(v))
  val big = m.values().filter(v => v is R)
  val total = m.values().map(v => size(v)).reduce(0, (a, x) => a + x)
  val hit = m.values().some(v => v is String)
  val all = m.values().every(v => v is R)
  val first = keep(m)
  val text = m.values().reduce("", (a, v) => "${{a}}${{show(v)}};")
  val e: {{ String: R | String }} = {{}}
  e.values().for(v => kept.push(v))
  val none = e.values().map(v => show(v)).length()
  val tail = if first == null then "" else show(first)
  val list = m.values()
  m["a"] = "changed"
  list.push("more")
  val listed = list.reduce("", (a, v) => "${{a}}${{show(v)}},")
  return "${{listed}}${{text}}${{kept.length()}},${{big.length()}},${{total}},${{hit}},${{all}},${{tail}},${{none}}"

print(range(0, {n}).map(i => round(i)).reduce("", (a, s) => s))
print(round(7))
"#
        )
    };
    assert_eq!(run(&prog(4)), vec!["s3,r3,more,s3;r3;4,1,4,true,false,r3,0", "s7,r7,more,s7;r7;4,1,8,true,false,r7,0"]);
    let ir = build_ir(&prog(4));
    assert!(ir.contains("@lin_map_raw_value_words("), "the value read no longer uses stack storage");
    assert!(ir.contains("@lin_map_values("), "`values` of a union map boxes each value again");
    // The function's closure entries are the only callers left.
    let mut function = "";
    for line in ir.lines() {
        if line.starts_with("define ") {
            function = line;
        }
        let calls = line.contains("call ") && line.contains("@\"values$");
        let entry = function.contains("__cls_wrap") || function.contains("__cls_typed");
        assert!(!calls || entry, "a values() loop builds the list again: {line}");
    }
    assert_no_per_call_leak(prog, "union_values_loop");
}

/// A loop over `values(m)` sees the map as it was when `values` was called: a body that changes the
/// map, through any name for it, or that replaces the variable holding it, walks a list.
#[test]
fn test_union_map_values_loop_that_changes_the_map() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for, map, reduce }} from "std/iter"
import {{ values, entries }} from "std/object"

type R = {{ "n": Int32 }}

val show = (v: R | String): String => if v is String then v else "R${{v["n"]}}"
val all = (m: {{ String: R | String }}): String => m.values().reduce("", (a, v) => "${{a}}${{show(v)}};")

val round = (i: Int32): String =>
  val m: {{ String: R | String }} = {{ "b": {{ "n": i }}, "a": "x${{i}}" }}
  val other = m
  var seen = ""
  m.values().for(v =>
    other["b"] = "new${{i}}"
    other["a"] = {{ "n": 9 }}
    other["c${{show(v)}}"] = "added"
    seen = "${{seen}}${{show(v)}};"
  )
  var w: {{ String: R | String }} = {{ "p": "p${{i}}", "q": "q${{i}}" }}
  w.values().for(v =>
    w = {{ "z": "z" }}
    seen = "${{seen}}${{show(v)}};"
  )
  var u: {{ String: R | String }} = {{ "p": "p${{i}}", "q": {{ "n": i }} }}
  u.values().for(v =>
    u = {{}}
    seen = "${{seen}}${{show(v)}};"
  )
  m.values().for(v => if v is R then v["n"] = v["n"] + 1 else null)
  return "${{seen}}${{all(m)}}"

print(range(0, {n}).map(i => round(i)).reduce("", (a, s) => s))
"#
        )
    };
    assert_eq!(run(&prog(4)), vec!["R3;x3;p3;q3;p3;R3;new3;R10;added;added;"]);
    assert_no_per_call_leak(prog, "union_values_changed");
    if let Some(out) = run_asan_case(&prog(4), true, true) {
        assert_eq!(out, vec!["R3;x3;p3;q3;p3;R3;new3;R10;added;added;"]);
    }
}

#[test]
fn test_union_tuple_element_read_into_stack_storage() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, map, reduce }} from "std/iter"
import {{ push, length }} from "std/array"

type R = {{ "n": Int32, "name": String }}

val size = (v: R | String): Int32 => if v is String then 1 else v["n"]

val round = (i: Int32): String =>
  val t: [Int32, R | String, R | String] = [i, {{ "n": i, "name": "r${{i}}" }}, "s${{i}}"]
  val kept: (R | String)[] = []
  val total = size(t[1]) + size(t[2])
  kept.push(t[1])
  kept.push(t[2])
  return "${{total}} ${{kept}}"

print(range(0, {n}).map(i => round(i)).reduce("", (a, s) => s))
"#
        )
    };
    assert_eq!(run(&prog(4)), vec![r#"4 [{"n": 3, "name": "r3"}, "s3"]"#]);
    assert!(build_ir(&prog(4)).contains("@lin_array_get_value("), "the tuple read boxes its element again");
    assert_no_per_call_leak(prog, "union_tuple_stack");
    if let Some(out) = run_asan_case(&prog(4), true, true) {
        assert_eq!(out, vec![r#"4 [{"n": 3, "name": "r3"}, "s3"]"#]);
    }
}

/// `keys(m)` and `values(m)` loops over strings and numbers walk the map, unless a callback writes a
/// map, and see the map as it was when the list would have been made.
#[test]
fn test_map_key_and_value_walks_without_a_list() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for, map, filter, reduce, find, some, every }} from "std/iter"
import {{ values, keys }} from "std/object"
import {{ push, length }} from "std/array"

type R = {{ "n": Int32, "s": String }}

val f = (i: Int32): String =>
  val rs: {{ String: R }} = {{ "a": {{ "n": i, "s": "a${{i}}" }}, "b": {{ "n": i + 1, "s": "b${{i}}" }} }}
  val ss: {{ String: String }} = {{ "a": "x${{i}}", "b": "y${{i}}" }}
  val ns: {{ Int32: String }} = {{ 7: "seven", 3: "s${{i}}" }}
  val strs: String[] = []
  ss.values().for(v => strs.push(v))
  ss.keys().for(k => strs.push(k))
  val one = ss.values().find(v => v == "y${{i}}")
  val key = ss.keys().find(k => ss[k] == "x${{i}}")
  val long = ss.values().map(v => "${{v}}!")
  val tagged = ss.keys().map(k => "${{k}}=${{ss[k]}}")
  val onlyB = ss.keys().filter(k => k == "b")
  val sum = rs.keys().map(k => (rs[k] ?? {{ "n": 0, "s": "" }})["n"]).reduce(0, (a, n) => a + n)
  val text = ns.values().reduce("", (a, v) => "${{a}}${{v}}")
  val ids = ns.keys().map(k => k + 1)
  val all = ss.values().every(v => v != "")
  val has3 = ns.keys().some(k => k == 3)
  var m: {{ String: String }} = {{ "p": "p${{i}}", "q": "q${{i}}" }}
  var seen = ""
  m.values().for(v =>
    m = {{}}
    seen = "${{seen}}${{v}};"
  )
  var n: {{ String: String }} = {{ "p": "p${{i}}", "q": "q${{i}}" }}
  n.keys().for(k =>
    n = {{}}
    seen = "${{seen}}${{k}};"
  )
  val w: {{ String: String }} = {{ "p": "p${{i}}", "q": "q${{i}}" }}
  w.keys().for(k =>
    w["p"] = "new"
    w["z${{k}}"] = k
    seen = "${{seen}}${{k}};"
  )
  w.values().for(v =>
    w["q"] = "newer"
    seen = "${{seen}}${{v}};"
  )
  val e: {{ String: String }} = {{}}
  e.keys().for(k => strs.push(k))
  return "${{strs}} ${{one}} ${{key}} ${{long}} ${{tagged}} ${{onlyB}} ${{sum}} ${{text}} ${{ids}} ${{all}} ${{has3}} ${{seen}}"

print(range(0, {n}).map(i => f(i)).reduce("", (a, s) => s))
"#
        )
    };
    let expected = vec![r#"["x1", "y1", "a", "b"] y1 a ["x1!", "y1!"] ["a=x1", "b=y1"] ["b"] 3 sevens1 [8, 4] true true p1;q1;p;q;p;q;new;q1;p;q;"#];
    assert_eq!(run(&prog(2)), expected);
    let ir = build_ir(&prog(2));
    assert!(ir.contains("@lin_map_key_str_borrow("), "a keys() loop builds the list again");
    assert!(ir.contains("@lin_map_value_str_borrow("), "a values() loop builds the list again");
    assert_no_per_call_leak(prog, "map_walks");
    if let Some(out) = run_asan_case(&prog(2), true, true) {
        assert_eq!(out, expected);
    }
}

/// `at` is the plain read with its bounds rule, for every kind of element, and a boxed result is read
/// into stack storage.
#[test]
fn test_list_at_reads_the_element() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, map, reduce }} from "std/iter"
import {{ at, push }} from "std/array"

type A = {{ "type": "a", "x": Int32 }}
type B = {{ "type": "b", "y": String }}
type R = {{ "n": Int32 }}
type S = {{ "s": String }}

var order = ""
val say = (c: String, v: Int32): Int32 =>
  order = c
  return v

val f = (i: Int32): String =>
  val us: (R | String)[] = [{{ "n": i }}, "s${{i}}"]
  val sums: (A | B)[] = [{{ "type": "a", "x": i }}, {{ "type": "b", "y": "y${{i}}" }}]
  val rn: (R | Null)[] = [{{ "n": i }}, null]
  val rs: (R | S)[] = [{{ "n": i }}, {{ "s": "s${{i}}" }}]
  val ints: Int32[] = [i, i + 1]
  val fs: (Float64 | Null)[] = [1.5, null]
  val anys: AnyVal[] = [i, "q", [1]]
  val strs: String[] = ["a${{i}}", "b${{i}}"]
  val records: R[] = [{{ "n": i }}]
  val lists: Int32[][] = [[i]]
  val empty: String[] = []
  val kept: String[] = []
  val last = strs.at(-1)
  if last != null then kept.push(last)
  val r = records.at(0)
  if r != null then r["n"] = r["n"] + 10
  val l = lists.at(0)
  if l != null then l.push(5)
  val out = "${{us.at(0)}} ${{us.at(-1)}} ${{us.at(2)}} ${{us.at(-3)}} ${{sums.at(-1)}} ${{sums.at(5)}} ${{rn.at(0)}} ${{rn.at(1)}} ${{rs.at(1)}} ${{ints.at(-1)}} ${{ints.at(2)}} ${{ints.at(9, -1)}} ${{ints.at(1, say("d", 7))}} ${{fs.at(0)}} ${{anys.at(1)}} ${{anys.at(-1)}} ${{anys.at(7)}} ${{strs.at(5, "none")}} ${{strs.at(9, 3)}} ${{empty.at(0)}} ${{empty.at(-1)}} ${{[10, 20].at(say("i", -2), say("e", 0))}} ${{order}}"
  strs[1] = "gone"
  return "${{out}} ${{records}} ${{lists}} ${{kept}}"

print(range(0, {n}).map(i => f(i)).reduce("", (a, s) => s))
"#
        )
    };
    let expected = vec![r#"{"n": 1} s1 null null {"type": "b", "y": "y1"} null {"n": 1} null {"s": "s1"} 2 null -1 2 1.5 q [1] null none 3 null null 10 e [{"n": 11}] [[1, 5]] ["b1"]"#];
    assert_eq!(run(&prog(2)), expected);
    assert!(build_ir(&prog(2)).contains("@lin_array_at_value("), "`at` boxes its element again");
    assert_no_per_call_leak(prog, "list_at");
    if let Some(out) = run_asan_case(&prog(2), true, true) {
        assert_eq!(out, expected);
    }
}

/// A value a global record was initialised with is immortal, so overwriting it must not be reported as
/// a leak, in a program with no threads as well (#1235).
#[test]
fn replacing_a_value_held_by_an_imported_global_record_is_not_a_leak() {
    let lib = r#"export val st: { "xs": Int32[], "s": String[] } = { "xs": [10, 20, 30], "s": ["a"] }
export val swap = (n: Int32, x: Int32): Int32 =>
  st["xs"] = [x, n]
  st["s"] = ["b"]
  return x + n
export val swapper = swap(1,)
"#;
    let src = r#"import { print } from "std/io"
import { swapper } from "./{LIB}"
print(swapper(3))
"#;
    for asan in [false, true] {
        if let Some(out) = run_asan_case_lib(src, Some(lib), asan, asan) {
            assert_eq!(out, vec!["4"], "asan={asan}");
        }
    }
}

// A sum held in a record field and reached through a `T`, or read as an `AnyVal`, is boxed: the box
// was never released.
#[test]
fn test_reading_a_sum_field_as_a_boxed_value_does_not_leak_per_call() {
    let bodies = [
        "y[\"f\"][\"n\"] = 7",
        "y[\"d\"][\"g\"][\"n\"] = 7",
        "print(toString(y[\"f\"]))",
        "val a: AnyVal = y[\"f\"]\n  print(toString(a))",
    ];
    for (index, body) in bodies.iter().enumerate() {
        assert_no_per_call_leak(
            |n| {
                format!(
                    "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\nimport {{ for, range }} from \"std/iter\"\ntype S = {{ \"t\": \"a\", \"n\": Int32 }} | {{ \"t\": \"b\", \"n\": Int32 }}\ntype H = {{ \"f\": S, \"d\": {{ \"g\": S }} }}\nval poke = <T>(x: T): Null =>\n  var y = x\n  {body}\n  return null\nval h: H = {{ \"f\": {{ \"t\": \"a\", \"n\": 1 }}, \"d\": {{ \"g\": {{ \"t\": \"b\", \"n\": 2 }} }} }}\nrange(0, {n}).for(i => poke(h))\nprint(toString(h))\n"
                )
            },
            &format!("sum_field_boxed_read_{index}"),
        );
    }
}

// A record with no packed layout (recursive through a union) read out of a list or tuple is a
// fresh reference on the map, which was treated as borrowed and never released (#1283).
#[test]
fn test_reading_a_recursive_record_out_of_a_list_or_tuple_does_not_leak_per_call() {
    const LIT: &str = r#"{ "n": 0, "in": 1, "x": "s${i}" }"#;
    let reads = [
        "val b: D[] = [LIT]\n  val d = b[0]\n  if d != null then d[\"in\"] = 5\n  print(b)",
        "val w: { \"w\": D[] } = { \"w\": [LIT] }\n  print(w[\"w\"][0])",
        "val t: [D, Int32] = [LIT, 2]\n  print(t[0])",
        "val b: D[] = [LIT, LIT]\n  val [p, q] = b\n  print(p)\n  print(q)",
        "val b: D[] = [LIT, LIT]\n  b.for(d => print(d[\"n\"]))\n  print(b.map(d => d))\n  print(b.at(-1))",
        "val b: D[] = [LIT, LIT]\n  match b\n    is [one, ...others] =>\n      print(one)\n      print(others)\n    else => print(b)",
        "val mk = (): D | Null =>\n    val b: D[] = [LIT]\n    return b[0]\n  print(mk())",
    ];
    for (index, body) in reads.iter().enumerate() {
        let body = body.replace("LIT", LIT);
        assert_no_per_call_leak(
            |n| {
                format!(
                    "import {{ print }} from \"std/io\"\nimport {{ at }} from \"std/array\"\nimport {{ for, range, map }} from \"std/iter\"\ntype D = {{ \"n\": Int32, \"in\": D[] | Int32, \"x\": String }}\nval f = (i: Int32): Null =>\n  {body}\n  return null\nrange(0, {n}).for(f)\n"
                )
            },
            &format!("recursive_record_element_{index}"),
        );
    }
}

// #1286 and #1256: a list literal holding a self-referencing record leaked it once an element was read.
#[test]
fn test_reading_an_element_of_a_list_of_self_referencing_records_does_not_leak() {
    let programs = [
        "type D = { \"c\": D[] | Int32, \"n\": Int32 }\nval mk = (v: Int32): D => { \"c\": v, \"n\": v }\nval go = (i: Int32): Null =>\n  val e = mk(i)\n  val got = [e]\n  print(got[0][\"n\"])\n  return null\n",
        "type Q = { \"t\": \"q\" }\ntype N = { \"t\": \"p\", \"k\": U | Null, \"n\": Int32 }\ntype U = N | Q\nval go = (i: Int32): Null =>\n  val x: N = { \"t\": \"p\", \"k\": null, \"n\": i }\n  val box: N[] = [x]\n  val x2 = box[0]\n  print(\"${x2}\")\n  return null\n",
    ];
    for (index, program) in programs.iter().enumerate() {
        assert_no_per_call_leak(
            |n| format!("import {{ print }} from \"std/io\"\nimport {{ for, range }} from \"std/iter\"\n{program}range(0, {n}).for(go)\n"),
            &format!("self_referencing_record_element_{index}"),
        );
    }
}

// #1276: a list converted to another layout while its record is converted is a new reference, which
// the new record's slot took again.
#[test]
fn test_converting_a_record_that_holds_a_list_does_not_leak() {
    let bodies = [
        "val t: T = { \"v\": i, \"kids\": [{ \"v\": 2, \"kids\": [] }] }\n  val x: T | String = t\n  if x is T then\n    val w: WT = x\n    w[\"v\"] = \"text\"\n    print(toString(w))\n  print(toString(t))",
        "val e = el(i)\n  val h: H = { \"xs\": [e] }\n  print(toString(h))",
        "val a: { \"xs\": [Int32, Int32] } = { \"xs\": [1, i] }\n  val b: { \"xs\": Int32[] } = a\n  print(toString(b))",
    ];
    for (index, body) in bodies.iter().enumerate() {
        assert_no_per_call_leak(
            |n| {
                format!(
                    "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\nimport {{ for, range }} from \"std/iter\"\ntype T = {{ \"v\": Int32, \"kids\": T[] }}\ntype WT = {{ \"v\": Int32 | String, \"kids\": T[] }}\ntype H = {{ \"xs\": T[] }}\nval el = (i: Int32): T => {{ \"v\": i, \"kids\": [] }}\nval f = (i: Int32): Null =>\n  {body}\n  return null\nrange(0, {n}).for(f)\n"
                )
            },
            &format!("record_conversion_list_field_{index}"),
        );
    }
}

// #1333: a record narrowed out of a union element and passed as its record type is copied, list field
// included, and the copy of the list was retained once more than it was released.
#[test]
fn test_passing_a_copy_of_a_narrowed_recursive_record_does_not_leak() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"import {{ print }} from "std/io"
import {{ for, range }} from "std/iter"
type Leaf = {{ "type": "leaf", "n": Int32 }}
type Node = {{ "type": "node", "f0": Tree[], "u": 1 | 2, "n": Int32 }}
type Tree = Leaf | Node
type Other = {{ "o": Int32 }}
val set = (x: Node): Null =>
  x["u"] = 1
val f = (i: Int32): Null =>
  val v1: Node = {{ "type": "node", "f0": [{{ "type": "leaf", "n": i }}], "u": 1, "n": 1 }}
  val mk = (): [Tree | Other | Null, Int32] => [v1, 2]
  val g = mk()[0]
  if g is Node then
    set(g)
    print("${{g["n"]}}")
  return null
range(0, {n}).for(f)
"#
            )
        },
        "copied_narrowed_recursive_record",
    );
}

// A value read along a chain of nullable records is used after calls. It may stay a view only where
// nothing run in between can drop it: here each call reassigns a variable it was read from (directly,
// through a closure or a function value), overwrites the list or map entry holding it, or clears the
// record it was read out of (through another name, a nested record or AnyVal); or the value outlives
// the read by being returned, stored, captured, used on every turn of a loop or left by a fault.
#[test]
fn test_a_chain_value_read_before_a_call_survives_it() {
    let src = r#"
import { print } from "std/io"
import { for, range } from "std/iter"
import { length, push, set, pop, removeAt, insertAt } from "std/array"
import { async, await } from "std/async"

type Tls = { "cert": String | Null, "port": Int32 }
type Server = { "tls": Tls | Null }
type Config = { "server": Server | Null }

val make = (i: Int32): Config => { "server": { "tls": { "cert": "certificate number ${i}", "port": i } } }
val churn = (i: Int32): Int32 =>
  val junk = make(i + 5000)
  return junk["server"]["tls"]["port"] ?? 0

var total = 0
var live: Config = make(0)
val replaceGlobal = (i: Int32): Null =>
  live = make(i + 100)
  return null

val rows: Config[] = []
val popRows = (): Null =>
  rows.pop()
  return null
val removeRows = (): Null =>
  rows.removeAt(0)
  return null
val shiftRows = (i: Int32): Null =>
  rows.insertAt(0, make(i + 700))
  rows.removeAt(1)
  return null
val byName: { String: Config } = {}
val overwriteEntry = (i: Int32): Null =>
  byName["k"] = make(i + 600)
  return null
val overwriteRows = (i: Int32): Null =>
  rows.set(0, make(i + 200))
  return null

val clear = (c: Config): Null =>
  c["server"] = null
val clearTls = (s: Server | Null): Null =>
  if s != null then s["tls"] = null
  return null
val clearDynamic = (a: AnyVal): Null =>
  if a is Config then a["server"] = null
  return null
val apply = (f: () => Null): Null => f()

val globalRoot = (i: Int32): Null =>
  live = make(i)
  val kept = live["server"]["tls"]["cert"]
  replaceGlobal(i)
  val x = churn(i)
  if kept != null then total = total + length(kept)

val closureRoot = (i: Int32): Null =>
  var local = make(i)
  val replace = (): Null =>
    local = make(i + 300)
    return null
  val kept = local["server"]["tls"]["cert"]
  replace()
  val x = churn(i)
  if kept != null then total = total + length(kept)
  val again = local["server"]["tls"]["cert"]
  apply(replace)
  val y = churn(i)
  if again != null then total = total + length(again)

val listPop = (i: Int32): Null =>
  if rows.length() == 0 then rows.push(make(i)) else rows.set(0, make(i))
  val third = rows[0]["server"]["tls"]["cert"]
  overwriteRows(i)
  val z = churn(i)
  if third != null then total = total + length(third)
  rows.push(make(i + 10))
  val popped = rows[rows.length() - 1]["server"]["tls"]["cert"]
  popRows()
  val p = churn(i)
  if popped != null then total = total + length(popped)
  rows.push(make(i + 20))
  val removed = rows[0]["server"]["tls"]["cert"]
  removeRows()
  val q = churn(i)
  if removed != null then total = total + length(removed)
  val shifted = rows[0]["server"]["tls"]["cert"]
  shiftRows(i)
  val r = churn(i)
  if shifted != null then total = total + length(shifted)
  byName["k"] = make(i)
  val entry = byName["k"]["server"]["tls"]["cert"]
  overwriteEntry(i)
  val w = churn(i)
  if entry != null then total = total + length(entry)

val parentWrite = (i: Int32): Null =>
  val c = make(i)
  val other = c
  val kept = c["server"]["tls"]["cert"]
  clear(other)
  val x = churn(i)
  if kept != null then total = total + length(kept)
  val d = make(i + 1)
  val nested = d["server"]["tls"]["cert"]
  clearTls(d["server"])
  val y = churn(i)
  if nested != null then total = total + length(nested)
  val e = make(i + 2)
  val dynamic = e["server"]["tls"]["cert"]
  clearDynamic(e)
  val z = churn(i)
  if dynamic != null then total = total + length(dynamic)

val returned = (i: Int32): String | Null =>
  var local = make(i)
  val kept = local["server"]["tls"]["cert"]
  val x = churn(i)
  local = make(i + 400)
  if i % 2 == 0 then return kept
  val y = churn(i)
  return kept

val stored = (i: Int32): Null =>
  val out: (String | Null)[] = []
  var local = make(i)
  val kept = local["server"]["tls"]["cert"]
  val x = churn(i)
  out.push(kept)
  val later = (): Null =>
    if kept != null then total = total + length(kept)
    return null
  local = make(i + 500)
  val y = churn(i)
  if out[0] != null then total = total + length(out[0])
  later()

val across = (i: Int32): Null =>
  live = make(i)
  val kept = live["server"]["tls"]["cert"]
  range(0, 3).for(k =>
    val x = churn(k)
    if kept != null then total = total + length(kept)
    replaceGlobal(k))

val boom = (i: Int32): Int32 =>
  val c = make(i)
  val kept = c["server"]["tls"]["cert"]
  val x = churn(i)
  val n = if kept != null then length(kept) else 0
  val list = [1]
  return list[x] + n

range(0, 3).for(i =>
  globalRoot(i)
  print("globalRoot ${total}")
  closureRoot(i)
  print("closureRoot ${total}")
  listPop(i)
  print("listPop ${total}")
  parentWrite(i)
  print("parentWrite ${total}")
  val back = returned(i)
  if back != null then total = total + length(back)
  stored(i)
  print("stored ${total}")
  across(i)
  print("across ${total}")
  val failed = async(() => boom(i))
  val r = await(failed)
  if r is Error then print("faulted ${i}"))
"#;
    let expected = [
        "globalRoot 20", "closureRoot 62", "listPop 166", "parentWrite 226", "stored 286", "across 346", "faulted 0", "globalRoot 366",
        "closureRoot 408", "listPop 512", "parentWrite 572", "stored 632", "across 692", "faulted 1", "globalRoot 712", "closureRoot 754",
        "listPop 858", "parentWrite 918", "stored 978", "across 1038", "faulted 2",
    ];
    assert_eq!(run(src), expected);
}

// A record holding a list passed where the list's elements are a union converts the list, which leaked.
#[test]
fn test_passing_a_record_with_a_list_at_a_wider_element_type_does_not_leak() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"import {{ print }} from "std/io"
import {{ for, range }} from "std/iter"
import {{ length }} from "std/array"
type A = {{ "n": Int32, "xs": Int32[], "names": String[] }}
type B = {{ "n": Int32 | String, "xs": (Int32 | String)[], "names": String[] }}
type R = {{ "rows": {{ "k": String, "v": Int32 }}[] }}
type S = {{ "rows": {{ "k": String, "v": Int32 | Null }}[] }}
val mk = (i: Int32): A => {{ "n": i, "xs": [i, i + 1], "names": ["name number ${{i}}"] }}
val show = (b: B): String => "${{b["n"]}} ${{b["xs"]}} ${{b["names"]}} ${{b["xs"].length()}}"
val ss = (s: S): String => "${{s["rows"]}} ${{s["rows"].length()}}"
range(0, {n}).for(i =>
  val a = mk(i)
  print(show(a))
  print(show(a))
  print(a)
  val r: R = {{ "rows": [{{ "k": "key text ${{i}}", "v": i }}] }}
  print(ss(r))
  print(r)
)
"#
            )
        },
        "record_list_field_at_union_element",
    );
}

// #1298: the list made from a tuple is released.
#[test]
fn test_storing_a_tuple_under_a_list_type_does_not_leak() {
    assert_no_per_call_leak(
        |n| {
            format!(
                "import {{ print }} from \"std/io\"\nimport {{ push }} from \"std/array\"\nimport {{ for, range }} from \"std/iter\"\ntype A = {{ \"n\": Int32, \"s\": String }}\nval ret = (p: [String, String]): String[] => p\nval f = (i: Int32): Null =>\n  val p: [A, A] = [{{ \"n\": i, \"s\": \"x${{i}}\" }}, {{ \"n\": 2, \"s\": \"y\" }}]\n  val xs: A[] = p\n  xs.push({{ \"n\": 3, \"s\": \"z\" }})\n  val q: [String, String] = [\"a${{i}}\", \"b\"]\n  val ys: String[] = q\n  ys.push(\"c\")\n  val r: {{ \"t\": String[] }} = {{ \"t\": q }}\n  print(\"${{xs}} ${{ys}} ${{r}} ${{ret(q)}} ${{p}} ${{q}}\")\n  return null\nrange(0, {n}).for(f)\n"
            )
        },
        "tuple_stored_under_a_list_type",
    );
}

#[test]
fn test_writing_a_tuple_into_a_list_slot_does_not_leak() {
    assert_no_per_call_leak(
        |n| {
            format!(
                "import {{ print }} from \"std/io\"\nimport {{ push, set }} from \"std/array\"\nimport {{ for, range }} from \"std/iter\"\ntype R = {{ \"n\": Int32, \"s\": String }}\ntype H = {{ \"xs\": R[] | Null }}\nval once = (i: Int32): Int32 =>\n  val t: [R, R] = [{{ \"n\": i, \"s\": \"r${{i}}\" }}, {{ \"n\": i, \"s\": \"q${{i}}\" }}]\n  val w: [String, String] = [\"a${{i}}\", \"b${{i}}\"]\n  val pairs: [[String, String], [String, String]] = [w, w]\n  val mm: {{ String: R[] }} = {{}}\n  mm[\"a\"] = t\n  mm[\"a\"] = t\n  val xs: R[][] = [[]]\n  xs[0] = t\n  val h: H = {{ \"xs\": null }}\n  h[\"xs\"] = t\n  val l: String[][] = [[]]\n  l[0] = w\n  l.push(w)\n  l.set(0, w)\n  val mp: {{ String: [String, String][] }} = {{}}\n  mp[\"a\"] = pairs\n  return i\n\nrange(0, {n}).for(i => once(i))\nprint(\"done\")\n"
            )
        },
        "tuple_written_into_a_list_slot",
    );
}

#[test]
fn test_copying_a_mixed_tuple_into_a_wider_list_does_not_leak() {
    assert_no_per_call_leak(
        |n| {
            format!(
                "import {{ print }} from \"std/io\"\nimport {{ for, range }} from \"std/iter\"\nval once = (i: Int32): Null =>\n  val p: [String, Int32] = [\"a${{i}}\", i]\n  val xs: (String | Int32)[] = p\n  val pick = (b: Boolean): (String | Int32)[] => if b then p else []\n  val ys = pick(true)\n  val zs: Boolean[] | (String | Int32)[] = p\n  val q: [Int32, Int32] = [i, i]\n  val ws: Int64[] = q\n  return null\n\nrange(0, {n}).for(once)\nprint(\"done\")\n"
            )
        },
        "mixed_tuple_copied_into_a_list",
    );
}

#[test]
fn test_passing_a_tuple_to_a_list_parameter_does_not_leak() {
    assert_no_per_call_leak(
        |n| {
            format!(
                "import {{ print }} from \"std/io\"\nimport {{ for, range }} from \"std/iter\"\nvar held: String[] = []\nval keep = (xs: String[]): Null => held = xs\nval read = (xs: Int32[]): Int32 => xs[0]\nval apply = (f: (Int32[]) => Int32, xs: Int32[]): Int32 => f(xs)\nval once = (i: Int32): Null =>\n  val p: [String, String] = [\"a${{i}}\", \"b\"]\n  keep(p)\n  val q: [Int32, Int32] = [i, i]\n  val a = read(q) + apply(read, q)\n  return null\n\nrange(0, {n}).for(once)\nprint(\"done\")\n"
            )
        },
        "tuple_passed_to_a_list_parameter",
    );
}

#[test]
fn test_a_sort_by_columns_leaks_nothing_even_when_its_key_faults() {
    assert_no_per_call_leak_with_slack(
        |n| {
            r#"import { print } from "std/io"
import { async, await } from "std/async"
import { for, range, map, take } from "std/iter"
import { sortBy } from "std/array"
import { toString } from "std/string"

val xs = range(0, 12).map(i => "v${i % 5}")
val none: Int32[] = []
range(0, {N}).for(i =>
  val whole = xs.sortBy(s => ["k${s}", s])
  val front = xs.sortBy(s => ["k${s}", s]).take(2)
  val p = async(() => xs.sortBy(s => ["k${s}", if s == "v4" then none[i] else 0]))
  val r = await(p)
  print("${whole[0]} ${front[1]}")
)
"#
            .replace("{N}", &n.to_string())
        },
        "sort_by_columns",
    )
}

/// #1316: `std/test` catches a fault in a test body; under a sanitiser the unwound frames release what they hold, and
/// a `withLock` lock is free for the next test.
#[test]
fn test_a_fault_caught_by_std_test_releases_the_unwound_frames() {
    let source = r##"import { expect, toBe, test, suite, run } from "std/test"
import { shared, withLock } from "std/async"

val inner = (held: String[]): String =>
  val xs: String[] = []
  val y = xs[0]
  return "${held[0]}${y}"

val body = () =>
  val held = ["held ${1}"]
  return [expect(inner(held)).toBe("")]

val counter = shared(0)

val holds = () => [expect(counter.withLock(n => inner(["locked ${n}"]))).toBe("")]

val takes = () => [expect(counter.withLock(n => n + 1)).toBe(1)]

run(suite("leak", [
  test("a fault inside a test", body),
  test("a fault inside withLock", holds),
  test("needs the lock", takes)
]))
"##;
    // The failed test makes the program exit non-zero, so run it here rather than through `run_asan_case`.
    let ws = workspace_root();
    if leak_runtime::fresh_asan_runtime().is_none() {
        eprintln!("skipped: ASan runtime not built (scripts/build-asan-runtime.sh)");
        return;
    }
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_{id}"));
    fs::write(&src, source).unwrap();
    let compile = lin_cmd()
        .env("LIN_SANITIZE", "address")
        .env_remove("LIN_RUNTIME_LIB")
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .unwrap();
    let _ = fs::remove_file(&src);
    assert!(compile.status.success(), "{}", String::from_utf8_lossy(&compile.stderr));
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().unwrap();
    let _ = fs::remove_file(&bin);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(String::from_utf8_lossy(&out.stdout).contains("ok  needs the lock"), "{err}");
    assert!(!err.contains("Sanitizer"), "{err}");
}

#[test]
fn test_a_comparator_that_faults_leaks_nothing_of_a_sort() {
    assert_no_per_call_leak_with_slack(
        |n| {
            r#"import { print } from "std/io"
import { async, await } from "std/async"
import { for, range, map } from "std/iter"
import { sort } from "std/array"

val xs = [5, 2, 8, 1, 9, 3, 7, 4]
range(0, {N}).for(i =>
  val p = async(() =>
    val sorted = xs.sort((a, b) =>
      if a + b == 16 then return xs[100 + i]
      return a - b)
    return sorted[0]
  )
  val r = await(p)
  return if !(r is Error) then print("no fault")
)
print("done ${xs[0]}")
"#
            .replace("{N}", &n.to_string())
        },
        "sort_fault",
    );
}

#[test]
fn test_a_member_test_by_layout_leaks_nothing() {
    assert_no_per_call_leak_with_slack(
        |n| {
            r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { toString } from "std/string"

type Trip = { "origin": String, "trip": String, "calls": Int32[] }
type Walk = { "origin": String, "duration": Int32, "start": Int32 }
type Leg = Trip | Walk

val tests = (leg: Leg): String => "${toString(leg is Walk)} ${toString(leg is Trip)}"

range(0, {N}).for(i =>
  val trip: Leg = { "origin": "a${toString(i)}", "trip": "t", "calls": [i] }
  val wider = { "origin": "b", "duration": i, "start": 1, "note": "n${toString(i)}" }
  val walk: Leg = wider
  print("${tests(trip)} ${tests(walk)}")
)
"#
            .replace("{N}", &n.to_string())
        },
        "member_test_by_layout",
    )
}

#[test]
fn test_a_union_field_loaded_from_its_slot_leaks_nothing() {
    assert_no_per_call_leak_with_slack(
        |n| {
            r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { toString, join } from "std/string"
import { length } from "std/array"

type A = { "name": String, "tags": String[], "in": { "v": String }, "a": Int32 }
type B = { "name": String, "tags": String[], "in": { "v": String }, "b": String }
type U = A | B

val show = (u: U): String =>
  val name = u["name"]
  val tags = u["tags"]
  val inner = u["in"]
  u["name"] = "other"
  u["tags"] = []
  u["in"] = { "v": "gone" }
  return "${name} ${tags.join(",")} ${inner["v"]} ${u["name"]}"

range(0, {N}).for(i =>
  val a: U = { "name": "a${toString(i)}", "tags": ["t${toString(i)}"], "in": { "v": "v${toString(i)}" }, "a": i }
  val b: U = { "name": "b", "tags": [], "in": { "v": "w" }, "b": "x${toString(i)}" }
  print("${show(a)} ${show(b)}")
)
"#
            .replace("{N}", &n.to_string())
        },
        "union_field_from_slot",
    )
}

/// A fold takes a reference of its own to a seed the function goes on using.
#[test]
fn test_a_fold_leaves_the_seed_it_starts_from() {
    let src = r#"import { print } from "std/io"
import { range, reduce } from "std/iter"
type R = { "n": Int64, "name": String }
val go = (): Null =>
  var v0: R = { "n": 0, "name": "s ${1}" }
  v0 = { ...v0, "n": v0["n"] + 1 }
  val v1 = range(0, 1).reduce(v0, (acc: R, t): R => { ...acc, "n": acc["n"] + 1 })
  print("${v0} ${v1}")
go()
"#;
    let expected = vec![r#"{"n": 1, "name": "s 1"} {"n": 2, "name": "s 1"}"#];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
}

/// The same for every shape of accumulator and seed, also under AddressSanitizer with leak detection.
#[test]
fn test_fold_seeds_of_every_shape_survive_the_fold() {
    let src = include_str!("../reduce_seed/reduce-seed.test.lin");
    let out = run(src);
    assert!(out.iter().any(|l| l.contains("8 passed")), "{out:?}");
    if let Some(out) = run_asan_case(src, true, true) {
        assert!(out.iter().any(|l| l.contains("8 passed")), "{out:?}");
    }
}

#[test]
fn test_destructuring_a_record_field_held_as_a_map_does_not_leak() {
    for bind in ["val { g } = h", "val { g, ...rest } = h"] {
        assert_no_per_call_leak(
            |n| {
                format!(
                    r#"import {{ for, range }} from "std/iter"
type S = {{ "k": "a", "v": Int32, "one": S | String | Null }}
type H = {{ "g": S }}
val once = (): Null =>
  val leaf: S = {{ "k": "a", "v": 5, "one": null }}
  val h: H = {{ "g": leaf }}
  {bind}
  if g["v"] != 5 then once()
  return null
range(0, {n}).for(i => once())
"#
                )
            },
            "destructured_map_record",
        );
    }
}

#[test]
fn test_destructuring_a_sum_field_does_not_leak() {
    for (ty, shape) in [("S", "{ \"g\": S }"), ("S | Null", "{ \"g\": S | Null }")] {
        assert_no_per_call_leak(
            |n| {
                format!(
                    r#"import {{ for, range }} from "std/iter"
type A = {{ "k": "a", "v": Int32 }}
type B = {{ "k": "b", "l": S | Null }}
type S = A | B
val once = (): Null =>
  val made: {ty} = {{ "k": "a", "v": 5 }}
  val h: {shape} = {{ "g": made }}
  val {{ g }} = h
  return null
range(0, {n}).for(i => once())
"#
                )
            },
            "destructured_sum",
        );
    }
}

const TRY_MAP_SRC: &str = r#"import { print } from "std/io"
import { tryMap, range, map, for, take, count } from "std/iter"
import { contains } from "std/array"
type R = { "n": Int32, "s": String }
val boom = (s: String): Error => { "type": "error", "message": "bad ${s}" }
val run = (stop: Int32): Null =>
  val xs = range(0, 6).map(n => "s${n}")
  val rs = range(0, 6).map((n): R => { "n": n, "s": "r${n}" })
  val a = xs.tryMap((x, i) => if i == stop then boom(x) else "${x}!")
  val b = rs.tryMap(r => if r["n"] == stop then boom(r["s"]) else r)
  val c = range(0, 6).tryMap(n => if n == stop then boom("${n}") else { "n": n, "s": "i${n}" })
  val d = count(0).take(6).tryMap(n => if n == stop then boom("${n}") else "c${n}")
  val e = [rs.contains({ "n": stop, "s": "r${stop}" }), xs.contains("s${stop}")]
range(0, {N}).for(i =>
  run(3)
  run(0)
  run(9)
)
print("done")
"#;

#[test]
fn test_try_map_releases_what_it_collected_before_an_error() {
    let src = |n: u32| TRY_MAP_SRC.replace("{N}", &n.to_string());
    if let Some(out) = run_asan_case(&src(3), true, true) {
        assert_eq!(out, vec!["done"]);
    }
    assert_no_per_call_leak(src, "try_map");
}

#[test]
fn test_fault_in_a_try_map_callback_releases_everything() {
    assert_no_per_call_leak(
        |n| {
            r#"import { print } from "std/io"
import { tryMap, range, map, for } from "std/iter"
import { async, await } from "std/async"
val run = (): Int32 =>
  val xs = range(0, 5).map(i => "s${i}")
  val r = xs.tryMap((x, i) => if i == 3 then "${xs[9]}" else "${x}!")
  print(r)
  return 0
range(0, {N}).for(i =>
  val r = await(async(() => run()))
  return if !(r is Error) then print("no fault")
)
print("done")
"#
            .replace("{N}", &n.to_string())
        },
        "try_map_fault",
    );
}

#[test]
fn test_a_record_sort_whose_comparator_writes_keeps_or_faults_leaks_nothing() {
    assert_no_per_call_leak_with_slack(
        |n| {
            r#"import { print } from "std/io"
import { async, await } from "std/async"
import { for, range, map } from "std/iter"
import { sort, push, pop } from "std/array"
import { toString } from "std/string"

type P = { "id": Int32, "name": String }
val xs = range(0, 12).map((i): P => { "id": i % 5, "name": "v${toString(i)}" })
val none: Int32[] = []
range(0, {N}).for(i =>
  val kept: P[] = []
  val s = xs.sort((a, b) =>
    kept.push(a)
    return a["id"] - b["id"])
  val w: P[] = range(0, 12).map((j): P => { "id": j % 5, "name": "w${toString(j)}" })
  val t = w.sort((a, b) =>
    w.pop()
    w[0] = { "id": i, "name": "new${toString(i)}" }
    a["name"] = "${a["id"]}"
    return a["id"] - b["id"])
  val own = xs.map(x => x)
  val p = async(() => own.sort((a, b) => if a["name"] == "v7" then none[i] else a["id"] - b["id"]))
  val r = await(p)
  print("${s[0]["name"]} ${kept[1]["name"]} ${t[11]["name"]}")
)
"#
            .replace("{N}", &n.to_string())
        },
        "record_sort_borrows",
    )
}

#[test]
fn test_a_search_that_leaves_early_releases_its_element() {
    assert_no_per_call_leak_with_slack(
        |n| {
            r#"import { print } from "std/io"
import { for, range, map, some, every } from "std/iter"
import { toString } from "std/string"

val words = range(0, 6).map(i => "w${toString(i)}")
val any: AnyVal = words
range(0, {N}).for(i =>
  val built = words.map(w => "${w}x")
  val a = built.some(w => w == "w2x")
  val b = built.every(w => w != "w3x")
  match any
    is String[] => print("${toString(a)} ${toString(b)} ${toString(any.some(w => w == "w1"))}")
    else => print("no")
)
"#
            .replace("{N}", &n.to_string())
        },
        "search_leaves_early",
    )
}

/// The declarations the borrowed-read tests share: a list of a union, and callbacks to hand its
/// elements to.
const BORROWED_READS: &str = r#"import { print } from "std/io"
import { range, map, for, reduce } from "std/iter"
import { push, length } from "std/array"
type A = { "a": Int32, "tag": String }
type B = { "b": String }
type E = A | B
val make = (n: Int32): E[] => range(0, n).map(i => if i % 2 == 0 then { "a": i, "tag": "t${i}" } else { "b": "s${i}" })
val show = (e: E): String => if e is A then "${e["a"]}${e["tag"]}" else "${e["b"]}"
"#;

/// An element handed to a function that writes nothing is read without a reference of its own, and
/// one handed to a function that may write is not.
#[test]
fn test_an_element_is_borrowed_across_calls_that_leave_the_heap_alone() {
    let pure = format!(
        r#"{BORROWED_READS}val at = (l: E[]): Int32 => range(0, l.length()).reduce(0, (t, i) => t + show(l[i]).length())
print(at(make(4)))
"#
    );
    assert!(build_ir(&pure).contains("call { i64, i64 } @lin_array_borrow_value("), "the read takes a reference");
    let writing = format!(
        r#"{BORROWED_READS}var xs: E[] = make(4)
val wipe = (e: E): String =>
  xs = []
  return show(e)
val at = (l: E[]): Int32 => range(0, l.length()).reduce(0, (t, i) => t + wipe(l[i]).length())
print(at(make(4)))
"#
    );
    assert!(!build_ir(&writing).contains("call { i64, i64 } @lin_array_borrow_value("), "a read is borrowed across a write");
}

/// The element outlives whatever the function it is handed to does to the list: replacing the
/// variable that holds it, emptying it, growing it, or doing so through a function value.
#[test]
fn test_an_element_outlives_a_callback_that_drops_its_list() {
    let writes = [
        ("replaces", "  xs = []\n"),
        ("overwrites", "  xs[0] = { \"b\": \"new\" }\n  xs[1] = { \"b\": \"new\" }\n"),
        ("grows", "  range(0, 40).for(i => xs.push({ \"b\": \"more\" }))\n"),
        ("calls a writer", "  val w = (): Null =>\n    xs = []\n    return null\n  run(w)\n"),
    ];
    for (name, write) in writes {
        let src = format!(
            r#"{BORROWED_READS}var xs: E[] = make(4)
val run = (f: () => Null): Null => f()
val touch = (e: E): String =>
{write}  return show(e)
val go = (): Null =>
  range(0, 2).for(i =>
    xs = make(4)
    print(touch(xs[0]))
    xs = make(4)
    print(touch(xs[1]))
  )
go()
"#
        );
        let expected = ["0t0", "s1", "0t0", "s1"];
        assert_eq!(run(&src), expected, "{name}");
        if let Some(out) = run_asan_case(&src, true, true) {
            assert_eq!(out, expected, "{name}");
        }
    }
}

/// What a function keeps of a borrowed element has a reference of its own.
#[test]
fn test_what_is_kept_of_a_borrowed_element_outlives_its_list() {
    let src = format!(
        r#"{BORROWED_READS}val same = (e: E): E => e
val wrap = (e: E): E[] => [e]
val kept = (): Null =>
  var out: E[] = []
  var lists: E[][] = []
  range(0, 3).for(n =>
    val xs = make(4)
    range(0, xs.length()).for(i =>
      out.push(same(xs[i]))
      lists.push(wrap(xs[i]))
    )
  )
  print(out.length())
  print(out.map(show))
  print(lists.map(l => show(l[0])))
kept()
"#
    );
    let shown = r#"["0t0", "s1", "2t2", "s3", "0t0", "s1", "2t2", "s3", "0t0", "s1", "2t2", "s3"]"#;
    let expected = ["12", shown, shown];
    assert_eq!(run(&src), expected);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, expected);
    }
}

/// A fault in the function a borrowed element is handed to releases nothing the list still holds.
#[test]
fn test_a_fault_under_a_borrowed_element_leaves_the_list_its_reference() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"{BORROWED_READS}import {{ async, await }} from "std/async"
val bad = (e: E, l: Int32[]): Int32 => show(e).length() + l[9]
val run = (): Int32 =>
  val xs = make(4)
  return range(0, xs.length()).reduce(0, (t, i) => t + bad(xs[i], [i]))
range(0, {n}).for(i =>
  val r = await(async(() => run()))
  return if !(r is Error) then print("no fault")
)
print("done")
"#
            )
        },
        "borrowed_read_fault",
    );
}

// An element read that is only narrowed to a record stays in the frame: the record built from it is the
// one allocation per call, with no box beside it.
#[test]
fn test_an_element_narrowed_to_a_record_is_read_without_a_box() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ push }} from "std/array"
import {{ for, range }} from "std/iter"
type Walk = {{ "duration": Int32 }}
type Ride = {{ "stops": Int32[] }}
type Leg = Walk | Ride
val ride = (r: Ride): Int32 => r["stops"][0]
val total = (legs: Leg[], i: Int32): Int32 =>
  val leg = legs[i]
  return match leg
    is Walk => leg["duration"]
    else => ride(leg)
val legs: Leg[] = []
val walk: Walk = {{ "duration": 3 }}
val trip: Ride = {{ "stops": [4] }}
legs.push(walk)
legs.push(trip)
var sum = 0
range(0, {n}).for(n => sum = sum + total(legs, 1))
print(sum)
"#
        )
    };
    assert_eq!(run(&prog(1000)), ["4000"]);
    let few = leak_counts_with_leak_runtime_env(&prog(1000), "narrowed_elem_few", &[]);
    let many = leak_counts_with_leak_runtime_env(&prog(2000), "narrowed_elem_many", &[]);
    if let (Some((live_few, total_few)), Some((live_many, total_many))) = (few, many) {
        assert_eq!(live_few, live_many, "leaked per call");
        assert!(total_many - total_few < 1500, "allocates a box per read: {total_few} then {total_many}");
    }
}

#[test]
fn test_string_and_list_stores_into_maps_keep_one_reference() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ range, for }} from "std/iter"
import {{ length, push }} from "std/array"
val once = (i: Int32): Int32 =>
  var s: {{ String: String }} = {{}}
  var l: {{ Int32: Int32[] }} = {{}}
  var u: {{ String: String[] | String }} = {{}}
  val name = "n${{toString(i)}}"
  val list = [i, i + 1]
  s[name] = name
  s["a"] = name
  s["a"] = s["a"] ?? ""
  s["a"] = "x${{toString(i)}}"
  l[1] = list
  l[2] = list
  l[1] = [i]
  list.push(3)
  u[name] = [name, name]
  u["a"] = name
  return (s["a"] ?? "").length() + (s[name] ?? "").length() + (l[2] ?? []).length() + (l[1] ?? []).length() + list.length()
var t = 0
range(0, {n}).for(i => t = t + once(i % 10))
print(toString(t))
"#
        )
    };
    assert_eq!(run(&prog(10)), ["110"]);
    if let Some(out) = run_asan_case(&prog(10), true, true) {
        assert_eq!(out, ["110"]);
    }
    assert_no_per_call_leak(prog, "map_wrapped_store");
}

// A list of a named `T | Null` read through a record field is the list itself, not a copy of it.
#[test]
fn test_reads_through_a_list_of_a_named_nullable_record_copy_nothing() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ range, for }} from "std/iter"
import {{ push, length }} from "std/array"
type Node = {{ "kids": Child[], "m": {{ String: Child }}, "g": Child[][], "t": [Child, Child], "a": Int32 }}
type Child = Node | Null
val leaf = (a: Int32): Node => {{ "kids": [], "m": {{}}, "g": [], "t": [null, null], "a": a }}
val once = (i: Int32): Int32 =>
  val inner: Node = {{ "kids": [null, leaf(4)], "m": {{ "x": leaf(5) }}, "g": [[leaf(6)]], "t": [leaf(7), null], "a": i }}
  val r: Node = {{ "kids": [null, inner], "m": {{}}, "g": [], "t": [null, null], "a": 0 }}
  var sum = 0
  val first = r["kids"][1]
  if first != null then
    val k = first["kids"][1]
    if k != null then sum = sum + k["a"]
    val x = first["m"]["x"]
    if x != null then sum = sum + x["a"]
    val y = first["g"][0][0]
    if y != null then sum = sum + y["a"]
    val z = first["t"][0]
    if z != null then sum = sum + z["a"]
    val kids = first["kids"]
    kids.push(leaf(9))
    val groups = first["g"]
    groups[0].push(null)
  return sum + inner["kids"].length() + inner["g"][0].length()
var t = 0
range(0, {n}).for(i => t = t + once(i % 10))
print(toString(t))
"#
        )
    };
    assert_eq!(run(&prog(10)), ["270"]);
    if let Some(out) = run_asan_case(&prog(10), true, true) {
        assert_eq!(out, ["270"]);
    }
    assert_no_per_call_leak(prog, "named_nullable_list_read");
}

#[test]
fn test_sort_by_several_keys_does_not_leak_its_key_lists() {
    assert_no_per_call_leak(|n| format!(r#"import {{ range, for, map }} from "std/iter"
import {{ sort }} from "std/array"
type R = {{ "name": String, "score": Int32 }}
val rows: R[] = range(0, 100).map(i => {{ "name": "row${{i % 7}}", "score": i % 3 }})
val by = (a: R, b: R): Int32 => if a["name"] < b["name"] then -1 else if a["name"] > b["name"] then 1 else a["score"] - b["score"]
range(0, {n}).for(i => rows.sort(by))
"#), "multi_key_sort");
}

/// A union held as a map, narrowed to a variant, projects a record out of the map's boxes. The
/// references that takes are inside codegen, where the ownership verifiers do not look, so every
/// field type is run through every use of the narrowed value and counted.
#[test]
fn test_no_leak_projecting_a_narrowed_variant_for_every_field_type() {
    let fields = [
        ("Inner | Null", r#"{ "t": "s", "v": "s${x}" }"#),
        ("Inner", r#"{ "t": "s", "v": "s${x}" }"#),
        ("R | Null", r#"{ "a": "r${x}" }"#),
        ("R", r#"{ "a": "r${x}" }"#),
        ("String | Null", r#""w${x}""#),
        ("String", r#""w${x}""#),
        ("Int32[] | Null", "[1, 2]"),
        ("{ String: Int32 }", r#"{ "z": 1 }"#),
        ("R | String", r#"{ "a": "u${x}" }"#),
        (r#"{ "b": String }"#, r#"{ "b": "o${x}" }"#),
        (r#"{ "b": String } | Null"#, r#"{ "b": "o${x}" }"#),
        ("Inner[]", r#"[{ "t": "s", "v": "l${x}" }]"#),
        ("R[]", r#"[{ "a": "l${x}" }]"#),
        ("(Int64) => Int64", "(y: Int64): Int64 => y + x"),
        ("Float64 | Null", "1.5"),
        ("Int64 | String", r#""q${x}""#),
        ("Tree", r#"{ "t": "node", "l": { "t": "leaf" }, "r": { "t": "leaf" } }"#),
        ("Tree | Null", r#"{ "t": "node", "l": { "t": "leaf" }, "r": { "t": "leaf" } }"#),
    ];
    let uses = [
        ("spread", "S", "  return match b\n    is V => { ...b }\n    else => b"),
        ("pass", "S", "  match b\n    is V => return use(b)\n    else => return b"),
        ("bind", "S", "  match b\n    is V =>\n      val c: V = b\n      return c\n    else => return b"),
        ("read", "S", "  match b\n    is V =>\n      val f = b[\"f\"]\n      return { \"k\": \"v0\", \"f\": f }\n    else => return b"),
        ("eq", "Boolean", "  match b\n    is V => return b == { ...b }\n    else => return false"),
    ];
    let mut types = String::new();
    let mut calls = String::new();
    for (i, (ty, literal)) in fields.iter().enumerate() {
        types.push_str(&format!(
            "type V{i} = {{ \"k\": \"v0\", \"f\": {ty} }}\ntype S{i} = V{i} | W\nval use{i} = (v: V{i}): V{i} => v\n\
             val mk{i} = (x: Int64): S{i} =>\n  return {{ \"k\": \"v0\", \"f\": {literal} }}\n"
        ));
        for (name, result, body) in uses {
            let result = if result == "S" { format!("S{i}") } else { result.to_string() };
            let body = body.replace("is V ", &format!("is V{i} ")).replace("is V\n", &format!("is V{i}\n"));
            let body = body.replace(": V = ", &format!(": V{i} = ")).replace("use(", &format!("use{i}("));
            types.push_str(&format!("val {name}{i} = (b: S{i}): {result} =>\n{body}\n"));
            calls.push_str(&format!("  val r_{name}{i} = {name}{i}(mk{i}(3i64))\n"));
        }
    }
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
type Inner = {{ "t": "n", "v": Int64 }} | {{ "t": "s", "v": String }}
type R = {{ "a": String }}
type Tree = {{ "t": "leaf" }} | {{ "t": "node", "l": Tree, "r": Tree }}
type W = {{ "k": "v1", "f": Int32 }}
{types}var n = 0
range(0, {n}).for(i =>
{calls}  n = n + 1
)
print(n)
"#
        )
    };
    assert_no_per_call_leak(prog, "narrowed_variant_projection");
}

#[test]
fn test_merged_string_constants_do_not_leak() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"import {{ range, for }} from "std/iter"
import {{ length }} from "std/array"

val word = (i: Int32): String => if i % 3 == 0 then "a" else if i % 3 == 1 then "bb" else "ccc"
val mixed = (i: Int32): String => if i % 2 == 0 then "even" else "odd ${{i}}"

var last = "none"
var size = 0
range(0, {n}).for(i =>
  last = if i % 5 == 0 then word(i) else mixed(i)
  size = size + last.length()
)
"#
            )
        },
        "merged_string_constants",
    );
}

/// A captured `var` declared after a branch, in a function that tail-calls itself, is freed on the
/// path that returns, for any union and wherever the tail call sits.
#[test]
fn test_var_cell_behind_merge_in_tail_recursion_does_not_leak() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"

val leaf = (d: Int32, s: String): Null =>
  val k = if s == "" then "red" else "w${{s}}"
  var v: String | Null = k
  var u: String | Int32 = k
  range(0, 3).for(j =>
    v = if j == 2 then k else "j${{j}}"
    u = if j == 2 then j else "u${{j}}"
  )
  if d == 100 then print("${{v}}${{u}}")
  return if d == 0 then null else leaf(d - 1, s)

val early = (d: Int32, s: String): Null =>
  if d > 100 then return early(d - 1, s)
  if d % 2 == 0 then
    val k = if d > 2 then "red" else "w${{s}}"
    var v = k
    range(0, 3).for(j => v = "j${{j}}${{v}}")
    if v == "" then print(v)
  return if d == 0 then null else early(d - 1, s)

range(0, {n}).for(i =>
  leaf(3, "a${{i}}")
  early(5, "b${{i}}")
)
"#
        )
    };
    assert_no_per_call_leak(prog, "var_cell_tail_recursion");
}

/// A copied record list holds one reference to each record, whether it is copied by a spread, a
/// `concat` or an append, with and without room to spare, and across empty slots.
#[test]
fn test_copied_record_lists_release_each_record_once() {
    let src = r#"import { print } from "std/io"
import { range, for, map, reduce, concat } from "std/iter"
import { push, append, prepend, length, arrayAllocate } from "std/array"

type P = { "name": String, "n": Int32 }
val make = (n: Int32): P => { "name": "p${n}", "n": n }
val total = (xs: P[]): Int32 => xs.reduce(0, (acc, p) => acc + p["n"] + p["name"].length())

var kept: P[] = []
range(0, 50).for(i =>
  val base: P[] = range(0, i % 7).map(make)
  val spread: P[] = [...base, make(i), ...base]
  val joined = base.concat(spread)
  val after = base.append(make(1))
  val before = base.prepend(make(2))
  push(joined, make(3))
  if i % 10 == 9 then kept = joined.concat(after).concat(before)
)
print(kept.length())
print(total(kept))

var holes: (P | Null)[] = arrayAllocate(4)
holes[1] = make(1)
holes[3] = make(3)
val copied = holes.concat(holes)
holes = []
print(copied)
"#;
    let out = run(src);
    assert_eq!(out.len(), 3, "{out:?}");
    if let Some(sanitized) = run_asan_case(src, true, true) {
        assert_eq!(sanitized, out);
    }
}

#[test]
fn test_heap_values_among_the_scalars_of_a_list_are_freed_with_it() {
    // A freed list tests its slots' tags eight at a time: the text and records must be released at
    // whichever position of a group they stand.
    assert_no_per_call_leak(|n| format!(r#"import {{ range, for, map }} from "std/iter"
import {{ length }} from "std/array"
type R = {{ "n": Int32 }}
val mix = (at: Int32): Int32 =>
  val xs: (Int32 | String | R | Null)[] = range(0, 19).map((i): Int32 | String | R | Null =>
    if i == at then
      return "s${{i}}"
    if i == (at + 9) % 19 then
      return {{ "n": i }}
    return if i % 2 == 0 then i else null
  )
  return xs.length()
var total = 0
range(0, {n}).for(i => total = total + mix(i % 19))
"#), "mixed_scalar_list");
}

/// Functions converted for a union signature, made afresh in a loop and stored in records and lists,
/// release the function they call and every converted value.
#[test]
fn test_converted_functions_do_not_leak_per_call() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for, map }} from "std/iter"
import {{ length }} from "std/array"
type U = Float64 | String
type H = {{ "f": (Int32) => U }}
val take = (g: (Int32) => U): U => g(1)
val text = (v: U): String => "${{v}}"
range(0, {n}).for(i =>
  val name = "n${{i}}"
  val h = (x: Int32): Int32 => x + name.length()
  take(h)
  val r: H = {{ "f": h }}
  r["f"](2)
  val fs: ((Int32) => U)[] = [h, r["f"]]
  fs[1](3)
  val s: (Int32) => String = text
  s(i)
  val both: U[] = [1, 2].map(h)
  val spread: U[] = [...[i], name]
)
"#
        )
    };
    assert_no_per_call_leak(prog, "converted_functions");
}

/// A promise awaited twice as a promise of a union hands out a new value each time, and each is
/// released; a `T | Error` with a record, list or string in it keeps that value.
#[test]
fn test_converted_awaited_values_do_not_leak_per_call() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ async, await, parallel }} from "std/async"
type Big = {{ "name": String, "tags": String[] }}
type U = Float64 | Big
range(0, {n}).for(i =>
  val count: Promise<Int32> = async((): Int32 => i)
  val late: Promise<U> = count
  val first = await(late)
  val second = await(late)
  val own = await(count)
  val big: Promise<Int32 | Big> = async((): Int32 | Big => {{ "name": "n${{i}}", "tags": ["a${{i}}"] }})
  val wide: Promise<U> = big
  val one = await(wide)
  val two = await(wide)
  val all: (U | Error)[] = parallel([late, wide])
  val texts: Promise<String> = async((): String => "s${{i}}")
  val three = await(texts)
  val four = await(texts)
  if i == 0 then
    print("${{first}} ${{second}} ${{own}}")
    print(one)
    print(two)
    print(all)
    print("${{three}} ${{four}}")
)
"#
        )
    };
    let out = run(&prog(1));
    assert_eq!(out[0], "0.0 0.0 0", "{out:?}");
    assert_eq!(out.len(), 5, "{out:?}");
    if let Some(sanitized) = run_asan_case(&prog(20), true, true) {
        assert_eq!(sanitized[..5], out[..]);
    }
    assert_no_per_call_leak(prog, "converted_awaited_values");
}

// A field of a record no instruction writes is read without a reference of its own where the record is
// a parameter or a module `val`. A parameter is held by the caller for the call, and a self tail call
// takes a reference for what it hands a parameter the loop releases, so the field outlives a write to
// everything else: the next round's record, a list or map which held the last other reference, a
// replaced `var`, a fault on a thread.
const FIELDS_ACROSS_TAIL_CALLS: &str = r##"import { print } from "std/io"
import { push, length } from "std/array"

type Inner = { "items": Int32[] }
type P = { "items": Int32[], "inner": Inner, "next": P | Null }

val mk = (k: Int32): P =>
  val deeper: P = { "items": [k + 2], "inner": { "items": [k + 3] }, "next": null }
  return { "items": [k, k], "inner": { "items": [k + 1, k + 1] }, "next": deeper }

val bump = (log: Int32[]): Null => log.push(length(log))

val carried = (p: P, saved: Int32[], k: Int32, total: Int32, log: Int32[]): Int32 =>
  if k == 0 then
    return total + saved[0]
  val items = p["items"]
  bump(log)
  return carried(mk(k * 10), items, k - 1, total + saved[0], log)

val carriedDeep = (p: P, saved: Int32[], k: Int32, total: Int32, log: Int32[]): Int32 =>
  if k == 0 then
    return total + saved[0]
  val items = p["inner"]["items"]
  bump(log)
  return carriedDeep(mk(k * 10), items, k - 1, total + saved[0], log)

val carriedRecord = (p: P, saved: Inner, k: Int32, total: Int32, log: Int32[]): Int32 =>
  if k == 0 then
    return total + saved["items"][0]
  val inner = p["inner"]
  bump(log)
  return carriedRecord(mk(k * 10), inner, k - 1, total + saved["items"][0], log)

val descend = (p: P, k: Int32, total: Int32, log: Int32[]): Int32 =>
  if k == 0 then
    return total
  val items = p["items"]
  val next = p["next"]
  bump(log)
  val sum = total + items[0]
  if next is Null then
    return descend(mk(k * 10), k - 1, sum, log)
  return descend(next, k - 1, sum, log)

val log: Int32[] = []
print("${carried(mk(1), [7], 5, 0, log)}")
print("${carriedDeep(mk(1), [7], 5, 0, log)}")
print("${carriedRecord(mk(1), { "items": [7] }, 5, 0, log)}")
print("${descend(mk(1), 6, 0, log)}")
print("${length(log)}")

val alternate = (p: P, saved: Int32[], k: Int32, total: Int32, trail: Int32[]): Int32 =>
  if k == 0 then
    return total + saved[0]
  val items = p["items"]
  bump(trail)
  if k % 2 == 0 then
    return alternate(mk(k * 10), saved, k - 1, total + saved[0], trail)
  return alternate(p, items, k - 1, total + saved[0], trail)

val swapped = (p: P, q: P, saved: Int32[], k: Int32, total: Int32, trail: Int32[]): Int32 =>
  if k == 0 then
    return total + saved[0]
  val items = p["inner"]["items"]
  bump(trail)
  if k % 3 == 0 then
    return swapped(mk(k * 10), p, items, k - 1, total + saved[0], trail)
  return swapped(q, mk(k), items, k - 1, total + saved[0], trail)

print("${alternate(mk(1), [7], 8, 0, log)}")
print("${swapped(mk(1), mk(2), [7], 9, 0, log)}")
"##;

#[test]
fn test_field_of_a_parameter_outlives_a_self_tail_call() {
    assert_union_case(FIELDS_ACROSS_TAIL_CALLS, &["148", "153", "153", "168", "21", "394", "224"]);
}

const FIELDS_ACROSS_WRITES: &str = r##"import { print } from "std/io"
import { push, length, pop } from "std/array"
import { async, await, frozen } from "std/async"

type P = { "items": Int32[], "name": String }

val mk = (k: Int32): P => { "items": [k, k + 1], "name": "p${k}" }

val bump = (log: Int32[]): Null => log.push(length(log))

// The parameter's last use stores it, the callee it is stored for drops the last holder.
val drop = (keep: P[]): Null =>
  keep.pop()
  return null

val taken = (p: P, keep: P[], log: Int32[]): Int32 =>
  val items = p["items"]
  keep.push(p)
  drop(keep)
  bump(log)
  return items[0] + items[1]

val returned = (p: P, keep: P[], log: Int32[]): P =>
  val items = p["items"]
  bump(log)
  keep.push({ "items": items, "name": "copy" })
  return p

val popped = (p: P, list: P[], log: Int32[]): Int32 =>
  val items = p["items"]
  list.pop()
  bump(log)
  return items[0] + items[1]

val removed = (p: P, map: { String: P }, log: Int32[]): Int32 =>
  val items = p["items"]
  map["k"] = mk(99)
  bump(log)
  return items[0] + items[1]

var holder: P = mk(5)
val replace = (): Null =>
  holder = mk(50)
  return null

val replaced = (p: P, log: Int32[]): Int32 =>
  val items = p["items"]
  replace()
  bump(log)
  return items[0] + items[1]

val captured = (log: Int32[]): Int32 =>
  var own = mk(6)
  val swap = (): Null =>
    own = mk(60)
    return null
  val read = (p: P): Int32 =>
    val items = p["items"]
    swap()
    bump(log)
    return items[0] + items[1]
  return read(own) + own["items"][0]

val global: P = mk(8)
val readGlobal = (log: Int32[]): Int32 =>
  val items = global["items"]
  bump(log)
  return items[0] + items[1]

val atInit: Int32[] = []
val early = readGlobal(atInit)

val faulting = (p: P, log: Int32[]): Int32 =>
  val items = p["items"]
  bump(log)
  val none: Int32[] = []
  return none[items[0]] + items[1]

val log: Int32[] = []
val keep: P[] = []
print("${taken(mk(1), keep, log)} ${length(keep)}")
print("${returned(mk(2), keep, log)["name"]} ${keep[0]["items"]}")
val list: P[] = [mk(3)]
print("${popped(list[0], list, log)} ${length(list)}")
val map: { String: P } = { "k": mk(4) }
print("${removed(map["k"] ?? mk(0), map, log)}")
print("${replaced(holder, log)} ${holder["name"]}")
print("${captured(log)}")
print("${early} ${readGlobal(log)}")
val sent = mk(9)
val good = await(async(() =>
  val seen: Int32[] = []
  return popped(sent, [mk(0)], seen)
))
print("${good}")
val bad = await(async(() =>
  val seen: Int32[] = []
  return faulting(mk(10), seen)
))
print("${bad is Error}")
val shared = frozen(mk(11))
val badShared = await(async(() =>
  val seen: Int32[] = []
  return faulting(shared, seen)
))
print("${badShared is Error} ${sent["items"]} ${shared["items"]}")
"##;

#[test]
fn test_field_of_a_parameter_outlives_the_other_holders_of_its_record() {
    assert_union_case(
        FIELDS_ACROSS_WRITES,
        &["3 0", "p2 [2, 3]", "7 0", "9", "11 p50", "73", "17 17", "19", "true", "true [9, 10] [11, 12]"],
    );
}
