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

#[test]
fn test_sum_shared_field_name_with_different_types() {
    let output = run(r#"import { print } from "std/io"

type A = { "type": "a", "v": Int32 }
type B = { "type": "b", "v": String }
type C = { "type": "c", "w": Float64, "v": Int64 }
type S = A | B | C

val show = (s: S): String =>
  match s
    has { "v": v } => "v=${v}"
    else => "none"

val x: S = { "type": "a", "v": 42 }
val y: S = { "type": "b", "v": "hi" }
val z: S = { "type": "c", "w": 1.5, "v": 7 }
print(show(x))
print(show(y))
print(show(z))
"#);
    assert_eq!(output, vec!["v=42", "v=hi", "v=7"]);
}
