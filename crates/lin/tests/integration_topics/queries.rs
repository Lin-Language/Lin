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

/// The output of `source` (which ends in a fault) and the number of calls to `_sortByFirst` emitted.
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
    let calls = fs::read_to_string(&ir).unwrap().lines().filter(|l| l.contains("call") && l.contains("_sortByFirst")).count();
    let out = Command::new(&bin).output().unwrap();
    for file in [&src, &bin, &ir] {
        let _ = fs::remove_file(file);
    }
    (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned(), calls)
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
