use super::*;

fn check(src: &str, expected: &[&str], tag: &str) -> Option<(u64, u64)> {
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
    let counts = leak_counts_with_leak_runtime_env(src, tag, &[]);
    if counts.is_none() {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
    }
    counts
}

#[test]
fn test_anyval_reads_make_no_box() {
    let src = r#"import { print } from "std/io"
import { range, for } from "std/iter"

val isObject = (v: AnyVal): Boolean =>
  return v["type"] == "object"

val at = (v: AnyVal, i: Int32): Int32 =>
  val x = v["list"][i]
  return if x is Int32 then 1 else 0

val doc: AnyVal = { "type": "object", "list": [1000000, 2000000] }
var total = 0
range(0, 2000).for(i => total = total + (if isObject(doc) then at(doc, i % 2) else 0))
print("${total}")
"#;
    if let Some((live, total)) = check(src, &["2000"], "anyval_reads_no_box") {
        assert!(total < 200, "a box per read: {total} allocations");
        assert!(live < 40, "{live} allocations live");
    }
}

#[test]
fn test_anyval_read_of_every_shape() {
    let src = r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type P = { "name": String, "tags": String[] }

val show = (v: AnyVal, k: String): String =>
  val x = v[k]
  return "${toString(x)}"

val nth = (v: AnyVal, i: Int32): String =>
  val x = v[i]
  return "${toString(x)}"

val name = "n${1}"
val m: AnyVal = { "name": name, "tags": ["a${1}"], "none": null, "0": "zero" }
val p: P = { "name": "p${1}", "tags": ["t${1}"] }
val r: AnyVal = p
val xs: AnyVal = ["x${1}", 2, null]
val first = (v: AnyVal): Boolean =>
  return v[0] is String && v[0] == "x1"

range(0, 3).for(_ =>
  print("${first(xs)}")
  print("${show(m, "name")} ${show(m, "tags")} ${show(m, "none")} ${show(m, "absent")} ${nth(m, 0)}")
  print("${show(r, "name")} ${show(r, "tags")} ${show(r, "absent")} ${nth(r, 0)}")
  print("${nth(xs, 0)} ${nth(xs, 1)} ${nth(xs, 2)} ${show(xs, "name")}")
  print("${show(1, "name")} ${show("s", "name")} ${show(null, "name")} ${nth(5, 0)} ${nth(null, 0)}")
)
"#;
    let lines = [
        "true",
        "n1 [\"a1\"] null null zero",
        "p1 [\"t1\"] null null",
        "x1 2 null null",
        "null null null null null",
    ];
    let expected: Vec<&str> = lines.iter().cycle().take(15).copied().collect();
    if let Some((live, _)) = check(src, &expected, "anyval_reads_shapes") {
        assert!(live < 60, "{live} allocations live");
    }
}

#[test]
fn test_anyval_read_survives_a_write_to_its_container() {
    let src = r#"import { print } from "std/io"
import { push } from "std/array"
import { range, for } from "std/iter"
import { toString } from "std/string"

val direct = (i: Int32): String =>
  val m: { String: AnyVal } = { "a": "one${i}" }
  val v: AnyVal = m
  val x = v["a"]
  m["a"] = "two${i}"
  return "${toString(x)} ${toString(v["a"])}"

val alias = (i: Int32): String =>
  val m: { String: AnyVal } = { "a": ["one${i}"] }
  val other = m
  val v: AnyVal = m
  val x = v["a"]
  other["a"] = null
  return "${toString(x)} ${toString(v["a"])}"

val callback = (v: AnyVal, change: () => Null): String =>
  val x = v["a"]
  change()
  return "${toString(x)}"

val through = (i: Int32): String =>
  val m: { String: AnyVal } = { "a": "cb${i}" }
  return callback(m, () =>
    m["a"] = 0
    return null
  )

val captured = (i: Int32): String =>
  var holder: AnyVal = { "a": "held${i}" }
  val replace = () =>
    holder = { "a": "new${i}" }
    return null
  val x = holder["a"]
  replace()
  return "${toString(x)} ${toString(holder["a"])}"

val kept = (i: Int32): String =>
  val m: { String: AnyVal } = { "a": "kept${i}" }
  val v: AnyVal = m
  val out: AnyVal[] = []
  out.push(v["a"])
  m["a"] = null
  return "${toString(out)}"

val same = (x: AnyVal): AnyVal => x

val returned = (i: Int32): AnyVal =>
  val m: { String: AnyVal } = { "a": "back${i}" }
  val v: AnyVal = m
  return same(v["a"])

range(0, 3).for(i =>
  print(direct(i))
  print(alias(i))
  print(through(i))
  print(captured(i))
  print(kept(i))
  print(toString(returned(i)))
)
"#;
    let mut expected = Vec::new();
    for i in 0..3 {
        expected.push(format!("one{i} two{i}"));
        expected.push(format!("[\"one{i}\"] null"));
        expected.push(format!("cb{i}"));
        expected.push(format!("held{i} new{i}"));
        expected.push(format!("[\"kept{i}\"]"));
        expected.push(format!("back{i}"));
    }
    let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
    if let Some((live, _)) = check(src, &expected, "anyval_reads_written") {
        assert!(live < 60, "{live} allocations live");
    }
}

#[test]
fn test_anyval_read_across_threads_and_faults() {
    let src = r#"import { print } from "std/io"
import { async, await, shared, withLock, get } from "std/async"
import { range, for } from "std/iter"
import { toString } from "std/string"

val state = shared({ "a": "first${1}" })

val read = (): String =>
  val v: AnyVal = state.get()
  val x = v["a"]
  val writer = async(() => state.withLock(m =>
    m["a"] = "second"
    return null
  ))
  writer.await()
  return "${toString(x)}"

val fails = (v: AnyVal): String =>
  val x = v["a"]
  val y = v["list"][9]
  return "${toString(x)}${toString(y)}"

print(read())
range(0, 20).for(i =>
  val p = async(() => fails({ "a": "x${i}", "list": [1] }))
  val r = p.await()
  if i == 0 then print(if r is Error then "failed" else r)
)
"#;
    if let Some((live, _)) = check(src, &["first1", "failed"], "anyval_reads_faults") {
        assert!(live < 120, "{live} allocations live");
    }
}
