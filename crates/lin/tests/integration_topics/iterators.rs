use super::*;

// `iter` collects what the value closure returns into its buffer. A fresh heap value of a concrete
// element type has to be retained by the buffer before the loop releases the closure's result.
const ITER: &str = r#"import { print } from "std/io"
import { iter, reduce, map, for, filter, find, while, take, some, every, concat, flatMap, range } from "std/iter"
import { length, push } from "std/array"
import { toString, lengthBytes } from "std/string"
import { keys } from "std/object"
import { async, await } from "std/async"

type R = { "id": Int32, "name": String }
type Box = { "it": Iterator<String> }

val show = <T>(it: Iterator<T>): Null =>
  it.for(x => print(toString(x)))

val values = (): Null =>
  val names = range(0, 3).map(i => "s${i}")
  print(toString(iter(() => 0, i => i < 3, i => i + 1, i => "s${i}").map(x => x)))
  print(toString(iter(() => 0, i => i < 3, i => i + 1, i => names[i]).map(x => x)))
  print(toString(iter(() => 0, i => i < 3, i => i + 1, i => [i, i + 1]).map(x => x)))
  print(toString(iter(() => 0, i => i < 3, i => i + 1, i => { "id": i, "name": "n${i}" }).map(x => x["name"])))
  print(toString(iter(() => 0, i => i < 3, i => i + 1, (i: Int32): R => { "id": i, "name": "r${i}" }).map(x => x)))
  val maps = iter(() => 0, i => i < 3, i => i + 1, (i: Int32): { String: Int32 } => { "k${i}": i })
  print(toString(maps.map(m => m.keys())))
  val fns = iter(() => 0, i => i < 3, i => i + 1, i => () => "c${i}")
  print(toString(fns.length()))
  print(toString(iter(() => 0, i => i < 4, i => i + 1, (i: Int32): String | Int32[] => if i % 2 == 0 then "u${i}" else [i]).map(x => x)))
  print(toString(iter(() => 0, i => i < 4, i => i + 1, i => if i % 2 == 0 then "o${i}" else null).map(x => x)))
  val held = "held${names.length()}"
  val heldList = [held]
  print(toString(iter(() => 0, i => i < 3, i => i + 1, i => held).map(x => x)))
  print(toString(iter(() => 0, i => i < 3, i => i + 1, i => heldList).map(x => x)))
  print(toString(iter(() => 0, i => i < 3, i => i + 1, i => "lit").map(x => x)))
  print(toString(iter(() => 0, i => i < 3, i => i + 1, i => 1.5).map(x => x)))
  print(held)
  print(toString(heldList))
  print(toString(names))

val states = (): Null =>
  show(iter(() => "a", s => s.lengthBytes() < 4, s => "${s}a", s => s))
  show(iter(() => "a", s => s.lengthBytes() < 4, s => "${s}b", s => s.lengthBytes()))
  show(iter(() => [0], s => s.length() < 4, s => [...s, s.length()], s => s))
  show(iter(() => [0], s => s.length() < 4, s => [...s, s.length()], s => s[0]))
  show(iter(() => { "n": 0, "tag": "t0" }, s => s["tag"] != "t3", s => { "n": s["n"] + 1, "tag": "t${s["n"] + 1}" }, s => s["tag"]))
  show(iter(() => { "n": 0, "tag": "t0" }, s => s["n"] < 3, s => { "n": s["n"] + 1, "tag": "t${s["n"] + 1}" }, s => s))
  var steps = 0
  val again = (s: String): Boolean =>
    steps = steps + 1
    return steps < 4
  show(iter(() => "same${steps}", again, s => s, s => s))
  val fixed = "fixed${steps}"
  steps = 0
  show(iter(() => "first${steps}", again, s => fixed, s => s))
  print(fixed)
  val start = "start${steps}"
  show(iter(() => start, s => s.lengthBytes() < 9, s => "${s}x", s => s))
  print(start)

val gen = <T>(v: T, n: Int32): Iterator<T> =>
  iter(() => 0, i => i < n, i => i + 1, i => v)

val consumers = (): Null =>
  val mk = (): Iterator<String> => iter(() => 0, i => i < 4, i => i + 1, i => "v${i}")
  mk().for(x => print(x))
  print(toString(mk().filter(x => x != "v1")))
  print(mk().reduce("", (a, x) => "${a}${x}"))
  print(toString(mk().take(2)))
  print(toString(mk().take(9)))
  print(toString(mk().find(x => x == "v2")))
  print(toString(mk().find(x => x == "zz")))
  mk().while(x =>
    print(x)
    return x != "v1"
  )
  print(toString(mk().some(x => x == "v3")))
  print(toString(mk().every(x => x != "v3")))
  print(toString(mk().concat(mk())))
  print(toString(mk().flatMap(x => [x, x])))
  val unused = mk()
  val twice = mk()
  show(twice)
  show(twice)
  val box: Box = { "it": mk() }
  print(box["it"].reduce("", (a, x) => "${a}${x}"))
  show(box["it"])
  show(gen("g${1}", 2))
  show(gen([1], 2))
  show(gen({ "id": 1, "name": "g${2}" }, 2))
  show(gen(7, 2))

val threaded = (): Null =>
  val p = async(() => iter(() => 0, i => i < 3, i => i + 1, i => "a${i}").reduce("", (a, x) => "${a}${x}"))
  print(toString(p.await()))

