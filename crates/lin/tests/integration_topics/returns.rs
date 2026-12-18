//! `return` statements (ADR-050, spec §14): implicit return only for one-line bodies, `return` in block
//! bodies, early return, typing and narrowing, diagnostics, tail calls, and ownership on every exit.

#[allow(unused_imports)]
use super::*;

const PRELUDE: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { range, for, map, filter } from "std/iter"
"#;

fn prog(body: &str) -> String {
    format!("{PRELUDE}{body}")
}

#[test]
fn test_return_one_line_bodies_return_implicitly() {
    let out = run(&prog(
        r#"
val sq = (n: Int32) => n * n
val add = (a: Int32, b: Int32): Int32 => a + b
val twice = (xs: Int32[]) => xs.map(x => x * 2)
val pick = (c: Boolean) => if c then "yes" else "no"
print(toString(sq(7)))
print(toString(add(2, 3)))
print(toString(twice([1, 2, 3])))
print(pick(true))
"#,
    ));
    assert_eq!(out, ["49", "5", "[2, 4, 6]", "yes"]);
}

#[test]
fn test_return_block_body_returns_through_return() {
    let out = run(&prog(
        r#"
val total = (price: Float64, qty: Float64): Float64 =>
  val subtotal = price * qty
  val tax = subtotal * 0.5
  return subtotal + tax
val single = (x: Int32): Int32 =>
  return x * 2
print(toString(total(2.0, 3.0)))
print(toString(single(21)))
"#,
    ));
    assert_eq!(out, ["9.0", "42"]);
}

#[test]
fn test_return_block_body_without_return_is_null() {
    let out = run(&prog(
        r#"
val noisy = (n: Int32) =>
  val m = n + 1
  m
val logs = (msg: String) =>
  print("log ${msg}")
val r = noisy(1)
print(toString(r == null))
print(toString(logs("a") == null))
"#,
    ));
    assert_eq!(out, ["true", "log a", "true"]);
}

