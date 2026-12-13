//! Maps and map-valued fields.

#[allow(unused_imports)]
use super::*;

#[test]
fn test_map_literal_and_built_keys_agree_at_every_hash_length() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val z = toString(7)
val m: { String: Int32 } = {
  "7": 1, "ab7": 2, "abcdef7": 3, "abcdefg7": 4, "abcdefgh7": 5,
  "abcdefghijklmno7": 6, "abcdefghijklmnop7": 7, "héllo7": 8,
  "abcdefghijklmnopqrstuvwxyz012345678907": 9
}
var bad = 0
bad = bad + (m["${z}"] ?? 100) - 1
bad = bad + (m["ab${z}"] ?? 100) - 2
bad = bad + (m["abcdef${z}"] ?? 100) - 3
bad = bad + (m["abcdefg${z}"] ?? 100) - 4
bad = bad + (m["abcdefgh${z}"] ?? 100) - 5
bad = bad + (m["abcdefghijklmno${z}"] ?? 100) - 6
bad = bad + (m["abcdefghijklmnop${z}"] ?? 100) - 7
bad = bad + (m["héllo${z}"] ?? 100) - 8
bad = bad + (m["abcdefghijklmnopqrstuvwxyz01234567890${z}"] ?? 100) - 9

var rev: { String: Int32 } = {}
rev["${z}"] = 1
rev["ab${z}"] = 2
rev["abcdefg${z}"] = 4
rev["abcdefghijklmnop${z}"] = 7
var bad2 = 0
bad2 = bad2 + (rev["7"] ?? 100) - 1
bad2 = bad2 + (rev["ab7"] ?? 100) - 2
bad2 = bad2 + (rev["abcdefg7"] ?? 100) - 4
bad2 = bad2 + (rev["abcdefghijklmnop7"] ?? 100) - 7
bad2 = bad2 + (rev["abcdefghijklmnop8"] ?? 0)
print(toString(bad))
print(toString(bad2))
"#);
    assert_eq!(output, vec!["0", "0"]);
}

#[test]
fn test_map_literal_key_lookup_matches_dynamic_and_literal_slot_keys() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

type M = { String: Int32 }
val dyn = (head: String, tail: String): String => "${head}${tail}"

var built: M = {}
built[dyn("", "")] = 1
built[dyn("a", "")] = 2
built[dyn("abc", "defg")] = 3
built[dyn("abcd", "efgh")] = 4
built[dyn("abcdefgh", "ijklmnop")] = 5
built[dyn("abcdefgh", "ijklmnopq")] = 6
built[dyn("abcdefghijklmnopqrst", "uvwxyz0123456789ABCD")] = 7
built[dyn("héllo ", "wörld ✓")] = 8

val lit: M = {
  "": 11,
  "a": 12,
  "abcdefg": 13,
  "abcdefgh": 14,
  "abcdefghijklmnop": 15,
  "abcdefghijklmnopq": 16,
  "abcdefghijklmnopqrstuvwxyz0123456789ABCD": 17,
  "héllo wörld ✓": 18
}

val show = (v: Int32 | Null): String => toString(v ?? -1)

print(show(built[""]))
print(show(built["a"]))
print(show(built["abcdefg"]))
print(show(built["abcdefgh"]))
print(show(built["abcdefghijklmnop"]))
print(show(built["abcdefghijklmnopq"]))
print(show(built["abcdefghijklmnopqrstuvwxyz0123456789ABCD"]))
print(show(built["héllo wörld ✓"]))
print(show(built["abcdefgz"]))
print(show(built["abcdefghijklmnopz"]))
print(show(built["abcdefghijklmnopqz"]))
print(show(built["abcdefghijklmnopqrstuvwxyz0123456789ABCz"]))
print(show(lit[""]))
print(show(lit["a"]))
print(show(lit["abcdefg"]))
print(show(lit["abcdefgh"]))
print(show(lit["abcdefghijklmnop"]))
print(show(lit["abcdefghijklmnopq"]))
print(show(lit["abcdefghijklmnopqrstuvwxyz0123456789ABCD"]))
print(show(lit["héllo wörld ✓"]))
print(show(lit["b"]))
print(show(lit[dyn("abcdefgh", "")]))
print(show(lit[dyn("abcdefgh", "ijklmnopq")]))
print(show(lit[dyn("abcdefgh", "ijklmnopz")]))
"#);
    assert_eq!(
        output,
        vec![
            "1", "2", "3", "4", "5", "6", "7", "8", "-1", "-1", "-1", "-1",
            "11", "12", "13", "14", "15", "16", "17", "18", "-1", "14", "16", "-1"
        ]
    );
}

#[test]
fn test_map_read_modify_write_with_plain_string_keys() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { keys } from "std/object"

