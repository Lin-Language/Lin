// A list read from a field, list or map takes no reference of its own across a write into that same list.
// These are the writes that must still take one.

use super::*;

/// The value written, or what computes it, replaces or grows the slot the list was read from.
const SLOT_REPLACED: &str = r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { push, length, set } from "std/array"
import { toString } from "std/string"

type A = { "history": Int32[], "names": String[] }
type G = String[][]

val replaceHistory = (a: A, n: Int32): Int32 =>
  a["history"] = [n]
  return n

val replaceRow = (g: G, i: Int32): String =>
  g[i] = ["new${toString(i)}"]
  return "v${toString(i)}"

val grow = (g: G): String =>
  range(0, 100).for(k => g.push(["g${toString(k)}"]))
  return "grown"

val apply = (f: () => String): String => f()

var global: G = [["g0", "g1"]]
val replaceGlobal = (): String =>
  global = [["other"]]
  return "x"

val round = (n: Int32): String =>
  val a: A = { "history": [n], "names": ["a${toString(n)}"] }
  val other = a
  a["history"].push(replaceHistory(a, n + 1))
  a["history"].push(replaceHistory(other, n + 2))
  a["names"].push(apply(() =>
    other["names"] = ["r${toString(n)}"]
    return "after"
  ))
  val rename = (): String =>
    a["names"] = ["s${toString(n)}"]
    return "t"
  a["names"][0] = if n >= 0 then rename() else "u"

  val g: G = [["a${toString(n)}", "b"], ["c", "d"]]
  val alias = g
  g[0][1] = replaceRow(g, 0)
  g[0][0] = replaceRow(alias, 0)
  g[1].push(replaceRow(g, 1))
  g[1].set(0, replaceRow(alias, 1))
  g[0][0] = apply(() => replaceRow(alias, 0))
  g[1][0] = grow(g)
  g[0].push(grow(alias))
  g[0][0] = g[0][0]
  g[1].push(g[1][0])
  range(0, 2).for(i => range(0, g[i].length()).for(j => g[i][j] = "${g[i][j]}."))
  range(0, 2).for(i => g[i].push(replaceRow(g, i)))

  val held: G = [["h${toString(n)}"]]
  val row = held[0]
  row.push(replaceRow(held, 0))
  row[0] = replaceRow(held, 0)

  val m: { String: String[] } = { "k": ["m${toString(n)}"] }
  m["k"] = ["m${toString(n)}"]
  val drop = (): String =>
    m["k"] = ["dropped"]
    return "kept"
  if m["k"] != null then m["k"].push(drop())

  global = [["g0${toString(n)}", "g1"]]
  global[0][1] = replaceGlobal()

  val self: AnyVal[] = [n]
  self.push(self)
  val inner = self[1]
  if inner is AnyVal[] then
    inner[1] = "cut"
    inner.push("tail${toString(n)}")

  val cyc: AnyVal[] = [["z${toString(n)}"]]
  val z = cyc[0]
  if z is AnyVal[] then
    z.push(cyc)
    z[1] = 0

  return "${a} ${g[0]} ${g[1]} ${held} ${row} ${m["k"]} ${global} ${self} ${cyc}"

range(0, 3).for(i => print(round(i)))
"#;

/// A callee, or a generic or `AnyVal` store, reaches the container the list was read from.
const CONTAINER_HANDED_ON: &str = r#"import { print } from "std/io"
import { push, set, length } from "std/array"
import { toString } from "std/string"

type G = String[][]
type H = String[][][]

val swapThenPush = (row: String[], g: G, n: Int32): Null =>
  g[0] = ["x${toString(n)}"]
  row.push("y${toString(n)}")

val pushThenSwap = (g: G, row: String[], n: Int32): Null =>
  row.push("p${toString(n)}")
  g[0] = ["q${toString(n)}"]
  row.push("s${toString(n)}")

val put = <T>(xs: T[], x: T): Null =>
  xs.push(x)

val replaceFirst = <T>(xs: T[], x: T): Null =>
  xs[0] = x

val viaAny = (a: AnyVal, n: Int32): Null =>
  a[0] = ["any${toString(n)}"]

// pushes into each in turn, handing itself the two the other way round
val turns = (a: String[], b: String[], n: Int32): Null =>
  if n == 0 then return null
  a.push("t${toString(n)}")
  return turns(b, a, n - 1)

val turnsGrid = (row: String[], other: G, n: Int32): Null =>
  if n == 0 then
    other[0] = ["end"]
    return null
  row.push("u${toString(n)}")
  return turnsGrid(row, other, n - 1)

