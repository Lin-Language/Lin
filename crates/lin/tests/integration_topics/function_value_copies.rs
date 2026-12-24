//! A write to a record parameter reached through a function value (#1235).

use super::*;

const HEAD: &str = r#"import { print } from "std/io"
import { for } from "std/iter"
type N = { "n": Int32 }
type R = { "n": Int32, "s": String }
val bump = (tag: String, r: N): Null =>
  r["n"] = r["n"] + 1
  return null
val bump1 = (r: N): Null =>
  r["n"] = r["n"] + 1
  return null
val w: R = { "n": 1, "s": "x" }
"#;

#[test]
fn test_a_write_through_a_traced_function_value_is_refused() {
    let cases = [
        ("val p = bump(\"x\",)\np(w)\n", "'p' takes a `N`"),
        ("val p = bump(\"x\",)\nval q = p\nq(w)\n", "'p' takes a `N`"),
        ("val mk = (): (N) => Null => bump1\nmk()(w)\n", "'bump1' takes a `N`"),
        ("val mk = (): (N) => Null => bump1\nval g = mk()\ng(w)\n", "'g' takes a `N`"),
        ("val run = (f: (R) => Null, v: R): Null => f(v)\nrun(bump(\"x\",), w)\n", "'bump' is called here with a R"),
        ("[w].for(bump(\"x\",))\n", "'bump' is called here with a R"),
    ];
    for (body, message) in cases {
        let err = run_expect_err(&format!("{HEAD}{body}"));
        assert!(err.contains(message) && err.contains("would not reach"), "{body}\n{err}");
    }
}

const BOUND: &str = r#"import { print } from "std/io"
type R = { "v": Int32 }
type W = { "v": Int32 | String }
val poke = (w: W): Null =>
  w["v"] = "text"
  return null
val keep = (r: R): Null => null
val leaf: R = { "v": 5 }
"#;

/// #1306: binding a writing function to a type that takes a narrower record would make every call
/// write a copy, so the binding is refused wherever it is made.
#[test]
fn test_binding_a_writing_function_to_a_narrower_function_type_is_refused() {
    let cases = [
        "val f: (R) => Null = poke\nf(leaf)\n",
        "type Box = { \"g\": (R) => Null }\nval b: Box = { \"g\": poke }\nb[\"g\"](leaf)\n",
        "val fs: ((R) => Null)[] = [keep, poke]\nfs[1](leaf)\n",
        "val fs: { String: (R) => Null } = { \"a\": poke }\nprint(leaf)\n",
        "val mk = (): (R) => Null => poke\nmk()(leaf)\n",
        "val mk = (b: Boolean): (R) => Null =>\n  if b then return poke\n  return keep\nmk(true)(leaf)\n",
        "var f: (R) => Null = keep\nf = poke\nf(leaf)\n",
        "val fs: ((R) => Null)[] = [keep]\nfs[0] = poke\nfs[0](leaf)\n",
        "val f: (R) => Null = if leaf[\"v\"] > 0 then poke else keep\nf(leaf)\n",
        "val run = (g: (R) => Null = poke): Null => g(leaf)\nrun()\n",
        "val run = (gs: ((R) => Null)[]): Null => gs[0](leaf)\nrun([poke])\n",
    ];
    for body in cases {
        let (ok, err) = check_source(&format!("{BOUND}{body}"));
        assert!(!ok && err.contains("would not reach") && err.contains("w[\"v\"]"), "{body}\n{err}");
    }
}

/// #1306: the same for a sum whose variants' fields are wider, where a shared value would put a
/// text into a field read as a number.
#[test]
fn test_binding_a_sum_writer_to_a_narrower_function_type_is_refused() {
    let (ok, err) = check_source(
        r#"type E = N | L
type N = { "k": "n", "v": Int32, "one": E | Null }
type L = { "k": "l", "v": Int32 }
type WE = WN | WL
type WN = { "k": "n", "v": Int32 | String, "one": WE | Null }
type WL = { "k": "l", "v": Int32 | String }
val poke = (w: WE): Null =>
  if w is WL then w["v"] = "text"
  return null
val f: (E) => Null = poke
val leaf: E = { "k": "l", "v": 5 }
f(leaf)
"#,
    );
    assert!(!ok && err.contains("would not reach") && err.contains("w[\"v\"]"), "{err}");
}

#[test]
fn test_bindings_that_lose_no_write_are_accepted() {
    let out = run(&format!(
        r#"{BOUND}val read = (w: W): Null =>
  print(w["v"])
  return null
val f: (R) => Null = read
f(leaf)
val g: (W) => Null = poke
val wide: W = {{ "v": 1 }}
g(wide)
print(wide["v"])
val bump = (r: R): Null =>
  r["v"] = r["v"] + 1
  return null
val fs: ((R) => Null)[] = [bump]
fs[0](leaf)
print(leaf["v"])
val narrow = (made: (W) => Null): (R) => Null => made
narrow(poke)(leaf)
print(leaf["v"])
"#
    ));
    assert_eq!(out, ["5", "text", "6", "6"]);
}
