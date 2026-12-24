//! A write to a record parameter reached through a function value (#1235).

use super::*;

const HEAD: &str = r#"import { print } from "std/io"
import { for, map } from "std/iter"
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
"#
    ));
    assert_eq!(out, ["5", "text", "6"]);
}

#[test]
fn test_a_write_to_a_copy_made_for_an_untraced_function_value_faults() {
    let cases = [
        "val o = { \"f\": bump1 }\no[\"f\"](w)\n",
        "val fs = [bump1]\nfs[0](w)\n",
        "val o = { \"f\": bump1 }\n[w].for(o[\"f\"])\n",
        "val o = { \"f\": bump1 }\nval call = (f: (R) => Null, v: R): Null => f(v)\ncall(o[\"f\"], w)\n",
        "val run = (f: (N) => Null, v: R): Null => f(v)\nrun(bump1, w)\n",
        "val apply = (f: (N) => Null): Null => [w].for(f)\napply(bump1)\n",
        "val apply = (f: (N) => Null, rs: R[]): Null => rs.for(f)\napply(bump1, [w])\n",
        "val o = { \"f\": bump }\nval p = o[\"f\"](\"t\",)\np(w)\n",
        "val nul = (r: N | Null): Null =>\n  if r is N then r[\"n\"] = 9\n  return null\nval o = { \"f\": nul }\no[\"f\"](w)\n",
        "type P = { \"i\": N }\ntype Q = { \"i\": R }\nval deep = (p: P): Null =>\n  p[\"i\"][\"n\"] = 9\n  return null\nval q: Q = { \"i\": w }\nval o = { \"f\": deep }\no[\"f\"](q)\n",
        "var kept: N[] = []\nval o = { \"f\": (r: N): Null =>\n  kept = [r]\n  return null\n }\no[\"f\"](w)\nprint(kept[0][\"n\"])\nkept[0][\"n\"] = 2\n",
    ];
    for body in cases {
        let err = run_expecting_fault(&format!("{HEAD}{body}"));
        assert!(err.contains("this record is a copy holding only `n`"), "{body}\n{err}");
    }
}

#[test]
fn test_a_write_to_a_copy_made_for_a_function_passed_through_a_parameter_faults() {
    let err = run_expecting_fault(&format!(
        "{BOUND}val narrow = (made: (W) => Null): (R) => Null => made\nnarrow(poke)(leaf)\n"
    ));
    assert!(err.contains("this record is a copy holding only `v`"), "{err}");
}

#[test]
fn test_a_write_to_a_sum_node_copied_for_an_untraced_function_value_faults() {
    let head = r#"import { print } from "std/io"
type Leaf = { "type": "leaf", "n": Int32 }
type Node = { "type": "node", "n": Int32 }
type Tree = Leaf | Node
val set = (p: Tree): Null =>
  if p is Node then p["n"] = 9
  return null
val read = (p: Tree): Null => print(p["n"])
val v: Node = { "type": "node", "n": 1 }
val run = (f: (Node) => Null): Null => f(v)
"#;
    let err = run_expecting_fault(&format!("{head}val o = {{ \"f\": set }}\nrun(o[\"f\"])\n"));
    assert!(err.contains("this value is a copy"), "{err}");
    assert_eq!(run(&format!("{head}val o = {{ \"f\": read }}\nrun(o[\"f\"])\n")), ["1"]);
}

#[test]
fn test_a_lambda_that_writes_a_parameter_narrower_than_its_type_is_refused() {
    let head = r#"type R = { "v": Int32 }
type W = { "v": Int32 | String }
val leaf: R = { "v": 5 }
"#;
    let write = "(w: W) =>\n  w[\"v\"] = \"text\"\n  return null\n";
    for body in [
        format!("val f: (R) => Null = {write}f(leaf)\n"),
        format!("val call = (f: (R) => Null): Null => f(leaf)\ncall({write})\n"),
    ] {
        let (ok, err) = check_source(&format!("{head}{body}"));
        assert!(!ok && err.contains("would not reach"), "{body}\n{err}");
    }
}

