use super::*;

const LOCAL_FN_GROUPS_SRC: &str = r##"import { print } from "std/io"
import { map } from "std/iter"

val ctxIf = (n: Int32): Int32 =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return if even(n) then 1 else 0

val ctxMatchScrutinee = (n: Int32): Int32 =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return match even(n)
    is true => 10
    else => 20

val ctxGuard = (n: Int32): Int32 =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return match n
    else when even(n) => 1
    else => 2

val ctxNestedBlock = (n: Int32): Int32 =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  val r = if n >= 0 then
    val inner = even(n)
    if inner then 5 else 6
  else 0
  return r

val ctxOperand = (n: Int32): Int32 =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  val both = even(n) && odd(n + 1)
  return (if even(n) then 1 else 0) + (if odd(n) then 10 else 0) + (if both then 100 else 0)

val ctxInterp = (n: Int32): String =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return "${even(n)}-${odd(n)}"

val ctxTail = (n: Int32): Boolean =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return even(n)

val ctxLater = (n: Int32): Boolean =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  val viaEven = (k: Int32): Boolean => even(k) && !odd(k)
  return viaEven(n)

val ctxLambda = (n: Int32): Boolean[] =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return [n, n + 1, n + 2].map(k => even(k))

val ctxPassAsValue = (n: Int32): Boolean[] =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return [n, n + 1].map(even)

val sizeThree = (n: Int32): Int32 =>
  val a = (k: Int32): Int32 => if k <= 0 then 0 else 1 + b(k - 1)
  val b = (k: Int32): Int32 => if k <= 0 then 0 else 2 + c(k - 1)
  val c = (k: Int32): Int32 => if k <= 0 then 0 else 3 + a(k - 1)
  return a(n) * 1000 + b(n) * 10 + c(n)

val sizeFour = (n: Int32): Int32 =>
  val p = (k: Int32): Int32 => if k <= 0 then 0 else 1 + q(k - 1)
  val q = (k: Int32): Int32 => if k <= 0 then 0 else 2 + r(k - 1)
  val r = (k: Int32): Int32 => if k <= 0 then 0 else 3 + s(k - 1)
  val s = (k: Int32): Int32 => if k <= 0 then 0 else 4 + p(k - 1)
  return p(n) * 10000 + q(n) * 100 + s(n)

val withCaptures = (n: Int32, scale: Int32): Int32 =>
  var calls = 0
  val bonus = scale * 2
  val label = [1, 2]
  val even = (k: Int32): Boolean =>
    calls = calls + 1
    return if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean =>
    calls = calls + bonus
    return if k == 0 then false else even(k - 1)
  val r = even(n)
  return calls + (if r then 1000 else 0) + label[1] * 0

val betweenMembers = (n: Int32): Int32 =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val unrelated = n * 100
  var counter = 7
  counter = counter + 1
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  val after = unrelated + counter
  return after + (if even(n) then 1 else 0)

val nestedGroups = (n: Int32): Int32 =>
  val outerA = (k: Int32): Int32 =>
    val innerX = (j: Int32): Int32 => if j <= 0 then 0 else 1 + innerY(j - 1)
    val innerY = (j: Int32): Int32 => if j <= 0 then 0 else 2 + innerX(j - 1)
    return if k <= 0 then 0 else innerX(k) + outerB(k - 1)
  val outerB = (k: Int32): Int32 => if k <= 0 then 0 else 100 + outerA(k - 1)
  return outerA(n)

val siblingValueInBody = (n: Int32): Boolean =>
  val even = (k: Int32): Boolean => if k == 0 then true else [k - 1].map(odd)[0]
  val odd = (k: Int32): Boolean => if k == 0 then false else [k - 1].map(j => even(j))[0]
  return even(n)

val escaping = (n: Int32): (Int32) => Boolean =>
  val tag = n + 1
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then tag < 0 else even(k - 1)
  return even

val escapingRecord = (n: Int32): { "e": (Int32) => Boolean, "o": (Int32) => Boolean } =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then n < 0 else even(k - 1)
  return { "e": even, "o": odd }

