//! A record bound where `T | Null` is wanted, stored into a dynamic container and read back (#1200).

use super::*;

const PRELUDE: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type R = { "n": R | Null, "v": Int32 }
type B = { "a": A | Null, "v": Int32 }
type A = { "b": B | Null, "v": Int32 }
type F = { "v": Int32 }
val say = (g: AnyVal): Null =>
  if g is R then print(g["v"].toString()) else print(g.toString())
"#;

fn check(body: &str, want: &[&str]) {
    let source = format!("{PRELUDE}{body}");
    if let Some(out) = run_asan_case(&source, true, true) {
        assert_eq!(out, want);
    }
    assert_eq!(run_asan_case(&source, false, false).unwrap(), want);
}

#[test]
fn test_recursive_record_in_an_inferred_record_is_read_dynamically() {
    check(
        r#"val go = (key: String): Null =>
  val w: R | Null = { "n": null, "v": 1 }
  val r = { "f": w }
  say(r["f"])
  say(r[key])
  val g = r["f"]
  if g is R then print(g["v"].toString())
  return null
go("f")
"#,
        &["1", "1", "1"],
    );
}

#[test]
fn test_recursive_record_goes_into_dynamic_containers() {
    check(
        r#"val mk = (): R => { "n": { "n": null, "v": 2 }, "v": 1 }
val go = (): Null =>
  val x: R | Null = mk()
  val a: AnyVal = { "f": x }
  say(a["f"])
  val m: { String: AnyVal } = { "f": x }
  say(m["f"])
  val s = { "a": 1 }
  val spread = { ...s, "f": x }
  say(spread["f"])
  val whole: AnyVal = x
  say(whole["n"])
  var list: AnyVal[] = []
  list.push({ "f": x })
  say(list[0]["f"])
  return null
go()
"#,
        &["1", "1", "1", "2", "1"],
    );
}

#[test]
fn test_every_way_of_reaching_a_nullable_record_type() {
    check(
        r#"val make = (): R | Null => { "n": null, "v": 1 }
val pass = (x: R | Null): Null =>
  val o = { "f": x }
  say(o["f"])
  return null
val go = (): Null =>
  val returned = make()
  val a = { "f": returned }
  say(a["f"])
  var later: R | Null = null
  later = { "n": null, "v": 2 }
  val b = { "f": later }
  say(b["f"])
  val chosen: R | Null = if true then { "n": null, "v": 3 } else null
  val c = [{ "f": chosen }]
  say(c[0]["f"])
  val kept: R | Null = { "n": null, "v": 4 }
  val read = () => { "f": kept }
  say(read()["f"])
  pass({ "n": null, "v": 5 })
  return null
go()
"#,
        &["1", "2", "3", "4", "5"],
    );
}

#[test]
fn test_mutually_recursive_and_flat_records_and_writes_are_shared() {
    check(
        r#"val go = (): Null =>
  val x: A | Null = { "b": null, "v": 1 }
  val o = { "f": x }
  val g = o["f"]
  if g is A then
    g["v"] = 7
  if x != null then print(x["v"].toString())
  val flat: F | Null = { "v": 2 }
  val d: AnyVal = { "f": flat }
  val h = d["f"]
  if h is F then print(h["v"].toString())
  return null
go()
"#,
        &["7", "2"],
    );
}
