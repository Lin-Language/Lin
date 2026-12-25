use super::*;

fn check(src: &str, expected: &[&str], tag: &str, most_live: u64) {
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
    let Some((live, _)) = leak_counts_with_leak_runtime_env(src, tag, &[]) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
        return;
    };
    assert!(live < most_live, "{live} allocations live");
}

#[test]
fn test_record_passed_to_a_reader_takes_no_reference() {
    let src = r#"import { print } from "std/io"
import { push } from "std/array"
import { range, for } from "std/iter"

type T = { "name": String, "due": Int32 }

val before = (a: T, b: T): Boolean =>
  return a["due"] < b["due"]

val earliest = (xs: T[], i: Int32, j: Int32): Boolean =>
  return before(xs[i], xs[j])

val xs: T[] = []
range(0, 4).for(i => xs.push({ "name": "n${i}", "due": 4 - i }))
var n = 0
range(0, 100).for(i => n = n + (if earliest(xs, i % 4, (i + 1) % 4) then 1 else 0))
print("${n} ${xs[0]["name"]}")
"#;
    check(src, &["25 n0"], "record_borrow_reader", 60);
    let ir = build_ir(src);
    let start = ir.match_indices("define ").map(|(at, _)| at).find(|&at| ir[at..].lines().next().is_some_and(|l| l.contains("@earliest("))).expect("earliest");
    let body = &ir[start..start + ir[start..].find("\n}").expect("end of earliest")];
    assert!(!body.contains("rcret"), "a reference is taken:\n{body}");
}

#[test]
fn test_borrowed_record_and_writes_to_its_list() {
    let src = r#"import { print } from "std/io"
import { push, pop } from "std/array"
import { range, for } from "std/iter"

type T = { "name": String, "tags": String[] }

val make = (s: String): T => { "name": s, "tags": [s] }

val name = (t: T): String => t["name"]

val replace = (xs: T[], t: T): String =>
  xs[0] = make("z${1}")
  return "${t["name"]} ${t["tags"]}"

val viaAlias = (xs: T[]): String =>
  val ys = xs
  return replace(ys, xs[0])

val call = (t: T, f: () => Null): String =>
  f()
  return t["name"]

val viaCallback = (xs: T[]): String =>
  return call(xs[0], () =>
    xs[0] = make("c${1}")
    return null
  )

val viaCaptured = (i: Int32): String =>
  var xs: T[] = [make("held${i}")]
  val drop = (): Null =>
    xs = []
    return null
  val got = call(xs[0], () => drop())
  return "${got} ${xs}"

val popped = (xs: T[]): String =>
  val t = xs[0]
  xs.pop()
  return name(t)

val same = (t: T): T => t

val kept = (xs: T[]): String =>
  val t = same(xs[0])
  xs.pop()
  return t["name"]

val hold = (t: T): () => String =>
  return () => t["name"]

val closed = (xs: T[]): String =>
  val f = hold(xs[0])
  xs.pop()
  return f()

val field = (xs: T[]): String =>
  val n = name(xs[0])
  val tags = xs[0]["tags"]
  xs[0] = make("y${1}")
  return "${n} ${tags}"

range(0, 3).for(i =>
  print(viaAlias([make("a${i}")]))
  print(viaCallback([make("b${i}")]))
  print(viaCaptured(i))
  print(popped([make("p${i}")]))
  print(kept([make("k${i}")]))
  print(closed([make("h${i}")]))
  print(field([make("f${i}")]))
)
"#;
    let mut expected = Vec::new();
    for i in 0..3 {
        expected.push(format!("a{i} [\"a{i}\"]"));
        expected.push(format!("b{i}"));
        expected.push(format!("held{i} []"));
        expected.push(format!("p{i}"));
        expected.push(format!("k{i}"));
        expected.push(format!("h{i}"));
        expected.push(format!("f{i} [\"f{i}\"]"));
    }
    let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
    check(src, &expected, "record_borrow_writes", 60);
}

#[test]
fn test_borrowed_record_of_an_inline_list_across_threads_and_faults() {
    let src = r#"import { print } from "std/io"
import { async, await, shared, withLock, get } from "std/async"
import { push } from "std/array"
import { range, for } from "std/iter"

type T = { "name": String, "due": Int32 }
type Ts = T[]

val both = (a: T, b: T): String => "${a["name"]}${b["name"]}"

val pair = (xs: T[], i: Int32): String => both(xs[0], xs[i])

val parsed: AnyVal = [{ "name": "a${1}", "due": 1 }, { "name": "b${1}", "due": 2 }]
val typed = Ts.fromJson(parsed)
val state = shared([{ "name": "s${1}", "due": 1 }])

val fromShared = (): String =>
  val xs = state.get()
  val first = pair(xs, 0)
  val writer = async(() => state.withLock(ys =>
    ys[0] = { "name": "t", "due": 2 }
    return null
  ))
  writer.await()
  return "${first} ${pair(xs, 0)}"

range(0, 3).for(_ => print(if typed is Error then "no" else pair(typed, 1)))
print(fromShared())
range(0, 20).for(i =>
  val p = async(() => pair([{ "name": "x${i}", "due": 1 }], 7))
  val r = p.await()
  if i == 0 then print(if r is Error then "failed" else r)
)
"#;
    check(src, &["a1b1", "a1b1", "a1b1", "s1s1 s1s1", "failed"], "record_borrow_threads", 150);
}
