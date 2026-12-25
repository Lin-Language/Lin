use super::*;

// Lists and maps extended in place (`codegen/spread_reuse.rs`): a literal, `append` or `concat` may
// change the old value only when nothing else can see it.

const HELD_ELSEWHERE_SRC: &str = r##"import { print } from "std/io"
import { range, map, reduce, for, concat } from "std/iter"
import { length, append, push } from "std/array"
import { keys } from "std/object"
import { async, await } from "std/async"

type R = { "n": Int32, "s": String }

val zero: Int32[] = []
val one: Int32[] = [1]
val empty: { String: Int32 } = {}
var shared: Int32[] = [7]

val words = ["a", "b", "a", "c", "a"]

val initialReused = (n: Int32) =>
  val init: Int32[] = [9]
  val out = range(0, n).reduce(init, (acc, i) => [...acc, i])
  print(init)
  print(out)
  val m: { String: Int32 } = { "z": 1 }
  val o = words.reduce(m, (acc, w) => { ...acc, [w]: (acc[w] ?? 0) + 1 })
  print(m)
  print(o)
  return 0

val moduleConst = () =>
  print(range(0, 3).reduce(one, (acc, i) => [...acc, i]))
  print(range(0, 3).reduce(one, (acc, i) => acc.append(i)))
  print(range(0, 3).reduce(one, (acc, i) => concat(acc, [i])))
  print(words.reduce(empty, (acc, w) => { ...acc, [w]: (acc[w] ?? 0) + 1 }))
  print(one)
  print(empty)
  return 0

val saved = () =>
  val history: Int32[][] = []
  val last = range(0, 4).reduce(zero, (acc, i) =>
    history.push(acc)
    return [...acc, i]
  )
  print(history)
  print(last)
  val held: { "v": Int32[] }[] = []
  range(0, 3).reduce(zero, (acc, i) =>
    held.push({ "v": acc })
    return acc.append(i)
  )
  print(held)
  val fs: (() => Int32)[] = []
  range(0, 3).reduce(zero, (acc, i) =>
    fs.push(() => length(acc))
    return concat(acc, [i])
  )
  print(fs.map(f => f()))
  val maps: { String: Int32 }[] = []
  words.reduce(empty, (acc, w) =>
    maps.push(acc)
    return { ...acc, [w]: 1 }
  )
  print(maps)
  return 0

val aliases = () =>
  var out: Int32[] = [1]
  val before = out
  out = [...out, 2]
  val mid = out
  out = out.append(3)
  val late = out
  out = concat(out, [4])
  print(before)
  print(mid)
  print(late)
  print(out)
  var m: { String: Int32 } = { "a": 1 }
  val mb = m
  m = { ...m, "b": 2 }
  print(mb)
  print(m)
  return 0

val selfSpread = () =>
  var out: Int32[] = [1, 2]
  out = [...out, ...out]
  out = concat(out, out)
  print(out)
  var deep: AnyVal[] = [1]
  deep = [...deep, deep]
  deep = deep.append(deep)
  print(deep)
  var m: { String: AnyVal } = { "a": 1 }
  m = { ...m, "self": m }
  m = { ...m, ...m }
  print(m)
  print(range(0, 2).reduce(deep, (acc, i) => [...acc, acc]))
  return 0

val readsOld = () =>
  var s: String[] = ["a", "b", "c", "d"]
  range(0, 6).for(i =>
    s = [...s, s[0], "x${i}", s[length(s) - 1]]
  )
  print(s)
  var t: AnyVal[] = [{ "k": "v" }, "str", [1]]
  range(0, 8).for(i =>
    t = [...t, t[0], t[1], t[2]]
  )
  print(length(t))
  print(t[length(t) - 3])
  val u = range(0, 8).reduce([["q"]], (acc, i) => [...acc, acc[0]])
  print(length(u))
  val av: { String: AnyVal } = { "a": "hello-${1}", "b": [1, 2] }
  val av2 = range(0, 40).reduce(av, (acc, i) => { ...acc, "a": i, ["k${i}"]: acc["a"], "b": acc["b"], "c": acc["b"] })
  print(av2["k0"])
  print(av2["k39"])
  print(av2["c"])
  val av3: { String: AnyVal } = { "a": "hello-${1}", "b": [1, 2] }
  val sw = range(0, 40).reduce(av3, (acc, i) => { ...acc, "a": acc["b"], "b": acc["a"] })
  print(sw)
  return 0

val order = () =>
  val m = range(0, 5).reduce(empty, (acc, i) => { ...acc, "z": i, "a": i, ["m${i}"]: i, "z": (acc["z"] ?? 0) + 1 })
  print(keys(m))
  print(m)
  return 0

val records = () =>
  val rs: R[] = []
  val out = range(0, 5).reduce(rs, (acc, i) => [...acc, { "n": i, "s": "v${i}" }])
  val out2 = range(5, 8).reduce(out, (acc, i) => acc.append({ "n": i, "s": "w${i}" }))
  out2[0]["n"] = 100
  print(rs)
  print(out)
  print(out2)
  val byName = out2.reduce({}, (acc: { String: R }, r) => { ...acc, [r["s"]]: r })
  print(byName["w6"])
  val strs = range(0, 5).reduce([""], (acc, i) => concat(acc, ["s${i}"]))
  print(strs)
  return 0

val tailArr = (n: Int32, out: Int32[]): Int32[] => if n == 0 then out else tailArr(n - 1, [...out, n])
val tailApp = (n: Int32, out: String[]): String[] => if n == 0 then out else tailApp(n - 1, out.append("t${n}"))
val tailTwo = (n: Int32, out: Int32[], keep: Int32[]): Int32 =>
  if n == 0 then return length(out) + length(keep)
  return tailTwo(n - 1, [...out, n], out)

val fault = () =>
  var out: Int32[] = [1, 2]
  val held = out
  val p = async(() => 1)
  print(await(p))
  val q = async(() =>
    var inner: Int32[] = [5]
    range(0, 10).for(i =>
      inner = [...inner, [1, 2][i]]
    )
    return length(inner)
  )
  match await(q)
    is Error => print("fault")
    else => print("no fault")
  print(held)
  return 0

val loopSelf = () =>
  var out: Int32[] = [1, 2, 3]
  out.for(x =>
    out = [...out, x]
  )
  print(out)
  var ap: Int32[] = [1, 2, 3]
  ap.for(x =>
    ap = ap.append(x)
  )
  print(ap)
  print(ap.reduce(ap, (acc, x) => [...acc, x]))
  print(ap)
  return 0

val swapInside = () =>
  var out: Int32[] = [1]
  val keep: Int32[][] = []
  val f = () =>
    keep.push(out)
    out = [100]
    return 5
  out = [...out, f()]
  print(out)
  print(keep)
  var m: { String: Int32 } = { "a": 1 }
  val kept: { String: Int32 }[] = []
  val g = () =>
    kept.push(m)
    m = { "z": 0 }
    return 5
  m = { ...m, "b": g() }
  print(m)
  print(kept)
  return 0

val params = (xs: Int32[], m: { String: Int32 }) =>
  var ys = xs
  ys = [...ys, 1]
  var n = m
  n = { ...n, "p": 1 }
  val zs = range(0, 3).reduce(xs, (acc, i) => [...acc, i])
  print(xs)
  print(ys)
  print(zs)
  print(m)
  print(n)
  return 0

val fields = () =>
  val box = { "items": [1, 2], "tags": { "a": 1 } }
  val items = box["items"]
  box["items"] = [...box["items"], 3]
  val again = box["items"]
  box["items"] = box["items"].append(4)
  box["items"] = [...box["items"], 5]
  print(items)
  print(again)
  print(box)
  return 0

initialReused(3)
moduleConst()
saved()
aliases()
selfSpread()
readsOld()
order()
records()
print(tailArr(5, one))
print(one)
print(tailApp(5, []))
print(tailTwo(5, one, one))
fault()
loopSelf()
swapInside()
val base = [1, 2]
val bm: { String: Int32 } = { "q": 1 }
params(base, bm)
print(base)
shared = [...shared, 8]
shared = shared.append(9)
print(shared)
"##;

