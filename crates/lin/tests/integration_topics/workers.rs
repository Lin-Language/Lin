//! Workers, async, and cross-thread behaviour.

#[allow(unused_imports)]
use super::*;

const STORE_READ_BODY: &str = r#"
registry["k"] = ["a", "b"]
lists.push(["x", "y"])

val work = (): Int64 =>
  range(0, 200000).reduce(0, (acc: Int64, i: Int32): Int64 =>
    val a = registry["k"]
    val keep = [a, a]
    val keep2 = [lists[0], lists[0]]
    acc + keep.length() + keep2.length()
  )

val ps = [async(work), async(work), async(work), async(work)]
print(toString(ps.map(p => await(p))))
print(toString(registry["k"]))
print(toString(lists))
"#;

const STORE_READ_IMPORTS: &str = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { map, range, reduce } from "std/iter"
import { length, push } from "std/array"
import { toString } from "std/string"
"#;

fn store_read_expected() -> Vec<&'static str> {
    vec!["[800000, 800000, 800000, 800000]", "[\"a\", \"b\"]", "[[\"x\", \"y\"]]"]
}

#[test]
fn test_values_stored_into_an_entry_val_container_survive_concurrent_reads() {
    let src = format!(
        "{STORE_READ_IMPORTS}\nval registry: {{ String: String[] }} = {{}}\nval lists: String[][] = []\n{STORE_READ_BODY}"
    );
    assert_eq!(run(&src), store_read_expected());
}

#[test]
fn test_values_stored_into_an_imported_val_container_survive_concurrent_reads() {
    let proj = TempProject::new(
        "store_imported_container",
        &[(
            "lib.lin",
            "export val registry: { String: String[] } = {}\nexport val lists: String[][] = []\n",
        )],
    );
    let src = format!(
        "{STORE_READ_IMPORTS}import {{ registry, lists }} from \"{}\"\n{STORE_READ_BODY}",
        proj.path("lib")
    );
    assert_eq!(run(&src), store_read_expected());
}
