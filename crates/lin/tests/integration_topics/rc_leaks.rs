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