print("${ctxIf(4)} ${ctxIf(5)}")
print("${ctxMatchScrutinee(4)} ${ctxMatchScrutinee(5)}")
print("${ctxGuard(4)} ${ctxGuard(5)}")
print("${ctxNestedBlock(4)} ${ctxNestedBlock(5)}")
print("${ctxOperand(4)} ${ctxOperand(5)}")
print("${ctxInterp(4)} ${ctxInterp(5)}")
print("${ctxTail(4)} ${ctxTail(5)}")
print("${ctxLater(4)} ${ctxLater(5)}")
print("${ctxLambda(4)} ${ctxPassAsValue(4)}")
print("${sizeThree(10)} ${sizeFour(10)}")
print("${withCaptures(10, 3)} ${withCaptures(3, 2)}")
print("${betweenMembers(4)} ${betweenMembers(5)}")
print("${nestedGroups(5)}")
print("${siblingValueInBody(6)} ${siblingValueInBody(7)}")
val e = escaping(3)
val rec = escapingRecord(2)
print("${e(10)} ${e(7)} ${rec["e"](6)} ${rec["o"](5)}")
"##;

#[test]
fn test_local_function_groups_in_every_call_context() {
    assert_eq!(run(LOCAL_FN_GROUPS_SRC), &["1 0", "10 20", "1 2", "5 6", "101 10", "true-false false-true", "true false", "true false", "[true, false, true] [true, false]", "19221 232525", "1036 10", "409 508", "212", "true false", "true false true true"]);
}

#[test]
fn test_local_function_groups_under_asan() {
    if let Some(out) = run_asan_case(LOCAL_FN_GROUPS_SRC, true, true) {
        assert_eq!(out, &["1 0", "10 20", "1 2", "5 6", "101 10", "true-false false-true", "true false", "true false", "[true, false, true] [true, false]", "19221 232525", "1036 10", "409 508", "212", "true false", "true false true true"]);
    }
}

#[test]
fn test_local_function_groups_do_not_leak_per_call() {
    let body = LOCAL_FN_GROUPS_SRC.split("print(\"${ctxIf(4)}").next().unwrap().to_string();
    assert_no_per_call_leak(
        |n| {
            format!(
                r##"{body}
val tailRec = (n: Int32, acc: Int32): Int32 =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return if n == 0 then acc else tailRec(n - 1, acc + (if even(n) then 1 else 0))

var total = 0
range(0, {n}).for(i =>
  val e = escaping(i)
  val rec = escapingRecord(i)
  if e(4) then total = total + 1
  if rec["o"](3) then total = total + 1
  total = total + ctxIf(i) + ctxMatchScrutinee(i) + ctxGuard(i) + ctxNestedBlock(i) + ctxOperand(i)
  total = total + (if ctxTail(i) then 1 else 0) + (if ctxLater(i) then 1 else 0)
  total = total + sizeThree(5) + sizeFour(5) + withCaptures(5, 2) + betweenMembers(i) + nestedGroups(3)
  total = total + tailRec(20, 0) + (if siblingValueInBody(i) then 1 else 0)
)
print("${{total > 0}}")
"##
            )
            .replace("import { map } from", "import { map, range, for } from")
        },
        "local_fn_groups",
    );
}

#[test]
fn test_tail_recursive_function_with_local_group_does_not_leak() {
    assert_no_per_call_leak(
        |n| {
            r##"import { print } from "std/io"
val f = (n: Int32, acc: Int32): Int32 =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return if n == 0 then acc else f(n - 1, acc + (if even(n) then 1 else 0))
print("${f(%N%, 0)}")
"##
            .replace("%N%", &(n * 10).to_string())
        },
        "local_fn_group_tail",
    );
}

