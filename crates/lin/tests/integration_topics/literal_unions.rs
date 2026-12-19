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
            "bad accepted",
            "4",
            "8 accepted",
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

#[test]
fn test_literal_union_with_a_member_outside_int32_is_not_an_operand() {
    for op in ["b + 1", "b > 3"] {
        let src = format!(
            "import {{ print }} from \"std/io\"\ntype Big = 1 | 5000000000\nval f = (b: Big) => {op}\nprint(\"${{f(5000000000)}}\")\n"
        );
        let msg = run_expect_err(&src);
        assert!(msg.contains("Cannot apply operator"), "{op}: {msg}");
    }
}
