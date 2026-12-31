use super::*;

/// Build `source` and return the binary's unoptimised IR.
fn lowered_ir(source: &str) -> String {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_named_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_named_{id}"));
    let ll = ws.join(format!("target/lin_test_named_{id}.ll"));
    std::fs::write(&src, source).unwrap();
    let out = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .env("LIN_BUILD_CACHE", "0")
        .env_remove("LIN_SANITIZE")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ir = std::fs::read_to_string(&ll).unwrap();
    for file in [src, bin, ll] {
        let _ = std::fs::remove_file(file);
    }
    ir
}

#[test]
fn test_named_flatmap_callbacks_leave_no_call_of_the_function() {
    let ir = lowered_ir(
        r#"
import { print } from "std/io"
import { range, map, flatMap, flatten } from "std/iter"

val pair = (i: Int32): Int32[] => [i, i + 100]

val run = (xs: Int32[]): Null =>
  var seen = 0
  val local = (i: Int32): Int32[] => [i, seen]
  print(xs.flatMap(pair))
  print(xs.flatMap(i => pair(i)))
  print(xs.map(pair).flatten())
  print(xs.flatMap(i => local(i)))

run(range(0, 3).map(i => i))
"#,
    );
    let run: Vec<&str> = ir.lines().skip_while(|l| !(l.starts_with("define") && l.contains("@run("))).take_while(|l| *l != "}").collect();
    assert!(!run.is_empty(), "no `run`:\n{ir}");
    let calls: Vec<&&str> = run.iter().filter(|l| l.contains("call ptr @pair(") || l.contains("call ptr %")).collect();
    assert!(calls.is_empty(), "{calls:#?}");
}

