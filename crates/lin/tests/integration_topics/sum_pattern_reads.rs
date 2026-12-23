//! Nested patterns on a field of a sum variant.

use super::*;

fn assert_clean(source: &str, expected: &[&str]) {
    assert_eq!(run(source), expected);
    if let Some(out) = run_asan_case(source, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_a_nested_pattern_on_a_sum_variant_field_frees_its_read() {
    let source = r#"import { print } from "std/io"
import { toString } from "std/string"
val anyS = (x: AnyVal): String => x.toString()
type R = { "v": Int32 }
type H = { "l": R[] }
type B = { "t": "arr", "k": R[] } | { "t": "ints", "i": Int32[] } | { "t": "rec", "r": R } | { "t": "map", "m": { String: Int32 } } | { "t": "deep", "h": H } | { "t": "tup", "p": [R, Int32] }
val f = (s: B): String =>
  val r = match s
    has { "t": "arr", "k": [x] } => anyS(x)
    has { "t": "arr", "k": [x, ...rest] } => anyS(rest)
    has { "t": "ints", "i": [x] } => anyS(x)
    has { "t": "rec", "r": { "v": x } } => anyS(x)
    has { "t": "map", "m": { "v": x } } => anyS(x)
    has { "t": "deep", "h": { "l": [x] } } => anyS(x)
    has { "t": "tup", "p": [x, y] } => anyS(x)
    else => "other"
  return r
val g = (s: B | Null): String =>
  val r = match s
    has { "t": "ints", "i": [x] } => anyS(x)
    else => "other"
  return r
print(f({ "t": "arr", "k": [{ "v": 1 }] }))
print(f({ "t": "arr", "k": [{ "v": 1 }, { "v": 2 }] }))
print(f({ "t": "ints", "i": [3] }))
print(f({ "t": "rec", "r": { "v": 4 } }))
print(f({ "t": "map", "m": { "v": 5 } }))
print(f({ "t": "deep", "h": { "l": [{ "v": 6 }] } }))
print(f({ "t": "tup", "p": [{ "v": 7 }, 1] }))
print(g({ "t": "ints", "i": [8] }))
"#;
    assert_clean(source, &[r#"{"v": 1}"#, r#"[{"v": 2}]"#, "3", "4", "5", r#"{"v": 6}"#, r#"{"v": 7}"#, "8"]);
}

#[test]
fn test_a_nested_pattern_on_a_recursive_child_reads_the_child() {
    let source = r#"import { print } from "std/io"
import { toString } from "std/string"
val anyS = (x: AnyVal): String => x.toString()
type E = { "t": "n", "v": Int32 } | { "t": "a", "l": E } | { "t": "b", "k": E[] } | { "t": "c", "o": E | Null }
val f = (s: E): String =>
  val r = match s
    has { "t": "a", "l": { "t": "n", "v": v } } => anyS(v)
    has { "t": "a", "l": { "t": "b", "k": [x] } } => anyS(x)
    has { "t": "c", "o": { "t": "n", "v": v } } => anyS(v)
    else => "other"
  return r
print(f({ "t": "a", "l": { "t": "n", "v": 2 } }))
print(f({ "t": "a", "l": { "t": "b", "k": [{ "t": "n", "v": 3 }] } }))
print(f({ "t": "c", "o": { "t": "n", "v": 4 } }))
print(f({ "t": "c", "o": null }))
"#;
    assert_clean(source, &["2", r#"{"t": "n", "v": 3}"#, "4", "other"]);
}