#[test]
fn test_return_expression_body_may_start_on_the_next_line_inside_call_args() {
    let out = run(&prog(
        r#"
val rows = [1, 2, 3].map(n =>
  {
    "n": n,
    "sq": n * n
  }
)
val pairs = [1, 2].map(n =>
  [
    n,
    n + 10
  ]
)
val chained = [5, 6, 7, 8]
  .map(n =>
    toString(n)
      .length()
  )
  .filter(len => len >= 1)
print(toString(rows))
print(toString(pairs))
print(toString(chained))
"#,
    ));
    assert_eq!(out, [r#"[{"n": 1, "sq": 1}, {"n": 2, "sq": 4}, {"n": 3, "sq": 9}]"#, "[[1, 11], [2, 12]]", "[1, 1, 1, 1]"]);
}

#[test]
fn test_return_inline_multi_statement_body_needs_return() {
    let out = run(&prog(
        r#"
val sums = [1, 2].map(n =>
  val doubled = n * 2
  doubled
)
val kept = [1, 2].map(n =>
  val doubled = n * 2
  return doubled
)
print(toString(sums))
print(toString(kept))
"#,
    ));
    assert_eq!(out, ["[null, null]", "[2, 4]"]);
}

#[test]
fn test_return_bare_return_is_null() {
    let out = run(&prog(
        r#"
val f = (n: Int32) =>
  if n > 0 then return
  return n
print(toString(f(1) == null))
print(toString(f(-4)))
"#,
    ));
    assert_eq!(out, ["true", "-4"]);
}

#[test]
fn test_return_missing_return_is_an_error_with_a_hint() {
    let err = run_expect_err(&prog(
        r#"
val inc = (n: Int32): Int32 =>
  val m = n + 1
  m
print(toString(inc(1)))
"#,
    ));
    assert!(err.contains("missing `return`"), "{err}");
    assert!(err.contains("Add `return"), "the diagnostic should suggest a fix:\n{err}");
}

#[test]
fn test_return_missing_return_on_one_path_is_an_error() {
    let err = run_expect_err(&prog(
        r#"
val f = (n: Int32): Int32 =>
  if n > 0 then return 1
  print("fell through")
print(toString(f(1)))
"#,
    ));
    assert!(err.contains("missing `return`"), "{err}");
}

#[test]
fn test_return_null_in_declared_union_may_fall_off() {
    let out = run(&prog(
        r#"
val f = (n: Int32): Int32 | Null =>
  if n > 0 then return n
print(toString(f(3)))
print(toString(f(-3)))
"#,
    ));
    assert_eq!(out, ["3", "null"]);
}

#[test]
fn test_return_early_return_in_if_and_match() {
    let out = run(&prog(
        r#"
val classify = (n: Int32): String =>
  if n < 0 then return "neg"
  match n
    is 0 =>
      return "zero"
    else =>
      print("positive")
  if n > 100 then
    return "big"
  else
    print("small")
  return "pos"
print(classify(-1))
print(classify(0))
print(classify(5))
print(classify(500))
"#,
    ));
    assert_eq!(out, ["neg", "zero", "positive", "small", "pos", "positive", "big"]);
}

#[test]
fn test_return_inside_nested_branches_and_both_arms_fall_through() {
    let out = run(&prog(
        r#"
val f = (a: Int32, b: Int32): Int32 =>
  var steps = 0
  if a > 0 then
    steps = steps + 1
    if b > 0 then return steps + 100
  else
    steps = steps + 10
  steps = steps + 1000
  return steps
print(toString(f(1, 1)))
print(toString(f(1, 0)))
print(toString(f(0, 1)))
"#,
    ));
    assert_eq!(out, ["101", "1001", "1010"]);
}

#[test]
fn test_return_binding_initialiser_may_return() {
    let out = run(&prog(
        r#"
val f = (n: Int32): Int32 =>
  val v = if n < 0 then
    return -1
  else
    n * 2
  return v + 1
val g = (xs: Int32[]): String =>
  val first = match length(xs)
    is 0 =>
      return "empty"
    else => xs[0]
  return "first=${first}"
print(toString(f(-5)))
print(toString(f(5)))
print(g([]))
print(g([9, 8]))
"#,
    ));
    assert_eq!(out, ["-1", "11", "empty", "first=9"]);
}

#[test]
fn test_return_in_lambda_returns_from_the_lambda_only() {
    let out = run(&prog(
        r#"
val describe = (xs: Int32[]): String =>
  var seen = 0
  xs.for(x =>
    if x < 0 then return
    seen = seen + x
  )
  val labels = xs.map(x =>
    if x % 2 == 0 then return "even"
    return "odd"
  )
  return "${seen} ${toString(labels)}"
print(describe([1, -2, 3, 4]))
"#,
    ));
    assert_eq!(out, ["8 [\"odd\", \"even\", \"odd\", \"even\"]"]);
}

#[test]
fn test_return_result_type_is_the_union_of_returns() {
    let out = run(&prog(
        r#"
val f = (n: Int32) =>
  if n > 0 then return "pos"
  if n == 0 then return 0
  return null
val show = (v: String | Int32 | Null): String =>
  return match v
    is String => "s:${v}"
    is Int32 => "i:${toString(v)}"
    else => "null"
print(show(f(5)))
print(show(f(0)))
print(show(f(-5)))
"#,
    ));
    assert_eq!(out, ["s:pos", "i:0", "null"]);
}

#[test]
fn test_return_narrows_the_rest_of_the_block() {
    let out = run(&prog(
        r#"
val parse = (s: String): Int32 | Error =>
  if s == "bad" then return { "type": "error", "message": "bad input" }
  return 41
val addOne = (s: String): Int32 | Error =>
  val r = parse(s)
  if r is Error then return r
  return r + 1
val describe = (v: Int32 | Null): Int32 =>
  if v == null then return -1
  return v * 2
print(toString(addOne("ok")))
print(toString(addOne("bad")["message"]))
print(toString(describe(4)))
print(toString(describe(null)))
"#,
    ));
    assert_eq!(out, ["42", "bad input", "8", "-1"]);
}

#[test]
fn test_return_declared_type_is_checked_at_each_return() {
    let err = run_expect_err(&prog(
        r#"
val f = (n: Int32): Int32 =>
  if n > 0 then return "positive"
  return 0
print(toString(f(1)))
"#,
    ));
    assert!(err.contains("String") && err.contains("Int32"), "{err}");
}

#[test]
fn test_return_outside_a_function_is_an_error() {
    let err = run_expect_err(&prog("return 1\n"));
    assert!(err.contains("`return` outside a function"), "{err}");
}

#[test]
fn test_return_is_not_an_operand() {
    let err = run_expect_err(&prog(
        r#"
val f = (n: Int32): Int32 =>
  return 1 + return 2
print(toString(f(1)))
"#,
    ));
    assert!(err.contains("only allowed as a statement"), "{err}");
}

#[test]
fn test_return_in_an_expression_body_is_an_error() {
    let err = run_expect_err(&prog(
        r#"
val f = (n: Int32) => if n > 0 then return 1 else 2
print(toString(f(1)))
"#,
    ));
    assert!(err.contains("single-expression function body"), "{err}");
}

#[test]
fn test_return_unreachable_code_is_a_warning() {
    let (ok, out) = check_source(&prog(
        r#"
val f = (n: Int32): Int32 =>
  return n
  print("never")
print(toString(f(1)))
"#,
    ));
    assert!(ok, "{out}");
    assert!(out.contains("unreachable code after `return`"), "{out}");
}

#[test]
fn test_return_if_match_and_blocks_stay_values() {
    let out = run(&prog(
        r#"
val x = if true then 1 else 2
val y =
  val a = 20
  a + 1
val z = match x
  is 1 => "one"
  else => "other"
print(toString(x))
print(toString(y))
print(z)
"#,
    ));
    assert_eq!(out, ["1", "21", "one"]);
}

#[test]
fn test_return_tail_call_runs_in_constant_stack() {
    let src = prog(
        r#"
val count = (n: Int32, acc: Int64): Int64 =>
  if n == 0 then return acc
  return count(n - 1, acc + 1i64)
val collatz = (n: Int64, steps: Int32): Int32 =>
  if n == 1i64 then return steps
  if n % 2i64 == 0i64 then return collatz(n / 2i64, steps + 1)
  return collatz(3i64 * n + 1i64, steps + 1)
print(toString(count(20000000, 0i64)))
print(toString(collatz(27i64, 0)))
"#,
    );
    let out = run_with_stack_kb(&src, 512);
    assert_eq!(out, ["20000000", "111"]);
}

#[test]
fn test_return_tail_call_is_a_loop_in_the_ir() {
    let ir = build_ir(&prog(
        r#"
val count = (n: Int32, acc: Int64): Int64 =>
  if n == 0 then return acc
  return count(n - 1, acc + 1i64)
print(toString(count(10, 0i64)))
"#,
    ));
    let f = ir_function(&ir, "count");
    assert!(f.contains("tco_pload"), "`return count(..)` in tail position must be a loop:\n{f}");
}

#[test]
fn test_return_early_exit_matches_nested_if_ir() {
    let early = build_ir(&prog(
        r#"
val f = (n: Int32): Int32 =>
  if n < 0 then return -1
  if n == 0 then return 0
  return n * 2
print(toString(f(4)))
"#,
    ));
    let nested = build_ir(&prog(
        r#"
val f = (n: Int32): Int32 =>
  return if n < 0 then -1 else if n == 0 then 0 else n * 2
print(toString(f(4)))
"#,
    ));
    let strip = |ir: &str| {
        ir_function(ir, "f").lines().filter(|l| !l.trim_start().starts_with(';')).collect::<Vec<_>>().join("\n")
    };
    assert_eq!(strip(&early), strip(&nested), "early returns must lower to the same IR as the nested if");
}

const OWNED_EARLY_EXIT: &str = r#"
type Rec = { "name": String, "tags": String[] }
val build = (n: Int32, bail: Boolean): Rec | Null =>
  val tags = ["a-${n}", "b-${n}"]
  val name = "rec-${n}"
  if bail then return null
  val rec = { "name": name, "tags": tags }
  if n % 2 == 0 then return rec
  val other = { "name": "${name}!", "tags": ["x-${n}"] }
  return other
val sumLen = (n: Int32): Int32 =>
  val parts = ["p${n}", "q${n}", "r${n}"]
  if n % 3 == 0 then return 0
  val joined = "${parts[0]}${parts[1]}"
  if n % 3 == 1 then return length(joined)
  return length(joined) + length(parts[2])
var total = 0
range(0, 60).for(i =>
  val r = build(i, i % 5 == 0)
  if r == null then return
  total = total + length(r["name"]) + length(r["tags"]) + sumLen(i)
)
print(toString(total))
"#;

#[test]
fn test_return_early_exits_release_owned_values_exactly() {
    let want = run(&prog(OWNED_EARLY_EXIT));
    assert_eq!(run_rc_exact(&prog(OWNED_EARLY_EXIT)), want);
}

#[test]
fn test_return_early_exits_do_not_leak_under_asan() {
    let want = run(&prog(OWNED_EARLY_EXIT));
    if let Some(got) = run_asan_case(&prog(OWNED_EARLY_EXIT), true, true) {
        assert_eq!(got, want);
    }
}

#[test]
fn test_return_early_exits_have_no_per_call_leak() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"{PRELUDE}
val work = (i: Int32): Int32 =>
  val a = ["s${{i}}", "t${{i}}"]
  val m = {{ "k": "v${{i}}" }}
  if i % 2 == 0 then return length(a)
  val b = [m["k"], "z"]
  if i % 3 == 0 then return length(b) + 1
  return length(a) + length(b)
var t = 0
range(0, {n}).for(i => t = t + work(i))
print(toString(t > 0))
"#
            )
        },
        "return_early_exit",
    );
}

