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
