//! `return` statements (ADR-050, spec §14): implicit return for single-expression bodies, `return` in
//! multi-statement bodies, early return, typing and narrowing, diagnostics, tail calls, and ownership on every exit.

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
fn test_return_single_expression_on_its_own_lines_returns_implicitly() {
    let out = run(&prog(
        r#"
val d = (x: Int32) =>
  x * 2
val g = (n: Int32): String =>
  match n
    is 1 => "one"
    is 2 =>
      val y = "tw"
      "${y}o"
    else => "many"
val pick = (c: Boolean): String =>
  // leading comment
  if c then
    val a = "yes"
    a
  else
    "no" // trailing comment
val chain = (xs: Int32[]) =>
  xs
    .map(x => x + 1)
    .filter(x => x > 2)
val obj = (x: Int32) =>
  { "a": x, "b": 2 }
print(toString(d(3)))
print(g(1))
print(g(2))
print(g(3))
print(pick(true))
print(pick(false))
print(toString(chain([1, 2, 3])))
print(toString(obj(1)))
"#,
    ));
    assert_eq!(out, ["6", "one", "two", "many", "yes", "no", "[3, 4]", "{\"a\": 1, \"b\": 2}"]);
}

#[test]
fn test_return_single_expression_body_may_return_early_from_a_branch() {
    let out = run(&prog(
        r#"
val k = (c: Boolean): Int32 =>
  if c then return 1 else 2
val m = (c: Boolean) =>
  if c then return 1
val only = (x: Int32): Int32 =>
  return x + 1
val inline = (c: Boolean) => if c then return "a" else "b"
val viaMap = [1, 2].map(x => if x > 1 then return 9 else x)
print(toString(k(true)))
print(toString(k(false)))
print(toString(m(true)))
print(toString(m(false)))
print(toString(only(1)))
print(inline(false))
print(toString(viaMap))
"#,
    ));
    assert_eq!(out, ["1", "2", "1", "null", "2", "b", "[1, 9]"]);
}

#[test]
fn test_return_a_second_statement_needs_return_even_in_a_short_body() {
    let err = run_expect_err(&prog(
        r#"
val f = (x: Int32): Int32 =>
  val y = x * 2
  y
print(toString(f(1)))
"#,
    ));
    assert!(err.contains("missing `return`"), "{err}");
}