// Arguments once and in order, names which also belong to the caller, `var`s of the module and of the
// enclosing function, recursion and an early `return`.
#[test]
fn test_named_flatmap_callbacks_behave_as_calls() {
    let source = r#"
import { print } from "std/io"
import { range, for, map, flatMap, flatten, filter } from "std/iter"
import { push, length } from "std/array"

type P = { "id": Int32, "name": String }

var log: String[] = []
var shared = 10
val base = 100
val table = [[1, 2], [3], [4, 5, 6]]

val note = (tag: String, i: Int32): Int32 =>
  log.push("${tag}${i}")
  return i

val two = (a: Int32, b: Int32): Int32[] => [a, b, a + b]
val pair = (i: Int32): Int32[] => [i, i + base]
val indexed = (x: Int32, at: Int32): Int32[] => [x * 1000 + at]
val bumps = (i: Int32): Int32[] =>
  shared = shared + i
  return [shared, i]
val clash = (i: Int32): Int32[] =>
  val total = i + 1
  val out = total * 2
  return [total, out]
val early = (i: Int32): Int32[] =>
  if i > 1 then
    return [i]
  return [i, i]
val down = (i: Int32): Int32[] => if i == 0 then [0] else [i, ...down(i - 1)]
val shifted = (xs: Int32[], i: Int32): Int32[] => xs.map(x => x + i)
val kept = (i: Int32): Int32[] => range(0, 6).filter(x => x % (i + 2) == 0)
val words = (s: String): String[] => [s, "${s}!"]
val people = (i: Int32): P[] => [{ "id": i, "name": "n${i}" }, { "id": i + 1, "name": "m${i}" }]
val id = (p: P): Int32[] => [p["id"]]
val twice = <T>(x: T): T[] => [x, x]
val appended = (xs: Int32[], i: Int32): Int32[] => [...xs, i]

val run = (): Null =>
  val xs = range(0, 3)
  print(xs.flatMap(pair))
  print(xs.flatMap(i => pair(i)))
  print(xs.map(pair).flatten())
  print(xs.flatMap(indexed))
  print(xs.flatMap((x, at) => indexed(x, at)))
  print(xs.flatMap(i => two(note("a", i), note("b", i))))
  print(log)
  print(xs.flatMap(i => two(xs.flatMap(pair).length(), i)))
  print(xs.flatMap(i => two(i, two(i, i).flatMap(j => two(j, i)).length())))
  print(xs.flatMap(bumps))
  print(shared)
  val total = 5
  val out = "o"
  print(xs.flatMap(clash))
  print("${total} ${out}")
  print(xs.flatMap(early))
  print(xs.flatMap(down))
  print(xs.flatMap(i => shifted(table[i], i)))
  print(xs.flatMap(kept))
  print(["a", "b"].flatMap(words))
  print(xs.flatMap(people))
  print(xs.flatMap(people).flatMap(id))
  print(xs.flatMap(twice))
  print(xs.flatMap(i => twice("s${i}")))
  print(table.flatMap(row => appended(row, row.length())))
  print(xs.flatMap(i => pair(i)).flatMap(pair).filter(x => x % 2 == 0).map(x => x + 1))
  print(xs.flatMap((i): Int32[] =>
    val row = table[i]
    return row.map(x => x * i)))
  var count = 0
  val counted = (i: Int32): Int32[] =>
    count = count + 1
    return [i, count]
  print(xs.flatMap(counted))
  print(xs.flatMap(i => counted(i)))
  val plain = (i: Int32): Int32[] => [i, 7]
  print(xs.flatMap(plain))
  print(xs.flatMap(i => plain(i)))
  print(count)

run()
print(range(0, 3).flatMap(pair))
"#;
    assert_eq!(run(source).join("\n").trim_end(), r#"[0, 100, 1, 101, 2, 102]
[0, 100, 1, 101, 2, 102]
[0, 100, 1, 101, 2, 102]
[0, 1001, 2002]
[0, 1001, 2002]
[0, 0, 0, 1, 1, 2, 2, 2, 4]
["a0", "b0", "a1", "b1", "a2", "b2"]
[6, 0, 6, 6, 1, 7, 6, 2, 8]
[0, 9, 9, 1, 9, 10, 2, 9, 11]
[10, 0, 11, 1, 13, 2]
13
[1, 2, 2, 4, 3, 6]
5 o
[0, 0, 1, 1, 2]
[0, 1, 0, 2, 1, 0]
[1, 2, 4, 6, 7, 8]
[0, 2, 4, 0, 3, 0, 4]
["a", "a!", "b", "b!"]
[{"id": 0, "name": "n0"}, {"id": 1, "name": "m0"}, {"id": 1, "name": "n1"}, {"id": 2, "name": "m1"}, {"id": 2, "name": "n2"}, {"id": 3, "name": "m2"}]
[0, 1, 1, 2, 2, 3]
[0, 0, 1, 1, 2, 2]
["s0", "s0", "s1", "s1", "s2", "s2"]
[1, 2, 2, 3, 1, 4, 5, 6, 3]
[1, 101, 101, 201, 3, 103, 103, 203]
[0, 0, 3, 8, 10, 12]
[0, 1, 1, 2, 2, 3]
[0, 4, 1, 5, 2, 6]
[0, 7, 1, 7, 2, 7]
[0, 7, 1, 7, 2, 7]
6
[0, 100, 1, 101, 2, 102]"#);
}

// A block callback's steps are written to the result after its own bindings.
#[test]
fn test_flatmap_block_callbacks_whose_source_is_written_by_a_later_step() {
    let source = r#"
import { print } from "std/io"
import { range, for, map, flatMap, filter, find, take } from "std/iter"
import { push, length, slice } from "std/array"

val run = (): Null =>
  val ys = [1, 2]
  range(0, 3).flatMap(i =>
    val r = ys
    return r.filter(x => x > 0)).for(x =>
      if ys.length() < 9 then ys.push(x + 10))
  print(ys)
  print(range(0, 3).flatMap(i =>
    val r = ys
    return r.map(x =>
      if ys.length() < 12 then ys.push(x)
      return x)))
  print(ys)
  print(range(0, 2).flatMap(i =>
    val r = ys
    return r.take(3)).map(x =>
      ys.push(x)
      return x))
  print(range(0, 2).flatMap(i =>
    val r = ys
    return r.slice(i, i + 2).map(x => x + i)))
  val made = range(0, 3).flatMap(i =>
    val s = "w${i}"
    var n = i
    n = n + 1
    return ["${s}-${n}"].map(w => "${w}!${n}"))
  print(made)
  print(range(0, 4).flatMap(i =>
    val s = ["a${i}", "b${i}"]
    return s.filter(w => w != "a2")).find(w => w == "b1"))
  val recs = range(0, 3).flatMap(i =>
    val r = [{ "k": i, "v": "s${i}" }]
    return r.map(p => { ...p, "k": p["k"] + 1 }))
  print(recs)

run()
"#;
    assert_eq!(run(source).join("\n").trim_end(), r#"[1, 2, 11, 12, 11, 12, 11, 12]
[1, 2, 11, 12, 11, 12, 11, 12, 1, 2, 11, 12, 11, 12, 11, 12, 1, 2, 11, 12, 1, 2, 11, 12, 11, 12, 11, 12, 1, 2, 11, 12]
[1, 2, 11, 12, 11, 12, 11, 12, 1, 2, 11, 12]
[1, 2, 11, 1, 2, 11]
[1, 2, 3, 12]
["w0-1!1", "w1-2!2", "w2-3!3"]
b1
[{"k": 1, "v": "s0"}, {"k": 2, "v": "s1"}, {"k": 3, "v": "s2"}]"#);
}

#[test]
fn test_named_flatmap_callback_fault_keeps_its_line_and_the_earlier_writes() {
    let source = r#"
import { print } from "std/io"
import { range, for, flatMap } from "std/iter"

var seen = 0
val row = [1, 2, 3]
val pick = (i: Int32): Int32[] =>
  seen = seen + 1
  print("pick ${i}")
  val x = row[i]
  return [x, x]

range(0, 9).flatMap(pick).for(x => print(x))
"#;
    let out = std::process::Command::new(compiled_ok(lin_cmd(), source)).output().unwrap();
    assert!(!out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "pick 0\npick 1\npick 2\npick 3\n");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(":10:14: Runtime error: array index 3 out of bounds (len 3)"), "{err}");
}

#[test]
fn test_named_flatmap_callback_of_a_replaced_export_calls_the_mock() {
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_test_named_mock_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("lib.lin"),
        r#"import { flatMap } from "std/iter"

export val pair = (i: Int32): Int32[] => [i, i]
export val all = (xs: Int32[]): Int32[] => xs.flatMap(pair)
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("lib.test.lin"),
        r#"import { expect, toBe, test, suite, run } from "std/test"
import { pair, all } from "./lib"

replace pair = (i: Int32): Int32[] => [0 - i]

run(suite("mock", [
  test("a named callback calls the mock", () => [expect(all([1, 2])).toBe([-1, -2])])
]))
"#,
    )
    .unwrap();
    let out = lin_cmd().args(["test", dir.to_str().unwrap()]).output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

#[test]
fn test_named_flatmap_callbacks_do_not_leak() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"
import {{ print }} from "std/io"
import {{ range, for, map, flatMap, flatten }} from "std/iter"
import {{ length }} from "std/array"

type P = {{ "name": String }}

val words = (s: String): String[] => [s, "${{s}}!"]
val people = (i: Int32): P[] => [{{ "name": "n${{i}}" }}]
val shifted = (xs: String[], i: Int32): String[] => xs.map(x => "${{x}}${{i}}")
val once = (i: Int32): Int32 =>
  val held = ["a${{i}}", "b"]
  val prefix = "p${{i}}"
  val tagged = (k: Int32): String[] => [prefix, held[k]]
  val a = held.flatMap(words).length() + range(0, 2).flatMap(people).length()
  val b = held.map(words).flatten().length() + range(0, 2).flatMap(k => shifted(held, k)).length()
  return a + b + range(0, 2).flatMap(k => tagged(k)).length()

var total = 0
range(0, {n}).for(i => total = total + once(i))
print(total)
"#
            )
        },
        "named_flatmap",
    );
}
