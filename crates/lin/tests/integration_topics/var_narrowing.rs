use super::*;

fn assert_narrowing_rejected(src: &str) {
    let (ok, msg) = check_source(src);
    assert!(!ok, "expected a type error, got success for:\n{src}");
    assert!(msg.contains("Cannot apply operator"), "unexpected diagnostic: {msg}");
}

#[test]
fn test_stale_narrowing_rejected_sibling_branch_assignment_reaches_the_join() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
val f = (c: Boolean): Int32 =>
  var x: Int32 | Null = 5
  return if x == null then 0 else
    if c then x = null
    x + 1
print("${f(false)}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_created_before_a_later_assignment() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
val f = (): Int32 =>
  var x: Int32 | Null = 5
  return if x == null then 0 else
    val get = (): Int32 => x + 1
    x = null
    get()
print("${f()}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_cleared_through_a_later_closure() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
val f = (): Int32 =>
  var x: Int32 | Null = 5
  return if x == null then 0 else
    val get = (): Int32 => x + 1
    val clear = (): Null =>
      x = null
      null
    clear()
    get()
print("${f()}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_call_of_a_reachable_assigning_closure() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
val f = (): Int32 =>
  var x: Int32 | Null = 5
  val clear = (): Null =>
    x = null
    null
  return if x == null then 0 else
    clear()
    x + 1
print("${f()}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_assigned_value_with_another_representation() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
type R = { "a": Int32 }
val f = (): Int32 =>
  var x: Int64 | Null = 5
  return if x == null then 0 else
    x = 7i32
    x + 1
print("${f()}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_loop_callback_reads_a_var_it_assigns() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, range, map, reduce, while } from "std/iter"

val f = (): Int32 =>
  var x: Int32 | Null = 4
  var s = 0
  return if x == null then 0 else
    range(0, 3).for(i =>
      s = s + x + 1
      x = null
    )
    s
"##);
}

#[test]
fn test_stale_narrowing_rejected_while_callback() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, range, map, reduce, while } from "std/iter"

val f = (): Int32 =>
  var x: Int32 | Null = 4
  var s = 0
  var i = 0
  return if x == null then 0 else
    while(() =>
      s = s + x + 1
      x = null
      i = i + 1
      return i < 3
    )
    s
"##);
}

#[test]
fn test_stale_narrowing_rejected_map_callback() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, range, map, reduce, while } from "std/iter"

val f = (): Int32[] =>
  var x: Int32 | Null = 4
  return if x == null then [] else
    range(0, 3).map(i =>
      val r = x + 1
      x = null
      return r
    )
"##);
}

#[test]
fn test_stale_narrowing_rejected_reduce_callback() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, range, map, reduce, while } from "std/iter"

val f = (): Int32 =>
  var x: Int32 | Null = 4
  return if x == null then 0 else
    range(0, 3).reduce(0, (acc, i) =>
      val r = acc + i + x
      x = null
      return r
    )
"##);
}

#[test]
fn test_stale_narrowing_rejected_nested_callbacks() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, range, map, reduce, while } from "std/iter"

val f = (): Int32 =>
  var x: Int32 | Null = 4
  var s = 0
  return if x == null then 0 else
    range(0, 2).for(i =>
      range(0, 2).for(j =>
        s = s + x
        x = null
      )
    )
    s
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_defined_before_the_clear() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, range, map, reduce, while } from "std/iter"

val f = (): Int32 =>
  var x: Int32 | Null = 4
  val clear = (): Null =>
    x = null
    null
  return if x == null then 0 else
    val read = (): Int32 => x + 1
    clear()
    read()
"##);
}

