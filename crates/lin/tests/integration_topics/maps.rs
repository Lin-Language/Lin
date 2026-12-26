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
  return cur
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
  return 0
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
  return cur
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

// Path-8 Step 8.1 regression: a 3-stage fused chain whose FIRST stage is a `map` consuming the source
// record, followed by a `filter`, then a terminal. The map frees the per-iteration source materialize;
// the downstream filter's drop path must NOT free it again (double-free → `lin_sealed_release` UAF on
// the 24-byte packed element). Covers map.filter.reduce, map.filter (array terminal) and map.filter.for.
// id 0..5 → dist*2 → keep >4 → {6,8,10} sum 24 / count 3 / for-sum 24.
#[test]
fn test_fused_map_first_then_filter_chain() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, reduce, for } from "std/iter"
import { length } from "std/array"

type Rec = { "id": Int32, "dur": Int32 }
val recs: Rec[] = [
  { "id": 0, "dur": 0 },
  { "id": 1, "dur": 1 },
  { "id": 2, "dur": 2 },
  { "id": 3, "dur": 3 },
  { "id": 4, "dur": 4 },
  { "id": 5, "dur": 5 }
]
// map FIRST, then filter, then reduce
val total = recs.map(r => r["dur"] * 2).filter(x => x > 4).reduce(0, (a, x) => a + x)
print(toString(total))
// map FIRST, then filter -> array terminal
val kept: Int32[] = recs.map(r => r["dur"] * 2).filter(x => x > 4)
print(toString(length(kept)))
// map FIRST, then filter, then for
var s = 0
recs.map(r => r["dur"] * 2).filter(x => x > 4).for(x => s = s + x)
print(toString(s))
"#);
    assert_eq!(output, vec!["24", "3", "24"]);
}

