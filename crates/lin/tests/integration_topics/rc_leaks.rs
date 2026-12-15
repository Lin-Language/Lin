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
  match r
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
  if n == 0 then
    {{ "type": "success", "value": cfg }}
  else
    {{ "type": "failure", "error": "bad" }}
range(0, {n}).for(i =>
  val r = load({{ "host": "h", "port": i }})
  tag(r)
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
  val cfg = mk(raw)
  {{ "type": "success", "value": cfg }}
range(0, {n}).for(i =>
  val r = load({{ "host": "h", "port": i }})
  tag(r)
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
  match r
    is Ok => 1
    is Bad => 2
val host = (r: Res): String =>
  match r
    is Ok => r["value"]["host"]
    is Bad => r["error"]
"#;

#[test]
fn test_anyval_sum_field_projection_is_readable_after_the_node_is_used_under_asan() {
    // Reading the projected record after another use of the node would show an over-release as a
    // use-after-free; the leak detector shows an under-release.
    let construct = format!(r#"{ANYVAL_SUM_READ_PRELUDE}
val load = (raw: AnyVal): Res =>
  val cfg = mk(raw)
  val n = check(cfg)
  if n == 0 then
    {{ "type": "success", "value": cfg }}
  else
    {{ "type": "failure", "error": "bad" }}
range(0, 3).for(i =>
  val r = load({{ "host": "h${{i}}", "port": i }})
  val t = tag(r)
  print("${{t}} ${{host(r)}} ${{r["value"]["port"] ?? 0}}")
)
"#);
    let projector = format!(r#"{ANYVAL_SUM_READ_PRELUDE}
val load = (raw: AnyVal): Res =>
  val cfg = mk(raw)
  {{ "type": "success", "value": cfg }}
range(0, 3).for(i =>
  val r = load({{ "host": "h${{i}}", "port": i }})
  val t = tag(r)
  print("${{t}} ${{host(r)}}")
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
  xs[50] + length(label) + pts[0]["x"] + length(bag["k"])

val depth2 = (xs: Int32[], tag: String): Int32 =>
  val label = "depth2-${tag}"
  val names = [label, tag, "z"]
  depth3(xs, label) + length(names)

val depth1 = (xs: Int32[]): Int32 =>
  val tag = "t-${xs[0]}"
  val m = xs.map(v => v * 2)
  depth2(m, tag) + length(m)

val a = async(() => depth1([1, 2, 3, 4]))
val b = async(() =>
  val f = (i: Int32): Int32 => [i, i + 1][i + 5]
  val parts = ["a", "b", "c"]
  val out = [1, 2, 3].map(i => f(i) + length(parts))
  length(out)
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
  length(acc)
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
  xs[100] + length(parts)

range(0, {N}).for(i =>
  val p = async(() =>
    val big = [1, 2, 3, 4, 5, 6, 7, 8]
    val s = "tag-${i}"
    inner(big, s)
  )
  val r = await(p)
  if !(r is Error) then print("no fault")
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
  if length(keep) > 9 then 0 else r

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
  length(keep) + (if e["k"] == "num" then 1 else 2)

val p = async((): Int32 =>
  val raw: AnyVal = { "k": "bogus" }
  narrow(raw, 4)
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
  if c then
    val k = xs[j]
    a
  else
    ["z${length(a)}"]

val alias = (xs: Int32[], j: Int32): Int32 =>
  val a = ["p${j}", "q", "r"]
  val b = a
  val k = xs[j]
  length(b) + k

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
  length(xs) + n
print("${f(3)}")
"#;
    let spawns = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length } from "std/array"

val f = (xs: Int32[], n: Int32): Int32 =>
  val keep = ["a${n}", "b"]
  xs[n] + length(keep)
val p = async((): Int32 => f([1, 2], 5))
print(if await(p) is Error then "error" else "ok")
"#;
    let a = build_ir(imports_only);
    assert!(!a.contains("invoke ") && !a.contains("landingpad"), "a program that never spawns must not get cleanup blocks");
    let b = build_ir(spawns);
    assert!(b.contains("landingpad"), "a program that spawns an async boundary gets cleanup blocks");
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
  x

val toGlobal = (a: AnyVal): AnyVal =>
  var g: AnyVal = 0
  val x: AnyVal = 123456
  g = x
  val y = a + 1
  x

val toArray = (a: AnyVal, c: Boolean): AnyVal =>
  val x: AnyVal = 123456
  val arr: AnyVal[] = []
  if c then
    arr.push(x)
  else
    print("no")
  val y = a + 1
  arr

val toObject = (a: AnyVal): AnyVal =>
  val x: AnyVal = 123456
  val o = { "k": x }
  val y = a + 1
  o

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
  acc

val strings = (n: Int32, xs: Int32[]): Int32 =>
  var s = "start${n}"
  val parts: String[] = ["a${n}"]
  range(0, 3).for(i =>
    s = "${s}-${i}"
    parts.push(s)
    val oob = xs[i + 5]
  )
  length(s) + length(parts)

print(if await(async((): AnyVal =>
  val bad: AnyVal = "text"
  boxed(bad, 3)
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
  if i == 10 then acc else walk("${acc}${xs[i]}", i + 1, xs)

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
  match back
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
  match s
    is {{ "k": "c" }} => 1
    else => 2
var m: {{ String: Sh }} = {{ "a": mkSh(1) }}
range(0, {n}).for(i =>
  m["a"] = mkSh(i)
  val back = m["a"]
  area(back)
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
  m["a"] ?? 0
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
  n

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
  total + length(xs)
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
  0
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
  total < 5
)
print(total)
var ys: String[] = ["a", "bb", "ccc", "dddd"]
val r = ys.reduce(0, (acc, y) =>
  ys = ["q"]
  acc + length(y)
)
print(r)
var zs: String[] = ["a", "bb", "ccc", "dddd"]
val m = zs.map(z =>
  zs = ["q"]
  "${z}!"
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
  total > 0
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
  s["blocks"]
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
  if mid == -1 then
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

#[test]
fn test_recursive_record_tail_walk_frees_the_narrowed_child_read() {
    // `t["l"]` re-read after `t["l"] == null` is narrowed non-null: the read is the child record's raw pointer, not a
    // box the read leaves behind (#548 item 1: two 16-byte boxes leaked under ASan).
    let src = r#"import { print } from "std/io"
type Tree = { "v": Int32, "l": Tree | Null, "r": Tree | Null }
val leftmost = (t: Tree | Null): Tree | Null =>
  if t == null then null else (if t["l"] == null then t else leftmost(t["l"]))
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