const HELD_ELSEWHERE_OUT: &[&str] = &[
    r##"[9]"##,
    r##"[9, 0, 1, 2]"##,
    r##"{"z": 1}"##,
    r##"{"z": 1, "a": 3, "b": 1, "c": 1}"##,
    r##"[1, 0, 1, 2]"##,
    r##"[1, 0, 1, 2]"##,
    r##"[1, 0, 1, 2]"##,
    r##"{"a": 3, "b": 1, "c": 1}"##,
    r##"[1]"##,
    r##"{}"##,
    r##"[[], [0], [0, 1], [0, 1, 2]]"##,
    r##"[0, 1, 2, 3]"##,
    r##"[{"v": []}, {"v": [0]}, {"v": [0, 1]}]"##,
    r##"[0, 1, 2]"##,
    r##"[{}, {"a": 1}, {"a": 1, "b": 1}, {"a": 1, "b": 1}, {"a": 1, "b": 1, "c": 1}]"##,
    r##"[1]"##,
    r##"[1, 2]"##,
    r##"[1, 2, 3]"##,
    r##"[1, 2, 3, 4]"##,
    r##"{"a": 1}"##,
    r##"{"a": 1, "b": 2}"##,
    r##"[1, 2, 1, 2, 1, 2, 1, 2]"##,
    r##"[1, [1], [1, [1]]]"##,
    r##"{"a": 1, "self": {"a": 1}}"##,
    r##"[1, [1], [1, [1]], [1, [1], [1, [1]]], [1, [1], [1, [1]], [1, [1], [1, [1]]]]]"##,
    r##"["a", "b", "c", "d", "a", "x0", "d", "a", "x1", "d", "a", "x2", "d", "a", "x3", "d", "a", "x4", "d", "a", "x5", "d"]"##,
    r##"27"##,
    r##"{"k": "v"}"##,
    r##"9"##,
    r##"hello-1"##,
    r##"38"##,
    r##"[1, 2]"##,
    r##"{"a": "hello-1", "b": [1, 2]}"##,
    r##"["z", "a", "m0", "m1", "m2", "m3", "m4"]"##,
    r##"{"z": 5, "a": 4, "m0": 0, "m1": 1, "m2": 2, "m3": 3, "m4": 4}"##,
    r##"[]"##,
    r##"[{"n": 100, "s": "v0"}, {"n": 1, "s": "v1"}, {"n": 2, "s": "v2"}, {"n": 3, "s": "v3"}, {"n": 4, "s": "v4"}]"##,
    r##"[{"n": 100, "s": "v0"}, {"n": 1, "s": "v1"}, {"n": 2, "s": "v2"}, {"n": 3, "s": "v3"}, {"n": 4, "s": "v4"}, {"n": 5, "s": "w5"}, {"n": 6, "s": "w6"}, {"n": 7, "s": "w7"}]"##,
    r##"{"n": 6, "s": "w6"}"##,
    r##"["", "s0", "s1", "s2", "s3", "s4"]"##,
    r##"[1, 5, 4, 3, 2, 1]"##,
    r##"[1]"##,
    r##"["t5", "t4", "t3", "t2", "t1"]"##,
    r##"11"##,
    r##"1"##,
    r##"fault"##,
    r##"[1, 2]"##,
    r##"[1, 2, 3, 1, 2, 3]"##,
    r##"[1, 2, 3, 1, 2, 3]"##,
    r##"[1, 2, 3, 1, 2, 3, 1, 2, 3, 1, 2, 3]"##,
    r##"[1, 2, 3, 1, 2, 3]"##,
    r##"[100, 5]"##,
    r##"[[1]]"##,
    r##"{"a": 1, "b": 5}"##,
    r##"[{"a": 1}]"##,
    r##"[1, 2]"##,
    r##"[1, 2, 1]"##,
    r##"[1, 2, 0, 1, 2]"##,
    r##"{"q": 1}"##,
    r##"{"q": 1, "p": 1}"##,
    r##"[1, 2]"##,
    r##"[7, 8, 9]"##,
];

#[test]
fn test_growing_an_accumulator_never_changes_a_value_held_elsewhere() {
    assert_eq!(run(HELD_ELSEWHERE_SRC), HELD_ELSEWHERE_OUT);
    assert_eq!(run_rc_exact(HELD_ELSEWHERE_SRC), HELD_ELSEWHERE_OUT);
    if let Some(out) = run_asan_case(HELD_ELSEWHERE_SRC, true, true) {
        assert_eq!(out, HELD_ELSEWHERE_OUT);
    }
}

const SHARED_VALUES_SRC: &str = r##"import { print } from "std/io"
import { range, map, reduce, for, concat } from "std/iter"
import { length, append, push } from "std/array"
import { keys } from "std/object"
import { fromJson } from "std/json"
import { parse } from "std/yaml"
import { async, await, shared, get, withLock, frozen } from "std/async"

type M = { String: Int32 }
type P = { "name": String, "tags": String[] }

val fields = () =>
  val box = { "items": [1, 2], "tags": { "a": 1 } }
  val items = box["items"]
  box["items"] = [...box["items"], 3]
  val again = box["items"]
  box["items"] = box["items"].append(4)
  box["items"] = [...box["items"], 5]
  print(items)
  print(again)
  print(box)
  return 0

val frozenValues = () =>
  val f = frozen([1, 2, 3])
  val fm: { String: Int32 } = frozen({ "a": 1 })
  print(range(0, 3).reduce(f, (acc, i) => [...acc, i]))
  print(range(0, 3).reduce(f, (acc, i) => acc.append(i)))
  print(range(0, 3).reduce(f, (acc, i) => concat(acc, [i])))
  print(range(0, 3).reduce(fm, (acc, i) => { ...acc, ["k${i}"]: i }))
  print(f)
  print(fm)
  return 0

val threads = () =>
  var out: Int32[] = [1]
  var m: { String: Int32 } = { "a": 1 }
  val xs = out
  val p = async(() => length(xs))
  val cell = shared(out)
  val cm = shared(m)
  range(0, 5).for(i =>
    out = [...out, i]
    m = { ...m, ["k${i}"]: i }
  )
  print(await(p))
  print(cell.get())
  print(cm.get())
  val jobs = range(0, 4).map(n => async(() =>
    return range(0, 200).reduce(xs, (acc, i) => [...acc, i + n]).length()
  ))
  print(jobs.map(j => await(j)))
  print(out)
  cell.withLock(v => [...v, 42])
  print(cell.get())
  return 0

val keyed = () =>
  val e: { Int32: Int32 } = {}
  val m = range(0, 10).reduce(e, (acc, i) => { ...acc, [i % 3]: (acc[i % 3] ?? 0) + i })
  print(m)
  val d: { Int64: String } = {}
  val ids: Int64[] = [5, 3, 5]
  print(ids.reduce(d, (acc, i) => { ...acc, [i]: "v${i}" }))
  val av: { String: AnyVal } = {}
  val big = range(0, 100).reduce(av, (acc, i) => { ...acc, ["s${i % 7}"]: if i % 2 == 0 then "x${i}" else [i] })
  print(big)
  return 0

val shaped = () =>
  val parsed: P[] | Error = fromJson(P[], parse("[{\"name\": \"a\", \"tags\": [\"t\"], \"extra\": 1}]"))
  match parsed
    is Error => print("bad")
    else =>
      val grown = range(0, 3).reduce(parsed, (acc, i) => acc.append({ "name": "n${i}", "tags": ["u"] }))
      val grown2 = range(0, 3).reduce(parsed, (acc, i) => [...acc, { "name": "m${i}", "tags": ["u"] }])
      val grown3 = range(0, 3).reduce(parsed, (acc, i) => concat(acc, [{ "name": "c${i}", "tags": ["u"] }]))
      print(parsed)
      print(grown)
      print(grown2)
      print(grown3)
  val parsedMap: AnyVal = parse("{\"a\": 1}")
  var pm: AnyVal = parsedMap
  val cast: M | Error = fromJson(M, pm)
  match cast
    is Error => print("bad")
    else =>
      print(range(0, 3).reduce(cast, (acc, i) => { ...acc, ["k${i}"]: i }))
      print(cast)
  return 0

val asyncFault = () =>
  var out: Int32[] = [1, 2]
  var m: { String: Int32 } = { "a": 1 }
  val p = async(() =>
    var inner: Int32[] = [5]
    var im: { String: Int32 } = { "z": 1 }
    val r = range(0, 10).reduce(inner, (acc, i) => [...acc, [1, 2, 3][i]])
    return length(r)
  )
  match await(p)
    is Error => print("fault")
    else => print("no fault")
  print(out)
  return 0

val loopBorrow = () =>
  var acc: { String: String[] } = {}
  val words = ["a", "b", "a", "a", "c", "a"]
  words.for(w =>
    acc = { ...acc, [w]: [...(acc[w] ?? []), w] }
  )
  print(acc)
  val e: { String: String[] } = {}
  val r = words.reduce(e, (a, w) => { ...a, [w]: (a[w] ?? []).append(w) })
  print(r)
  return 0

val mixed = () =>
  var xs: (Int32 | String)[] = [1]
  range(0, 5).for(i =>
    xs = [...xs, "s${i}", xs[0]]
    xs = xs.append(xs[1])
  )
  print(xs)
  var fs: Float64[] = []
  var bs: Boolean[] = []
  range(0, 5).for(i =>
    fs = concat(fs, [1.5])
    bs = bs.append(i % 2 == 0)
  )
  print(fs)
  print(bs)
  return 0

fields()
frozenValues()
threads()
keyed()
shaped()
asyncFault()
loopBorrow()
mixed()
"##;

