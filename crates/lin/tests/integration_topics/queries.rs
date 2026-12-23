use super::*;

/// Every way of reading a `sortBy` result from the front, against the same program built without
/// the rewrite. Ties keep input order, and the key function still sees every element.
const FRONT_READERS: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, take, reduce } from "std/iter"
import { sortBy, slice, push, length } from "std/array"

type P = { "id": Int32, "x": Int32, "name": String }
val TOP = 3
val rows: P[] = range(0, 40).map(i => { "id": i, "x": (i * 7) % 5, "name": "n${i % 3}" })
var seen: Int32[] = []
val ids = (ps: P[]): String => toString(ps.map(p => p["id"]))

val bound = (n: Int32): String =>
  val s = rows.sortBy(p => p["x"])
  return "${s[0]["id"]} ${s[2]["id"]} ${ids(s.take(TOP))} ${ids(s.slice(0, 2))}"

val whole = (): Int32 =>
  val s = rows.sortBy(p => p["x"])
  return s.take(2)[0]["id"] + length(s)

val run = (n: Int32): Null =>
  print(ids(rows.sortBy(p => p["x"]).take(n)))
  print(ids(rows.sortBy(p => p["name"]).slice(0, n)))
  print(ids(rows.sortBy(p => [p["name"], "${p["x"]}"]).take(n)))
  print(toString(rows.sortBy(p => p["x"] * 1.5)[3]["id"]))
  print(toString(rows.sortBy(p => p["x"] * 100000000000i64).take(4).map(p => p["id"])))
  print(bound(n))
  print(toString(whole()))

run(0)
run(5)
run(-1)
run(39)
run(100)
val callbacks = rows.sortBy(p =>
  seen.push(p["id"])
  return p["x"]
).take(1)
print("${ids(callbacks)} ${length(seen)}")
val none: P[] = []
print(ids(none.sortBy(p => p["x"]).take(3)))
val shrinking: Int32[] = [5, 4, 3, 2, 1, 9, 8, 7, 6, 0, 11, 12]
print(toString(shrinking.sortBy(v => v).take(3)))
print(toString(rows.slice(0, 2).sortBy(p => p["x"])[7]["id"]))
"#;

/// The output of `source`, with its own file name replaced, and the number of calls emitted to the
/// runtime's partial sort.
fn run_front_readers(source: &str, env: &[(&str, &str)]) -> (String, String, usize) {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src = ws.join(format!("target/lin_queries_{id}.lin"));
    let bin = ws.join(format!("target/lin_queries_{id}"));
    let ir = ws.join(format!("target/lin_queries_{id}.ll"));
    fs::write(&src, source).unwrap();
    let compile = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .envs(env.iter().copied())
        .env("LIN_EMIT_IR", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    assert!(compile.status.success(), "compile failed: {}", String::from_utf8_lossy(&compile.stderr));
    let calls = fs::read_to_string(&ir).unwrap().lines().filter(|l| l.contains("call") && l.contains("@lin_sort_perm_first(")).count();
    let out = Command::new(&bin).output().unwrap();
    for file in [&src, &bin, &ir] {
        let _ = fs::remove_file(file);
    }
    let name = format!("lin_queries_{id}.lin");
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).replace(&name, "queries.lin");
    (text(&out.stdout), text(&out.stderr), calls)
}

#[test]
fn test_sort_then_read_front_orders_only_what_is_read() {
    let (out, err, calls) = run_front_readers(FRONT_READERS, &[]);
    let (whole_out, whole_err, whole_calls) = run_front_readers(FRONT_READERS, &[("LIN_NO_SORT_FIRST", "1")]);
    assert_eq!(out, whole_out);
    assert!(err.contains("array index 7 out of bounds (len 2)"), "{err}");
    assert!(whole_err.contains("array index 7 out of bounds (len 2)"), "{whole_err}");
    assert!(calls > 0, "sortBy was not rewritten");
    assert_eq!(whole_calls, 0);
}

