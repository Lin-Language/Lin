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

/// #682: an int-literal-union field has a 4-byte slot, so a following smaller field does not overlap it and a literal-union field last in the largest variant stays inside the node.
#[test]
fn test_sum_variant_int_literal_union_field_does_not_overlap_neighbours() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
type E = { "k": "a", "lvl": 1 | 2, "ok": Boolean } | { "k": "b", "flag": Boolean, "mode": 1 | 2 } | { "k": "c" }
val show = (e: E): String =>
  match e
    is { "k": "a", "lvl": l, "ok": o } => "a ${toString(l)} ${toString(o)}"
    is { "k": "b", "mode": l, "flag": o } => "b ${toString(l)} ${toString(o)}"
    else => "c"
val a: E = { "k": "a", "lvl": 2, "ok": true }
val b: E = { "k": "b", "flag": true, "mode": 2 }
val c: E = { "k": "a", "lvl": 1, "ok": false }
print(show(a))
print(show(b))
print(show(c))
"##;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(output, vec!["a 2 true", "b 2 true", "a 1 false"]);
    }
}