#[test]
fn test_a_function_value_that_only_reads_or_takes_the_record_itself_is_not_affected() {
    let out = run(&format!(
        r#"{HEAD}
val read = (r: N): Int32 => r["n"]
val either = (r: N | Int32): Null =>
  if r is N then r["n"] = 7
  return null
val o = {{ "read": read, "either": either, "bump": bump1 }}
print(o["read"](w))
print([w].map(o["read"]))
o["either"](w)
print(w)
val n: N = {{ "n": 3 }}
o["bump"](n)
[n].for(o["bump"])
print(n)
"#
    ));
    assert_eq!(out, vec!["1", "[1]", "{\"n\": 7, \"s\": \"x\"}", "{\"n\": 5}"]);
}

const READERS: &str = r#"import { print } from "std/io"
import { map, filter, reduce, range } from "std/iter"
type Person = { "name": String, "age": Int32 }
type Aged = { "age": Int32 }
val ageOf = (p: Aged): Int32 => p["age"]
val adult = (p: Aged): Boolean => p["age"] > 40
val apply = (f: (Aged) => Int32, ps: Person[]): Int32 => ps.map(p => f(p)).reduce(0, (a, b) => a + b)
val people: Person[] = range(0, 100).map(i => { "name": "n${i}", "age": i % 90 })
print(people.map(ageOf).reduce(0, (a, b) => a + b))
print(people.filter(adult).reduce(0, (a, p) => a + p["age"]))
print(apply(ageOf, people))
"#;

#[test]
fn test_a_function_that_only_reads_a_narrower_record_costs_no_mark_and_stays_a_direct_call() {
    assert_eq!(run(READERS), ["4050", "3185", "4050"]);
    let ir = build_ir(READERS);
    assert!(ir.contains("@\"apply$__cb"), "`apply` should call `ageOf` directly");
    for reader in ["ageOf", "adult"] {
        let start = ir.find(&format!("define ptr @__cls_wrapb_{reader}(")).expect("wrapper");
        let body = &ir[start..start + ir[start..].find("\n}").unwrap()];
        assert!(!body.contains("mark"), "{body}");
    }
}

#[test]
fn test_a_function_that_may_write_is_still_marked_beside_readers() {
    let head = r#"import { print } from "std/io"
import { map, for } from "std/iter"
type N = { "n": Int32 }
type R = { "n": Int32, "s": String }
val w: R = { "n": 1, "s": "a" }
val set = (p: N): Null =>
  p["n"] = 9
  return null
val read = (p: N): Int32 => p["n"]
val viaReader = (p: N): Null =>
  print(read(p))
  val o = { "f": set }
  o["f"](p)
  return null
val keep = (p: N): N => p
"#;
    for body in [
        "val o = { \"f\": viaReader }\no[\"f\"](w)\n",
        "val run = (f: (R) => Null): Null => [w].for(f)\nrun(viaReader)\n",
        "val local = (): Null =>\n  val read = (p: N): Null => p[\"n\"] = 9\n  val o = { \"f\": read }\n  o[\"f\"](w)\n  return null\nlocal()\n",
        "val o = { \"f\": keep }\nval k = o[\"f\"](w)\nk[\"n\"] = 2\n",
    ] {
        let err = run_expecting_fault(&format!("{head}{body}"));
        assert!(err.contains("copy"), "{body}\n{err}");
    }
}

#[test]
fn a_function_stored_where_a_function_of_a_wider_type_goes_is_converted() {
    let head = "import { print } from \"std/io\"\ntype E = { \"v\": Int32, \"one\": E | String | Null }\ntype W = { \"v\": Int32 | String, \"one\": W | String | Null }\nval leaf: E = { \"v\": 5, \"one\": null }\nval none: W = { \"v\": 0, \"one\": null }\nval f = (): E => leaf";
    let binds = [
        "val h: { \"f\": () => W } = { \"f\": f }\nval w = h[\"f\"]()",
        "val h: { \"o\": { \"f\": () => W } } = { \"o\": { \"f\": f } }\nval w = h[\"o\"][\"f\"]()",
        "val h: { \"f\": () => W } = { \"f\": (): E => leaf }\nval w = h[\"f\"]()",
        "val h: [() => W, Int32] = [f, 1]\nval w = h[0]()",
        "val h: { String: () => W } = {}\nh[\"a\"] = f\nval g = h[\"a\"]\nval w = if g == null then none else g()",
        "val g: (() => W) | Null = f\nval w = if g is Null then none else g()",
    ];
    for bind in binds {
        let program = format!("{head}\n{bind}\nw[\"v\"] = \"text\"\nprint(w[\"v\"])\nprint(leaf[\"v\"] + 1)\n");
        assert_eq!(run(&program), vec!["text", "6"], "{program}");
    }
}