val faults = (): Null =>
  val inInit = async(() =>
    val xs = ["i${1}"]
    return iter(() => xs[5], s => s == "x", s => s, s => s).reduce("", (a, x) => x))
  print(toString(inInit.await() is Error))
  val inCond = async(() =>
    val xs = [true, true]
    return iter(() => "c${0}", s => xs[s.lengthBytes() - 2], s => "${s}c", s => [s]).reduce(0, (a, x) => a + 1))
  print(toString(inCond.await() is Error))
  val inNext = async(() =>
    val xs = ["n${1}"]
    return iter(() => "n${0}", s => s != "z", s => xs[s.lengthBytes()], s => "${s}!").reduce("", (a, x) => x))
  print(toString(inNext.await() is Error))
  val inValue = async(() =>
    val xs = ["p${0}", "p${1}"]
    return iter(() => 0, i => i < 5, i => i + 1, i => "${xs[i]}").reduce("", (a, x) => "${a}${x}"))
  print(toString(inValue.await() is Error))

val once = (): Null =>
  values()
  states()
  consumers()
  threaded()
  faults()

range(0, ROUNDS).for(_ => once())
"#;

const WANT: &[&str] = &[
    r#"["s0", "s1", "s2"]"#,
    r#"["s0", "s1", "s2"]"#,
    r#"[[0, 1], [1, 2], [2, 3]]"#,
    r#"["n0", "n1", "n2"]"#,
    r#"[{"id": 0, "name": "r0"}, {"id": 1, "name": "r1"}, {"id": 2, "name": "r2"}]"#,
    r#"[["k0"], ["k1"], ["k2"]]"#,
    r#"3"#,
    r#"["u0", [1], "u2", [3]]"#,
    r#"["o0", null, "o2", null]"#,
    r#"["held3", "held3", "held3"]"#,
    r#"[["held3"], ["held3"], ["held3"]]"#,
    r#"["lit", "lit", "lit"]"#,
    r#"[1.5, 1.5, 1.5]"#,
    r#"held3"#,
    r#"["held3"]"#,
    r#"["s0", "s1", "s2"]"#,
    r#"a"#,
    r#"aa"#,
    r#"aaa"#,
    r#"1"#,
    r#"2"#,
    r#"3"#,
    r#"[0]"#,
    r#"[0, 1]"#,
    r#"[0, 1, 2]"#,
    r#"0"#,
    r#"0"#,
    r#"0"#,
    r#"t0"#,
    r#"t1"#,
    r#"t2"#,
    r#"{"n": 0, "tag": "t0"}"#,
    r#"{"n": 1, "tag": "t1"}"#,
    r#"{"n": 2, "tag": "t2"}"#,
    r#"same0"#,
    r#"same0"#,
    r#"same0"#,
    r#"first0"#,
    r#"fixed4"#,
    r#"fixed4"#,
    r#"fixed4"#,
    r#"start4"#,
    r#"start4x"#,
    r#"start4xx"#,
    r#"start4"#,
    r#"v0"#,
    r#"v1"#,
    r#"v2"#,
    r#"v3"#,
    r#"["v0", "v2", "v3"]"#,
    r#"v0v1v2v3"#,
    r#"["v0", "v1"]"#,
    r#"["v0", "v1", "v2", "v3"]"#,
    r#"v2"#,
    r#"null"#,
    r#"v0"#,
    r#"v1"#,
    r#"true"#,
    r#"false"#,
    r#"["v0", "v1", "v2", "v3", "v0", "v1", "v2", "v3"]"#,
    r#"["v0", "v0", "v1", "v1", "v2", "v2", "v3", "v3"]"#,
    r#"v0"#,
    r#"v1"#,
    r#"v2"#,
    r#"v3"#,
    r#"v0"#,
    r#"v1"#,
    r#"v2"#,
    r#"v3"#,
    r#"v0v1v2v3"#,
    r#"v0"#,
    r#"v1"#,
    r#"v2"#,
    r#"v3"#,
    r#"g1"#,
    r#"g1"#,
    r#"[1]"#,
    r#"[1]"#,
    r#"{"id": 1, "name": "g2"}"#,
    r#"{"id": 1, "name": "g2"}"#,
    r#"7"#,
    r#"7"#,
    r#"a0a1a2"#,
    r#"true"#,
    r#"true"#,
    r#"true"#,
    r#"true"#,
];

fn iter_matrix(rounds: u32) -> String {
    ITER.replace("ROUNDS", &rounds.to_string())
}

#[test]
fn test_iter_collects_fresh_heap_values() {
    let src = r#"import { print } from "std/io"
import { iter, reduce } from "std/iter"
import { lengthBytes } from "std/string"
print(iter(() => 0, i => i < 3, i => i + 1, i => "s${i}").reduce(0, (a, x) => a + x.lengthBytes()))
"#;
    assert_eq!(run(src), ["6"]);
}

#[test]
fn test_iter_values_states_and_consumers() {
    assert_eq!(run_env(&iter_matrix(1), &[("LIN_VERIFY_RC", "exact"), ("LIN_VERIFY_IMMUT", "1")]), WANT);
}

#[test]
fn test_iter_values_states_and_consumers_asan() {
    if let Some(out) = run_asan_case(&iter_matrix(2), true, true) {
        assert_eq!(out, [WANT, WANT].concat());
    }
}

#[test]
fn test_iter_does_not_leak_per_call() {
    assert_no_per_call_leak(iter_matrix, "iter_matrix");
}