/// A binding with a reader that needs the whole list keeps the full `sortBy`.
#[test]
fn test_sort_read_whole_is_not_rewritten() {
    let source = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { take } from "std/iter"
import { sortBy, length } from "std/array"

val f = (xs: Int32[]): Int32 =>
  val s = xs.sortBy(x => x)
  return s.take(1)[0] + length(s)

print(toString(f([3, 1, 2])))
"#;
    let (out, _, calls) = run_front_readers(source, &[]);
    assert_eq!(out, "4\n");
    assert_eq!(calls, 0);
}

/// Ties across the cut, every kind of count, NaN and null keys, a key function with effects or a
/// fault, and a list or its records changed between the `sortBy` and the reads.
const FRONT_READER_EDGES: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, take } from "std/iter"
import { sortBy, slice, push, length } from "std/array"
import { async, await } from "std/async"

type P = { "id": Int32, "x": Int32 }
val make = (n: Int32): P[] => range(0, n).map(i => { "id": i, "x": (i * 7) % 3 })
val ids = (ps: P[]): String => toString(ps.map(p => p["id"]))

val ties = (n: Int32): Null =>
  val rows = make(40)
  print("${n}: ${ids(rows.sortBy(p => p["x"]).take(n))} ${ids(rows.sortBy(p => p["x"]).slice(0, n))}")

ties(0)
ties(-3)
ties(1)
ties(13)
ties(14)
ties(39)
ties(40)
ties(41)
ties(2147483647)

val floats: Float64[] = [3.0, 0.0 / 0.0, -1.0, 0.0, -0.0, 0.0 / 0.0, 2.0, 1.0 / 0.0, -1.0 / 0.0]
range(0, 10).for(n => print(toString(range(0, 9).map(i => i).sortBy(i => floats[i]).take(n))))
val maybe: (Int32 | Null)[] = [3, null, 1, null, 2, 5, 4, 0, 9, 8]
range(0, 11).for(n => print(toString(maybe.sortBy(v => v).take(n))))

var calls: Int32[] = []
val effects = make(20).sortBy(p =>
  calls.push(p["id"])
  return -p["x"]
).take(2)
print("${ids(effects)} ${toString(calls)}")

val faulting = (): Int32 =>
  var seen = ""
  val none: Int32[] = []
  val first = make(20).sortBy(p =>
    print("key ${p["id"]}")
    return if p["id"] == 5 then none[0] else p["x"]
  ).take(1)
  return length(first)
val failed = await(async(faulting))
print(if failed is Error then failed["message"] else "no fault")

val changed = (): Null =>
  val rows = make(12)
  val s = rows.sortBy(p => p["x"])
  rows[0]["x"] = 100
  rows[3]["id"] = 333
  rows.push({ "id": 99, "x": -1 })
  val once = s.take(3)
  once[0]["x"] = 50
  val twice = s.take(5)
  print("${ids(once)} ${ids(twice)} ${toString(s[0])} ${toString(s[4])} ${toString(rows[0])}")
  range(0, 3).for(i => print("${s.take(2)[1]["id"]} ${s[i]["id"]}"))
  val later = () => s[2]["id"]
  print(toString(later()))

changed()
"#;

#[test]
fn test_sort_then_read_front_edges_match_the_full_sort() {
    let (out, err, calls) = run_front_readers(FRONT_READER_EDGES, &[]);
    let (whole_out, whole_err, whole_calls) = run_front_readers(FRONT_READER_EDGES, &[("LIN_NO_SORT_FIRST", "1")]);
    assert_eq!(out, whole_out);
    let fault = |stderr: &str| stderr.split("Runtime error").nth(1).map(str::to_string);
    assert_eq!(fault(&err), fault(&whole_err));
    assert!(out.contains("key 0\nkey 1\nkey 2\nkey 3\nkey 4\nkey 5\n") && !out.contains("key 6"), "{out}");
    assert!(out.contains("index 0 out of bounds"), "{out}");
    assert!(calls > 0, "sortBy was not rewritten");
    assert_eq!(whole_calls, 0);
}
