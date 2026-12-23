// Integer-literal and string-literal unions are held as plain `Int32` / `String` after type
// checking (PERFORMANCE.md § Literal-union erasure, `lin_ir::lit_erase`). Every program here is built twice, with and without the
// erasure (`LIN_NO_LIT_ERASE=1`), and both builds must print exactly the expected lines: the
// representation is invisible to the program.

use super::*;

fn build_run(source: &str, legacy: bool) -> Vec<String> {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src = ws.join(format!("target/lit_union_{}_{}.lin", std::process::id(), id));
    let bin = ws.join(format!("target/lit_union_{}_{}", std::process::id(), id));
    fs::write(&src, source).unwrap();
    let mut cmd = Command::new(ws.join("target/debug/lin"));
    cmd.args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws);
    if legacy {
        cmd.env("LIN_NO_LIT_ERASE", "1");
    }
    let compile = cmd.output().expect("run `cargo build -p lin` first");
    let _ = fs::remove_file(&src);
    assert!(
        compile.status.success(),
        "compilation failed:\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&compile.stderr),
        String::from_utf8_lossy(&compile.stdout)
    );
    let run = Command::new(&bin).output().expect("run binary");
    let _ = fs::remove_file(&bin);
    assert!(run.status.success(), "runtime error: {}", String::from_utf8_lossy(&run.stderr));
    String::from_utf8_lossy(&run.stdout).lines().filter(|l| !l.is_empty()).map(String::from).collect()
}

fn check(source: &str, expected: &[&str]) {
    let erased = build_run(source, false);
    assert_eq!(erased, expected, "erased build");
    let legacy = build_run(source, true);
    assert_eq!(legacy, expected, "legacy (boxed union) build");
}

/// Print, interpolation, widening, `match`, equality across two unions, generics, closures, records, arrays, record-keyed-by-union, JSON, `AnyVal`, `Null`-unions and thread transfer for `0 | 1 | ... | 6`.
#[test]
fn integer_literal_union_boundaries() {
    check(
        r####"import { print } from "std/io"
import { toJson, fromJson } from "std/json"
import { async, await } from "std/async"
import { map, filter, reduce, while } from "std/iter"
import { push, length } from "std/array"

type Dow = 0 | 1 | 2 | 3 | 4 | 5 | 6
type Level = 10 | 20 | 30
type Level2 = 10 | 20
type Sc = { "dow": Dow, "n": Int32 }
type Days = { Dow: Boolean }
type Bag = { Dow: Int32 }

val describe = (d: Dow): String =>
  return match d
    is 0 => "sun"
    is 6 => "sat"
    else => "week"

val next = (d: Dow): Dow => if d == 6 then 0 else (if d == 5 then 6 else if d == 4 then 5 else if d == 3 then 4 else if d == 2 then 3 else if d == 1 then 2 else 1)

val widen = (d: Dow): Int32 => d
val widen64 = (d: Dow): Int64 => d
val ident = <T>(x: T): T => x
val twice = <T>(x: T): T[] => [x, x]
val pickLevel = (l: Level2): Level => l
val same = (a: Level, b: Level2): Boolean => a == b
val maybe = (i: Int32): Dow | Null => if i < 0 then null else (if i > 6 then 6 else 3)
val mkSc = (n: Int32, d: Dow): Sc => { "dow": d, "n": n }
val days: Days = { 0: true, 1: false, 2: true, 3: false, 4: true, 5: false, 6: true }
val bag: Bag = { 0: 10, 1: 11, 2: 12, 3: 13, 4: 14, 5: 15, 6: 16 }
val runs = (ds: Days, d: Dow): Boolean => ds[d]
val d3: Dow = 3

print(d3)
print("dow=${d3} next=${next(d3)}")
print(describe(0))
print(describe(d3))
print(describe(6))
print(widen(d3) + 1)
print(widen64(d3) + 1)
print(d3 == 3)
print(d3 != 4)
val sc = mkSc(1, 5)
print(sc)
print(sc["dow"])
print(toJson(sc))
val back = Sc.fromJson({ "dow": 2, "n": 9 })
print(back)
val bad = Sc.fromJson({ "dow": 9, "n": 9 })
match bad
  is Error => print("bad rejected")
  else => print("bad accepted")
val dd = Dow.fromJson(4)
print(dd)
val de = Dow.fromJson(8)
match de
  is Error => print("8 rejected")
  else => print("8 accepted")
print(ident(d3))
print(twice(d3))
print(runs(days, d3))
print(runs(days, 4))
print(days)
print(days[d3])
print(bag[d3])
print(bag[next(d3)])
print(maybe(-1))
print(maybe(1))
val m = maybe(2)
print(match m
  is Null => "null"
  else => "has ${m}")
print(same(10, 10))
print(same(20, 10))
val lv: Level = pickLevel(20)
print(lv)
val arr: Dow[] = [0, 1, 2, 3]
print(arr)
print(arr.map(x => widen(x) + 1))
print(arr.filter(x => widen(x) > 1))
print(arr.reduce(0, (a, x, i) => a + widen(x)))
print(length(arr))
val grid: Dow[][] = [[0, 1], [2, 3]]
print(grid)
val anyv: AnyVal = d3
print(anyv)
val unions: Dow | String = d3
print(unions)
val f = (cb: (Dow) => Dow, x: Dow): Dow => cb(x)
print(f(next, d3))
print(f(x => 6, d3))
val p = async(() => next(d3))
print(await(p))
val ps = async(() => mkSc(7, 4))
print(await(ps))
var cur: Dow = 0
var i = 0
while(() =>
  print(cur)
  cur = next(cur)
  i = i + 1
  return i < 4
)
val tup: [Dow, Dow] = [1, 2]
print(tup)
"####,
        &[
            "3",
            "dow=3 next=4",
            "sun",
            "week",
            "sat",
            "4",
            "4",
            "true",
            "true",
            "{\"dow\": 5, \"n\": 1}",
            "5",
            "{\"dow\":5,\"n\":1}",
            "{\"dow\": 2, \"n\": 9}",
            "bad rejected",
            "4",
            "8 rejected",
            "3",
            "[3, 3]",
            "false",
            "true",
            "{\"0\": true, \"1\": false, \"2\": true, \"3\": false, \"4\": true, \"5\": false, \"6\": true}",
            "false",
            "13",
            "14",
            "null",
            "3",
            "has 3",
            "true",
            "false",
            "20",
            "[0, 1, 2, 3]",
            "[1, 2, 3, 4]",
            "[2, 3]",
            "6",
            "4",
            "[[0, 1], [2, 3]]",
            "3",
            "3",
            "4",
            "6",
            "4",
            "{\"dow\": 4, \"n\": 7}",
            "0",
            "1",
            "2",
            "3",
            "[1, 2]",
        ],
    );
}

