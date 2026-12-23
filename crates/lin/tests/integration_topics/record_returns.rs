//! A record returned through a self-tail-call is the caller's own record, or one the loop built (#1232).

use super::*;

const PROGRAM: &str = r#"import { print } from "std/io"
import { for, range } from "std/iter"

type State = { "a": Int64, "b": Int64 }
val pass = (i: Int32, s: State): State =>
  return if i == 0 then
    s
  else
    pass(i - 1, s)
val step = (i: Int32, s: State): State =>
  return if i == 0 then
    s
  else
    step(i - 1, { "a": s["a"] + 1i64, "b": s["b"] + s["a"] })

val go = (): Null =>
  val init: State = { "a": 1i64, "b": 2i64 }
  val p = pass(2, init)
  p["a"] = 3i64
  print(init)
  val t = step(0, init)
  t["a"] = 5i64
  print(init)
  val u = step(3, init)
  u["b"] = 100i64
  val v = step(2, init)
  print(u)
  print(v)
  print(init)
  var last = init
  range(0, 1000).for(i =>
    last = step(4, last)
  )
  print(last)
  print(init)
  return null

go()
"#;

#[test]
fn test_a_record_returned_through_a_self_tail_call_is_not_a_copy() {
    let expected = [
        r#"{"a": 3, "b": 2}"#,
        r#"{"a": 5, "b": 2}"#,
        r#"{"a": 8, "b": 100}"#,
        r#"{"a": 7, "b": 13}"#,
        r#"{"a": 5, "b": 2}"#,
        r#"{"a": 4005, "b": 8018002}"#,
        r#"{"a": 5, "b": 2}"#,
    ];
    assert_eq!(run(PROGRAM), expected);
    if let Some(out) = run_asan_case(PROGRAM, true, true) {
        assert_eq!(out, expected);
    }
    let ir = build_ir(PROGRAM);
    let step = ir_function(&ir, "step");
    assert!(step.contains("sealed_stack"), "the loop's records stay on the stack:\n{step}");
}
