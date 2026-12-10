//! Sum types, tagged unions, and union narrowing.

#[allow(unused_imports)]
use super::*;

/// True when `ir` allocates a sum node: the raw `lin_obj_alloc` call whose
/// result is named `%sumnode*` (sealed records share the allocator but name theirs `%sealed_obj*`).
pub(crate) fn has_sumnode_alloc(ir: &str) -> bool {
    ir.lines().any(|l| l.trim_start().starts_with("%sumnode") && l.contains("ptr @lin_obj_alloc("))
}

/// #648: a `{ String: T }` map field of a sum variant is released, frozen and transferred as a map, not as a child sum node.
#[test]
fn test_sum_variant_map_field_drops_and_reads_cleanly() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
type A = { "k": "a", "m": { String: Int32 } }
type B = { "k": "b", "n": Int32 }
type E = A | B
val mk = (i: Int32): E => { "k": "a", "m": { "x": i } }
val total = (e: E): Int32 =>
  match e
    is { "k": "a", "m": m } => m["x"] ?? 0
    is { "k": "b", "n": n } => n
var n = 0
var t = 0
range(0, 100).for(i =>
  val e = mk(i)
  n = n + 1
  t = t + total(e)
)
print(n)
print(toString(t))
print(toString(total({ "k": "b", "n": 7 })))
"##;
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, vec!["100", "4950", "7"]);
    }
}

#[test]
fn test_anyval_sealed_array_in_sum_variant_field_reads_back_packed_without_leak() {
    // An `AnyVal` array stored in a `Cfg[]` field of a sum variant must be a packed sealed array (a
    // packed reader indexes it by element offset) and the projection must be released exactly once.
    let prog = |body: &str| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ length }} from "std/array"
type Cfg = {{ "host": String, "port": Int32 }}
type Ok = {{ "type": "success", "value": Cfg[] }}
type Bad = {{ "type": "failure", "error": String }}
type Res = Ok | Bad
val mk = (raw: AnyVal): AnyVal => raw
val check = (raw: AnyVal): Int32 => 0
val tag = (r: Res): Int32 =>
  match r
    is Ok => 1
    is Bad => 2
val first = (r: Res): String =>
  match r
    is Ok => "${{r["value"][0]["host"]}}:${{r["value"][1]["port"]}}:${{r["value"].length()}}"
    is Bad => r["error"]
{body}
range(0, 3).for(i =>
  val r = load([{{ "host": "h${{i}}", "port": i }}, {{ "host": "k", "port": i + 10 }}])
  val t = tag(r)
  print("${{t}} ${{first(r)}}")
)
"#);
    let construct = prog(r#"val load = (raw: AnyVal): Res =>
  val cfg = mk(raw)
  val c = check(cfg)
  if c == 0 then
    { "type": "success", "value": cfg }
  else
    { "type": "failure", "error": "bad" }"#);
    let projector = prog(r#"val load = (raw: AnyVal): Res =>
  val cfg = mk(raw)
  { "type": "success", "value": cfg }"#);
    let expect = vec!["1 h0:10:2", "1 h1:11:2", "1 h2:12:2"];
    for src in [&construct, &projector] {
        if let Some(out) = run_asan_case(src, true, true) {
            assert_eq!(out, expect);
        }
    }
}