val handed = (n: Int32): String =>
  val g: G = [["a${toString(n)}"]]
  val row = g[0]
  swapThenPush(row, g, n)
  val one = "${row} ${g}"
  val g2: G = [["b${toString(n)}"]]
  swapThenPush(g2[0], g2, n)
  val row3 = g2[0]
  pushThenSwap(g2, row3, n)
  val two = "${row3} ${g2}"
  val h: H = [[["c${toString(n)}"]]]
  val inner = h[0][0]
  val outer = h[0]
  swapThenPush(inner, outer, n)
  val three = "${inner} ${outer} ${h}"
  val h2: H = [[["d${toString(n)}"]]]
  swapThenPush(h2[0][0], h2[0], n)
  return "${one} | ${two} | ${three} | ${h2}"

val named = (n: Int32): String =>
  val g: G = [["a${toString(n)}"]]
  val row = g[0]
  val same = g[0]
  row.push("r")
  same.push("s")
  replaceFirst(g, ["new${toString(n)}"])
  row.push("after")
  same.push("after2")
  val one = "${row} ${same} ${g}"

  val h: G = [["b${toString(n)}"]]
  val kept = h[0]
  put(h, ["grown"])
  put(kept, "k")
  viaAny(h, n)
  put(kept, "k2")
  val two = "${kept} ${h}"

  val i: G = [["c${toString(n)}"]]
  val first = i[0]
  val v: AnyVal = i
  v[0] = ["through${toString(n)}"]
  first.push("f")
  val three = "${first} ${i}"

  val t: G = [["d${toString(n)}"], ["e${toString(n)}"]]
  turns(t[0], t[1], 3)
  val u: G = [["w${toString(n)}"]]
  val held = u[0]
  turnsGrid(held, u, 2)
  held.push("still")
  return "${one} | ${two} | ${three} | ${t} | ${held} ${u}"

print(handed(1))
print(named(1))
"#;

fn check(source: &str, want: &[&str]) {
    assert_eq!(run(source), want);
    if let Some(out) = run_asan_case(source, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_a_write_whose_value_replaces_the_slot_keeps_the_list_under_asan() {
    check(
        SLOT_REPLACED,
        &[
            r#"{"history": [2], "names": ["s0"]} ["new0"] ["new1"] [["new0"]] ["v0", "v0"] ["dropped"] [["other"]] [0, "cut", "tail0"] [["z0", 0]]"#,
            r#"{"history": [3], "names": ["s1"]} ["new0"] ["new1"] [["new0"]] ["v0", "v0"] ["dropped"] [["other"]] [1, "cut", "tail1"] [["z1", 0]]"#,
            r#"{"history": [4], "names": ["s2"]} ["new0"] ["new1"] [["new0"]] ["v0", "v0"] ["dropped"] [["other"]] [2, "cut", "tail2"] [["z2", 0]]"#,
        ],
    );
}

#[test]
fn test_a_write_that_reaches_the_container_of_a_list_keeps_the_list_under_asan() {
    check(
        CONTAINER_HANDED_ON,
        &[
            r#"["a1", "y1"] [["x1"]] | ["x1", "p1", "s1"] [["q1"]] | ["c1", "y1"] [["x1"]] [[["x1"]]] | [[["x1"]]]"#,
            r#"["a1", "r", "s", "after", "after2"] ["a1", "r", "s", "after", "after2"] [["new1"]] | ["b1", "k", "k2"] [["any1"], ["grown"]] | ["c1", "f"] [["through1"]] | [["d1", "t3", "t1"], ["e1", "t2"]] | ["w1", "u2", "u1", "still"] [["end"]]"#,
        ],
    );
}

fn accounts_program(n: u32) -> String {
    format!(
        r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ push, length }} from "std/array"

type Account = {{ "balance": Int32, "history": Int32[], "notes": String[] }}

val apply = (a: Account, amt: Int32): Null =>
  a["balance"] = a["balance"] + amt
  a["history"].push(amt)
  a["notes"].push("n")

val fill = (m: Float64[][], n: Int32): Null =>
  range(0, n).for(i => range(0, n).for(j => m[i][j] = m[i][j] + 1.0))

var out = 0
range(0, {n}).for(r =>
  val a: Account = {{ "balance": 0, "history": [], "notes": [] }}
  apply(a, r)
  apply(a, 1)
  val m: Float64[][] = [[0.0, 1.0], [2.0, 3.0]]
  fill(m, 2)
  out = out + a["history"].length() + a["notes"].length()
)
print("${{out}}")
"#
    )
}

#[test]
fn test_a_write_into_a_list_read_from_a_record_or_list_takes_no_reference() {
    let ir = build_ir(&accounts_program(3));
    for function in ["apply", "fill"] {
        let body = ir_function(&ir, function);
        assert!(!body.contains("rcret_inc") && !body.contains("@lin_array_release("), "a reference is taken:\n{body}");
    }
    assert_eq!(run(&accounts_program(3)), vec!["12"]);
    assert_no_per_call_leak(accounts_program, "write_hold");
}
