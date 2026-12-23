//! A value of a recursive union stored into a record field typed as a wider union (#1228).

use super::*;

#[test]
fn test_a_recursive_union_value_stored_into_a_union_field_keeps_its_tag() {
    let source = r#"import { print } from "std/io"
import { for, range } from "std/iter"
type R = { "r": Int32 }
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex | Null }
type Ex = Num | Neg
val mkN = (n: Int32): Ex => { "k": "num", "v": n }
type Box0 = { "b": Ex | Null }
type Deep0 = { "in": Box0 }
val case0 = (): Null =>
  val o: Box0 = { "b": mkN(1) }
  o["b"] = mkN(2)
  print(o)
  val e = mkN(3)
  o["b"] = e
  print(o)
  print(e)
  val d: Deep0 = { "in": o }
  d["in"]["b"] = mkN(4)
  print(o)
  val s: Box0 = { ...o, "b": mkN(5) }
  print(s)
  var v: Box0 = { "b": mkN(6) }
  v["b"] = mkN(7)
  v["b"] = { "k": "neg", "x": e }
  print(v)
  range(0, 50).for(j => v["b"] = mkN(j))
  print(v)
  return null
case0()
type Box1 = { "b": Ex | Int32 }
type Deep1 = { "in": Box1 }
val case1 = (): Null =>
  val o: Box1 = { "b": mkN(1) }
  o["b"] = mkN(2)
  print(o)
  val e = mkN(3)
  o["b"] = e
  print(o)
  print(e)
  val d: Deep1 = { "in": o }
  d["in"]["b"] = mkN(4)
  print(o)
  val s: Box1 = { ...o, "b": mkN(5) }
  print(s)
  var v: Box1 = { "b": mkN(6) }
  v["b"] = mkN(7)
  v["b"] = { "k": "neg", "x": e }
  print(v)
  range(0, 50).for(j => v["b"] = mkN(j))
  print(v)
  return null
case1()
type Box2 = { "b": Ex | String }
type Deep2 = { "in": Box2 }
val case2 = (): Null =>
  val o: Box2 = { "b": mkN(1) }
  o["b"] = mkN(2)
  print(o)
  val e = mkN(3)
  o["b"] = e
  print(o)
  print(e)
  val d: Deep2 = { "in": o }
  d["in"]["b"] = mkN(4)
  print(o)
  val s: Box2 = { ...o, "b": mkN(5) }
  print(s)
  var v: Box2 = { "b": mkN(6) }
  v["b"] = mkN(7)
  v["b"] = { "k": "neg", "x": e }
  print(v)
  range(0, 50).for(j => v["b"] = mkN(j))
  print(v)
  return null
case2()
type Box3 = { "b": Ex | R }
type Deep3 = { "in": Box3 }
val case3 = (): Null =>
  val o: Box3 = { "b": mkN(1) }
  o["b"] = mkN(2)
  print(o)
  val e = mkN(3)
  o["b"] = e
  print(o)
  print(e)
  val d: Deep3 = { "in": o }
  d["in"]["b"] = mkN(4)
  print(o)
  val s: Box3 = { ...o, "b": mkN(5) }
  print(s)
  var v: Box3 = { "b": mkN(6) }
  v["b"] = mkN(7)
  v["b"] = { "k": "neg", "x": e }
  print(v)
  range(0, 50).for(j => v["b"] = mkN(j))
  print(v)
  return null
case3()
val member = (): Null =>
  val n: Neg = { "k": "neg", "x": null }
  n["x"] = mkN(8)
  print(n)
  val e = mkN(9)
  n["x"] = e
  n["x"] = { "k": "neg", "x": e }
  print(n)
  n["x"] = null
  print(n)
  return null
member()
"#;
    let expected = [
        r#"{"b": {"k": "num", "v": 2}}"#, r#"{"b": {"k": "num", "v": 3}}"#, r#"{"k": "num", "v": 3}"#, r#"{"b": {"k": "num", "v": 4}}"#, r#"{"b": {"k": "num", "v": 5}}"#, r#"{"b": {"k": "neg", "x": {"k": "num", "v": 3}}}"#, r#"{"b": {"k": "num", "v": 49}}"#, r#"{"b": {"k": "num", "v": 2}}"#, r#"{"b": {"k": "num", "v": 3}}"#, r#"{"k": "num", "v": 3}"#, r#"{"b": {"k": "num", "v": 4}}"#, r#"{"b": {"k": "num", "v": 5}}"#, r#"{"b": {"k": "neg", "x": {"k": "num", "v": 3}}}"#, r#"{"b": {"k": "num", "v": 49}}"#, r#"{"b": {"k": "num", "v": 2}}"#, r#"{"b": {"k": "num", "v": 3}}"#, r#"{"k": "num", "v": 3}"#, r#"{"b": {"k": "num", "v": 4}}"#, r#"{"b": {"k": "num", "v": 5}}"#, r#"{"b": {"k": "neg", "x": {"k": "num", "v": 3}}}"#, r#"{"b": {"k": "num", "v": 49}}"#, r#"{"b": {"k": "num", "v": 2}}"#, r#"{"b": {"k": "num", "v": 3}}"#, r#"{"k": "num", "v": 3}"#, r#"{"b": {"k": "num", "v": 4}}"#, r#"{"b": {"k": "num", "v": 5}}"#, r#"{"b": {"k": "neg", "x": {"k": "num", "v": 3}}}"#, r#"{"b": {"k": "num", "v": 49}}"#, r#"{"k": "neg", "x": {"k": "num", "v": 8}}"#, r#"{"k": "neg", "x": {"k": "neg", "x": {"k": "num", "v": 9}}}"#, r#"{"k": "neg", "x": null}"#,
    ];
    assert_eq!(run(source), expected);
    if let Some(out) = run_asan_case(source, true, true) {
        assert_eq!(out, expected);
    }
}
