//! A function never becomes an `AnyVal`, whatever the route (#1144).

use super::*;

const PRELUDE: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
val inc = (x: Int32): Int32 => x + 1
"#;

fn refused(body: &str) {
    let err = run_expect_err(&format!("{PRELUDE}{body}\n"));
    assert!(err.contains("AnyVal"), "{body}: {err}");
}

#[test]
fn test_a_function_cannot_be_stored_through_an_anyval() {
    refused("val m: AnyVal = {}\nm[\"f\"] = inc");
    refused("val m: AnyVal = [1]\nm[0] = inc");
    refused("val xs: AnyVal = []\nxs.push(inc)");
    refused("val m: AnyVal = {}\nm[\"f\"] = { \"g\": inc }");
}

#[test]
fn test_a_function_cannot_be_returned_where_anyval_is_expected() {
    refused("val run = (f: () => AnyVal): AnyVal => f()\nprint(run(() => inc))");
    refused("import { map } from \"std/iter\"\nval xs: AnyVal[] = [1].map(x => inc)");
    refused("val h: () => (Int32) => Int32 = () => inc\nval f: () => AnyVal = h");
}

#[test]
fn test_a_generic_that_widens_refuses_a_function_argument() {
    for up in [
        "val up = <T>(x: T): AnyVal => x\nprint(up(inc))",
        "val up = <T>(x: T): AnyVal => { \"v\": x }\nprint(up(inc))",
        "val up = <T>(xs: T[]): AnyVal => xs\nprint(up([inc]))",
        "val up = <T>(x: T): () => AnyVal => () => x\nprint(up(inc)())",
        "val up = <T>(x: T): Null =>\n  val xs: AnyVal[] = []\n  return xs.push(x)\nprint(up(inc))",
        "val g = <T>(x: T, a: AnyVal = x): String => toString(a)\nprint(g(inc))",
        "val up = <T>(x: T): AnyVal => x\nval via = <U>(x: U): AnyVal => up(x)\nprint(via(inc))",
        "val via = <U>(x: U): AnyVal => up(x)\nval up = <T>(x: T): AnyVal => x\nprint(via(inc))",
        "val g = (p: { \"a\": Int32 }): AnyVal => p\nprint(g({ \"a\": 1, \"f\": inc }))",
    ] {
        refused(up);
    }
}

#[test]
fn test_stdlib_functions_returning_anyval_take_no_function() {
    refused("import { concat } from \"std/iter\"\nval a: AnyVal[] = [1]\nprint(concat(a, [inc]))");
    refused("import { values } from \"std/object\"\nprint(values({ \"f\": inc }))");
    refused("import { entries } from \"std/object\"\nprint(entries({ \"f\": inc }))");
}

#[test]
fn test_an_imported_generic_that_widens_refuses_a_function_argument() {
    let dir = std::env::temp_dir().join(format!("lin_anyval_widen_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("lib.lin"), "export val up = <T>(x: T): AnyVal => x\n").unwrap();
    fs::write(
        dir.join("main.lin"),
        "import { print } from \"std/io\"\nimport { up } from \"./lib\"\nprint(up((x: Int32): Int32 => x))\n",
    )
    .unwrap();
    // Twice: the second check reads the library from the cache.
    for _ in 0..2 {
        let out = lin_cmd().args(["check", dir.join("main.lin").to_str().unwrap()]).output().unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(!out.status.success() && said.contains("converts it to `AnyVal`"), "{said}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_generics_that_widen_still_take_data_and_observers_still_take_functions() {
    let out = run(&format!(
        r#"{PRELUDE}import {{ keys }} from "std/object"
val up = <T>(x: T): AnyVal => x
val show = <T>(x: T): String => toString(x)
val pure = <T>(x: T): T => x
val xs: AnyVal = []
xs.push(1)
xs.push({{ "a": "b" }})
print(up(1))
print(up({{ "a": [1] }}))
print(pure(inc)(2))
print(show(inc))
print(keys({{ "f": inc }}))
print(xs)
"#
    ));
    assert_eq!(out, ["1", "{\"a\": [1]}", "3", "[object]", "[\"f\"]", "[1, {\"a\": \"b\"}]"]);
}