/// A string-literal union as a record field, array element, `match` subject, `AnyVal`, JSON and `Null` union.
#[test]
fn string_literal_union_boundaries() {
    check(
        r####"import { print } from "std/io"
import { toJson } from "std/json"
import { map } from "std/iter"
import { length } from "std/array"
import { trim } from "std/string"
type Kind = "num" | "op" | "lparen" | "rparen" | "bad"
type Tok = { "kind": Kind, "text": String }
val mk = (k: Kind, t: String): Tok => { "kind": k, "text": t }
val classify = (t: Tok): Int32 =>
  return match t["kind"]
    is "num" => 1
    is "op" => 2
    else => 0
val toks: Tok[] = [mk("num", "1"), mk("op", "+"), mk("lparen", "("), mk("bad", "?")]
val k: Kind = "op"
print(k)
print("k=${k} ${toks[0]["kind"]}")
print(toks)
print(toJson(toks))
print(toks[1]["kind"] == "op")
print(toks[1]["kind"] == k)
print(toks.map(t => classify(t)))
val anyv: AnyVal = k
print(anyv)
val u: Kind | Null = if length(toks) > 2 then "num" else null
print(u)
val kk: String = k
print(kk.trim())
val f = (x: Kind): Kind => x
print(f("rparen"))
print(f(k))
"####,
        &[
            "op",
            "k=op num",
            "[{\"kind\": \"num\", \"text\": \"1\"}, {\"kind\": \"op\", \"text\": \"+\"}, {\"kind\": \"lparen\", \"text\": \"(\"}, {\"kind\": \"bad\", \"text\": \"?\"}]",
            "[{\"kind\":\"num\",\"text\":\"1\"},{\"kind\":\"op\",\"text\":\"+\"},{\"kind\":\"lparen\",\"text\":\"(\"},{\"kind\":\"bad\",\"text\":\"?\"}]",
            "true",
            "true",
            "[1, 2, 0, 0]",
            "op",
            "num",
            "op",
            "rparen",
            "op",
        ],
    );
}

