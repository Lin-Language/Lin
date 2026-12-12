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
fn test_worker_message_from_a_global_array_is_a_private_copy() {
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
    assert_eq!(out, vec!["4", "3"], "the worker's push must not be visible to the sender");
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

fn built_binary_mentions(source: &str, symbol: &str) -> bool {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_flavour_{id}.lin"));
    let bin_path = ws.join(format!("target/lin_flavour_{id}"));
    fs::write(&src_path, source).unwrap();
    let out = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    assert!(out.status.success(), "compilation failed: {}", String::from_utf8_lossy(&out.stderr));
    let bytes = fs::read(&bin_path).unwrap();
    let _ = fs::remove_file(&src_path);
    let _ = fs::remove_file(&bin_path);
    bytes.windows(symbol.len()).any(|w| w == symbol.as_bytes())
}

#[test]
fn test_only_a_thread_spawning_program_links_the_shared_refcount_runtime() {
    // Only `liblin_runtime_shared.a` defines this entry point.
    let symbol = "lin_enable_store_sealing";
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let single = "import { print } from \"std/io\"\nval xs: Int32[] = [1, 2, 3]\nprint(\"${xs}\")\n";
    assert!(!built_binary_mentions(single, symbol), "a single-threaded program must link the plain runtime");
    let threaded = "import { print } from \"std/io\"\nimport { async, await } from \"std/async\"\nval xs: Int32[] = [1, 2, 3]\nprint(\"${await(async(() => 1))}\")\n";
    assert!(built_binary_mentions(threaded, symbol), "a program that spawns threads must link the shared runtime");
    // `.promise()` moves a stream pipeline onto its own thread.
    let stream_promise = "import { print } from \"std/io\"\nimport { readStream, lines, writeLines, promise } from \"std/stream\"\nval p = readStream(\"/dev/null\").lines().writeLines(\"/dev/null\").promise()\nprint(\"started\")\n";
    assert!(built_binary_mentions(stream_promise, symbol), "a program that starts a stream promise thread must link the shared runtime");
}

#[test]
fn test_overwritten_strings_and_arrays_in_a_global_container_are_freed_in_a_threaded_program() {
    let proj = TempProject::new(
        "threaded_overwrite_leak",
        &[("lib.lin", "export val names: { String: String } = {}\nexport val lists: { String: String[] } = {}\n")],
    );
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ async, await }} from "std/async"
import {{ range, for }} from "std/iter"
import {{ names, lists }} from "{}"
range(0, {n}).for(i =>
  names["k"] = "value ${{i}}"
  lists["k"] = ["a ${{i}}", "b ${{i}}"]
)
print("${{await(async(() => 1))}}")
"#,
            proj.path("lib")
        )
    };
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(50), "threaded_overwrite_a"),
        live_allocs_with_leak_runtime(&prog(400), "threaded_overwrite_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "values overwritten in a shared container must be freed ({a} -> {b})");
}

#[test]
fn test_value_written_into_a_global_record_field_survives_concurrent_reads() {
    let proj = TempProject::new(
        "record_field_write",
        &[(
            "lib.lin",
            "export type K = \"a\" | \"b\"\nexport type P = { \"a\": String[], \"b\": String[] }\nexport val p: P = { \"a\": [\"x\"], \"b\": [\"y\"] }\n",
        )],
    );
    let src = format!(
        r#"{STORE_READ_IMPORTS}import {{ K, P, p }} from "{}"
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
"#,
        proj.path("lib")
    );
    assert_eq!(run(&src), vec!["[800000, 800000, 800000, 800000]", "{\"a\": [\"s\", \"t\"], \"b\": [\"u\", \"v\"]}"]);
}

#[test]
fn test_record_pushed_into_a_global_record_array_survives_concurrent_reads() {
    let proj = TempProject::new(
        "record_array_push",
        &[(
            "lib.lin",
            "export type R = { \"name\": String, \"tags\": String[] }\nexport val rs: R[] = []\n",
        )],
    );
    let src = format!(
        r#"{STORE_READ_IMPORTS}import {{ R, rs }} from "{}"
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
"#,
        proj.path("lib")
    );
    assert_eq!(run(&src), vec!["[200000, 200000, 200000, 200000]", "{\"name\": \"b\", \"tags\": [\"z\"]}"]);
}

fn store_read_expected() -> Vec<&'static str> {
    vec!["[800000, 800000, 800000, 800000]", "[\"a\", \"b\"]", "[[\"x\", \"y\"]]"]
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

// #865: `async` flattens a nested promise at runtime, so awaiting `async(() => async(() => v))` is typed as the inner
// value, at any nesting depth.
#[test]
fn test_await_of_a_nested_promise_is_typed_as_the_inner_value() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"
val once: Int32 | Error = await(async(() => 7))
val twice: Int32 | Error = await(async(() => async(() => 8)))
val thrice: String | Error = await(async(() => async(() => async(() => "deep"))))
print(toString(once))
print(toString(twice))
match await(async(() => async(() => 9)))
  is Error => print("failed")
  else => print("ok")
print(thrice)
"#);
    assert_eq!(out, vec!["7", "8", "ok", "deep"]);
}