#[test]
fn test_return_destination_passing_and_flat_results_with_early_returns() {
    let src = prog(
        r#"
type Vec2 = { "x": Float64, "y": Float64 }
val scale = (v: Vec2, k: Float64): Vec2 =>
  if k == 1.0 then return v
  if k == 0.0 then return { "x": 0.0, "y": 0.0 }
  return { "x": v["x"] * k, "y": v["y"] * k }
val pair = (n: Int32): Int32[] =>
  if n < 0 then return [0, 0]
  return [n, n + 1]
val fill = (n: Int32): Int32[] =>
  var out: Int32[] = []
  if n <= 0 then return out
  range(0, n).for(i => out.push(i * i))
  return out
val a = scale({ "x": 1.0, "y": 2.0 }, 3.0)
val b = scale(a, 0.0)
val c = scale(a, 1.0)
print("${toString(a["x"])} ${toString(a["y"])}")
print("${toString(b["x"])} ${toString(b["y"])}")
print("${toString(c["x"])} ${toString(c["y"])}")
print(toString(pair(-1)))
print(toString(pair(5)))
print(toString(fill(0)))
print(toString(fill(4)))
"#,
    );
    let want = ["3.0 6.0", "0.0 0.0", "3.0 6.0", "[0, 0]", "[5, 6]", "[]", "[0, 1, 4, 9]"];
    assert_eq!(run(&src), want);
    assert_eq!(run_rc_exact(&src), want);
    assert_eq!(run_env(&src, &[("LIN_NO_COPY", "1")]), want);
    if let Some(got) = run_asan_case(&src, true, true) {
        assert_eq!(got, want);
    }
}

#[test]
fn test_return_formatter_round_trips() {
    let src = r#"val f = (r: Int32 | Error): Int32 | Error =>
  if r is Error then return r
  val next = r + 1
  if next > 10 then
    return next
  return match next
    is 1 => 100
    else => next

val g = (x: Int32) => x * 2

val h = () =>
  return
"#;
    assert_eq!(fmt(src), src);
}

#[test]
fn test_return_is_a_keyword() {
    let err = run_expect_err(&prog("val return = 1\nprint(toString(return))\n"));
    assert!(!err.is_empty());
}