val counts: { String: Int64 } = {}
val words: String[] = ["a", "bb", "a", "ccc", "bb", "a"]
range(0, 6).for(i =>
  val k = words[i]
  val cur = counts[k]
  match cur
    is Int64 => counts[k] = cur + 1
    else => counts[k] = 1
)
print(toString(counts["a"] ?? -1))
print(toString(counts["bb"] ?? -1))
print(toString(counts["ccc"] ?? -1))
print(toString(keys(counts)))
"#);
    assert_eq!(output, vec!["3", "2", "1", r#"["a", "bb", "ccc"]"#]);
}

#[test]
fn test_map_read_without_write_on_every_path_does_not_insert() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { length } from "std/array"
import { keys } from "std/object"

val seen: { String: Int64 } = {}
val words: String[] = ["x", "y", "x", "z"]
range(0, 4).for(i =>
  val k = words[i]
  val cur = seen[k]
  match cur
    is Int64 => seen[k] = cur + 10
    else => null
)
print(toString(length(keys(seen))))
"#);
    assert_eq!(output, vec!["0"]);
}

#[test]
fn test_map_read_modify_write_key_set_elsewhere_and_dynamic_keys() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"

val totals: { String: Int64 } = {}
range(0, 10).for(i =>
  val k = "k${i % 3}"
  totals[k] = 100
  val cur = totals[k]
  match cur
    is Int64 => totals[k] = cur + i
    else => totals[k] = -1
)
print(toString(totals["k0"] ?? -1))
print(toString(totals["k1"] ?? -1))
print(toString(totals["k2"] ?? -1))
"#);
    assert_eq!(output, vec!["109", "107", "108"]);
}

#[test]
fn test_map_read_modify_write_through_an_alias_write_in_the_window() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { length } from "std/array"
import { keys } from "std/object"

val counts: { String: Int64 } = {}
val alias = counts
range(0, 200).for(i =>
  val k = "k${i % 50}"
  val cur = counts[k]
  alias["x${i}"] = 1
  match cur
    is Int64 => counts[k] = cur + 1
    else => counts[k] = 1
)
print(toString(length(keys(counts))))
print(toString(counts["k7"] ?? -1))
print(toString(counts["x199"] ?? -1))
"#);
    assert_eq!(output, vec!["250", "4", "1"]);
}

#[test]
fn test_map_second_read_of_the_key_in_the_window_still_sees_absent() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val counts: { String: Int64 } = {}
val k = "a"
counts[k] = (counts[k] ?? 10) + (counts[k] ?? 10)
print(toString(counts["a"] ?? -1))
counts[k] = (counts[k] ?? 10) + (counts[k] ?? 10)
print(toString(counts["a"] ?? -1))
"#);
    assert_eq!(output, vec!["20", "40"]);
}

#[test]
fn test_map_read_value_returned_out_of_the_window_is_not_fused() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val counts: { String: Int64 } = {}
val bump = (k: String): Int64 | Null =>
  val cur = counts[k]
  counts[k] = (cur ?? 0) + 1
  cur
print(toString(bump("a") ?? -1))
print(toString(bump("a") ?? -1))
print(toString(bump("a") ?? -1))
print(toString(counts["a"] ?? -1))
"#);
    assert_eq!(output, vec!["-1", "1", "2", "3"]);
}

#[test]
fn test_map_read_modify_write_when_the_slot_is_reassigned_before_the_read() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

var counts: { String: Int64 } = { "a": 1 }
val reset = (): Int64 =>
  counts = { "a": 100 }
  0
val k = "a"
counts[k] = reset() + (counts[k] ?? 0) + 1
print(toString(counts["a"] ?? -1))
"#);
    assert_eq!(output, vec!["101"]);
}

#[test]
fn test_map_read_modify_write_on_a_map_decoded_from_json() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { fromJson } from "std/json"

type Counts = { String: Int32 }
var counts: Counts = {}
val decoded = Counts.fromJson({ "a": 1, "b": 2 })
match decoded
  is Counts => counts = decoded
  else => null
range(0, 5).for(i =>
  val k = if i % 2 == 0 then "a" else "c"
  val cur = counts[k]
  match cur
    is Int32 => counts[k] = cur + 1
    else => counts[k] = 1
)
print(toString(counts["a"] ?? -1))
print(toString(counts["b"] ?? -1))
print(toString(counts["c"] ?? -1))
"#);
    assert_eq!(output, vec!["4", "2", "2"]);
}

#[test]
fn test_map_read_modify_write_with_integer_keys() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { keys } from "std/object"

