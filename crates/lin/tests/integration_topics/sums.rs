//! Sum types, tagged unions, and union narrowing.

#[allow(unused_imports)]
use super::*;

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