/// Generics instantiated at literal unions, literal unions inside sum variants, typed maps, `fromJson` validation (an out-of-set value is still rejected) and values moved to another thread.
#[test]
fn literal_unions_in_generics_sums_maps_json_and_threads() {
    check(
        r####"import { print } from "std/io"
import { toJson, fromJson } from "std/json"
import { async, await } from "std/async"
import { map, filter } from "std/iter"
import { length, push } from "std/array"
import { keys } from "std/object"

type Kind = "num" | "op" | "lparen"
type Dow = 0 | 1 | 2
type Tok = { "kind": Kind, "text": String }
type Circle = { "t": "circle", "r": Int32, "tag": Kind }
type Square = { "t": "square", "s": Int32, "tag": Kind }
type Shape = Circle | Square
type Hits = { String: Int32 }
type ByKind = { Kind: Int32 }
type Cell = { "d": Dow, "k": Kind }

val ident = <T>(x: T): T => x
val pairUp = <T>(a: T, b: T): T[] => [a, b]
val firstOf = <T>(xs: T[]): T => xs[0]
val tag = (s: Shape): Kind => s["tag"]
val area = (s: Shape): Int32 =>
  return match s
    is Circle => s["r"] * 3
    is Square => s["s"] * s["s"]
val kinds: Kind[] = ["num", "op", "num", "lparen"]
val hits: Hits = { "num": 1, "op": 2 }
val bk: ByKind = { "num": 5, "op": 6, "lparen": 7 }
val k: Kind = "op"
val bump = (h: Hits, key: String): Int32 => (h[key] ?? 0) + 1

print(ident(k))
print(pairUp(k, "num"))
print(firstOf(kinds))
print(ident(2))
val d2: Dow = 2
print(pairUp(d2, 0))
print(firstOf([d2, 1]))
print(tag({ "t": "circle", "r": 2, "tag": "op" }))
print(area({ "t": "circle", "r": 2, "tag": "op" }))
print(area({ "t": "square", "s": 3, "tag": "num" }))
print(hits["op"])
print(bump(hits, "lparen"))
print(bump(hits, k))
print(bk[k])
print(bk)
print(keys(hits))
val cell: Cell = { "d": 1, "k": "num" }
print(cell)
print(toJson(cell))
val c2 = Cell.fromJson({ "d": 2, "k": "op" })
print(c2)
val c3 = Cell.fromJson({ "d": 2, "k": "nope" })
print(match c3
  is Error => "err"
  else => "ok")
val k2 = Kind.fromJson("lparen")
print(k2)
val k3 = Kind.fromJson("zzz")
print(match k3
  is Error => "kerr"
  else => "kok")
val spawn = (c: Cell, kk: Kind) => async(() => { "c": c, "k": kk })
print(await(spawn(cell, k)))
val spawnK = (xs: Kind[]) => async(() => xs.map(x => x))
print(await(spawnK(kinds)))
val joined = kinds.filter(x => x == "num")
print(joined)
var acc: Kind[] = []
push(acc, "op")
push(acc, k)
print(acc)
print("${k}|${d2}|${cell["k"]}|${cell["d"]}")
val isOp = (x: Kind): Boolean => x == "op"
print(kinds.map(isOp))
val any1: AnyVal = cell
print(any1)
val any2: AnyVal = k
print(any2)
val nk: Kind | Null = null
print(nk)
val nd: Dow | Null = 1
print(nd)
print(match nd
  is Null => "n"
  else => "v${nd}")
"####,
        &[
            "op",
            "[\"op\", \"num\"]",
            "num",
            "2",
            "[2, 0]",
            "2",
            "op",
            "6",
            "9",
            "2",
            "1",
            "3",
            "6",
            "{\"num\": 5, \"op\": 6, \"lparen\": 7}",
            "[\"num\", \"op\"]",
            "{\"d\": 1, \"k\": \"num\"}",
            "{\"d\":1,\"k\":\"num\"}",
            "{\"d\": 2, \"k\": \"op\"}",
            "err",
            "lparen",
            "kerr",
            "{\"c\": {\"d\": 1, \"k\": \"num\"}, \"k\": \"op\"}",
            "[\"num\", \"op\", \"num\", \"lparen\"]",
            "[\"num\", \"num\"]",
            "[\"op\", \"op\"]",
            "op|2|num|1",
            "[false, true, false, false]",
            "{\"d\": 1, \"k\": \"num\"}",
            "op",
            "null",
            "1",
            "v1",
        ],
    );
}

