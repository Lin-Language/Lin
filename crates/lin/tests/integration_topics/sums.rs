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

#[test]
fn test_sum_shared_field_same_type_at_different_offsets() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

type A = { "type": "a", "v": Int32 }
type C = { "type": "c", "w": Float64, "v": Int32 }
type S = A | C

val get = (s: S): Int32 => s["v"] + 1

val x: S = { "type": "a", "v": 41 }
val z: S = { "type": "c", "w": 1.5, "v": 99 }
print(toString(get(x)))
print(toString(get(z)))
"#);
    assert_eq!(output, vec!["42", "100"]);
}

#[test]
fn test_sum_shared_field_array_and_recursive_child() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

type P = { "type": "p", "v": Int32[] }
type Q = { "type": "q", "v": String }
type R = P | Q
val show = (r: R): String =>
  match r
    has { "v": v } => toString(v)
    else => "none"
val p: R = { "type": "p", "v": [1, 2, 3] }
val q: R = { "type": "q", "v": "hi" }
print(show(p))
print(show(q))

type L = { "k": "leaf", "v": Int32 }
type N = { "k": "node", "v": T }
type T = L | N
val inner = (t: T): String =>
  match t
    has { "v": v } => toString(v)
    else => "none"
val leaf: T = { "k": "leaf", "v": 5 }
val node: T = { "k": "node", "v": leaf }
print(inner(leaf))
print(inner(node))
"#);
    assert_eq!(output, vec!["[1, 2, 3]", "hi", "5", r#"{"k": "leaf", "v": 5}"#]);
}

#[test]
fn test_sum_shared_field_value_escapes_the_read() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { range, for } from "std/iter"

type A = { "type": "a", "v": Int32 }
type B = { "type": "b", "v": String }
type S = A | B

val direct = (s: S): Int32 | String => s["v"]
val viaVal = (s: S): Int32 | String =>
  val x = s["v"]
  x
val boxed = (s: S): { "w": Int32 | String } => { "w": s["v"] }
val capt = (s: S): () => Int32 | String =>
  val x = s["v"]
  () => x

val mk = (i: Int32): S =>
  if i % 2 == 0 then { "type": "a", "v": i } else { "type": "b", "v": "s${i}" }

val keep: (Int32 | String)[] = []
range(0, 4).for(i =>
  push(keep, direct(mk(i)))
  push(keep, viaVal(mk(i)))
  push(keep, boxed(mk(i))["w"])
  push(keep, capt(mk(i))())
)
keep.for(k => print(toString(k)))
"#;
    let expect: Vec<String> = ["0", "s1", "2", "s3"]
        .iter()
        .flat_map(|s| std::iter::repeat(s.to_string()).take(4))
        .collect();
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, asan) {
            assert_eq!(out, expect, "asan={asan}");
        }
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