const SHARED_VALUES_OUT: &[&str] = &[
    r##"[1, 2]"##,
    r##"[1, 2, 3]"##,
    r##"{"items": [1, 2, 3, 4, 5], "tags": {"a": 1}}"##,
    r##"[1, 2, 3, 0, 1, 2]"##,
    r##"[1, 2, 3, 0, 1, 2]"##,
    r##"[1, 2, 3, 0, 1, 2]"##,
    r##"{"a": 1, "k0": 0, "k1": 1, "k2": 2}"##,
    r##"[1, 2, 3]"##,
    r##"{"a": 1}"##,
    r##"1"##,
    r##"[1]"##,
    r##"{"a": 1}"##,
    r##"[201, 201, 201, 201]"##,
    r##"[1, 0, 1, 2, 3, 4]"##,
    r##"[1]"##,
    r##"{"0": 18, "1": 12, "2": 15}"##,
    r##"{"5": "v5", "3": "v3"}"##,
    r##"{"s0": "x98", "s1": [99], "s2": [93], "s3": "x94", "s4": [95], "s5": "x96", "s6": [97]}"##,
    r##"[{"name": "a", "tags": ["t"]}]"##,
    r##"[{"name": "a", "tags": ["t"]}, {"name": "n0", "tags": ["u"]}, {"name": "n1", "tags": ["u"]}, {"name": "n2", "tags": ["u"]}]"##,
    r##"[{"name": "a", "tags": ["t"]}, {"name": "m0", "tags": ["u"]}, {"name": "m1", "tags": ["u"]}, {"name": "m2", "tags": ["u"]}]"##,
    r##"[{"name": "a", "tags": ["t"]}, {"name": "c0", "tags": ["u"]}, {"name": "c1", "tags": ["u"]}, {"name": "c2", "tags": ["u"]}]"##,
    r##"{"a": 1, "k0": 0, "k1": 1, "k2": 2}"##,
    r##"{"a": 1}"##,
    r##"fault"##,
    r##"[1, 2]"##,
    r##"{"a": ["a", "a", "a", "a"], "b": ["b"], "c": ["c"]}"##,
    r##"{"a": ["a", "a", "a", "a"], "b": ["b"], "c": ["c"]}"##,
    r##"[1, "s0", 1, "s0", "s1", 1, "s0", "s2", 1, "s0", "s3", 1, "s0", "s4", 1, "s0"]"##,
    r##"[1.5, 1.5, 1.5, 1.5, 1.5]"##,
    r##"[true, false, true, false, true]"##,
];

#[test]
fn test_growing_leaves_frozen_shared_parsed_and_faulting_values_alone() {
    assert_eq!(run(SHARED_VALUES_SRC), SHARED_VALUES_OUT);
    assert_eq!(run_rc_exact(SHARED_VALUES_SRC), SHARED_VALUES_OUT);
    if let Some(out) = run_asan_case(SHARED_VALUES_SRC, true, true) {
        assert_eq!(out, SHARED_VALUES_OUT);
    }
}

const LOOPS_AND_GLOBALS_SRC: &str = r##"import { print } from "std/io"
import { range, map, reduce, for, concat } from "std/iter"
import { length, append, push } from "std/array"
import { keys } from "std/object"

var g: Int32[] = [1, 2, 3]
var gm: { String: Int32 } = { "a": 1 }
var holder: Int32[][] = []

val grow = () =>
  g.for(x =>
    g = [...g, x]
  )
  keys(gm).for(k =>
    gm = { ...gm, ["${k}2"]: (gm[k] ?? 0) + 1 }
  )
  print(g)
  print(gm)
  return 0

val stash = () =>
  holder.push(g)
  return 9

val closureBorrow = () =>
  val e: Int32[] = []
  val show = () => length(e)
  val r = range(0, 3).reduce(e, (acc, i) => [...acc, i])
  print(show())
  print(r)
  val f: (() => Int32)[] = []
  var cur: Int32[] = [1]
  val view = cur
  val peek = () => length(view)
  cur = [...cur, 2]
  cur = cur.append(3)
  print(peek())
  print(cur)
  return 0

val overSelf = () =>
  val xs = [1, 2, 3]
  print(xs.reduce(xs, (acc, x) => [...acc, x]))
  print(xs)
  var ys = [1, 2, 3]
  print(ys.reduce(ys, (acc, x) =>
    ys = [...ys, x]
    return [...acc, length(ys)]
  ))
  print(ys)
  return 0

grow()
print(range(0, 3).reduce(g, (acc, i) => [...acc, stash()]))
print(holder)
print(g)
g = [...g, stash()]
g = [...g, stash()]
print(holder)
closureBorrow()
overSelf()
g.for(x =>
  g = [...g, x]
)
print(length(g))
"##;

const LOOPS_AND_GLOBALS_OUT: &[&str] = &[
    r##"[1, 2, 3, 1, 2, 3]"##,
    r##"{"a": 1, "a2": 2}"##,
    r##"[1, 2, 3, 1, 2, 3, 9, 9, 9]"##,
    r##"[[1, 2, 3, 1, 2, 3], [1, 2, 3, 1, 2, 3], [1, 2, 3, 1, 2, 3]]"##,
    r##"[1, 2, 3, 1, 2, 3]"##,
    r##"[[1, 2, 3, 1, 2, 3], [1, 2, 3, 1, 2, 3], [1, 2, 3, 1, 2, 3], [1, 2, 3, 1, 2, 3], [1, 2, 3, 1, 2, 3, 9]]"##,
    r##"0"##,
    r##"[0, 1, 2]"##,
    r##"1"##,
    r##"[1, 2, 3]"##,
    r##"[1, 2, 3, 1, 2, 3]"##,
    r##"[1, 2, 3]"##,
    r##"[1, 2, 3, 4, 5, 6]"##,
    r##"[1, 2, 3, 1, 2, 3]"##,
    r##"16"##,
];

#[test]
fn test_growing_while_a_loop_or_a_closure_reads_the_old_value() {
    assert_eq!(run(LOOPS_AND_GLOBALS_SRC), LOOPS_AND_GLOBALS_OUT);
    assert_eq!(run_rc_exact(LOOPS_AND_GLOBALS_SRC), LOOPS_AND_GLOBALS_OUT);
    if let Some(out) = run_asan_case(LOOPS_AND_GLOBALS_SRC, true, true) {
        assert_eq!(out, LOOPS_AND_GLOBALS_OUT);
    }
}

const MAP_ENTRIES_SRC: &str = r##"import { print } from "std/io"
import { range, map, reduce, for } from "std/iter"
import { length, append, push } from "std/array"
import { keys } from "std/object"
import { async, await, frozen } from "std/async"

val grouped = (n: Int32) =>
  val groups: { String: Int32[] } = {}
  val snaps: { String: Int32[] }[] = []
  val lists: Int32[][] = []
  range(0, n).for(i =>
    val k = "k${i % 3}"
    groups[k] = [...(groups[k] ?? []), i]
    if i == 4 then
      snaps.push({ ...groups })
      lists.push(groups["k0"] ?? [])
    else null
  )
  print(groups)
  print(snaps)
  print(lists)
  return 0

val maps = (n: Int32) =>
  val tree: { String: { String: Int32 } } = {}
  val alias = tree
  val seen: { String: Int32 }[] = []
  range(0, n).for(i =>
    val k = "k${i % 2}"
    tree[k] = { ...(tree[k] ?? {}), ["${i}"]: i }
    seen.push(tree[k])
  )
  print(alias)
  print(seen)
  return 0

val appended = () =>
  val m: { String: String[] } = {}
  val fz: { String: String[] } = frozen({ "a": ["z"] })
  range(0, 4).for(i =>
    m["a"] = (m["a"] ?? fz["a"] ?? []).append("v${i}")
  )
  print(m)
  print(fz)
  return 0

val big = (n: Int32) =>
  val groups: { String: Int32[] } = {}
  range(0, n).for(i =>
    val k = "k${i % 3}"
    groups[k] = [...(groups[k] ?? []), i]
  )
  return length(groups["k0"] ?? [])

grouped(10)
maps(6)
appended()
print(big(60000))
"##;

const MAP_ENTRIES_OUT: &[&str] = &[
    r##"{"k0": [0, 3, 6, 9], "k1": [1, 4, 7], "k2": [2, 5, 8]}"##,
    r##"[{"k0": [0, 3], "k1": [1, 4], "k2": [2]}]"##,
    r##"[[0, 3]]"##,
    r##"{"k0": {"0": 0, "2": 2, "4": 4}, "k1": {"1": 1, "3": 3, "5": 5}}"##,
    r##"[{"0": 0}, {"1": 1}, {"0": 0, "2": 2}, {"1": 1, "3": 3}, {"0": 0, "2": 2, "4": 4}, {"1": 1, "3": 3, "5": 5}]"##,
    r##"{"a": ["z", "v0", "v1", "v2", "v3"]}"##,
    r##"{"a": ["z"]}"##,
    r##"20000"##,
];

#[test]
fn test_growing_a_map_entry_leaves_snapshots_alone() {
    assert_eq!(run(MAP_ENTRIES_SRC), MAP_ENTRIES_OUT);
    assert_eq!(run_rc_exact(MAP_ENTRIES_SRC), MAP_ENTRIES_OUT);
    if let Some(out) = run_asan_case(MAP_ENTRIES_SRC, true, true) {
        assert_eq!(out, MAP_ENTRIES_OUT);
    }
}