val hits: { Int32: Int32 } = {}
val dense: { UInt32: Int32 } = {}
val signed: { Int64: Int64 } = {}
range(0, 12).for(i =>
  val b = (i % 4) - 2
  val cur = hits[b]
  match cur
    is Int32 => hits[b] = cur + 1
    else => hits[b] = 1
  val d = i % 3
  val dc = dense[d]
  match dc
    is Int32 => dense[d] = dc + 10
    else => dense[d] = 10
  val s: Int64 = i * 1000000000i64
  val sc = signed[s % 3000000000i64]
  match sc
    is Int64 => signed[s % 3000000000i64] = sc + 1
    else => signed[s % 3000000000i64] = 1
)
print(toString(hits[-2] ?? -1))
print(toString(hits[1] ?? -1))
print(toString(keys(hits)))
print(toString(dense[0] ?? -1))
print(toString(signed[0] ?? -1))
"#);
    assert_eq!(output, vec!["3", "3", r#"[-2, -1, 0, 1]"#, "40", "4"]);
}

#[test]
fn test_map_integer_read_without_write_on_every_path_does_not_insert() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { length } from "std/array"
import { keys } from "std/object"

val seen: { Int32: Int32 } = {}
range(0, 5).for(i =>
  val b = i % 2
  val cur = seen[b]
  match cur
    is Int32 => seen[b] = cur + 1
    else => null
)
print(toString(length(keys(seen))))
"#);
    assert_eq!(output, vec!["0"]);
}

#[test]
fn test_map_integer_second_read_of_the_key_in_the_window_still_sees_absent() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val counts: { Int32: Int64 } = {}
val k = 7
counts[k] = (counts[k] ?? 10) + (counts[k] ?? 10)
print(toString(counts[7] ?? -1))
counts[k] = (counts[k] ?? 10) + (counts[k] ?? 10)
print(toString(counts[7] ?? -1))
"#);
    assert_eq!(output, vec!["20", "40"]);
}

#[test]
fn test_map_integer_read_value_returned_out_of_the_window_is_not_fused() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val counts: { Int32: Int64 } = {}
val bump = (k: Int32): Int64 | Null =>
  val cur = counts[k]
  counts[k] = (cur ?? 0) + 1
  cur
print(toString(bump(3) ?? -1))
print(toString(bump(3) ?? -1))
print(toString(bump(3) ?? -1))
print(toString(counts[3] ?? -1))
"#);
    assert_eq!(output, vec!["-1", "1", "2", "3"]);
}

#[test]
fn test_map_integer_read_modify_write_through_an_alias_write_in_the_window() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { length } from "std/array"
import { keys } from "std/object"

val counts: { Int32: Int64 } = {}
val alias = counts
range(0, 200).for(i =>
  val k = i % 50
  val cur = counts[k]
  alias[1000 + i] = 1
  match cur
    is Int64 => counts[k] = cur + 1
    else => counts[k] = 1
)
print(toString(length(keys(counts))))
print(toString(counts[7] ?? -1))
print(toString(counts[1199] ?? -1))
"#);
    assert_eq!(output, vec!["250", "4", "1"]);
}

#[test]
fn test_map_integer_read_modify_write_on_a_decoded_map_the_runtime_declines() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { fromJson } from "std/json"

type Counts = { Int32: Int64 }
var counts: Counts = {}
val decoded = Counts.fromJson({ "1": 5, "2": 7 })
match decoded
  is Counts => counts = decoded
  else => print("decode failed")
range(0, 5).for(i =>
  val k = if i % 2 == 0 then 1 else 3
  val cur = counts[k]
  match cur
    is Int64 => counts[k] = cur + 1
    else => counts[k] = 1
)
print(toString(counts[1] ?? -1))
print(toString(counts[2] ?? -1))
print(toString(counts[3] ?? -1))
"#);
    assert_eq!(output, vec!["8", "7", "2"]);
}

// #580: a key of the wrong kind on an int-keyed map behind `| Null` is a type error, as it is on the map itself
// (it used to read `Null`).
#[test]
fn test_wrong_key_kind_on_a_nullable_int_keyed_map_is_a_type_error() {
    let err = run_expect_err(r#"import { print } from "std/io"
val u3: { Int32: String } | Null = { 3: "x" }
val fk = 3.0
print(u3[fk])
"#);
    assert!(err.contains("is keyed by `Int32`, but the key is `Float64`"), "{err}");
    let out = run(r#"import { print } from "std/io"
val u3: { Int32: String } | Null = { 3: "x" }
val k = 3
print(u3[k])
val s: { String: Int32 } | Null = { "a": 1 }
print(s["a"])
"#);
    assert_eq!(out, vec!["x", "1"]);
}

// #544: a packed record read out of a typed map is projected into a fresh struct, which the read must own (it was treated
// as a borrowed view, leaking one record per read).
#[test]
fn test_reading_a_record_out_of_a_typed_map_does_not_leak() {
    let src = r##"import { print } from "std/io"
import { range, for } from "std/iter"
val m: { String: { "b": Int32 } } = {}
val mi: { Int32: { "b": Int32 } } = {}
var sum = 0
range(0, 200).for(i =>
  m["k"] = { "b": i, "a": "s" }
  mi[1] = { "b": i }
  sum = sum + m["k"]["b"]
  val r = m["k"]
  val q = mi[1]
  sum = sum + r["b"] + (q["b"] ?? 0)
)
print(sum)
"##;
    let expected = vec!["59700"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}