#[test]
fn test_map_index_place_narrows_through_if_null_test() {
    // Repro 2: the `{String:T}` map-build idiom. A map-index read `m[k]` is typed `T | Null`
    // (safe-bracket §6.1); `if m[k] != null then m[k] else []` must narrow the then-branch re-read
    // of `m[k]` to `T` so it is assignable to a `T[]` binding. Before the fix this failed with
    // "Expected type Int32[], got Int32[] | Null" — narrowing only fired for simple identifiers,
    // not index places. The whole loop builds a 2-key map (k = "r0"/"r1"), 3 entries each.
    let output = run(r#"import { range, for } from "std/iter"
import { push, length } from "std/array"
import { keys } from "std/object"
import { print } from "std/io"
import { toString } from "std/string"

var m: { String: Int32[] } = {}
range(0, 6).for(i =>
  val k = "r${i % 2}"
  var cur: Int32[] = if m[k] != null then m[k] else []
  m[k] = cur
  push(cur, i))
print(toString(length(keys(m))))
print(toString(length(m["r0"])))
print(toString(length(m["r1"])))
"#);
    assert_eq!(output, vec!["2", "3", "3"]);
}

#[test]
fn test_index_sig_string_key_still_map_and_bad_key_errors() {
    // The `{ String: V }` map form is UNCHANGED: arbitrary string keys, read yields `V | Null`.
    let output = run(r#"import { print } from "std/io"

type Seen = { String: Boolean }
var s: Seen = {}
s["x"] = true
print(if s["x"] != null then "present" else "absent")
print(if s["y"] != null then "present" else "absent")
"#);
    assert_eq!(output, vec!["present", "absent"]);

    // A key type that is Float (not String, not integer, not string-literal union) is rejected.
    let err = run_expect_err(r#"type R = { Float64: Boolean }
"#);
    assert!(
        err.contains("Index-signature key type must be String"),
        "expected index-sig key error, got: {err}"
    );
    // Int32 is now a VALID index-signature key (numeric-key maps feature).
    let _accepted = check_source(r#"type R = { Int32: Boolean }"#);
    // A String-keyed map read with an int key is still rejected.
    let err2 = run_expect_err(r#"type M = { String: Boolean }
val f = (m: M, k: Int32): Boolean => m[k] ?? false
"#);
    assert!(
        err2.contains("keyed by") && err2.contains("String") && err2.contains("Int32"),
        "expected String-key error with Int32, got: {err2}"
    );
}

#[test]
fn test_keys_over_non_string_keyed_map_returns_native_key_type() {
    // ADR-026 (revised): `keys`/`values`/`entries` accept a map with ANY key type (`{ UInt8: V }`,
    // `{ DateNumber: V }`, …), not just `{ String: V }`. `keys()` returns the keys in their NATIVE
    // type `K[]` — a `{ UInt8: V }` map yields a `UInt8[]` of INTEGERS (3, 10), usable to re-index
    // the map and in arithmetic, NOT a stringified `String[]`.
    let output = run(r#"import { print } from "std/io"
import { keys, values } from "std/object"
import { length } from "std/array"
import { toString } from "std/string"
import { for } from "std/iter"

type M = { UInt8: String }

var m: M = {}
m[3] = "three"
m[10] = "ten"
val k: UInt8[] = m.keys()
print(toString(length(k)))
// Native int keys: iterate them, re-index the map with them, and do arithmetic.
k.for(key => print(toString(key)))
k.for(key => print(toString(m[key] ?? "?")))
print(toString(k[0] + 1))
m.values().for(v => print(v))
"#);
    assert_eq!(
        output,
        vec!["2", "3", "10", "three", "ten", "4", "three", "ten"]
    );

    // A non-map argument is still rejected: `keys(5)`, `keys("s")`, `keys([1,2])` are errors.
    for bad in ["keys(5)", "keys(\"s\")", "keys([1, 2])"] {
        let err = run_expect_err(&format!(
            "import {{ keys }} from \"std/object\"\nval x = {bad}\n"
        ));
        assert!(
            err.contains("Argument 1 has type"),
            "expected arg-type rejection for {bad}, got: {err}"
        );
    }

    // A String-keyed map keeps working exactly as before.
    let s = run(r#"import { print } from "std/io"
import { keys } from "std/object"
import { for } from "std/iter"
type S = { String: String }
var m: S = {}
m["a"] = "alpha"
m["b"] = "beta"
m.keys().for(key => print(key))
"#);
    assert_eq!(s, vec!["a", "b"]);
}

#[test]
fn test_chained_nested_map_index_resolves_value_type_and_narrows() {
    // A chained index `idx[a][b]` over a nested map `{ String: { K: V } }` resolves to
    // `V | Null` — identical to binding the intermediate — rather than collapsing to a fresh
    // TypeVar (`?T | Null`), which previously defeated downstream `is`/narrowing. Here the inner
    // value is a union; the chained read must narrow to `Transfer` and read its field back.
    let output = run(r#"import { print } from "std/io"

type Trip = { "tripId": String }
type Transfer = { "origin": String, "destination": String, "duration": UInt32 }
type Connection = [Trip, Int32, Int32]
type Inner = { UInt8: Connection | Transfer }
type Index = { String: Inner }

val f = (idx: Index, dest: String): String =>
  val c = idx[dest][3]
  return if c is Transfer then c["origin"] else "none"

val t: Transfer = { "origin": "PADTON", "destination": "READING", "duration": 25 }
var inner: Inner = {}
inner[3] = t
var idx: Index = {}
idx["A"] = inner

print(f(idx, "A"))
print(f(idx, "B"))
"#);
    assert_eq!(output, vec!["PADTON", "none"]);

    // The pure type-check repro (chained read names the inner value type, not `?T`).
    let (ok, msg) = check_source(r#"type V = { "x": Int32 }
type Index = { String: { UInt8: V } }
val f = (idx: Index, dest: String): V | Null =>
  return idx[dest][3]
"#);
    assert!(ok, "chained nested-map index should type-check to `V | Null`, got: {msg}");
}

#[test]
fn test_map_read_with_non_string_key_rejected() {
    // A `{ String: T }` map READ must reject a non-String key (mirrors the index-ASSIGN guard,
    // which already did). Previously a numeric key passed type-checking and emitted invalid LLVM
    // (`lin_map_get` takes a string pointer, so an integer key produced a malformed call — "Call
    // parameter type does not match function signature"). Now it is a clear type error.
    let err = run_expect_err(r#"type M = { String: Boolean }
val f = (m: M, k: UInt32): Boolean => m[k] ?? false
"#);
    assert!(
        err.contains("keyed by") && err.contains("String") && err.contains("UInt32"),
        "expected a String-key error mentioning UInt32, got:\n{err}"
    );

    // A genuine String key still reads fine (guard does not over-reject).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type M = { String: Boolean }
var store: M = {}
store["x"] = true
val f = (tbl: M, k: String): Boolean => tbl[k] ?? false
print(toString(f(store, "x")))
print(toString(f(store, "y")))
"#);
    assert_eq!(output, vec!["true", "false"]);
}

/// #881 (0c): a negative integer is a key of an integer-keyed map, not a position: the write stores
/// under it, through `[]=` on a map, a map behind a union and a nested map.
#[test]
fn test_int_keyed_map_negative_key_still_writes() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { keys } from "std/object"
import { length } from "std/array"
val neg = (n: Int32): Int32 => 0 - n
var m: { Int32: String } = {}
m[neg(1)] = "neg"
m[-5] = "five"
m[0] = "zero"
print("${m[neg(1)] ?? "?"} ${m[-5] ?? "?"} ${m[0] ?? "?"} ${toString(length(keys(m)))}")
var nested: { String: { Int64: Int32 } } = {}
nested["a"][0i64 - 7i64] = 70
print(toString(nested["a"][-7i64] ?? 0))
val either: { Int32: Int32 } | Int32[] = if neg(1) < 0 then { 1: 10 } else [1, 2]
either[neg(2)] = 20
print(toString(either))
"#);
    assert_eq!(out, vec!["neg five zero 3", "70", r#"{"1": 10, "-2": 20}"#]);
}

#[test]
fn test_cyclic_imports_exported_map_alias_indexed_across_cycle() {
    // ADR-033 follow-up: an exported MAP alias (`type ST = { String: UInt32 }`) defined in one SCC
    // member, imported by a peer and used as a PARAMETER type that the peer then INDEXES. Before the
    // type-alias seeding became a fixpoint that tolerated unresolved member bodies, the first sweep
    // checked the peer with `ST` still a placeholder TypeVar, so `src[k]` lost its value type and
    // nullability — `src[k] ?? d` errored "left operand of `??` is never null (its type is ?Tn)" and
    // that body error aborted the whole SCC before `ST`'s alias was ever harvested. Now `ST` resolves
    // to its real map definition, so indexing yields `UInt32 | Null` and the `??` is legal.
    let dir = std::env::temp_dir().join(format!("lin_cyc_mapalias_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("a.lin"),
        "import { helper } from \"b\"\n\
         export type ST = { String: UInt32 }\n\
         export val go = (): UInt32 =>\n  \
           val m: ST = { \"x\": 1 }\n  \
           return helper(m, \"x\")\n").unwrap();
    std::fs::write(dir.join("b.lin"),
        "import { ST } from \"a\"\n\
         export val helper = (src: ST, k: String): UInt32 =>\n  \
           return src[k] ?? 99\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ go }} from "{d}/a"
print(toString(go()))
"#, d = dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["1"]);
}

#[test]
fn test_cyclic_imports_map_keyed_by_imported_alias_across_cycle() {
    // Regression: a MAP type whose KEY is a type alias IMPORTED from a module OUTSIDE the import
    // cycle. `a` <-> `b` form an SCC; `c` (which exports `type Sid = String`) sits outside it.
    // `a` defines `type M = { Sid: UInt32 }` — a String-keyed map, because `Sid` is an alias of
    // String. The SCC's type-alias harvest (sweep A in `check_scc`) used to resolve `M`'s body with
    // only its SCC-peer aliases in scope, so the imported key alias `Sid` fell back to a placeholder
    // TypeVar; the index-signature arm then could not prove a String key and `M` degraded to a
    // fixed-shape RECORD with a literal field named "Sid". The peer `b`, indexing `m[k]` dynamically,
    // was rejected with "`M` is a fixed-shape record and cannot be indexed dynamically". The harvest
    // now also seeds each SCC member's ACYCLIC imported type aliases, so `Sid` resolves to String and
    // `M` is correctly a `{ String: UInt32 }` map — `m[k]` is legal and an empty map yields `?? 99`.
    let dir = std::env::temp_dir().join(format!("lin_cyc_impkey_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("c.lin"), "export type Sid = String\n").unwrap();
    std::fs::write(dir.join("a.lin"),
        "import { useM } from \"b\"\n\
         import { Sid } from \"c\"\n\
         export type M = { Sid: UInt32 }\n\
         val seed: M = {}\n\
         export val go = (): UInt32 => useM(seed, \"x\")\n").unwrap();
    std::fs::write(dir.join("b.lin"),
        "import { M } from \"a\"\n\
         export val useM = (m: M, k: String): UInt32 => m[k] ?? 99\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ go }} from "{d}/a"
print(toString(go()))
"#, d = dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["99"]);
}

#[test]
fn test_typed_map_index_signature() {
    // Typed index-signature map `{ String: T }` (ADR-026): the hashed `LinMap` backing.
    // Insert/lookup of distinct keys, overwrite (length stays put), missing key -> Null,
    // and keys()/values() over the map. The empty `{}` literal infers `{ String: Int32 }`
    // from its annotation context.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { keys, values } from "std/object"
import { length } from "std/array"

var m: { String: Int32 } = {}
m["apple"] = 3
m["banana"] = 7
m["apple"] = 10
print(toString(m["apple"]))
print(toString(m["banana"]))
print(toString(m["missing"]))
print(toString(length(keys(m))))
print(toString(length(values(m))))
"#);
    assert_eq!(output, vec!["10", "7", "null", "2", "2"]);
}

#[test]
fn test_json_not_assignable_to_typed_map() {
    // Type-soundness: there is intentionally NO implicit `AnyVal -> { String: T }` coercion
    // (§5.1.1, §6.3, ADR-026). An `AnyVal` value's runtime payload is a `LinObject` (or any tag),
    // NOT a `LinMap`; relabelling it to the index-signature map type at the call boundary does
    // not convert the representation, so the callee would then read `LinObject` memory as a
    // `LinMap` and corrupt it. The value must be decoded via `fromJson` / narrowing instead.
    // This closes the trusted-stdlib (`lenient_json`) hole: even the stdlib's permissive
    // AnyVal-widening must NOT manufacture this coercion (compat.rs `(TypeVar(MAX), Map) => false`,
    // which fires AHEAD of the lenient `AnyVal -> concrete` arm). The same rejection holds in user
    // code, exercised here.
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"

val sink = (m: { String: Int32 }): Int32 => 0

val j: AnyVal = { "a": 1, "b": 2 }
print(toString(sink(j)))
"#);
    assert!(
        err.contains("expected { String: Int32 }"),
        "expected a AnyVal -> map argument-type rejection, got: {err}"
    );
}

#[test]
fn test_typed_map_still_widens_to_json_sink() {
    // The SOUND direction `{ String: T } -> AnyVal` must keep working: a typed map flows into a
    // `AnyVal` parameter of a tag-aware reader (keys/values/entries dispatch on the runtime tag),
    // which is representation-safe. This is the companion to `test_json_not_assignable_to_typed_map`
    // — the carve-out closes only the unsound direction, not this one.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { keys, values } from "std/object"
import { length } from "std/array"

var m: { String: Int32 } = {}
m["a"] = 1
m["b"] = 2
// `keys`/`values` are typed `(AnyVal): ...`; passing the typed map here is `{String:Int32} -> AnyVal`.
print(toString(length(keys(m))))
print(toString(length(values(m))))
"#);
    assert_eq!(output, vec!["2", "2"]);
}

#[test]
fn test_typed_map_scales_linear_not_quadratic() {
    // The O(1)-average hashed backing: insert N distinct keys then look every one back up.
    // With the old O(n) assoc-list this is O(n^2); the LinMap makes it O(n). A correctness
    // check (every key reads back its value, summed) doubles as the bench oracle.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { keys } from "std/object"
import { length } from "std/array"
import { for, range } from "std/iter"

var m: { String: Int32 } = {}
range(0, 5000).for(i => m["k${toString(i)}"] = i)
var sum = 0i64
range(0, 5000).for(i =>
  val v = m["k${toString(i)}"]
  match v
    is Int32 => sum = sum + v
    else => sum = sum
)
print(toString(length(keys(m))))
print(toString(sum))
"#);
    // sum_{i=0..4999} i = 4999*5000/2 = 12497500
    assert_eq!(output, vec!["5000", "12497500"]);
}

#[test]
fn test_typed_map_flat_scalar() {
    // Consolidated ADR-026 flat-scalar typed-map behaviours (5 former one-build tests → one
    // program; each case keeps a uniquely-named map/binding and its assertions, preserved in
    // order). Flat-scalar value types store the scalar UNBOXED inline in the slot (no per-value
    // heap box); the union `T|Null` carries the boxed-scalar tag for T on read-back.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { keys, values, entries } from "std/object"
import { length } from "std/array"

// unboxed: insert/overwrite/lookup, missing key -> Null, keys/values/entries.
var mu: { String: Int64 } = {}
mu["a"] = 100i64
mu["b"] = 200i64
mu["a"] = 111i64
print(toString(mu["a"]))
print(toString(mu["b"]))
print(toString(mu["nope"]))
print(toString(length(keys(mu))))
print(toString(length(values(mu))))
print(toString(length(entries(mu))))

// numeric_width: an Int32 source value stored into a { String: Int64 } map widens to T before
// storing, so `is Int64` matches and the value is byte-correct. A wrong tag (TAG_INT32) would
// miss the arm and yield 0. sum_{i=0..999} i = 499500.
var mw: { String: Int64 } = {}
range(0, 1000).for(i => mw["k${toString(i)}"] = i)
var sumw = 0i64
range(0, 1000).for(i =>
  val v = mw["k${toString(i)}"]
  match v
    is Int64 => sumw = sumw + v
    else => sumw = sumw
)
print(toString(sumw))

// float: Float64 flat-scalar values stored unboxed (TAG_FLOAT64 payload = f64 bits).
var mf: { String: Float64 } = {}
mf["pi"] = 3.5
mf["e"] = 2.5
mf["pi"] = 1.25
val fa = mf["pi"]
val fb = mf["e"]
val sumf = match fa
  is Float64 => match fb
    is Float64 => fa + fb
    else => 0.0
  else => 0.0
print(toString(sumf))

// rc_stress: build/free many flat-scalar maps in a tail-recursive loop. A scalar value carries
// NO heap payload, so set/overwrite/free must do NO retain/release on it — an erroneous RC op on
// an unboxed scalar would crash or corrupt before the loop ends. sum_{i=1..30000}(i+2) =
// 450015000 + 60000 = 450075000.
val rcloop = (i: Int64, acc: Int64): Int64 =>
  return if i == 0i64 then acc
  else
    var ms: { String: Int64 } = {}
    ms["x"] = i
    ms["y"] = i + 1i64
    ms["x"] = i + 2i64
    val a = ms["x"]
    val n = match a
      is Int64 => a
      else => 0i64
    rcloop(i - 1i64, acc + n)
print(toString(rcloop(30000i64, 0i64)))

// literal: a non-empty flat-scalar map LITERAL checked against { String: Int64 } stores each
// value unboxed (narrower literal widened to T) via the same path as `m[k]=v`.
val ml: { String: Int64 } = { "a": 1, "b": 2, "c": 3 }
print(toString(ml["a"]))
print(toString(ml["c"]))
print(toString(ml["z"]))
print(toString(length(values(ml))))
"#);
    assert_eq!(
        output,
        vec![
            "111", "200", "null", "2", "2", "2", // unboxed
            "499500",                             // numeric_width
            "3.75",                               // float
            "450075000",                          // rc_stress
            "1", "3", "null", "3",                // literal
        ]
    );
}

#[test]
fn test_typed_map_nested() {
    // Regression: a NESTED typed map `{ String: { String: Int32 } }`. The inner write
    // `outer[k][k2] = v` and the chained read `outer[k][k2]` go through codegen's union/`T|Null`
    // string-key write + index paths (the inner `outer[k]` is `{ String: Int32 } | Null`, which is
    // NOT spellable as an `is`-pattern to narrow — ADR-026 §5.1.1 — so it stays a union at the
    // store/read site). Before the fix those paths only dispatched TAG_OBJECT, so a TAG_MAP inner
    // container had its nested writes silently dropped (reads returned the default) — and at scale
    // the mistyped pointer became a misaligned-pointer crash. With the fix the writes land and read
    // back correctly.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val intOr = (v: Int32 | Null, d: Int32): Int32 =>
  return match v
    is Int32 => v
    else => d

val run = (): Null =>
  var outer: { String: { String: Int32 } } = {}
  outer["r1"] = {}
  outer["r1"]["a"] = 10
  outer["r1"]["b"] = 20
  outer["r2"] = {}
  outer["r2"]["c"] = 30
  // mutate an existing inner map through the outer key
  outer["r1"]["a"] = 100
  print(toString(intOr(outer["r1"]["a"], -1)))
  print(toString(intOr(outer["r1"]["b"], -1)))
  print(toString(intOr(outer["r2"]["c"], -1)))
  print(toString(intOr(outer["r2"]["missing"], -1)))

run()
"#);
    // r1.a was overwritten 10 -> 100; r1.b = 20; r2.c = 30; a genuinely-absent key -> default -1.
    assert_eq!(output, vec!["100", "20", "30", "-1"]);
}

// std/iter unification (Stage 3/4): flatMap over a stream (each line split into fields, flattened),
// counted via reduce. "a,b,c\nd,e\nf" → 6 fields.
#[test]
fn test_stream_iter_flat_map() {
    let inp = std::env::temp_dir().join(format!("lin_ctest_fm_{}.txt", std::process::id()));
    let _ = fs::remove_file(&inp);
    fs::write(&inp, "a,b,c\nd,e\nf").unwrap();
    let inp_s = inp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, lines }} from "std/stream"
import {{ flatMap, reduce }} from "std/iter"
import {{ split }} from "std/string"

val r = readStream("{inp_s}")
val out = match r
  is Error => "open-error"
  else =>
    val total = r.lines().flatMap(l => split(l, ",")).reduce(0, (a, f) => a + 1)
    match total
      is Error => "drive-error"
      else => "fields=${{total}}"
print(out)
"#));
    let _ = fs::remove_file(&inp);
    assert_eq!(output, vec!["fields=6"]);
}

#[test]
fn test_discarded_map_result_in_loop_correct() {
    // Regression for the AnyVal call-result leak: a `map` call returns an `AnyVal` (boxed `TaggedVal*`)
    // that is bound to a per-iteration `val m` and DISCARDED. The former lowerer's owned-registration
    // `is_rc_type` gate excluded unions, so the owned box (and its inner array) was never released — a per-
    // iteration leak. The fix registers union import-fn call results so scope exit tag-releases
    // them. Correctness gate: over 20000 iterations, summing the lengths must stay exact and the
    // process must not abort (a wrong release would double-free the map result). 20000 * 3 = 60000.
    let out = run(r#"import { length } from "std/array"
import { range, for, map } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"

var c = 0
range(0, 20000).for(i =>
  val m = [1, 2, 3].map(x => x + i)
  c = c + length(m)
)
print(toString(c))
"#);
    assert_eq!(out, vec!["60000"]);
}

#[test]
fn test_map_result_bound_and_returned_from_function() {
    // A function binds a `map` result to a `val` and RETURNS it: the returned union box must be
    // KEPT (transferred to the caller at +1), not released by the callee's scope-exit teardown
    // (which would hand back freed memory). Also exercises the concrete-rc return path: `val r =
    // [..]; r` must return the array at exactly +1 (the read-retain of the trailing expression is
    // released as a redundant extra registration, fixing the return-retain leak). Calling it many
    // times and summing lengths must stay exact.
    let out = run(r#"import { length } from "std/array"
import { range, for, map } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"

val doubled = (xs: AnyVal): AnyVal =>
  val m = xs.map(x => x * 2)
  return m
var c = 0
range(0, 10000).for(i =>
  c = c + length(doubled([1, 2, 3, 4]))
)
print(toString(c))
print(toString(doubled([5, 6, 7])))
"#);
    assert_eq!(out, vec!["40000", "[10, 12, 14]"]);
}

#[test]
fn test_index_sig_map_key_string_alias_checks() {
    // A type alias that resolves to `String` is a valid index-signature (map) key. The literal
    // `String` key form must keep working too.
    let (ok, output) = check_source(
        r#"type StopID = String
type Stops = { StopID: { String: UInt8 } }
val s: Stops = {}
"#,
    );
    assert!(
        ok,
        "expected a String-alias map key to type-check, but it failed:\n{}",
        output
    );
}

#[test]
fn test_index_sig_map_key_non_string_alias_rejected() {
    // An index-signature key whose alias resolves to an Integer type is now accepted
    // (numeric-key maps feature). Float aliases are still rejected.
    let (ok, _output) = check_source(
        r#"type Bad = Int32
val m: { Bad: Int32 } = {}
"#,
    );
    assert!(
        ok,
        "expected an Int32 alias key to be accepted (numeric-key map), but it was rejected"
    );
    // A Float alias key is still rejected.
    let (ok2, output2) = check_source(
        r#"type Bad = Float64
val m: { Bad: Int32 } = {}
"#,
    );
    assert!(
        !ok2,
        "expected a Float64 map key alias to be rejected, but it passed:\n{}",
        output2
    );
    assert!(
        output2.contains("Index-signature key type must be String"),
        "expected the index-sig key error, got:\n{}",
        output2
    );
}

#[test]
fn test_int_map_basic_operations() {
    // Smoke test for { Int32: String } maps: insert, read hit, read miss, overwrite.
    let output = run(r#"import { print } from "std/io"

var m: { Int32: String } = {}
m[0] = "zero"
m[-1] = "neg"
m[42] = "forty-two"
m[1000000] = "million"
print(m[0] ?? "null")
print(m[-1] ?? "null")
print(m[42] ?? "null")
print(m[1000000] ?? "null")
print(m[7] ?? "null")
m[42] = "overwritten"
print(m[42] ?? "null")
"#);
    assert_eq!(output, vec![
        "zero",
        "neg",
        "forty-two",
        "million",
        "null",
        "overwritten",
    ]);
}

#[test]
fn test_int_map_key_zero_stores_correctly() {
    // Key 0 is the tricky case: the occupancy rule is hash==0 (not key==0), so key 0 must
    // be stored using fmix64(0) != 0 as the hash. Verifies it survives a round-trip.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

var m: { Int32: Int32 } = {}
m[0] = 99
print(toString(m[0] ?? -1))
print(toString(m[1] ?? -1))
"#);
    assert_eq!(output, vec!["99", "-1"]);
}

#[test]
fn test_int_map_wrong_key_type_rejected() {
    // Using a String key on an Int-keyed map must be a type error.
    let err = run_expect_err(r#"import { print } from "std/io"
var m: { Int32: String } = {}
m["hello"] = "world"
"#);
    assert!(
        err.contains("keyed by") || err.contains("Int32") || err.contains("String"),
        "expected Int-map string-key type error, got: {err}"
    );
}

#[test]
fn test_int_map_literal_mixed_keys_rejected() {
    // Mixing integer and string keys in the same literal is a type error.
    let err = run_expect_err(r#"import { print } from "std/io"

val m = { 1: "a", "b": "c" }
print(m[1] ?? "?")
"#);
    assert!(
        err.contains("mixed") || err.contains("integer") || err.contains("string"),
        "expected mixed-key type error, got: {err}"
    );
}

#[test]
fn test_nested_int_keyed_map_literal_roundtrip() {
    // Regression: an int-keyed map nested as the VALUE of an outer map was read back as null.
    // Root cause: `o["B"]` yields `{ UInt8: Int32 } | Null` (union), and when the inner `[1]`
    // index was compiled the codegen fell through to the `is_array_access` check (because
    // `key_ty.is_numeric()` is true), calling `lin_array_get_tagged` on the unboxed LinMap*
    // instead of `lin_map_get_int`. Both the literal-built and write-then-read variants are
    // exercised here.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

// Literal-built nested int-keyed map: o["B"][1] must return 77.
type Outer = { String: { UInt8: Int32 } }
val o: Outer = { "B": { 1: 77 } }
print(toString(o["B"][1] ?? -1))

// Write-then-read: o2["B"][1] = 99 then read back must return 99.
val o2: Outer = { "B": {} }
o2["B"][1] = 99
print(toString(o2["B"][1] ?? -1))

// Missing key still returns null: o["B"][99] is absent.
print(toString(o["B"][99] ?? -1))
"#);
    assert_eq!(output, vec!["77", "99", "-1"]);
}

#[test]
fn test_nested_map_write_auto_vivifies_intermediate_levels() {
    // Auto-vivification: a nested write `m[k1][k2] = v` creates absent intermediate MAP levels
    // (an empty map of the static value type, stored back) so the write succeeds, instead of the
    // previous silent no-op. Deep nesting vivifies every level; reads still null-propagate WITHOUT
    // mutating the intermediate.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

// Single-level: kConn["StopB"] is absent; the write must create it and persist.
type Conn = { String: String }
type CIdx = { String: { UInt8: Conn } }
val kConn: CIdx = {}
val c: Conn = { "x": "y" }
kConn["StopB"][1] = c
print(if kConn["StopB"][1] == null then "LOST" else "stored")

// Deep (3-level): o["a"] and o["a"]["b"] are both auto-created.
type T = { String: { String: { String: Int32 } } }
val o: T = {}
o["a"]["b"]["c"] = 5
print(toString(o["a"]["b"]["c"] ?? -1))

// A read through an absent intermediate must NOT vivify it.
type R = { String: { String: Int32 } }
val r: R = {}
val got = r["a"]["b"]
print(if got == null then "read-null" else "read-val")
print(if r["a"] == null then "still-absent" else "MUTATED")
"#);
    assert_eq!(output, vec!["stored", "5", "read-null", "still-absent"]);
}

// -----------------------------------------------------------------------------
// std/iter unification — Stage 2: receiver-dependent combinator return TYPING.
//
// A `std/iter` combinator (`map`/`filter`/`reduce`/`while`) applied to a Stream receiver yields a
// stream-shaped result (`Stream<U>` / `U | Error` / `Null | Error`), while the same combinator on an
// array keeps its eager array-shaped result UNCHANGED. These are `lin check`-level assertions: the
// stream combinator backends do not codegen until Stage 3, so no run tests here. Stream values come
// from `stdinStream()` (a bare `Stream`, no `| Error` open arm) to keep the receiver concrete.
// -----------------------------------------------------------------------------

#[test]
fn test_iter_stream_map_yields_stream_not_array() {
    // `stream.map(f)` must type-check AND its result must be a `Stream`, NOT an array: assert via a
    // `: Stream` annotation (accept) and a `: Int32[]` annotation (reject — the result is a Stream).
    let ok_src = r#"import { stdinStream } from "std/io"
import { map } from "std/iter"
val s: Stream = stdinStream()
val mapped: Stream = s.map(x => x)
"#;
    let (ok, out) = check_source(ok_src);
    assert!(ok, "stream.map(f) should type-check as a Stream:\n{}", out);

    let bad_src = r#"import { stdinStream } from "std/io"
import { map } from "std/iter"
val s: Stream = stdinStream()
val mapped: Int32[] = s.map(x => 1)
"#;
    let (ok, out) = check_source(bad_src);
    assert!(
        !ok,
        "stream.map(f) is a Stream, must NOT satisfy an Int32[] annotation:\n{}",
        out
    );
    assert!(
        out.contains("Stream"),
        "rejection should mention the Stream result type:\n{}",
        out
    );
}

#[test]
fn test_iter_array_map_still_yields_array_unchanged() {
    // The HARD GATE: an array receiver keeps the eager `U[]` result. Assert by chaining an
    // array-only op (`.length()` from std/array) on the map result, and by an explicit `Int32[]`
    // annotation. A `: Stream` annotation on the array result must be REJECTED.
    let ok_src = r#"import { print } from "std/io"
import { range, map } from "std/iter"
import { length } from "std/array"
val xs: Int32[] = range(0, 5).map(x => x * 2)
print(xs.length())
"#;
    let (ok, out) = check_source(ok_src);
    assert!(ok, "array map must still yield an array (chain .length()):\n{}", out);

    let bad_src = r#"import { range, map } from "std/iter"
val xs: Stream = range(0, 5).map(x => x * 2)
"#;
    let (ok, out) = check_source(bad_src);
    assert!(
        !ok,
        "array map yields an array, must NOT satisfy a `: Stream` annotation:\n{}",
        out
    );
}

#[test]
fn test_typed_map_through_function_value() {
    // Regression: a typed index-signature map (`{ String: T }`, `Type::Map`) passed through an
    // opaque `Function`-value call must survive the closure-ABI wrapper. The wrapper calls
    // `unbox_value`, which previously omitted `Type::Map` from its pointer-unboxing arm, so the
    // callee received a TAG_MAP TaggedVal box instead of the raw `LinMap*` — flattening the map
    // (flat read -> -1) or crashing on a null-pointer deref in lin-runtime/src/map.rs.
    let src = r#"
import { print } from "std/io"
import { keys } from "std/object"
import { length } from "std/array"

val buildFlat = (): { String: Int32 } =>
  var m: { String: Int32 } = {}
  m["x"] = 7
  return m

val readX = (m: { String: Int32 }): Int32 =>
  val v = m["x"]
  return match v
    is Null => -1
    else => v

val applyFlat = (fn: Function, m: { String: Int32 }): Int32 =>
  return fn(m)

val buildNested = (): { String: { String: Int32 } } =>
  var m: { String: { String: Int32 } } = {}
  var inner: { String: Int32 } = {}
  inner["a"] = 1
  inner["b"] = 2
  m["k"] = inner
  return m

val countInner = (m: { String: { String: Int32 } }): Int32 =>
  val inner = m["k"]
  return match inner
    is Null => -1
    else => length(keys(inner))

val applyNested = (fn: Function, m: { String: { String: Int32 } }): Int32 =>
  return fn(m)

val main = (): Null =>
  val f = buildFlat()
  print("flat=${applyFlat(readX, f)}")
  val n = buildNested()
  print("nested=${applyNested(countInner, n)}")

main()
"#;
    let out = run(src);
    assert_eq!(out, vec!["flat=7".to_string(), "nested=2".to_string()]);
}

/// A named index-signature (map) alias must render by its alias name in diagnostics, not its
/// expanded `{ K: V }` form — including when reached as a NESTED alias (the value type of an
/// outer map alias, surfaced via indexing). Regression for map-keyed alias display.
#[test]
fn test_check_map_alias_renders_by_name() {
    // `Arrivals` is the value type of `ArrivalsByNumChanges`; m[k] yields `Arrivals | Null`.
    let (ok, output) = check_source(
        r#"import { keys } from "std/object"
type Arrivals = { String: UInt32 }
type ArrivalsByNumChanges = { UInt8: Arrivals }
val f = (m: ArrivalsByNumChanges, k: UInt8): String[] =>
  return m[k].keys()
"#,
    );
    assert!(!ok, "expected type error, got:\n{}", output);
    assert!(
        output.contains("Arrivals | Null"),
        "expected the nested map alias to render as `Arrivals | Null`, got:\n{}",
        output
    );
    // The expanded form must NOT leak into the headline type.
    assert!(
        !output.contains("{ String: UInt32 } | Null"),
        "map alias should not appear expanded, got:\n{}",
        output
    );
}

/// A direct map-alias argument also renders by name.
#[test]
fn test_check_direct_map_alias_renders_by_name() {
    let (ok, output) = check_source(
        r#"import { trim } from "std/string"
type Arrivals = { String: UInt32 }
val a: Arrivals = { "x": 3 }
val r = trim(a)
"#,
    );
    assert!(!ok, "expected type error");
    assert!(
        output.contains("has type Arrivals"),
        "expected `has type Arrivals`, got:\n{}",
        output
    );
}

// ADR-017: expected-RESULT-type-driven generic inference, propagated through method chains.
// `Object.fromEntries(stops.map(stop => [stop, v]))` — the TS-faithful, fully-UNANNOTATED form —
// must type-check and run. The lambda's `[stop, 100]` infers as a TUPLE (not the unioned
// `(String|Int32)[]`) because the call's expected result `{ String: UInt32 }` solves
// `fromEntries`'s `T = UInt32`, which flows back through `.map` to give the lambda the expected
// return `[String, UInt32]`.
#[test]
fn test_expected_result_drives_map_fromentries_tuple() {
    let output = run(r#"import { map } from "std/iter"
import { fromEntries } from "std/object"
import { print } from "std/io"
import { toString } from "std/string"
type M = { String: UInt32 }
val build = (stops: String[]): M =>
  return stops.map(stop => [stop, 100]).fromEntries()
val m = build(["a", "b"])
print(toString(m["a"]))
print(toString(m["b"]))
"#);
    assert_eq!(output, vec!["100", "100"]);
}

// ADR-017: the PREFIX-call mirror of the dot-chain — `fromEntries(map(stops, stop => [stop, v]))`.
// The expected result `{ String: UInt32 }` drives `fromEntries`'s `T`, whose substituted parameter
// type is then pushed into the nested `map(...)` CALL argument, solving `map`'s `U` so the lambda's
// tuple is formed. No annotations anywhere.
#[test]
fn test_expected_result_drives_prefix_map_fromentries_tuple() {
    let output = run(r#"import { map } from "std/iter"
import { fromEntries } from "std/object"
import { print } from "std/io"
import { toString } from "std/string"
type M = { String: UInt32 }
val stops = ["a", "b"]
val m: M = fromEntries(map(stops, stop => [stop, 100]))
print(toString(m["a"]))
"#);
    assert_eq!(output, vec!["100"]);
}

// ADR-017 + ADR-012: `reduce(xs, {}, f): Q` where Q is a typed map — the empty `{}` init must
// be accepted without an explicit annotation when the function's declared return type pins U.
// Before this fix, the expected-result seed bound U = Q but the {} routing still fell through to
// plain inference (Object{}), and the compat check fired "Expected type Q, got {}" at .reduce.
#[test]
fn test_reduce_empty_map_init_from_expected_return() {
    let output = run(r#"import { reduce } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"
type Q = { String: Int32 }
val build = (xs: String[]): Q =>
  return xs.reduce({}, (acc, x) => acc)
val m = build(["a", "b"])
if m["a"] == null then print("null") else print("non-null")
"#);
    assert_eq!(output, vec!["null"]);
}

#[test]
fn test_map_literal_integer_keys_are_range_checked() {
    // An integer-literal key must fit the (inferred or expected) key type's width/signedness;
    // `compat` alone accepts any literal, which silently truncated `300` / `-1` to UInt8.
    for (src, needle) in [
        ("val u: UInt8 = 5\nval m = { [u]: \"a\", -1: \"b\" }\n", "integer key -1 is out of range"),
        ("val u: UInt8 = 5\nval m = { [u]: \"a\", 300: \"c\" }\n", "integer key 300 is out of range"),
        ("val m: { UInt8: String } = { 1: \"a\" }\nval y = { ...m, 300: \"big\" }\n", "integer key 300 is out of range"),
        ("val i: Int32 = 1\nval y = { [i]: \"a\", 3000000000: \"big\" }\n", "integer key 3000000000 is out of range"),
        ("val m: { UInt8: String } = { 300: \"x\" }\n", "integer key 300 is out of range"),
    ] {
        let err = run_expect_err(src);
        assert!(err.contains(needle), "for:\n{src}\ngot: {err}");
    }
    // A literal-only int map widens to Int64 when a key doesn't fit Int32 (was truncated).
    let output = run(r#"import { print } from "std/io"
val big = { 3000000000: "big", 1: "one" }
val b2: { Int64: String } = big
print(b2[3000000000] ?? "none")
val u: UInt8 = 5
print({ [u]: "a", 255: "b" })
"#);
    assert_eq!(output, vec!["big", r#"{"5": "a", "255": "b"}"#]);
}

#[test]
fn test_uint64_map_dynamic_key_iteration_is_unsigned() {
    // `lin_map_raw_key_at` (dynamic key iteration) boxes an unsigned-keyed map's keys as UInt64.
    let output = run(r#"import { print } from "std/io"
import { for } from "std/iter"
import { entries } from "std/object"
val w: UInt64 = 18446744073709551615
val m = { [w]: 1 }
m.entries(([k, v]) => print("${k}=${v}"))
"#);
    assert_eq!(output, vec!["18446744073709551615=1"]);
}

#[test]
fn test_uint64_map_inlined_entries_key_is_unsigned() {
    // Annotated `{ UInt64: V }` receiver + an inlinable capturing lambda: this takes the
    // `lower_entries_inline` slot-walk (`lin_map_raw_key_at`). Verified to FAIL when the
    // TAG_UINT64 boxing in `lin_map_raw_key_at` is reverted.
    let output = run(r#"import { print } from "std/io"
import { entries } from "std/object"
val w: UInt64 = 18446744073709551615
val m: { UInt64: Int32 } = { [w]: 1 }
var total = 0
m.entries(([k, v]) =>
  total = total + v
  print("${k}=${v}")
)
print(total)
"#);
    assert_eq!(output, vec!["18446744073709551615=1", "1"]);
}

#[test]
fn test_uint64_map_entries_and_keys_are_unsigned() {
    // An unsigned-keyed map's keys are UInt64, not Int64 (was "-1"). Since ADR-026 `entries`
    // returns the NATIVE key type (`[UInt64, Int32][]`), so the key prints as an unsigned integer.
    let output = run(r#"import { print } from "std/io"
import { entries } from "std/object"
val w: UInt64 = 18446744073709551615
val m = { [w]: 1 }
print(m.entries())
"#);
    assert_eq!(output, vec![r#"[[18446744073709551615, 1]]"#]);
}

#[test]
fn test_uint64_map_keys_display_unsigned() {
    // Unsigned map keys ≥ 2^63 are formatted as u64 by display / JSON / toString (were negative).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val w: UInt64 = 18446744073709551615
val m = { [w]: 1 }
print(m)
print(m[w] ?? 0)
print(toString(m))
val e: { UInt64: String } = {}
e[w] = "max"
print(e)
"#);
    assert_eq!(output, vec![
        r#"{"18446744073709551615": 1}"#,
        "1",
        r#"{"18446744073709551615": 1}"#,
        r#"{"18446744073709551615": "max"}"#,
    ]);
}

#[test]
fn test_map_literal_string_key_diagnostic_points_at_key() {
    // A string key mixed into an integer map literal is reported at the key, not the whole literal.
    let err = run_expect_err(r#"val m: { Int32: String } = { 1: "a" }
val x = { ...m, "s": "b" }
"#);
    assert!(err.contains("mixed key types"), "got: {err}");
    assert!(err.contains("2:17"), "expected the diagnostic at the \"s\" key (2:17), got: {err}");
}

// Substring map-key fusion: when substring() result is ONLY used as a string-map key,
// we skip the heap LinString and pass raw bytes to lin_map_get_bytes/lin_map_set_bytes.
// These tests verify correctness (RESULT matches), not just that it compiles.

#[test]
fn test_substr_fuse_map_key_only_counts_correctly() {
    // Hot-path: substring used ONLY as a map key (get + set) — fusion must fire and
    // produce the correct counts. This is the minimal kernel of knucleotide.
    let output = run(r#"import { print } from "std/io"
import { substring, toString } from "std/string"
import { while } from "std/iter"
import { toInt32 } from "std/number"
val seq = "ACGTACGTACGT"
var counts: { String: Int64 } = {}
var i = 0
while(() =>
  if i >= 8 then
    false
  else
    val key = substring(seq, i, i + 4)
    val cur = counts[key]
    counts[key] = if cur == null then 1i64 else cur + 1i64
    i = i + 1
    true
)
val ac = counts["ACGT"]
val cg = counts["CGTA"]
print("ac=${toString(ac ?? 0i64)}")
print("cg=${toString(cg ?? 0i64)}")
"#);
    // seq="ACGTACGTACGT", K=4, i=0..7:
    // ACGT: i=0,4 => 2; CGTA: i=1,5 => 2; GTAC: i=2,6 => 2; TACG: i=3,7 => 2
    assert_eq!(output, vec!["ac=2", "cg=2"]);
}

#[test]
fn test_anyval_map_not_assignable_to_concrete_map() {
    // Issue #30 / ADR-009: `{ String: AnyVal } -> { String: Int64 }` does no value conversion,
    // so it must be rejected (the string would be read back as an Int64).
    let err = run_expect_err(r#"import { print } from "std/io"
val m: { String: AnyVal } = { "q": "str" }
val z: { String: Int64 } = m
print(((z["q"] ?? 0) + 1))
"#);
    assert!(err.contains("fromJson"), "expected the fromJson hint, got: {err}");
}

#[test]
fn test_concrete_map_and_array_widen_to_anyval_as_a_whole_not_element_wise() {
    // Simplification stage 7 / decision 4: containers are invariant in their element type for a
    // non-fresh value. The WHOLE container may still be passed where `AnyVal` is expected, and a fresh
    // literal adopts the expected element type.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val m: { String: Int64 } = { "q": 1 }
val w: AnyVal = m
val a: Int64[] = [1, 2]
val b: AnyVal = a
val fresh: AnyVal[] = [1, [2, 3]]
val freshMap: { String: AnyVal } = { "k": 1, "l": [1] }
val ret = (): AnyVal[] => [[1, 2], [3]]
print(toString(w))
print(toString(b))
print(toString(fresh))
print(toString(freshMap))
print(toString(ret()))
"#);
    assert_eq!(output, vec![r#"{"q": 1}"#, "[1, 2]", "[1, [2, 3]]", r#"{"k": 1, "l": [1]}"#, "[[1, 2], [3]]"]);
}

#[test]
fn test_concrete_array_and_map_are_not_assignable_to_anyval_containers() {
    let err = run_expect_err(r#"import { print } from "std/io"
val a: Int64[] = [1, 2]
val b: AnyVal[] = a
print(b)
"#);
    assert!(err.contains("AnyVal[]"), "expected an element-type mismatch, got: {err}");
    let err = run_expect_err(r#"import { print } from "std/io"
val m: { String: Int64 } = { "q": 1 }
val w: { String: AnyVal } = m
print(w)
"#);
    assert!(err.contains("AnyVal"), "expected a map value-type mismatch, got: {err}");
}

#[test]
fn test_anyval_map_decodes_via_fromjson() {
    let output = run(r#"import { print } from "std/io"
import { fromJson } from "std/json"
import { toString } from "std/string"
type Counts = { String: Int64 }
val m: AnyVal = { "q": 5 }
val z = Counts.fromJson(m)
print(toString(z))
"#);
    assert_eq!(output, vec![r#"{"q": 5}"#]);
}

#[test]
fn test_map_expected_type_reaches_if_block_and_pinned_init() {
    let head = "import { print } from \"std/io\"\nimport { reduce } from \"std/iter\"\nval nums: Int32[] = [5, 3, 5]\n";
    for lambda_and_body in [
        // `if` body, with and without a return annotation
        "(acc: { Int32: UInt8 }, id): { Int32: UInt8 } =>\n  if id > 3 then { ...acc, [id]: 1 } else acc",
        "(acc: { Int32: UInt8 }, id) =>\n  if id > 3 then { ...acc, [id]: 1 } else acc",
        // multi-statement block body
        "(acc: { Int32: UInt8 }, id): { Int32: UInt8 } =>\n  val one: UInt8 = 1\n  return { ...acc, [id]: one }",
    ] {
        let out = run(&format!("{head}val f = nums.reduce({{}}, {lambda_and_body})\nprint(f[5])\n"));
        assert_eq!(out, vec!["1"], "for {lambda_and_body}");
    }
    // The init pins a concrete map type: the body is checked against it, not a param annotation.
    let out = run(&format!(
        "{head}val init: {{ Int32: UInt8 }} = {{}}\nval f = nums.reduce(init, (acc, id) => {{ ...acc, [id]: 1 }})\nprint(f[5])\n"
    ));
    assert_eq!(out, vec!["1"]);
    // A user HOF over AnyVal: the AnyVal sentinel must not be mistaken for a free generic slot.
    let out = run(
        "import { print } from \"std/io\"\nval app = (x: AnyVal, f: (AnyVal) => AnyVal): AnyVal => f(x)\nprint(app({ \"a\": 1 }, (r) => r[\"a\"]))\n",
    );
    assert_eq!(out, vec!["1"]);
}

// Issue #106: expected array/map types reach array and map literals through declared returns,
// if/match/block tails, nested record fields and arrays of inline records.
#[test]
fn test_array_map_literals_take_expected_type() {
    let out = run(r#"import { print } from "std/io"
type P = { "a": Int8 }
val c = true
val f = (): Int8[] => [-1, -2]
val g = (): { UInt8: Int8 } => { 200: -5 }
val l = (): P[] => [{ "a": -1 }]
val b: UInt8[] = if c then [1, 2] else [3]
val o: { "xs": UInt8[] } = { "xs": [1, 2] }
val k: { "k": Int8 }[] = [{ "k": -1 }]
val m = (): Int8[] =>
  return match c
    is true => [1]
    else => [2]
val bl = (): Int8[] =>
  val z = 1
  return [-3, 4]
val lam: () => Int8[] = () => [-7]
val nested = (): Int8[][] => [[1, -2], [3]]
print(f())
print(g())
print(l())
print(b)
print(o)
print(k)
print(m())
print(bl())
print(lam())
print(nested())
"#);
    assert_eq!(
        out,
        vec![
            "[-1, -2]", "{\"200\": -5}", "[{\"a\": -1}]", "[1, 2]", "{\"xs\": [1, 2]}",
            "[{\"k\": -1}]", "[1]", "[-3, 4]", "[-7]", "[[1, -2], [3]]",
        ]
    );
}

#[test]
fn test_array_map_literals_expected_type_rejects_out_of_range() {
    for (src, msg) in [
        ("val f = (): Int8[] => [-1, 200]\n", "out of range for type Int8"),
        ("val g = (): { UInt8: Int8 } => { 300: -5 }\n", "out of range"),
        ("type P = { \"a\": Int8 }\nval l = (): P[] => [{ \"a\": 500 }]\n", "out of range for type Int8"),
        ("val c = true\nval b: UInt8[] = if c then [1, 2] else [300]\n", "out of range for type UInt8"),
        ("val o: { \"xs\": UInt8[] } = { \"xs\": [1, 256] }\n", "out of range for type UInt8"),
        ("val k: { \"k\": Int8 }[] = [{ \"k\": 128 }]\n", "out of range for type Int8"),
    ] {
        let err = run_expect_err(src);
        assert!(err.contains(msg), "for {src}: got {err}");
    }
}

#[test]
fn test_float32_value_key_width_independent_and_fused_map() {
    // PR #134 review: `unique` keys (lin_value_key) must not depend on float width (a boxed
    // Float32 0.5 equals the Float64 0.5), and the get-set-fused string-map counter must work on a
    // `{ String: Float32 }` map.
    let out = run_rc_strict(r#"import { print } from "std/io"
import { substring } from "std/string"
import { while } from "std/iter"
import { unique } from "std/array"
val x: Float32 = 0.5
val y: Float64 = 0.5
val arr: AnyVal[] = [x, y, 0.25]
print(unique(arr))
val fa: Float32[] = [0.5, 0.5, 0.25]
print(unique(fa))
val one: Float32 = 1.0
val seq = "ACGTACGTACGT"
var counts: { String: Float32 } = {}
var i = 0
while(() =>
  if i >= 8 then
    false
  else
    val key = substring(seq, i, i + 4)
    val cur = counts[key]
    counts[key] = if cur == null then one else cur + one
    i = i + 1
    true
)
print(counts)
"#);
    assert_eq!(
        out,
        vec![
            "[0.5, 0.25]",
            "[0.5, 0.25]",
            r#"{"ACGT": 2.0, "CGTA": 2.0, "GTAC": 2.0, "TACG": 2.0}"#,
        ]
    );
}

// #143: a `{ String: T }` map decoded via `fromJson`/`readJson` must narrow (`is M`) and
// assign into a `var` from a match arm; `is M` must not match the decode Error object.
#[test]
fn decoded_map_narrows_and_assigns_issue_143() {
    let out = run(r#"import { print } from "std/io"
import { fromJson } from "std/json"
type M = { String: Int64 }
type F = { String: Float64 }
val raw: AnyVal = { "a": 1, "b": 2 }
val r = M.fromJson(raw)
print(r is Error)
print(r is M)
var counts: M = {}
match r
  is Error => print("err")
  else => counts = r
print(counts)
print(counts["b"])
val rf = F.fromJson(raw)
print(rf is Error)
print(rf is F)
var cf: F = {}
match rf
  is Error => print("err")
  else => cf = rf
print(cf)
val err: AnyVal = { "type": "error", "message": "boom" }
print(err is M)
print(raw is M)
"#);
    assert_eq!(
        out,
        vec![
            "false", "true", r#"{"a": 1, "b": 2}"#, "2",
            "false", "true", r#"{"a": 1.0, "b": 2.0}"#,
            "false", "true",
        ]
    );
}

// #148: `fromJson` / `is` on `{ String: T }` validate every value and convert numerics.
#[test]
fn from_json_string_map_validates_and_converts_issue_148() {
    let out = run_rc_strict(r#"import { print } from "std/io"
import { fromJson } from "std/json"
type F = { String: Float64 }
type I = { String: Int64 }
type S = { String: String }
type U = { String: Int64 } | Int32
type N = { String: { String: Float64 } }
type Rec = { "a": Int32, "b": Int32 }
val raw: AnyVal = { "a": 1, "b": 2 }
val r = F.fromJson(raw)
match r
  is Error => print("err")
  else => print((r["a"] ?? 0.0) + 0.5)
print(r)
val fl: AnyVal = { "a": 2.0, "b": 3.5 }
print(I.fromJson(fl) is Error)
val fl2: AnyVal = { "a": 2.0 }
val r3 = I.fromJson(fl2)
match r3
  is Error => print("err")
  else => print((r3["a"] ?? 0) + 1)
val rec: Rec = { "a": 1, "b": 2 }
val recAny: AnyVal = rec
val r4 = F.fromJson(recAny)
match r4
  is Error => print("err")
  else => print((r4["b"] ?? 0.0) + 0.25)
val im: { Int32: Int32 } = { 1: 2 }
val imAny: AnyVal = im
print(imAny is S)
print(F.fromJson(imAny) is Error)
val e: AnyVal = { "type": "error", "message": "x" }
print(e is S)
print(S.fromJson(e) is Error)
val strs: AnyVal = { "a": "x" }
print(strs is S)
print(strs is F)
print(F.fromJson(strs) is Error)
print(raw is U)
print(strs is U)
print(5 is U)
val nested: AnyVal = { "o": { "p": 1 } }
val rn = N.fromJson(nested)
match rn
  is Error => print("err")
  else => print(((rn["o"] ?? {})["p"] ?? 0.0) + 0.5)
val bad: AnyVal = { "o": { "p": "x" } }
print(N.fromJson(bad) is Error)
"#);
    assert_eq!(
        out,
        vec![
            "1.5", r#"{"a": 1.0, "b": 2.0}"#,
            "true", "3", "2.25",
            "false", "true",
            "false", "true",
            "true", "false", "true",
            "true", "false", "true",
            "1.5", "true",
        ]
    );
}

// #148 review follow-ups: union/nested conversion, strict `is`, int range, Error-shaped data.
#[test]
fn from_json_string_map_review_cases_issue_148() {
    let out = run_rc_strict(r#"import { print } from "std/io"
import { fromJson } from "std/json"
type F = { String: Float64 }
type FN = { String: Float64 | Null }
type FS = { String: Float64 | String }
type SN = { String: String | Null }
type S = { String: String }
type R = { "m": { String: Float64 } }
type A = { String: Float64 }[]
type I32 = Int32
type I8 = Int8
type W = { "inner": S }
type N2 = { String: S }
val raw: AnyVal = { "a": 1, "b": 2 }
val r1 = FN.fromJson(raw)
match r1
  is Error => print("err")
  else => print((r1["a"] ?? 0.0) + 0.5)
val r2 = FS.fromJson(raw)
match r2
  is Error => print("err")
  else => print(r2["b"] ?? 0.0)
print(raw is F)
val rr: AnyVal = { "m": { "a": 1 } }
val r3 = R.fromJson(rr)
match r3
  is Error => print("err")
  else => print((r3["m"]["a"] ?? 0.0) + 0.5)
val ra: AnyVal = [{ "a": 1 }]
val r4 = A.fromJson(ra)
match r4
  is Error => print("err")
  else => print((r4[0]["a"] ?? 0.0) + 0.5)
val u: UInt32 = 4000000000
val ua: AnyVal = u
print(I32.fromJson(ua) is Error)
val u8: UInt8 = 200
val u8a: AnyVal = u8
print(I8.fromJson(u8a) is Error)
val e: AnyVal = { "type": "error", "message": "x" }
val w: AnyVal = { "inner": e }
print(W.fromJson(w) is Error)
val n2: AnyVal = { "k": e }
print(N2.fromJson(n2) is Error)
print(e is S)
val sn: AnyVal = { "a": "x", "b": null }
print(SN.fromJson(sn) is Error)
val m: F = { "a": 1.5 }
print(m is F)
val ff: AnyVal = { "a": 1.5 }
print(ff is F)
"#);
    assert_eq!(
        out,
        vec![
            "1.5", "2.0", "false", "1.5", "1.5", "true", "true", "false", "false", "false",
            "false", "true", "true",
        ]
    );
}

#[test]
fn read_json_decoded_map_narrows_and_assigns_issue_143() {
    let path = std::env::temp_dir().join(format!("lin_issue143_{}.json", std::process::id()));
    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ readJson, writeFile }} from "std/fs"
import {{ fromJson }} from "std/json"
type M = {{ String: Int64 }}
writeFile("{p}", "{{\"a\": 1, \"b\": 2}}")
val r = M.fromJson(readJson("{p}"))
print(r is Error)
print(r is M)
var counts: M = {{}}
match r
  is Error => print("err")
  else => counts = r
print(counts)
"#,
        p = path.display()
    );
    let out = run(&src);
    let _ = std::fs::remove_file(&path);
    assert_eq!(out, vec!["false", "true", r#"{"a": 1, "b": 2}"#]);
}

/// #188: `fromJson` into `{ String: T }` -- the fast value pass must leave the map unchanged when
/// nothing needs converting, still convert integral numbers into float targets, and report a bad
/// entry with its path.
#[test]
fn test_fromjson_string_map_values_fast_pass_semantics() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { fromJson } from "std/json"
type Ints = { String: Int64 }
type Floats = { String: Float64 }
val ok: { String: AnyVal } = { "a": 1, "b": 2, "c": 3 }
val bad: { String: AnyVal } = { "z": 1, "b": "x", "a": "y", "c": 4 }
val mixed: { String: AnyVal } = { "p": 1, "q": 2.5 }
print(toString(Ints.fromJson(ok)))
print(toString(Ints.fromJson(bad)))
print(toString(Floats.fromJson(mixed)))
"#);
    assert_eq!(output.len(), 3, "{output:?}");
    assert_eq!(output[0], r#"{"a": 1, "b": 2, "c": 3}"#);
    assert!(output[1].contains(".b"), "{}", output[1]);
    assert_eq!(output[2], r#"{"p": 1.0, "q": 2.5}"#);
}

// #247: `fromJson` into an integer-keyed map parses/validates the JSON string keys against the key
// type's range and builds a real int-keyed map with converted values.
#[test]
fn test_from_json_integer_keyed_map() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { fromJson } from "std/json"
import { keys } from "std/object"
type MI = { Int32: Float64 }
type MD = { "m": { UInt8: String } }
type Rec = { "name": String, "scores": { Int64: Int32 } }
val show = (r: AnyVal): Null =>
  match r
    is Error => print(r["message"])
    else => print(r)
show(MI.fromJson({ "x": 2 }))
show(MI.fromJson({ "1": "s" }))
show(MI.fromJson({ "2147483648": 1 }))
show(MI.fromJson({ "01": 1 }))
show(MI.fromJson([1]))
show(MD.fromJson({ "m": { "256": "a" } }))
val r = MI.fromJson({ "1": 2, "7": 3 })
match r
  is Error => print("err")
  else =>
    print(keys(r))
    print(r[1])
    print((r[7] ?? 0.0) / 4)
val d = MD.fromJson({ "m": { "7": "a", "200": "b" } })
match d
  is Error => print("err")
  else =>
    print(keys(d["m"]))
    print(d["m"][200])
val rec = Rec.fromJson({ "name": "n", "scores": { "5": 6, "9": 1 } })
match rec
  is Error => print(rec["message"])
  else =>
    print(keys(rec["scores"]))
    print(rec["scores"][5])
show(Rec.fromJson({ "name": "n", "scores": { "5": "x" } }))
"#);
    assert_eq!(output, vec![
        "expected an integer key at $.x",
        "expected a number at $.1",
        "key out of range at $.2147483648",
        "expected an integer key at $.01",
        "expected a string-keyed object at $",
        "key out of range at $.m.256",
        "[1, 7]",
        "2.0",
        "0.75",
        "[7, 200]",
        "b",
        "[5, 9]",
        "6",
        "expected an integer at $.scores.5",
    ]);
}

// #247 (review): an ALREADY int-keyed source map is re-checked against the target key range in
// insertion order, instead of being copied verbatim.
#[test]
fn test_from_json_int_keyed_source_map_rechecked() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { fromJson } from "std/json"
import { keys } from "std/object"
type MI = { Int32: Float64 }
type MS = { Int8: Float64 }
val bad: MI = { 5: 1.5, 300: 2.0 }
print(MS.fromJson(bad))
val ok: MI = { 7: 2.0, 5: 1.5 }
val r = MS.fromJson(ok)
match r
  is Error => print("err")
  else =>
    print(keys(r))
    print(r[5])
"#);
    assert_eq!(output, vec![
        r#"{"type": "error", "message": "key out of range at $.300", "path": "$.300"}"#,
        "[7, 5]",
        "1.5",
    ]);
}

#[test]
fn test_match_is_error_on_dense_keyed_map_in_anyval() {
    // Issue #256: a string-key lookup on a dense integer-keyed map (UInt8/UInt16/UInt32) probed its
    // presence bitmap as `cap` control bytes (out of bounds under ASan). `is Error` must be false and
    // the map must pass through unchanged.
    let out = run(r#"import { print } from "std/io"
val mk8 = (): AnyVal =>
  var m: { UInt8: String } = {}
  m[1] = "a"
  m[2] = "b"
  return m
val mk16 = (): AnyVal =>
  var m: { UInt16: Int32 } = {}
  m[300] = 1
  return m
val mk32 = (): AnyVal =>
  var m: { UInt32: Int32 } = {}
  m[3] = 1
  return m
val show = (r: AnyVal): String =>
  return match r
    is Error => "err"
    else => "ok"
val show2 = (r: AnyVal): AnyVal =>
  return match r
    is Error => r["message"]
    else => r
print(show(mk8()))
print(show(mk16()))
print(show(mk32()))
print(show2(mk8()))
print(show2(mk16()))
print(show2(mk32()))
"#);
    assert_eq!(out, vec!["ok", "ok", "ok", r#"{"1": "a", "2": "b"}"#, r#"{"300": 1}"#, r#"{"3": 1}"#]);
}

// #257: `x is { Int32: T }` validates deeply (key kind + values), not just the tag.
#[test]
fn test_is_int_keyed_map_deep() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type MI = { Int32: String }
val a: MI = { [1]: "a" }
val x: AnyVal = { "x": 2 }
print(x is MI)
print(a is MI)
val y: AnyVal = a
print(y is MI)
val z: AnyVal = { [1]: 5 }
print(z is MI)
val w: AnyVal = { [1]: "q", [7]: "r" }
print(w is MI)
val v: AnyVal = [1, 2]
print(v is MI)
val u: AnyVal = { [1]: 5 }
print(if u is MI then "yes" else "no")
"#);
    assert_eq!(output, vec!["false", "true", "true", "false", "true", "false", "no"]);
}

/// Review of #340 (2) and (3): the other receivers of an `Index` over a record array (object field, sealed record
/// field, union) keep their own retain, and Map temps with merge / narrowing registrations are not double-released at
/// a tail-call pre-release. ASan with the leak detector.
#[test]
fn test_index_receivers_and_map_temps_at_a_tail_call_stay_balanced() {
    let receivers = r#"import { print } from "std/io"
import { push, length } from "std/array"
import { for, range } from "std/iter"
type Tr = { "origin": String, "duration": UInt16 }
type Holder = { "items": Tr[], "name": String }
val total = (h: Holder, u: { String: Tr[] } | Null, n: Int32): Int32 =>
  val items = h["items"]
  val viaMap = (u ?? {})["a"] ?? []
  return if n == 0 then length(items) + length(viaMap)
  else
    items.push({ "origin": "o${n}", "duration": 1 })
    total(h, u, n - 1)
val run = (k: Int32): Int32 =>
  val h: Holder = { "items": [{ "origin": "x${k}", "duration": 2 }], "name": "h" }
  val m: { String: Tr[] } = {}
  m["a"] = [{ "origin": "y${k}", "duration": 3 }]
  return total(h, m, 3)
range(0, 200).for(i => run(i))
print("done")
"#;
    let maps = r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { keys } from "std/object"
import { length } from "std/array"
val pick = (m: { Int32: Int32 } | Null, n: Int32): { Int32: Int32 } | Null => if n % 2 == 0 then m else null
val go = (m: { Int32: Int32 } | Null, acc: { Int32: Int32 }, n: Int32): Int32 =>
  val merged = m ?? {}
  val again = m ?? acc
  return if n == 0 then length(merged.keys()) + length(again.keys()) + length(acc.keys())
  else
    match m
      is Null => go(pick(acc, n), merged, n - 1)
      else =>
        val mm: { Int32: Int32 } = m
        mm[n] = n
        go(pick(mm, n), again, n - 1)
val run = (k: Int32): Int32 =>
  val a: { Int32: Int32 } = {}
  a[k] = 1
  return go(a, {}, 6)
range(0, 200).for(i => run(i))
print("done")
"#;
    for src in [receivers, maps] {
        if let Some(output) = run_asan_case(src, true, true) {
            assert_eq!(output, vec!["done"], "\n{src}");
        }
    }
}

#[test]
fn test_ascii_state_hash_word_agrees_between_literals_and_built_strings() {
    let output = run(r#"import { print } from "std/io"
import { toString, repeat, charCode, at } from "std/string"
import { length } from "std/array"
import { for, range } from "std/iter"

var m: { String: Int32 } = {}
m["key"] = 7
m["h\u{e9}llo"] = 8
val a = "k"
val b = "h"
val built = "${a}ey"
val builtU = "${b}\u{e9}llo"
print(toString(m[built] ?? -1))
print(toString(m[builtU] ?? -1))
m[built] = 9
print(toString(m["key"] ?? -1))

val s = repeat("abcdefghij", 5000)
var t: Int64 = 0
range(0, length(s)).for(i =>
  t = t + charCode(s, i)
  if at(s, i) == "a" then t = t + 1
)
print(toString(t))
val u = repeat("h\u{e9}", 40)
print(toString(charCode(u, 79)))
print(toString(charCode(u, 80)))
print(toString(charCode(u, -1)))
print(toString(charCode(s, -1)))
"#);
    assert_eq!(output, vec!["7", "8", "9", "5080000", "233", "-1", "233", "106"]);
}

#[test]
fn test_range_step_zero_faults_in_eager_map() {
    let err = run_expecting_fault(&range_step_zero_src("print(range(0, 3, zero()).map(i => i))"));
    assert!(err.contains("range: step must not be 0"), "stderr: {err}");
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_maps_1() {
    run_cases(&[
        ("test_map_read_without_write_on_every_path_does_not_insert", r####"import { print } from "std/io"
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
"####, &["0"]),
        ("test_map_filter_reduce", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, reduce } from "std/iter"
import { for } from "std/iter"

val doubled = [1, 2, 3].map(x => x * 2)
doubled.for(x => print(toString(x)))

val evens = [1, 2, 3, 4].filter(x => x % 2 == 0)
evens.for(x => print(toString(x)))

val total = [1, 2, 3, 4].reduce(0, (sum, x) => sum + x)
print(toString(total))
"####, &["2", "4", "6", "2", "4", "10"]),
        // The motivating case (ADR-026): reading a `{ String: Int32 }` value yields `Int32 | Null`;
        // binding it and null-testing narrows it to Int32 in the non-null branch. Covers all four
        // forms over a real index-signature map read (present key + missing key).
        ("test_null_narrow_json_map_read", r####"import { print } from "std/io"
import { toString } from "std/string"
val m: { String: Int32 } = { "a": 5 }
val viaEq = (k: String): Int32 =>
  val v = m[k]
  return if v == null then 0 else v
val viaNeq = (k: String): Int32 =>
  val v = m[k]
  return if v != null then v else -1
val viaMatch = (k: String): Int32 =>
  val v = m[k]
  return match v
    is Null => 0
    else => v
print(viaEq("a").toString())
print(viaEq("missing").toString())
print(viaNeq("a").toString())
print(viaNeq("missing").toString())
print(viaMatch("a").toString())
print(viaMatch("missing").toString())
"####, &["5", "0", "5", "-1", "5", "0"]),
        // Without annotation: infers { Int32: String } from the int literal keys.
        ("test_int_map_literal_inferred_type", r####"import { print } from "std/io"

val n = { 0: "false", 1: "true" }
print(n[0] ?? "?")
print(n[1] ?? "?")
print(n[2] ?? "?")
"####, &["false", "true", "?"]),
        // Regression: a union of literal-discriminant records (sum-type-eligible) piped through
        // `.filter(...)` then `.map(r => match r has { "type": "success", value } => value ...)`
        // previously segfaulted. Root cause: the closure parameter `r: Parsed` was compiled with
        // `Packed(SumNode)` repr (from `type_seed`), but the stdlib `std_iter_filter` callback ABI
        // passes each element as a `TaggedVal*` (from `lin_array_get_tagged`). The boxed-ABI
        // wrapper in `unbox_value` passed `Union` types through unchanged, so the body's
        // `lin_summat(r)` read at offsets 16 and 24 of a 16-byte allocation — OOB → SIGSEGV.
        // Fix: `unbox_value` now projects TaggedVal* → *SumNode for sum-type-eligible Union params.
        ("test_litunion_filter_map_has_match_segfault", r####"import { print } from "std/io"
import { map, filter, for } from "std/iter"
type Rec = { "name": String, "score": Int32 }
type Success = { "type": "success", "value": Rec }
type Failure = { "type": "failure", "error": String }
type Parsed = Success | Failure
val rows: Parsed[] = [
  { "type": "success", "value": { "name": "a", "score": 1 } },
  { "type": "failure", "error": "bad" },
  { "type": "success", "value": { "name": "b", "score": 2 } }
]
val ok = rows.filter(r => r["type"] == "success").map(r =>
  match r
    has { "type": "success", value } => value
    else => { "name": "?", "score": 0 }
)
ok.for(v => print(v["name"]))
"####, &["a", "b"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_maps_2() {
    run_cases(&[
        ("test_map_integer_read_without_write_on_every_path_does_not_insert", r####"import { print } from "std/io"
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
"####, &["0"]),
        // ── Integer-keyed map LITERALS (§5.1.1) ──────────────────────────────────────────────────────────
        // Basic int-map literal: { 1: "one", 2: "two", 42: "forty-two" }
        ("test_int_map_literal_basic", r####"import { print } from "std/io"

val m: { Int32: String } = { 1: "one", 2: "two", 42: "forty-two" }
print(m[1] ?? "?")
print(m[2] ?? "?")
print(m[42] ?? "?")
print(m[99] ?? "?")
"####, &["one", "two", "forty-two", "?"]),
        // ADR-017: the same chain nested inside a one-element ARRAY literal whose expected element type is
        // the map `{ String: UInt32 }`. The expected element flows into the inner `.map(...).fromEntries()`
        // exactly as a direct binding does, so `k[0]["a"]` reads back the value.
        ("test_expected_result_drives_map_fromentries_array_of_one", r####"import { map } from "std/iter"
import { fromEntries } from "std/object"
import { print } from "std/io"
import { toString } from "std/string"
val stops = ["a", "b"]
val k: { String: UInt32 }[] = [ stops.map(stop => [stop, 100]).fromEntries() ]
print(toString(k[0]["a"]))
"####, &["100"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_maps_3() {
    run_cases(&[
        // Negative integer literal keys in an int-map literal.
        ("test_int_map_literal_negative_keys", r####"import { print } from "std/io"

val m: { Int32: String } = { -1: "minus-one", 0: "zero", -99: "neg-ninety-nine" }
print(m[0] ?? "?")
print(m[-1] ?? "?")
print(m[-99] ?? "?")
print(m[1] ?? "?")
"####, &["zero", "minus-one", "neg-ninety-nine", "?"]),
        // ADR-017: the empty-map-VALUE case — the tuple's second element is an empty `{}` whose type must
        // be taken from the expected inner-map type `{ String: String }`. The chain type-checks, a stop key
        // is present, and its inner map is empty.
        ("test_expected_result_drives_map_fromentries_empty_map_value", r####"import { map } from "std/iter"
import { fromEntries } from "std/object"
import { print } from "std/io"
type Inner = { String: String }
type Conn = { String: Inner }
val stops = ["a", "b"]
val c: Conn = stops.map(stop => [stop, {}]).fromEntries()
val inner = c["a"]
if inner != null then print("has-a") else print("no-a")
val missing = c["zzz"]
if missing != null then print("has-zzz") else print("no-zzz")
"####, &["has-a", "no-zzz"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_maps_4() {
    run_cases(&[
        // Regression: 3-arg `range(start, end, step)` used `lin_iter` which typed elements as `AnyVal`.
        // An `AnyVal`-boxed int does not match a numeric map key (stored unboxed), so `m[i]` returned null.
        // Fix: 3-arg range materialises a flat `Int32[]` so the loop variable has type `Int32`.
        ("test_range_3arg_loop_var_indexes_numeric_map", r####"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { toString } from "std/string"
type M = { UInt8: String }
val m: M = { 1: "one", 2: "two", 3: "three" }
range(1, 4, 1).for(i => print(m[i] ?? "NULL"))
range(3, 0, -1).for(i => print(m[i] ?? "NULL"))
print(toString(range(0, 10, 2).map(i => i)))
print(toString(range(5, 0, -1).map(i => i)))
print(toString(range(3, 3, -1).map(i => i)))
"####, &["one", "two", "three", "three", "two", "one", "[0, 2, 4, 6, 8]", "[5, 4, 3, 2, 1]", "[]"]),
        ("test_map_eq_swiss_int_vs_dense", r####"import { print } from "std/io"
val k: Int64 = 3
val a: { Int64: String } = { [k]: "x", 5: "y" }
val u: UInt32 = 3
val b: { UInt32: String } = { [u]: "x", 5: "y" }
print(a == b)
print(b == a)
val c: { Int64: String } = { [k]: "x", 5: "z" }
print(c == b)
print(b == c)
val n: { Int64: String } = { [k]: "x", -1: "y" }
print(n == b)
print(b == n)
"####, &["true", "true", "false", "false", "false", "false"]),
    ]);
}

// #1021: a map passed where a looser value type is expected shares its storage; see arrays.rs.
#[test]
fn test_map_view_written_through_looser_value_type_is_refused() {
    let hdr = "import { print } from \"std/io\"\nimport { length } from \"std/array\"\n";
    let cases = [
        ("val put = (m: { String: String | Int32 }): Null => m[\"k\"] = 5\nval s: { String: String } = { \"a\": \"b\" }\nput(s)\n", "'put' writes `m[..]`"),
        ("val s: { String: String } = { \"a\": \"b\" }\nval t: { String: String | Int32 } = s\n", "shares its storage"),
        ("type Cfg = { \"m\": { String: String | Int32 } }\nval s: { String: String } = { \"a\": \"b\" }\nval c: Cfg = { \"m\": s }\n", "shares its storage"),
    ];
    for (body, needle) in cases {
        let src = format!("{hdr}{body}");
        let (ok, msg) = check_source(&src);
        assert!(!ok && msg.contains(needle), "{msg}\n{src}");
    }
}

#[test]
fn test_map_view_read_only_and_copy_are_accepted() {
    let src = r#"import { print } from "std/io"
val read = (m: { String: String | Int32 }): Int32 => if m["a"] is Null then 0 else 1
val put = (m: { String: String | Int32 }): Null => m["k"] = 5
val s: { String: String } = { "a": "b" }
print(read(s))
val c: { String: String | Int32 } = { ...s }
put(c)
print(c["k"])
print(s["k"])
"#;
    assert_eq!(run(src), vec!["1", "5", "null"]);
}

/// Whether the function `name` of `ir` reads and writes a map entry through one `lin_map_upsert_slot*` probe.
fn upserts(ir: &str, name: &str) -> bool {
    ir_function(ir, name).contains("@lin_map_upsert_slot")
}

const UPSERT_IN_FUNCTIONS: &str = r#"import { print } from "std/io"
import { range, for } from "std/iter"

val keys: String[] = ["a", "b", "c", "d"]

val param = (m: { String: Int64 }): Null =>
  range(0, 1000).for(i =>
    val k = keys[i % 4]
    val c = m[k]
    m[k] = if c == null then 1i64 else c + 1i64
  )

val local = (): Null =>
  val m: { String: Int64 } = {}
  range(0, 1001).for(i =>
    val k = keys[i % 4]
    val c = m[k]
    m[k] = if c == null then 1i64 else c + 1i64
  )
  print(m)

val matched = (m: { String: Int64 }): Null =>
  range(0, 7).for(i =>
    val k = keys[i % 4]
    val c = m[k]
    match c
      is Int64 => m[k] = c + 1i64
      else => m[k] = 1i64
  )

val coalesced = (m: { String: Int64 }, k: String): Null =>
  m[k] = (m[k] ?? 0i64) + 1i64

val intKeys = (m: { Int32: Int64 }): Null =>
  range(0, 1000).for(i =>
    val k = i % 7
    val c = m[k]
    m[k] = if c == null then 1i64 else c + 1i64
  )

val bump = (m: { Int32: Int64 }, k: Int32): Null =>
  val c = m[k]
  m[k] = if c == null then 1i64 else c + 1i64

val floats = (m: { String: Float64 }, k: String): Null =>
  m[k] = (m[k] ?? 0.5) + 1.0

val each = (n: Int32, f: (Int32) => Null): Null =>
  if n > 0 then
    f(n)
    each(n - 1, f)

val captured = (): Null =>
  val m: { String: Int64 } = {}
  val k = "x"
  each(10, i =>
    val c = m[k]
    m[k] = if c == null then 1i64 else c + 1i64
  )
  print(m)

val capturedVar = (): Null =>
  var m: { String: Int64 } = {}
  val k = "x"
  each(5, i =>
    val c = m[k]
    m[k] = if c == null then 1i64 else c + 1i64
  )
  print(m)
  m = {}
  print(m)

val a: { String: Int64 } = { "c": 10i64 }
param(a)
print(a)
local()
val b: { String: Int64 } = { "a": 100i64 }
matched(b)
print(b)
val d: { String: Int64 } = {}
coalesced(d, "z")
coalesced(d, "z")
print(d)
val e: { Int32: Int64 } = { 3: 5i64 }
intKeys(e)
print(e)
bump(e, 3)
bump(e, 99)
print("${e[3]} ${e[99]}")
val f: { String: Float64 } = {}
floats(f, "q")
floats(f, "q")
print(f)
captured()
capturedVar()
"#;

#[test]
fn test_map_upsert_fires_inside_functions() {
    assert_eq!(
        run(UPSERT_IN_FUNCTIONS),
        vec![
            r#"{"c": 260, "a": 250, "b": 250, "d": 250}"#,
            r#"{"a": 251, "b": 250, "c": 250, "d": 250}"#,
            r#"{"a": 102, "b": 2, "c": 2, "d": 1}"#,
            r#"{"z": 2}"#,
            r#"{"3": 148, "0": 143, "1": 143, "2": 143, "4": 143, "5": 143, "6": 142}"#,
            "149 1",
            r#"{"q": 2.5}"#,
            r#"{"x": 10}"#,
            r#"{"x": 5}"#,
            "{}",
        ]
    );
    let ir = build_ir(UPSERT_IN_FUNCTIONS);
    for name in ["param", "local", "matched", "coalesced", "intKeys", "bump", "floats"] {
        assert!(upserts(&ir, name), "{name} does two probes");
    }
    // The two closures of `captured` / `capturedVar` are lifted functions.
    assert_eq!(ir.matches("call ptr @lin_map_upsert_slot").count(), 9, "a captured map does two probes");
}

const UPSERT_REFUSED: &str = r#"import { print } from "std/io"

val aliasRead = (m: { String: Int64 }, other: { String: Int64 }, k: String): Null =>
  val c = m[k]
  m[k] = (other[k] ?? 100i64) + 1i64

val aliasWrite = (m: { String: Int64 }, other: { String: Int64 }, k: String): Null =>
  val c = m[k]
  other["grow"] = 1i64
  m[k] = if c == null then 1i64 else c + 1i64

val aliasEquals = (m: { String: Int64 }, other: { String: Int64 }, k: String): Null =>
  val empty: { String: Int64 } = {}
  val c = m[k]
  m[k] = if other == empty then 1i64 else 2i64

val grow = (m: { String: Int64 }): Int64 =>
  m["g1"] = 1i64
  m["g2"] = 1i64
  return 1i64

val callInWindow = (m: { String: Int64 }, k: String): Null =>
  val c = m[k]
  val step = grow(m)
  m[k] = if c == null then step else c + step

val oneArm = (m: { String: Int64 }, k: String, write: Boolean): Null =>
  val c = m[k]
  if c == null && write then m[k] = 1i64

val secondRead = (m: { String: Int64 }, k: String): Null =>
  val c = m[k]
  m[k] = if c == null then (m[k] ?? 100i64) + 1i64 else 2i64

val nested = (m: { String: { String: Int64 } }, k: String): Null =>
  val inner = m[k]
  if inner == null then m[k] = { "n": 1i64 }

val reassigned = (k: String): Null =>
  var m: { String: Int64 } = {}
  val first = m
  val c = m[k]
  m = {}
  m[k] = if c == null then 1i64 else c + 1i64
  print("${first} ${m}")

val a: { String: Int64 } = {}
aliasRead(a, a, "k")
print(a)
aliasWrite(a, a, "w")
print(a)
val b: { String: Int64 } = {}
aliasEquals(b, b, "k")
print(b)
val d: { String: Int64 } = {}
callInWindow(d, "k")
print(d)
val e: { String: Int64 } = {}
oneArm(e, "no", false)
oneArm(e, "yes", true)
print(e)
val f: { String: Int64 } = {}
secondRead(f, "k")
print(f)
val g: { String: { String: Int64 } } = {}
nested(g, "k")
print(g)
reassigned("k")
"#;

#[test]
fn test_map_upsert_is_refused_where_the_map_is_reachable_in_the_window() {
    assert_eq!(
        run(UPSERT_REFUSED),
        vec![
            r#"{"k": 101}"#,
            r#"{"k": 101, "grow": 1, "w": 1}"#,
            r#"{"k": 1}"#,
            r#"{"g1": 1, "g2": 1, "k": 1}"#,
            r#"{"yes": 1}"#,
            r#"{"k": 101}"#,
            r#"{"k": {"n": 1}}"#,
            r#"{} {"k": 1}"#,
        ]
    );
    let ir = build_ir(UPSERT_REFUSED);
    for name in ["aliasRead", "aliasWrite", "aliasEquals", "callInWindow", "oneArm", "secondRead", "nested", "reassigned"] {
        assert!(!upserts(&ir, name), "{name} must not hold a slot across its window");
    }
}

#[test]
fn test_map_upsert_on_a_global_does_not_see_its_own_entry_through_an_alias() {
    let output = run(r#"import { print } from "std/io"

val m: { String: Int64 } = {}
val none: { String: Int64 } = {}

val viaAlias = (other: { String: Int64 }, k: String): Null =>
  val c = m[k]
  m[k] = (other[k] ?? 100i64) + 1i64

val viaEquals = (other: { String: Int64 }, k: String): Null =>
  val c = m[k]
  m[k] = if other == none then 1i64 else 2i64

viaEquals(m, "a")
viaAlias(m, "b")
print(m)
"#);
    assert_eq!(output, vec![r#"{"a": 1, "b": 101}"#]);
}

/// A fault caught by a test body abandons the write of a read-modify-write: a key that was absent must
/// stay absent, and a present one keep its value.
#[test]
fn test_map_upsert_leaves_no_entry_when_the_window_faults_inside_a_boundary() {
    let fixture = write_test_fixture(
        r#"import { print } from "std/io"
import { test, suite, run } from "std/test"

val counts: { String: Int64 } = {}
val byParam: { String: Int64 } = {}
val byIndex: { Int32: Int64 } = { 1: 7i64 }
val zeros: Int64[] = [0i64]

val global = (k: String): Null =>
  val c = counts[k]
  counts[k] = if c == null then 10i64 / zeros[0] else c + 1i64

val param = (m: { String: Int64 }, k: String): Null =>
  val c = m[k]
  m[k] = (c ?? 0i64) + 10i64 / zeros[0]

val index = (m: { Int32: Int64 }, k: Int32): Null =>
  val c = m[k]
  m[k] = (c ?? 0i64) + zeros[5]

run(suite("faults", [
  test("global", () =>
    global("a")
    return []
  ),
  test("param", () =>
    param(byParam, "a")
    return []
  ),
  test("index absent", () =>
    index(byIndex, 2)
    return []
  ),
  test("index present", () =>
    index(byIndex, 1)
    return []
  ),
  test("observes", () =>
    print("${counts} ${byParam} ${byIndex}")
    return []
  )
]))
"#,
    );
    let out = lin_cmd()
        .args(["test", fixture.to_str().unwrap()])
        .current_dir(workspace_root())
        .output()
        .expect("failed to invoke lin test");
    let _ = fs::remove_file(&fixture);
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("4 failed, 1 passed"), "{text}");
    assert!(text.contains(r#"{} {} {"1": 7}"#), "{text}");
}

/// Every way a parsed object can be read as a map after `is` (issue #1067), for each source a value
/// can come from.
const PARSED_AS_MAP: &str = r#"import { print } from "std/io"
import { readJson, writeFile } from "std/fs"
import { keys } from "std/object"
import { push, length } from "std/array"
import { for, range, reduce } from "std/iter"
type M = { String: Int32[] }
type R = { "n": M, "l": M[], "o": { String: M }, "g": M[][] }
val show = (d: AnyVal | Error): Null =>
  match d
    is R =>
      val k = "a"
      print("${d["n"]["a"]} ${d["n"][k][1]} ${d["n"]["zz"]} ${d["l"][0]["a"]} ${d["o"]["k"]["a"]} ${d["g"][0][0]["a"]}")
      print(d)
      val m = d["n"]
      print("${m} ${keys(m)} ${keys(d["n"])}")
      d["n"]["a"] = [7, 8]
      d["n"]["a"][0] = 70
      d["l"][0]["a"] = [5]
      d["o"]["k"]["a"] = [6]
      print("${d} ${m["a"]}")
      d["l"].for(x => print(x["a"]))
    else => print("no")
  return null
"#;

#[test]
fn test_parsed_object_read_as_a_map() {
    let json = scratch("parsed_as_map.json");
    let text = r#"{"n": {"a": [1, 2]}, "l": [{"a": [3]}], "o": {"k": {"a": [4]}}, "g": [[{"a": [9]}]]}"#;
    let shown = |after_write: &str| {
        vec![
            "[1, 2] 2 null [3] [4] [9]".to_string(),
            text.to_string(),
            r#"{"a": [1, 2]} ["a"] ["a"]"#.to_string(),
            format!(
                r#"{{"n": {{"a": [70, 8]}}, "l": [{{"a": [5]}}], "o": {{"k": {{"a": [6]}}}}, "g": [[{{"a": [9]}}]]}} {after_write}"#
            ),
            "[5]".to_string(),
        ]
    };
    let written = text.replace('"', "\\\"");
    let path = json.display();
    // A map the value already is stays the same map: a name bound to it sees the writes. A parsed
    // object is a record, so the name holds a copy.
    let sources = [
        ("parsed", format!("writeFile(\"{path}\", \"{written}\")\nshow(readJson(\"{path}\"))\n"), "[1, 2]"),
        ("a literal", format!("show({text})\n"), "[70, 8]"),
        ("decoded", format!("writeFile(\"{path}\", \"{written}\")\nshow(R.fromJson(readJson(\"{path}\")))\n"), "[70, 8]"),
    ];
    for (name, source, bound) in sources {
        assert_eq!(run_rc_strict(&format!("{PARSED_AS_MAP}{source}")), shown(bound), "{name}");
    }
}

#[test]
fn test_writes_through_a_narrowed_name_create_missing_maps() {
    let out = run_rc_strict(r#"
import { print } from "std/io"
type C = { String: { String: Int32 } }
type W = { "c": C }
val d: AnyVal = { "c": { "x": { "a": 1 } } }
match d
  is W =>
    d["c"]["y"]["b"] = 2
    d["c"]["x"]["z"] = 3
    print(d)
  else => print("no")
"#);
    assert_eq!(out, [r#"{"c": {"x": {"a": 1, "z": 3}, "y": {"b": 2}}}"#]);
}

#[test]
fn test_lin_record_behind_anyval_read_as_a_map() {
    let out = run_rc_strict(r#"
import { print } from "std/io"
import { keys } from "std/object"
type M = { String: Int32 }
type R = { "n": M }
type P = { "a": Int32, "b": Int32 }
val p: P = { "a": 1, "b": 2 }
val d: AnyVal = { "n": p }
val f = (m: M) => print("${keys(m)} ${m["b"]}")
match d
  is R =>
    f(d["n"])
    print(d["n"]["a"])
    d["n"]["a"] = 10
    print(d["n"])
  else => print("no")
"#);
    assert_eq!(out, [r#"["a", "b"] 2"#, "1", r#"{"a": 10, "b": 2}"#]);
}

#[test]
fn test_record_holding_a_map_passed_to_a_function() {
    let json = scratch("record_with_map_arg.json");
    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ readJson, writeFile }} from "std/fs"
type R = {{ "n": {{ String: Int32 }}, "s": String }}
val f = (r: R) => print("${{r["n"]["a"]}} ${{r["s"]}}")
writeFile("{0}", "{{\"n\": {{\"a\": 1}}, \"s\": \"x\"}}")
val d = readJson("{0}")
match d
  is R => f(d)
  else => print("no")
"#,
        json.display()
    );
    assert_eq!(run_rc_strict(&src), ["1 x"]);
}

#[test]
fn test_write_to_a_copy_of_a_parsed_object_faults() {
    let json = scratch("copy_write.json");
    let program = |body: &str| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ readJson, writeFile }} from "std/fs"
import {{ push }} from "std/array"
type M = {{ String: Int32 }}
type R = {{ "l": M[] }}
writeFile("{0}", "{{\"l\": [{{\"a\": 1}}]}}")
val d = readJson("{0}")
match d
  is R =>
{body}  else => print("no")
"#,
            json.display()
        )
    };
    let pushed = run_expecting_fault(&program("    val items = d[\"l\"]\n    push(items, { \"b\": 2 })\n"));
    assert!(pushed.contains("cannot write to this copy"), "{pushed}");
    let in_a_function = run_expecting_fault(
        &program("    add(d[\"l\"][0])\n").replace("type R =", "val add = (m: M) =>\n  m[\"zz\"] = 1\ntype R ="),
    );
    assert!(in_a_function.contains("cannot write to this copy"), "{in_a_function}");
    let set = run_expecting_fault(&program("    d[\"l\"][0][\"b\"] = 2\n"));
    assert!(set.contains("cannot add the field"), "{set}");
}

#[test]
fn test_parsed_map_read_in_a_loop_does_not_leak() {
    let json = scratch("parsed_map_loop.json");
    let src = format!(
        r#"import {{ readJson, writeFile }} from "std/fs"
import {{ keys }} from "std/object"
import {{ for, range }} from "std/iter"
type M = {{ String: Int32[] }}
type R = {{ "n": M, "l": M[] }}
writeFile("{0}", "{{\"n\": {{\"a\": [1, 2]}}, \"l\": [{{\"a\": [1]}}]}}")
val d = readJson("{0}")
match d
  is R => range(0, 600).for(i =>
    val x = d["n"]["a"]
    val m = d["n"]
    val l = d["l"]
    keys(d["n"])
    d["n"]["a"][0] = i
    d["n"]["a"] = [i, i]
  )
  else => null
"#,
        json.display()
    );
    let few = leak_counts_with_leak_runtime_env(&src, "parsed_map_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&src.replace("range(0, 600)", "range(0, 1200)"), "parsed_map_b", &[]);
    if let (Some((few_live, _)), Some((many_live, _))) = (few, many) {
        assert_eq!(few_live, many_live, "live allocations grow with the number of reads");
    }
}

/// Each way of writing to a copy of parsed data, inside `async`.
fn writes_to_a_copy(json: &str, rounds: u32) -> String {
    format!(
        r#"import {{ print }} from "std/io"
import {{ readJson, writeFile }} from "std/fs"
import {{ async, await }} from "std/async"
import {{ push }} from "std/array"
import {{ for, range }} from "std/iter"
type M = {{ String: Int32 }}
type S = {{ String: String }}
type N = {{ "x": Int32, "n": M, "l": M[], "s": S }}
val put = (m: M): Null =>
  m["a"] = 99
  return null
val bump = (m: M): Null =>
  m["a"] = (m["a"] ?? 0) + 1
  return null
val add = (m: M): Null =>
  m["new${{m["a"]}}"] = 7
  return null
val name = (m: S): Null =>
  m["a"] = "${{m["a"]}}-changed"
  return null
val run = (which: Int32): Int32 =>
  val v: AnyVal = readJson("{json}")
  match v
    is N =>
      if which == 0 then put(v["n"])
      else if which == 1 then bump(v["n"])
      else if which == 2 then add(v["n"])
      else if which == 3 then name(v["s"])
      else
        val items = v["l"]
        push(items, {{ "b": 2 }})
    else => print("no")
  return 1
writeFile("{json}", "{{\"x\": 1, \"n\": {{\"a\": 1}}, \"l\": [{{\"a\": 1}}], \"s\": {{\"a\": \"t\"}}}}")
range(0, {rounds}).for(i =>
  val r = await(async(() => run(i % 5)))
  if i < 5 then print(r)
)
print("done")
"#
    )
}

#[test]
fn test_write_to_a_copy_of_a_parsed_object_is_caught_at_an_async_boundary() {
    let json = scratch("copy_write_async.json");
    let out = run_rc_strict(&writes_to_a_copy(&json.display().to_string(), 5));
    assert_eq!(out.len(), 6, "{out:?}");
    assert!(out[..5].iter().all(|l| l.contains(r#""type": "error""#) && l.contains("cannot write to this copy")), "{out:?}");
    assert_eq!(out[5], "done");
}

#[test]
fn test_caught_write_to_a_copy_does_not_leak() {
    let json = scratch("copy_write_leak.json").display().to_string();
    let few = leak_counts_with_leak_runtime_env(&writes_to_a_copy(&json, 50), "copy_write_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&writes_to_a_copy(&json, 100), "copy_write_b", &[]);
    if let (Some((few_live, _)), Some((many_live, _))) = (few, many) {
        assert_eq!(few_live, many_live, "live allocations grow with the number of faults");
    }
    let asan = run_asan_case(&writes_to_a_copy(&json, 5), true, true);
    assert!(asan.is_none_or(|out| out.len() == 6));
}

/// Setting a field a record does not have faults; the value built for the write is released.
#[test]
fn test_caught_write_of_a_missing_record_field_does_not_leak() {
    let program = |rounds: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ async, await }} from "std/async"
import {{ for, range }} from "std/iter"
type P = {{ "a": String }}
val add = (v: AnyVal, i: Int32): Null =>
  if i % 4 == 0 then v["zz"] = "text ${{i}}"
  else if i % 4 == 1 then v["zz"] = [i]
  else if i % 4 == 2 then v["zz"] = {{ "n": "x ${{i}}" }}
  else
    val p: P = {{ "a": "y ${{i}}" }}
    v["zz"] = p
  return null
val run = (i: Int32): Int32 =>
  val r: P = {{ "a": "kept" }}
  add(r, i)
  return 1
range(0, {rounds}).for(i =>
  val r = await(async(() => run(i)))
  if i < 4 then print(r)
)
print("done")
"#
        )
    };
    let few = leak_counts_with_leak_runtime_env(&program(40), "missing_field_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&program(80), "missing_field_b", &[]);
    if let (Some((few_live, _)), Some((many_live, _))) = (few, many) {
        assert_eq!(few_live, many_live, "live allocations grow with the number of faults");
    }
    if let Some(out) = run_asan_case(&program(4), true, true) {
        assert!(out[..4].iter().all(|l| l.contains("cannot add the field `zz`")), "{out:?}");
    }
}

/// A parsed object with many fields behaves as a small one does: its fields are found through an index.
#[test]
fn test_large_parsed_object() {
    let json = scratch("large_parsed_object.json").display().to_string();
    let object: Vec<String> = (0..300).map(|i| format!("\"k{i}\": {i}")).collect();
    let text = format!("{{\"n\": {{{}}}}}", object.join(", ")).replace('"', "\\\"");
    let out = run_rc_strict(&format!(
        r#"import {{ print }} from "std/io"
import {{ readJson, writeFile }} from "std/fs"
import {{ async, await }} from "std/async"
import {{ keys }} from "std/object"
import {{ length }} from "std/array"
import {{ for, range, reduce }} from "std/iter"
type M = {{ String: Int32 }}
type R = {{ "n": M }}
writeFile("{json}", "{text}")
val v = readJson("{json}")
val shared = readJson("{json}")
val sum = (d: AnyVal): Int32 => match d
  is R => range(0, 300).reduce(0, (a, i) => a + (d["n"]["k${{i}}"] ?? 0))
  else => -1
match v
  is R =>
    print("${{sum(v)}} ${{await(async(() => sum(shared)))}} ${{v["n"]["k299"]}} ${{v["n"]["k300"]}}")
    range(0, 300).for(i => v["n"]["k${{i}}"] = i * 2)
    print("${{sum(v)}} ${{length(keys(v["n"]))}} ${{keys(v["n"])[0]}} ${{keys(v["n"])[299]}}")
  else => print("no")
"#
    ));
    assert_eq!(out, ["44850 44850 299 null", "89700 300 k0 k299"]);
    let added = run_expecting_fault(&format!(
        r#"import {{ readJson }} from "std/fs"
val v = readJson("{json}")
v["n"]["zz"] = 1
"#
    ));
    assert!(added.contains("cannot add the field `zz`"), "{added}");
}

#[test]
fn test_a_whole_number_key_written_through_anyval_follows_the_container() {
    let src = r##"import { print } from "std/io"
import { async, await } from "std/async"

type R = { "1": Int32, "b": Int32 }

val show = (r: Null | Error) =>
  if r is Error then print(r["message"]) else print("stored")

val one = (v: AnyVal) =>
  v[1] = 7
  print(v)
val boxed = (v: AnyVal, k: AnyVal) =>
  v[k] = 8
  print(v)

val empty: AnyVal = {}
one(empty)
one({ "1": 1 })
val r: R = { "1": 1, "b": 2 }
val rv: AnyVal = r
one(rv)
print(r)
val sm: { String: Int32 } = { "a": 1 }
one(sm)
val li: AnyVal = [1, 2, 3]
one(li)
val typed: Int32[] = [1, 2]
one(typed)
print(typed)
val dense: { Int32: String } = {}
dense[0] = "a"
val dv: AnyVal = dense
dv[1] = "b"
dv[0] = "c"
dv[1000000] = "d"
dv[-3] = "e"
print(dense)
val u: { UInt32: Int32 } = { [1]: 1 }
val uv: AnyVal = u
val big: UInt32 = 4000000000
uv[big] = 5
print(uv[big])
print(u)
val w: { Int64: Int64 } = { [1]: 1 }
val wv: AnyVal = w
val huge: Int64 = 5000000000
wv[huge] = 6
print(wv[huge])
print(w)
val ub: { UInt64: Int32 } = { [1]: 1 }
val ubv: AnyVal = ub
val k64: UInt64 = 2
val boxedKey: AnyVal = k64
boxed(ubv, boxedKey)
boxed(li, boxedKey)
boxed({ "a": 1 }, "z")

val nested: AnyVal = [{}]
nested[0][1] = nested[0][1] ?? 4
print(nested)

show(async((): Null =>
  val s: AnyVal = "text"
  s[1] = 7
).await())
show(async((): Null =>
  val s: AnyVal = 3
  s[1] = 7
).await())
show(async((): Null =>
  val s: AnyVal = null
  s[1] = 7
).await())
show(async((): Null =>
  val s: AnyVal = true
  s[1] = "long enough to be on the heap"
).await())
show(async((): Null =>
  val s: AnyVal = "text"
  val k: AnyVal = 1
  s[k] = 7
).await())
show(async((): Null =>
  val s: AnyVal = {}
  val k: AnyVal = 1.5
  s[k] = 7
).await())
show(async((): Null =>
  val s: AnyVal = [1]
  val k: AnyVal = true
  s[k] = 7
).await())
show(async((): Null =>
  val m: { Int32: Int32 } = {}
  val s: AnyVal = m
  s[1] = "x"
).await())
show(async((): Null =>
  val m: { UInt32: Int32 } = {}
  val s: AnyVal = m
  s[-1] = 1
).await())
show(async((): Null =>
  val q: R = { "1": 1, "b": 2 }
  val s: AnyVal = q
  s[9] = 1
).await())
print("done")
"##;
    assert_eq!(
        run(src),
        vec![
            "{\"1\": 7}",
            "{\"1\": 7}",
            "{\"1\": 7, \"b\": 2}",
            "{\"1\": 7, \"b\": 2}",
            "{\"a\": 1, \"1\": 7}",
            "[1, 7, 3]",
            "[1, 7]",
            "[1, 7]",
            "{\"0\": \"c\", \"1\": \"b\", \"1000000\": \"d\", \"-3\": \"e\"}",
            "5",
            "{\"1\": 1, \"4000000000\": 5}",
            "6",
            "{\"1\": 1, \"5000000000\": 6}",
            "{\"1\": 1, \"2\": 8}",
            "[1, 7, 8]",
            "{\"a\": 1, \"z\": 8}",
            "[{\"1\": 4}]",
            "Runtime error: cannot write index 1 into a String",
            "Runtime error: cannot write index 1 into a number",
            "Runtime error: cannot write index 1 into Null",
            "Runtime error: cannot write index 1 into a Boolean",
            "Runtime error: cannot write index 1 into a String",
            "Runtime error: cannot write with a fractional number as the key",
            "Runtime error: cannot write with a Boolean as the key",
            "Runtime error: the value stored in the map is not of the map's element type",
            "Runtime error: cannot write key -1 into a map with unsigned keys",
            "Runtime error: cannot add the field `9` to a record: a record has a fixed set of fields. Declare the field in a type and, for parsed data, decode into it with `T.fromJson(value)`",
            "done",
        ]
    );
}

#[test]
fn test_compound_and_coalescing_updates_of_a_map_held_as_anyval() {
    let src = r##"import { print } from "std/io"
val m: { Int32: Int32 } = { [1]: 10, [2]: 20 }
val v: AnyVal = m
v[1] = v[1] + 1
v[9] = v[9] ?? 3
v[-1] = 4
val k = 2
v[k] = v[k] + v[1]
print(m)
"##;
    assert_eq!(run(src), vec!["{\"1\": 11, \"2\": 31, \"9\": 3, \"-1\": 4}"]);
}

/// A destructuring `entries` callback reads scalar and string keys and values straight from the map,
/// including while the callback adds to and overwrites the map it is walking.
#[test]
fn test_entries_unboxed_reads_over_a_changing_map() {
    let out = run(r#"import { print } from "std/io"
import { range, for, reduce } from "std/iter"
import { entries } from "std/object"
var total = 0
var text = ""
range(0, 50).for(round =>
  val m: { Int32: Int32 } = {}
  m[-5] = round
  m[1000000] = 2
  m.entries(([k, v]) =>
    m[k + 1] = v
    total = total + k + v)
  val u: { UInt64: UInt64 } = {}
  u[18446744073709551615u64] = 18446744073709551614u64
  u.entries(([k, v]) => text = "${k} ${v}")
  val s: { String: String } = { "a": "x${round}", "b": "y${round}" }
  s.entries(([k, v]) =>
    s["c"] = "z${round}"
    s[k] = "new${round}"
    text = "${text} ${k}=${v}")
  val f: { String: Float64 } = { "p": 1.5 }
  f["q"] = 2
  f.entries(([k, v]) => text = "${text} ${k}:${v}")
  val d: { Int32: String } = {}
  range(0, 20).for(i => d[i] = "v${i}")
  d.entries(([k, v]) => if k == 19 then text = "${text} ${v}"))
print(total)
print(text)
"#);
    assert_eq!(
        out,
        vec!["50001075", "18446744073709551615 18446744073709551614 a=x49 b=y49 p:1.5 q:2.0 v19"]
    );
}

#[test]
fn test_entries_unboxed_reads_do_not_leak() {
    let prog = |n: u32| format!(
        r#"import {{ print }} from "std/io"
import {{ for, range }} from "std/iter"
import {{ entries }} from "std/object"
var seen = 0
range(0, {n}).for(i =>
  val s: {{ String: String }} = {{ "a": "x${{i}}" }}
  s.entries(([k, v]) =>
    s["b"] = "y${{i}}"
    if "${{k}}${{v}}" != "" then seen = seen + 1))
print(seen > 0)
"#
    );
    assert_no_per_call_leak(prog, "entries_unboxed");
}

const LITERAL_IN_A_UNION: &str = r#"import { print } from "std/io"
import { toString } from "std/string"

type M = { String: Int64 }
type R = { "a": Int32 }
type Inner = M | Boolean
type A = { "t": "a", "v": Int32 }
type E = A | String

val show = (x: M | String) =>
  if x is M then
    x["z"] = 5000000000
    print("map ${toString(x)}")
  else print("str ${x}")

val make = (): M | String => { "k": 3 }
val bump = (x: A) => x["v"] = 99

val beside = (x: M | Int32) => if x is M then print("int ${toString(x)}")

val a: M | String = { "k": 1 }
var b: M | String = "x"
b = { "k": 2 }
val f: { "m": M | String, "l": (M | String)[] } = { "m": { "k": 4 }, "l": [{ "k": 5 }, "s"] }
val g: M[] | String = [{ "k": 6 }]
val h: Inner | String = { "k": 7 }
val n: (M | String) | Null = { "k": 8 }
var key = "dyn"
val d: M | String = { [key]: 9 }
val base: M = { "x": 10 }
val s: M | String = { ...base, "y": 11 }
val e: M | Error = { "k": 12 }
val i: M | Int32 = { "k": 13 }

show(a)
show(b)
show(make())
show(f["m"])
val l = f["l"][0]
if l is M then show(l)
if g is String then print(g) else show(g[0])
if h is M then show(h)
if n is M then show(n)
show(d)
show(s)
if e is M then show(e)
beside(i)

val r: R | M = { "a": 1 }
val r2: R | M = { "b": 2 }
print("${toString(r is R)} ${toString(r2 is M)}")
val t: E = { "t": "a", "v": 1 }
if t is A then bump(t)
print(toString(t))
"#;

#[test]
fn test_literal_in_a_union_is_built_as_the_member_it_fits() {
    let out = run_rc_strict(LITERAL_IN_A_UNION);
    let mut expected: Vec<String> = [
        r#"{"k": 1, "z": 5000000000}"#,
        r#"{"k": 2, "z": 5000000000}"#,
        r#"{"k": 3, "z": 5000000000}"#,
        r#"{"k": 4, "z": 5000000000}"#,
        r#"{"k": 5, "z": 5000000000}"#,
        r#"{"k": 6, "z": 5000000000}"#,
        r#"{"k": 7, "z": 5000000000}"#,
        r#"{"k": 8, "z": 5000000000}"#,
        r#"{"dyn": 9, "z": 5000000000}"#,
        r#"{"x": 10, "y": 11, "z": 5000000000}"#,
        r#"{"k": 12, "z": 5000000000}"#,
    ]
    .iter()
    .map(|m| format!("map {m}"))
    .collect();
    expected.extend([r#"int {"k": 13}"#, "true true", r#"{"t": "a", "v": 99}"#].map(String::from));
    assert_eq!(out, expected);
    if let Some(checked) = run_asan_case(LITERAL_IN_A_UNION, true, true) {
        assert_eq!(checked, expected);
    }
}

#[test]
fn test_literal_fitting_no_union_member_names_the_closest() {
    let out = run_expect_err(
        r#"type R = { "a": Int32, "b": String }
type S = { "c": Int32, "d": String, "e": Boolean }
val x: R | S | String = { "c": 1, "d": "x" }
"#,
    );
    assert!(out.contains("the closest is `S`"), "{out}");
    assert!(out.contains(r#"the field "e""#), "{out}");
    let out = run_expect_err("val x: { String: Int32 } | String = { \"k\": \"s\" }\n");
    assert!(out.contains("Expected type Int32, got String"), "{out}");
}

#[test]
fn test_a_callback_over_entries_sees_the_map_as_it_was() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, map, filter, reduce } from "std/iter"
import { push } from "std/array"
import { entries } from "std/object"

val grow = (): String =>
  val m: { String: Int32 } = { "a": 1, "b": 2, "c": 3 }
  val seen: String[] = []
  entries(m).for(e =>
    val k = e[0]
    m["new-${k}"] = e[1]
    m["c"] = 100
    push(seen, "${k}=${e[1]}")
  )
  return "${toString(seen)} ${toString(m)}"

val overwrite = (): String =>
  val m: { String: Int32 } = { "a": 1, "b": 2 }
  val out = entries(m).map(e =>
    m["b"] = 50
    return e[1]
  )
  return "${toString(out)} ${toString(m)}"

val records = (): String =>
  val m: { String: { "n": Int32 } } = { "x": { "n": 1 }, "y": { "n": 2 } }
  entries(m).for(e => e[1]["n"] = e[1]["n"] + 10)
  val total = entries(m).reduce(0, (a, e) => a + e[1]["n"])
  return "${toString(m)} ${total}"

val others = (): String =>
  val ids: { Int32: String } = { 3: "c", 1: "a" }
  val opt: { String: Int32 | Null } = { "a": null, "b": 2 }
  val none: { String: Int32 } = {}
  val a = entries(ids).map(e => "${e[0] + 1}:${e[1]}")
  val b = entries(ids).map(e => e)
  val c = entries(opt).filter(e => e[1] == null).map(e => e[0])
  val d = entries(none).map(e => e)
  return "${toString(a)} ${toString(b)} ${toString(c)} ${toString(d)}"

val order = (): String =>
  val m: { String: Int32 } = { "a": 1, "b": 2, "c": 3 }
  val log: String[] = []
  val r = entries(m).filter(e =>
    push(log, "f${e[0]}")
    return e[1] > 1
  ).map(e =>
    push(log, "m${e[0]}")
    return e[1]
  )
  return "${toString(r)} ${toString(log)}"

print(grow())
print(overwrite())
print(records())
print(others())
print(order())
"#);
    assert_eq!(
        output,
        [
            r#"["a=1", "b=2", "c=3"] {"a": 1, "b": 2, "c": 100, "new-a": 1, "new-b": 2, "new-c": 3}"#,
            r#"[1, 2] {"a": 1, "b": 50}"#,
            r#"{"x": {"n": 11}, "y": {"n": 12}} 23"#,
            r#"["4:c", "2:a"] [[3, "c"], [1, "a"]] ["a"] []"#,
            r#"[2, 3] ["fa", "fb", "fc", "mb", "mc"]"#,
        ]
    );
}

#[test]
fn test_map_then_from_entries_stores_each_pair_as_it_is_made() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, for, filter } from "std/iter"
import { push, length, zip } from "std/array"
import { entries, fromEntries } from "std/object"
type R = { "k": Int32, "s": String }

val dup = (): String =>
  val rs: R[] = [{ "k": 1, "s": "a" }, { "k": 2, "s": "b" }, { "k": 3, "s": "a" }, { "k": 4, "s": "c" }]
  val m = rs.map((x): [String, R] => [x["s"], x]).fromEntries()
  val got = m["a"]
  if got != null then got["k"] = 30
  return "${toString(m)} ${toString(rs)}"

val order = (): String =>
  val log: String[] = []
  val xs = [1, 2, 3]
  val m = xs.map((x, i): [String, Int32] =>
    push(log, "f${x}/${i}")
    return ["k${x}", x]
  ).fromEntries()
  val n = xs.filter(x =>
    push(log, "p${x}")
    return x > 1
  ).map((x): [Int32, String] =>
    push(log, "g${x}")
    return [x % 2, "v${x}"]
  ).fromEntries()
  return "${toString(m)} ${toString(n)} ${toString(log)}"

val tails = (): String =>
  val m = [1, 2, 3, 4].map((x): [Int32, Int32 | Null] => if x % 2 == 0 then [x, x * 10] else [x, null]).fromEntries()
  return toString(m)

val writes = (): String =>
  val other: { String: Int32 } = { "a": 1 }
  val xs = [1, 2, 3]
  val m = xs.map((x): [String, Int32] =>
    other["a"] = (other["a"] ?? 0) + x
    return ["k${x}", other["a"]]
  ).fromEntries()
  val grow = [1, 2]
  val g = grow.map((x): [Int32, Int32] =>
    if length(grow) < 4 then push(grow, x + 2)
    return [x, length(grow)]
  ).fromEntries()
  return "${toString(m)} ${toString(other)} ${toString(g)} ${toString(grow)}"

val sources = (): String =>
  val m: { String: Int32 } = { "a": 1, "b": 2 }
  val d = entries(m).map((e): [String, Int32] => [e[0], e[1] * 2]).fromEntries()
  val z = zip(["x", "y", "z"], [1, 2]).map((p): [String, Int32] => [p[0], p[1]]).fromEntries()
  val r = range(0, 4).map((i): [Int32, String] => [i, "n${i}"]).fromEntries()
  val e: Int32[] = []
  val none = e.map((x): [Int32, Int32] => [x, x]).fromEntries()
  val inner = [1, 2].map((x): [Int32, { Int32: Int32 }] => [x, [x, x + 1].map((y): [Int32, Int32] => [y, x]).fromEntries()]).fromEntries()
  return "${toString(d)} ${toString(z)} ${toString(r)} ${toString(none)} ${toString(inner)}"

range(0, 100).for(_ => dup())
print(dup())
print(order())
print(tails())
print(writes())
print(sources())
"#);
    assert_eq!(
        output,
        [
            r#"{"a": {"k": 30, "s": "a"}, "b": {"k": 2, "s": "b"}, "c": {"k": 4, "s": "c"}} [{"k": 1, "s": "a"}, {"k": 2, "s": "b"}, {"k": 30, "s": "a"}, {"k": 4, "s": "c"}]"#,
            r#"{"k1": 1, "k2": 2, "k3": 3} {"0": "v2", "1": "v3"} ["f1/0", "f2/1", "f3/2", "p1", "p2", "p3", "g2", "g3"]"#,
            r#"{"1": null, "2": 20, "3": null, "4": 40}"#,
            r#"{"k1": 2, "k2": 4, "k3": 7} {"a": 7} {"1": 3, "2": 4} [1, 2, 3, 4]"#,
            r#"{"a": 2, "b": 4} {"x": 1, "y": 2} {"0": "n0", "1": "n1", "2": "n2", "3": "n3"} {} {"1": {"1": 1, "2": 1}, "2": {"2": 2, "3": 2}}"#,
        ]
    );
}

/// Both a shared record copy and a narrowing ask for checked map writers; asking twice must not name a
/// writer the runtime does not export.
#[test]
fn test_narrowing_a_map_field_beside_a_record_in_a_map_union_links() {
    let tail = r#"val v: R | { String: Int32 } = { "n": 1, "s": "a" }
val m: { String: Int32 } = {}
val i: { Int32: Int32 } = {}
m["k"] = 2
i[3] = 4
print(toString(v))
print(toString(m))
print(toString(i))
"#;
    let head = r#"import { print } from "std/io"
import { toString } from "std/string"
type N = { "m": { String: Int32 } }
type M = { "i": { Int32: Int32 } }
type R = { "n": Int32, "s": String }
"#;
    let narrowings = r#"val w: AnyVal = { "m": { "k": 1 } }
if w is N then
  val a: N = w
  print(toString(a))
val x: AnyVal = { "i": { "1": 2 } }
if x is M then
  val b: M = x
  print(toString(b))
"#;
    let want = [r#"{"m": {"k": 1}}"#, r#"{"i": {"1": 2}}"#, r#"{"n": 1, "s": "a"}"#, r#"{"k": 2}"#, r#"{"3": 4}"#];
    assert_eq!(run(&format!("{head}{narrowings}{tail}")), want);

    let lib = format!(
        "{}export val show = (): Null =>\n{}  return null\n",
        head.replace("{ print }", "{ print }"),
        narrowings.lines().map(|l| format!("  {l}\n")).collect::<String>()
    );
    let main = format!("{head}import {{ show }} from \"./{{LIB}}\"\nshow()\n{tail}");
    assert_eq!(run_asan_case_lib(&main, Some(&lib), false, false).expect("build"), want);
}

#[test]
fn test_values_walk_of_every_value_type_makes_no_list() {
    let source = r#"import { print } from "std/io"
import { range, for, map, filter, reduce, some, find, while } from "std/iter"
import { toString, join } from "std/string"
import { toFloat32 } from "std/number"
import { values } from "std/object"
import { length, push } from "std/array"
type P = { "name": String, "n": Int32 }

val run = (round: Int32): Null =>
  val recs: { String: P } = {}
  val flags: { String: Boolean } = {}
  val lists: { String: Int32[] } = {}
  val inner: { String: { String: Int32 } } = {}
  val floats: { Int32: Float32 } = {}
  val ints: { String: Int32 } = {}
  val words: { Int32: String } = {}
  val opt: { String: String | Null } = {}
  val any: { String: AnyVal } = {}
  range(0, 3).for(i =>
    val k = "key ${ i + round }"
    recs[k] = { "name": "name ${ i }", "n": i }
    flags[k] = i % 2 == 0
    lists[k] = [i, i + 1]
    inner[k] = { "a": i }
    floats[i] = i.toFloat32()
    ints[k] = i * 10
    words[i] = "word ${ i }"
    opt[k] = if i == 1 then null else "o${ i }"
    any[k] = if i == 1 then [1, 2] else { "x": "y ${ i }" })
  recs.values().for(r => r["n"] = r["n"] + 100)
  print(recs.values().map(r => "${ r["name"] }=${ r["n"] }").join(","))
  val kept: P[] = recs.values().filter(r => r["n"] > 101)
  print(kept)
  print(recs.values().find(r => r["n"] == 101))
  print(flags.values().some(f => !f))
  print(lists.values().reduce(0, (a, l) => a + length(l)))
  lists.values().for(l => l.push(9))
  print(lists)
  print(inner.values().map(m => m))
  print(floats.values().reduce(0.0, (a, f) => a + f))
  print(ints.values().reduce(0, (a, n) => a + n))
  print(words.values().map(w => w))
  print(opt.values().map(o => o ?? "none"))
  var seen: AnyVal[] = []
  any.values().for(v => seen.push(v))
  print(seen)
  var n = 0
  flags.values().while(f =>
    n = n + 1
    return f)
  print(n)
  kept.for(r => r["n"] = 7)
  print(recs.values().filter(r => r["n"] > 0).map(r => r["n"]))
  ints.values().for(v => ints["new ${ v }"] = v)
  print(ints.values().reduce(0, (a, v) => a + v))
  return null

run(0)
run(7)
"#;
    let once = [
        "name 0=100,name 1=101,name 2=102",
        r#"[{"name": "name 2", "n": 102}]"#,
        r#"{"name": "name 1", "n": 101}"#,
        "true",
        "6",
    ];
    let rest = |round: i32| {
        vec![
            format!(
                r#"{{"key {}": [0, 1, 9], "key {}": [1, 2, 9], "key {}": [2, 3, 9]}}"#,
                round,
                round + 1,
                round + 2
            ),
            r#"[{"a": 0}, {"a": 1}, {"a": 2}]"#.to_string(),
            "3.0".to_string(),
            "30".to_string(),
            r#"["word 0", "word 1", "word 2"]"#.to_string(),
            r#"["o0", "none", "o2"]"#.to_string(),
            r#"[{"x": "y 0"}, [1, 2], {"x": "y 2"}]"#.to_string(),
            "2".to_string(),
            "[100, 101, 7]".to_string(),
            "60".to_string(),
        ]
    };
    let want: Vec<String> = [0, 7]
        .into_iter()
        .flat_map(|round| once.iter().map(|s| s.to_string()).chain(rest(round)))
        .collect();
    assert_eq!(run(source), want);
    // Only the loop whose callback writes the map takes a list.
    let body = ir_function(&build_ir(source), "run");
    let lists = body.matches("@\"values$").count() + body.matches("@lin_map_values(").count();
    assert_eq!(lists, 1, "a list was made:\n{body}");
    if let Some(out) = run_asan_case_full(source, None, true, true, true) {
        assert_eq!(out, want);
    }
}

// A write through a variable holding `{ K: V } | Null` borrows the box the variable holds: a `Null`
// variable makes it a no-op, and the map written is the one held once the key and value are computed.
#[test]
fn test_writing_through_a_nullable_map_variable() {
    let src = r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"
type M = { String: String }
val outer: { String: M } = { "a": { "n": "0" }, "b": {} }

var top: M | Null = outer["a"]
val run = (i: Int32): Null =>
  var none: M | Null = outer["missing"]
  none["k ${i}"] = "dropped ${i}"
  var local: M | Null = outer["a"]
  local["l ${i}"] = "v ${i}"
  var swapped: M | Null = outer["a"]
  val other: M = { "was": "swapped in ${i}" }
  val swap = (): String =>
    swapped = other
    return "after ${i}"
  swapped["s"] = swap()
  print("${toString(none)} ${toString(other)}")
  var cleared: M | Null = outer["b"]
  val clear = (): String =>
    cleared = null
    return "gone ${i}"
  cleared["c"] = clear()
  top["t ${i}"] = "g ${i}"
  return null

range(0, 3).for(i => run(i))
print(toString(outer))
"##;
    let want = vec![
        r#"null {"was": "swapped in 0", "s": "after 0"}"#,
        r#"null {"was": "swapped in 1", "s": "after 1"}"#,
        r#"null {"was": "swapped in 2", "s": "after 2"}"#,
        r#"{"a": {"n": "0", "l 0": "v 0", "t 0": "g 0", "l 1": "v 1", "t 1": "g 1", "l 2": "v 2", "t 2": "g 2"}, "b": {}}"#,
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, want);
    }
}

// A read through `{ K: V } | Null` borrows the value from the map in the variable's box, so the value
// must outlive the variable being assigned, the map being written and the outer entry being replaced.
#[test]
fn test_a_value_read_through_a_nullable_map_outlives_its_map() {
    let src = r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"
type M = { String: String }
type I = { Int32: String }
val outer: { String: M } = {}

var top: M | Null = null
val run = (i: Int32): Null =>
  outer["a"] = { "k": "v ${i}" }
  var m: M | Null = outer["a"]
  val held = m["k"]
  m = { "k": "next ${i}" }
  val second = m["k"] ?? "none"
  m["k"] = "written ${i}"
  val third = m["k"]
  m = null
  print("${toString(held)} ${second} ${toString(third)} ${toString(m["k"])}")
  val nested = outer["a"]["k"]
  outer["a"] = { "k": "replaced ${i}" }
  print("${toString(nested)} ${toString(outer["b"]["k"])}")
  var shared: M | Null = { "k": "shared ${i}" }
  val swap = (): String =>
    shared = null
    return "k"
  print(toString(shared[swap()]))
  shared = { "k": "again ${i}" }
  val before = shared["k"]
  swap()
  print("${toString(before)} ${toString(shared)}")
  top = { "k": "top ${i}" }
  val fromTop = top["k"]
  top = null
  print(toString(fromTop))
  var ints: I | Null = { 1: "one ${i}" }
  val one = ints[1]
  ints = null
  print("${toString(one)} ${toString(ints[1])}")
  val any: AnyVal = { "k": "any ${i}" }
  if any is M then
    var narrowed: M | Null = any
    val v = narrowed["k"]
    narrowed = null
    print(toString(v))
  return null

range(0, 2).for(i => run(i))
"##;
    let want: Vec<String> = (0..2)
        .flat_map(|i| {
            vec![
                format!("v {i} next {i} written {i} null"),
                format!("v {i} null"),
                format!("shared {i}"),
                format!("again {i} null"),
                format!("top {i}"),
                format!("one {i} null"),
                format!("any {i}"),
            ]
        })
        .collect();
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, want);
    }
}

// A read `m[k()]` takes the map before the key runs; a write `m[k()] = v()` takes it after both, for a
// plain and a nullable map alike.
#[test]
fn test_reads_and_writes_through_a_nullable_map_keep_their_evaluation_order() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
type M = { String: Int32 }


var g: M | Null = { "a": 1 }
var old: M | Null = g
val swapK = (): String =>
  g = { "a": 5 }
  return "a"
val swapV = (): Int32 =>
  g = { "a": 6 }
  return 8
val dropK = (): String =>
  g = null
  return "a"
val show = (tag: String) =>
  print("${tag} g=${toString(g)} old=${toString(old)}")

g[swapK()] = 2
show("global key")
g = { "a": 1 }
old = g
g["a"] = swapV()
show("global value")
g = { "a": 1 }
old = g
g[dropK()] = 3
show("global drop")
g = null
old = null
g[swapK()] = 4
show("global null-then-set")

var p: M = { "a": 1 }
var pold: M = p
val pswapK = (): String =>
  p = { "a": 5 }
  return "a"
val pswapV = (): Int32 =>
  p = { "a": 6 }
  return 8
p[pswapK()] = 2
print("plain key p=${toString(p)} old=${toString(pold)}")
p = { "a": 1 }
pold = p
p["a"] = pswapV()
print("plain value p=${toString(p)} old=${toString(pold)}")

val local = () =>
  var h: M | Null = { "a": 1 }
  var ho: M | Null = h
  val chg = (): String =>
    h = { "a": 9 }
    return "a"
  val chv = (): Int32 =>
    h = { "a": 7 }
    return 8
  val drop = (): String =>
    h = null
    return "a"
  h[chg()] = 2
  print("cell key h=${toString(h)} old=${toString(ho)}")
  h = { "a": 1 }
  ho = h
  h["a"] = chv()
  print("cell value h=${toString(h)} old=${toString(ho)}")
  h = { "a": 1 }
  ho = h
  h[drop()] = 3
  print("cell drop h=${toString(h)} old=${toString(ho)}")
local()

val make = (): M | Null =>
  print("object")
  return { "a": 1 }
val kk = (): String =>
  print("key")
  return "a"
val vv = (): Int32 =>
  print("value")
  return 3
val order = () =>
  var x: M | Null = make()
  x[kk()] = vv()
  print(toString(x))
order()

val ssa = () =>
  var s: M | Null = { "a": 1 }
  val so = s
  s[if true then
    s = null
    "a"
  else
    "b"] = 4
  print("ssa key s=${toString(s)} old=${toString(so)}")
  s = { "a": 1 }
  print(toString(s[if true then
    s = { "a": 2 }
    "a"
  else
    "b"]))
ssa()
val viaParam = (f: () => String) =>
  var q: M | Null = { "a": 1 }
  val chg = (): String =>
    q = { "a": 9 }
    return f()
  print(toString(q[chg()] ?? 0))
viaParam(() => "a")
val mk = (b: Boolean): M | Null =>
  print("map")
  if b then
    return { "a": 1 }
  return null
val key = (s: String): String =>
  print("key")
  return s
print(toString(mk(true)[key("a")]))
print(toString(mk(false)[key("a")] ?? 7))
var rg: M | Null = { "a": 1 }
val swap = (): String =>
  rg = { "a": 5 }
  return "a"
print(toString(rg[swap()]))
val readLocal = () =>
  var h: M | Null = { "a": 1, "b": 2 }
  val chg = (): String =>
    h = { "a": 9 }
    return "a"
  print(toString(h[chg()] ?? 0))
  val drop = (): String =>
    h = null
    return "a"
  print(toString(h[drop()] ?? -1))
readLocal()
type U = { String: String | Int32[] | { "x": Int32 } }
val us = (u: U | Null, k: String) =>
  val v = u[k]
  print(toString(v))
  print(toString(u[k] ?? "none"))
us({ "a": "s", "b": [1, 2], "c": { "x": 1 } }, "b")
us({ "a": "s", "b": [1, 2], "c": { "x": 1 } }, "c")
us(null, "c")
var a: M = { "x": 1 }
val keepA = a
val fa = (): Int32 =>
  a = { "new": 1 }
  return 9
a["k"] = fa()
print("plain global old=${toString(keepA)} new=${toString(a)}")
var b: M | Null = { "x": 1 }
val keepB = b
val fb = (): Int32 =>
  b = { "new": 1 }
  return 9
b["k"] = fb()
print("nullable global old=${toString(keepB)} new=${toString(b)}")
val loc = () =>
  var c: M = { "x": 1 }
  val keepC = c
  val fc = (): Int32 =>
    c = { "new": 1 }
    return 9
  c["k"] = fc()
  print("plain captured old=${toString(keepC)} new=${toString(c)}")
  var d: M | Null = { "x": 1 }
  val keepD = d
  val fd = (): Int32 =>
    d = { "new": 1 }
    return 9
  d["k"] = fd()
  print("nullable captured old=${toString(keepD)} new=${toString(d)}")
loc()
"##;
    let want = vec![
        r#"global key g={"a": 2} old={"a": 1}"#,
        r#"global value g={"a": 8} old={"a": 1}"#,
        r#"global drop g=null old={"a": 1}"#,
        r#"global null-then-set g={"a": 4} old=null"#,
        r#"plain key p={"a": 2} old={"a": 1}"#,
        r#"plain value p={"a": 8} old={"a": 1}"#,
        r#"cell key h={"a": 2} old={"a": 1}"#,
        r#"cell value h={"a": 8} old={"a": 1}"#,
        r#"cell drop h=null old={"a": 1}"#,
        r#"object"#,
        r#"key"#,
        r#"value"#,
        r#"{"a": 3}"#,
        r#"ssa key s=null old={"a": 1}"#,
        r#"1"#,
        r#"1"#,
        r#"map"#,
        r#"key"#,
        r#"1"#,
        r#"map"#,
        r#"key"#,
        r#"7"#,
        r#"1"#,
        r#"1"#,
        r#"9"#,
        r#"[1, 2]"#,
        r#"[1, 2]"#,
        r#"{"x": 1}"#,
        r#"{"x": 1}"#,
        r#"null"#,
        r#"none"#,
        r#"plain global old={"x": 1} new={"new": 1, "k": 9}"#,
        r#"nullable global old={"x": 1} new={"new": 1, "k": 9}"#,
        r#"plain captured old={"x": 1} new={"new": 1, "k": 9}"#,
        r#"nullable captured old={"x": 1} new={"new": 1, "k": 9}"#,
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, want);
    }
}

const ENTRIES_PARTS: &str = r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { for, map, filter, reduce, some, range } from "std/iter"
import { length, push } from "std/array"
import { entries } from "std/object"

type P = { "a": Int32 }

val run = (round: Int32) =>
  val recs: { String: P } = {}
  val mixed: { String: Int32 | String } = {}
  val gaps: { String: String | Null } = {}
  range(0, 3).for(i =>
    recs["r${i}"] = { "a": i + round }
    mixed["m${i}"] = if i == 1 then "s${round}" else i
    gaps["g${i}"] = if i == 1 then null else "v${round}")
  var seen: String[] = []
  recs.entries(([k, v]) => seen.push("${k}:${v["a"]}"))
  mixed.entries(([k, v]) => seen.push("${k}:${toString(v)}"))
  gaps.entries(([k, v]) => seen.push("${toString(v)}"))
  recs.entries(([k, v]) => seen.push(k))
  print(seen.join(" "))
  print(entries(mixed).map(([k, v]) => k).join(","))
  print(entries(recs).map(([k, v]) => v["a"]).map(n => toString(n)).join(","))
  print(toString(entries(recs).some(([k, v]) => k == "r2")))
  print(entries(gaps).filter(([k, v]) => k != "g0").map(([k, v]) => toString(v)).join(","))
  print(entries(mixed).filter(([k, v]) => v is String).map(([k, v]) => k).join(","))
  print(toString(entries(recs).reduce(0, (acc, [k, v]) => acc + v["a"])))
  val later = entries(recs).map(([k, v]) => [1].map(n => "${k}${n}").join(""))
  print(later.join(","))
  // A callback that adds to the map it walks sees the entries the map held when the walk began.
  var visited = 0
  mixed.entries(([k, v]) =>
    mixed["more${k}"] = v
    visited = visited + 1)
  print("${visited} ${length(entries(mixed))}")

range(0, 2).for(round => run(round))
"#;

fn entries_parts_want() -> Vec<String> {
    (0..2)
        .flat_map(|r| {
            vec![
                format!("r0:{} r1:{} r2:{} m0:0 m1:s{r} m2:2 v{r} null v{r} r0 r1 r2", r, r + 1, r + 2),
                "m0,m1,m2".to_string(),
                format!("{},{},{}", r, r + 1, r + 2),
                "true".to_string(),
                format!("null,v{r}"),
                "m1".to_string(),
                format!("{}", 3 * r + 3),
                "r01,r11,r21".to_string(),
                "3 6".to_string(),
            ]
        })
        .collect()
}

/// A walk of `entries` reads only the parts its callback names, and the two-argument form reads each
/// entry by position, whatever the values are.
#[test]
fn test_entries_walks_read_only_what_the_callback_names() {
    assert_eq!(run(ENTRIES_PARTS), entries_parts_want());
    if let Some(out) = run_asan_case_full(ENTRIES_PARTS, None, true, true, true) {
        assert_eq!(out, entries_parts_want());
    }
    let source = r#"import { print } from "std/io"
import { for, map, some, range } from "std/iter"
import { entries } from "std/object"

val byKey = (m: { String: String }) => entries(m).some(([k, v]) => k == "none")
val byValue = (m: { String: String }) => entries(m).map(([k, v]) => v)
val addUp = (m: { String: { "a": Int32 } }) =>
  var total = 0
  m.entries(([k, v]) => total = total + v["a"])
  return total

print(byKey({ "a": "b" }))
print(byValue({ "a": "b" }))
print(addUp({ "a": { "a": 1 } }))
"#;
    let ir = build_ir(source);
    let by_key = ir_function(&ir, "byKey");
    assert!(!by_key.contains("@lin_map_value_str_at("), "the value was read:\n{by_key}");
    let by_value = ir_function(&ir, "byValue");
    assert!(!by_value.contains("@lin_map_key_str_at("), "the key was read:\n{by_value}");
    let each = ir_function(&ir, "\"addUp$SObj_a_Int32\"");
    assert!(
        !each.contains("@lin_map_keys(") && !each.contains("@lin_map_raw_key_at("),
        "the entry was not read by position:\n{each}"
    );
}

#[test]
fn test_entries_walks_of_record_and_union_values_do_not_leak() {
    let prog = |n: u32| format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ for, map, range }} from "std/iter"
import {{ length }} from "std/array"
import {{ entries }} from "std/object"
var seen = 0
range(0, {n}).for(i =>
  val recs: {{ String: {{ "a": String }} }} = {{ "r": {{ "a": "x${{i}}" }} }}
  val mixed: {{ String: Int32 | String }} = {{ "m": "s${{i}}" }}
  recs.entries(([k, v]) => seen = seen + length(v["a"]))
  mixed.entries(([k, v]) => seen = seen + length(toString(v)))
  seen = seen + entries(mixed).map(([k, v]) => k).length()
  seen = seen + entries(recs).map(([k, v]) => v).length())
print(seen > 0)
"#
    );
    assert_no_per_call_leak(prog, "entries_parts");
}

const ENTRIES_BORROWED_STRINGS: &str = r#"import { print } from "std/io"
import { for, map, filter, reduce, some, find, range } from "std/iter"
import { length, push } from "std/array"
import { toString, join } from "std/string"
import { entries, keys, values } from "std/object"

type Box = { "k": String, "v": String }

var held: { String: String } = {}
val fill = (n: Int32) =>
  val m: { String: String } = {}
  range(0, 3).for(i => m["key${n}-${i}"] = "val${n}-${i}")
  return m

val run = (n: Int32) =>
  var last = ""
  var kept: String[] = []
  var boxes: Box[] = []
  val m = fill(n)
  entries(m).for(([k, v]) =>
    last = v
    kept.push(k)
    boxes.push({ "k": k, "v": v }))
  print("${last} ${kept.join(",")} ${toString(boxes)}")
  print(entries(m).map(([k, v]) => v).join(","))
  print(keys(m).map(k => k).join(","))
  print(values(m).filter(v => v != "").join(","))
  print(toString(keys(m).find(k => k != "")))
  print(toString(entries(m).reduce("", (a, [k, v]) => k)))
  // The variable walked is assigned in the callback, dropping the map it held.
  held = fill(n + 1)
  var seen: String[] = []
  entries(held).for(([k, v]) =>
    held = fill(n + 2)
    seen.push("${k}=${v}"))
  print(seen.join(" "))
  held = fill(n + 3)
  keys(held).for(k =>
    held = fill(n + 4)
    print(k))
  held = fill(n + 5)
  held.entries(([k, v]) =>
    held = fill(n + 6)
    print("${k}=${v}"))

range(0, 2).for(r => run(r))
"#;

/// The strings a map walk reads stay the map's: one that is stored, or whose map is dropped by assigning
/// the walked variable, takes a reference of its own.
#[test]
fn test_strings_read_by_a_map_walk_outlive_the_map() {
    let want: Vec<&str> = vec![
        r##"val0-2 key0-0,key0-1,key0-2 [{"k": "key0-0", "v": "val0-0"}, {"k": "key0-1", "v": "val0-1"}, {"k": "key0-2", "v": "val0-2"}]"##,
        r##"val0-0,val0-1,val0-2"##,
        r##"key0-0,key0-1,key0-2"##,
        r##"val0-0,val0-1,val0-2"##,
        r##"key0-0"##,
        r##"key0-2"##,
        r##"key1-0=val1-0 key1-1=val1-1 key1-2=val1-2"##,
        r##"key3-0"##,
        r##"key3-1"##,
        r##"key3-2"##,
        r##"key5-0=val5-0"##,
        r##"key5-1=val5-1"##,
        r##"key5-2=val5-2"##,
        r##"val1-2 key1-0,key1-1,key1-2 [{"k": "key1-0", "v": "val1-0"}, {"k": "key1-1", "v": "val1-1"}, {"k": "key1-2", "v": "val1-2"}]"##,
        r##"val1-0,val1-1,val1-2"##,
        r##"key1-0,key1-1,key1-2"##,
        r##"val1-0,val1-1,val1-2"##,
        r##"key1-0"##,
        r##"key1-2"##,
        r##"key2-0=val2-0 key2-1=val2-1 key2-2=val2-2"##,
        r##"key4-0"##,
        r##"key4-1"##,
        r##"key4-2"##,
        r##"key6-0=val6-0"##,
        r##"key6-1=val6-1"##,
        r##"key6-2=val6-2"##,
    ];
    assert_eq!(run(ENTRIES_BORROWED_STRINGS), want);
    if let Some(out) = run_asan_case_full(ENTRIES_BORROWED_STRINGS, None, true, true, true) {
        assert_eq!(out, want);
    }
    let source = r#"import { print } from "std/io"
import { for } from "std/iter"
import { length } from "std/array"
import { entries } from "std/object"

val lengths = (m: { String: String }) =>
  var total = 0
  entries(m).for(([k, v]) => total = total + length(k) + length(v))
  return total

print(lengths({ "a": "bc" }))
"#;
    let body = ir_function(&build_ir(source), "lengths");
    assert!(body.contains("@lin_map_key_str_borrow(") && body.contains("@lin_map_value_str_borrow("), "{body}");
    assert!(!body.contains("retain") && !body.contains("@lin_string_release("), "a reference was taken:\n{body}");
}

#[test]
fn test_strings_read_by_a_map_walk_do_not_leak() {
    let prog = |n: u32| format!(
        r#"import {{ print }} from "std/io"
import {{ for, range }} from "std/iter"
import {{ push, length }} from "std/array"
import {{ entries, keys }} from "std/object"
var seen = 0
var last = ""
range(0, {n}).for(i =>
  val m: {{ String: String }} = {{ "a${{i}}": "x${{i}}" }}
  var kept: String[] = []
  entries(m).for(([k, v]) =>
    last = v
    kept.push(k))
  keys(m).for(k => kept.push(k))
  seen = seen + kept.length())
print(seen > 0)
"#
    );
    assert_no_per_call_leak(prog, "walk_borrowed_strings");
}

/// A record that holds itself in a map types the map's values by its name: every store still has to
/// put the record itself in the slot, not a copy.
#[test]
fn test_a_record_stored_in_a_map_named_by_a_recursive_type_is_shared() {
    let lib = r#"
export type Node = { "children": { String: Node }, "end": Boolean }
export val mk = (): Node => { "children": {}, "end": false }
"#;
    let src = r#"
import { print } from "std/io"
import { fromJson } from "std/json"
import { push } from "std/array"
import { async, await, frozen } from "std/async"
import { Node, mk } from "./{LIB}"

type L = { "kids": { String: L[] }, "n": Int32 }
type O = { "kids": { String: O } | Null, "n": Int32 }
type U = { "kids": { String: U | Null }, "n": Int32 }
type I = { "kids": { Int32: I }, "n": Int32 }
type Leaf = { "kind": "leaf", "n": Int32 }
type Br = { "kind": "br", "kids": { String: T } }
type T = Leaf | Br
type W = { "kids": { String: W }, "n": Int32 }

type B = { "as": { String: A }, "n": Int32 }
type A = { "bs": { String: B }, "n": Int32 }

val n = mk()
val m: { String: Node } = {}
m["a"] = n
n["end"] = true
print("imported ${m}")
m["a"]["end"] = false
print("back ${n}")

val lit: { String: Node } = { "a": n }
n["end"] = true
print("literal ${lit}")

val list: { String: Node }[] = []
val lm: { String: Node } = {}
list.push(lm)
lm["a"] = n
n["end"] = false
print("list of maps ${list}")

val l: L = { "kids": {}, "n": 0 }
val c: L = { "kids": {}, "n": 1 }
val cs: L[] = [c]
l["kids"]["a"] = cs
c["n"] = 2
print("map of lists ${l}")

val o: O = { "kids": {}, "n": 0 }
val oc: O = { "kids": null, "n": 1 }
o["kids"]["a"] = oc
oc["n"] = 2
print("map or null ${o}")

val u: U = { "kids": {}, "n": 0 }
val uc: U = { "kids": {}, "n": 1 }
u["kids"]["a"] = uc
u["kids"]["z"] = null
uc["n"] = 2
print("value or null ${u}")
val um: { String: U | Null } = { "a": uc }
uc["n"] = 3
val got = um["a"]
if got != null then got["n"] = 4
print("nullable map ${um} ${uc}")

val i: I = { "kids": {}, "n": 0 }
val ic: I = { "kids": {}, "n": 1 }
i["kids"][7] = ic
ic["n"] = 2
print("int key ${i}")

val a: A = { "bs": {}, "n": 1 }
val b: B = { "as": {}, "n": 2 }
a["bs"]["b"] = b
b["n"] = 3
b["as"]["a"] = { "bs": {}, "n": 4 }
print("mutual ${a}")
val bm: { String: B } = {}
bm["x"] = b
b["n"] = 5
val am: { String: A } = {}
am["y"] = a
a["n"] = 6
print("mutual maps ${bm} ${am}")

val br: Br = { "kind": "br", "kids": {} }
val leaf: Leaf = { "kind": "leaf", "n": 1 }
val br2: Br = { "kind": "br", "kids": {} }
br["kids"]["b"] = br2
br2["kids"]["x"] = leaf
print("union ${br}")

val put = <X>(mm: { String: X }, k: String, v: X) => mm[k] = v
val w: W = { "kids": {}, "n": 0 }
val wc: W = { "kids": {}, "n": 1 }
put(w["kids"], "g", wc)
wc["n"] = 2
print("generic ${w}")
val store = (k: String, v: W) =>
  val add = () => w["kids"][k] = v
  add()
  return null
val wc2: W = { "kids": {}, "n": 1 }
store("c", wc2)
wc2["n"] = 3
print("closure ${w}")
val pass = (f: (W) => W, x: W) => f(x)
pass(x => w["kids"]["f"] = x, wc2)
wc2["n"] = 4
print("callback ${w}")

val p = async(() =>
  val t = mk()
  val h: { String: Node } = {}
  h["a"] = t
  t["end"] = true
  return h)
print("worker ${p.await()}")

val fz = frozen(w)
print("frozen ${fz}")

val raw: AnyVal = { "children": { "a": { "children": {}, "end": false } }, "end": false }
val parsed = Node.fromJson(raw)
if parsed is Error then print("err") else
  val kid = parsed["children"]["a"]
  if kid != null then kid["end"] = true
  val other: { String: Node } = {}
  other["p"] = parsed
  parsed["end"] = true
  print("fromJson ${parsed} ${other}")
"#;
    let expected = [
        "imported {\"a\": {\"children\": {}, \"end\": true}}",
        "back {\"children\": {}, \"end\": false}",
        "literal {\"a\": {\"children\": {}, \"end\": true}}",
        "list of maps [{\"a\": {\"children\": {}, \"end\": false}}]",
        "map of lists {\"kids\": {\"a\": [{\"kids\": {}, \"n\": 2}]}, \"n\": 0}",
        "map or null {\"kids\": {\"a\": {\"kids\": null, \"n\": 2}}, \"n\": 0}",
        "value or null {\"kids\": {\"a\": {\"kids\": {}, \"n\": 2}, \"z\": null}, \"n\": 0}",
        "nullable map {\"a\": {\"kids\": {}, \"n\": 4}} {\"kids\": {}, \"n\": 4}",
        "int key {\"kids\": {\"7\": {\"kids\": {}, \"n\": 2}}, \"n\": 0}",
        "mutual {\"bs\": {\"b\": {\"as\": {\"a\": {\"bs\": {}, \"n\": 4}}, \"n\": 3}}, \"n\": 1}",
        "mutual maps {\"x\": {\"as\": {\"a\": {\"bs\": {}, \"n\": 4}}, \"n\": 5}} {\"y\": {\"bs\": {\"b\": {\"as\": {\"a\": {\"bs\": {}, \"n\": 4}}, \"n\": 5}}, \"n\": 6}}",
        "union {\"kind\": \"br\", \"kids\": {\"b\": {\"kind\": \"br\", \"kids\": {\"x\": {\"kind\": \"leaf\", \"n\": 1}}}}}",
        "generic {\"kids\": {\"g\": {\"kids\": {}, \"n\": 2}}, \"n\": 0}",
        "closure {\"kids\": {\"g\": {\"kids\": {}, \"n\": 2}, \"c\": {\"kids\": {}, \"n\": 3}}, \"n\": 0}",
        "callback {\"kids\": {\"g\": {\"kids\": {}, \"n\": 2}, \"c\": {\"kids\": {}, \"n\": 4}, \"f\": {\"kids\": {}, \"n\": 4}}, \"n\": 0}",
        "worker {\"a\": {\"children\": {}, \"end\": true}}",
        "frozen {\"kids\": {\"g\": {\"kids\": {}, \"n\": 2}, \"c\": {\"kids\": {}, \"n\": 4}, \"f\": {\"kids\": {}, \"n\": 4}}, \"n\": 0}",
        "fromJson {\"children\": {\"a\": {\"children\": {}, \"end\": true}}, \"end\": true} {\"p\": {\"children\": {\"a\": {\"children\": {}, \"end\": true}}, \"end\": true}}",
    ];
    for (asan, leaks) in [(false, false), (false, true), (true, true)] {
        if let Some(out) = run_asan_case_lib(src, Some(lib), asan, leaks) {
            assert_eq!(out, expected);
        }
    }
}

/// A typed map lists its keys in insertion order: a key written again keeps its place, however the
/// table has grown, and the maps the stdlib builds or another thread receives keep the order too.
#[test]
fn test_typed_maps_keep_insertion_order() {
    let out = run(r##"import { print } from "std/io"
import { join } from "std/string"
import { keys, values, entries, merge, pick, omit, mapValues } from "std/object"
import { for, range } from "std/iter"
import { groupBy, push } from "std/array"
import { async, await } from "std/async"

val s: { String: Int32 } = {}
s["zeta"] = 1
s["alpha"] = 2
s["mid"] = 3
s["zeta"] = 10
print("${keys(s).join(",")} ${values(s)} ${entries(s)} ${s}")

val i: { Int32: Int32 } = {}
i[50] = 1
i[-3] = 2
i[7] = 3
i[50] = 4
print("${keys(i)} ${values(i)} ${i}")

val big: { Int32: Int32 } = {}
val named: { String: Int32 } = {}
range(0, 5000).for(n =>
  big[(n * 7919) % 5003] = n
  named["k${(n * 7919) % 5003}"] = n
)
range(0, 100).for(n => big[(n * 7919) % 5003] = -1)
val ks = keys(big)
val ns = keys(named)
var misplaced = 0
range(0, 5000).for(n =>
  if ks[n] != (n * 7919) % 5003 || ns[n] != "k${(n * 7919) % 5003}" then misplaced = misplaced + 1
)
print("misplaced ${misplaced}")

val a: { String: Int32 } = { "q": 1, "b": 2, "x": 3 }
val b: { String: Int32 } = { "new": 4, "b": 20, "a": 5 }
print("${merge(a, b)}")
print("${pick(a, ["x", "q"])}")
print("${omit(merge(a, b), ["b"])}")
print("${mapValues(a, n => n * 2)}")
print("${keys(["pear", "apple", "plum", "fig", "apricot"].groupBy(w => "${w}"))}")

val threads = (): Null =>
  val m: { String: Int32 } = {}
  val n: { Int32: String } = {}
  m["y"] = 1
  m["a"] = 2
  n[9] = "i"
  n[-2] = "ii"
  print("${await(async(() => "${m} ${n}"))}")
  print("${await(async(() => m))} ${await(async(() => n))}")

threads()
"##);
    assert_eq!(
        out,
        vec![
            r#"zeta,alpha,mid [10, 2, 3] [["zeta", 10], ["alpha", 2], ["mid", 3]] {"zeta": 10, "alpha": 2, "mid": 3}"#,
            r#"[50, -3, 7] [4, 2, 3] {"50": 4, "-3": 2, "7": 3}"#,
            "misplaced 0",
            r#"{"q": 1, "b": 20, "x": 3, "new": 4, "a": 5}"#,
            r#"{"x": 3, "q": 1}"#,
            r#"{"q": 1, "x": 3, "new": 4, "a": 5}"#,
            r#"{"q": 2, "b": 4, "x": 6}"#,
            r#"["pear", "apple", "plum", "fig", "apricot"]"#,
            r#"{"y": 1, "a": 2} {"9": "i", "-2": "ii"}"#,
            r#"{"y": 1, "a": 2} {"9": "i", "-2": "ii"}"#,
        ]
    );
}

/// Parsed JSON keeps its keys in document order (#1377).
#[test]
fn test_parsed_json_keeps_document_order() {
    let path = std::env::temp_dir().join(format!("lin_json_order_{}.json", std::process::id()));
    fs::write(&path, r#"{"zoe": 1, "adam": {"b": 2, "a": 3}, "10": 4, "2": [{"y": 5, "x": 6}], "zoe": 9}"#).unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ readJson }} from "std/fs"
import {{ toJson }} from "std/json"
import {{ keys }} from "std/object"
val show = (v: AnyVal) =>
  print(toString(v))
  print(toJson(v))
show(readJson("{}"))
"#,
        path.display()
    ));
    let _ = fs::remove_file(&path);
    assert_eq!(
        out,
        vec![
            r#"{"zoe": 9, "adam": {"b": 2, "a": 3}, "10": 4, "2": [{"y": 5, "x": 6}]}"#,
            r#"{"zoe":9,"adam":{"b":2,"a":3},"10":4,"2":[{"y":5,"x":6}]}"#
        ]
    );
}

/// The typed decoders list a map's keys as `readJson` does.
#[test]
fn test_a_decoded_json_map_keeps_document_order() {
    let keys: Vec<String> = (0..5000).map(|i| format!("k{}", (i * 7919) % 5000)).collect();
    let body = keys.iter().enumerate().map(|(i, k)| format!("\"{k}\":{i}")).collect::<Vec<_>>().join(",");
    let doc = format!("{{{body},\"k0\":-1}}");
    let expected = doc.replace("\"k0\":0,", "\"k0\":-1,").replace(",\"k0\":-1}", "}");
    let dir = std::env::temp_dir();
    let path = dir.join(format!("lin_json_map_{}.json", std::process::id()));
    fs::write(&path, &doc).unwrap();
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ readJson }} from "std/fs"
import {{ fromJson, toJson }} from "std/json"
type Counts = {{ String: Int32 }}
val show = (m: Counts | Error) =>
  match m
    is Error => print("error")
    else => print(toJson(m))
show(fromJson(Counts, readJson("{path}")))
val tree = readJson("{path}")
show(fromJson(Counts, tree))
"#,
        path = path.display()
    ));
    let _ = fs::remove_file(&path);
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|line| *line == expected), "{}", &out[0][..200]);
}

/// A key set listed in more orders than have record descriptors keeps each document's order.
#[test]
fn test_json_objects_with_one_key_set_in_many_orders_keep_each_order() {
    let names = ["a", "b", "c", "d", "e"];
    let mut orders: Vec<Vec<&str>> = vec![vec![]];
    for _ in 0..names.len() {
        orders = orders
            .iter()
            .flat_map(|o| names.iter().filter(|n| !o.contains(n)).map(|n| [o.as_slice(), &[*n]].concat()))
            .collect();
    }
    let object = |o: &Vec<&str>| {
        format!("{{{}}}", o.iter().map(|n| format!("\"{n}\":\"{n}\"")).collect::<Vec<_>>().join(","))
    };
    let doc = format!("[{}]", orders.iter().map(object).collect::<Vec<_>>().join(","));
    let path = std::env::temp_dir().join(format!("lin_json_orders_{}.json", std::process::id()));
    fs::write(&path, &doc).unwrap();
    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ readJson }} from "std/fs"
import {{ toJson }} from "std/json"
print(toJson(readJson("{}")))
"#,
        path.display()
    );
    assert_eq!(run(&src), vec![doc.clone()]);
    // The orders past the limit are maps, which are freed with the value: what stays allocated after
    // the first read does not grow with later reads.
    let repeated = |times: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ readJson }} from "std/fs"
import {{ toJson }} from "std/json"
import {{ for, range }} from "std/iter"
range(0, {times}).for(i => print(toJson(readJson("{}"))))
"#,
            path.display()
        )
    };
    let once = leak_counts_with_leak_runtime_env(&repeated(1), "json_orders_a", &[]);
    let often = leak_counts_with_leak_runtime_env(&repeated(4), "json_orders_b", &[]);
    if let (Some((live_a, _)), Some((live_b, _))) = (once, often) {
        assert_eq!(live_a, live_b, "a re-read document leaked");
    }
    let _ = fs::remove_file(&path);
}

/// A recursive record is named in the value type of a map that holds it, and packed in the list
/// `values` makes of it, however the program spells the type and whatever reads the list.
#[test]
fn test_values_of_a_map_of_recursive_records_are_a_record_list() {
    let shapes = [
        ("type V = { \"stop\": Int32, \"kids\": { Int32: V } }", "{ \"stop\": 0, \"kids\": {} }"),
        ("type V0 = { \"stop\": Int32, \"kids\": { Int32: V0 } }\ntype V = V0", "{ \"stop\": 0, \"kids\": {} }"),
        ("type V = { \"stop\": Int32, \"kids\": { Int32: { Int32: V } } }", "{ \"stop\": 0, \"kids\": {} }"),
    ];
    for (i, (decl, root)) in shapes.iter().enumerate() {
        let map = if i == 2 { "  root[\"kids\"][9] = {}\n  val m = root[\"kids\"][9] ?? {}" } else { "  val m = root[\"kids\"]" };
        let src = format!(
            r#"import {{ print }} from "std/io"
import {{ values }} from "std/object"
import {{ map, for, reduce, find, some }} from "std/iter"
import {{ sortBy, zip, groupBy, partition, slice }} from "std/array"
{decl}
val seen: {{ Int32: Int32 }} = {{}}
val see = (v: V): Int32 =>
  seen[v["stop"]] = 1
  return v["stop"]
val listed = (m: {{ Int32: V }}): V[] => m.values()
val run = (): Null =>
  val root: V = {root}
{map}
  m[1] = {{ "stop": 1, "kids": {{}} }}
  m[2] = {{ "stop": 2, "kids": {{}} }}
  val held = m.values()
  print(held[1]["stop"])
  print([...held, ...held].map(v => v["stop"]))
  print(listed(m).reduce(0, (t, v) => t + see(v)))
  print(m.values().map(see))
  m.values().for((v, i) => print(see(v) + i))
  print(m.values().some(v => see(v) == 2))
  val found = m.values().find(v => see(v) == 2)
  if found != null then print(found["stop"])
  print(m.values().sortBy(v => 0 - see(v)).map(v => v["stop"]))
  print(m.values().slice(1, 2).map(v => see(v)))
  print(zip(m.values(), [10, 20]).map(p => see(p[0]) + p[1]))
  print(m.values().partition(v => see(v) > 1)[0].map(v => v["stop"]))
  print((m.values().groupBy(v => "${{see(v)}}")["2"] ?? []).map(v => v["stop"]))
  return null
run()
"#
        );
        assert_eq!(
            run(&src),
            ["2", "[1, 2, 1, 2]", "3", "[1, 2]", "1", "3", "true", "2", "[2, 1]", "[2]", "[11, 22]", "[2]", "[2]"],
            "{decl}"
        );
    }
}

/// The map is written by the callback, so the list is made before the loop runs.
#[test]
fn test_values_of_a_recursive_record_map_mapped_by_a_callback_that_writes_a_map() {
    let out = run(r#"import { print } from "std/io"
import { values } from "std/object"
import { map } from "std/iter"
type Node = { "stop": Int32, "children": { Int32: Node } }
val seen: { Int32: Int32 } = {}
val visit = (node: Node): Int32 =>
  seen[node["stop"]] = 1
  return node["stop"] + 10
val root: Node = { "stop": 1, "children": {} }
root["children"][2] = { "stop": 2, "children": {} }
print(root["children"].values().map(visit))
"#);
    assert_eq!(out, ["[12]"]);
}

/// The kinds of value a map holds in its own layout, as a Lin function of `i` and as JSON.
type ScalarKind = (&'static str, &'static str, fn(usize) -> serde_json::Value);

const SCALAR_KINDS: [ScalarKind; 5] = [
    ("Int32", "(i: Int32): Int32 => i", |i| serde_json::json!(i)),
    ("Int64", "(i: Int64): Int64 => i * 10000000000", |i| serde_json::json!(i as u64 * 10_000_000_000)),
    ("UInt8", "(i: Int64): UInt8 => toUInt8(i % 256)", |i| serde_json::json!(i % 256)),
    ("Float64", "(i: Int32): Float64 => toFloat64(i) + 0.5", |i| serde_json::json!(i as f64 + 0.5)),
    ("Boolean", "(i: Int32): Boolean => i % 3 == 0", |i| serde_json::json!(i % 3 == 0)),
];

/// Every operation that walks a map whose values share one type reads each key's own value.
#[test]
fn test_walking_a_map_of_one_value_type_reads_each_keys_own_value() {
    for (ty, expr, json) in SCALAR_KINDS {
        for size in [8, 9, 12, 1000] {
            let path = std::env::temp_dir().join(format!("lin_map_walk_{}_{ty}_{size}.json", std::process::id()));
            let out = run(&format!(
                r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ toUInt8, toFloat64 }} from "std/number"
import {{ readFile, writeJson }} from "std/fs"
import {{ toJson, fromJson }} from "std/json"
import {{ parse, stringify }} from "std/yaml"
import {{ jq }} from "std/jq"
import {{ entries, values, fromEntries }} from "std/object"
import {{ async, await }} from "std/async"
import {{ for, range }} from "std/iter"
type Held = {{ String: {ty} }}
val value = {expr}
val m: {{ String: {ty} }} = {{}}
val n: {{ Int32: {ty} }} = {{}}
range(0, {size}).for(i =>
  m["k${{toString(i)}}"] = value(i)
  n[i] = value(i)
)
val show = (v: AnyVal): Null =>
  writeJson("{path}", v, {{ "compact": true }})
  print(readFile("{path}"))
  print(toJson(v))
  print(toString(v))
  print(toJson(parse(stringify(v))))
  print(toJson(jq(v, ".")))
  print(toJson(await(async(() => v))))
show(m)
show(n)
show({{ "a": m, "b": m }})
show([m, m])
show({{ "name": "x", "held": m, "list": [n] }})
val nested: {{ String: {{ String: {ty} }} }} = {{}}
range(0, 12).for(i => nested["o${{toString(i)}}"] = m)
show(nested)
val copy: {{ String: {ty} }} = fromEntries(entries(m))
print(toString(copy == m))
print(toJson(values(m)))
val typed: {{ String: {ty} }} | Error = fromJson(Held, m)
print(toJson(typed))
print(toJson({{ ...m, "k0": m["k0"] }}))
print(toString(nested == fromJson(AnyVal, nested)))
"#,
                path = path.display()
            ));
            let _ = fs::remove_file(&path);
            let map = |prefix: &str| {
                let entries = (0..size).map(|i| (format!("{prefix}{i}"), json(i)));
                serde_json::Value::Object(entries.collect())
            };
            let (m, n) = (map("k"), map(""));
            let nested: serde_json::Value =
                serde_json::Value::Object((0..12).map(|i| (format!("o{i}"), m.clone())).collect());
            let shown = [
                m.clone(),
                n.clone(),
                serde_json::json!({ "a": m, "b": m }),
                serde_json::json!([m, m]),
                serde_json::json!({ "name": "x", "held": m, "list": [n] }),
                nested,
            ];
            let mut expected: Vec<serde_json::Value> = Vec::new();
            for value in &shown {
                for way in 0..6 {
                    // `jq` gives the list of its results.
                    expected.push(if way == 4 { serde_json::json!([value]) } else { value.clone() });
                }
            }
            expected.push(serde_json::json!(true));
            expected.push(serde_json::Value::Array((0..size).map(json).collect()));
            expected.push(m.clone());
            expected.push(m.clone());
            expected.push(serde_json::json!(true));
            let lines: Vec<&String> = out.iter().filter(|line| !line.is_empty()).collect();
            assert_eq!(lines.len(), expected.len(), "{ty} x {size}: {lines:?}");
            for (at, (line, want)) in lines.iter().zip(&expected).enumerate() {
                let got: serde_json::Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("{ty} x {size} line {at}: {e}: {line}"));
                assert!(got == *want, "{ty} x {size}, line {at}: {line}");
            }
        }
    }
}

/// A value looked up in a map of one value type keeps its own value while the same lookup runs
/// again: carried round a loop, chosen by a branch, taken into the next tail call, or read by an
/// inlined callback.
#[test]
fn test_a_looked_up_value_outlives_the_next_lookup_at_the_same_site() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map, reduce } from "std/iter"
type Row = { String: Int32 }
val numbers: { String: Int32 | Null } = {}
val rows: { String: Row } = {}
range(0, 6).for(i =>
  numbers["k${toString(i)}"] = i
  rows["k${toString(i)}"] = { "v": i }
)

val carried = (): Null =>
  var cur: Int32 | Null = numbers["k0"]
  var row: Row | Null = rows["k0"]
  var out = ""
  range(1, 6).for(i =>
    val next = numbers["k${toString(i)}"]
    val nextRow = rows["k${toString(i)}"]
    out = "${out} ${toString(cur)}${toString(row)}${toString(next)}"
    cur = next
    row = nextRow
  )
  print(out)

val branched = (): Null =>
  var best: Int32 | Null = null
  var bestRow: Row | Null = null
  range(0, 6).for(i =>
    val cur = numbers["k${toString(i)}"]
    val curRow = rows["k${toString(i)}"]
    if i == 1 || i == 3 then
      best = cur
      bestRow = curRow
  )
  print("${toString(best)} ${toString(bestRow)}")

val walk = (i: Int32, prev: Int32 | Null, prevRow: Row | Null, out: String): String =>
  if i == 6 then
    return out
  val cur = numbers["k${toString(i)}"]
  val curRow = rows["k${toString(i)}"]
  return walk(i + 1, cur, curRow, "${out} ${toString(prev)}${toString(prevRow)}")

val inlined = (): Null =>
  val found = range(0, 6).map(i => numbers["k${toString(i)}"])
  val foundRows = range(0, 6).map(i => rows["k${toString(i)}"])
  print(toString(found))
  print(toString(foundRows))
  val last = range(0, 6).reduce("", (acc, i) => "${acc}${toString(numbers["k${toString(i)}"])}")
  print(last)

carried()
branched()
print(walk(0, null, null, ""))
inlined()
"#);
    let row = |i: usize| format!("{{\"v\": {i}}}");
    assert_eq!(
        out,
        vec![
            (1..6).map(|i| format!(" {}{}{i}", i - 1, row(i - 1))).collect::<String>(),
            format!("3 {}", row(3)),
            std::iter::once(" nullnull".to_string()).chain((0..5).map(|i| format!(" {i}{}", row(i)))).collect::<String>(),
            "[0, 1, 2, 3, 4, 5]".to_string(),
            format!("[{}]", (0..6).map(row).collect::<Vec<_>>().join(", ")),
            "012345".to_string(),
        ]
    );
}

/// `omit` on a map that dies at the call removes the keys in it. Everything here prints what copying
/// the map would: aliases, values read out before, keys removed while the map is walked, and order
/// kept through removals from both ends and the middle.
#[test]
fn test_omit_removes_in_place_only_what_nothing_else_can_see() {
    let src = r#"import { print } from "std/io"
import { range, for, reduce } from "std/iter"
import { keys, omit, entries } from "std/object"
import { length, push } from "std/array"

type R = { "n": Int32 }
type C = { "m": { String: Int32 }, "hits": Int32 }

val make = (n: Int32): { String: Int32 } =>
  val m: { String: Int32 } = {}
  range(0, n).for(i => m["k${i}"] = i)
  return m

var a = make(20)
range(0, 7).for(i => a = a.omit(["k${i * 2}"]))
a = a.omit(a.keys().reduce([], (acc: String[], k) => if k == "k19" || k == "k1" then [...acc, k] else acc))
a["z"] = 1
print("${a}")

val c: C = { "m": make(5), "hits": 0 }
c["m"] = c["m"].omit(["k0"])
c["m"]["new"] = 9
print("${c}")

var s: C = { "m": make(5), "hits": 0 }
range(0, 3).for(i => s = { ...s, "m": s["m"].omit(["k${i}"]) })
print("${s}")

val folded = range(0, 3).reduce(make(6), (m: { String: Int32 }, i) => m.omit(["k${i}"]))
print("${folded}")

val drain = (m: { String: Int32 }, i: Int32): { String: Int32 } =>
  if i == 3 then return m
  return drain(m.omit(["k${i}"]), i + 1)
val start = make(5)
print("${drain(start, 0)} ${start}")

val records = (): Null =>
  var m: { String: R } = {}
  range(0, 5).for(i => m["k${i}"] = { "n": i })
  val old = m["k0"]
  val alias = m
  m = m.omit(["k0"])
  if old != null then print("${old["n"]} ${m} ${alias}")
  val held = m["k1"]
  m = m.omit(["k1"])
  if held != null then print("${held["n"]} ${m}")
records()

val strings = (): Null =>
  var m: { String: String } = {}
  range(0, 5).for(i => m["k${i}"] = "v${i}")
  val old = m["k0"]
  m = m.omit(["k0", "nothing", "k0"])
  print("${old} ${m} ${m["k3"]}")
  var xs: { String: Int32[] } = { "a": [1], "b": [2] }
  val kept = xs["a"]
  xs = xs.omit(["a"])
  print("${kept} ${xs}")
strings()

val walks = (): Null =>
  var m = make(4)
  var seen = ""
  m.keys().for(k =>
    m = m.omit([k])
    seen = "${seen} ${k}:${length(m.keys())}")
  print(seen)
  m = make(4)
  seen = ""
  m.entries(([k, v]) =>
    m = m.omit([k])
    seen = "${seen} ${k}=${v}:${length(m.keys())}")
  print(seen)
  val h: C = { "m": make(4), "hits": 0 }
  seen = ""
  h["m"].keys().for(k =>
    h["m"] = h["m"].omit([k, "k3"])
    seen = "${seen} ${k}:${length(h["m"].keys())}")
  print(seen)
walks()

val churn = (): Null =>
  var m: { String: Int32 } = {}
  var total = 0
  range(0, 5000).for(i =>
    m["k${i}"] = i
    if length(m.keys()) > 50 then m = m.omit([m.keys()[0]])
    if i % 7 == 0 then
      val k = "k${i - 20}"
      val v = m[k]
      if v != null then
        m = m.omit([k])
        m[k] = v
    if i % 11 == 0 then m = m.omit(["k${i - 30}", "k${i}"])
  )
  val ks = m.keys()
  ks.for(k => total = total + (m[k] ?? 0))
  print("${length(ks)} ${total} ${ks[0]} ${ks[length(ks) - 1]}")
churn()
"#;
    let expected = [
        r#"{"k3": 3, "k5": 5, "k7": 7, "k9": 9, "k11": 11, "k13": 13, "k14": 14, "k15": 15, "k16": 16, "k17": 17, "k18": 18, "z": 1}"#,
        r#"{"m": {"k1": 1, "k2": 2, "k3": 3, "k4": 4, "new": 9}, "hits": 0}"#,
        r#"{"m": {"k3": 3, "k4": 4}, "hits": 0}"#,
        r#"{"k3": 3, "k4": 4, "k5": 5}"#,
        r#"{"k3": 3, "k4": 4} {"k0": 0, "k1": 1, "k2": 2, "k3": 3, "k4": 4}"#,
        r#"0 {"k1": {"n": 1}, "k2": {"n": 2}, "k3": {"n": 3}, "k4": {"n": 4}} {"k0": {"n": 0}, "k1": {"n": 1}, "k2": {"n": 2}, "k3": {"n": 3}, "k4": {"n": 4}}"#,
        r#"1 {"k2": {"n": 2}, "k3": {"n": 3}, "k4": {"n": 4}}"#,
        r#"v0 {"k1": "v1", "k2": "v2", "k3": "v3", "k4": "v4"} v3"#,
        r#"[1] {"b": [2]}"#,
        r#" k0:3 k1:2 k2:1 k3:0"#,
        r#" k0=0:3 k1=1:2 k2=2:1 k3=3:0"#,
        r#" k0:2 k1:1 k2:0 k3:0"#,
        r#"50 248546 k4946 k4999"#,
    ];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
}

/// Maps reached through a frozen list, a top-level `val`, a literal, a captured `var`, another
/// thread's result, with more keys than are compared one by one.
#[test]
fn test_omit_keeps_frozen_shared_constant_and_captured_maps() {
    let src = r#"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { omit, keys } from "std/object"
import { length } from "std/array"
import { async, await, frozen } from "std/async"

val make = (): { String: Int32 | Null } => { "a": 1, "b": null, "c": 3 }

val constant = make()
var x = constant
x = x.omit(["a"])
print("${x} ${constant}")

val cold: { String: Int32 }[] = frozen([{ "a": 1, "b": 2 }])
val thaw = (): Null =>
  var m = cold[0]
  m = m.omit(["a"])
  print("${m} ${cold[0]}")
thaw()

val literal = (): Null =>
  range(0, 2).for(i =>
    var m: { String: Int32 } = { "a": 1, "b": 2 }
    m = m.omit(["b"])
    m["n"] = i
    print(m))
literal()

val captured = (): Null =>
  var m = make()
  val read = (): String => "${m}"
  m = m.omit(["a"])
  print(read())
captured()

val got = await(async(() => make()))
var there = if got is { String: Int32 | Null } then got else make()
val before = there
there = there.omit(["c"])
print("${there} ${before}")

val many = (): Null =>
  var m: { String: String } = {}
  range(0, 30).for(i => m["k${i}"] = "v${i}")
  val names = range(0, 30).map(i => "k${i}")
  val old = m
  m = m.omit(names.filter(n => n != "k7" && n != "k29"))
  m = m.omit([])
  print("${m} ${length(old.keys())}")
  m = m.omit(m.keys())
  m["again"] = "yes"
  print("${m} ${m.keys()[0]}")
many()
"#;
    let src = src.replace("range, for, map }", "range, for, map, filter }");
    let expected = [
        r#"{"b": null, "c": 3} {"a": 1, "b": null, "c": 3}"#,
        r#"{"b": 2} {"a": 1, "b": 2}"#,
        r#"{"a": 1, "n": 0}"#,
        r#"{"a": 1, "n": 1}"#,
        r#"{"b": null, "c": 3}"#,
        r#"{"a": 1, "b": null} {"a": 1, "b": null, "c": 3}"#,
        r#"{"k7": "v7", "k29": "v29"} 30"#,
        r#"{"again": "yes"} again"#,
    ];
    assert_eq!(run(&src), expected);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, expected);
    }
}

/// An eviction loop: the first key is read without listing the keys, and removing it allocates no map.
#[test]
fn test_omit_of_the_first_key_allocates_nothing_that_grows_with_the_map() {
    let src = r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { omit, keys } from "std/object"

var m: { String: Int32 } = {}
range(0, 200).for(i => m["k${i}"] = i)
range(200, 3200).for(i =>
  m = m.omit([m.keys()[0]])
  m["k${i}"] = i)
print("${m.keys()[0]} ${m.keys()[199]}")
"#;
    assert_eq!(run(src), vec!["k3000 k3199"]);
    assert!(build_ir(src).contains("@lin_map_key_at("), "the keys are listed");
    let Some((live, total)) = leak_counts_with_leak_runtime_env(src, "omit_front", &[]) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
        return;
    };
    let big = src.replace("3200", "30200");
    let (live_big, total_big) = leak_counts_with_leak_runtime_env(&big, "omit_front_big", &[]).unwrap();
    assert_eq!(live, live_big, "maps or keys leaked");
    // A key per step: the list of one key written out for `omit` is not built.
    assert!(total_big < total + 27_000 * 2, "an allocation besides the key per step: {total} -> {total_big}");
}

/// The length of `keys(m)`, `values(m)` and `entries(m)` is the map's, and no list is made for it.
#[test]
fn test_length_of_a_map_listing_makes_no_list() {
    let src = r#"import { print } from "std/io"
import { range, for, length } from "std/iter"
import { keys, values, entries } from "std/object"

type R = { "n": Int32 }
val m: { String: R } = {}
print("${m.keys().length()} ${length(values(m))} ${m.entries().length()}")
range(0, 5).for(i => m["k${i}"] = { "n": i })
val before = m.keys()
m["late"] = { "n": 9 }
print("${before.length()} ${m.keys().length()} ${length(values(m))} ${m.entries().length()}")
val u: { Int32: (Int32 | String | Null) } = { 1: null, 2: "b" }
print("${u.keys().length()} ${u.values().length()} ${u.entries().length()}")
val make = (): { String: String[] } => { "x": ["y"] }
print("${make().keys().length()} ${make().values().length()} ${make().entries().length()}")
var total = 0
range(0, 2000).for(i => total = total + m.keys().length() + m.values().length() + m.entries().length())
print("${total}")
"#;
    let expected = ["0 0 0", "5 6 6 6", "2 2 2", "1 1 1", "36000"];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
    let Some((live, total)) = leak_counts_with_leak_runtime_env(src, "map_list_length", &[]) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
        return;
    };
    assert!(total < 200, "a list per length: {total} allocations");
    assert!(live < 40, "{live} allocations live");
}

const WALK_WHILE_WRITING_ITSELF: &str = r#"
import { print } from "std/io"
import { for } from "std/iter"
import { values, entries } from "std/object"
import { push } from "std/array"

type M = { String: Int32 }
type Holder = { "inner": M }

val make = (): M => { "a": 1, "b": 2 }
val same = (m: M): M => m

val secondName = (): Int32[] =>
  val out = make()
  val m = out
  val seen: Int32[] = []
  m.values().for(v =>
    out["b"] = v + 10
    seen.push(v))
  return seen

val recordField = (): Int32[] =>
  val out = make()
  val holder: Holder = { "inner": out }
  val seen: Int32[] = []
  holder["inner"].values().for(v =>
    out["b"] = v + 10
    seen.push(v))
  return seen

val capturedVar = (): Int32[] =>
  val out = make()
  var m: M = {}
  val take = () =>
    m = out
    return null
  take()
  val seen: Int32[] = []
  m.values().for(v =>
    out["b"] = v + 10
    seen.push(v))
  return seen

val returnedArgument = (): Int32[] =>
  val out = make()
  val m = same(out)
  val seen: Int32[] = []
  m.values().for(v =>
    out["b"] = v + 10
    seen.push(v))
  return seen

val walkedItself = (): Int32[] =>
  val out = make()
  val seen: Int32[] = []
  out.values().for(v =>
    out["b"] = v + 10
    seen.push(v))
  return seen

val inAList = (): Int32[] =>
  val out = make()
  val all: M[] = [out]
  val seen: Int32[] = []
  all[0].values().for(v =>
    out["b"] = v + 10
    seen.push(v))
  return seen

val parameter = (m: M, out: M): Int32[] =>
  val seen: Int32[] = []
  m.values().for(v =>
    out["b"] = v + 10
    seen.push(v))
  return seen

val passed = (): Int32[] =>
  val out = make()
  return parameter(out, out)

val throughAnyVal = (): Int32[] =>
  val out = make()
  val box: AnyVal = out
  val seen: Int32[] = []
  if box is M then
    box.values().for(v =>
      out["b"] = v + 10
      seen.push(v))
  return seen

val entriesOfItself = (): Int32[] =>
  val out = make()
  val m = out
  val seen: Int32[] = []
  m.entries().for(e =>
    out["b"] = e[1] + 10
    seen.push(e[1]))
  return seen

print("${secondName()}")
print("${recordField()}")
print("${capturedVar()}")
print("${returnedArgument()}")
print("${walkedItself()}")
print("${inAList()}")
print("${passed()}")
print("${throughAnyVal()}")
print("${entriesOfItself()}")
"#;

// A walk over a map that a callback writes, under whatever name, sees what the list made before the
// loop held.
#[test]
fn test_map_walk_is_refused_when_the_written_map_is_the_walked_one() {
    assert_eq!(run(WALK_WHILE_WRITING_ITSELF), vec!["[1, 2]"; 9]);
}

#[test]
fn test_map_walk_while_filling_a_new_map_builds_no_key_list() {
    let source = r#"
import { print } from "std/io"
import { for } from "std/iter"
import { keys, values, entries } from "std/object"
import { toString } from "std/string"

type M = { String: String }

val empty = (): M => {}

val literal = (m: M): M =>
  val out: M = {}
  m.keys().for(k => out[k] = m[k] ?? "")
  return out

val returned = (m: M): M =>
  val out = empty()
  m.values().for(v => out[v] = v)
  return out

val reassigned = (m: M): M =>
  var out: M = {}
  out = {}
  m.entries().for(e => out[e[1]] = e[0])
  return out

val source: M = { "a": "1", "b": "2" }
print("${literal(source)} ${returned(source)} ${reassigned(source)}")
"#;
    assert_eq!(run(source), vec![r#"{"a": "1", "b": "2"} {"1": "1", "2": "2"} {"1": "a", "2": "b"}"#]);
    let ir = build_ir(source);
    for name in ["literal", "returned", "reassigned"] {
        let body = ir_function(&ir, name);
        for list in ["keys$", "values$", "entries$"] {
            assert!(!body.contains(list), "`{name}` builds a list with {list}");
        }
    }
}

/// `omit` of a list of one key builds no list, and takes a key that the removal itself frees.
#[test]
fn test_omit_of_one_written_key() {
    let src = r#"import { print } from "std/io"
import { range, for, length } from "std/iter"
import { omit, keys } from "std/object"

val make = (): { String: String } =>
  var m: { String: String } = {}
  range(0, 100).for(i => m["k${i}"] = "k${i + 1}")
  return m

var m = make()
val first = m["k4"]
m = m.omit([m["k4"] ?? ""])
m = m.omit(["k0"])
m = m.omit([first ?? ""])
m = m.omit(["absent"])
print("${m.keys().length()} ${first} ${m["k5"]} ${m["k4"]}")
range(0, 100).for(i =>
  if i % 3 == 0 then m = m.omit([m["k${i}"] ?? "k${i}"]))
print("${m.keys()[0]} ${m.keys()[1]} ${m.keys().length()}")
val kept = make()
val less = kept.omit(["k0"])
print("${kept.keys().length()} ${less.keys().length()} ${less.keys()[0]}")
"#;
    let expected = ["98 k5 null k5", "k1 k2 66", "100 99 k1"];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
    let ir = build_ir(src);
    assert!(ir.contains("@lin_map_omit_key("), "a list of one key is built");
}

#[test]
fn test_flag_stores_into_string_and_integer_keyed_maps() {
    let out = run(r#"import { print } from "std/io"
import { range, for, filter } from "std/iter"
import { length } from "std/array"
import { keys } from "std/object"
val main = () =>
  var seen: { String: Boolean } = {}
  var odd: { Int32: Boolean } = {}
  range(0, 100).for(i =>
    seen["k${i % 10}"] = i % 2 == 0
    odd[i % 7] = true
  )
  odd[3] = false
  seen["k0"] = false
  print("${seen.keys().filter(k => seen[k] == true).length()} ${seen.keys().length()} ${odd[3]} ${odd[4]} ${odd[9]}")

main()
"#);
    assert_eq!(out, vec!["4 10 false true null"]);
}

#[test]
fn test_overwrite_counted_map_value() {
    let out = run(r#"
import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push } from "std/array"
import { keys } from "std/object"

type Row = { "n": Int32, "tags": String[] }

var rows: { String: Row } = {}
var names: { Int32: String } = {}
var lists: { String: Int32[] } = {}
var nested: { Int32: { String: Int32 } } = {}

val key = "k"
rows[key] = { "n": 1, "tags": ["a"] }
val first = rows[key]
rows[key] = { "n": 2, "tags": ["b"] }
val second = rows[key]
if second != null then rows[key] = second
print("${first} ${rows[key]}")

names[7] = "seven ${1}"
val name = names[7]
names[7] = "seven ${2}"
val again = names[7] ?? ""
names[7] = again
print("${name} ${names[7]}")

lists["a"] = [1]
val list = lists["a"] ?? []
lists["a"] = list
list.push(2)
print("${lists["a"]}")
lists["a"] = [3]
print("${lists["a"]} ${list}")

nested[1] = { "x": 1 }
nested[1] = { "y": 2 }
print("${nested}")

var held: { String: AnyVal } = {}
held["self"] = { "v": 1 }
held["self"] = held
held["self"] = { "v": 2 }
print("${held}")

range(0, 3).for(i => rows[key] = { "n": i, "tags": ["t${i}"] })
rows.keys().for(k =>
  val v = rows[k]
  if v != null then
    rows[k] = { "n": v["n"] + 1, "tags": v["tags"] }
    print("${v} ${rows[k]}")
)
"#);
    assert_eq!(out, vec![
        r#"{"n": 1, "tags": ["a"]} {"n": 2, "tags": ["b"]}"#,
        "seven 1 seven 2",
        "[1, 2]",
        "[3] [1, 2]",
        r#"{"1": {"y": 2}}"#,
        r#"{"self": {"v": 2}}"#,
        r#"{"n": 2, "tags": ["t2"]} {"n": 3, "tags": ["t2"]}"#,
    ]);
}

#[test]
fn test_overwrite_counted_map_value_releases_the_old_one() {
    assert_no_per_call_leak(
        |n| format!(
            r#"
import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"

type Row = {{ "tags": String[] }}
var rows: {{ String: Row }} = {{}}
var names: {{ Int32: String }} = {{}}
range(0, {n}).for(i =>
  val key = "k${{i % 3}}"
  rows[key] = {{ "tags": ["t${{i}}"] }}
  rows[key] = rows[key] ?? {{ "tags": [] }}
  names[i % 3] = "name ${{i}}"
  names[i % 3] = names[i % 3] ?? ""
)
print("ok")
"#
        ),
        "map_overwrite",
    );
}

// A `{ Int32: Int32 }` map has its own layout (8-byte slots, 4-byte order entries): keys at the extremes,
// growth, fused updates, order, and every way a whole map is read, copied or sent.
#[test]
fn test_int32_to_int32_map_behaves_as_any_int_map() {
    let src = r##"import { print } from "std/io"
import { range, for, map, filter, reduce } from "std/iter"
import { keys, values, entries } from "std/object"
import { toString } from "std/string"
import { toJson } from "std/json"
import { async, await, shared, get, withLock, frozen } from "std/async"

type Holder = { "m": { Int32: Int32 } }

val dyn = (x: AnyVal): String => "${toString(x)} ${toJson(x)}"
val bump = <K>(m: { K: Int32 }, k: K): Null => m[k] = (m[k] ?? 0) + 1
val total = (m: { Int32: Int32 }): Int32 => keys(m).reduce(0, (s, k) => s + (m[k] ?? 0) % 100)

var m: { Int32: Int32 } = { [-2147483648]: 2147483647, [2147483647]: -2147483648, [0]: -1 }
range(1, 9).for(i => m[i * 65536] = i)
print(toString(m))
range(0, 3000).for(i => m[i % 700] = (m[i % 700] ?? 100) + 1)
print(toString(total(m)))
print("${m[-2147483648] ?? 0} ${m[2147483647] ?? 0} ${m[699] ?? 0} ${m[700] ?? -7} ${m[-1] ?? -7}")
entries(m).for(([k, v]) =>
  if k % 100 == 0 then m[k % 1000 + 1000] = v % 1000
)
bump(m, -5)
bump(m, -5)
print(toString(total(m)))
var small: { Int32: Int32 } = {}
range(0, 8).for(i => small[7 - i] = i)
print(toString(keys(small)))
print(toString(values(small)))
print(dyn(small))
print(toString(entries(small).filter(([k, v]) => v % 2 == 0).map(([k, v]) => k)))
val copy: { Int32: Int32 } = { ...small }
print(toString(copy == small))
copy[100] = 1
print(toString(copy == small))
val h: Holder = { "m": small }
h["m"][50] = 5
print(toString(h))
val threaded = (source: { Int32: Int32 }): Null =>
  val sent = { ...source }
  val task = async(() =>
    var mine: { Int32: Int32 } = { ...sent }
    mine[100] = (mine[100] ?? 0) + 1
    return mine
  )
  val got = await(task)
  if got is Error then print("error") else print(toString(got))
threaded(copy)
val cell = shared({ ...small })
withLock(cell, x => bump(x, 3))
print(toString(get(cell)))
val cold = frozen({ ...small })
print(toString(cold))
print(toString(cold[3] ?? -1))
var thawed: { Int32: Int32 } = { ...cold }
thawed[3] = (thawed[3] ?? 0) + 1
print(toString(thawed))
"##;
    let expected = vec![
        r##"{"-2147483648": 2147483647, "2147483647": -2147483648, "0": -1, "65536": 1, "131072": 2, "196608": 3, "262144": 4, "327680": 5, "393216": 6, "458752": 7, "524288": 8}"##,
        r##"3034"##,
        r##"2147483647 -2147483648 104 -7 -7"##,
        r##"3065"##,
        r##"[7, 6, 5, 4, 3, 2, 1, 0]"##,
        r##"[0, 1, 2, 3, 4, 5, 6, 7]"##,
        r##"{"7": 0, "6": 1, "5": 2, "4": 3, "3": 4, "2": 5, "1": 6, "0": 7} {"7":0,"6":1,"5":2,"4":3,"3":4,"2":5,"1":6,"0":7}"##,
        r##"[7, 5, 3, 1]"##,
        r##"true"##,
        r##"false"##,
        r##"{"m": {"7": 0, "6": 1, "5": 2, "4": 3, "3": 4, "2": 5, "1": 6, "0": 7, "50": 5}}"##,
        r##"{"7": 0, "6": 1, "5": 2, "4": 3, "3": 4, "2": 5, "1": 6, "0": 7, "100": 2}"##,
        r##"{"7": 0, "6": 1, "5": 2, "4": 3, "3": 5, "2": 5, "1": 6, "0": 7, "50": 5}"##,
        r##"{"7": 0, "6": 1, "5": 2, "4": 3, "3": 4, "2": 5, "1": 6, "0": 7, "50": 5}"##,
        r##"4"##,
        r##"{"7": 0, "6": 1, "5": 2, "4": 3, "3": 5, "2": 5, "1": 6, "0": 7, "50": 5}"##,
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// An empty map passes `is { K: V }` for either key type, since it holds no key. A map stored into afterwards takes the
// kind of the key, whichever kind it was allocated with (an `{ Int32: Int32 }` map has its own layout).
#[test]
fn test_an_empty_map_of_the_other_key_kind_takes_the_kind_of_its_first_key() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { keys } from "std/object"
import { range, for } from "std/iter"

val by_name = (m: { String: Int32 }): Null =>
  range(0, 5).for(i => m["k${i}"] = i)
  m["k3"] = (m["k3"] ?? 0) + 100
  print(toString(m))
  print(toString(keys(m)))

val by_number = (m: { Int32: Int32 }): Null =>
  range(0, 5).for(i => m[i] = i)
  m[3] = (m[3] ?? 0) + 100
  print(toString(m))
  print(toString(keys(m)))

val narrow: { Int32: Int32 } = {}
val n: AnyVal = narrow
match n
  is { String: Int32 } => by_name(n)
  else => print("not matched")
print(toString(narrow))
val dense: { UInt32: Int32 } = {}
val d: AnyVal = dense
match d
  is { String: Int32 } => by_name(d)
  else => print("not matched")

val named: { String: Int32 } = {}
val s: AnyVal = named
match s
  is { Int32: Int32 } => by_number(s)
  else => print("not matched")
print(toString(named))
"##;
    let by_name = [r#"{"k0": 0, "k1": 1, "k2": 2, "k3": 103, "k4": 4}"#, r#"["k0", "k1", "k2", "k3", "k4"]"#];
    let by_number = [r#"{"0": 0, "1": 1, "2": 2, "3": 103, "4": 4}"#, "[0, 1, 2, 3, 4]"];
    let expected = [by_name[0], by_name[1], by_name[0], by_name[0], by_name[1], by_number[0], by_number[1], by_number[0]];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// The same maps, re-keyed or not yet, through spread, `merge`, `deepClone` and a worker.
#[test]
fn test_a_re_keyed_map_is_copied_merged_and_sent_as_its_new_kind() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { keys, merge, deepClone } from "std/object"
import { range, for } from "std/iter"
import { worker, request, close } from "std/async"

val by_name = (m: { String: Int32 }): Null =>
  val spread: { String: Int32 } = { ...m }
  val cloned = m.deepClone()
  spread["s"] = 1
  cloned["c"] = 2
  m["k"] = 3
  print(toString(spread))
  print(toString(cloned))
  print(toString(m))
  val again: { String: Int32 } = { ...m, ...spread }
  print(toString(again.merge(cloned)))
  print(toString(m.deepClone() == m))

val by_number = (m: { Int32: Int32 }): Null =>
  val spread: { Int32: Int32 } = { ...m }
  val cloned = m.deepClone()
  spread[1] = 1
  cloned[2] = 2
  m[3] = 3
  print(toString(spread))
  print(toString(cloned))
  print(toString(m))
  val again: { Int32: Int32 } = { ...m, ...spread }
  again[4] = 4
  print(toString(again))
  print(toString(m.deepClone() == m))

val numbered = (): Null =>
  val narrow: { Int32: Int32 } = {}
  val a: AnyVal = narrow
  match a
    is { String: Int32 } => by_name(a)
    else => print("not matched")

val named = (): Null =>
  val strings: { String: Int32 } = {}
  val s: AnyVal = strings
  match s
    is { Int32: Int32 } => by_number(s)
    else => print("not matched")

numbered()
named()

val names = worker(
  (empty: { Int32: Int32 }): Null =>
    val a: AnyVal = empty
    match a
      is { String: Int32 } => by_name(a)
      else => print("not matched"),
  () => null
)
val none: { Int32: Int32 } = {}
val first = request(names, none)
close(names)
if first is Error then print("error")

val numbers = worker(
  (empty: { String: Int32 }): Null =>
    val a: AnyVal = empty
    match a
      is { Int32: Int32 } => by_number(a)
      else => print("not matched"),
  () => null
)
val bare: { String: Int32 } = {}
val second = request(numbers, bare)
close(numbers)
if second is Error then print("error")
"##;
    let by_name = [r#"{"s": 1}"#, r#"{"c": 2}"#, r#"{"k": 3}"#, r#"{"k": 3, "s": 1, "c": 2}"#, "true"];
    let by_number = [r#"{"1": 1}"#, r#"{"2": 2}"#, r#"{"3": 3}"#, r#"{"3": 3, "1": 1, "4": 4}"#, "true"];
    let expected = [by_name, by_number, by_name, by_number].concat();
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_a_looked_up_entry_is_reused_in_every_form_of_grouping() {
    let src = r#"import { print } from "std/io"
import { push, length } from "std/array"
import { range, for } from "std/iter"

val gm: { String: Int32[] } = {}
type H = { "idx": { Int32: Int32[] }, "n": Int32 }

val global = (k: String, i: Int32) =>
  gm[k] = gm[k] ?? []
  gm[k].push(i)

val field = (h: H, k: Int32, i: Int32) =>
  h["idx"][k] = h["idx"][k] ?? []
  h["idx"][k].push(i)

val variable = (n: Int32) =>
  var m: { Int32: Int32[] } = {}
  range(0, n).for(i =>
    val k = i % 3
    m[k] = m[k] ?? []
    m[k].push(i)
  )
  return "${m}"

val captured = (n: Int32) =>
  val m: { Int32: Int32[] } = {}
  val add = (k: Int32, i: Int32) =>
    m[k] = m[k] ?? []
    m[k].push(i)
    return null
  range(0, n).for(i => add(i % 3, i))
  return "${m}"

val nested = (n: Int32) =>
  val m: { String: { String: Int32 } } = {}
  range(0, n).for(i =>
    val k = "k${i % 3}"
    m[k] = m[k] ?? {}
    m[k]["x${i % 2}"] = i
  )
  return "${m}"

val ifNull = (n: Int32) =>
  val m: { Int32: Int32[] } = {}
  range(0, n).for(i =>
    val k = i % 4
    if m[k] == null then m[k] = []
    m[k].push(i)
  )
  return "${m}"

val bound = (n: Int32) =>
  val m: { Int32: Int32[] } = {}
  range(0, n).for(i =>
    val k = i % 4
    val xs = m[k] ?? []
    xs.push(i)
    m[k] = xs
  )
  return "${m}"

val writtenBack = (m: { Int32: Int32[] }, k: Int32) =>
  val xs = m[k]
  if xs != null then
    xs.push(9)
    m[k] = xs
  return "${m}"

val twoLevels = (n: Int32) =>
  val m: { Int32: { Int32: Int32[] } } = {}
  range(0, n).for(i =>
    val a = i % 2
    val b = i % 3
    m[a][b] = m[a][b] ?? []
    val xs = m[a][b] ?? []
    xs.push(i)
  )
  return "${m}"

val strings = (n: Int32) =>
  val m: { UInt32: String } = {}
  range(0, n).for(i =>
    val k: UInt32 = 7
    m[k] = m[k] ?? "-"
    m[k] = "${m[k] ?? ""}${i}"
  )
  return "${m}"

range(0, 7).for(i => global("g${i % 2}", i))
print("${gm}")
val h: H = { "idx": {}, "n": 0 }
range(0, 7).for(i => field(h, i % 2, i))
print("${h}")
print(variable(10))
print(captured(10))
print(nested(10))
print(ifNull(10))
print(bound(10))
print(writtenBack({ 1: [2] }, 1))
print(writtenBack({ 1: [2] }, 3))
print(twoLevels(14))
print(strings(4))
"#;
    let expected = [
        r#"{"g0": [0, 2, 4, 6], "g1": [1, 3, 5]}"#,
        r#"{"idx": {"0": [0, 2, 4, 6], "1": [1, 3, 5]}, "n": 0}"#,
        r#"{"0": [0, 3, 6, 9], "1": [1, 4, 7], "2": [2, 5, 8]}"#,
        r#"{"0": [0, 3, 6, 9], "1": [1, 4, 7], "2": [2, 5, 8]}"#,
        r#"{"k0": {"x0": 6, "x1": 9}, "k1": {"x1": 7, "x0": 4}, "k2": {"x0": 8, "x1": 5}}"#,
        r#"{"0": [0, 4, 8], "1": [1, 5, 9], "2": [2, 6], "3": [3, 7]}"#,
        r#"{"0": [0, 4, 8], "1": [1, 5, 9], "2": [2, 6], "3": [3, 7]}"#,
        r#"{"1": [2, 9]}"#,
        r#"{"1": [2]}"#,
        r#"{"0": {"0": [0, 6, 12], "2": [2, 8], "1": [4, 10]}, "1": {"1": [1, 7, 13], "0": [3, 9], "2": [5, 11]}}"#,
        r#"{"7": "-0123"}"#,
    ];
    assert_eq!(run(src), expected);
}

/// Random grouping statements, with writes through other names between the lookup and its use,
/// against the same statements run on a model.
mod reuse_model {
    use std::cell::RefCell;
    use std::fmt::Write as _;
    use std::rc::Rc;

    type List = Rc<RefCell<Vec<i32>>>;
    type Map = Rc<RefCell<Vec<(i32, List)>>>;

    pub const MAPS: [&str; 6] = ["a", "b", "c", "h[\"idx\"]", "g", "v"];
    const KEYS: [&str; 5] = ["k1", "k2", "0", "1", "kv"];

    pub struct Rng(pub u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) % n as u64) as usize
        }
    }

    #[derive(Clone, Copy)]
    pub enum Between {
        Nothing,
        Set(usize, usize),
        Call(usize, usize),
        Closure(usize),
        Rebind,
        NextKey,
        Read(usize, usize),
    }

    #[derive(Clone, Copy)]
    pub struct Stmt {
        form: usize,
        map: usize,
        key: usize,
        between: Between,
        sometimes: bool,
    }

    pub fn statement(rng: &mut Rng) -> Stmt {
        let (other, key2) = (rng.below(MAPS.len()), rng.below(KEYS.len()));
        let between = match rng.below(7) {
            0 => Between::Nothing,
            1 => Between::Set(other, key2),
            2 => Between::Call(other, key2),
            3 => Between::Closure(key2),
            4 => Between::Rebind,
            5 => Between::NextKey,
            _ => Between::Read(other, key2),
        };
        let form = rng.below(7);
        let mut key = rng.below(KEYS.len());
        // Only a `val` key is narrowed by a write under it.
        if form == 0 || form == 6 {
            key %= 2;
        }
        Stmt { form, map: rng.below(MAPS.len()), key, between, sometimes: rng.below(2) == 0 }
    }

    pub fn source(s: &Stmt, n: usize, out: &mut String) {
        let (m, k) = (MAPS[s.map], KEYS[s.key]);
        let mut between = match s.between {
            Between::Nothing => String::new(),
            Between::Set(m, k) => format!("{}[{}] = [i * 10]", MAPS[m], KEYS[k]),
            Between::Call(m, k) => format!("put({}, {}, i * 100)", MAPS[m], KEYS[k]),
            Between::Closure(k) => format!("touch({}, i)", KEYS[k]),
            Between::Rebind => "v = {}".to_string(),
            Between::NextKey => "kv = (kv + 1) % 3".to_string(),
            Between::Read(m, k) => format!("seen.push(length({}[{}] ?? []))", MAPS[m], KEYS[k]),
        };
        if !between.is_empty() {
            let guard = if s.sometimes { "if i % 2 == 0 then " } else { "" };
            between = format!("    {guard}{between}\n");
        }
        let text = match s.form {
            0 => format!("    {m}[{k}] = {m}[{k}] ?? []\n    {m}[{k}].push(i)\n"),
            1 => format!("    val x{n} = {m}[{k}] ?? []\n    x{n}.push(i)\n    {m}[{k}] = x{n}\n"),
            2 => format!("    if {m}[{k}] == null then {m}[{k}] = [i]\n    ({m}[{k}] ?? []).push(i)\n"),
            3 => format!("    {m}[{k}] = {m}[{k}] ?? []\n{between}    ({m}[{k}] ?? []).push(i)\n"),
            4 => format!("    val x{n} = {m}[{k}] ?? []\n{between}    x{n}.push(i)\n    {m}[{k}] = x{n}\n"),
            5 => format!("    val x{n} = {m}[{k}]\n{between}    if x{n} != null then {m}[{k}] = x{n}\n"),
            _ => format!("    {m}[{k}] = {m}[{k}] ?? []\n    {m}[{k}] = {m}[{k}] ?? []\n    {m}[{k}].push(i)\n"),
        };
        out.push_str(&text);
    }

    struct State {
        maps: [Map; 6],
        kv: i32,
        i: i32,
        seen: Vec<i32>,
    }

    impl State {
        fn key(&self, k: usize) -> i32 {
            match k {
                0 => self.i % 3,
                1 => (self.i + 1) % 3,
                2 => 0,
                3 => 1,
                _ => self.kv,
            }
        }
        fn get(&self, m: usize, k: i32) -> Option<List> {
            self.maps[m].borrow().iter().find(|e| e.0 == k).map(|e| e.1.clone())
        }
        fn set(&self, m: usize, k: i32, list: List) {
            let mut map = self.maps[m].borrow_mut();
            match map.iter_mut().find(|e| e.0 == k) {
                Some(e) => e.1 = list,
                None => map.push((k, list)),
            }
        }
        fn or_new(&self, m: usize, k: i32) -> List {
            self.get(m, k).unwrap_or_default()
        }
        fn push_new(&self, m: usize, k: i32, x: i32) {
            self.set(m, k, Rc::new(RefCell::new(vec![x])));
        }
        fn between(&mut self, s: &Stmt) {
            if s.sometimes && self.i % 2 != 0 {
                return;
            }
            match s.between {
                Between::Nothing => {}
                Between::Set(m, k) => self.push_new(m, self.key(k), self.i * 10),
                Between::Call(m, k) => self.push_new(m, self.key(k), self.i * 100),
                Between::Closure(k) => self.push_new(0, self.key(k), self.i),
                Between::Rebind => self.maps[5] = Map::default(),
                Between::NextKey => self.kv = (self.kv + 1) % 3,
                Between::Read(m, k) => self.seen.push(self.get(m, self.key(k)).map_or(0, |l| l.borrow().len() as i32)),
            }
        }
        fn run(&mut self, s: &Stmt) {
            let (m, i) = (s.map, self.i);
            let k = self.key(s.key);
            match s.form {
                0 | 6 => {
                    let list = self.or_new(m, k);
                    self.set(m, k, list.clone());
                    list.borrow_mut().push(i);
                }
                1 => {
                    let list = self.or_new(m, k);
                    list.borrow_mut().push(i);
                    self.set(m, k, list);
                }
                2 => {
                    if self.get(m, k).is_none() {
                        self.push_new(m, k, i);
                    }
                    self.or_new(m, k).borrow_mut().push(i);
                }
                3 => {
                    let list = self.or_new(m, k);
                    self.set(m, k, list);
                    self.between(s);
                    let k = self.key(s.key);
                    self.or_new(m, k).borrow_mut().push(i);
                }
                4 => {
                    let list = self.or_new(m, k);
                    self.between(s);
                    list.borrow_mut().push(i);
                    let k = self.key(s.key);
                    self.set(m, k, list);
                }
                _ => {
                    let list = self.get(m, k);
                    self.between(s);
                    if let Some(list) = list {
                        let k = self.key(s.key);
                        self.set(m, k, list);
                    }
                }
            }
        }
    }

    fn show(map: &Map) -> String {
        let entries: Vec<String> = map
            .borrow()
            .iter()
            .map(|(k, l)| format!("\"{k}\": {}", list(&l.borrow())))
            .collect();
        format!("{{{}}}", entries.join(", "))
    }

    fn list(items: &[i32]) -> String {
        let mut out = String::from("[");
        for (n, x) in items.iter().enumerate() {
            let _ = write!(out, "{}{x}", if n == 0 { "" } else { ", " });
        }
        out.push(']');
        out
    }

    /// What the program prints for one case.
    pub fn expected(stmts: &[Stmt]) -> String {
        let a = Map::default();
        let mut state = State {
            maps: [a.clone(), Map::default(), a, Map::default(), Map::default(), Map::default()],
            kv: 0,
            i: 0,
            seen: Vec::new(),
        };
        for i in 0..5 {
            state.i = i;
            for s in stmts {
                state.run(s);
            }
        }
        let [a, b, _, h, g, v] = &state.maps;
        format!("{} {} {} {} {} {}", show(a), show(b), show(h), show(g), show(v), list(&state.seen))
    }
}

#[test]
fn test_reused_lookups_agree_with_a_model_under_interfering_writes() {
    let mut src = String::from(
        r#"import { print } from "std/io"
import { push, length } from "std/array"
import { range, for } from "std/iter"

type H = { "idx": { Int32: Int32[] }, "n": Int32 }

val put = (m: { Int32: Int32[] }, k: Int32, x: Int32) =>
  m[k] = [x]
"#,
    );
    let mut rng = reuse_model::Rng(0x9e37_79b9_7f4a_7c15);
    let mut expected = Vec::new();
    let mut calls = String::new();
    for case in 0..120 {
        let stmts: Vec<_> = (0..1 + case % 3).map(|_| reuse_model::statement(&mut rng)).collect();
        src.push_str(&format!(
            r#"
val g{case}: {{ Int32: Int32[] }} = {{}}

val case{case} = () =>
  val a: {{ Int32: Int32[] }} = {{}}
  val b: {{ Int32: Int32[] }} = {{}}
  val c = a
  val h: H = {{ "idx": {{}}, "n": 0 }}
  val g = g{case}
  var v: {{ Int32: Int32[] }} = {{}}
  var kv = 0
  val seen: Int32[] = []
  val touch = (k: Int32, x: Int32) =>
    a[k] = [x]
    return null
  range(0, 5).for(i =>
    val k1 = i % 3
    val k2 = (i + 1) % 3
"#
        ));
        for (n, s) in stmts.iter().enumerate() {
            reuse_model::source(s, n, &mut src);
        }
        src.push_str("  )\n  return \"${a} ${b} ${h[\"idx\"]} ${g} ${v} ${seen}\"\n");
        calls.push_str(&format!("print(case{case}())\n"));
        expected.push(reuse_model::expected(&stmts));
    }
    src.push_str(&calls);
    assert_eq!(run(&src), expected);
    let mut unoptimised = lin_cmd();
    unoptimised.env("LIN_NO_OPT", "1");
    let out = Command::new(compiled_ok(unoptimised, &src)).output().expect("run the unoptimised build");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().collect::<Vec<_>>(), expected);
}

/// Lists long enough and tables large enough for the lookups' cache hints: Int32, String and UInt32
/// keys, keys that miss, records put in another order, and a table that grows while it is walked. The
/// expected values come from the keys by arithmetic, without a map.
#[test]
fn test_lookups_over_long_record_lists_into_large_maps() {
    let source = r#"import { print } from "std/io"
import { range, map, for } from "std/iter"
import { length, push, sortBy } from "std/array"
import { keys } from "std/object"
import { toInt32, toUInt32 } from "std/number"

type Customer = { "id": Int32, "name": String, "tags": Int32[] }
type Order = { "id": Int32, "customer": Int32, "key": String, "u": UInt32 }
type Joined = { "name": String, "tags": Int32[] }

val n = 600000
val m = 700000
val customers = range(0, n).map(i =>
  val c: Customer = { "id": i * 3, "name": "c${i}", "tags": [i % 7] }
  return c
)
val made = range(0, m).map(i =>
  val k = toInt32((i * 7919i64) % 650000i64)
  val o: Order = { "id": i, "customer": k * 3, "key": "c${k}", "u": toUInt32(k) }
  return o
)
val orders = made.sortBy(o => (o["id"] * 101) % 9973)

val byId: { Int32: Customer } = {}
val byName: { String: Customer } = {}
val byU: { UInt32: Customer } = {}
customers.for(c =>
  byId[c["id"]] = c
  byName[c["name"]] = c
  byU[toUInt32(c["id"] / 3)] = c
)

var want = 0i64
orders.for(o =>
  val k = o["customer"] / 3
  if k < n then want = want + k % 7 + length("c${k}")
)

var byInt = 0i64
val joined: Joined[] = []
orders.for(o =>
  val c = byId[o["customer"]]
  if c != null then
    byInt = byInt + c["tags"][0] + length(c["name"])
    joined.push({ "name": c["name"], "tags": c["tags"] })
)
var again = 0i64
joined.for(j => again = again + j["tags"][0] + length(j["name"]))
var byString = 0i64
orders.for(o =>
  val c = byName[o["key"]]
  if c != null then byString = byString + c["tags"][0] + length(c["name"])
)
var byUnsigned = 0i64
orders.for(o =>
  val c = byU[o["u"]]
  if c != null then byUnsigned = byUnsigned + c["tags"][0] + length(c["name"])
)
print("${byInt == want} ${again == want} ${byString == want} ${byUnsigned == want} ${length(joined)}")

var seen = 0
orders.for(o =>
  val c = byId[o["customer"]]
  if c == null then
    val added: Customer = { "id": o["customer"], "name": "new", "tags": [0] }
    byId[o["customer"]] = added
  else
    seen = seen + 1
)
print("${seen} ${length(byId.keys())}")
"#;
    let want = run(source);
    assert!(want[0].starts_with("true true true true "), "{want:?}");
    assert_eq!(run_no_opt(source), want, "LIN_NO_OPT");
    if let Some(out) = run_asan_case(source, true, true) {
        assert_eq!(out, want, "ASan");
    }
}

/// Removing keys from the middle of a large map leaves holes in its insertion order. Every way of
/// reading the map afterwards gives what a plain list of the entries gives.
#[test]
fn test_random_removals_keep_the_order_of_a_large_map() {
    let src = r#"import { print } from "std/io"
import { range, for, filter, map, find, reduce, every } from "std/iter"
import { keys, values, entries, omit } from "std/object"
import { length, push, at } from "std/array"
import { toString } from "std/string"
import { toJson } from "std/json"
import { async, await, frozen } from "std/async"

type E<V> = { "k": String, "v": V }

var seed = 12345i64
val random = (n: Int32): Int32 =>
  seed = (seed * 48271 + 11) % 2147483647
  return toInt32(seed % n)

val same = <V>(m: { String: V }, ref: E<V>[]): Boolean =>
  val names = m.keys()
  val held = m.values()
  val pairs = m.entries()
  val n = length(ref)
  if length(names) != n || length(held) != n || length(pairs) != n then return false
  return range(0, n).every(i =>
    val e = ref[i]
    return names[i] == e["k"] && held[i] == e["v"] && "${pairs[i]}" == "${[e["k"], e["v"]]}" && m[e["k"]] == e["v"]
  )

val check = <V>(m: { String: V }, ref: E<V>[]): Boolean =>
  if !same(m, ref) then return false
  val copy: { String: V } = { ...m }
  val built: { String: V } = {}
  ref.for(e => built[e["k"]] = e["v"])
  return same(copy, ref) && m == built && "${m}" == "${built}" && m.toJson() == built.toJson()

// `burst` removals and stores between two walks, with reads that stop early in between.
val play = <V>(size: Int32, ops: Int32, burst: Int32, make: (Int32) => V): Boolean =>
  var m: { String: V } = {}
  var ref: E<V>[] = []
  range(0, size).for(i =>
    m["key${i}"] = make(i)
    ref.push({ "k": "key${i}", "v": make(i) })
  )
  var ok = true
  range(0, ops).for(op =>
    val chosen = random(10)
    val n = length(ref)
    if chosen < 5 && n > 0 then
      val where = random(8)
      val i = if where == 0 then 0 else if where == 1 then n - 1 else if where == 2 && n > 40 then random(40) else random(n)
      val k = ref[i]["k"]
      m = m.omit([k])
      ref = ref.filter(e => e["k"] != k)
      ok = ok && m[k] == null
    else if chosen < 8 then
      val k = "key${random(size * 2)}"
      val v = make(op)
      val known = m[k] != null
      m[k] = v
      if known then
        ref = ref.map(e => if e["k"] == k then { "k": k, "v": v } else e)
      else
        ref.push({ "k": k, "v": v })
    else if n > 0 then
      val i = random(if n > 40 then 40 else n)
      val want = ref[i]["k"]
      ok = ok && m.keys()[i] == want && m.keys().find(k => k == want) == want
    if op % burst == burst - 1 then
      ok = ok && check(m, ref)
  )
  ok = ok && check(m, ref)
  val cold: { String: V }[] = frozen([{ ...m }])
  ok = ok && same(cold[0], ref)
  val held = m
  val there = await(async(() => held.keys()))
  ok = ok && there == ref.map(e => e["k"])
  // Everything goes, from the middle outwards, and the map is used again.
  val names = m.keys()
  val count = length(names)
  if count < 4000 then
    range(0, count).for(i => m = m.omit([names[(i * 7919 + count / 2) % count]]))
    m = m.omit(m.keys())
  else
    m = m.omit(names)
  m["again"] = make(1)
  return ok && m.keys() == ["again"]

type R = { "n": Int32, "s": String }
val number = (i: Int32): Int32 => i
val text = (i: Int32): String => "v${i}"
val record = (i: Int32): R => { "n": i, "s": "r${i}" }
val list = (i: Int32): Int32[] => [i, i + 1]
val union = (i: Int32): Int32 | String => if i % 2 == 0 then i else "u${i}"
val optional = (i: Int32): R | Boolean => if i % 3 == 0 then true else record(i)

print(play(1, 40, 7, number))
print(play(12, 200, 19, text))
print(play(300, 600, 101, record))
print(play(3000, 3000, 1400, number))
print(play(3000, 2500, 997, text))
print(play(2500, 2500, 1200, record))
print(play(2500, 2500, 1100, list))
print(play(2500, 2500, 1199, union))
print(play(2500, 2500, 1249, optional))
print(play(100000, 260, 250, number))
"#;
    let src = format!("import {{ toInt32 }} from \"std/number\"\n{src}");
    let expected = vec!["true"; 10];
    assert_eq!(run(&src), expected);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, expected);
    }
}
