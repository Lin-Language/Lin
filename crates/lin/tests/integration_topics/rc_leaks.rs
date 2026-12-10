//! Refcount, leak-count, and ASan regression tests.

#[allow(unused_imports)]
use super::*;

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