#[test]
fn test_local_function_group_called_in_if_condition_first_statement_forward_reference() {
    assert_eq!(
        run(r##"import { print } from "std/io"
val g = (n: Int32): Int32 =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return if even(n) then 1 else 0
print("${g(4)} ${g(5)}")
"##),
        vec!["1 0"]
    );
}

#[test]
fn test_pure_val_with_side_effecting_call_is_not_sunk_into_a_branch() {
    assert_eq!(
        run(r##"import { print } from "std/io"
val f = (a: Int32): Int32 =>
  val unused = print("side effect")
  return if a > 5 then 100 else 1
print("${f(0)}")
"##),
        vec!["side effect", "1"]
    );
}

#[test]
fn test_val_calling_closure_that_mutates_a_var_is_not_sunk_past_its_read() {
    assert_eq!(
        run(r##"import { print } from "std/io"
val f = (a: Int32): Int32 =>
  var u: Int32 = 2
  val bump = (k: Int32): Int32 =>
    u = u + 1
    return k
  val ignored = bump(4)
  return if (a <= 1) && (u == 2) then 100 else u
print("${f(0)}")
"##),
        vec!["3"]
    );
}

#[test]
fn test_closure_capture_descriptors_of_different_cell_counts_link() {
    assert_eq!(
        run(r##"import { print } from "std/io"
import { map } from "std/iter"
val f = (n: Int32): Int32 =>
  var a = 0
  var b = 0
  val one = (k: Int32): Int32 =>
    a = a + k
    return a
  val two = (k: Int32): Int32 =>
    a = a + k
    b = b + k
    return a + b
  val xs = [1, 2].map(one)
  val ys = [1, 2].map(two)
  return xs[1] + ys[1] + n
print("${f(1)}")
"##),
        vec!["13"]
    );
}

#[test]
fn test_branch_blocks_inside_parens_after_an_earlier_dedent() {
    let (ok, msg) = check_source(r##"val f = (a: Int32): Int32 =>
  var t: Int32 = 1
  if a > 0 then
    val k1 = (a == 2) && (if true then
      t = 2
      true
    else false)
  val k2 = (a == 2) || (if true then
    t = 1
    true
  else false)
  return t
"##);
    assert!(ok, "{msg}");
}

#[test]
fn test_local_function_group_capturing_a_binding_declared_between_members() {
    assert_eq!(run(r##"import { print } from "std/io"
val f = (n: Int32): Int32 =>
  val a = (k: Int32): Int32 => if k <= 0 then 0 else 1 + b(k - 1)
  val bonus = n * 100
  val b = (k: Int32): Int32 => if k <= 0 then 0 else bonus + a(k - 1)
  return a(4)
print("${f(2)}")
"##), vec!["402"]);
}

#[test]
fn test_local_function_group_with_every_kind_of_binding_between_members() {
    assert_eq!(run(r##"import { print } from "std/io"
val f = (n: Int32): String =>
  var count = 0
  val label = "x${n}"
  val {p, q} = {"p": n, "q": 2}
  val [u, v] = [n, 3]
  val a = (k: Int32): Int32 =>
    count = count + 1
    return if k <= 0 then p else 1 + b(k - 1)
  val g = (k: Int32): Int32 => k + 1
  val m = g(2)
  val b = (k: Int32): Int32 => if k <= 0 then q + u else v + a(k - 1)
  return "${label}:${a(3)}:${count}:${m}"
print(f(5))
"##), vec!["x5:12:2:3"]);
}

#[test]
fn test_non_group_function_between_group_members_is_lowered_in_place() {
    assert_eq!(run(r##"import { print } from "std/io"
val f = (n: Int32): Int32 =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val h = (k: Int32): Int32 => k * n
  val r = h(3)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return r + (if even(n) then 1 else 0)
print("${f(4)}")
"##), vec!["13"]);
}

#[test]
fn test_local_function_group_used_before_a_captured_binding_is_rejected() {
    let msg = run_expect_err(r##"import { print } from "std/io"
val f = (n: Int32): Int32 =>
  val a = (k: Int32): Int32 => if k <= 0 then 0 else 1 + b(k - 1)
  val first = a(3)
  val bonus = n * 100
  val b = (k: Int32): Int32 => if k <= 0 then 0 else bonus + a(k - 1)
  return first
print("${f(2)}")
"##);
    assert!(msg.contains("is used before"), "{msg}");
}