/// A record sum with a literal-union field, reached through a recursive `Named` child and a
/// `Cursor | Failure` result, must compile in seconds. The sum-eligibility predicates recurse
/// through the nested sums of such a type, and without memoisation the compile took minutes (the
/// CI slowdown after literal-union erasure landed).
#[test]
fn recursive_sum_with_literal_union_field_compiles_promptly() {
    for field in [r#""+" | "-""#, "1 | 2"] {
        let source = format!(
            r####"import {{ print }} from "std/io"
type Failure = {{ "type": "failure", "error": String }}
type Success<T> = {{ "type": "success", "value": T }}
type Op = {field}
type Num = {{ "kind": "num", "value": Int32 }}
type Bin = {{ "kind": "bin", "op": Op, "left": Ast, "right": Ast }}
type Ast = Num | Bin
type Cursor = {{ "type": "cursor", "node": Ast, "pos": Int32 }}
type Step = Cursor | Failure
type Parsed = Success<Ast> | Failure
val step = (n: Int32): Step =>
  return if n > 0 then
    {{ "type": "cursor", "node": {{ "kind": "num", "value": n }}, "pos": n }}
  else
    {{ "type": "failure", "error": "x" }}
val parse = (n: Int32): Parsed =>
  val result = step(n)
  return match result
    is Failure => result
    else => {{ "type": "success", "value": result["node"] }}
print(parse(1)["type"])
"####
        );
        let started = std::time::Instant::now();
        let out = build_run(&source, false);
        assert_eq!(out, ["success"]);
        assert!(started.elapsed().as_secs() < 60, "compile took {:?}", started.elapsed());
    }
}