#[test]
fn test_return_is_still_not_allowed_as_an_operand_in_a_single_expression_body() {
    rejects("val f = (n: Int32) => 1 + return n\nprint(\"x\")\n", "only allowed as a statement");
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
    assert!(out.contains("unreachable code: control never gets here"), "{out}");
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

#[cfg(target_os = "linux")]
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
fn test_return_early_exits_share_one_exit_block_without_calls() {
    let ir = build_ir(&prog(
        r#"
val f = (n: Int32): Int32 =>
  if n < 0 then return -1
  if n == 0 then return 0
  return n * 2
print(toString(f(4)))
"#,
    ));
    let f = ir_function(&ir, "f");
    assert_eq!(f.matches("\nret_exit:").count(), 1, "one shared exit block:\n{f}");
    assert_eq!(f.matches("ret i32").count(), 1, "one `ret`:\n{f}");
    assert!(!f.contains("call "), "early exits over scalars need no runtime calls:\n{f}");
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

fn timed_build(source: &str) -> std::time::Duration {
    let start = std::time::Instant::now();
    let _ = build_ir(source);
    start.elapsed()
}

#[test]
fn test_return_consecutive_partly_returning_ifs_compile_in_linear_time() {
    let mut body = String::from("val f = (n: Int32): Int32 =>\n  var acc = 0\n");
    for i in 0..14 {
        body.push_str(&format!("  if n == {i} then\n    acc = acc + 1\n    if acc > 100 then return {i}\n"));
    }
    body.push_str("  return acc\nprint(toString(f(3)))\n");
    let took = timed_build(&prog(&body));
    assert!(took.as_secs() < 60, "14 partly returning ifs took {took:?}");
    assert_eq!(run(&prog(&body)), ["1"]);
}

#[test]
fn test_return_long_guard_chains_build_and_run() {
    let mut body = String::from("val f = (n: Int32): Int32 =>\n");
    for i in 0..300 {
        body.push_str(&format!("  if n == {i} then return {}\n", i * 2));
    }
    body.push_str("  return -1\nprint(toString(f(299)))\nprint(toString(f(1000)))\n");
    assert_eq!(run(&prog(&body)), ["598", "-1"]);
}

#[test]
fn test_return_shadowing_after_a_guard_is_not_an_error() {
    let out = run(&prog(
        r#"
val f = (c: Boolean): Int32 =>
  val s = 1
  if c then return s
  val s = 2
  return s
print(toString(f(true)))
print(toString(f(false)))
"#,
    ));
    assert_eq!(out, ["1", "2"]);
}

#[test]
fn test_return_local_function_before_a_guard_may_call_one_defined_after_it() {
    let out = run(&prog(
        r#"
val f = (n: Int32): Int32 =>
  val a = (x: Int32): Int32 => b(x) + 1
  if n < 0 then return -1
  val b = (x: Int32): Int32 => x * 2
  return a(n)
print(toString(f(5)))
print(toString(f(-3)))
"#,
    ));
    assert_eq!(out, ["11", "-1"]);
}

#[test]
fn test_return_nullable_narrowing_is_not_applied_to_code_after_a_nested_return() {
    let out = run(&prog(
        r#"
val f = (r: Int32 | Null, q: Boolean): Int32 =>
  if r == null then
    if q then return 0
    print("null")
  if r == null then return 5
  return r
print(toString(f(null, false)))
print(toString(f(null, true)))
print(toString(f(7, true)))
"#,
    ));
    assert_eq!(out, ["null", "5", "0", "7"]);
}

#[test]
fn test_return_val_declared_in_a_branch_is_not_visible_after_the_if() {
    let err = run_expect_err(&prog(
        r#"
val f = (c: Boolean): Int32 =>
  if c then
    val inner = 3
    return inner
  return inner
print(toString(f(true)))
"#,
    ));
    assert!(err.contains("Undefined variable 'inner'"), "{err}");
}

#[test]
fn test_return_var_initialiser_with_return_takes_the_type_of_every_branch() {
    let out = run(&prog(
        r#"
val f = (n: Int32): String | Int32 =>
  var v = if n > 0 then
    "pos"
  else
    return n
  v = "${v}!"
  return v
print(toString(f(2)))
print(toString(f(-4)))
"#,
    ));
    assert_eq!(out, ["pos!", "-4"]);
}

#[test]
fn test_return_inside_every_inlined_combinator_leaves_only_that_lambda() {
    let out = run(&prog(
        r#"
import { reduce } from "std/iter"
val xs = [1, 2, 3, 4, 5]
val mapped = xs.map(x =>
  if x % 2 == 0 then return x * 10
  return x
)
val kept = xs.filter(x =>
  if x > 3 then return false
  return x != 2
)
var seen = 0
xs.for(x =>
  if x == 3 then return
  seen = seen + x
)
val total = xs.reduce(0, (acc: Int32, x: Int32): Int32 =>
  if x == 4 then return acc
  return acc + x
)
val outer = (): Int32 =>
  val inner = xs.map(x =>
    if x == 1 then return 100
    xs.map(y =>
      if y == 2 then return 0
      return y
    )
    return x
  )
  return inner[0] + inner[1]
print(toString(mapped))
print(toString(kept))
print(toString(seen))
print(toString(total))
print(toString(outer()))
"#,
    ));
    assert_eq!(out, ["[1, 20, 3, 40, 5]", "[1, 3]", "12", "11", "102"]);
}

#[test]
fn test_return_inside_while_and_nested_loops_leaves_only_that_lambda() {
    let out = run(&prog(
        r#"
import { while } from "std/iter"
val f = (): Int32 =>
  var i = 0
  var hits = 0
  while(() =>
    i = i + 1
    if i % 2 == 0 then return true
    hits = hits + 1
    return i < 10
  )
  return hits * 100 + i
print(toString(f()))
"#,
    ));
    assert_eq!(out, ["611"]);
}

#[test]
fn test_return_early_exit_inside_async_releases_owned_values() {
    let src = prog(
        r#"
import { async, await } from "std/async"
val work = (n: Int32): Int32 =>
  val parts = ["a${n}", "b${n}"]
  if n % 2 == 0 then return length(parts)
  val joined = "${parts[0]}${parts[1]}"
  return length(joined)
val ps = range(0, 8).map(i => async(() => work(i)))
print(toString(ps.map(p => await(p))))
"#,
    );
    let want = run(&src);
    assert_eq!(want, ["[2, 4, 2, 4, 2, 4, 2, 4]"]);
    assert_eq!(run_rc_exact(&src), want);
    if let Some(got) = run_asan_case(&src, true, true) {
        assert_eq!(got, want);
    }
}

#[test]
fn test_return_tail_call_through_a_return_is_constant_stack_at_depth() {
    let out = run(&prog(
        r#"
val loop = (n: Int64, acc: Int64): Int64 =>
  if n == 0 then return acc
  return loop(n - 1, acc + 1)
val dotLoop = (n: Int64, acc: Int64): Int64 =>
  if n == 0 then return acc
  return (n - 1).dotLoop(acc + 2)
print(toString(loop(50000000, 0)))
print(toString(dotLoop(50000000, 0)))
"#,
    ));
    assert_eq!(out, ["50000000", "100000000"]);
}

#[test]
fn test_return_generic_functions_return_early() {
    let out = run(&prog(
        r#"
val firstOr = <T>(xs: T[], fallback: T): T =>
  if length(xs) == 0 then return fallback
  return xs[0]
val pick = <T>(a: T, b: T, first: Boolean): T =>
  if first then return a
  return b
val none: Int32[] = []
print(toString(firstOr(none, 9)))
print(firstOr(["x", "y"], "z"))
print(pick("l", "r", false))
print(toString(pick(1, 2, true)))
"#,
    ));
    assert_eq!(out, ["9", "x", "r", "1"]);
}

#[test]
fn test_return_early_exit_in_a_function_imported_from_another_module() {
    let proj = TempProject::new(
        "return_cross_module",
        &[(
            "lib.lin",
            "import { length } from \"std/array\"\nexport val describe = (name: String, tags: String[]): String =>\n  if length(tags) == 0 then return \"${name}: none\"\n  val first = tags[0]\n  if length(tags) == 1 then return \"${name}: ${first}\"\n  return \"${name}: many\"\nexport val gen = <T>(xs: T[], d: T): T =>\n  if length(xs) == 0 then return d\n  return xs[0]\n",
        )],
    );
    let src = format!(
        "import {{ print }} from \"std/io\"\nimport {{ describe, gen }} from \"{}\"\nprint(describe(\"a\", []))\nprint(describe(\"b\", [\"x\"]))\nprint(describe(\"c\", [\"x\", \"y\"]))\nprint(gen([\"q\"], \"d\"))\n",
        proj.path("lib")
    );
    assert_eq!(run(&src), ["a: none", "b: x", "c: many", "q"]);
}

#[test]
fn test_return_inlined_lambda_return_in_an_imported_combinator() {
    let proj = TempProject::new(
        "return_cross_module_inline",
        &[(
            "lib.lin",
            "import { map } from \"std/iter\"\nexport val bump = (xs: Int32[]): Int32[] =>\n  return xs.map(x =>\n    if x > 2 then return x * 100\n    return x\n  )\n",
        )],
    );
    let src = format!(
        "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\nimport {{ bump }} from \"{}\"\nprint(toString(bump([1, 2, 3, 4])))\n",
        proj.path("lib")
    );
    assert_eq!(run(&src), ["[1, 2, 300, 400]"]);
}

#[test]
fn test_return_early_exit_with_captured_var_cell_and_closure_live() {
    let src = prog(
        r#"
val f = (n: Int32): Int32 =>
  var count = 0
  val bump = () =>
    count = count + 1
    return count
  if n == 0 then return bump()
  bump()
  val g = (k: Int32): Int32 => k + count
  if n == 1 then return g(10)
  return bump() + g(n)
print(toString(f(0)))
print(toString(f(1)))
print(toString(f(5)))
"#,
    );
    let want = run(&src);
    assert_eq!(want, ["1", "11", "9"]);
    assert_eq!(run_rc_exact(&src), want);
    if let Some(got) = run_asan_case(&src, true, true) {
        assert_eq!(got, want);
    }
}

#[test]
fn test_return_early_exit_with_union_and_record_values_live() {
    let src = prog(
        r#"
type Rec = { "name": String, "n": Int32 }
val pick = (i: Int32): Rec | String | Null =>
  val rec: Rec = { "name": "r${i}", "n": i }
  val s = "s${i}"
  if i == 0 then return null
  if i == 1 then return s
  if i == 2 then return rec
  val other: Rec = { "name": "o${i}", "n": i * 2 }
  return other
val show = (v: Rec | String | Null): String =>
  match v
    is Null => return "null"
    is String => return v
    else => return "${v["name"]}/${toString(v["n"])}"
print(range(0, 4).map(i => show(pick(i))).toString())
"#,
    );
    let want = run(&src);
    assert_eq!(want, ["[\"null\", \"s1\", \"r2/2\", \"o3/6\"]"]);
    assert_eq!(run_rc_exact(&src), want);
    if let Some(got) = run_asan_case(&src, true, true) {
        assert_eq!(got, want);
    }
}

fn migrate_file(path: &std::path::Path) -> String {
    let out = lin_cmd().args(["migrate-return", path.to_str().unwrap()]).output().expect("migrate-return");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    fs::read_to_string(path).unwrap()
}

#[test]
fn test_migrate_return_is_idempotent_on_migrated_and_partly_migrated_code() {
    let dir = std::env::temp_dir().join(format!("lin_migrate_idem_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("m.lin");
    let source = "val a = (x: Int32): Int32 =>\n  match x\n    is Int32 => return 1\n    else => return 2\nval b = (x: Int32): Int32 =>\n  if x > 1 then return 1 else return 2\nval h = (x: Int32): Int32 => x + 1\nval e = (x: Int32): Int32 =>\n  if x == 0 then return 0\n  val y = h(x)\n  h(y)\n";
    fs::write(&path, source).unwrap();
    let once = migrate_file(&path);
    assert!(once.contains("val a = (x: Int32): Int32 =>\n  match x\n    is Int32 => return 1"), "{once}");
    assert!(!once.contains("return match") && !once.contains("return if"), "{once}");
    assert!(once.contains("  val y = h(x)\n  return h(y)"), "{once}");
    assert_eq!(migrate_file(&path), once, "second run changed the file");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_migrate_return_leaves_single_expression_bodies_alone() {
    let dir = std::env::temp_dir().join(format!("lin_migrate_single_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("m.lin");
    let source = "val g = (n: Int32): String =>\n  match n\n    is 1 => \"one\"\n    else => \"many\"\nval d = (x: Int32) =>\n  x * 2\nval t = (x: Int32): Int32 =>\n  val y = x * 2\n  y\n";
    fs::write(&path, source).unwrap();
    let once = migrate_file(&path);
    assert!(once.contains("=>\n  match n\n") && once.contains("=>\n  x * 2\n"), "{once}");
    assert!(!once.contains("return match") && !once.contains("return x * 2"), "{once}");
    assert!(once.contains("  val y = x * 2\n  return y"), "{once}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_migrate_return_keeps_return_on_dot_call_self_recursion() {
    let dir = std::env::temp_dir().join(format!("lin_migrate_dot_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("m.lin");
    fs::write(&path, "val loop = (n: Int32): Int32 =>\n  if n == 0 then return 0\n  val m = n - 1\n  m.loop()\n").unwrap();
    assert!(migrate_file(&path).contains("  return m.loop()"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_migrate_return_does_not_share_the_module_cache_with_normal_builds() {
    let dir = std::env::temp_dir().join(format!("lin_migrate_cache_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("lib.lin"), "export val helper = (x: Int32) =>\n  val y = x + 1\n  y\n").unwrap();
    let main = dir.join("main.lin");
    let source = "import { helper } from \"./lib\"\nval f = (x: Int32): Int32 =>\n  val z = x\n  helper(z)\n";
    fs::write(&main, source).unwrap();
    let check = |main: &std::path::Path| {
        let out = lin_cmd().args(["check", main.to_str().unwrap()]).output().expect("check");
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    };
    // Under the current meaning `helper` returns `Null`, so the unmigrated caller does not check.
    assert!(check(&main).contains("Error"), "unmigrated caller should fail a normal check");
    let migrated = migrate_file(&main);
    assert!(migrated.contains("  return helper(z)"), "migration used a cache entry from a normal check:\n{migrated}");
    fs::write(&main, source).unwrap();
    assert!(
        check(&main).contains("Error"),
        "a normal check after migrating used the legacy cache entry"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_return_warns_when_an_unannotated_block_body_discards_a_computed_value() {
    let (_, out) = check_source(&prog(
        r#"
val f = (x: Int32) =>
  val y = x + 1
  y * 2
print(toString(f(1) == null))
"#,
    ));
    assert!(out.contains("is discarded"), "{out}");
}

#[test]
fn test_return_warns_when_a_named_block_body_ends_in_a_call_with_a_result() {
    let (_, out) = check_source(&prog(
        r#"
val double = (x: Int32): Int32 => x * 2
val f = (x: Int32) =>
  val y = x + 1
  double(y)
print(toString(f(1) == null))
"#,
    ));
    assert!(out.contains("is discarded"), "{out}");
}

#[test]
fn test_return_does_not_warn_when_a_callback_ends_in_a_call_with_a_result() {
    let (ok, out) = check_source(&prog(
        r#"
val double = (x: Int32): Int32 => x * 2
range(0, 3).for(x =>
  val y = x + 1
  double(y)
)
"#,
    ));
    assert!(ok, "{out}");
    assert!(!out.contains("is discarded"), "{out}");
}

#[test]
fn test_return_does_not_warn_for_effect_callbacks_or_annotated_bodies() {
    let (ok, out) = check_source(&prog(
        r#"
var seen: Int32[] = []
val record = (x: Int32) =>
  val y = x + 1
  push(seen, y)
val bump = (x: Int32) =>
  var n = 0
  n = n + x
val unit = (x: Int32): Null =>
  val y = x + 1
  y * 2
range(0, 3).for(x =>
  val y = x * 2
  push(seen, y)
)
print(toString(record(1) == null))
"#,
    ));
    assert!(ok, "{out}");
    assert!(!out.contains("is discarded"), "{out}");
}

fn rejects(body: &str, needle: &str) {
    let (ok, out) = check_source(&prog(body));
    assert!(!ok && out.contains(needle), "expected `{needle}`:\n{out}");
}

#[test]
fn test_return_guarded_arm_does_not_let_a_later_arm_exclude_its_type() {
    rejects(
        r#"
val f = (x: String | Int32): Int32 =>
  match x
    is String when x == "a" => print("a")
    is String => return 0
    else => print("n")
  return x + 1
print(toString(f("a")))
"#,
        "Cannot apply operator",
    );
}

#[test]
fn test_return_assignment_in_the_surviving_branch_drops_the_narrowing() {
    rejects(
        r#"
val f = (): Int32 =>
  var x: Int32 | Null = 3
  if x == null then return 0 else x = null
  return x + 1
print(toString(f()))
"#,
        "Cannot apply operator",
    );
}

#[test]
fn test_return_index_narrowing_does_not_leak_into_the_next_match_arm() {
    let out = run(&prog(
        r#"
val f = (m: { String: Int32 | Null }, k: Int32): Int32 | Null =>
  val r: Int32 | Null = match k
    is 1 =>
      if m["x"] == null then return null
      m["x"] + 1
    else =>
      val z = m["x"]
      z
  return r
print(toString(f({}, 2)))
print(toString(f({}, 1)))
"#,
    ));
    assert_eq!(out, ["null", "null"]);
}

#[test]
fn test_return_empty_array_arm_keeps_the_element_type_next_to_a_diverging_arm() {
    let out = run(&prog(
        r#"
val g = (r: Int32 | Null): Int32 =>
  val xs: Int32[] = match r
    is Null => return 0
    else => []
  push(xs, 1)
  return length(xs)
print(toString(g(3)))
"#,
    ));
    assert_eq!(out, ["1"]);
}

#[test]
fn test_return_lambda_with_early_returns_meets_an_expected_literal_union() {
    let out = run(&prog(
        r#"
type Dir = "N" | "S"
val apply = (f: (Int32) => Dir, x: Int32): Dir => f(x)
val r = apply(x =>
  val y = x - 1
  if y > 0 then return "N"
  return "S"
, 3)
print(r)
"#,
    ));
    assert_eq!(out, ["N"]);
}

#[test]
fn test_return_function_values_that_differ_by_an_anyval_crossing_are_rejected() {
    rejects(
        r#"
val pick = (c: Boolean) =>
  if c then return (x: Int32): AnyVal => x
  return (x: Int32): Int32 => x
print("ok")
"#,
        "differ by an `AnyVal` crossing",
    );
}

#[test]
fn test_return_fresh_array_literal_from_an_anyval_function_is_tagged() {
    let out = run(&prog(
        r#"
val f = (c: Boolean): AnyVal =>
  if c then return [1, 2]
  return null
val r = f(true)
r[0] = "s"
print(toString(r))
"#,
    ));
    assert_eq!(out, ["[\"s\", 2]"]);
}

#[test]
fn test_return_dead_code_after_a_return_is_only_a_warning() {
    let (ok, out) = check_source(&prog(
        r#"
val f = (c: Boolean): String | Int32 =>
  if c then return "a"
  return 1
  print("dead")
val g = (c: Boolean): String | Int32 =>
  if c then return "a"
  return 1
  val z = 2.5
  z
print(toString(f(true)))
"#,
    ));
    assert!(ok, "{out}");
    assert!(out.contains("unreachable code"), "{out}");
}

#[test]
fn test_return_widens_an_early_returned_value_to_the_declared_integer_type() {
    let out = run(&prog(
        r#"
val g = (a: UInt8, b: UInt8): Int32 =>
  if a > 3 then return a - b
  return 0
print(toString(g(5, 10)))
val use = (f: (UInt8, UInt8) => Int32, a: UInt8, b: UInt8): Int32 => f(a, b)
print(toString(use((a: UInt8, b: UInt8) =>
  if a > 3 then return a - b
  return 0
, 5, 10)))
"#,
    ));
    assert_eq!(out, ["-5", "-5"]);
}

#[test]
fn test_migrate_return_adds_return_to_an_assignment_tail_of_an_annotated_function() {
    let dir = std::env::temp_dir().join(format!("lin_migrate_assign_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("m.lin");
    fs::write(&path, "var n = 0\nval set = (v: Int32): Int32 =>\n  val w = v + 1\n  n = w\n").unwrap();
    let out = migrate_file(&path);
    assert!(out.contains("  return n = w"), "{out}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_migrate_return_warns_about_an_assignment_tail_it_leaves_alone() {
    let dir = std::env::temp_dir().join(format!("lin_migrate_assign_warn_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("m.lin");
    fs::write(&path, "var n = 0\nval set = (v: Int32) =>\n  val w = v + 1\n  n = w\n").unwrap();
    let out = lin_cmd().args(["migrate-return", path.to_str().unwrap()]).output().expect("migrate-return");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("ends in an assignment"), "{err}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_migrate_return_migrates_modules_that_import_each_other() {
    let dir = std::env::temp_dir().join(format!("lin_migrate_cycle_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("a.lin"),
        "import { print } from \"std/io\"\nimport { isOdd } from \"./b\"\nexport val note = (n: Int32) =>\n  val z = n + 1\n  print(\"x\")\nexport val isEven = (n: Int32): Boolean =>\n  val z = n == 0\n  val r = if z then true else isOdd(n - 1)\n  r\n",
    )
    .unwrap();
    fs::write(
        dir.join("b.lin"),
        "import { isEven } from \"./a\"\nexport val isOdd = (n: Int32): Boolean =>\n  val z = n == 0\n  val r = if z then false else isEven(n - 1)\n  r\n",
    )
    .unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, "import { isEven } from \"./a\"\nval t = isEven(4)\n").unwrap();
    let _ = main;
    let a = migrate_file(&dir.join("a.lin"));
    assert!(a.contains("  return r"), "{a}");
    assert!(!a.contains("return print"), "types were unavailable for a module in an import cycle:\n{a}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_return_closure_returned_early_shares_its_var_cell_with_worker_threads() {
    rejects(
        r#"
import { async } from "std/async"
val make = (c: Boolean) =>
  var n = 0
  if c then return () =>
    n = n + 1
    return n
  return () => 0
val bump = make(true)
val r = async(() => bump())
print("ok")
"#,
        "closure over the mutable variable `n`",
    );
}

#[test]
fn test_return_inline_then_branch_ending_in_an_indented_lambda_ends_at_the_dedent() {
    let out = run(&prog(
        r#"
val mk = (c: Boolean) =>
  if c then return () =>
    val a = 1
    return a
  return () => 0
print(toString(mk(true)()))
print(toString(mk(false)()))
"#,
    ));
    assert_eq!(out, ["1", "0"]);
}

#[test]
fn test_return_stream_consumed_in_a_returning_branch_is_not_consumed_afterwards() {
    let (ok, out) = check_source(&prog(
        r#"
import { drain, lines } from "std/stream"
val f = (raw: Boolean, s: Stream<UInt8[]>): Null | Error =>
  if raw then return s.drain()
  return s.lines().drain()
val g = (k: Int32, s: Stream<UInt8[]>): Null | Error =>
  val r = match k
    is 1 => return s.drain()
    else => 0
  return s.lines().drain()
val h = (raw: Boolean, s: Stream<UInt8[]>): Null | Error =>
  val q: Int32 = if raw then return s.drain() else 1
  return s.lines().drain()
"#,
    ));
    assert!(ok, "{out}");
}

#[test]
fn test_return_in_a_binding_initialiser_is_checked_against_the_function_not_the_binding() {
    let out = run(&prog(
        r#"
type Config = { "n": Int32 }
val load = (r: Config | Error): Config | Error =>
  val cfg: Config = if r is Error then
    print("bad")
    return r
  else r
  return cfg
print(toString(load({ "n": 1 })))
val h = (r: Int64 | Null): String | Null =>
  val v: Int64 = if r == null then return null else r
  return toString(v)
print(toString(h(4)))
print(toString(h(null)))
"#,
    ));
    assert_eq!(out, ["{\"n\": 1}", "4", "null"]);
}

#[test]
fn test_return_early_returned_global_var_read_in_an_async_thunk_is_rejected() {
    rejects(
        r#"
import { async } from "std/async"
var total = 0
val t = async((): Int32 =>
  if true then return total
  return 0
)
print("ok")
"#,
        "mutable",
    );
}

#[test]
fn test_return_every_arm_returning_with_a_literal_pattern_is_not_a_missing_return() {
    let out = run(&prog(
        r#"
val f = (k: Int32): Int32 =>
  match k
    is 1 => return 11
    is 2 =>
      val z = 12
      return z
    else => return 0
print(toString(f(1)))
print(toString(f(2)))
print(toString(f(3)))
val g = (o: { "a": Int32 }): Int32 =>
  match o
    has { "a": 1 } => return 5
    else => return 6
print(toString(g({ "a": 1 })))
"#,
    ));
    assert_eq!(out, ["11", "12", "0", "5"]);
}

#[test]
fn test_return_dynamic_literal_array_returned_in_one_branch_is_tagged_like_a_tail() {
    let out = run(&prog(
        r#"
val f = (c: Boolean): AnyVal =>
  if c then
    return [1, 2]
  else
    return null
val r = f(true)
r[0] = "s"
print(toString(r))
"#,
    ));
    assert_eq!(out, ["[\"s\", 2]"]);
}

#[test]
fn test_return_early_return_in_a_number_function_widens_to_the_declared_integer() {
    let out = run(&prog(
        r#"
val g = (a: Number, b: Number, c: Boolean): Int32 =>
  if c then return a - b
  return 0
val h = (a: Number, b: Number, c: Boolean): Int64 =>
  if c then return a - b
  return 0
val u8a: UInt8 = 5
val u8b: UInt8 = 10
print(toString(g(u8a, u8b, true)))
print(toString(h(u8a, u8b, true)))
"#,
    ));
    assert_eq!(out, ["-5", "-5"]);
}

#[test]
fn test_return_generic_function_returned_early_is_instantiated_at_the_declared_type() {
    let out = run(&prog(
        r#"
val id = <T>(x: T): T => x
val pick = (c: Boolean): (Int32) => Int32 =>
  if c then return id
  return (x: Int32) => x + 1
print(toString(pick(true)(5)))
print(toString(pick(false)(5)))
"#,
    ));
    assert_eq!(out, ["5", "6"]);
}

#[test]
fn test_return_anon_layout_specialisations_convert_every_returned_value() {
    let src = prog(
        r#"
import { keys } from "std/object"
val k = (o: { "b": Int32 }, p: { "b": Int32 }) => p
val idd = (o: { "b": Int32 }) => o
val h = (o: { "b": Int32 }, c: Boolean) =>
  if c then return k(o, { "b": 9 })
  return k(o, { "b": 8 })
val mkVal = (o: { "b": Int32 }, c: Boolean) =>
  val g = () => [o]
  if c then return g
  return () => [o, o]
val mkAlias = (o: { "b": Int32 }, c: Boolean) =>
  val f = (x: { "b": Int32 }) => [o, x]
  if c then return f
  return (x: { "b": Int32 }) => [x]
val r = h({ "b": 5, "a": "s" }, true)
print(toString(r))
print(toString(r == { "b": 9 }))
print(toString(keys(r)))
print(toString(mkVal({ "b": 11, "a": "s" }, true)()))
print(toString(mkVal({ "b": 11, "a": "s" }, false)()))
print(toString(mkAlias({ "b": 12, "a": "s" }, true)({ "b": 1 })))
print(toString(mkAlias({ "b": 12, "a": "s" }, false)({ "b": 2 })))
"#,
    );
    let want = [
        r#"{"b": 9}"#,
        "true",
        r#"["b"]"#,
        r#"[{"b": 11, "a": "s"}]"#,
        r#"[{"b": 11, "a": "s"}, {"b": 11, "a": "s"}]"#,
        r#"[{"b": 12, "a": "s"}, {"b": 1}]"#,
        r#"[{"b": 2}]"#,
    ];
    assert_eq!(run(&src), want);
    assert_eq!(run_rc_exact(&src), want);
}

const SHARED_HEAD: &str = "import { print } from \"std/io\"\nimport { async, await } from \"std/async\"\nimport { length, push } from \"std/array\"\nimport { for } from \"std/iter\"\nimport { toString } from \"std/string\"\nval g: Int32[] = [1, 2, 3]\nval gg: Int32[][] = [[1], [2]]\nval read = async(() => g[0] + length(g) + gg[0][0])\n";

// A module-level aggregate may be read on another thread only if nothing can mutate it or alias it
// mutably; a write or an alias that sits in an early `return` counts like one in a tail.
#[test]
fn test_return_early_return_cannot_hide_a_write_or_an_alias_from_the_thread_check() {
    let cases: Vec<(&str, &str)> = vec![
        ("push as the returned value", "val bump = (c: Boolean): Null =>\n  if c then return g.push(4)\n  return null\n"),
        ("write before an early return", "val bump = (c: Boolean): Int32 =>\n  if c then\n    g[0] = 9\n    return 1\n  return 0\n"),
        ("alias returned early", "val get = (c: Boolean): Int32[] =>\n  if c then return g\n  return [1]\nval h = get(true)\nh.push(1)\n"),
        ("alias returned early then pushed", "val get = (c: Boolean): Int32[] =>\n  if c then return g\n  return [1]\nget(false)\nget(true).push(1)\n"),
        ("parameter alias through an early return", "val grow = (xs: Int32[], c: Boolean): Null =>\n  if c then return xs.push(1)\n  return null\ngrow(g, true)\n"),
        ("inner array returned early", "val first = (c: Boolean): Int32[] =>\n  if c then return gg[1]\n  return [0]\nval inner = first(true)\ninner[0] = 7\n"),
        ("mutating closure returned early", "val mk = (c: Boolean) =>\n  if c then return () => g.push(1)\n  return () => null\nval f = mk(true)\nf()\n"),
        ("alias held in a container returned early", "val wrap = (c: Boolean) =>\n  if c then return [g]\n  return [[1]]\nval boxes = wrap(true)\nboxes[0].push(1)\n"),
        ("mutation in a callback's early return", "[1, 2].for(x =>\n  if x > 1 then return g.push(x)\n  return null\n)\n"),
    ];
    for (name, mutation) in cases {
        let (ok, msg) = check_source(&format!("{SHARED_HEAD}{mutation}print(toString(await(read)))\n"));
        assert!(!ok && msg.contains("runs on another thread"), "{name}: {msg}");
    }
}

#[test]
fn test_return_early_returns_that_only_read_leave_the_aggregate_shareable() {
    let src = format!(
        "{SHARED_HEAD}val peek = (c: Boolean): Int32 =>\n  if c then return g[0]\n  return gg[1][0]\nprint(toString(peek(true) + peek(false)))\nprint(toString(await(read)))\n"
    );
    assert_eq!(run(&src), ["3", "5"]);
}

#[test]
fn test_return_diverging_branch_contributes_no_narrowing_loss_at_the_join() {
    let out = run(&prog(
        r#"
val f = (c: Boolean): Int32 =>
  var x: Int32 | Null = 5
  if x == null then return 0
  if c then
    x = null
    return 0
  return x + 1
val g = (n: Int32): Int32 =>
  var x: Int32 | Null = n
  if x == null then return 0
  match n
    is 1 =>
      x = null
      return -1
    is 2 => return -2
    else => print("other")
  return x + 10
print(toString(f(false)))
print(toString(f(true)))
print(toString(g(1)))
print(toString(g(2)))
print(toString(g(3)))
"#,
    ));
    assert_eq!(out, ["6", "0", "-1", "-2", "other", "13"]);
}

#[test]
fn test_return_surviving_branch_assignment_still_invalidates_the_narrowing() {
    rejects(
        r#"
val f = (c: Boolean): Int32 =>
  var x: Int32 | Null = 5
  if x == null then return 0
  if c then
    x = null
  return x + 1
"#,
        "Cannot apply operator",
    );
    rejects(
        r#"
val f = (c: Boolean): Int32 =>
  var x: Int32 | Null = 5
  if x == null then return 0
  if c then
    x = null
  else
    return 1
  return x + 1
"#,
        "Cannot apply operator",
    );
}

#[test]
fn test_return_narrowing_after_an_early_return_is_invalidated_by_closures_and_callbacks() {
    rejects(
        r#"
val f = (): Int32 =>
  var x: Int32 | Null = 5
  if x == null then return 0
  val get = (): Int32 => x + 1
  x = null
  return get()
"#,
        "Cannot apply operator",
    );
    rejects(
        r#"
val f = (): Int32 =>
  var x: Int32 | Null = 5
  if x == null then return 0
  val clear = (): Null =>
    x = null
    return null
  clear()
  return x + 1
"#,
        "Cannot apply operator",
    );
    rejects(
        r#"
val f = (): Int32 =>
  var x: Int32 | Null = 5
  if x == null then return 0
  range(0, 2).for(i => x = null)
  return x + 1
"#,
        "Cannot apply operator",
    );
}

#[test]
fn test_return_inside_a_callback_leaves_only_that_callback() {
    let out = run(&prog(
        r#"
val f = (): Int32 =>
  var n = 0
  range(0, 5).for(i =>
    if i > 1 then return null
    n = n + 1
  )
  val ys = range(0, 4).map(i => if i == 2 then return 100 else i)
  return n + ys[2] + ys[3]
print(toString(f()))
"#,
    ));
    assert_eq!(out, ["105"]);
}

#[test]
fn test_return_around_local_function_groups() {
    let out = run(&prog(
        r#"
val f = (n: Int32): Int32 =>
  if n < 0 then return -1
  val bonus = n * 10
  val even = (k: Int32): Boolean =>
    if k < 0 then return false
    if k == 0 then return true
    return odd(k - 1)
  if n == 99 then return 99
  val mid = n + 1
  val odd = (k: Int32): Boolean =>
    if k == 0 then return false
    val r = even(k - 1)
    return r
  return if even(n) then bonus + mid else mid
print(toString(f(4)))
print(toString(f(5)))
print(toString(f(-3)))
print(toString(f(99)))
"#,
    ));
    assert_eq!(out, ["45", "6", "-1", "99"]);
}

#[test]
fn test_return_local_function_group_used_before_a_captured_binding_is_still_rejected() {
    let err = run_expect_err(&prog(
        r#"
val f = (n: Int32): Int32 =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val r = even(n)
  if n == 0 then return 0
  val late = n * 2
  val odd = (k: Int32): Boolean => if k == 0 then false else (late > 0 && even(k - 1))
  return 1
print(toString(f(4)))
"#,
    ));
    assert!(err.contains("is used before `late`"), "{err}");
}

#[test]
fn test_return_after_a_short_circuit_whose_right_side_reassigns_a_var() {
    let out = run(&prog(
        r#"
val f = (c: Boolean, n: Int32): Int32 =>
  var t = 0
  val ok = c && (if n > 0 then
    t = 5
    true
  else false)
  if ok then return t
  return t + 100
print(toString(f(true, 1)))
print(toString(f(true, 0)))
print(toString(f(false, 1)))
"#,
    ));
    assert_eq!(out, ["5", "100", "100"]);
    rejects(
        r#"
val f = (c: Boolean, n: Int32): Int32 =>
  var x: Int32 | Null = 5
  if x == null then return 0
  val ok = c && (if n > 0 then
    x = null
    true
  else false)
  if ok then return 7
  return x + 1
"#,
        "Cannot apply operator",
    );
}

#[test]
fn test_return_empty_arrays_are_materialised_in_the_joined_result_type() {
    let out = run(&prog(
        r#"
val f = (c: Boolean): Int32[] =>
  if c then return []
  val xs: Int32[] = [1, 2]
  return xs
val g = (c: Boolean) =>
  if c then return []
  val xs: Int32[] = [1, 2]
  return xs
val h = (c: Boolean) =>
  if c then return []
  return [3, 4]
val o = (c: Boolean) =>
  if c then return { "a": [] }
  return { "a": [1, 2] }
val m = (c: Boolean, n: Int32) =>
  if n == 1 then return [1]
  if c then return []
  return [2, 3]
val a = f(true)
push(a, 9)
val b = g(true)
push(b, 8)
val d = h(true)
push(d, 7)
val e = o(true)
push(e["a"], 5)
print(toString(a))
print(toString(b))
print(toString(d))
print(toString(e["a"]))
print(toString(m(true, 0)))
print(toString(m(false, 1)))
"#,
    ));
    assert_eq!(out, ["[9]", "[8]", "[7]", "[5]", "[]", "[1]"]);
}

#[test]
fn test_return_empty_array_from_an_unannotated_call_joined_with_a_typed_array_is_rejected() {
    rejects(
        r#"
val mk = () => []
val f = (c: Boolean, n: Int32) =>
  if n == 1 then return mk()
  if c then return [3]
  return [1, 2]
"#,
        "cannot infer the element type of this empty array",
    );
    let out = run(&prog(
        r#"
val mk = (): Int32[] => []
val f = (c: Boolean) =>
  if c then return mk()
  return [1, 2]
val y = f(true)
push(y, 8)
print(toString(y))
"#,
    ));
    assert_eq!(out, ["[8]"]);
}

#[test]
fn test_return_does_not_let_a_val_with_effects_move_past_it() {
    let out = run(&prog(
        r#"
var log = 0
val bump = (): Int32 =>
  log = log + 1
  return log
val f = (c: Boolean): Int32 =>
  val x = bump()
  if c then return log
  return x + log
print(toString(f(true)))
print(toString(f(false)))
val g = (c: Boolean, n: Int32): Int32 =>
  var v = n
  val snapshot = v
  if c then
    v = 100
    return v + snapshot
  v = v + 1
  return snapshot + v
print(toString(g(true, 5)))
print(toString(g(false, 5)))
"#,
    ));
    assert_eq!(out, ["1", "4", "105", "11"]);
}

#[test]
fn test_return_does_not_let_a_faulting_val_move_past_it() {
    let err = run_expecting_fault(&prog(
        r#"
val h = (xs: Int32[], i: Int32): Int32 =>
  val e = xs[i]
  if i > 5 then return -1
  return e
print(toString(h([1, 2, 3], 7)))
"#,
    ));
    assert!(err.contains("out of bounds"), "{err}");
}

#[test]
fn test_return_assignment_that_keeps_the_narrowing_in_the_surviving_branch() {
    let out = run(&prog(
        r#"
val f = (): Int32 =>
  var x: Int32 | Null = 3
  if x == null then return 0 else x = 5
  return x + 1
val g = (): Int32 =>
  var x: Int32 | Null = 3
  if x != null then x = 7 else return 0
  return x + 1
print(toString(f()))
print(toString(g()))
"#,
    ));
    assert_eq!(out, ["6", "8"]);
}

#[test]
fn test_return_inline_lambda_body_that_is_not_a_block_has_the_declared_result_type() {
    let out = run(&prog(
        r#"
import { sort } from "std/array"
import { reduce } from "std/iter"
print(toString([1, 2, 3].filter(x => return x > 1)))
print(toString([3, 1, 2].sort((a, b) => return a - b)))
print(toString([1, 2, 3].map(x => if x > 1 then return "a" else 2)))
print(toString([1, 2, 3].map(x => if x > 1 then return 2.5 else 1)))
print(toString([1, 2, 3].reduce(0, (a: Int32, b: Int32) => return a + b)))
val r = [1, 2, 3].filter(x =>
  return x > 1
)
print(toString(r))
val recs = [1, 2, 3].map(x => if x > 1 then return { "n": x } else { "n": 0 })
print(toString(recs))
val keep = (x: Int32) => if x > 1 then return true else false
print(toString([1, 2, 3].filter(keep)))
"#,
    ));
    assert_eq!(
        out,
        ["[2, 3]", "[1, 2, 3]", "[2, \"a\", \"a\"]", "[1.0, 2.5, 2.5]", "6", "[2, 3]", "[{\"n\": 0}, {\"n\": 2}, {\"n\": 3}]", "[2, 3]"]
    );
}

#[test]
fn test_return_index_fact_is_dropped_when_the_surviving_branch_assigns_a_variable_in_its_path() {
    rejects(
        r#"
val f = (m: { String: String }, k: String): String =>
  var key = k
  if m[key] == null then return "none" else key = "zzz"
  return m[key]
"#,
        "Expected type String",
    );
    rejects(
        r#"
val f = (m: { String: { String: String } }, k: String): String =>
  var outer = m
  if outer["a"]["b"] == null then return "none" else outer = m
  return outer["a"]["b"]
"#,
        "Expected type String",
    );
    rejects(
        r#"
type R = { "a": { "b": String | Null } }
val f = (r: R, s: R): String =>
  var cur = r
  if cur["a"]["b"] == null then return "none" else cur = s
  return cur["a"]["b"]
"#,
        "Expected type String",
    );
}

#[test]
fn test_return_index_fact_is_dropped_after_a_call_in_the_surviving_branch() {
    rejects(
        r#"
val clear = (m: { String: String | Null }): Null =>
  m["a"] = null
  return null
val f = (m: { String: String | Null }, k: String): String =>
  if m[k] == null then return "none" else clear(m)
  return m[k]
"#,
        "Expected type String",
    );
    rejects(
        r#"
val f = (m: { String: String | Null }, k: String): String =>
  val wipe = (): Null =>
    m[k] = null
    return null
  if m[k] == null then return "none" else wipe()
  return m[k]
"#,
        "Expected type String",
    );
    rejects(
        r#"
val f = (m: { String: String | Null }, k: String): String =>
  if m[k] == null then return "none" else m[k] = null
  return m[k]
"#,
        "Expected type String",
    );
}

#[test]
fn test_return_index_fact_survives_a_surviving_branch_that_touches_nothing_it_mentions() {
    let out = run(&prog(
        r#"
val f = (m: { String: String | Null }, k: String): String =>
  var other = 0
  if m[k] == null then return "none" else other = 1
  return "${m[k]}${other}"
val g = (r: { "a": { "b": String | Null } }): String =>
  var n = 0
  if r["a"]["b"] == null then return "none" else n = n + 1
  return "${r["a"]["b"]}${n}"
print(f({ "a": "1" }, "a"))
print(f({ "a": null }, "a"))
print(g({ "a": { "b": "x" } }))
"#,
    ));
    assert_eq!(out, ["11", "none", "x1"]);
}

#[test]
fn test_return_stream_closed_in_a_returning_arm_of_a_typed_match_is_not_consumed_afterwards() {
    let (ok, out) = check_source(&prog(
        r#"
import { readStream, close } from "std/stream"
type Z = { "a": Int32 } | { "b": String }
val f = (n: Int32): Z =>
  val s = readStream("/dev/null")
  val z: Z = match n
    is 0 =>
      s.close()
      return { "a": 1 }
    else => { "b": "x" }
  s.close()
  return z
"#,
    ));
    assert!(ok, "{out}");
}

#[test]
fn test_each_arm_of_a_typed_match_starts_from_the_streams_consumed_before_the_match() {
    let (ok, out) = check_source(&prog(
        r#"
import { readStream, close } from "std/stream"
val f = (n: Int32): Int32 =>
  val s = readStream("/dev/null")
  val z: Int32 = match n
    is 0 =>
      s.close()
      1
    else =>
      s.close()
      2
  return z
"#,
    ));
    assert!(ok, "{out}");
}

#[test]
fn test_migrate_return_reports_the_line_of_a_discarded_assignment_after_non_ascii_text() {
    let dir = std::env::temp_dir().join(format!("lin_migrate_utf8_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("u.lin");
    let source = "// héllo wörld — ünïcode ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓\n// ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓ ✓\nvar total = 0\nval bump = (n: Int32) =>\n  val k = n + 1\n  total = k\n";
    fs::write(&path, source).unwrap();
    let out = lin_cmd().args(["migrate-return", path.to_str().unwrap()]).output().expect("migrate-return");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(err.contains("u.lin: line 6:"), "{err}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_migrate_return_rewrites_no_file_when_a_later_file_fails() {
    let dir = std::env::temp_dir().join(format!("lin_migrate_atomic_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let good = dir.join("a.lin");
    let bad = dir.join("b.lin");
    let source = "val h = (x: Int32): Int32 => x + 1\nval g = (x: Int32): Int32 =>\n  val y = h(x)\n  h(y)\n";
    fs::write(&good, source).unwrap();
    fs::write(&bad, "val = = =\n").unwrap();
    let out = lin_cmd().args(["migrate-return", dir.to_str().unwrap()]).output().expect("migrate-return");
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(&good).unwrap(), source, "a.lin was rewritten although b.lin failed");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_return_on_every_path_of_an_inlined_lambda_has_no_dead_fallthrough_value() {
    let src = prog(
        r#"
val one = [1, 2].map(x => if x == 1 then return { "a": "s" } else return { "a": "t" })
print(toString(one))
val two = [1, 2, 7].map(x =>
  if x == 1 then
    val q = x
    return [q, 1]
  else
    return [2]
)
print(toString(two))
val g = (x: Int32) =>
  match x
    is 1 => return "one"
    else => return "other"
print(toString([1, 2].map(g)))
"#,
    );
    let want = ["[{\"a\": \"s\"}, {\"a\": \"t\"}]", "[[1, 1], [2], [2]]", "[\"one\", \"other\"]"];
    assert_eq!(run(&src), want);
    assert_eq!(run_rc_exact(&src), want);
}

#[test]
fn test_code_after_a_return_only_warns_whatever_the_declared_return_type() {
    let source = prog(
        r#"
val f = (n: Int32): Int32 =>
  return n
  print("never")
val g = (n: Int32): Int32[] =>
  val pair: [Int32, Int32] = [n, 2]
  return pair
  print("never")
print(toString(f(1)))
print(toString(g(1)))
"#,
    );
    let (ok, out) = check_source(&source);
    assert!(ok, "{out}");
    assert!(out.contains("unreachable code: control never gets here"), "{out}");
    assert_eq!(run(&source), vec!["1", "[1, 2]"]);
}

#[test]
fn test_a_call_before_the_definition_reads_the_declared_return_type() {
    let dir = std::env::temp_dir().join(format!("lin_forward_ret_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("mod_types.lin"), r##"export type Fail = Error
export type Pt = { "x": Int32, "y": Int32 }
export type Wrapped<T> = { "value": T }
export type Tagged = Error & { "path": String }
"##).unwrap();
    let main = r##"import { print } from "std/io"
import { Fail, Pt, Wrapped, Tagged } from "{dir}/mod_types"
import { date, Date } from "std/datetime"
import { async, await } from "std/async"
import { toString } from "std/string"

val viaAlias = (n: Int32) =>
  val e = alias2(n)
  return "${e["message"]} ${e}"
val viaImported = (n: Int32) =>
  val e = imported(n)
  return "${e["message"]} ${e}"
val viaGeneric = (n: Int32) =>
  val e = generic(n)
  return "${e["value"]["message"]} ${e}"
val viaTagged = (n: Int32) =>
  val e = tagged(n)
  return "${e["message"]} ${e["path"]} ${e}"
val viaLaterType = (n: Int32) =>
  val e = laterType(n)
  return "${e["message"]} ${e}"
val viaDate = () =>
  val d = aDate()
  return match d
    is Error => d["message"]
    else => "${d["day"]} ${d}"
val viaInferred = (n: Int32) =>
  val e = inferred(n)
  return "${e["message"]} ${e}"
val viaDefault = (n: Int32) =>
  val e = withDefault(n)
  return "${e["message"]} ${e} ${withDefault(n, "q")["message"]}"
val viaOverload = (n: Int32) => "${over(n)["message"]} ${over("s")["message"]}"
val viaMutual = (n: Int32) => "${ping(n)["message"]} ${ping(n + 1)}"
val viaValue = (n: Int32) =>
  val f = laterValue
  val rec = { "f": laterValue }
  val g = rec["f"]
  val h: (Int32) => Error = laterValue
  return "${f(n)["message"]} ${g(n)} ${h(n)}"
val viaTail = (n: Int32): Error => tailTarget(n)
val viaAsync = (n: Int32) =>
  val p = async(() => asyncTarget(n))
  val r = await(p)
  return "${r}"
val countdown = (n: Int32): Error =>
  if n <= 0 then
    return { "type": "error", "message": "done" }
  val deeper = countdown(n - 1)
  return { "type": "error", "message": "${n}>${deeper["message"]}" }
val outer = (n: Int32) =>
  val first = (k: Int32) =>
    val e = second(k)
    return "${e["message"]} ${e}"
  val second = (k: Int32): Error =>
    return { "type": "error", "message": "nested ${k}" }
  return first(n)
val viaLambdaParam = (n: Int32) => apply(laterValue, n)
val apply = (f: (Int32) => Error, n: Int32) => "${f(n)}"

type E1 = Error
type E2 = E1
val alias2 = (n: Int32): E2 =>
  return { "type": "error", "message": "alias ${n}" }
val imported = (n: Int32): Fail =>
  return { "type": "error", "message": "imported ${n}" }
val generic = (n: Int32): Wrapped<Error> =>
  return { "value": { "type": "error", "message": "generic ${n}" } }
val tagged = (n: Int32): Tagged =>
  return { "type": "error", "message": "tagged ${n}", "path": "p" }
val laterType = (n: Int32): Late =>
  return { "type": "error", "message": "late ${n}" }
type Late = Error
val aDate = (): Date | Error =>
  return date(2024i64, 1i64, 2i64)
val inferred = (n: Int32) =>
  return { "type": "error", "message": "inferred ${n}" }
val withDefault = (n: Int32, s: String = "d"): Error =>
  return { "type": "error", "message": "${s}${n}" }
val over = (n: Int32): Error =>
  return { "type": "error", "message": "int ${n}" }
val over = (s: String): Error =>
  return { "type": "error", "message": "str ${s}" }
val ping = (n: Int32): Error =>
  return if n <= 0 then { "type": "error", "message": "ping ${n}" } else pong(n - 1)
val pong = (n: Int32): Error =>
  return if n <= 0 then { "type": "error", "message": "pong ${n}" } else ping(n - 1)
val laterValue = (n: Int32): Error =>
  return { "type": "error", "message": "value ${n}" }
val tailTarget = (n: Int32): Error =>
  return { "type": "error", "message": "tail ${n}" }
val asyncTarget = (n: Int32): Error =>
  return { "type": "error", "message": "async ${n}" }

print(viaAlias(1))
print(viaImported(2))
print(viaGeneric(3))
print(viaTagged(4))
print(viaLaterType(5))
print(viaDate())
print(viaInferred(6))
print(viaDefault(7))
print(viaOverload(8))
print(viaMutual(3))
print(viaValue(9))
print("${viaTail(10)}")
print(viaAsync(11))
print(outer(12))
print(viaLambdaParam(13))
print("${countdown(2)}")
"##.replace("{dir}", dir.to_str().unwrap());
    let want = [
        r##"alias 1 {"type": "error", "message": "alias 1"}"##,
        r##"imported 2 {"type": "error", "message": "imported 2"}"##,
        r##"generic 3 {"value": {"type": "error", "message": "generic 3"}}"##,
        r##"tagged 4 p {"type": "error", "message": "tagged 4", "path": "p"}"##,
        r##"late 5 {"type": "error", "message": "late 5"}"##,
        r##"2 {"year": 2024, "month": 1, "day": 2}"##,
        r##"inferred 6 {"type": "error", "message": "inferred 6"}"##,
        r##"d7 {"type": "error", "message": "d7"} q7"##,
        r##"int 8 str s"##,
        r##"pong 0 {"type": "error", "message": "ping 0"}"##,
        r##"value 9 {"type": "error", "message": "value 9"} {"type": "error", "message": "value 9"}"##,
        r##"{"type": "error", "message": "tail 10"}"##,
        r##"{"type": "error", "message": "async 11"}"##,
        r##"nested 12 {"type": "error", "message": "nested 12"}"##,
        r##"{"type": "error", "message": "value 13"}"##,
        r##"{"type": "error", "message": "2>1>done"}"##,
    ];
    assert_eq!(run(&main), want);
    let mut unoptimised = lin_cmd();
    unoptimised.env("LIN_NO_OPT", "1");
    let out = Command::new(compiled_ok(unoptimised, &main)).output().expect("run the unoptimised build");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().collect::<Vec<_>>(), want);
}

#[test]
fn test_a_function_read_before_it_is_defined_returns_what_an_annotated_binding_would() {
    let source = prog(
        r##"
type N = { "type": "error", "message": String }
val early = () =>
  val n: N = { "type": "error", "message": "a" }
  val w = late(n)
  w["message"] = "changed"
  return n["message"]
val late = (e: N): Error =>
  return e
val after = () =>
  val n: N = { "type": "error", "message": "a" }
  val w = late(n)
  w["message"] = "changed"
  return n["message"]
val bound = () =>
  val n: N = { "type": "error", "message": "a" }
  val w: Error = n
  w["message"] = "changed"
  return n["message"]
print("${early()} ${after()} ${bound()}")
"##,
    );
    assert_eq!(run(&source), vec!["a a a"]);
}

#[test]
fn test_error_returns_across_an_import_cycle() {
    let dir = std::env::temp_dir().join(format!("lin_forward_cycle_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.lin"), r##"import { useMk, viaVal } from "./b"
import { print } from "std/io"
export val mk = (n: Int32): Error =>
  return { "type": "error", "message": "a ${n}" }
export val mk2 = (n: Int32): Int32 | Error =>
  return if n > 5 then n else mk(n)
export val go = (): Null =>
  print(useMk(3))
  print(viaVal(4))
"##).unwrap();
    std::fs::write(dir.join("b.lin"), r##"import { mk, mk2 } from "./a"
export val useMk = (n: Int32): String =>
  val e = mk(n)
  return "${e["message"]} ${e}"
export val viaVal = (n: Int32): String =>
  val e = mk2(n)
  return if e is Error then "err ${e["message"]}" else "ok ${e}"
"##).unwrap();
    let from_a = r##"import { go } from "{dir}/a"
go()
"##;
    let from_b = r##"import { useMk, viaVal } from "{dir}/b"
import { mk } from "{dir}/a"
import { print } from "std/io"
print("${useMk(1)} ${viaVal(2)} ${mk(9)}")
"##;
    let at = dir.to_str().unwrap();
    assert_eq!(
        run(&from_a.replace("{dir}", at)),
        vec![r#"a 3 {"type": "error", "message": "a 3"}"#, "err a 4"]
    );
    assert_eq!(
        run(&from_b.replace("{dir}", at)),
        vec![r#"a 1 {"type": "error", "message": "a 1"} err a 2 {"type": "error", "message": "a 9"}"#]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_return_warns_when_a_callback_ends_in_a_call_whose_value_is_used() {
    let (_, out) = check_source(
        r#"import { print } from "std/io"
import { map } from "std/iter"
val double = (x: Int32): Int32 => x * 2
val xs = [1, 2, 3]
val ys = xs.map(x =>
  val y = x + 1
  double(y))
print("${ys}")
print(xs.map(x =>
  val y = x + 1
  y.double()))
"#,
    );
    assert_eq!(out.matches("add `return` in front of it").count(), 2, "{out}");
}

#[test]
fn test_return_keeps_quiet_about_a_callback_that_ends_in_a_call_made_for_its_effect() {
    let (ok, out) = check_source(
        r#"import { print } from "std/io"
import { map, for } from "std/iter"
import { push } from "std/array"
var log: Int32[] = []
val note = (x: Int32): Int32 =>
  log.push(x)
  return x
val xs = [1, 2, 3]
xs.for(x =>
  val y = x + 1
  note(y))
xs.map(x =>
  val y = x + 1
  note(y))
val pushed = xs.map(x =>
  val y = x + 1
  log.push(y))
val f = () =>
  val y = 1
  xs.map(x =>
    val z = x + y
    note(z))
  return xs.for(x =>
    val z = x + 1
    note(z))
f()
print("${pushed}")
"#,
    );
    assert!(ok && !out.contains("is discarded"), "{out}");
}
