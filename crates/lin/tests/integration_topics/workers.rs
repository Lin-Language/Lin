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

const DYNAMIC_WRITE_BODY: &str = r#"
val k: K = "b"
o[k] = 5
val read = (): Int32 => o["a"] + o["b"]
print(toString(await(async(read))))
o[k] = 7
print(toString(await(async(read))))
print(toString(o["b"]))
"#;

#[test]
fn test_dynamic_key_write_to_a_top_level_record_val_in_a_threaded_program() {
    let src = format!(
        "{STORE_READ_IMPORTS}type K = \"a\" | \"b\"\ntype I = {{ K: Int32 }}\nval o: I = {{ \"a\": 1, \"b\": 2 }}\n{DYNAMIC_WRITE_BODY}"
    );
    assert_eq!(run(&src), vec!["6", "8", "7"]);
}

#[test]
fn test_dynamic_key_write_to_an_imported_record_val_in_a_threaded_program() {
    let proj = TempProject::new(
        "dynamic_write_imported",
        &[(
            "lib.lin",
            "export type K = \"a\" | \"b\"\nexport type I = { K: Int32 }\nexport val o: I = { \"a\": 1, \"b\": 2 }\n",
        )],
    );
    let src = format!(
        "{STORE_READ_IMPORTS}import {{ K, I, o }} from \"{}\"\n{DYNAMIC_WRITE_BODY}",
        proj.path("lib")
    );
    assert_eq!(run(&src), vec!["6", "8", "7"]);
}

const PUSHED_OBJECT_BODY: &str = r#"
val r: R = { "a": "x", "b": "y" }
items.push(r)
cache["c"] = r
val k: K = "b"
r[k] = "z"
print(toString(items[0]["b"]))
print(toString(cache["c"]["b"]))
print(toString(await(async(() => items[0]["b"]))))
"#;

#[test]
fn test_object_pushed_into_a_global_container_stays_writable_through_its_own_reference() {
    let src = format!(
        "{STORE_READ_IMPORTS}type K = \"a\" | \"b\"\ntype R = {{ K: String }}\nval items: R[] = []\nval cache: {{ String: R }} = {{}}\n{PUSHED_OBJECT_BODY}"
    );
    assert_eq!(run(&src), vec!["z", "z", "z"]);
}

#[test]
fn test_object_pushed_into_an_imported_container_stays_writable_through_its_own_reference() {
    let proj = TempProject::new(
        "pushed_object_imported",
        &[(
            "lib.lin",
            "export type K = \"a\" | \"b\"\nexport type R = { K: String }\nexport val items: R[] = []\nexport val cache: { String: R } = {}\n",
        )],
    );
    let src = format!(
        "{STORE_READ_IMPORTS}import {{ K, R, items, cache }} from \"{}\"\n{PUSHED_OBJECT_BODY}",
        proj.path("lib")
    );
    assert_eq!(run(&src), vec!["z", "z", "z"]);
}

#[test]
fn test_value_written_into_a_global_record_field_survives_concurrent_reads() {
    let src = format!(
        r#"{STORE_READ_IMPORTS}type K = "a" | "b"
type P = {{ "a": String[], "b": String[] }}
val p: P = {{ "a": ["x"], "b": ["y"] }}
val k: K = "b"
p["a"] = ["s", "t"]
p[k] = ["u", "v"]
val work = (): Int64 =>
  range(0, 200000).reduce(0, (acc: Int64, i: Int32): Int64 =>
    val a = p["a"]
    val b = p["b"]
    val keep = [a, b, a, b]
    acc + keep.length()
  )
val ps = [async(work), async(work), async(work), async(work)]
print(toString(ps.map(q => await(q))))
print(toString(p))
"#
    );
    assert_eq!(run(&src), vec!["[800000, 800000, 800000, 800000]", "{\"a\": [\"s\", \"t\"], \"b\": [\"u\", \"v\"]}"]);
}

#[test]
fn test_record_pushed_into_a_global_record_array_survives_concurrent_reads() {
    let src = format!(
        r#"{STORE_READ_IMPORTS}type R = {{ "name": String, "tags": String[] }}
val rs: R[] = []
rs.push({{ "name": "a", "tags": ["x", "y"] }})
rs.push({{ "name": "b", "tags": ["z"] }})
val work = (): Int64 =>
  range(0, 100000).reduce(0, (acc: Int64, i: Int32): Int64 =>
    val r = rs[i % 2]
    val keep = [r["tags"], r["tags"]]
    acc + keep.length()
  )
val ps = [async(work), async(work), async(work), async(work)]
print(toString(ps.map(q => await(q))))
print(toString(rs[1]))
"#
    );
    assert_eq!(run(&src), vec!["[200000, 200000, 200000, 200000]", "{\"name\": \"b\", \"tags\": [\"z\"]}"]);
}

#[test]
fn test_worker_message_from_a_global_array_shares_the_global_safely() {
    let out = run(r#"import { print } from "std/io"
import { worker, request, close } from "std/async"
import { length, push } from "std/array"
import { toString } from "std/string"
val data: Int32[] = [1, 2, 3]
val w = worker((n: Int32[]): Int32 =>
  n.push(9)
  length(n), () => null)
print(toString(request(w, data)))
print(toString(length(data)))
close(w)
"#);
    assert_eq!(out, vec!["4", "4"]);
}

#[test]
fn test_stores_into_an_imported_container_are_not_sealed_in_a_single_threaded_program() {
    let proj = TempProject::new(
        "single_threaded_stores",
        &[("lib.lin", "export val cache: { String: Int32[] } = {}\n")],
    );
    let prog = |n: u32| {
        format!(
            r#"import {{ range, for }} from "std/iter"
import {{ cache }} from "{}"
range(0, {n}).for(i => cache["k"] = [i, i, i, i])
"#,
            proj.path("lib")
        )
    };
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(50), "single_thread_store_a"),
        live_allocs_with_leak_runtime(&prog(400), "single_thread_store_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "overwritten values must be freed in a program that never spawns a thread ({a} -> {b})");
}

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