#[test]
fn test_narrowing_kept_callback_assignment_before_the_test_does_not_invalidate_it() {
    assert_eq!(run(r##"import { print } from "std/io"
import { for } from "std/iter"
val f = (xs: Int32[]): Int32 =>
  var best: Int32 | Null = null
  xs.for(i => best = i)
  return if best != null then
    print("found")
    best + 1
  else 0
print("${f([3, 4])} ${f([])}")
"##), vec!["found", "5 0"]);
}

#[test]
fn test_narrowing_kept_sibling_branches_do_not_affect_each_other() {
    assert_eq!(run(r##"import { print } from "std/io"
val f = (c: Boolean): Int32 =>
  var x: Int32 | Null = 5
  var r = 0
  return if x == null then 0 else
    if c then x = null else r = x + 1
    r
print("${f(true)} ${f(false)}")
"##), vec!["0 6"]);
}

#[test]
fn test_narrowing_kept_assignment_of_the_same_member_keeps_the_narrowing() {
    assert_eq!(run(r##"import { print } from "std/io"
val f = (): Int32 =>
  var x: Int32 | Null = 5
  return if x == null then 0 else
    x = x + 2
    x + 1
val g = (): Int64 =>
  var y: Int64 | Null = 5
  return if y == null then 0 else
    y = 7
    y + 1
print("${f()} ${g()}")
"##), vec!["8 8"]);
}

#[test]
fn test_narrowing_kept_closure_assigning_a_var_it_does_not_read_as_narrowed() {
    assert_eq!(run(r##"import { print } from "std/io"
import { for } from "std/iter"
val f = (xs: Int32[]): Int32 =>
  var x: Int32 | Null = 4
  var s = 0
  return if x == null then 0 else
    xs.for(i => s = s + x + i)
    s
print("${f([1, 2])}")
"##), vec!["11"]);
}

#[test]
fn test_narrowing_kept_closure_reads_an_outer_var_at_its_declared_type() {
    assert_eq!(run(r##"import { print } from "std/io"
val f = (i: Int32 | Null): Int32 =>
  var x: Int32 | Null = i
  return if x == null then 0 else
    val read = (): Int32 => x + 1
    read()
val g = (i: Int32 | Null): Int32 =>
  val x: Int32 | Null = i
  return if x == null then 0 else
    val read = (): Int32 => x + 1
    read()
print("${f(4)} ${f(null)} ${g(7)}")
"##), vec!["5 0 8"]);
}


#[test]
fn test_stale_narrowing_rejected_closure_pushed_inside_a_finished_callback() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, map, reduce } from "std/iter"
import { push, set } from "std/array"
val f = (xs: Int32[]): Int32 =>
  var x: Int32 | Null = 4
  val fs: (() => Null)[] = []
  xs.for(i => fs.push(() => x = null))
  return if x != null then
    fs.for(g => g())
    x + 1
  else 0
print("${f([1])}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_pushed_directly() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, map, reduce } from "std/iter"
import { push, set } from "std/array"
val f = (xs: Int32[]): Int32 =>
  var x: Int32 | Null = 4
  val fs: (() => Null)[] = []
  fs.push(() => x = null)
  return if x != null then
    fs.for(g => g())
    x + 1
  else 0
print("${f([1])}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_returned_by_a_map_callback() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, map, reduce } from "std/iter"
import { push, set } from "std/array"
val f = (xs: Int32[]): Int32 =>
  var x: Int32 | Null = 4
  val made = xs.map(i => () => x = null)
  return if x != null then
    made.for(g => g())
    x + 1
  else 0
print("${f([1])}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_stored_with_set() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, map, reduce } from "std/iter"
import { push, set } from "std/array"
val f = (xs: Int32[]): Int32 =>
  var x: Int32 | Null = 4
  val fs: (() => Null)[] = []
  fs.push(() => null)
  fs.set(0, () => x = null)
  return if x != null then
    fs.for(g => g())
    x + 1
  else 0
print("${f([1])}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_kept_as_reduce_accumulator() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, map, reduce } from "std/iter"
import { push, set } from "std/array"
val f = (xs: Int32[]): Int32 =>
  var x: Int32 | Null = 4
  val fs: (() => Null)[] = []
  val kept = xs.reduce((): Int32 | Null => x, (acc: () => Int32 | Null, i: Int32): (() => Int32 | Null) => () => x = null)
  kept()
  return if x != null then
    fs.for(g => g())
    x + 1
  else 0
print("${f([1])}")
"##);
}