#[test]
fn test_int_literal_narrowing_is_usable_as_its_number_type() {
    assert_eq!(run(r##"import { print } from "std/io"
val f = (a: Int32): Int32 =>
  if a == 0 then
    if a > 0 then 1 else 2
  else 3
val g = (a: Int32): Int32 =>
  match a
    is 0 => if a > 0 then 1 else a + 5
    else => 3
print("${f(0)} ${g(0)}")
val h = (a: Int32, b: Float64): Float64 =>
  match a
    is 1 => (if a >= 1 then 1.0 else 0.5) + a * 2 - a / 2 + (if a < b then 10.0 else 20.0)
    else => b
print("${h(0, 1.5)} ${h(1, 0.5)}")
"##), vec!["2 5", "1.5 23.0"]);
}

#[test]
fn test_int_literal_narrowing_in_arithmetic_and_arguments() {
    assert_eq!(run(r##"import { print } from "std/io"
val takes = (n: Int32): Int32 => n * 2
val takes64 = (n: Int64): Int64 => n
val f = (a: Int32, b: Float64, c: Int64): Float64 =>
  var s = 0.0
  if a == 0 then
    s = s + (if a > 0 then 1.0 else 2.0)
    s = s + (if a <= 0 then 1.0 else 2.0)
    s = s + (a * 3 - a / 2 + a % 2)
    val arr = [a, a + 1]
    s = s + takes(a) + (arr[0] - 1)
    s = s + (if a < b then 10.0 else 20.0) + (if b > a then 100.0 else 200.0)
  if c == 7 then
    s = s + takes64(c) + (c * 2)
    s = s + (if c < 9 then 1000.0 else 2000.0)
  return s
print("${f(0, 1.5, 7)}")
"##), vec!["1133.0"]);
}

/// A literal union with a member outside `Int32` is held as `Int64`: values at and around the `Int32` and `Int64` limits, negative members, interpolation, comparison, arithmetic, bitwise operators, widening in and out, default arguments, generics and mixed unions.
#[test]
fn wide_literal_union_values_operators_and_widening() {
    check(
        r####"import { print } from "std/io"
import { toJson, fromJson } from "std/json"
import { async, await } from "std/async"
import { map, filter, reduce, for } from "std/iter"
import { push, length } from "std/array"
import { keys } from "std/object"

type Big = 1 | 5000000000
type Edge = 2147483647 | 2147483648
type Low = -2147483648 | -2147483649
type Lim = -9223372036854775807 | 9223372036854775807
type Wide = 1 | 2 | 5000000000
type Rec = { "v": Big, "n": Int32 }
type Mixed = 5000000000 | "x" | Null
type MixF = 5000000000 | Float64
type MixI = 5000000000 | Int32
type MixS = 1 | 5000000000 | Null

val ident = <T>(x: T): T => x
val twice = <T>(x: T): T[] => [x, x]
val dflt = (b: Big = 5000000000): Big => b
val up = (w: Wide): Int64 => w
val toWide = (b: 1 | 2): Wide => b
val e: Edge = 2147483648
val e2: Edge = 2147483647
val l: Low = -2147483649
val l2: Low = -2147483648
val m1: Lim = 9223372036854775807
val m2: Lim = -9223372036854775807
print(e)
print(e2)
print(l)
print(l2)
print(m1)
print(m2)
print("${e} ${e2} ${l} ${l2}")
print(e > e2)
print(e == 2147483648)
print(e != e2)
print(l < l2)
print(e - e2)
print(e + 1)
print(l - 1)
print(e2 * 2)
print(m1 - 1)
print(e % 7)
print(e / 3)
print(e | 1)
print(e ^ e2)
print(e >> 4)
print(e << 4)
val b: Big = 5000000000
val s: Big = 1
print(dflt())
print(dflt(1))
print(ident(b))
print(ident(s))
print(twice(b))
print(up(toWide(2)))
print(up(5000000000))
print(toWide(1))
val asInt: Int64 = b
val asInt2: Int64 = s
print(asInt + asInt2)
print(b + 0.5)
val r: Rec = { "v": b, "n": 3 }
print(r["v"])
print(toJson(r))
val r2 = Rec.fromJson({ "v": 5000000000, "n": 1 })
print(r2)
val r3 = Rec.fromJson({ "v": 1, "n": 1 })
print(r3)
val bj = Big.fromJson(5000000000)
print(bj)
print(toJson(b))
val arr: Big[] = [1, 5000000000, 1]
print(arr)
print(arr[1])
print(length(arr))
push(arr, 5000000000)
val arr2: Big[] = [1, 5000000000, 1, 5000000000]
print(arr2[3])
val tot = reduce(arr2, 0, (acc: Int64, x: Big) => acc + x)
print(tot)
for(arr2, (x: Big) => print(x))
val mm: { Big: String } = { 1: "one", 5000000000: "big" }
print(mm[5000000000])
print(mm[1])
val vm: { String: Big } = { "a": 5000000000, "b": 1 }
print(vm["a"])
print(vm["b"])
var acc: Big = 1
val setBig = (): Null =>
  acc = 5000000000
  null
setBig()
print(acc)
val mx: Mixed = 5000000000
print(mx)
val mx2: Mixed = "x"
print(mx2)
val mx3: Mixed = null
print(mx3)
print(mx is Int64)
print(mx2 is String)
val msd = (x: MixS): String =>
  match x
    is 1 => "one"
    is 5000000000 => "big"
    else => "null"
val ms1: MixS = 1
val ms2: MixS = 5000000000
val ms3: MixS = null
print(msd(ms1))
print(msd(ms2))
print(msd(ms3))
val mf: MixF = 5000000000
val mf2: MixF = 1.5
print(mf == 5000000000)
print(mf2)
val mi: MixI = b
val mi2: MixI = 7
print(mi)
print(mi2)
val any: AnyVal = b
print(any)
val back = Big.fromJson(any)
print(back)
val t = async(() => b + 1)
print(await(t))
"####,
        &[
            "2147483648",
            "2147483647",
            "-2147483649",
            "-2147483648",
            "9223372036854775807",
            "-9223372036854775807",
            "2147483648 2147483647 -2147483649 -2147483648",
            "true",
            "true",
            "true",
            "true",
            "1",
            "2147483649",
            "-2147483650",
            "4294967294",
            "9223372036854775806",
            "2",
            "715827882",
            "2147483649",
            "4294967295",
            "134217728",
            "34359738368",
            "5000000000",
            "1",
            "5000000000",
            "1",
            "[5000000000, 5000000000]",
            "2",
            "5000000000",
            "1",
            "5000000001",
            "5000000000.5",
            "5000000000",
            "{\"v\":5000000000,\"n\":3}",
            "{\"v\": 5000000000, \"n\": 1}",
            "{\"v\": 1, \"n\": 1}",
            "5000000000",
            "5000000000",
            "[1, 5000000000, 1]",
            "5000000000",
            "3",
            "5000000000",
            "10000000002",
            "1",
            "5000000000",
            "1",
            "5000000000",
            "big",
            "one",
            "5000000000",
            "1",
            "5000000000",
            "5000000000",
            "x",
            "null",
            "true",
            "true",
            "one",
            "big",
            "null",
            "true",
            "1.5",
            "5000000000",
            "7",
            "5000000000",
            "5000000000",
            "5000000001",
        ],
    );
}

/// `is` / `match` narrowing of a wide literal union down to one member, over a union, an `AnyVal` and a nullable.
#[test]
fn wide_literal_union_narrowing_and_anyval() {
    check(
        r####"import { print } from "std/io"
type Big = 1 | 5000000000
type Wide = 1 | 2 | 5000000000
val b: Big = 5000000000
val s: Big = 1
val a1: AnyVal = 5000000000
val a2: AnyVal = 1
val a3: AnyVal = 7
val a4: AnyVal = 4294967297
print(b is 5000000000)
print(s is 5000000000)
print(s is 1)
print(a1 is Big)
print(a2 is Big)
print(a3 is Big)
print(a4 is Big)
print(a1 is 5000000000)
print(a4 is 5000000000)
val d = (x: AnyVal): String =>
  match x
    is 5000000000 => "wide"
    is 1 => "one"
    else => "other"
print(d(a1))
print(d(a2))
print(d(a3))
print(d(a4))
val w = (x: Wide): String =>
  match x
    is 1 => "one"
    is 2 => "two"
    is 5000000000 => "big"
val w1: Wide = 2
print(w(w1))
print(w(b))
print(w(s))
val n = (x: Wide): String =>
  if x is 5000000000 then "big" else "small"
print(n(b))
print(n(w1))
val big2 = (x: Wide): Int64 =>
  match x
    is 5000000000 => x + 1
    else => 0
print(big2(b))
print(big2(w1))
val nl: Big | Null = null
print(nl is Null)
val nl2: Big | Null = 5000000000
print(nl2 is Null)
print(nl2 == 5000000000)
print(nl2 == null)
val m: { "a": Big | Null } = { "a": 5000000000 }
print(m["a"])
print(m["b"])
"####,
        &[
            "true",
            "false",
            "true",
            "true",
            "true",
            "false",
            "false",
            "true",
            "false",
            "wide",
            "one",
            "other",
            "other",
            "two",
            "big",
            "one",
            "big",
            "small",
            "5000000001",
            "0",
            "true",
            "false",
            "true",
            "false",
            "5000000000",
            "null",
        ],
    );
}

/// A wide literal union as a sum-variant field, tuple element, closure result and value returned from a thread.
#[test]
fn wide_literal_union_in_sums_closures_and_threads() {
    check(
        r####"import { print } from "std/io"
import { toJson } from "std/json"
import { async, await } from "std/async"
import { map } from "std/iter"
type Big = 1 | 5000000000
type Shape = { "kind": "a", "n": Big } | { "kind": "b", "m": Int32 }
val show = (s: Shape): String =>
  match s
    is { "kind": "a" } => "a ${s["n"]}"
    is { "kind": "b" } => "b ${s["m"]}"
val s1: Shape = { "kind": "a", "n": 5000000000 }
val s2: Shape = { "kind": "b", "m": 4 }
print(show(s1))
print(show(s2))
print(toJson(s1))
val b: Big = 5000000000
val fb = async(() => b)
print(await(fb))
val bs: Big[] = [b, 1]
val ms = map(bs, (x: Big) => x)
print(ms)
val tup: [Big, Int32] = [5000000000, 3]
print(tup)
print(tup[0])
val f = (x: Big): (() => Big) => () => x
print(f(5000000000)())
val g = (x: Big | String): String => "${x}"
print(g(b))
print(g("s"))
val o: { "k": Big | String } = { "k": 5000000000 }
print(o["k"])
"####,
        &[
            "a 5000000000",
            "b 4",
            "{\"kind\":\"a\",\"n\":5000000000}",
            "5000000000",
            "[5000000000, 1]",
            "[5000000000, 3]",
            "5000000000",
            "5000000000",
            "5000000000",
            "s",
            "5000000000",
        ],
    );
}

/// Ordering, arithmetic and bitwise operators read a wide literal union at `Int64`.
#[test]
fn wide_literal_union_is_an_operand() {
    check(
        r####"import { print } from "std/io"
type Big = 1 | 5000000000
val f = (b: Big, c: Big): Int64 => (b + c) * 2 - (b & 255) + (b >> 1)
print(f(5000000000, 1))
print(f(1, 1))
val g = (b: Big): Boolean => b > 3 && b >= 5000000000 && b != 1 && !(b < 2) && !(b <= 1)
print(g(5000000000))
print(g(1))
"####,
        &["12500000002", "3", "true", "false"],
    );
}

/// A wide literal union combines with `Float64` operands and widens into `Int64` parameters, results and records, and survives a thread boundary as an argument.
#[test]
fn wide_literal_union_widens_to_float_and_int64() {
    check(
        r####"import { print } from "std/io"
import { async, await } from "std/async"
type Big = 1 | 5000000000 | -5000000000
val half = (x: Float64): Float64 => x / 2.0
val wide = (x: Int64): Int64 => x * 2
val b: Big = 5000000000
val n: Big = -5000000000
val s: Big = 1
print(half(b + 0.0))
print(half(n + 0.0))
print(half(s + 0.0))
print(wide(b))
print(wide(n))
val r: { "f": Float64, "i": Int64 } = { "f": b + 0.0, "i": n }
print(r["f"])
print(r["i"])
val t = async(() => wide(n))
print(await(t))
"####,
        &["2500000000.0", "-2500000000.0", "0.5", "10000000000", "-10000000000", "5000000000.0", "-5000000000", "-10000000000"],
    );
}

const LIT_HEADER: &str = "import { print } from \"std/io\"\ntype Big = 1 | 5000000000\ntype Neg = -1 | 5\ntype Fit = 1 | 100\ntype Small = 1 | 2\ntype Wide = 1 | 2 | 5000000000\nval b: Big = 5000000000\nval ng: Neg = -1\nval ft: Fit = 100\n";

fn accepted(body: &str) -> bool {
    check_source(&format!("{LIT_HEADER}{body}\n")).0
}

/// A literal type or union with a member outside an integer type is not assignable to it, by any route; one
/// whose members all fit still is.
#[test]
fn wide_literal_union_is_not_assignable_to_a_narrower_integer() {
    let ints = ["Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64"];
    for t in ints {
        let holds_big = matches!(t, "Int64" | "UInt64");
        let routes = [
            ("parameter", format!("val f = (x: {t}): {t} => x\nprint(f(b))")),
            ("annotation", format!("val y: {t} = b\nprint(y)")),
            ("return", format!("val f = (): {t} => b\nprint(f())")),
            ("record field", format!("val r: {{ \"a\": {t} }} = {{ \"a\": b }}\nprint(r)")),
            ("array element", format!("val a: {t}[] = [b]\nprint(a)")),
            ("map value", format!("val m: {{ String: {t} }} = {{ \"k\": b }}\nprint(m)")),
            ("nullable", format!("val n: {t} | Null = b\nprint(n)")),
            ("default argument", format!("val f = (x: {t} = b): {t} => x\nprint(f())")),
            ("callback argument", format!("val g = (h: (Big) => {t}): {t} => h(b)\nprint(g((x: {t}) => x))")),
            ("generic result", format!("val id = <X>(x: X): X => x\nval y: {t} = id(b)\nprint(y)")),
        ];
        for (route, body) in routes {
            assert_eq!(accepted(&body), holds_big, "{t} via {route}: {body}");
        }
        let signed = t.starts_with("Int");
        assert!(accepted(&format!("val y: {t} = ft\nprint(y)")), "{t} must accept a fitting literal union");
        assert_eq!(accepted(&format!("val y: {t} = ng\nprint(y)")), signed, "{t} from a negative literal union");
    }
    assert!(!accepted("val a: Big[] = [b]\nval c: Int32[] = a\nprint(c)"));
    assert!(!accepted("val a: Big[] = [b]\nval c: Int64[] = a\nprint(c)"));
    assert!(!accepted("val f = (h: (Int8) => Big): Big => h(1)\nprint(f((x: Int8): Int32 => 1))"));
    assert!(!accepted("val f = (h: (Int32) => Int32): Int32 => h(1)\nprint(f((x: Big): Int32 => 1))"));
}

/// A mutable container is invariant in a literal element, value or field type whose storage width differs.
#[test]
fn literal_union_containers_are_invariant_when_width_differs() {
    let rejected = [
        "val xs: Small[] = [1, 2]\nval ys: Wide[] = xs\nprint(ys)",
        "val xs: Wide[] = [1, 2]\nval ys: Small[] = xs\nprint(ys)",
        "val xs: Small[][] = [[1]]\nval ys: Wide[][] = xs\nprint(ys)",
        "val xs: (Small | Null)[] = [1]\nval ys: (Wide | Null)[] = xs\nprint(ys)",
        "val a: { String: Small } = { \"v\": 1 }\nval b2: { String: Wide } = a\nprint(b2)",
        "val a: { \"v\": Small } = { \"v\": 1 }\nval r: { \"v\": Wide } = a\nprint(r)",
        "val a: { \"v\": Small | Null } = { \"v\": 1 }\nval r: { \"v\": Wide | Null } = a\nprint(r)",
        "val a: { \"v\": { \"w\": Small } } = { \"v\": { \"w\": 1 } }\nval r: { \"v\": { \"w\": Wide } } = a\nprint(r)",
        "val xs: Small[] = [1, 2]\nval ys: Int64[] = xs\nprint(ys)",
        "val xs: Small[] = [1, 2]\nval ys: (1 | 2 | 3)[] = xs\nprint(ys)",
        "val xs: Big[] = [1]\nval ys: Wide[] = xs\nprint(ys)",
        "val a: { String: Big } = { \"v\": 1 }\nval b2: { String: Wide } = a\nprint(b2)",
    ];
    for body in rejected {
        assert!(!accepted(body), "must be rejected: {body}");
    }
}

/// An integer literal type that does not fit `Int64` is an error at the declaration.
#[test]
fn integer_literal_type_beyond_int64_is_an_error() {
    for lit in ["9223372036854775808", "18446744073709551615", "-9223372036854775809"] {
        let (ok, out) = check_source(&format!("type M = 1 | {lit}\nval m: M = 1\n"));
        assert!(!ok && out.contains("does not fit in `Int64`"), "{lit}: {out}");
    }
    let (ok, out) = check_source("type M = -9223372036854775808 | 9223372036854775807\nval m: M = 9223372036854775807\n");
    assert!(ok, "{out}");
}

/// A wide literal union array and its `Int64[]` view are one array, so a write through either would reach
/// the other: the view is refused.
#[test]
fn wide_literal_union_array_viewed_as_int64_is_refused() {
    let (ok, out) = check_source(&format!(
        "{LIT_HEADER}type W = 5000000000 | 1\nval xs: W[] = [1]\nval ys: Int64[] = xs\nys.push(7)\nprint(\"${{xs}} ${{ys}}\")\n"
    ));
    assert!(!ok && out.contains("shares its storage"), "{out}");
}

/// `i64::MIN` is an `Int64` however the minus sign is lexed; one below it is an error.
#[test]
fn int64_min_literal_prints_and_one_below_is_an_error() {
    check(
        r####"import { print } from "std/io"
print("${-9223372036854775808}")
print(-9223372036854775808)
print("${-9223372036854775808 + 1}")
val m: Int64 = -9223372036854775808
print(m)
"####,
        &["-9223372036854775808", "-9223372036854775808", "-9223372036854775807", "-9223372036854775808"],
    );
    for src in [
        "import { print } from \"std/io\"\nprint(-9223372036854775809)\n",
        "import { print } from \"std/io\"\nprint(\"${-9223372036854775809}\")\n",
        "val x = (-18446744073709551615)\n",
    ] {
        let (ok, out) = check_source(src);
        assert!(!ok && out.contains("does not fit in `Int64`"), "{src}: {out}");
    }
}

// `fromJson` builds containers in the storage typed code holds, which is the erased one.
#[test]
fn from_json_keeps_wide_literal_union_values_at_every_position() {
    check(
        r####"import { print } from "std/io"
import { fromJson } from "std/json"

type Big = 1 | 5000000000
type Rec = { "v": Big }
type Doc = { "r": Rec, "l": Big[], "m": { String: Big }, "t": [Big, Big], "rs": Rec[], "o": Big | Null }

val d = Doc.fromJson({ "r": { "v": 5000000000 }, "l": [1, 5000000000], "m": { "k": 5000000000 }, "t": [5000000000, 1], "rs": [{ "v": 5000000000 }], "o": 5000000000 })
if d is Error then print(d)
else
  print(d["r"]["v"])
  print(d["l"][1])
  print(d["m"]["k"])
  print(d["t"][0])
  print(d["rs"][0]["v"])
  print(d["o"])
"####,
        &["5000000000", "5000000000", "5000000000", "5000000000", "5000000000", "5000000000"],
    );
}
