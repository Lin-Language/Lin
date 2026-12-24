//! Functions with default arguments held as values: how many arguments a value requires is its own.

use super::*;

const LIB: &str = r##"
export val add = (x: Int32, y: Int32 = 5): Int32 => x + y
export val pick = <T>(x: T, n: Int32 = 2): String => "${x}:${n}"
export val label = (x: String, mark: String = "!"): String => "${x}${mark}"
export val alias = add
export val table = [add]
"##;

#[test]
fn test_an_imported_function_value_keeps_its_defaults() {
    let src = r##"import { print } from "std/io"
import { map } from "std/iter"
import { add, pick, label, alias, table } from "./{LIB}"

val call = (): Null =>
  val g = add
  print(g(1))
  return null

val g = add
print(g(1))
print(g(1, 1))
val fs = [add]
print(fs[0](2))
val r = { "f": label }
print(r["f"]("a"))
val h = if fs.map(f => f(0))[0] == 5 then add else alias
print(h(3))
var v = add
print(v(4))
val m = { "a": add }
print(m["a"](5))
print(table[0](6))
val p = pick
print(p(7))
val part = add(10,)
print(part())
print(part(1))
val lpart = label("z",)
print(lpart())
print([1, 2].map(add))
call()
"##;
    if let Some(out) = run_asan_case_lib(src, Some(LIB), true, true) {
        assert_eq!(out, ["6", "2", "7", "a!", "8", "9", "10", "11", "7:2", "15", "11", "z!", "[1, 3]", "6"]);
    }
}

#[test]
fn test_a_partial_application_keeps_the_defaults_it_leaves() {
    let src = r##"import { print } from "std/io"

val f3 = (a: Int32, b: Int32 = 20, c: Int32 = 300): Int32 => a + b + c
val mk = (a: Int32, b: Int32 = 1) => (x: Int32) => a + b + x

val p = f3(1,)
print(p())
print(p(50))
print(p(50, 500))
val two = f3(1, 2,)
print(two())
val q = p(2,)
print(q())
print(q(3))
val held = f3
val r = held(1,)
print(r(50))
print([p][0](60))
val base = 7
val local = (): Null =>
  val d = (a: String, b: Int32 = base): String => "${a}${b}"
  val dp = d("n",)
  print(dp())
  return null
local()
val g = mk
print(g(1)(100))
val h = mk(5,)
print(h()(1000))
"##;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, ["321", "351", "551", "303", "303", "6", "351", "361", "n7", "102", "1006"]);
    }
}

// The value may require fewer or more arguments than the type it is held at, and may have other defaults.
#[test]
fn test_the_arguments_a_function_value_requires_are_its_own() {
    let src = r##"import { print } from "std/io"
import { push } from "std/array"
import { map, reduce } from "std/iter"

val d1 = (a: Int32, b: Int32 = 2): Int32 => a * 100 + b
val d0 = (a: Int32 = 7, b: Int32 = 8): Int32 => a * 100 + b
val d2 = (a: Int32, b: Int32): Int32 => a * b
val one = (a: Int32): Int32 => a * 10
val s1 = (a: Int32 = 4): Int32 => a * 1000

var g = d1
print(g(5))
g = d0
print(g(5))
g = s1
print(g(5))
print(g(5, 6))
g = one
print(g(5))
g = d2
print(g(5, 6))
g = d1
print(g(5))

var back = d2
back = d1
print(back(5, 6))

val fs = [d1]
fs.push(one)
fs.push(d0)
print(fs.map(f => f(3)))

val byName = { "x": d1 }
byName["x"] = d0
print(byName["x"](1))

val pick = <T>(a: T, b: T): T => b
print(pick(d1, one)(1))

val opaque = (f: Function) => f(1)
print(opaque(d1))
print(opaque(d0))

print([2, 1].map(d1))
print([2, 1].reduce(0, (acc: Int32, x: Int32, i: Int32 = 9) => acc * 10 + x + i))
"##;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(
            out,
            ["502", "508", "5000", "5000", "50", "30", "502", "506", "[302, 30, 308]", "108", "10", "102", "108", "[200, 101]", "22"]
        );
    }
}

#[test]
fn test_a_function_value_with_defaults_runs_on_threads() {
    let src = r##"import { print } from "std/io"
import { async, await, worker, request, close } from "std/async"

val add = (a: Int32, b: Int32 = 2): Int32 => a + b

val main = (): Null =>
  val f = add
  val p = add(10,)
  print(async(() => f(1)).await())
  print(async(() => p()).await())
  val w = worker((n: Int32) => f(n) + p(), () => null)
  print(w.request(3))
  w.close()
  return null
main()
"##;
    if let Some(out) = run_asan_case(src, true, false) {
        assert_eq!(out, ["3", "12", "17"]);
    }
}

const MISSING_SECOND: &str = "Runtime error: the call does not pass argument 2, and the function has no default for it";

/// A fault from its `Runtime error:` to the end, so that a repeated prefix or a second line shows.
fn fault_message(stderr: &str) -> &str {
    stderr.find("Runtime error:").map_or(stderr, |at| stderr[at..].trim_end())
}

#[test]
fn test_a_missing_argument_with_no_default_is_a_fault() {
    let src = r##"
val d1 = (a: Int32, b: Int32 = 2): Int32 => a + b
val d2 = (a: Int32, b: Int32): Int32 => a * b
var g = d1
g = d2
g(1)
"##;
    let err = run_expecting_fault(src);
    assert_eq!(fault_message(&err), MISSING_SECOND, "{err}");

    let partial = r##"
val d1 = (a: Int32, b: Int32 = 2, c: Int32 = 3): Int32 => a + b + c
val d2 = (a: Int32, b: Int32, c: Int32 = 3): Int32 => a * b * c
var g = d1
g = d2
val p = g(1,)
p()
"##;
    let err = run_expecting_fault(partial);
    assert_eq!(fault_message(&err), MISSING_SECOND, "{err}");
}

#[test]
fn test_a_missing_argument_fault_is_caught_at_an_async_boundary() {
    let src = r##"import { print } from "std/io"
import { async, await } from "std/async"

val d1 = (a: Int32, b: String = "d"): String => "${a}${b}"
val d2 = (a: Int32, b: String): String => "${a}${b}"

val work = (i: Int32): String =>
  var g = d1
  if i > 0 then g = d2
  val kept = "kept${i}"
  val r = g(i)
  return "${kept} ${r}"

print(async(() => work(0)).await())
print(if async(() => work(1)).await() is Error then "fault" else "value")
"##;
    if let Some(out) = run_asan_case_full_env(src, None, true, true, true, &[("LIN_UNWIND_PADS", "1")]) {
        assert_eq!(out, ["kept0 0d", "fault"]);
    }
}

#[test]
fn test_a_local_function_passing_itself_keeps_its_defaults() {
    let src = r##"import { print } from "std/io"

val outer = (): Null =>
  val step = 10
  val apply = (f: Function, n: Int32): Int32 => f(n)
  val down = (n: Int32, by: Int32 = step): Int32 =>
    if n <= 0 then return by
    val held = down
    val part = down(n - by,)
    return apply(down, n - by) + held(0) + part()
  print(down(25))
  print([down][0](25))
  return null
outer()
"##;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, ["150", "150"]);
    }
}