/// How many lists and maps `source` extended in place, from the leak-count runtime's report.
fn extended_in_place(source: &str, tag: &str) -> Option<u64> {
    let Some(rt) = leak_runtime::fresh_default_runtime() else {
        assert!(
            std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_none_or(|v| v != "1"),
            "leak-count runtime not built (scripts/build-leakcount-runtime.sh)"
        );
        return None;
    };
    let ws = workspace_root();
    let src = ws.join(format!("target/lin_in_place_{tag}.lin"));
    let bin = ws.join(format!("target/lin_in_place_{tag}"));
    fs::write(&src, source).unwrap();
    let compile = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_RUNTIME_LIB", &rt)
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    let _ = fs::remove_file(&src);
    assert!(compile.status.success(), "compile failed: {}", String::from_utf8_lossy(&compile.stderr));
    let out = Command::new(&bin).output().unwrap();
    let _ = fs::remove_file(&bin);
    assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1000", "{tag}");
    let err = String::from_utf8_lossy(&out.stderr);
    Some(err.lines().find_map(|l| l.strip_prefix("IN_PLACE: ")).map_or(0, |n| n.trim().parse().unwrap()))
}

/// Each accumulating form copies its list or map at most a few times out of a thousand steps, so
/// building it takes linear time.
#[test]
fn test_accumulating_lists_and_maps_extends_in_place() {
    let head = r##"import { print } from "std/io"
import { range, for, reduce, map, concat } from "std/iter"
import { length, push, append } from "std/array"
import { keys, merge } from "std/object"
val none: Int32[] = []
val noKeys: { String: Int32 } = {}
type R = { "n": Int32 }
val noRecords: R[] = []
"##;
    let forms: &[(&str, &str)] = &[
        ("reduce_spread", r##"print(length(range(0, 1000).reduce(none, (acc, i) => [...acc, i])))"##),
        ("reduce_append", r##"print(length(range(0, 1000).reduce(none, (acc, i) => acc.append(i))))"##),
        ("reduce_concat", r##"print(length(range(0, 1000).reduce(none, (acc, i) => concat(acc, [i]))))"##),
        ("reduce_records", r##"print(length(range(0, 1000).reduce(noRecords, (acc, i) => acc.append({ "n": i }))))"##),
        ("reduce_map", r##"print(length(keys(range(0, 1000).reduce(noKeys, (acc, i) => { ...acc, ["k${i}"]: i }))))"##),
        ("reduce_map_reading", r##"val m = range(0, 1000).reduce(noKeys, (acc, i) => { ...acc, ["k${i % 10}"]: (acc["k${i % 10}"] ?? 0) + 1, ["j${i}"]: 1 })
print(length(keys(m)) - 10)"##),
        ("var_spread", r##"var out: Int32[] = []
range(0, 1000).for(i => out = [...out, i])
print(length(out))"##),
        ("var_append", r##"val f = () =>
  var out: Int32[] = []
  range(0, 1000).for(i => out = out.append(i))
  return length(out)
print(f())"##),
        ("var_concat", r##"var out: Int32[] = []
range(0, 1000).for(i => out = concat(out, [i]))
print(length(out))"##),
        ("mixed_concat_numbers", r##"val bytes: UInt16[] = [60000]
val start: AnyVal[] = []
var out: AnyVal[] = start
range(0, 1000).for(i => out = concat(out, bytes))
print(length(out))"##),
        ("var_map", r##"var m: { String: Int32 } = {}
range(0, 1000).for(i => m = { ...m, ["k${i}"]: i })
print(length(keys(m)))"##),
        ("tail_argument", r##"val go = (n: Int32, out: Int32[]): Int32[] => if n == 0 then out else go(n - 1, [...out, n])
print(length(go(1000, none)))"##),
        ("reduce_merge", r##"val one = (i: Int32) =>
  val m: { String: Int32 } = {}
  m["k${i}"] = i
  return m
print(length(keys(range(0, 1000).reduce(noKeys, (acc, i) => merge(acc, one(i))))))"##),
        ("var_merge", r##"var m: { String: Int32 } = {}
range(0, 1000).for(i =>
  val one: { String: Int32 } = {}
  one["k${i}"] = i
  m = merge(m, one)
)
print(length(keys(m)))"##),
        ("map_entry", r##"val groups: { String: Int32[] } = {}
range(0, 1000).for(i => groups["a"] = [...(groups["a"] ?? []), i])
print(length(groups["a"] ?? []))"##),
    ];
    for (name, body) in forms {
        if let Some(extended) = extended_in_place(&format!("{head}{body}"), name) {
            assert!(extended >= 980, "{name}: only {extended} steps were in place");
        }
    }
}

/// A number list is packed at its own width; joining it onto a mixed list, whether that list is
/// extended in place or copied, must box each number at that width.
#[test]
fn test_growing_a_mixed_list_by_a_number_list_keeps_the_numbers() {
    let src = r#"import { print } from "std/io"
import { range, for, concat } from "std/iter"
val u8s: UInt8[] = [1, 200]
val i8s: Int8[] = [-3]
val u16s: UInt16[] = [60000]
val i16s: Int16[] = [-30000]
val i32s: Int32[] = [-2000000000]
val u32s: UInt32[] = [4000000000]
val i64s: Int64[] = [-9000000000000]
val u64s: UInt64[] = [9000000000000]
val f32s: Float32[] = [2.5]
val f64s: Float64[] = [1.25]
val loop = () =>
  var grown: AnyVal[] = ["a"]
  range(0, 2).for(i =>
    grown = concat(concat(concat(grown, u8s), i8s), u16s)
    grown = concat(concat(concat(grown, i16s), i32s), u32s)
    grown = concat(concat(concat(concat(grown, i64s), u64s), f32s), f64s)
  )
  print(grown)
  print(concat(u8s, ["z"]))
  return 0
val held = () =>
  var grown: AnyVal[] = ["b"]
  val before = grown
  grown = concat(grown, u16s)
  grown = concat(grown, f32s)
  print(before)
  print(grown)
  return 0
loop()
held()
"#;
    let one = "1, 200, -3, 60000, -30000, -2000000000, 4000000000, -9000000000000, 9000000000000, 2.5, 1.25";
    let want = [
        format!(r#"["a", {one}, {one}]"#),
        r#"[1, 200, "z"]"#.to_string(),
        r#"["b"]"#.to_string(),
        r#"["b", 60000, 2.5]"#.to_string(),
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

/// A list viewed at a narrower element type is stamped with it. The copy an extension makes is not,
/// so one extended in place must not be either.
#[test]
fn test_growing_a_list_once_viewed_as_a_narrower_type_still_takes_any_value() {
    let src = r#"import { print } from "std/io"
import { concat, for, range } from "std/iter"
import { append, push } from "std/array"

type L = AnyVal[]
val mk = (): AnyVal =>
  val s: String[] = ["a"]
  val view: AnyVal = s
  return view

val get = (): AnyVal[] =>
  val v = mk()
  return match v
    is L => v
    else => []

val spread = () =>
  var all: AnyVal[] = get()
  range(0, 2).for(i => all = [...all, i])
  all.push("end")
  all.push(9)
  print(all)
  return 0

val joined = () =>
  var all: AnyVal[] = get()
  val more: AnyVal[] = [2]
  range(0, 2).for(i => all = concat(all, more))
  all.push("end")
  all.push(9)
  print(all)
  return 0

val appended = () =>
  var all: AnyVal[] = get()
  val item: AnyVal = 3
  range(0, 2).for(i => all = all.append(item))
  all.push("end")
  all.push(9)
  print(all)
  return 0

spread()
joined()
appended()
"#;
    let want = [r#"["a", 0, 1, "end", 9]"#, r#"["a", 2, 2, "end", 9]"#, r#"["a", 3, 3, "end", 9]"#];
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// `take`, `drop` and `slice` cut their list down in place when nothing else can see it.

const CUT_SRC: &str = r##"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, take, drop, filter } from "std/iter"
import { length, push, slice } from "std/array"

type R = { "n": Int32, "s": String }
type H = { "items": String[] }

var glob: String[] = ["g0", "g1", "g2", "g3"]

val names = (n: Int32) => range(0, n).map(i => "s${i}")
val recs = (n: Int32) => range(0, n).map(i => { "n": i, "s": "r${i}" })

val pops = () =>
  var a = names(6)
  var b = range(0, 6).map(i => i * 10)
  var c: R[] = recs(6)
  var d = range(0, 6).map(i => names(i))
  range(0, 4).for(_ =>
    val ta = a[length(a) - 1]
    val tc = c[length(c) - 1]
    val td = d[length(d) - 1]
    a = a.slice(0, length(a) - 1)
    b = b.slice(0, -1)
    c = c.slice(0, -1)
    d = d.take(length(d) - 1)
    print("${toString(ta)} ${toString(tc)} ${toString(td)}")
    push(a, "p")
    push(b, 1)
    push(c, { "n": 100, "s": "p" })
    a = a.drop(1)
    b = b.drop(1)
    c = c.drop(1)
    d = d.drop(0)
    print("${toString(a)} ${toString(b)} ${toString(c)} ${toString(d)}"))
  return 0

val aliased = () =>
  var a = names(4)
  val kept = a
  a = a.slice(1, 3)
  print("${toString(kept)} ${toString(a)}")
  var b = names(4)
  val any: AnyVal = b
  b = b.drop(2)
  print("${toString(any)} ${toString(b)}")
  var c: R[] = recs(4)
  val held: R[][] = []
  held.push(c)
  c = c.take(1)
  print("${toString(held)} ${toString(c)}")
  val h: H = { "items": names(4) }
  val l = h["items"]
  h["items"] = h["items"].drop(1)
  print("${toString(l)} ${toString(h)}")
  val h2 = h
  h["items"] = h["items"].drop(1)
  print("${toString(h2)} ${toString(h)}")
  return 0

val inParam = (xs: String[]) =>
  var mine = xs
  mine = mine.drop(2)
  return "${toString(mine)} ${toString(xs.take(1))} ${toString(xs)}"

val captured = () =>
  var s = names(5)
  val before = s
  val pop = () =>
    s = s.slice(0, length(s) - 1)
    return length(s)
  print("${pop()} ${pop()} ${toString(s)} ${toString(before)}")
  var t = names(5)
  val cut = () =>
    t = t.drop(1)
    return 0
  cut()
  cut()
  print(t)
  return 0

val walkedLocal = () =>
  var xs = names(4)
  xs.for(x =>
    xs = xs.drop(1)
    print("${x} ${toString(xs)}"))
  var ys = names(4)
  ys.for(y =>
    ys = ys.slice(0, length(ys) - 1)
    print("${y} ${toString(ys)}"))
  var zs = names(4)
  print(zs.map(z =>
    zs = zs.drop(1)
    return "${z}:${length(zs)}"))
  var ws = names(4)
  print(ws.filter(w =>
    ws = ws.take(1)
    return true))
  return 0

val edges = () =>
  val bounds = [-100, -5, -4, -2, -1, 0, 1, 2, 4, 5, 100, 2147483647, -2147483647]
  bounds.for(n =>
    var a = names(4)
    a = a.take(n)
    var b = names(4)
    b = b.drop(n)
    var c = names(4)
    c = c.slice(n)
    print("${n} ${toString(a)} ${toString(b)} ${toString(c)}")
    bounds.for(m =>
      var d = range(0, 4).map(i => i)
      d = d.slice(n, m)
      push(d, 9)
      print("${n} ${m} ${toString(d)}")))
  return 0

pops()
aliased()
val outer = names(4)
print(inParam(outer))
print(outer)
captured()
walkedLocal()
edges()
val gk = glob
glob = glob.drop(1)
print("${toString(gk)} ${toString(glob)}")
glob = glob.drop(1)
print(glob)
range(0, 1).for(_ =>
  glob.for(g =>
    glob = glob.drop(1)
    print("${g} ${toString(glob)}")))
"##;

const CUT_OUT: &str = r##"s5 {"n": 5, "s": "r5"} ["s0", "s1", "s2", "s3", "s4"]
["s1", "s2", "s3", "s4", "p"] [10, 20, 30, 40, 1] [{"n": 1, "s": "r1"}, {"n": 2, "s": "r2"}, {"n": 3, "s": "r3"}, {"n": 4, "s": "r4"}, {"n": 100, "s": "p"}] [[], ["s0"], ["s0", "s1"], ["s0", "s1", "s2"], ["s0", "s1", "s2", "s3"]]
p {"n": 100, "s": "p"} ["s0", "s1", "s2", "s3"]
["s2", "s3", "s4", "p"] [20, 30, 40, 1] [{"n": 2, "s": "r2"}, {"n": 3, "s": "r3"}, {"n": 4, "s": "r4"}, {"n": 100, "s": "p"}] [[], ["s0"], ["s0", "s1"], ["s0", "s1", "s2"]]
p {"n": 100, "s": "p"} ["s0", "s1", "s2"]
["s3", "s4", "p"] [30, 40, 1] [{"n": 3, "s": "r3"}, {"n": 4, "s": "r4"}, {"n": 100, "s": "p"}] [[], ["s0"], ["s0", "s1"]]
p {"n": 100, "s": "p"} ["s0", "s1"]
["s4", "p"] [40, 1] [{"n": 4, "s": "r4"}, {"n": 100, "s": "p"}] [[], ["s0"]]
["s0", "s1", "s2", "s3"] ["s1", "s2"]
["s0", "s1", "s2", "s3"] ["s2", "s3"]
[[{"n": 0, "s": "r0"}, {"n": 1, "s": "r1"}, {"n": 2, "s": "r2"}, {"n": 3, "s": "r3"}]] [{"n": 0, "s": "r0"}]
["s0", "s1", "s2", "s3"] {"items": ["s1", "s2", "s3"]}
{"items": ["s2", "s3"]} {"items": ["s2", "s3"]}
["s2", "s3"] ["s0"] ["s0", "s1", "s2", "s3"]
["s0", "s1", "s2", "s3"]
4 3 ["s0", "s1", "s2"] ["s0", "s1", "s2", "s3", "s4"]
["s2", "s3", "s4"]
s0 ["s1", "s2", "s3"]
s1 ["s2", "s3"]
s2 ["s3"]
s3 []
s0 ["s0", "s1", "s2"]
s1 ["s0", "s1"]
s2 ["s0"]
s3 []
["s0:3", "s1:2", "s2:1", "s3:0"]
["s0", "s1", "s2", "s3"]
-100 [] ["s0", "s1", "s2", "s3"] ["s0", "s1", "s2", "s3"]
-100 -100 [9]
-100 -5 [9]
-100 -4 [9]
-100 -2 [0, 1, 9]
-100 -1 [0, 1, 2, 9]
-100 0 [9]
-100 1 [0, 9]
-100 2 [0, 1, 9]
-100 4 [0, 1, 2, 3, 9]
-100 5 [0, 1, 2, 3, 9]
-100 100 [0, 1, 2, 3, 9]
-100 2147483647 [0, 1, 2, 3, 9]
-100 -2147483647 [9]
-5 [] ["s0", "s1", "s2", "s3"] ["s0", "s1", "s2", "s3"]
-5 -100 [9]
-5 -5 [9]
-5 -4 [9]
-5 -2 [0, 1, 9]
-5 -1 [0, 1, 2, 9]
-5 0 [9]
-5 1 [0, 9]
-5 2 [0, 1, 9]
-5 4 [0, 1, 2, 3, 9]
-5 5 [0, 1, 2, 3, 9]
-5 100 [0, 1, 2, 3, 9]
-5 2147483647 [0, 1, 2, 3, 9]
-5 -2147483647 [9]
-4 [] ["s0", "s1", "s2", "s3"] ["s0", "s1", "s2", "s3"]
-4 -100 [9]
-4 -5 [9]
-4 -4 [9]
-4 -2 [0, 1, 9]
-4 -1 [0, 1, 2, 9]
-4 0 [9]
-4 1 [0, 9]
-4 2 [0, 1, 9]
-4 4 [0, 1, 2, 3, 9]
-4 5 [0, 1, 2, 3, 9]
-4 100 [0, 1, 2, 3, 9]
-4 2147483647 [0, 1, 2, 3, 9]
-4 -2147483647 [9]
-2 [] ["s0", "s1", "s2", "s3"] ["s2", "s3"]
-2 -100 [9]
-2 -5 [9]
-2 -4 [9]
-2 -2 [9]
-2 -1 [2, 9]
-2 0 [9]
-2 1 [9]
-2 2 [9]
-2 4 [2, 3, 9]
-2 5 [2, 3, 9]
-2 100 [2, 3, 9]
-2 2147483647 [2, 3, 9]
-2 -2147483647 [9]
-1 [] ["s0", "s1", "s2", "s3"] ["s3"]
-1 -100 [9]
-1 -5 [9]
-1 -4 [9]
-1 -2 [9]
-1 -1 [9]
-1 0 [9]
-1 1 [9]
-1 2 [9]
-1 4 [3, 9]
-1 5 [3, 9]
-1 100 [3, 9]
-1 2147483647 [3, 9]
-1 -2147483647 [9]
0 [] ["s0", "s1", "s2", "s3"] ["s0", "s1", "s2", "s3"]
0 -100 [9]
0 -5 [9]
0 -4 [9]
0 -2 [0, 1, 9]
0 -1 [0, 1, 2, 9]
0 0 [9]
0 1 [0, 9]
0 2 [0, 1, 9]
0 4 [0, 1, 2, 3, 9]
0 5 [0, 1, 2, 3, 9]
0 100 [0, 1, 2, 3, 9]
0 2147483647 [0, 1, 2, 3, 9]
0 -2147483647 [9]
1 ["s0"] ["s1", "s2", "s3"] ["s1", "s2", "s3"]
1 -100 [9]
1 -5 [9]
1 -4 [9]
1 -2 [1, 9]
1 -1 [1, 2, 9]
1 0 [9]
1 1 [9]
1 2 [1, 9]
1 4 [1, 2, 3, 9]
1 5 [1, 2, 3, 9]
1 100 [1, 2, 3, 9]
1 2147483647 [1, 2, 3, 9]
1 -2147483647 [9]
2 ["s0", "s1"] ["s2", "s3"] ["s2", "s3"]
2 -100 [9]
2 -5 [9]
2 -4 [9]
2 -2 [9]
2 -1 [2, 9]
2 0 [9]
2 1 [9]
2 2 [9]
2 4 [2, 3, 9]
2 5 [2, 3, 9]
2 100 [2, 3, 9]
2 2147483647 [2, 3, 9]
2 -2147483647 [9]
4 ["s0", "s1", "s2", "s3"] [] []
4 -100 [9]
4 -5 [9]
4 -4 [9]
4 -2 [9]
4 -1 [9]
4 0 [9]
4 1 [9]
4 2 [9]
4 4 [9]
4 5 [9]
4 100 [9]
4 2147483647 [9]
4 -2147483647 [9]
5 ["s0", "s1", "s2", "s3"] [] []
5 -100 [9]
5 -5 [9]
5 -4 [9]
5 -2 [9]
5 -1 [9]
5 0 [9]
5 1 [9]
5 2 [9]
5 4 [9]
5 5 [9]
5 100 [9]
5 2147483647 [9]
5 -2147483647 [9]
100 ["s0", "s1", "s2", "s3"] [] []
100 -100 [9]
100 -5 [9]
100 -4 [9]
100 -2 [9]
100 -1 [9]
100 0 [9]
100 1 [9]
100 2 [9]
100 4 [9]
100 5 [9]
100 100 [9]
100 2147483647 [9]
100 -2147483647 [9]
2147483647 ["s0", "s1", "s2", "s3"] [] []
2147483647 -100 [9]
2147483647 -5 [9]
2147483647 -4 [9]
2147483647 -2 [9]
2147483647 -1 [9]
2147483647 0 [9]
2147483647 1 [9]
2147483647 2 [9]
2147483647 4 [9]
2147483647 5 [9]
2147483647 100 [9]
2147483647 2147483647 [9]
2147483647 -2147483647 [9]
-2147483647 [] ["s0", "s1", "s2", "s3"] ["s0", "s1", "s2", "s3"]
-2147483647 -100 [9]
-2147483647 -5 [9]
-2147483647 -4 [9]
-2147483647 -2 [0, 1, 9]
-2147483647 -1 [0, 1, 2, 9]
-2147483647 0 [9]
-2147483647 1 [0, 9]
-2147483647 2 [0, 1, 9]
-2147483647 4 [0, 1, 2, 3, 9]
-2147483647 5 [0, 1, 2, 3, 9]
-2147483647 100 [0, 1, 2, 3, 9]
-2147483647 2147483647 [0, 1, 2, 3, 9]
-2147483647 -2147483647 [9]
["g0", "g1", "g2", "g3"] ["g1", "g2", "g3"]
["g2", "g3"]
g2 ["g3"]
g3 []"##;

#[test]
fn test_cutting_a_list_never_changes_a_value_held_elsewhere() {
    let expected: Vec<&str> = CUT_OUT.lines().collect();
    assert_eq!(run_rc_exact(CUT_SRC), expected);
    if let Some(out) = run_asan_case(CUT_SRC, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_cutting_a_list_that_only_its_variable_holds_is_in_place() {
    let head = r##"import { print } from "std/io"
import { range, for, map, reduce, take, drop } from "std/iter"
import { toString } from "std/string"
import { length, slice } from "std/array"
val numbers = () => range(0, 2000).map(i => i)
val words = () => range(0, 2000).map(i => "s${i}")
val records = () => range(0, 2000).map(i => { "n": i, "s": "r${i}" })
"##;
    let forms: &[(&str, &str)] = &[
        ("pop", r##"var q = words()
range(0, 1000).for(i => q = q.slice(0, length(q) - 1))
print(length(q))"##),
        ("drop_local", r##"val f = () =>
  var q = numbers()
  range(0, 1000).for(i => q = q.drop(1))
  return length(q)
print(f())"##),
        ("take_records", r##"var q = records()
range(0, 1000).for(i => q = q.take(length(q) - 1))
print(length(q))"##),
        ("reduce_drop", r##"print(length(range(0, 1000).reduce(numbers(), (acc, i) => acc.drop(1))))"##),
        ("field", r##"val box: { "items": String[] } = { "items": words() }
range(0, 1000).for(i => box["items"] = box["items"].drop(1))
print(length(box["items"]))"##),
    ];
    for (name, body) in forms {
        if let Some(cut) = extended_in_place(&format!("{head}{body}"), &format!("cut_{name}")) {
            assert!(cut >= 990, "{name}: only {cut} steps were in place");
        }
    }
}

// A pop drops one element of a list its variable holds alone, releasing whatever that element owns; a list
// anything else holds keeps it.
const POP_SRC: &str = r##"import { print } from "std/io"
import { range, for, map, take, drop, reduce } from "std/iter"
import { toString } from "std/string"
import { length, push, slice } from "std/array"
import { async, await, frozen } from "std/async"

type R = { "n": Int32, "s": String }
type S = { "type": "a", "s": String } | { "type": "b", "n": Int32[] }
type U = String | Int32 | Int32[]

val words: String[] = []
words.push("lit")
val make = (i: Int32): String => "w${i}"
val shape = (i: Int32): S => if i % 2 == 0 then { "type": "a", "s": make(i) } else { "type": "b", "n": [i] }

val run = (round: Int32): Null =>
  var strs: String[] = [make(0), "lit", make(2), make(3), make(4)]
  var recs: R[] = range(0, 5).map(i => { "n": i, "s": make(i) })
  var sums: S[] = range(0, 5).map(shape)
  var unions: U[] = [make(0), 1, [2], make(3), [4]]
  var lists: String[][] = range(0, 5).map(i => [make(i)])
  var nullable: (String | Null)[] = [make(0), null, make(2), null, make(4)]
  var numbers: Int32[] = [0, 1, 2, 3, 4]
  val kept = strs
  strs = strs.slice(0, length(strs) - 1)
  print(toString(kept))
  val held = [recs]
  recs = recs.take(length(recs) - 1)
  print(toString(held))
  range(0, 3).for(i =>
    strs = strs.slice(0, length(strs) - 1)
    recs = recs.slice(0, -1)
    sums = sums.take(length(sums) - 1)
    unions = unions.slice(0, length(unions) - 1)
    lists = lists.take(length(lists) - 1)
    nullable = nullable.slice(0, -1)
    numbers = numbers.take(length(numbers) - 1))
  print("${toString(strs)} ${toString(recs)} ${toString(sums)}")
  print("${toString(unions)} ${toString(lists)} ${toString(nullable)} ${toString(numbers)}")
  range(0, 4).for(i =>
    strs = strs.take(length(strs) - 1)
    recs = recs.take(length(recs) - 1)
    sums = sums.slice(0, -1)
    unions = unions.slice(0, -100)
    lists = lists.slice(0, length(lists) - 1)
    nullable = nullable.take(-1)
    numbers = numbers.slice(0, -1))
  print("${toString(strs)} ${toString(recs)} ${toString(sums)} ${toString(unions)} ${toString(lists)} ${toString(numbers)}")
  var stack: String[] = []
  var depth = 0
  range(0, 200).for(i =>
    if i % 3 == 2 then
      stack = stack.slice(0, length(stack) - 1)
    else
      stack.push(make(i))
    if length(stack) > depth then depth = length(stack))
  range(0, 60).for(i => stack = stack.take(length(stack) - 1))
  print("${depth} ${toString(stack)}")
  var captured: String[] = [make(1), make(2)]
  val read = () => toString(captured)
  captured = captured.take(length(captured) - 1)
  print(read())
  val ice: String[] = frozen([make(5), make(6)])
  var thawed = ice
  thawed = thawed.take(length(thawed) - 1)
  print("${toString(ice)} ${toString(thawed)}")
  return null

val global: String[] = [make(7), "lit", make(8)]
run(0)
val job = async(() =>
  var mine = global
  mine = mine.slice(0, length(mine) - 1)
  mine = mine.take(length(mine) - 1)
  val local: String[] = [make(9)]
  local.push("lit")
  local.push(global[0])
  return "${toString(mine)} ${toString(local)}")
val r = job.await()
print(if r is Error then "error" else r)
print(toString(global))
"##;

const POP_OUT: &str = r##"["w0", "lit", "w2", "w3", "w4"]
[[{"n": 0, "s": "w0"}, {"n": 1, "s": "w1"}, {"n": 2, "s": "w2"}, {"n": 3, "s": "w3"}, {"n": 4, "s": "w4"}]]
["w0"] [{"n": 0, "s": "w0"}] [{"type": "a", "s": "w0"}, {"type": "b", "n": [1]}]
["w0", 1] [["w0"], ["w1"]] ["w0", null] [0, 1]
[] [] [] [] [] []
68 ["w0", "w3", "w6", "w9", "w12", "w15", "w18", "w21"]
["w1"]
["w5", "w6"] ["w5"]
["w7"] ["w9", "lit", "w7"]
["w7", "lit", "w8"]"##;

#[test]
fn test_popping_releases_every_kind_of_element_and_leaves_shared_lists_alone() {
    let expected: Vec<&str> = POP_OUT.lines().collect();
    assert_eq!(run_rc_exact(POP_SRC), expected);
    if let Some(out) = run_asan_case(POP_SRC, true, true) {
        assert_eq!(out, expected);
    }
}

const QUEUE_SRC: &str = r##"import { print } from "std/io"
import { range, for, map, filter, take, drop, reduce } from "std/iter"
import { toString } from "std/string"
import { toUInt8 } from "std/number"
import { length, push, slice, sort, reverse } from "std/array"
import { async, await, frozen } from "std/async"

type R = { "n": Int32, "s": String }
type P = { "n": Int32, "f": Float64 }
type U = String | Int32 | Int32[]

val next = (r: Int32): Int32 => (r * 75 + 74) % 65537

val check = <T>(make: (Int32) => T, seed: Int32, steps: Int32): Boolean =>
  var q: T[] = []
  var model: T[] = []
  var r = seed
  var same = true
  range(0, steps).for(i =>
    r = next(r)
    val op = r % 16
    r = next(r)
    val n = r % (length(q) + 2)
    val held = model
    if op < 4 then
      range(0, r % 9 + 1).for(j =>
        push(q, make(i + j))
        val before = model
        model = before.slice(0)
        push(model, make(i + j)))
    else if op < 7 then
      q = q.drop(1)
      model = held.drop(1)
    else if op == 7 then
      q = q.slice(1)
      model = held.slice(1)
    else if op == 8 then
      q = q.drop(n / 2)
      model = held.drop(n / 2)
    else if op == 9 then
      q = q.take(length(q) - 1)
      model = held.take(length(held) - 1)
    else if op == 10 then
      q = q.slice(n / 4, -1)
      model = held.slice(n / 4, -1)
    else if op == 11 then
      q = q.reverse()
      model = held.reverse()
    else if op == 12 then
      q = q.sort((a, b) => if toString(a) < toString(b) then -1 else 1)
      model = held.sort((a, b) => if toString(a) < toString(b) then -1 else 1)
    else if op == 13 then
      q = q.map(x => x)
      model = held.map(x => x)
    else if op == 14 then
      if length(q) > 0 then
        q[r % length(q)] = make(i + 7)
        val copy = held.slice(0)
        copy[r % length(held)] = make(i + 7)
        model = copy
    else
      q = q.filter(x => toString(x) != toString(make(i - 3)))
      model = held.filter(x => toString(x) != toString(make(i - 3)))
    if length(q) != length(model) then same = false
    if i % 7 == 0 && toString(q) != toString(model) then same = false)
  return same && toString(q) == toString(model)

val word = (i: Int32): String => "w${i}"
val number = (i: Int32): Float64 => i * 1.5
val flag = (i: Int32): Boolean => i % 3 == 0
val small = (i: Int32): UInt8 =>
  val wide: Int64 = i % 200
  return wide.toUInt8()
val record = (i: Int32): R => { "n": i, "s": "r${i}" }
val point = (i: Int32): P => { "n": i, "f": i * 0.5 }
val union = (i: Int32): U => if i % 3 == 0 then "u${i}" else if i % 3 == 1 then i else [i]
val nested = (i: Int32): String[] => ["n${i}"]

val all = (seeds: Int32, from: Int32): Int32 =>
  var bad = 0
  range(from, from + seeds).for(seed =>
    if !check(word, seed, 80) then bad = bad + 1
    if !check(number, seed, 80) then bad = bad + 1
    if !check(flag, seed, 80) then bad = bad + 1
    if !check(small, seed, 80) then bad = bad + 1
    if !check(record, seed, 80) then bad = bad + 1
    if !check(point, seed, 80) then bad = bad + 1
    if !check(union, seed, 80) then bad = bad + 1
    if !check(nested, seed, 80) then bad = bad + 1)
  return bad

val dropped = <T>(make: (Int32) => T): T[] =>
  var q: T[] = []
  range(0, 40).for(i => push(q, make(i)))
  range(0, 37).for(i => q = q.drop(1))
  return q

val moves = (): Null =>
  val records = dropped(record)
  val points = dropped(point)
  val numbers = dropped(number)
  val unions = dropped(union)
  val ice: R[] = frozen(dropped(record))
  val iced: P[] = frozen(dropped(point))
  print("${toString(ice)} ${toString(iced)}")
  val job = async(() => "${toString(records)} ${toString(points)} ${toString(numbers)} ${toString(unions)}")
  val r = job.await()
  print(if r is Error then "error" else r)
  val loose: AnyVal = dropped(number)
  if loose is Float64[] then
    push(loose, 9.0)
  print(toString(loose))
  var grown = dropped(record)
  range(0, 40).for(i => push(grown, record(i + 100)))
  print("${length(grown)} ${toString(grown.take(5))}")
  return null

print("bad ${all(40, 1)}")
moves()
"##;

const QUEUE_OUT: &str = r##"bad 0
[{"n": 37, "s": "r37"}, {"n": 38, "s": "r38"}, {"n": 39, "s": "r39"}] [{"n": 37, "f": 18.5}, {"n": 38, "f": 19.0}, {"n": 39, "f": 19.5}]
[{"n": 37, "s": "r37"}, {"n": 38, "s": "r38"}, {"n": 39, "s": "r39"}] [{"n": 37, "f": 18.5}, {"n": 38, "f": 19.0}, {"n": 39, "f": 19.5}] [55.5, 57.0, 58.5] [37, [38], "u39"]
[55.5, 57.0, 58.5, 9.0]
43 [{"n": 37, "s": "r37"}, {"n": 38, "s": "r38"}, {"n": 39, "s": "r39"}, {"n": 100, "s": "r100"}, {"n": 101, "s": "r101"}]"##;

/// Each operation on a list cut from the front in place gives what it gives on a held copy, over
/// every element kind, and such a list can be frozen, sent to a thread, viewed and grown again.
#[test]
fn test_a_list_dropped_from_the_front_behaves_like_a_copy() {
    let expected: Vec<&str> = QUEUE_OUT.lines().collect();
    assert_eq!(run_rc_exact(QUEUE_SRC), expected);
    if let Some(out) = run_asan_case(QUEUE_SRC, true, true) {
        assert_eq!(out, expected);
    }
    assert_no_per_call_leak(
        |n| QUEUE_SRC.replace("all(40, 1)", &format!("all({n} / 30, 1)")),
        "queue",
    );
}

const GAP_SRC: &str = r##"import { print } from "std/io"
import { range, for, drop, reduce } from "std/iter"
import { toString } from "std/string"
import { length, push } from "std/array"
import { toJson } from "std/json"
import { worker, request, close, frozen } from "std/async"

type R = { "n": Int32, "s": String }

val dropped = <T>(make: (Int32) => T): T[] =>
  var q: T[] = []
  range(0, 40).for(i => push(q, make(i)))
  range(0, 37).for(i => q = q.drop(1))
  return q

val word = (i: Int32): String => "w${i}"
val number = (i: Int32): Float64 => i * 1.5
val record = (i: Int32): R => { "n": i, "s": "r${i}" }

val main = (): Null =>
  val w = worker((xs: R[]): String =>
    push(xs, record(1))
    return toString(xs), () => null)
  val records = dropped(record)
  val reply = request(w, records)
  print(if reply is Error then "error" else reply)
  close(w)
  print(toString(records))
  val words: String[] = frozen(dropped(word))
  val packed: R[] = frozen(dropped(record))
  print("${toString(words)} ${toString(packed)}")
  print("${toJson(dropped(word))} ${toJson(dropped(number))} ${toJson(dropped(record))}")
  val loose: AnyVal = dropped(number)
  if loose is Float64[] then
    push(loose, 9.0)
  print(toString(loose))
  val mixed: AnyVal = dropped(record)
  if mixed is R[] then
    push(mixed, record(2))
  print(toString(mixed))
  return null

main()
"##;

const GAP_OUT: &str = r##"[{"n": 37, "s": "r37"}, {"n": 38, "s": "r38"}, {"n": 39, "s": "r39"}, {"n": 1, "s": "r1"}]
[{"n": 37, "s": "r37"}, {"n": 38, "s": "r38"}, {"n": 39, "s": "r39"}]
["w37", "w38", "w39"] [{"n": 37, "s": "r37"}, {"n": 38, "s": "r38"}, {"n": 39, "s": "r39"}]
["w37","w38","w39"] [55.5,57.0,58.5] [{"n":37,"s":"r37"},{"n":38,"s":"r38"},{"n":39,"s":"r39"}]
[55.5, 57.0, 58.5, 9.0]
[{"n": 37, "s": "r37"}, {"n": 38, "s": "r38"}, {"n": 39, "s": "r39"}, {"n": 2, "s": "r2"}]"##;

/// A list with free slots in front of its elements is sent to a worker, frozen, written as JSON and
/// converted from `AnyVal` like any other.
#[test]
fn test_a_list_with_a_front_gap_is_sent_frozen_written_and_converted() {
    let expected: Vec<&str> = GAP_OUT.lines().collect();
    assert_eq!(run_rc_exact(GAP_SRC), expected);
    if let Some(out) = run_asan_case(GAP_SRC, true, true) {
        assert_eq!(out, expected);
    }
}

const MERGES: &str = r#"import { print } from "std/io"
import { range, for, reduce, map } from "std/iter"
import { length, push } from "std/array"
import { keys, merge, omit } from "std/object"
import { async, await } from "std/async"
import { toString } from "std/string"

type R = { "n": Int32, "s": String }
type M = { String: Int32 }

val constA: M = { "z": 1, "a": 2 }
var sharedMap: M = { "q": 1 }

val one = (k: String, v: Int32): M =>
  val m: M = {}
  m[k] = v
  return m

val once = (): Null =>
  val a: M = { "x": 1, "y": 2, "w": 3 }
  val b: M = { "y": 20, "v": 40 }
  print(merge(a, b))
  print(merge(b, a))
  print(a.merge(a))
  print(a)
  print(b)
  val empty: M = {}
  print(merge(empty, a))
  print(merge(a, empty))
  print(merge(empty, empty))
  print(merge(constA, b))
  print(constA)
  print(merge(sharedMap, b))
  print(sharedMap)
  val big: M = range(0, 40).reduce(one("k0", 0), (acc, i) => merge(acc, one("k${i}", i)))
  val cut = big.omit(range(0, 30).map(i => "k${i}"))
  print(merge(cut, a))
  print(merge(a, cut))
  print(length(keys(cut)))
  val history: M[] = []
  val last = range(0, 4).reduce(a, (acc, i) =>
    history.push(acc)
    return merge(acc, one("h${i}", i))
  )
  print(history)
  print(last)
  print(a)
  var cur: M = { "c": 0 }
  val held = cur
  range(0, 3).for(i => cur = merge(cur, one("c${i}", i)))
  print(held)
  print(cur)
  var self: M = { "s": 1 }
  range(0, 3).for(i => self = merge(self, self))
  print(self)
  var rev: M = { "r": 1 }
  range(0, 3).for(i => rev = merge(one("p${i}", i), rev))
  print(rev)
  val recs: { String: R } = { "a": { "n": 1, "s": "s${1}" } }
  val more: { String: R } = { "b": { "n": 2, "s": "s${2}" } }
  val both = merge(recs, more)
  print(both)
  print(recs)
  print(more)
  var acc: { String: R } = {}
  range(0, 3).for(i =>
    val x: { String: R } = {}
    x["r${i % 2}"] = { "n": i, "s": "t${i}" }
    acc = merge(acc, x)
  )
  print(acc)
  val strs: { String: String[] } = { "a": ["p${1}"] }
  val strs2 = merge(strs, strs)
  print(strs2)
  print(strs)
  val unions: { String: Int32 | String | Null } = { "n": null, "s": "u${1}", "i": 1 }
  val over: { String: Int32 | String | Null } = { "i": null }
  print(merge(unions, over))
  val dyn: { String: AnyVal } = { "l": [1, 2], "o": { "p": 1 } }
  print(merge(dyn, dyn))
  val viaValue = [merge(a, b), merge(b, b)]
  print(viaValue)
  val f: (M, M) => M = (x, y) => merge(x, y)
  print(f(a, b))
  val t = async(() => merge(constA, a))
  print(toString(t.await()))

range(0, ROUNDS).for(_ => once())
"#;

const MERGED: &[&str] = &[
    r#"{"x": 1, "y": 20, "w": 3, "v": 40}"#,
    r#"{"y": 2, "v": 40, "x": 1, "w": 3}"#,
    r#"{"x": 1, "y": 2, "w": 3}"#,
    r#"{"x": 1, "y": 2, "w": 3}"#,
    r#"{"y": 20, "v": 40}"#,
    r#"{"x": 1, "y": 2, "w": 3}"#,
    r#"{"x": 1, "y": 2, "w": 3}"#,
    r#"{}"#,
    r#"{"z": 1, "a": 2, "y": 20, "v": 40}"#,
    r#"{"z": 1, "a": 2}"#,
    r#"{"q": 1, "y": 20, "v": 40}"#,
    r#"{"q": 1}"#,
    r#"{"k30": 30, "k31": 31, "k32": 32, "k33": 33, "k34": 34, "k35": 35, "k36": 36, "k37": 37, "k38": 38, "k39": 39, "x": 1, "y": 2, "w": 3}"#,
    r#"{"x": 1, "y": 2, "w": 3, "k30": 30, "k31": 31, "k32": 32, "k33": 33, "k34": 34, "k35": 35, "k36": 36, "k37": 37, "k38": 38, "k39": 39}"#,
    r#"10"#,
    r#"[{"x": 1, "y": 2, "w": 3}, {"x": 1, "y": 2, "w": 3, "h0": 0}, {"x": 1, "y": 2, "w": 3, "h0": 0, "h1": 1}, {"x": 1, "y": 2, "w": 3, "h0": 0, "h1": 1, "h2": 2}]"#,
    r#"{"x": 1, "y": 2, "w": 3, "h0": 0, "h1": 1, "h2": 2, "h3": 3}"#,
    r#"{"x": 1, "y": 2, "w": 3}"#,
    r#"{"c": 0}"#,
    r#"{"c": 0, "c0": 0, "c1": 1, "c2": 2}"#,
    r#"{"s": 1}"#,
    r#"{"p2": 2, "p1": 1, "p0": 0, "r": 1}"#,
    r#"{"a": {"n": 1, "s": "s1"}, "b": {"n": 2, "s": "s2"}}"#,
    r#"{"a": {"n": 1, "s": "s1"}}"#,
    r#"{"b": {"n": 2, "s": "s2"}}"#,
    r#"{"r0": {"n": 2, "s": "t2"}, "r1": {"n": 1, "s": "t1"}}"#,
    r#"{"a": ["p1"]}"#,
    r#"{"a": ["p1"]}"#,
    r#"{"n": null, "s": "u1", "i": null}"#,
    r#"{"l": [1, 2], "o": {"p": 1}}"#,
    r#"[{"x": 1, "y": 20, "w": 3, "v": 40}, {"y": 20, "v": 40}]"#,
    r#"{"x": 1, "y": 20, "w": 3, "v": 40}"#,
    r#"{"z": 1, "a": 2, "x": 1, "y": 2, "w": 3}"#,
    r#"{"x": 1, "y": 20, "w": 3, "v": 40}"#,
    r#"{"y": 2, "v": 40, "x": 1, "w": 3}"#,
    r#"{"x": 1, "y": 2, "w": 3}"#,
    r#"{"x": 1, "y": 2, "w": 3}"#,
    r#"{"y": 20, "v": 40}"#,
    r#"{"x": 1, "y": 2, "w": 3}"#,
    r#"{"x": 1, "y": 2, "w": 3}"#,
    r#"{}"#,
    r#"{"z": 1, "a": 2, "y": 20, "v": 40}"#,
    r#"{"z": 1, "a": 2}"#,
    r#"{"q": 1, "y": 20, "v": 40}"#,
    r#"{"q": 1}"#,
    r#"{"k30": 30, "k31": 31, "k32": 32, "k33": 33, "k34": 34, "k35": 35, "k36": 36, "k37": 37, "k38": 38, "k39": 39, "x": 1, "y": 2, "w": 3}"#,
    r#"{"x": 1, "y": 2, "w": 3, "k30": 30, "k31": 31, "k32": 32, "k33": 33, "k34": 34, "k35": 35, "k36": 36, "k37": 37, "k38": 38, "k39": 39}"#,
    r#"10"#,
    r#"[{"x": 1, "y": 2, "w": 3}, {"x": 1, "y": 2, "w": 3, "h0": 0}, {"x": 1, "y": 2, "w": 3, "h0": 0, "h1": 1}, {"x": 1, "y": 2, "w": 3, "h0": 0, "h1": 1, "h2": 2}]"#,
    r#"{"x": 1, "y": 2, "w": 3, "h0": 0, "h1": 1, "h2": 2, "h3": 3}"#,
    r#"{"x": 1, "y": 2, "w": 3}"#,
    r#"{"c": 0}"#,
    r#"{"c": 0, "c0": 0, "c1": 1, "c2": 2}"#,
    r#"{"s": 1}"#,
    r#"{"p2": 2, "p1": 1, "p0": 0, "r": 1}"#,
    r#"{"a": {"n": 1, "s": "s1"}, "b": {"n": 2, "s": "s2"}}"#,
    r#"{"a": {"n": 1, "s": "s1"}}"#,
    r#"{"b": {"n": 2, "s": "s2"}}"#,
    r#"{"r0": {"n": 2, "s": "t2"}, "r1": {"n": 1, "s": "t1"}}"#,
    r#"{"a": ["p1"]}"#,
    r#"{"a": ["p1"]}"#,
    r#"{"n": null, "s": "u1", "i": null}"#,
    r#"{"l": [1, 2], "o": {"p": 1}}"#,
    r#"[{"x": 1, "y": 20, "w": 3, "v": 40}, {"y": 20, "v": 40}]"#,
    r#"{"x": 1, "y": 20, "w": 3, "v": 40}"#,
    r#"{"z": 1, "a": 2, "x": 1, "y": 2, "w": 3}"#,
];

fn merges(rounds: u32) -> String {
    MERGES.replace("ROUNDS", &rounds.to_string())
}

/// `merge` may extend its first map only when nothing else can see it, and copies the tables of a
/// map it cannot extend: keys, their order and the winning values are those of an insert per key.
#[test]
fn test_merging_keeps_order_and_never_changes_a_map_held_elsewhere() {
    assert_eq!(run_env(&merges(2), &[("LIN_VERIFY_RC", "exact"), ("LIN_VERIFY_IMMUT", "1")]), MERGED);
    if let Some(out) = run_asan_case(&merges(2), true, true) {
        assert_eq!(out, MERGED);
    }
    assert_no_per_call_leak(merges, "merges");
}
