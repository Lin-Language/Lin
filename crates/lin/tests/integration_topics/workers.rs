//! Workers, async, and cross-thread behaviour.

#[allow(unused_imports)]
use super::*;

const STORE_READ_BODY: &str = r#"
val work = (): Int64 =>
  return range(0, 200000).reduce(0, (acc: Int64, i: Int32): Int64 =>
    val a = registry["k"]
    val keep = [a, a]
    val keep2 = [lists[0], lists[0]]
    return acc + keep.length() + keep2.length()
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
val spawned = await(async(() => 1))
print(toString(read()))
o[k] = 7
print(toString(read()))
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

    // The same write is a compile error as soon as a thread reads the written record.
    let shared = src.replace("await(async(() => 1))", "await(async(read))");
    let err = run_expect_err(&shared);
    assert!(err.contains("runs on another thread") && err.contains("`o`"), "{err}");
}

const PUSHED_OBJECT_BODY: &str = r#"
val r: R = { "a": "x", "b": "y" }
items.push(r)
cache["c"] = r
val k: K = "b"
r[k] = "z"
print(toString(items[0]["b"]))
print(toString(cache["c"]["b"]))
print(toString(await(async(() => 3))))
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
    assert_eq!(run(&src), vec!["z", "z", "3"]);

    let shared = src.replace("async(() => 3)", "async(() => items[0][\"b\"])");
    let err = run_expect_err(&shared);
    assert!(err.contains("runs on another thread") && err.contains("`items`"), "{err}");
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
  return length(n), () => null)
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
            "export type K = \"a\" | \"b\"\nexport type P = { \"a\": String[], \"b\": String[] }\nval build = (): P =>\n  val q: P = { \"a\": [\"x\"], \"b\": [\"y\"] }\n  val k: K = \"b\"\n  q[\"a\"] = [\"s\", \"t\"]\n  q[k] = [\"u\", \"v\"]\n  return q\nexport val p: P = build()\n",
        )],
    );
    let src = format!(
        r#"{STORE_READ_IMPORTS}import {{ K, P, p }} from "{}"
val work = (): Int64 =>
  return range(0, 200000).reduce(0, (acc: Int64, i: Int32): Int64 =>
    val a = p["a"]
    val b = p["b"]
    val keep = [a, b, a, b]
    return acc + keep.length()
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
            "import { push } from \"std/array\"\nexport type R = { \"name\": String, \"tags\": String[] }\nval build = (): R[] =>\n  val out: R[] = []\n  out.push({ \"name\": \"a\", \"tags\": [\"x\", \"y\"] })\n  out.push({ \"name\": \"b\", \"tags\": [\"z\"] })\n  return out\nexport val rs: R[] = build()\n",
        )],
    );
    let src = format!(
        r#"{STORE_READ_IMPORTS}import {{ R, rs }} from "{}"
val work = (): Int64 =>
  return range(0, 100000).reduce(0, (acc: Int64, i: Int32): Int64 =>
    val r = rs[i % 2]
    val keep = [r["tags"], r["tags"]]
    return acc + keep.length()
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
            "import { push } from \"std/array\"\nval buildRegistry = (): { String: String[] } =>\n  val r: { String: String[] } = {}\n  r[\"k\"] = [\"a\", \"b\"]\n  return r\nval buildLists = (): String[][] =>\n  val l: String[][] = []\n  l.push([\"x\", \"y\"])\n  return l\nexport val registry: { String: String[] } = buildRegistry()\nexport val lists: String[][] = buildLists()\n",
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

// Regression (worker capturing outer var, Bug 2): a worker thunk built inside a constructor fn
// that returns it; spec §24.6 makeCounter verbatim. The worker thread outlives the factory frame;
// the cell must not be freed at factory-scope exit. `lin_worker_new` retains the handler closure,
// keeping the env (and thus the cell pointer) alive for the worker's lifetime.
#[test]
fn test_var_cell_captured_by_worker() {
    let output = run(r#"import { worker, request } from "std/async"
import { print } from "std/io"
import { toString } from "std/string"

val makeCounter = () =>
  var count = 0
  return worker(
    (msg: AnyVal) =>
      count = count + 1
      return count,
    () => null
  )

val counter = makeCounter()
val n1 = request(counter, "tick")
val n2 = request(counter, "tick")
val n3 = request(counter, "tick")
print(toString(n1))
print(toString(n2))
print(toString(n3))
"#);
    assert_eq!(output, vec!["1", "2", "3"]);
}

#[test]
fn test_dynamic_json_arith_fault_catchable_in_async() {
    // An AnyVal-arithmetic fault raised inside an async thunk unwinds to the boundary and is
    // caught as an `Error` (proving lin_tagged_arith's `extern "C-unwind"` ABI), exactly like
    // a division-by-zero / OOB fault inside a boundary.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"
val run = (): Null =>
  val obj: AnyVal = { "a": 5 }
  val p = async((): AnyVal =>
    val x: AnyVal = obj["b"]
    return obj["a"] + x
  )
  val r = await(p)
  if r is Error then print("caught") else print(toString(r))
run()
"#);
    assert_eq!(output, vec!["caught"]);
}

#[test]
fn test_imported_val_initialiser_runs_once_and_closure_state_is_shared() {
    let proj = TempProject::new("val_once", &[("lib.lin", STATEFUL_LIB)]);
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ next, once, table, readTable }} from "{}"
print(toString(next()))
print(toString(next()))
print(toString(once + once + once))
print(toString(readTable()))
print(toString(readTable()))
print(toString(table[3]))
"#, proj.path("lib"));
    assert_eq!(run(&main), vec!["1", "2", "seed", "21", "init", "2", "2", "4"]);
}

#[test]
fn test_imported_closure_val_state_shared_through_intermediate_module() {
    let proj = TempProject::new("val_reexport", &[
        ("lib.lin", STATEFUL_LIB),
        ("mid.lin", "import { next } from \"./lib\"\nexport val viaMid = (): Int64 => next()\n"),
    ]);
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ next }} from "{}"
import {{ viaMid }} from "{}"
print(toString(next()))
print(toString(viaMid()))
print(toString(next()))
"#, proj.path("lib"), proj.path("mid"));
    assert_eq!(run(&main), vec!["1", "2", "3"]);
}

#[test]
fn test_imported_val_read_from_two_threads() {
    let proj = TempProject::new("val_threads", &[("lib.lin", STATEFUL_LIB)]);
    let main = format!(r#"import {{ print }} from "std/io"
import {{ async, await }} from "std/async"
import {{ toString }} from "std/string"
import {{ readTable, once }} from "{}"
val o = once
val a = async(() => readTable() + o)
val b = async(() => readTable() + o)
print(toString(await(a)))
print(toString(await(b)))
print(toString(once))
"#, proj.path("lib"));
    assert_eq!(run(&main), vec!["seed", "init", "9", "9", "7"]);
}

#[test]
fn test_imported_aggregate_vals_survive_thread_refcount_hammering() {
    let proj = TempProject::new("val_hammer", &[(
        "lib.lin",
        "import { length } from \"std/array\"\n\
         export type Cfg = { \"a\": Int64, \"b\": Int64 }\n\
         export val table: Int64[] = [1, 2, 3, 4]\n\
         export val cfg: Cfg = { \"a\": 3, \"b\": 4 }\n\
         export val readA = (): Int64 => cfg[\"a\"]\n",
    )]);
    let main = format!(r#"import {{ print }} from "std/io"
import {{ async, await }} from "std/async"
import {{ map, range, reduce }} from "std/iter"
import {{ length }} from "std/array"
import {{ toString }} from "std/string"
import {{ table, cfg, readA }} from "{}"
val work = (): Int64 =>
  return range(0, 200000).reduce(0, (acc: Int64, i: Int32): Int64 => acc + [table, table].length() + [cfg, cfg].length() + readA())
val ps = [async(work), async(work), async(work), async(work)]
print(toString(ps.map(p => await(p))))
print(toString(readA()))
print(toString(table))
"#, proj.path("lib"));
    assert_eq!(run(&main), vec!["[1400000, 1400000, 1400000, 1400000]", "3", "[1, 2, 3, 4]"]);
}

#[test]
fn test_imported_generic_object_message_across_worker() {
    // Regression: an IMPORTED generic function that builds an object literal with a scalar `T`
    // field and sends it to a worker (`message`/`request`, which deep-copy the value for thread
    // transfer) crashed — `lin_worker_message`'s argument was passed as the RAW `LinObject*` instead
    // of a boxed `TaggedVal*`, because the codegen boxed on `is_pointer_value()` (true for a heap
    // object) rather than the static type. The worker thread then read the object's first bytes as a
    // TaggedVal tag → misaligned-pointer deref. The same code defined INLINE worked (it monomorphized
    // in-module); only the cross-module instantiation tripped it. Fix: box `message`/`request`
    // (and `shared`/`set`) arguments on the static type — a concrete heap value is boxed even though
    // it is pointer-shaped; only an already-boxed `is_union_type` value passes through.
    let dir = std::env::temp_dir().join(format!("lin_genmsg_xmod_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("emit.lin"),
        "import { worker, message, request, Worker } from \"std/async\"\n\
         type Msg<T> = { \"kind\": String, \"value\": T }\n\
         export val mkSink = <T, S>(reduce: (T, S) => S, initial: S, sample: T): Worker<Msg<T>, S> =>\n\
        \x20 var state = initial\n\
        \x20 return worker(\n\
        \x20   (m: Msg<T>): S =>\n\
        \x20     match m[\"kind\"]\n\
        \x20       is \"drain\" => state\n\
        \x20       else =>\n\
        \x20         state = reduce(m[\"value\"], state)\n\
        \x20         state,\n\
        \x20   (): Null => null\n\
        \x20 )\n\
         export val send = <T, S>(e: Worker<Msg<T>, S>, value: T): Null =>\n\
        \x20 message(e, { \"kind\": \"event\", \"value\": value })\n\
         export val drainSink = <T, S>(e: Worker<Msg<T>, S>, sample: T): S | Error =>\n\
        \x20 return request(e, { \"kind\": \"drain\", \"value\": sample })\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ close }} from "std/async"
import {{ mkSink, send, drainSink }} from "{}/emit"
val main = (): Null =>
  val w = mkSink((x: Int32, sum: Int32): Int32 => sum + x, 0, 0)
  send(w, 10)
  send(w, 5)
  val total: Int32 | Error = drainSink(w, 0)
  close(w)
  return match total
    is Error => print("err")
    else => print("total=${{toString(total)}}")
main()
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["total=15"]);
}

#[test]
fn test_async_await_basic() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"

val p = async(() => 42)
val result = await(p)
print(toString(result))
"#);
    assert_eq!(output, vec!["42"]);
}

#[test]
fn test_await_result_must_handle_error() {
    // §24.2.2 enforcement (ADR-030): await yields `T | Error`, so assigning it to a bare
    // binding that does not handle the Error case is a compile-time type error. The diagnostic
    // names the union vs. the bare target. (Goes through the full `build` pipeline because the
    // standalone `check` subcommand does not resolve imports.)
    let err = run_expect_err(r#"import { async, await } from "std/async"

val p = async(() => 1 + 1)
val r: Int32 = await(p)
"#);
    assert!(
        err.contains("Int32") && err.contains("\"type\""),
        "expected a union-not-assignable-to-Int32 type error, got:\n{err}"
    );
}

#[test]
fn test_await_handled_error_runs() {
    // The flip side of the enforcement: once the Error case is handled (here via `match`), the
    // program type-checks and runs, yielding the resolved value.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"

val p = async(() => 1 + 1)
match await(p)
  is Error => print("error")
  else => print(toString(await(p)))
"#);
    assert_eq!(output, vec!["2"]);
}

#[test]
fn test_promise_type_annotation_roundtrip() {
    // `Promise<T>` is a first-class opaque type (ADR-030 update): a promise handle can be stored
    // in an explicitly-annotated `Promise<T>` binding and a `Promise<T>[]` array, then awaited.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await, race } from "std/async"
import { push } from "std/array"
import { for } from "std/iter"

val p: Promise<Int32> = async(() => 21 * 2)
val ps: Promise<Int32>[] = [async(() => 1), async(() => 2)]
val first = await(race(ps))
match await(p)
  is Error => print("error")
  else => print(toString(await(p)))
"#);
    assert_eq!(output, vec!["42"]);
}

#[test]
fn test_promise_not_assignable_to_inner_value() {
    // Because `Promise<T>` is its own type (not erased to AnyVal), "forgot to await" is caught:
    // a `Promise<Int32>` is not assignable to `Int32`.
    let err = run_expect_err(r#"import { async } from "std/async"

val p = async(() => 1 + 1)
val n: Int32 = p
"#);
    assert!(
        err.contains("Promise") && err.contains("Int32"),
        "expected a Promise-not-assignable-to-Int32 type error, got:\n{err}"
    );
}

#[test]
fn test_async_val_capture() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"

val x = 10
val p = async(() => x * 2)
val result = await(p)
print(toString(result))
"#);
    assert_eq!(output, vec!["20"]);
}

#[test]
fn test_parallel_three_thunks() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { parallel } from "std/async"

val results = parallel([() => 1, () => 2, () => 3])
print(toString(results))
"#);
    assert_eq!(output, vec!["[1, 2, 3]"]);
}

#[test]
fn test_parallel_already_spawned_promises() {
    // Regression: parallel([p1, p2]) where the array elements are ALREADY-SPAWNED promises
    // (TAG_PROMISE) rather than thunk closures (TAG_FUNCTION). The runtime must dispatch on
    // each element's tag and await the existing promise instead of re-spawning it as a closure
    // (which read garbage at the closure's capture-descriptor offset → misaligned-pointer abort).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, parallel } from "std/async"

val p1 = async(() => 1)
val p2 = async(() => 2)
val results = parallel([p1, p2])
print(toString(results))
"#);
    assert_eq!(output, vec!["[1, 2]"]);
}

#[test]
fn test_parallel_mixed_promises_and_thunks() {
    // parallel must handle a mixed array: some elements already-spawned promises, some thunks.
    // Order is preserved exactly.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, parallel } from "std/async"

val p1 = async(() => 1)
val results = parallel([p1, () => 2, async(() => 3)])
print(toString(results))
"#);
    assert_eq!(output, vec!["[1, 2, 3]"]);
}

#[test]
fn test_thread_pool_async() {
    // await now yields `T | Error` (§24.2.2), so each result is handled before arithmetic.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await, threadPool } from "std/async"

val unwrap = (r: Int32 | Error): Int32 =>
  return match r
    is Error => 0
    else => r
val pool = threadPool(2)
val p1 = async(() => 100)
val p2 = async(() => 200)
val r1 = unwrap(await(p1))
val r2 = unwrap(await(p2))
print(toString(r1 + r2))
"#);
    assert_eq!(output, vec!["300"]);
}

#[test]
fn test_worker_request_reply() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close } from "std/async"

val w = worker((msg: Int32): Int32 => msg * 2, () => null)
val reply = request(w, 21)
close(w)
print(toString(reply))
"#);
    assert_eq!(output, vec!["42"]);
}

/// A worker reply that is a plain scalar box (int / float / bool / null) crosses to the requester without a
/// copy; a forwarding handler (reply == message), a small-int message (a cached static box) and a heap reply
/// keep working and leak nothing (ASan + LeakSanitizer).
#[test]
fn test_worker_scalar_and_forwarded_replies_cross_without_leaks() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close, Worker } from "std/async"
import { for, range } from "std/iter"

val mkAcc = (): Worker<Int32, Int32> =>
  var total = 0
  return worker((n: Int32): Int32 =>
    total = total + n
    return total, () => null)
val acc = mkAcc()
val echo = worker((m: AnyVal): AnyVal => m, () => null)
val flag = worker((n: Int32): Boolean => n > 100, () => null)
val half = worker((n: Int32): Float64 => n * 0.5, () => null)
val nothing = worker((n: Int32): Null => null, () => null)
val text = worker((n: Int32): String => "n=${toString(n)}", () => null)
var last: Int32 | Error = 0
range(0, 300).for(i => last = request(acc, i))
print(toString(last))
print(toString(request(echo, 7)))
print(toString(request(echo, 123456)))
print(toString(request(echo, "same")))
print(toString(request(flag, 500)))
print(toString(request(flag, 5)))
print(toString(request(half, 5)))
print(toString(request(nothing, 5)))
print(toString(request(text, 9)))
close(acc)
close(echo)
close(flag)
close(half)
close(nothing)
close(text)
"#;
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, vec!["44850", "7", "123456", "same", "true", "false", "2.5", "null", "n=9"]);
    }
}

/// #433: a worker handler created inside (or as the argument of) a combinator callback must still get a
/// PRIVATE copy of an outer `var`'s cell (CAP_CELL), never the parent's borrowed pointer (CAP_NONE). The
/// safe-callback context is cleared inside a closure body and `for` over a call-shaped callback is a
/// specialised (non-intrinsic) call, so the handler is never lowered under `safe_callback_depth > 0`.
#[test]
fn test_worker_handler_inside_a_for_callback_keeps_a_private_var_cell() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
import { worker, request, close, Worker } from "std/async"

val mk = (w: Worker<Int32, Int32>): (Int32) => Null => (i: Int32) => null

val run = (): Int32 =>
  var total = 0
  range(0, 2).for(i =>
    val w = worker((n: Int32): Int32 =>
      total = total + n
      return total, () => null)
    print(toString(request(w, 5)))
    print(toString(request(w, 5)))
    close(w)
  )
  range(0, 1).for(mk(worker((n: Int32): Int32 =>
    total = total + n
    return total, () => null)))
  return total
print(toString(run()))
"#;
    for asan in [false, true] {
        // Leak detection off: the second worker is deliberately never closed.
        if let Some(output) = run_asan_case(src, asan, false) {
            assert_eq!(output, vec!["5", "10", "5", "10", "0"], "asan={asan}");
        }
    }
}

#[test]
fn test_worker_stateful_var_capture() {
    // A worker handler may close over `var` (§24.6.4): the accumulator state is confined to
    // the worker thread and updated across sequential requests. onShutdown sees the final state.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close, Worker } from "std/async"

val mkAcc = (): Worker<Int32, Int32> =>
  var total = 0
  return worker(
    (n: Int32): Int32 =>
      total = total + n
      return total,
    () => print("final ${toString(total)}")
  )
val acc = mkAcc()
print(toString(request(acc, 10)))
print(toString(request(acc, 5)))
print(toString(request(acc, 100)))
close(acc)
"#);
    assert_eq!(output, vec!["10", "15", "115", "final 115"]);
}

#[test]
fn test_worker_captured_var_factory_escape() {
    // Regression (spec §24.6.4 makeCounter): a worker built inside a function that RETURNS the
    // worker, whose handler closes over an outer `var`, must keep working after the building
    // frame dies. Previously the factory frame's `lin_closure_release` freed the handler env
    // (and the captured `count` cell) while the worker thread still used it → garbage reads
    // (`-2147483647`). The fix has `lin_worker_new` take an OWNING reference to the handler /
    // onClose closures, released only in `close` after the thread joins.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close, Worker } from "std/async"

val makeCounter = (): Worker<String, Int32> =>
  var count = 0
  val onMsg = (msg: String): Int32 =>
    count = count + 1
    return count
  return worker(onMsg, (): Null => null)

val c = makeCounter()
print(toString(request(c, "tick")))
print(toString(request(c, "tick")))
close(c)
"#);
    assert_eq!(output, vec!["1", "2"]);
}

#[test]
fn test_worker_captured_state_is_private_to_the_worker() {
    let output = run(WORKER_PRIVATE_STATE_SRC);
    assert_eq!(output, WORKER_PRIVATE_STATE_OUT);
}

#[test]
fn test_worker_private_state_under_asan_and_leak_detector() {
    // The worker's copies (cells included) and the refcounted handle record are released: no UAF,
    // double free or leak (LSan on).
    for asan in [false, true] {
        if let Some(output) = run_asan_case(WORKER_PRIVATE_STATE_SRC, asan, asan) {
            assert_eq!(output, WORKER_PRIVATE_STATE_OUT);
        }
    }
}

/// Removals from the middle of a large map leave holes in its insertion order, which the first read
/// past them closes. Many tasks reading one frozen map that still has them see what one reader does.
#[test]
fn test_tasks_read_one_frozen_map_with_holes_at_once() {
    let src = r#"import { print } from "std/io"
import { range, for, map, filter, reduce, every } from "std/iter"
import { keys, values, omit } from "std/object"
import { length, push } from "std/array"
import { toJson } from "std/json"
import { async, await, frozen } from "std/async"

val make = (n: Int32): { String: Int32 } =>
  var m: { String: Int32 } = {}
  range(0, n).for(i => m["k${i}"] = i)
  range(0, 900).for(i => m = m.omit(["k${1 + i * 5}"]))
  return m

val kept = (n: Int32): Int32[] => range(0, n).filter(i => i % 5 != 1 || i >= 4500)

val read = (m: { String: Int32 }, way: Int32, want: Int32[]): Boolean =>
  if way == 0 then return m.keys() == want.map(i => "k${i}")
  if way == 1 then return m.values().reduce(0i64, (s: Int64, v) => s + v) == want.reduce(0i64, (s: Int64, i) => s + i)
  if way == 2 then return m.keys()[0] == "k${want[0]}" && length(m.keys()) == length(want)
  if way == 3 then return want.every(i => m["k${i}"] == i) && m["k1"] == null
  if way == 4 then return m.toJson() == { ...m }.toJson()
  val copy: { String: Int32 } = { ...m }
  return copy == m && copy.keys() == want.map(i => "k${i}")

val round = (): Boolean =>
  val cold: { String: Int32 }[] = frozen([make(6000)])
  val want = kept(6000)
  val tasks = range(0, 24).map(t => async(() => read(cold[0], t % 6, want)))
  return tasks.map(t => await(t) == true).every(ok => ok)

print(range(0, 5).map(_i => round()).every(ok => ok))
"#;
    assert_eq!(run(src), vec!["true"]);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["true"]);
    }
}

/// A frozen graph created inside a function (string, array of records, bare record, scalar array, sum
/// node, nullable record) leaves no LeakSanitizer report. `LIN_REQUIRE_ASAN_RUNTIME=1` turns a missing
/// ASan runtime into a failure instead of a skip.
#[test]
fn test_frozen_value_created_in_a_function_is_not_reported_as_a_leak() {
    let src = r#"import { print } from "std/io"
import { frozen } from "std/async"

type Shape = { "kind": "circle", "r": Int32 } | { "kind": "rect", "w": Int32, "h": Int32 }
type P = { "name": String, "n": Int32 }

val mkShape = (): Shape => { "kind": "rect", "w": 2, "h": 3 }
val mkMaybe = (): P | Null => { "name": "p", "n": 1 }

val records = (): Int32 =>
  val a = frozen([{ "a": 1, "b": 2 }, { "a": 3, "b": 4 }])
  val b = frozen([{ "a": "x", "b": "y" }])
  val c = frozen({ "a": 1, "b": 2 })
  val d = frozen([1, 2, 3])
  val e = frozen("a string built at runtime ${1 + 1}")
  val f = frozen(mkShape())
  val g = frozen(mkMaybe())
  val h = frozen({ "name": "q", "n": 2 })
  return 1
print("${records()}")
"#;
    let require = std::env::var_os("LIN_REQUIRE_ASAN_RUNTIME").is_some();
    assert!(!require || leak_runtime::fresh_asan_runtime().is_some(), "LIN_REQUIRE_ASAN_RUNTIME is set but the ASan runtime is not built");
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, vec!["1"]);
        }
    }
}

#[test]
fn test_worker_handler_and_onclose_share_one_private_cell() {
    // The handler and onClose capture the same `var`: both see the worker's single private cell.
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close } from "std/async"

val run = (): Null =>
  var total = 0
  val w = worker(
    (n: Int32): Int32 =>
      total = total + n
      return total,
    (): Null => print("final ${toString(total)}")
  )
  total = 1000
  print(toString(request(w, 5)))
  print(toString(request(w, 6)))
  close(w)
  print(toString(total))
  null

run()
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, vec!["5", "11", "final 11", "1000"]);
        }
    }
}

#[test]
fn test_worker_over_var_closure_capture_fails_creation_with_a_clear_error() {
    // A handler capturing a function value that itself closes over a `var` cannot be copied for
    // another thread: `worker(...)` fails with a clear error rather than sharing the cell.
    let src = r#"import { worker, request, close } from "std/async"

val run = (): Null =>
  var n = 0
  val bump = (): Int32 =>
    n = n + 1
    return n
  val w = worker((m: String): Int32 => bump(), () => null)
  close(w)
  null

run()
"#;
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src_path, src).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "build failed:\nstderr: {}", String::from_utf8_lossy(&compile.stderr));
    let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
    let _ = fs::remove_file(&bin_path);
    assert!(!out.status.success(), "worker creation must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("worker(...)") && err.contains("captured state"), "unexpected error: {err}");
}

#[test]
fn test_worker_private_state_does_not_leak_at_close() {
    // Workers that capture heap values and `var` cells (strings, arrays, maps, boxed unions) leave
    // exactly as many live allocations behind as workers that capture nothing (the residue is the
    // handle record), so `close` releases every private copy, cells included.
    let prog = |n: u32, captures: bool| {
        let (decls, body) = if captures {
            (
                "  var s = \"abc\"\n  var xs = [1, 2, 3]\n  var u: Int32 | String = \"u\"\n  val m = { \"k\": [1] }\n  val t = [\"p\", \"q\"]\n",
                "s = \"${s}${m[\"k\"][0]}\"\n    push(xs, 4)\n    u = s\n    return length(t) + length(xs) + length(s)",
            )
        } else {
            ("", "0")
        };
        format!(r#"import {{ worker, request, close }} from "std/async"
import {{ range, for }} from "std/iter"
import {{ length, push }} from "std/array"

val one = (): Null =>
{decls}  val w = worker((n: Int32): Int32 =>
    {body}, () => null)
  request(w, 1)
  request(w, 2)
  close(w)
  null

range(0, {n}).for(i => one())
"#)
    };
    for captures in [false, true] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime(&prog(5, captures), &format!("worker_priv_a_{captures}")),
            live_allocs_with_leak_runtime(&prog(25, captures), &format!("worker_priv_b_{captures}")),
        ) else { return };
        // Per-worker residue is the same with or without captures.
        let per = (b - a) / 20;
        if captures {
            let (Some(a0), Some(b0)) = (
                live_allocs_with_leak_runtime(&prog(5, false), "worker_priv_a_base"),
                live_allocs_with_leak_runtime(&prog(25, false), "worker_priv_b_base"),
            ) else { return };
            assert_eq!(per, (b0 - a0) / 20, "captured state leaked at close ({a}->{b} vs {a0}->{b0})");
        }
    }
}

#[test]
fn test_worker_handler_that_is_a_partial_application() {
    // A partial application (`handle("x-",)` / `"y-".handle`) is a closure with captured arguments and
    // a capture descriptor: the worker copies its env like any other handler.
    let src = r#"import { print } from "std/io"
import { worker, request, close } from "std/async"

val handle = (prefix: String, msg: String): String => "${prefix}${msg}"

val run = (): Null =>
  val w = worker(handle("x-",), () => null)
  print(request(w, "a"))
  print(request(w, "b"))
  close(w)
  val w2 = worker("y-".handle, () => null)
  print(request(w2, "c"))
  close(w2)
  null

run()
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, false) {
            assert_eq!(output, vec!["x-a", "x-b", "y-c"]);
        }
    }
}

#[test]
fn test_worker_stream_val_capture_is_shared_not_moved_out_of_the_parent() {
    // A `val` stream the handler captures is SHARED with a retain (as a message is), never moved out
    // of the parent: two workers built from one handler, and the parent using the handler after
    // `close`, each hold their own reference (the old move double-freed the stream).
    let path = scratch("lin_worker_cap_stream.txt");
    fs::write(&path, "a\nb\n").unwrap();
    let src = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ readStream }} from "std/stream"
import {{ worker, request, close }} from "std/async"

val run = (): Null =>
  val s = readStream("{}")
  val onMsg = (m: Int32): Int32 =>
    val t = s
    return m + 1
  val w1 = worker(onMsg, () => null)
  val w2 = worker(onMsg, () => null)
  print(toString(request(w1, 1)))
  print(toString(request(w2, 1)))
  close(w1)
  close(w2)
  print(toString(onMsg(5)))
  null

run()
"#, path.display());
    // (The exact ownership verifier is off: it has no model of a moved stream capture released by a
    // closure that is never spawned.)
    for asan in [false, true] {
        if let Some(output) = run_asan_case_full(&src, None, asan, false, false) {
            assert_eq!(output, vec!["2", "2", "6"]);
        }
    }
}

#[test]
fn test_worker_capturing_a_closure_over_a_stream_fails_creation() {
    // A captured FUNCTION value whose own env holds a stream cannot be copied to another thread
    // (nested closures never move or alias): `worker(...)` fails clearly instead of sharing it.
    let path = scratch("lin_worker_cap_stream2.txt");
    fs::write(&path, "a\n").unwrap();
    let src = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ readStream }} from "std/stream"
import {{ worker, request, close }} from "std/async"

val run = (): Null =>
  val s = readStream("{}")
  val f = (): Int32 =>
    val t = s
    return 1
  val w = worker((m: Int32): Int32 => f() + m, () => null)
  print(toString(request(w, 1)))
  close(w)
  null

run()
"#, path.display());
    let err = run_expecting_fault(&src);
    assert!(err.contains("worker(...)") && err.contains("captured state"), "unexpected error: {err}");
}

#[test]
fn test_worker_private_cells_of_union_and_nullable_vars() {
    // The cell copy and the cell drop both dispatch on the one content kind stored in the cell
    // (`lin_ir::cell_content_kind`): a non-null boxed union, a `String | Null`, a nullable record
    // (null and non-null) and an `AnyVal` var are each copied, mutated on the worker only, and freed.
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close } from "std/async"

type Rec = { "id": Int32, "name": String }

val run = (): Null =>
  var u: Int32 | String = "x"
  var n: String | Null = "abc"
  var r: Rec | Null = { "id": 1, "name": "a" }
  var e: Rec | Null = null
  var j: AnyVal = { "k": [1, 2] }
  val w = worker(
    (m: Int32): String =>
      u = "y${m}"
      n = "${n}!"
      r = { "id": m, "name": "b" }
      e = { "id": 9, "name": "e" }
      j = [m]
      return "${toString(u)} ${toString(n)} ${toString(r)} ${toString(e)} ${toString(j)}",
    () => null
  )
  u = 1
  n = null
  r = null
  print(request(w, 3))
  print(request(w, 4))
  print("${toString(u)} ${toString(n)} ${toString(r)}")
  close(w)
  null

run()
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, false) {
            assert_eq!(
                output,
                vec![
                    r#"y3 abc! {"id": 3, "name": "b"} {"id": 9, "name": "e"} [3]"#,
                    r#"y4 abc!! {"id": 4, "name": "b"} {"id": 9, "name": "e"} [4]"#,
                    "1 null null",
                ]
            );
        }
    }
}

#[test]
fn test_worker_never_closed_is_closed_and_freed_on_last_release() {
    // A worker that is never closed: the last release of its handle closes it (no join), runs
    // `onClose`, frees its private state and the handle record (#420). Clean under ASan + LSan.
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request } from "std/async"

val run = (): Null =>
  var n = 0
  val w = worker((m: Int32): Int32 =>
    n = n + m
    return n, () => null)
  print(toString(request(w, 2)))
  null

run()
run()
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, vec!["2", "2"]);
        }
    }
}

#[test]
fn test_worker_handle_use_after_close_errors_and_frees_once() {
    // The handle outlives `close`: requests answer with an Error, and the single release at scope
    // exit frees the record exactly once (a double free or leak is caught under ASan + LSan).
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, message, close } from "std/async"

val run = (): Null =>
  val w = worker((m: Int32): Int32 => m * 2, () => null)
  print(toString(request(w, 21)))
  close(w)
  close(w)
  message(w, 1)
  print(toString(request(w, 1)["type"]))
  null

run()
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, vec!["42", "error"]);
        }
    }
}

#[test]
fn test_worker_messages_racing_close_do_not_leak() {
    // A producer thread keeps sending while the main thread closes: messages that land after the
    // shutdown sentinel are never handled, and must still be released (clean under ASan + LSan).
    let src = r#"import { print } from "std/io"
import { worker, message, close, async, await } from "std/async"
import { range, for } from "std/iter"

val w = worker((n: Int32[]): Int32[] => n, () => null)
val p = async(() =>
  range(0, 400).for(i => message(w, [i, i, i]))
  null)
close(w)
await(p)
print("done")
"#;
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, asan) {
            assert_eq!(out, vec!["done"], "asan={asan}");
        }
    }
}

#[test]
fn test_worker_never_closed_is_cleaned_up_at_exit() {
    // A worker that is never closed and whose handle is still live at process exit: the process must
    // still exit cleanly (its detached thread is simply cut off).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request } from "std/async"

val run = (): Null =>
  var n = 0
  val w = worker((m: Int32): Int32 =>
    n = n + m
    return n, () => null)
  print(toString(request(w, 2)))
  null

run()
"#);
    assert_eq!(output, vec!["2"]);
}

#[test]
fn test_worker_message_fire_and_forget() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, message, close, Worker } from "std/async"
import { push, length } from "std/array"

val mk = (): Worker<Int32, Int32> =>
  var log: Int32[] = []
  return worker(
    (n: Int32): Int32 =>
      push(log, n)
      return length(log),
    () => null
  )
val w = mk()
message(w, 1)
message(w, 2)
val count = request(w, 3)
close(w)
print(toString(count))
"#);
    assert_eq!(output, vec!["3"]);
}

#[test]
fn test_worker_reply_is_independent_copy_of_worker_state() {
    // Regression: a handler that returns the `var` it also keeps used to hand the SAME refcounted
    // graph to the requester (a cross-thread data race on non-atomic refcounts). The reply is now
    // deep-copied on the worker side, so mutating it must not touch the worker's state.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close, Worker } from "std/async"
import { push, length } from "std/array"
import { range, for } from "std/iter"

val mk = (): Worker<Int32, Int32[]> =>
  var cache: Int32[] = []
  return worker(
    (n: Int32): Int32[] =>
      push(cache, n)
      return cache,
    () => null
  )
val w = mk()
range(0, 50).for(i =>
  val r = request(w, i)
  match r
    is Error => null
    else =>
      push(r, 99)
      push(r, 99)
)
val last = request(w, 7)
close(w)
val lastLen = match last
  is Error => 0
  else => length(last)
print(toString(lastLen))
"#);
    assert_eq!(output, vec!["51"]);
}

#[test]
fn test_worker_stream_message_and_reply_do_not_free_senders_stream() {
    // Regression (use-after-free, caught by ASan): releasing the transferred message copy / the reply
    // freed the caller's Stream because the transfer passed TAG_STREAM through without a retain.
    let path = scratch("lin_worker_stream_input.txt");
    fs::write(&path, "hello").unwrap();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ worker, request, message, close }} from "std/async"
import {{ readStream, readText }} from "std/stream"

val w = worker(s => 1, () => null)
val st = readStream("{p}")
message(w, st)
request(w, st)
close(w)
print(readText(st))
val w2 = worker(p => readStream(p), () => null)
val r = request(w2, "{p}")
close(w2)
print("reply ok")
"#, p = path.display()));
    assert_eq!(output, vec!["hello", "reply ok"]);
}

#[test]
fn test_worker_reply_with_untransferable_closure_is_an_error_not_an_exit() {
    // The reply copy runs inside the fault boundary: a closure over a `var` can't cross threads, so
    // the request gets an Error and the program continues (it used to exit the whole process).
    let output = run(r#"import { print } from "std/io"
import { worker, request, close } from "std/async"

val w = worker(p =>
  var c = 0
  return () =>
    c = c + 1
    return c, () => null)
val r = request(w, 1)
close(w)
print(r["type"])
"#);
    assert_eq!(output, vec!["error"]);
}

#[test]
fn test_worker_handler_returning_its_message_is_released_once() {
    // The reply may be the very message box; it must be released once, not twice (ASan-sensitive).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, message, close } from "std/async"
import { length } from "std/array"

val w = worker((m: Int32[]): Int32[] => m, () => null)
message(w, [1, 2, 3])
val r = request(w, [4, 5])
close(w)
val n = match r
  is Error => 0
  else => length(r)
print(toString(n))
"#);
    assert_eq!(output, vec!["2"]);
}

#[test]
fn test_worker_does_not_leak_per_message() {
    // The worker loop must release the transferred message and the reply of every request/message,
    // including a forwarding handler whose reply is the message's own box (`m => m`).
    for (handler, tag) in [
        ("(n: Int32[]): Int32[] => n", "fwd"),
        ("(n: Int32[]): Int32[] => if length(n) > 1 then n else [0]", "cond"),
        ("(n: Int32[]): Int32[] => [1, 2, 3]", "fresh"),
    ] {
        let prog = |n: u32| format!(r#"import {{ worker, request, message, close }} from "std/async"
import {{ range, for }} from "std/iter"
import {{ length }} from "std/array"

val w = worker({handler}, () => null)
range(0, {n}).for(i => message(w, [i, i]))
range(0, {n}).for(i => request(w, [i, i]))
close(w)
"#);
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime(&prog(50), &format!("worker_a_{tag}")),
            live_allocs_with_leak_runtime(&prog(400), &format!("worker_b_{tag}")),
        ) else {
            eprintln!("skipped {tag}: leak-count runtime not built");
            continue;
        };
        assert_eq!(a, b, "{tag}: live allocations grew with message count ({a} -> {b}): per-message leak");
    }
}

#[test]
fn test_worker_forwarded_reply_carries_its_own_payload_reference() {
    // `reply == msg`: a forwarding handler returns the message's own box shell with the payload
    // retained. The worker must free the shell once and drop the extra payload reference once, and
    // the requester's copy must stay intact (run under ASan in CI to catch an over/under release).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close } from "std/async"
import { length } from "std/array"

val fwd = worker((m: Int32[]): Int32[] => m, () => null)
val cond = worker((m: Int32[]): Int32[] => if length(m) > 1 then m else [0], () => null)
val a = request(fwd, [1, 2, 3])
val b = request(cond, [4, 5])
val c = request(cond, [6])
close(fwd)
close(cond)
print(toString(a))
print(toString(b))
print(toString(c))
"#);
    assert_eq!(output, vec!["[1, 2, 3]", "[4, 5]", "[0]"]);
}

#[test]
fn test_worker_composed_stream_request_is_an_error_and_plain_stream_still_works() {
    // A stream composed with a closure (`map`) would run that closure's env on two threads: `request`
    // returns an Error value (nothing is retained or leaked, the caller's stream stays usable). A
    // plain file stream, and a closure-free adapter over it (`lines`), are shared.
    let path = scratch("lin_worker_composed_stream.txt");
    fs::write(&path, "ab").unwrap();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ worker, request, close }} from "std/async"
import {{ readStream, lines, readText }} from "std/stream"
import {{ map }} from "std/iter"

val w = worker(s => 1, () => null)
val composed = readStream("{p}").map(c => c)
val r = request(w, composed)
print(r["type"])
print(toString(r["message"]))
val ls = readStream("{p}").lines()
print(toString(request(w, ls)))
close(w)
print(readText(ls))
"#, p = path.display()));
    assert_eq!(output[0], "error");
    assert!(output[1].contains("cannot cross a thread boundary"), "{output:?}");
    assert_eq!(output[2], "1");
}

#[test]
fn test_worker_message_of_composed_stream_faults_clearly() {
    // `message` has no result to carry an Error, so it faults (cleanly, nothing queued).
    let path = scratch("lin_worker_composed_stream_msg.txt");
    fs::write(&path, "ab").unwrap();
    let err = run_expect_err(&format!(r#"import {{ worker, message, close }} from "std/async"
import {{ readStream }} from "std/stream"
import {{ map }} from "std/iter"

val w = worker(s => 1, () => null)
message(w, readStream("{p}").map(c => c))
close(w)
"#, p = path.display()));
    assert!(err.contains("cannot cross a thread boundary"), "unexpected error: {err}");
}

#[test]
fn test_shared_get_and_with_lock_do_not_leak_per_call() {
    // `get` / `withLock` return a fresh owned box that codegen unboxes; the box shell (and the
    // callee's +1 in `withLock`) used to leak once per call. Live allocations must not grow with N.
    let prog = |n: u32| format!(r#"import {{ shared, get, withLock }} from "std/async"
import {{ range, for }} from "std/iter"

val s = shared([1, 2, 3])
val c = shared(5)
range(0, {n}).for(i => get(s))
range(0, {n}).for(i => withLock(s, a => [i, i, i]))
range(0, {n}).for(i => get(c))
range(0, {n}).for(i => withLock(c, a => a))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(50), "shared_a"),
        live_allocs_with_leak_runtime(&prog(400), "shared_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with iteration count ({a} -> {b}): per-call leak");
}

#[test]
fn test_frozen_closure_in_a_loop_does_not_over_release() {
    // `frozen(f)` boxes the closure transiently; freeing that box must not release the closure's
    // reference (the box never owned it): the refcount underflowed in a loop (#442 review).
    let src = r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { frozen } from "std/async"
import { toString } from "std/string"
type F = (Int32) => Int32
val one = (i: Int32): Int32 =>
  val k = i + 1
  val g: F = (x: Int32): Int32 => x + k
  val h = frozen(g)
  return h(1)
var t = 0
range(0, 300).for(i => t = t + one(i))
print(toString(t))
"#;
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, asan) {
            assert_eq!(out, vec!["45450"], "asan={asan}");
        }
    }
}

#[test]
fn test_shared_unsealed_object_get_and_with_lock_do_not_leak_per_call() {
    // An unsealed-object result is forced to a retained map: the whole box (not just its shell) must
    // be released, or one map leaks per call.
    let prog = |n: u32| format!(r#"import {{ shared, get, withLock }} from "std/async"
import {{ range, for }} from "std/iter"

val s = shared({{}})
range(0, {n}).for(i => get(s))
range(0, {n}).for(i => withLock(s, a => a))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(50), "shared_obj_a"),
        live_allocs_with_leak_runtime(&prog(400), "shared_obj_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

#[test]
fn test_shared_and_worker_carry_sum_typed_values() {
    // #406: a sum type (`A | B | C` of records) and `S | Null` are union TYPES whose values are raw
    // `*SumNode`s, not boxed TaggedVals. `shared`/`set`/`request`/`message` used to hand the node to
    // the runtime as if it were boxed (segfault); `get`/`withLock`/`request` results must come back
    // as raw nodes too.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { shared, get, set, withLock, worker, request, message, close } from "std/async"
import { range, for } from "std/iter"

type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
val ev = (e: Ex): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
val evN = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
  else => 100

val t: Ex = { "k": "add", "l": { "k": "num", "v": 3 }, "r": { "k": "neg", "x": { "k": "num", "v": 1 } } }
val u: Ex = { "k": "num", "v": 40 }

val s: Shared<Ex> = shared(t)
print(ev(get(s)))
set(s, u)
print(ev(get(s)))
print(ev(withLock(s, x => x)))

val sn: Shared<Ex | Null> = shared(t)
print(evN(get(sn)))
set(sn, null)
print(evN(get(sn)))
set(sn, u)
print(evN(withLock(sn, x => x)))

val w = worker((m: Ex): Ex => m, () => null)
val r0: Ex | Error = request(w, t)
val r: Ex = match r0
  is Error => u
  else => r0
print(ev(r))
message(w, u)
close(w)

print("done")
"#);
    assert_eq!(output, vec!["2", "40", "40", "2", "100", "40", "2", "done"]);
}

#[test]
fn test_shared_set_and_worker_concrete_args_do_not_leak_a_box_shell_per_call() {
    // `set`/`request`/`message` box a concrete argument inside codegen for the deep-copying runtime
    // call; the 16-byte shell (borrowing its payload) must be freed after the call.
    let prog = |n: u32| format!(r#"import {{ shared, set, worker, request, message, close }} from "std/async"
import {{ range, for }} from "std/iter"

val sa = shared([1, 2])
val ss = shared("x")
val si = shared(7)
val sf = shared(2.5)
val w = worker((m: AnyVal): AnyVal => m, () => null)
range(0, {n}).for(i =>
  set(sa, [i, i])
  set(ss, "y")
  set(si, 100000 + i)
  set(sf, 1.5)
  message(w, "x")
  return request(w, [i, i])
)
close(w)
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "concrete_a"),
        live_allocs_with_leak_runtime(&prog(240), "concrete_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

#[test]
fn test_shared_sealed_record_payload_does_not_leak_per_call() {
    // `shared`/`set` over a sealed record materialise a fresh map to box it; that box (map included)
    // belongs to the call and must be released after the runtime deep-copies it in.
    assert_no_per_call_leak(|n| format!(r#"import {{ shared, get, set }} from "std/async"
import {{ range, for }} from "std/iter"

val sp = shared({{ "x": 1, "y": 2 }})
val sn = shared({{ "x": 1, "name": "a" }})
range(0, {n}).for(i =>
  set(sp, {{ "x": i, "y": 8 }})
  set(sn, {{ "x": i, "name": "b" }})
  return get(sp)
)
"#), "shared_sealed");
}

#[test]
fn test_worker_message_sealed_record_does_not_leak_per_call() {
    assert_no_per_call_leak(|n| format!(r#"import {{ worker, message, request, close }} from "std/async"
import {{ range, for }} from "std/iter"

val w = worker((m: AnyVal): AnyVal => m, () => null)
range(0, {n}).for(i =>
  message(w, {{ "x": i, "name": "a" }})
  return request(w, {{ "x": i, "name": "b" }})
)
close(w)
"#), "worker_sealed");
}

#[test]
fn test_shared_worker_and_stream_sealed_record_are_asan_clean() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { shared, get, set, async, await, worker, message, request, close } from "std/async"
import { repeat, intersperse } from "std/iter"
import { collect } from "std/stream"
import { length } from "std/array"

val sp = shared({ "x": 1, "name": "a" })
val p = get(sp)
set(sp, { "x": 7, "name": "b" })
await(async(() => set(sp, { "x": 9, "name": "c" })))
val w = worker((m: AnyVal): AnyVal => m, () => null)
message(w, { "x": 1, "name": "m" })
val r = request(w, { "x": 2, "name": "r" })
close(w)
val st = collect(repeat({ "x": 3, "name": "s" }, 2))
val ie = collect(intersperse(repeat({ "x": 4, "name": "i" }, 3), { "x": 0, "name": "sep" }))
print(toString(p["x"]))
print(toString(get(sp)["name"]))
print(toString(r["name"]))
print(toString(st.length()))
print(toString(ie.length()))
"#;
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, vec!["1", "c", "r", "2", "5"]);
    }
}

#[test]
fn test_raw_nullable_record_message_and_reply_through_a_worker() {
    // `R | Null` is a raw packed struct (or null), not a boxed TaggedVal: it must be boxed for
    // `request`/`message` and projected back from the reply, and its box released after the call.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, message, close } from "std/async"

type P = { "x": Int32, "y": Int32 }
val pick = (b: Boolean, n: Int32): P | Null => if b then { "x": n, "y": 2 } else null
val w = worker((m: P | Null): P | Null => m, () => null)
val a: P | Null | Error = request(w, pick(true, 7))
val b: P | Null | Error = request(w, pick(false, 0))
message(w, pick(true, 1))
close(w)
print(toString(a))
print(toString(b))
"#);
    assert_eq!(output, vec![r#"{"x": 7, "y": 2}"#, "null"]);
    let prog = |n: u32| format!(r#"import {{ worker, request, message, close }} from "std/async"
import {{ range, for }} from "std/iter"

type P = {{ "x": Int32, "y": Int32 }}
val pick = (b: Boolean, n: Int32): P | Null => if b then {{ "x": n, "y": 2 }} else null
val w = worker((m: P | Null): P | Null => m, () => null)
range(0, {n}).for(i =>
  message(w, pick(true, i))
  val r: P | Null | Error = request(w, pick(true, i))
  return r
)
close(w)
"#);
    if let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "nr_a"),
        live_allocs_with_leak_runtime(&prog(240), "nr_b"),
    ) {
        assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
    }
}

#[test]
fn test_shared_and_worker_sum_values_do_not_leak_per_call() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ shared, get, set, withLock, worker, request, message, close }} from "std/async"
import {{ range, for }} from "std/iter"

type Num = {{ "k": "num", "v": Int32 }}
type Neg = {{ "k": "neg", "x": Ex }}
type Add = {{ "k": "add", "l": Ex, "r": Ex }}
type Ex = Num | Neg | Add
val ev = (e: Ex): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
val evN = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
  else => 100

val t: Ex = {{ "k": "add", "l": {{ "k": "num", "v": 3 }}, "r": {{ "k": "neg", "x": {{ "k": "num", "v": 1 }} }} }}
val s: Shared<Ex> = shared(t)
val sn: Shared<Ex | Null> = shared(t)
val w = worker((m: Ex): Ex => m, () => null)
range(0, {n}).for(i =>
  set(s, t)
  set(sn, t)
  message(w, t)
  val r0: Ex | Error = request(w, t)
  val r: Ex = match r0
    is Error => t
    else => r0
  return ev(get(s)) + ev(withLock(s, x => x)) + evN(get(sn)) + evN(withLock(sn, x => x)) + ev(r)
)
close(w)
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "sum_a"),
        live_allocs_with_leak_runtime(&prog(240), "sum_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

#[test]
fn test_local_shared_handle_is_released_at_scope_exit() {
    // #409: `emit_release` had no arm for `Type::Shared`, so a local `Shared` handle (box shell,
    // SharedBox and the inner copy) leaked on every call. Live allocations must not grow.
    let prog = |n: u32| format!(r#"import {{ shared, get, set }} from "std/async"
import {{ range, for }} from "std/iter"

val f = (i: Int32): Int32 =>
  val q = shared([i, i])
  set(q, [i, i, i])
  val unused = shared(i)
  return get(unused)
range(0, {n}).for(i => f(i))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(30), "shared_handle_a"),
        live_allocs_with_leak_runtime(&prog(240), "shared_handle_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

#[test]
fn test_thread_pool_handle_is_released_and_shuts_down() {
    // #415: a pool handle behind a TAG_HANDLE box had no refcount, so a local `threadPool(n)` leaked
    // its pool and parked its worker threads forever. The last release now shuts the queue down
    // WITHOUT blocking (workers drain what is queued, then exit, detached).
    let output = run_with_timeout(r#"import { print } from "std/io"
import { toString } from "std/string"
import { threadPool, poolAsync, await } from "std/async"
import { range, for } from "std/iter"

val f = (i: Int32): Int32 =>
  val q = threadPool(2)
  val a = q.poolAsync(() => 40 + 2)
  val b = q.poolAsync(() => 1)
  val ra = await(a)
  val rb = await(b)
  return i
range(0, 50).for(i => f(i))
print("ok")
"#, "pool_basic", 30);
    assert_eq!(output.trim(), "ok");
}

#[test]
fn test_thread_pool_last_release_never_blocks() {
    // The three shapes from the #417 review. A blocking last release (joining the workers) would hang
    // each of them; the release must only signal shutdown.
    let output = run_with_timeout(r#"import { print } from "std/io"
import { toString } from "std/string"
import { threadPool, poolAsync, await, shared, get, withLock } from "std/async"
import { sleep } from "std/time"

// 1. A local pool whose last reference is released at scope exit while its task is still running; the
//    returned promise must still resolve (the queued task drains).
val slow = (): Promise<Int32> =>
  val q = threadPool(1)
  return q.poolAsync(() =>
    sleep(150)
    return 7
  )
val p = slow()
print(toString(await(p)))

// 2. A pool captured by a task submitted to itself: the env copy's reference is released ON a pool
//    worker, possibly as the last one (a join there would wait on itself).
val selfRef = (): Int32 =>
  val q = threadPool(2)
  val outer = q.poolAsync(() => q.poolAsync(() => 5))
  val inner = await(outer)
  return 1
print(toString(selfRef()))

// 3. The last release runs inside withLock while a pool task needs the same lock: blocking on that
//    task from under the lock would deadlock.
val s = shared(1)
val under = (): Int32 =>
  return withLock(s, a =>
    val q = threadPool(1)
    val t = q.poolAsync(() => get(s))
    return 0
  )
print(toString(under()))
sleep(300)
print("done")
"#, "pool_deadlocks", 30);
    assert_eq!(output.lines().last(), Some("done"), "{output}");
}

#[test]
fn test_thread_pools_in_an_array_do_not_leak() {
    // Pools held in an array are released by the array's element release (the TAG_HANDLE arm), and
    // none of that leaks. Workers are detached, so the program waits for them to exit before it ends.
    let prog = |n: u32| format!(r#"import {{ threadPool, poolAsync, await, ThreadPool }} from "std/async"
import {{ sleep }} from "std/time"
import {{ range, for }} from "std/iter"

val f = (i: Int32): Int32 =>
  val pools: ThreadPool[] = [threadPool(1), threadPool(2)]
  return i
range(0, {n}).for(i => f(i))
sleep(400)
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "pools_a"),
        live_allocs_with_leak_runtime(&prog(60), "pools_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

#[test]
fn test_worker_handler_fault_surfaces_error() {
    // A fault in the worker handler is caught at the boundary and returned as an Error to the
    // in-flight request (§24.6.5); the program continues.
    let output = run(r#"import { print } from "std/io"
import { worker, request, close } from "std/async"

val z = 0
val w = worker((n: Int32): Int32 => n / z, () => null)
val r = request(w, 5)
close(w)
print(r["type"])
"#);
    assert_eq!(output, vec!["error"]);
}

#[test]
fn test_worker_send_after_close_errors() {
    // Sending to a closed worker yields an Error (§24.6.5), not a crash.
    let output = run(r#"import { print } from "std/io"
import { worker, request, close } from "std/async"

val w = worker((msg: Int32): Int32 => msg, () => null)
close(w)
val r = request(w, 1)
print(r["type"])
"#);
    assert_eq!(output, vec!["error"]);
}

#[test]
fn test_stress_high_fanout_parallel() {
    // High fan-out: 12 capture-less thunks through parallel — exercises the spawn/join +
    // result-collection machinery. (Larger fan-out via map-returning-closures hits a
    // pre-existing higher-order limitation unrelated to async, so the array is written out.)
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { parallel } from "std/async"
import { reduce } from "std/iter"

val results = parallel([
  () => 1, () => 2, () => 3, () => 4, () => 5, () => 6,
  () => 7, () => 8, () => 9, () => 10, () => 11, () => 12
])
val add = (acc: Int32, r: Int32 | Error): Int32 =>
  return match r
    is Error => acc
    else => acc + r
print(toString(reduce(results, 0, add)))
"#);
    // 1+2+...+12 = 78
    assert_eq!(output, vec!["78"]);
}

#[test]
fn test_stress_worker_churn() {
    // Worker churn: spin up and tear down many workers in a loop, each handling one request.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close } from "std/async"
import { for, range } from "std/iter"

var total = 0
range(0, 30).for(i =>
  val w = worker((msg: Int32): Int32 => msg + 1, () => null)
  val r: Int32 | Error = request(w, i)
  match r
    is Error => null
    else => total = total + r
  close(w)
)
print(toString(total))
"#);
    // sum of (i+1) for i in 0..29 = sum 1..30 = 465
    assert_eq!(output, vec!["465"]);
}

#[test]
fn test_await_flattens_nested_promise() {
    // §24.2.3: await auto-flattens — a thunk that itself returns a Promise resolves through.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"

print(toString(await(async(() => async(() => 42)))))
print(toString(await(async(() => async(() => async(() => 7))))))
"#);
    assert_eq!(output, vec!["42", "7"]);
}

#[test]
fn test_frozen_concurrent_reads() {
    // A frozen array read concurrently by many threads — immortal RC makes non-atomic
    // retain/release no-ops, so reads are race-free without copying or locking.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { frozen, parallel } from "std/async"
import { length } from "std/array"

val table = frozen([10, 20, 30, 40, 50])
val results = parallel([
  () => length(table),
  () => length(table),
  () => length(table),
  () => length(table)
])
print(toString(results))
"#);
    assert_eq!(output, vec!["[5, 5, 5, 5]"]);
}

#[test]
fn test_frozen_object_read() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { frozen } from "std/async"

val config = frozen({ "host": "localhost", "port": 8080 })
print(toString(config["host"]))
print(toString(config["port"]))
"#);
    assert_eq!(output, vec!["localhost", "8080"]);
}

#[test]
fn test_frozen_survives_in_async() {
    // A frozen value is immortal and shared by reference into the thunk; both the worker and
    // the parent read it correctly.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { frozen, async, await } from "std/async"
import { length } from "std/array"

val data = frozen([1, 2, 3])
val p = async(() => length(data))
print(toString(await(p)))
print(toString(length(data)))
"#);
    assert_eq!(output, vec!["3", "3"]);
}

#[test]
fn test_shared_get_set() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { shared, get, set } from "std/async"

val s = shared([4, 5, 6])
print(toString(get(s)))
set(s, [7, 8, 9])
print(toString(get(s)))
"#);
    assert_eq!(output, vec!["[4, 5, 6]", "[7, 8, 9]"]);
}

#[test]
fn test_shared_withlock_in_place_mutate() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { shared, get, withLock } from "std/async"
import { push, length } from "std/array"

val arr = shared([1, 2, 3])
withLock(arr, a => push(a, 4))
print(toString(length(withLock(arr, a => a))))
print(toString(get(arr)))
"#);
    assert_eq!(output, vec!["4", "[1, 2, 3, 4]"]);
}

#[test]
fn test_shared_escape_returns_copy() {
    // A value returned out of withLock is a COPY: mutating it does not affect the box.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { shared, get, withLock } from "std/async"
import { push } from "std/array"

val arr = shared([1, 2, 3])
val leaked = withLock(arr, a => a)
push(leaked, 999)
print(toString(get(arr)))
"#);
    assert_eq!(output, vec!["[1, 2, 3]"]);
}

#[test]
fn test_shared_concurrent_withlock_no_lost_updates() {
    // N threads each push to a shared array under the write lock → all updates land.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { shared, get, withLock, parallel } from "std/async"
import { push, length } from "std/array"

val box = shared([])
val tasks = parallel([
  () => withLock(box, a => push(a, 1)),
  () => withLock(box, a => push(a, 1)),
  () => withLock(box, a => push(a, 1)),
  () => withLock(box, a => push(a, 1)),
  () => withLock(box, a => push(a, 1)),
  () => withLock(box, a => push(a, 1))
])
print(toString(length(get(box))))
"#);
    assert_eq!(output, vec!["6"]);
}

#[test]
fn test_shared_rejects_non_accessor_op() {
    // ADR-043: Shared<T> is accessor-only. Passing a Shared value to a non-accessor (here
    // `push`, which wants an array/AnyVal) is a compile-time type error — the Shared box never
    // auto-unwraps to its inner type or to AnyVal.
    let err = run_expect_err(r#"import { print } from "std/io"
import { shared } from "std/async"
import { push } from "std/array"

val s = shared([1, 2, 3])
push(s, 7)
print("unreachable")
"#);
    assert!(
        err.contains("Shared"),
        "expected a Shared-related type error, got:\n{err}"
    );
}

#[test]
fn test_shared_get_result_is_usable_inner_type() {
    // The flip side: get(s) yields the inner type, which IS usable with ordinary ops — proving
    // the guard blocks the Shared box itself, not values copied out of it.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { shared, get } from "std/async"
import { push, length } from "std/array"

val s = shared([1, 2, 3])
val snap = get(s)
push(snap, 4)
print(toString(length(snap)))
"#);
    assert_eq!(output, vec!["4"]);
}

#[test]
fn test_shared_payload_type_preserved() {
    // Shared<T> is a properly-typed generic handle: `get` yields the concrete payload `T`, so a
    // Shared<Int32> snapshot is directly usable as an Int32 (no widening to AnyVal). This exercises
    // the box/unbox path for a scalar payload — get(si) must unbox to a real i32 for arithmetic.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { shared, get, set, withLock } from "std/async"

val si = shared(5)
val n: Int32 = get(si)
set(si, 10)
val n2: Int32 = get(si)
val sum: Int32 = n + n2
print(toString(sum))
val r: Int32 = withLock(si, x => x * 2)
print(toString(r))
"#);
    assert_eq!(output, vec!["15", "20"]);
}

#[test]
fn test_shared_string_and_record_payload() {
    // Non-scalar payloads round-trip too: Shared<String> get yields a usable String, and
    // Shared<{record}> get yields a record whose typed field access compiles to a const-slot load.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { shared, get } from "std/async"

val ss = shared("hello")
val str: String = get(ss)
print(str)

type Point = { "x": Int32, "y": Int32 }
val sp = shared({ "x": 1, "y": 2 })
val p = get(sp)
val px: Int32 = p["x"]
print(toString(px))
"#);
    assert_eq!(output, vec!["hello", "1"]);
}

#[test]
fn test_shared_not_assignable_to_inner_value() {
    // The "forgot to get()" catch: a Shared<Int32> handle must NOT be assignable to a bare Int32.
    // The opaque box keeps its payload type but never auto-unwraps — you must read it via get().
    let err = run_expect_err(r#"import { shared } from "std/async"

val s = shared(5)
val n: Int32 = s
"#);
    assert!(
        err.contains("Int32") && err.contains("Shared<Int32>"),
        "expected a Shared<Int32>-vs-Int32 mismatch, got:\n{err}"
    );
}

#[test]
fn test_async_real_parallelism() {
    // Two thunks that each sleep 150ms run on real OS threads should overlap (~150ms wall), not
    // run sequentially (~300ms). Rather than assert against a fixed absolute bound (brittle on
    // slow/oversubscribed CI runners — the old `elapsed < 290` could spuriously fail when the
    // whole machine is loaded), we self-calibrate: measure the SEQUENTIAL cost of the same two
    // sleeps in this same process, then the PARALLEL cost, and require the parallel run to be
    // clearly faster. Both measurements inflate together under load, so the RELATIVE comparison is
    // robust while still proving genuine overlap (if threads didn't overlap, par ≈ seq and the
    // test correctly fails).
    // Retry up to 3 times: on a loaded macOS runner thread startup can stall long enough for one
    // sample to miss the margin (issue #68). A non-overlapping implementation fails every attempt.
    let mut output = Vec::new();
    for _attempt in 0..3 {
        output = run_async_parallelism_probe();
        if output == vec!["3", "PARALLEL"] {
            break;
        }
    }
    assert_eq!(output, vec!["3", "PARALLEL"],
        "two 150ms thunks should overlap (real threads), beating the sequential baseline by a clear margin");
}

#[test]
fn test_async_fault_isolation_div_by_zero() {
    // A runtime fault (division by zero) inside an async thunk must be caught at the thread
    // boundary and surface as an Error value at await — the program continues (spec §24.2.2),
    // it does not abort.
    let output = run(r#"import { print } from "std/io"
import { async, await } from "std/async"

val z = 0
val p = async(() => 42 / z)
val r = await(p)
print(r["type"])
print("continued")
"#);
    assert_eq!(output, vec!["error", "continued"]);
}

#[test]
fn test_async_fault_isolation_oob() {
    // Array out-of-bounds inside a thunk is likewise caught as an Error at await.
    let output = run(r#"import { print } from "std/io"
import { async, await } from "std/async"

val p = async(() =>
  val arr = [1, 2, 3]
  return arr[99]
)
val r = await(p)
print(r["type"])
print("ok")
"#);
    assert_eq!(output, vec!["error", "ok"]);
}

#[test]
fn test_async_fault_flat_conversion_null_element() {
    // lin_array_as_flat faults while converting a Null element into a flat Int32 array. The fault
    // must unwind through the runtime frame (`extern "C-unwind"`) to the async boundary.
    let output = run(r#"import { print } from "std/io"
import { async, await } from "std/async"

val p = async((): Int32 =>
  val src: AnyVal = [1, null, 3]
  val xs: Int32[] = src
  return xs[0]
)
val r = await(p)
print(if r is Error then "caught" else "no")
print("continued")
"#);
    assert_eq!(output, vec!["caught", "continued"]);
}

#[test]
fn test_async_fault_flat_conversion_string_element() {
    let output = run(r#"import { print } from "std/io"
import { async, await } from "std/async"

val p = async((): UInt8 =>
  val src: AnyVal = ["a", "b"]
  val xs: UInt8[] = src
  return xs[0]
)
val r = await(p)
print(r["type"])
print("continued")
"#);
    assert_eq!(output, vec!["error", "continued"]);
}

#[test]
fn test_async_fault_float_into_flat_int_array() {
    let output = run(r#"import { print } from "std/io"
import { async, await } from "std/async"

val p = async((): Int64 =>
  val src: AnyVal = [1.5, 2.5]
  val xs: Int64[] = src
  return xs[0]
)
val r = await(p)
print(if r is Error then "caught" else "no")
print("continued")
"#);
    assert_eq!(output, vec!["caught", "continued"]);
}

#[test]
fn test_async_fault_flat_array_set_wrong_type() {
    // lin_array_set faults storing a String into a flat Int32 array.
    let output = run(r#"import { print } from "std/io"
import { async, await } from "std/async"

val p = async((): Int32 =>
  val bad: AnyVal = "x"
  val xs: Int32[] = [1, 2, 3]
  val a: AnyVal = xs
  a[0] = bad
  return xs[0]
)
val r = await(p)
print(if r is Error then "caught" else "no")
print("continued")
"#);
    assert_eq!(output, vec!["caught", "continued"]);
}

#[test]
fn test_async_fault_flat_small_int_array_oob() {
    // The macro-generated flat accessors (`lin_flat_array_get_u8`, ...) fault on the cold OOB path.
    let output = run(r#"import { print } from "std/io"
import { async, await } from "std/async"

val p = async((): UInt8 =>
  val xs: UInt8[] = [1, 2]
  val i: Int32 = -5
  return xs[i]
)
val r = await(p)
print(if r is Error then "caught" else "no")
print("continued")
"#);
    assert_eq!(output, vec!["caught", "continued"]);
}

#[test]
fn test_async_string_capture_transferred() {
    // A captured String val must be deep-copied across the thread boundary and usable there.
    let output = run(r#"import { print } from "std/io"
import { async, await } from "std/async"

val name = "world"
val p = async(() => "hello ${name}")
print(await(p))
"#);
    assert_eq!(output, vec!["hello world"]);
}

#[test]
fn test_pool_async_parallel() {
    // 4 tasks of 100ms on a 4-worker pool overlap → ~100ms wall-clock, not 400ms.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { await, threadPool, poolAsync } from "std/async"
import { sleep, now } from "std/time"

val unwrap = (r: Int32 | Error): Int32 =>
  return match r
    is Error => 0
    else => r
val pool = threadPool(4)
val start = now()
val p1 = pool.poolAsync(() =>
  sleep(100)
  return 1
)
val p2 = pool.poolAsync(() =>
  sleep(100)
  return 2
)
val p3 = pool.poolAsync(() =>
  sleep(100)
  return 3
)
val p4 = pool.poolAsync(() =>
  sleep(100)
  return 4
)
val sum = unwrap(await(p1)) + unwrap(await(p2)) + unwrap(await(p3)) + unwrap(await(p4))
val elapsed = now() - start
print(toString(sum))
if elapsed < 300 then print("PARALLEL") else print("SLOW")
"#);
    assert_eq!(output, vec!["10", "PARALLEL"]);
}

#[test]
fn test_pool_async_fault_isolation() {
    let output = run(r#"import { print } from "std/io"
import { await, threadPool, poolAsync } from "std/async"

val pool = threadPool(2)
val z = 0
val p = pool.poolAsync(() => 1 / z)
val r = await(p)
print(r["type"])
"#);
    assert_eq!(output, vec!["error"]);
}

#[test]
fn test_async_captured_function_param_correct_result() {
    // Companion to the timeout regression: when NOT timed out, the worker that runs a thunk
    // capturing a function-valued parameter must produce the CORRECT result — proving the
    // recursive closure deep-copy (including a closure that itself captures heap data) is sound,
    // not just that it spawns. `makeAdder(n)` returns a closure capturing the scalar `n`.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"

val makeAdder = (n: Int32): () => Int32 => () => n + 100

val viaParam = (runner: () => Int32): AnyVal =>
  val p = async(() => runner())
  return await(p)

print(toString(viaParam(makeAdder(5))))
print(toString(viaParam(makeAdder(42))))
"#);
    assert_eq!(output, vec!["105", "142"]);
}

#[test]
fn test_parallel_preserves_order_with_sleep() {
    // Tasks finish in reverse order of submission, but results must stay in submission order.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { parallel } from "std/async"
import { sleep } from "std/time"

val rs = parallel([
  () =>
    sleep(120)
    return 1,
  () =>
    sleep(60)
    return 2,
  () =>
    sleep(10)
    return 3
])
print(toString(rs))
"#);
    assert_eq!(output, vec!["[1, 2, 3]"]);
}

#[test]
fn test_async_captures_function_value_runs() {
    // A thunk capturing a function value is deep-copied (the captured closure is recursively
    // cloned, transfer.rs::clone_closure) and run on a real worker thread; the result is correct.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"

val double = (x: Int32): Int32 => x * 2
val p = async(() => double(21))
print(toString(await(p)))
"#);
    assert_eq!(output, vec!["42"]);
}

// Stage 8 (streams): `.promise()` drives a pipeline on a WORKER thread; two run concurrently and
// are awaited. Real cross-thread move (the stream is moved onto each worker). Verifies both
// outputs are correct (the workers ran the pipelines and closed their fds).
#[test]
fn test_stream_promise_concurrent() {
    let dir = std::env::temp_dir();
    let in1 = dir.join(format!("lin_ctest_pc_in1_{}.txt", std::process::id()));
    let in2 = dir.join(format!("lin_ctest_pc_in2_{}.txt", std::process::id()));
    let out1 = dir.join(format!("lin_ctest_pc_out1_{}.txt", std::process::id()));
    let out2 = dir.join(format!("lin_ctest_pc_out2_{}.txt", std::process::id()));
    for p in [&in1, &in2, &out1, &out2] { let _ = fs::remove_file(p); }
    fs::write(&in1, "a\nb").unwrap();
    fs::write(&in2, "c\nd").unwrap();
    // Drive both stream pipelines concurrently with the real `parallel([...])` primitive (each
    // `.promise()` is an already-spawned worker that moved its stream across the thread boundary;
    // `parallel` awaits both, preserving order). Exercises the parallel-over-promises path fixed
    // on master alongside the cross-thread stream move.
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, lines, writeLines, promise }} from "std/stream"
import {{ parallel }} from "std/async"
import {{ readFile }} from "std/fs"

val p1 = readStream("{i1}").lines().writeLines("{o1}").promise()
val p2 = readStream("{i2}").lines().writeLines("{o2}").promise()
val results = parallel([p1, p2])
print(readFile("{o1}"))
print(readFile("{o2}"))
"#, i1 = in1.display(), i2 = in2.display(), o1 = out1.display(), o2 = out2.display()));
    for p in [&in1, &in2, &out1, &out2] { let _ = fs::remove_file(p); }
    assert_eq!(output, vec!["a", "b", "c", "d"]);
}

// Stage 8 (streams): a fault inside a transform on a `.promise()` worker is caught at the async
// boundary and surfaces as an `Error` at `await` (ADR-030 / §32.2.2), NOT a crash.
#[test]
fn test_stream_promise_fault_isolation() {
    let tmp = std::env::temp_dir().join(format!("lin_ctest_pf_{}.txt", std::process::id()));
    let out = std::env::temp_dir().join(format!("lin_ctest_pfo_{}.txt", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let _ = fs::remove_file(&out);
    fs::write(&tmp, "a\nb\nc").unwrap();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, lines, writeLines, promise }} from "std/stream"
import {{ map }} from "std/iter"
import {{ await }} from "std/async"

val boom = (line: AnyVal): AnyVal =>
  val arr = [1, 2]
  return arr[100]

val p = readStream("{inp}").lines().map(boom).writeLines("{outp}").promise()
val r = await(p)
val status = match r
  is Error => "caught error"
  else => "ok"
print(status)
"#, inp = tmp.display(), outp = out.display()));
    let _ = fs::remove_file(&tmp);
    let _ = fs::remove_file(&out);
    assert_eq!(output, vec!["caught error"]);
}

// ai_worker.lin: same real-SDL main-thread loop PLUS an `async` PURE worker. Each frame deep-copies
// a plain World snapshot into the thunk and deep-copies the planned {x,y} back — no SDL handle or
// var crosses the boundary. Deterministic: the agent steps one cell/axis toward the goal each frame
// (capped at the goal), so over 60 frames from (0,0) it reaches the goal (18,11). The agent's final
// pixel is read back and asserted to be its fill colour (0,200,120).
#[test]
fn test_sdl_ai_worker_headless() {
    let ws = workspace_root();
    let lin_bin = lin_bin();
    if !lin_bin.exists() {
        eprintln!("SKIP: lin binary not built; run `cargo build -p lin` first");
        return;
    }
    // Linux-only: committed libSDL3 is a Linux ELF (see test_sdl_bounce_headless). The rpath
    // mechanism is covered cross-platform by test_ffi_vendored_shared_lib_relocatable.
    if !cfg!(target_os = "linux") {
        eprintln!("SKIP: committed libSDL3 is a Linux ELF; SDL demo tests run on Linux only");
        return;
    }
    if !ws.join("examples/sdl/libs/libSDL3.so").exists() {
        eprintln!("SKIP: examples/sdl/libs/libSDL3.so not present");
        return;
    }
    let stdout = run_sdl_demo(&ws, &lin_bin, "examples/sdl/ai_worker.lin", "sdl_ai_worker_test");
    assert!(stdout.contains("window handle non-null: true"), "got: {}", stdout);
    assert!(stdout.contains("frames drawn: 60"), "got: {}", stdout);
    assert!(stdout.contains("final agent: 18,11"), "got: {}", stdout);
    assert!(stdout.contains("pixel[148,92] = 0,200,120"), "got: {}", stdout);
    assert!(stdout.contains("rendered pixel matches fill: true"), "got: {}", stdout);
    assert!(stdout.contains("done"), "got: {}", stdout);
}

// Cross-platform proof that the vendored-shared-library rpath mechanism is RELOCATABLE on whatever
// OS this test runs on (ubuntu-22.04 and macos-latest in CI). Unlike the SDL tests, this builds its
// OWN tiny shared library from C source at test time — so there is no committed platform binary, and
// the SAME test exercises the Linux ($ORIGIN) and macOS (@loader_path + @rpath install_name) paths.
//
// The build binary lives in a SUBDIR (build/) distinct from the lib dir (libs/) so the emitted rpath
// is a NON-EMPTY relative token (e.g. `$ORIGIN/../libs` or `@loader_path/../libs`). We then relocate
// the binary + lib to a fresh tree PRESERVING that relative layout (binary at reloc/build/prog, lib
// at reloc/libs/...) and run the relocated binary from an unrelated cwd with the library search-path
// env stripped — so the only way the lib resolves is the baked-in relative rpath.
#[test]
fn test_ffi_vendored_shared_lib_relocatable() {
    let lin_bin = lin_bin();
    if !lin_bin.exists() {
        eprintln!("SKIP: lin binary not built; run `cargo build -p lin` first");
        return;
    }

    // Platform specifics.
    let is_macos = cfg!(target_os = "macos");
    let ext = if is_macos { "dylib" } else { "so" };

    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let tmp = std::env::temp_dir().join(format!("lin_relo_{}", id));
    let _ = fs::remove_dir_all(&tmp);
    let libs_dir = tmp.join("libs");
    let build_dir = tmp.join("build");
    fs::create_dir_all(&libs_dir).unwrap();
    fs::create_dir_all(&build_dir).unwrap();

    // 1. Write + compile the tiny shared library into <tmp>/libs/librelo.<ext>.
    let src_c = tmp.join("mylib.c");
    fs::write(
        &src_c,
        "#include <stdint.h>\nint32_t lin_relo_add(int32_t a, int32_t b){ return a + b; }\n",
    )
    .unwrap();
    let lib_path = libs_dir.join(format!("librelo.{}", ext));
    let cc_args: Vec<String> = if is_macos {
        // -install_name @rpath/<leaf> makes the executable's reference to the dylib `@rpath/...`,
        // so the @loader_path rpath is consulted (we control this dylib).
        vec![
            "-dynamiclib".into(),
            "-install_name".into(),
            "@rpath/librelo.dylib".into(),
            "-o".into(),
            lib_path.display().to_string(),
            src_c.display().to_string(),
        ]
    } else {
        vec![
            "-shared".into(),
            "-fPIC".into(),
            "-o".into(),
            lib_path.display().to_string(),
            src_c.display().to_string(),
        ]
    };
    let cc_status = Command::new("cc").args(&cc_args).status();
    if cc_status.map(|s| !s.success()).unwrap_or(true) {
        eprintln!("SKIP: failed to compile relocatable shared library (cc unavailable?)");
        let _ = fs::remove_dir_all(&tmp);
        return;
    }

    // 2. Write the Lin program. The foreign-library path is resolved relative to the `lin build`
    //    process CWD, which we set to <tmp> below — so "libs/librelo.<ext>" points at the lib we
    //    just built. (Both the .lin file and the libs dir live under <tmp>.)
    let prog_lin = tmp.join("prog.lin");
    fs::write(
        &prog_lin,
        format!(
            r#"import foreign "libs/librelo.{ext}"
  val lin_relo_add: (Int32, Int32) => Int32

import {{ print }} from "std/io"
import {{ toString }} from "std/string"

print("relo: ${{toString(lin_relo_add(40, 2))}}")
"#,
            ext = ext
        ),
    )
    .unwrap();

    // 3. Build into <tmp>/build/prog so the binary dir (build/) differs from the lib dir (libs/),
    //    forcing a non-empty relative rpath like `<token>/../libs`.
    let built_bin = build_dir.join("prog");
    let compile_out = Command::new(&lin_bin)
        .args(["build", prog_lin.to_str().unwrap(), "-o", built_bin.to_str().unwrap()])
        // Resolve the foreign-library import path (libs/librelo.<ext>) relative to <tmp>.
        .current_dir(&tmp)
        .output()
        .expect("failed to run lin build");
    assert!(
        compile_out.status.success(),
        "lin build failed: {}",
        String::from_utf8_lossy(&compile_out.stderr)
    );

    // 4. RELOCATION: copy the built binary + libs dir into a FRESH tree, preserving the SAME
    //    relative layout the rpath encodes (binary at reloc/build/prog, lib at reloc/libs/...).
    let reloc = tmp.join("reloc");
    let reloc_build = reloc.join("build");
    let reloc_libs = reloc.join("libs");
    fs::create_dir_all(&reloc_build).unwrap();
    fs::create_dir_all(&reloc_libs).unwrap();
    let reloc_bin = reloc_build.join("prog");
    fs::copy(&built_bin, &reloc_bin).unwrap();
    fs::copy(&lib_path, reloc_libs.join(format!("librelo.{}", ext))).unwrap();
    // Preserve the executable bit on the copied binary.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&reloc_bin).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&reloc_bin, perms).unwrap();
    }

    // 5. Run the relocated binary from an UNRELATED cwd with the lib search-path env stripped, so
    //    the only resolution path is the baked-in relative rpath.
    let mut run_cmd = Command::new(&reloc_bin);
    run_cmd.current_dir(std::env::temp_dir());
    // Strip the platform's lib search-path env. On macOS DYLD_* vars are generally not inherited
    // into a spawned child and are SIP-stripped; remove DYLD_LIBRARY_PATH for good measure anyway.
    run_cmd.env_remove("LD_LIBRARY_PATH");
    run_cmd.env_remove("DYLD_LIBRARY_PATH");
    // We just `fs::copy`'d `reloc_bin` and immediately exec it. Under the full parallel suite (600+
    // concurrent `lin build` fork/exec cycles), another forked child can still transiently hold a
    // write fd to the freshly-copied executable, so `execve` returns ETXTBSY ("text file busy") —
    // an intermittent "failed to run relocated binary" panic unrelated to what this test actually
    // checks (relative-rpath relocation). Retry a few times on that specific spawn error.
    let run_out = {
        let mut attempt = 0;
        loop {
            match run_cmd.output() {
                Ok(out) => break out,
                // ETXTBSY (errno 26): the copied binary is still open for write elsewhere. Transient.
                Err(e) if e.raw_os_error() == Some(26) && attempt < 10 => {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => panic!("failed to run relocated binary: {e}"),
            }
        }
    };
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    let stderr = String::from_utf8_lossy(&run_out.stderr);
    assert!(
        run_out.status.success(),
        "relocated binary failed (relative rpath did not resolve the vendored lib): status={} stdout={} stderr={}",
        run_out.status, stdout, stderr
    );
    assert!(
        stdout.contains("relo: 42"),
        "expected 'relo: 42', got stdout={} stderr={}",
        stdout, stderr
    );

    let _ = fs::remove_dir_all(&tmp);
}

// ===========================================================================
// std/process — subprocesses, and std/tty — raw terminal (Milestone 21, Layer 3)
//
// std/process is deterministic: we spawn a real `sh -c` process (streaming) and
// run small `printf`/`sh` commands to completion (batch). std/tty cannot be
// exercised under the test harness (stdin is a pipe, not a TTY); we only assert
// that rawMode on a non-TTY returns an Error object gracefully (no panic / crash).
// ===========================================================================

#[test]
fn test_process_spawn_read_wait() {
    // Spawn `sh -c 'printf hello'`, read its stdout into a buffer, assert the
    // bytes, then wait for exit code 0. `sh -c` is the most portable spawn.
    let out = run(r#"import { spawn, readStdout, wait } from "std/process"
import { print } from "std/io"
import { toString } from "std/string"

val h = spawn("sh", ["-c", "printf hello"])
print("spawned: ${toString(!(h is Error))}")
if h is Error then
  print("(spawn failed)")
else
  val buf: UInt8[] = [0, 0, 0, 0, 0, 0, 0, 0]
  val n = readStdout(h, buf)
  print("n: ${toString(n)}")
  print("b0: ${toString(buf[0])}")
  print("b1: ${toString(buf[1])}")
  print("b2: ${toString(buf[2])}")
  print("b3: ${toString(buf[3])}")
  print("b4: ${toString(buf[4])}")

  val code = wait(h)
  print("code: ${toString(code)}")
"#);
    assert_eq!(
        out,
        vec![
            "spawned: true",
            "n: 5",
            "b0: 104", // 'h'
            "b1: 101", // 'e'
            "b2: 108", // 'l'
            "b3: 108", // 'l'
            "b4: 111", // 'o'
            "code: 0",
        ]
    );
}

#[test]
fn test_tco_loop_union_param_thread_no_leak_or_uaf() {
    // The "scanRouteAt" shape (TCO Leak B regression): a `T | Null` union (a record) threaded
    // through a TAIL-RECURSIVE param fed by `arr[i]`. The loop's final `cur` box was never
    // released (it leaked ~112B/call), and a naive loop-exit release double-freed either the
    // borrowed pass-through `arr` param or a buffer permuted between slots (the merge-sort
    // ping-pong). This asserts the CORRECT result; the ASan CI leg verifies the
    // no-leak / no-double-free guarantees.
    let out = run(r#"import { print } from "std/io"
import { push } from "std/array"
type T = { "a": Int32, "b": Int32 }
val scan = (arr: AnyVal, j: Int32, n: Int32, cur: T | Null): Int32 =>
  return if j >= n then
    match cur
      is T => cur["a"]
      else => -1
  else
    // ADR-009: an `AnyVal` element is narrowed to the record before it is bound to a `T` slot.
    val e = arr[j]
    match e
      is T =>
        val nx: T = e
        scan(arr, j + 1, n, nx)
      else => -2
val once = (i: Int32): Int32 =>
  var arr: AnyVal = []
  push(arr, { "a": i, "b": 0 })
  return scan(arr, 0, 1, null)
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc
  else loop(i + 1, n, acc + once(i))
print(loop(0, 100, 0))
"#);
    // sum(0..99) = 4950
    assert_eq!(out, vec!["4950"]);

    // A TCO loop that PERMUTES borrowed array params between slots (the merge-sort ping-pong
    // distilled): the loop-exit release must NOT free a buffer swapped in from another entry
    // slot. `sort` over a record array exercises exactly this internally.
    let out = run(r#"import { print } from "std/io"
import { push, sort, length } from "std/array"
type R = { "k": Int32 }
val once = (i: Int32): Int32 =>
  var rs: R[] = []
  push(rs, { "k": i })
  push(rs, { "k": 0 })
  val s: R[] = sort(rs, (x, y) => x["k"] - y["k"])
  return s[length(s) - 1]["k"]
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc
  else loop(i + 1, n, acc + once(i))
print(loop(0, 100, 0))
"#);
    assert_eq!(out, vec!["4950"]);
}

#[test]
fn test_stream_affine_promise_then_reuse_rejected() {
    // HOLE #2 (the worst — cross-thread UAF): `promise` MOVES the whole pipeline onto a worker
    // thread (the worker is its sole owner); a later `collect` on the parent is a cross-thread
    // use-after-move. `promise` was absent from the old allowlist.
    let src = r#"import { stdinStream } from "std/io"
import { lines, writeStream, promise, collect } from "std/stream"
val s0: Stream = stdinStream()
val s: Stream = s0.lines().writeStream("out.txt")
val pr: AnyVal = s.promise()
val c: AnyVal = s.collect()
"#;
    let (ok, out) = check_source(src);
    assert!(!ok, "promise-then-reuse must be rejected:\n{}", out);
    assert!(
        out.contains("used after it was consumed"),
        "rejection should be the affine use-after-move error:\n{}",
        out
    );
}

#[cfg(unix)]
#[test]
fn test_crashed_test_binary_reports_signal_and_test_name() {
    let fixture = write_test_fixture(
        r#"import { expect, toBe, test, suite, run } from "std/test"
import { shell } from "std/process"

val s = suite("crash", [
  test("fine", () =>
    [expect(1).toBe(1)]
  ),
  test("killed", () =>
    val r = shell("kill -KILL $PPID; sleep 5")
    return [expect(1).toBe(1)]
  )
])

run(s)
"#,
    );
    let ws = workspace_root();
    let out = lin_cmd()
        .args(["test", fixture.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin test - run `cargo build -p lin` first");
    let _ = fs::remove_file(&fixture);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("crashed: killed (signal 9) during test \"killed\""),
        "expected a crash report naming the signal and test; got:\n{}",
        stderr
    );
}

#[test]
fn test_sealed_transferred_across_async_boundary() {
    // A sealed scalar record captured into an `async` thunk crosses the share-nothing thread
    // boundary by a deep byte-copy (CAP_SEALED) and rematerializes on the worker. ASan/TSan-gated
    // in CI; functional check here.
    let out = run(r#"
import { print } from "std/io"
import { async, await } from "std/async"
type Point = { "x": Int32, "y": Int32 }
val go = (): String =>
  val p: Point = { "x": 5, "y": 6 }
  val job = async(() => p["x"] + p["y"])
  return "${await(job)}"
print(go())
"#);
    assert_eq!(out, vec!["11"]);
}

#[test]
fn test_sealed_heap_transferred_across_async() {
    // A sealed-with-String record captured into an async thunk crosses the share-nothing thread
    // boundary: clone_sealed deep-copies the String field per the descriptor, release frees it.
    let out = run(r#"
import { print } from "std/io"
import { async, await } from "std/async"
type Msg = { "n": Int32, "text": String }
val go = (): String | Error =>
  val m: Msg = { "n": 3, "text": "hello" }
  val t = async((): String => "${m["n"]}:${m["text"]}")
  return await(t)
print(go())
"#);
    assert_eq!(out, vec!["3:hello"]);
}

// A projected binding `val x = obj[k]` is a SHARED REFERENCE to the stored value, not a snapshot:
// mutating through it (push) updates what's stored in the container — and this is CONSISTENT with
// passing the projection to a function (Lin is call-by-sharing, so `f(obj[k])` mutating its param
// also updates the container). The UAF fix (projection materializes a stable owned box via
// lin_tagged_clone, a SHALLOW copy retaining the same underlying array) preserves these
// shared-reference semantics. This locks that in: fn-call and projection paths must agree, and a
// container-grow between projection and mutation must stay safe.
#[test]
fn test_projection_shared_reference_consistent_with_fn_call() {
    let src = r#"
import { print } from "std/io"
import { push, length } from "std/array"

val mutate = (a: AnyVal): Null =>
  push(a, 99)

val main = () =>
  var o1 = { "a": [1, 2] }
  mutate(o1["a"])
  print("fn=${length(o1["a"])}")

  var o2 = { "a": [1, 2] }
  val x = o2["a"]
  push(x, 99)
  print("proj=${length(o2["a"])}")

  var o3: { String: Int32[] } = { "a": [1, 2] }
  val y = o3["a"] ?? []
  o3["b"] = [0]
  o3["c"] = [0]
  o3["d"] = [0]
  push(y, 99)
  print("grow=${length(y)}/${length(o3["a"] ?? [])}")

main()
"#;
    let out = run(src);
    // Both paths mutate the shared array (length 3); the grow case stays safe and still shared.
    assert_eq!(out, vec!["fn=3".to_string(), "proj=3".to_string(), "grow=3/3".to_string()]);
}

// Regression (RAPTOR `routeScanner.scanBack` per-scan leak, ~227 MB/scan → ~6 MB/scan): a
// TAIL-RECURSIVE function that allocates fresh owned temps each iteration (the projections
// `scanner["tripsByRoute"][routeId]`, `routeTrips[i]`, the route-id string literal) and threads
// `found: AnyVal` set to either a BORROWED projection (`arr[i]`) or the passed-through param. The
// body-scope-exit releases for those per-iteration temps landed in the unreachable `tco_post`
// continuation block (the back-edge means scope exit is never reached) and leaked every iteration.
// The array-index projection ALSO leaked: codegen's `lin_array_get_tagged` returns a FRESH +1 box,
// but the IR cloned it again as if borrowed, leaking the original box once per scanned element.
// Both are fixed in lin-ir lowering (release body-owned temps on the live block before the
// TailCall; register the fresh array-index box owned directly instead of re-cloning). ASan is the
// leak guard (CI asan job); this test pins CORRECTNESS — the threaded borrowed projection is
// returned right, and the durable source array (whose elements the projection borrows) SURVIVES the
// scan intact (no double-free of `tripsByRoute[routeId][i]`).
#[test]
fn test_tail_recursive_borrowed_projection_threading_durable_source_survives() {
    let src = r#"
import { print } from "std/io"
import { length } from "std/array"

// runsOn-style conditional choosing a borrowed projection (`trip`) or the passed-through param.
val scanBack = (scanner: AnyVal, routeId: String, stopIndex: Int32, time: AnyVal, i: Int32, found: AnyVal): AnyVal =>
  return if i < 0 then
    found
  else
    val routeTrips = scanner["tripsByRoute"][routeId]
    val trip = routeTrips[i]
    val stopTime = trip["stopTimes"][stopIndex]
    if stopTime["departureTime"] < time then
      found
    else
      val newFound = if trip["ok"] > 0 then trip else found
      // stateful memo write under the documented condition (an object-set into a durable map)
      if newFound == null || newFound["id"] == trip["id"] then
        scanner["scanPos"][routeId] = i
      scanBack(scanner, routeId, stopIndex, time, i - 1, newFound)

val makeScanner = (): AnyVal =>
  return {
    "tripsByRoute": {
      "R1": [
        { "id": 10, "ok": 1, "stopTimes": [ { "departureTime": 100 } ] },
        { "id": 20, "ok": 0, "stopTimes": [ { "departureTime": 110 } ] },
        { "id": 30, "ok": 1, "stopTimes": [ { "departureTime": 120 } ] }
      ]
    },
    "scanPos": {}
  }

// Drive the scan many times (the leak was per-iteration; the loop is itself tail recursive so it
// exercises the same body-scope-release path for its own discarded result).
val loop = (scanner: AnyVal, n: Int32, acc: Int32): Int32 =>
  return if n <= 0 then acc
  else
    val r = scanBack(scanner, "R1", 0, 50, 2, null)
    loop(scanner, n - 1, acc + r["id"])

val main = (): Null =>
  val scanner = makeScanner()
  // departureTime (100..) is never < time (50), so every trip is scanned: found = first ok trip
  // walking backward from i=2 → id 30 then 10 → ends at 10.
  val total = loop(scanner, 1000, 0)
  print("found=${total}")
  // The durable source array's elements (borrowed by the projection) must survive intact.
  val trips = scanner["tripsByRoute"]["R1"]
  print("durable len=${length(trips)} first=${trips[0]["id"]} last=${trips[2]["id"]}")

main()
"#;
    let out = run(src);
    assert_eq!(
        out,
        vec![
            "found=10000".to_string(),
            "durable len=3 first=10 last=30".to_string(),
        ]
    );
}

// Regression test for Finding 2: async thunk capturing a TarEntry must be a compile-time error.
// A TarEntry shares the archive cursor and cannot cross a thread boundary.
#[test]
fn test_async_captures_tar_entry_is_compile_error() {
    let tar = workspace_root().join("stdlib/fixtures/sample.tar");
    let tar_path = tar.to_str().unwrap();
    let err = run_expect_err(&format!(
        r#"import {{ print }} from "std/io"
import {{ readStream }} from "std/stream"
import {{ entries, header }} from "std/archive"
import {{ find }} from "std/iter"
import {{ async, await }} from "std/async"

val found = readStream("{tar_path}")
  .entries()
  .find(e => e.header()["name"] == "bravo.txt")

match found
  is Null => print("none")
  is Error => print("err")
  else =>
    val t: TarEntry = found
    val p = async(() => t.header()["name"])
    match await(p)
      is Error => print("err")
      else => print(await(p))
"#
    ));
    assert!(
        err.contains("non-transferable"),
        "expected 'non-transferable' in compile error, got:\n{err}"
    );
}

/// `parallel` with thunks compiles and runs (regression: must still accept thunk arrays).
#[test]
fn test_parallel_thunks_regression_after_anyval_fix() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { parallel } from "std/async"

val results = parallel([() => 10, () => 20, () => 30])
print(toString(results))
"#);
    assert_eq!(output, vec!["[10, 20, 30]"]);
}

/// `worker` with typed handler compiles and runs (stdlib/async.lin signature fix).
#[test]
fn test_worker_typed_handler_regression() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close } from "std/async"

val w = worker((msg: String): String => msg, () => null)
val reply = request(w, "hello")
close(w)
print(toString(reply))
"#);
    assert_eq!(output, vec!["hello"]);
}

#[test]
fn test_sum_nullable_child_slots_functions_closures_async() {
    // Issue #87 stage 2 (PERFORMANCE.md § Nullable sum children): `Ex | Null` variant children are inline nullable `*SumNode` slots.
    // Children built by functions and literals (null and non-null, depth >= 3), match + child reads,
    // plain and tail-recursive walks, `==`, toString, closure capture, `async` (deep copy of a tree
    // with null slots), a match arm rebuilding a node from its own children, `map`, a `{ String: Ex | Null }`
    // map, and an AnyVal / `fromJson` round trip.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"
import { map } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex | Null }
type Add = { "k": "add", "l": Ex | Null, "r": Ex | Null }
type Ex = Num | Neg | Add
val ev = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
  else => 0
val leftDepth = (e: Ex | Null, acc: Int32): Int32 => match e
  is Add => leftDepth(e["l"], acc + 1)
  is Neg => leftDepth(e["x"], acc + 1)
  else => acc
val num = (v: Int32): Ex => { "k": "num", "v": v }
val add = (l: Ex | Null, r: Ex | Null): Ex => { "k": "add", "l": l, "r": r }
val neg = (x: Ex | Null): Ex => { "k": "neg", "x": x }
val t = add(neg(add(num(1), null)), add(num(2), add(null, num(3))))
print(t)
print(ev(t))
print(leftDepth(t, 0))
print(toString(neg(null)))
val lit: Ex = { "k": "neg", "x": { "k": "add", "l": { "k": "neg", "x": null }, "r": { "k": "num", "v": 7 } } }
print(ev(lit))
print(lit == neg(add(neg(null), num(7))))
print(lit == neg(null))
val kids = (e: Ex): Int32 => match e
  is Add =>
    val l = e["l"]
    val r = e["r"]
    (if l == null then 0 else 1) + (if r == null then 0 else 1)
  is Neg => if e["x"] == null then 0 else 1
  else => 0
print(kids(t))
print(kids(add(null, null)))
print(kids(neg(null)))
val f = () => ev(t) + ev(lit)
print(f())
val spawnEv = (e: Ex) => async(() => ev(e))
val p = spawnEv(t)
print(await(p))
val q = spawnEv(neg(t))
print(await(q))
val swap = (e: Ex): Ex => match e
  is Add => { "k": "add", "l": e["r"], "r": e["l"] }
  else => e
print(swap(add(num(1), null)))
print([t, lit].map(x => ev(x)))
var byName: { String: Ex | Null } = {}
byName["t"] = t
byName["n"] = null
print(ev(byName["t"]))
print(byName["n"])
val a: AnyVal = lit
print(a)
val back = Ex.fromJson(a)
match back
  is Error => print("error")
  else => print(ev(back))
"#);
    assert_eq!(
        output,
        vec![
            r#"{"k": "add", "l": {"k": "neg", "x": {"k": "add", "l": {"k": "num", "v": 1}, "r": null}}, "r": {"k": "add", "l": {"k": "num", "v": 2}, "r": {"k": "add", "l": null, "r": {"k": "num", "v": 3}}}}"#,
            r#"4"#,
            r#"3"#,
            r#"{"k": "neg", "x": null}"#,
            r#"-7"#,
            r#"true"#,
            r#"false"#,
            r#"2"#,
            r#"0"#,
            r#"0"#,
            r#"-3"#,
            r#"4"#,
            r#"-4"#,
            r#"{"k": "add", "l": null, "r": {"k": "num", "v": 1}}"#,
            r#"[4, -7]"#,
            r#"4"#,
            r#"null"#,
            r#"{"k": "neg", "x": {"k": "add", "l": {"k": "neg", "x": null}, "r": {"k": "num", "v": 7}}}"#,
            r#"-7"#,
        ]
    );
}

#[test]
fn test_nullable_sumnode_async_capture_deep_copies() {
    // #162 review: an `async` thunk capturing an `S | Null` (or an `S`) DEEP-copies the node to the
    // worker (`CAP_SUMNODE` → `clone_sumnode`) instead of sharing its non-atomic refcount; and
    // `clone_sumnode` now copies the inline tag (every clone read back as variant 0).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { async, await } from "std/async"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
val evN = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - evN(e["x"])
  is Add => evN(e["l"]) + evN(e["r"])
  else => 0
val ev = (e: Ex): Int32 => evN(e)
val run = (e: Ex | Null, t: Ex) =>
  val p = async(() => evN(e))
  print(await(p))
  val q = async(() => ev(t))
  print(await(q))
val t: Ex = { "k": "add", "l": { "k": "num", "v": 3 }, "r": { "k": "neg", "x": { "k": "num", "v": 1 } } }
run(t, t)
run(null, t)
"#);
    assert_eq!(output, vec!["2", "2", "0", "2"]);
}

#[test]
fn test_array_of_shared_does_not_leak() {
    // Issue #232: array release ignored TAG_SHARED/TAG_STREAM elements, leaking each element's box
    // (and the SharedBox). Build/drop arrays of `Shared` in a loop under a memory cap.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { shared } from "std/async"
import { for, range } from "std/iter"
import { length } from "std/array"
var total = 0
range(0, 2000000).for(i =>
  val xs = [shared(i), shared(2)]
  total = total + xs.length()
)
print(total)
"#);
    assert_eq!(output, vec!["4000000"]);
}

#[test]
fn test_scalar_nullable_map_reads_are_cse_shared() {
    // Perf guard (2026-12-02 audit): repeated `{String: Int32}` reads (`Int32 | Null`) must still be
    // CSE'd; #171 once stopped sharing them (22 vs 6 `lin_map_get` calls in cse_field_reads).
    let ir = build_ir(r#"import { print } from "std/io"
import { toString } from "std/string"
val m: { String: Int32 } = { "a": 1, "b": 2 }
val x1 = m["a"]
val x2 = m["a"]
val x3 = m["a"]
val x4 = m["a"]
print(toString((x1 ?? 0) + (x2 ?? 0) + (x3 ?? 0) + (x4 ?? 0)))
"#);
    assert!(ir.matches("@lin_map_get_into(").count() < 5, "scalar-nullable map reads were not CSE'd:\n{}", ir);
}

#[test]
fn test_array_allocate_record_array_fault_in_async_is_error() {
    let src = r#"import { print } from "std/io"
import { arrayAllocate, set } from "std/array"
import { async, await } from "std/async"
type P = { "a": Int64 }
val p = async(() =>
  val buf = arrayAllocate(4)
  set(buf, 0, { "a": 1 })
  set(buf, 1, { "a": 2 })
  val xs: P[] = buf
  return xs[0]["a"]
)
val r = await(p)
print(r is Error)
"#;
    if let Some(output) = run_asan_case(src, true, false) {
        assert_eq!(output, vec!["true"]);
    }
    let output = run_rc_strict(src);
    assert_eq!(output, vec!["true"]);
}

#[test]
fn test_nullable_record_map_store_and_async_issue_192() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { async, await } from "std/async"
type P = { "x": Int32 }
val mk = (i: Int32): P | Null => if i % 3 == 0 then null else { "x": i }
var m: { String: P | Null } = {}
m["a"] = mk(1)
m["z"] = mk(3)
print(m)
print(m["a"])
print(m["z"])
val m2: { String: P | Null } = { "a": mk(1), "b": mk(3) }
print(m2)
print(await(async(() => mk(2))))
print(await(async(() => mk(3))))
"#);
    assert_eq!(output, vec![
        r#"{"a": {"x": 1}, "z": null}"#,
        r#"{"x": 1}"#,
        "null",
        r#"{"a": {"x": 1}, "b": null}"#,
        r#"{"x": 2}"#,
        "null",
    ]);
}

/// A field write into a frozen sum element faults instead of mutating shared memory (#591).
#[test]
fn test_write_to_a_frozen_sum_element_faults() {
    let err = run_expecting_fault(r##"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { frozen } from "std/async"
type C = { "k": "c", "r": Int32 }
type R = { "k": "r", "w": Int32 }
type S = C | R
val xs: S[] = []
push(xs, { "k": "c", "r": 1 })
val f = frozen(xs)
val write = (v: AnyVal, go: Boolean): Null => if go then v[0]["r"] = 5
print("before")
write(f, true)
print("after")
"##);
    assert!(err.contains("frozen value"), "unexpected fault: {err}");
}

/// A dynamic field write into a frozen record faults (#591).
#[test]
fn test_write_to_a_frozen_record_faults() {
    let err = run_expecting_fault(r##"import { print } from "std/io"
import { frozen } from "std/async"
type P = { "x": Int32, "y": Int32 }
val p = frozen({ "x": 1, "y": 2 })
val write = (v: AnyVal, go: Boolean): Null => if go then v["x"] = 5
write(p, true)
print("after")
"##);
    assert!(err.contains("frozen value"), "unexpected fault: {err}");
}

#[test]
fn test_frozen_sum_releases_node_once() {
    // Issue #224 (3): `frozen(sum)` passed the raw `*SumNode` to `lin_freeze` as a box and returned it as
    // a second owner, so the node was released twice (heap-use-after-free under ASan).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { frozen } from "std/async"
type A = { "k": "a", "n": Int32 }
type B = { "k": "b", "l": E | Null, "n": Int32 }
type E = A | B
val x: E = { "k": "b", "l": { "k": "a", "n": 1 }, "n": 2 }
val f = frozen(x)
print(f)
match f
  is B => print(f["n"])
  else => print("a")
"#);
    assert_eq!(output, vec![r#"{"k": "b", "l": {"k": "a", "n": 1}, "n": 2}"#, "2"]);
}

// ADR-041 (#170): promises are refcounted. Each loop iteration returns a ~16 KB result through the
// promise, so a promise (or its result) that is never freed blows the 70 MB cap well before the loop ends.
#[test]
fn test_async_promise_loop_does_not_leak() {
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range, map } from "std/iter"
import { async, await } from "std/async"
val big = (i: Int32): Int32[] => range(0, 2000).map(x => x + i)
val awaited = (i: Int32): Int32 =>
  val p = async(() => big(i))
  return match await(p)
    is Error => 0
    else => 1
val twice = (i: Int32): Int32 =>
  val p = async(() => big(i))
  val a = await(p)
  val b = await(p)
  return match a
    is Error => 0
    else => 1
val never = (i: Int32): Int32 =>
  val p = async(() => big(i))
  return 1
var total = 0
range(0, 4000).for(i =>
  total = total + awaited(i) + twice(i) + never(i)
)
print(total)
"#);
    assert_eq!(output, vec!["12000"]);
}

#[test]
fn test_async_promise_in_array_and_closure_does_not_leak() {
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range, map } from "std/iter"
import { async, await, parallel } from "std/async"
val big = (i: Int32): Int32[] => range(0, 1000).map(x => x + i)
val inArray = (i: Int32): Int32 =>
  val ps = [async(() => big(i)), async(() => big(i + 1))]
  val rs = parallel(ps)
  val ts = parallel([() => big(i), () => big(i + 2)])
  return match ts[0]
    is Error => 0
    else => 1
val inClosure = (i: Int32): Int32 =>
  val p = async(() => big(i))
  val f = (): Int32 =>
    return match await(p)
      is Error => 0
      else => 1
  return f() + f()
var total = 0
range(0, 3000).for(i =>
  total = total + inArray(i) + inClosure(i)
)
print(total)
"#);
    assert_eq!(output, vec!["9000"]);
}

#[test]
fn test_await_same_promise_twice_returns_same_result() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { async, await } from "std/async"
val p = async(() => [1, 2, 3])
val a = await(p)
val b = await(p)
print(a)
print(b)
val q = async(() => { "k": "v", "n": 7 })
val c = await(q)
print(await(q))
print(c)
val outer = async(() => async(() => 42))
print(await(outer))
print(await(outer))
"#);
    assert_eq!(output, vec!["[1, 2, 3]", "[1, 2, 3]", r#"{"k": "v", "n": 7}"#, r#"{"k": "v", "n": 7}"#, "42", "42"]);
}

// #253: `frozen()` of a packed sealed record froze a materialized COPY and left the original graph
// unfrozen, so the caller's refcount bookkeeping freed it twice.
#[test]
fn test_frozen_self_recursive_nullable_record() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { frozen, async, await } from "std/async"
type N = { "v": Int32, "next": N | Null }
val n: N = { "v": 1, "next": { "v": 2, "next": null } }
val fz = frozen(n)
print(fz["v"])
val p = async(() => fz["v"])
print(await(p))
print(fz)
"#);
    assert_eq!(output, vec!["1", "1", r#"{"v": 1, "next": {"v": 2, "next": null}}"#]);
}

// #253 (review): `frozen()` of a raw nullable record (`N | Null`), non-null and null.
#[test]
fn test_frozen_nullable_record_value() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { frozen } from "std/async"
type N = { "v": Int32, "next": N | Null }
val n: N = { "v": 1, "next": { "v": 2, "next": null } }
val a: N | Null = n
val fa = frozen(a)
print(fa)
val b: N | Null = null
val fb = frozen(b)
print(fb)
"#);
    assert_eq!(output, vec![r#"{"v": 1, "next": {"v": 2, "next": null}}"#, "null"]);
}

#[test]
fn test_map_over_promise_array_does_not_leak() {
    // Issue #237: `map` over `Promise<T>[]` leaked every promise (and its worker thread bookkeeping).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { map, for, range } from "std/iter"
import { async, await } from "std/async"
val f = (i: Int32): Int32 =>
  val arr: Promise<Int32>[] = [async(() => i), async(() => i + 1)]
  val r = arr.map(p => 1)
  return r[0] + (match await(arr[0])
    is Error => 0
    else => 1) + (match await(arr[1])
    is Error => 0
    else => 1)
var t = 0
range(0, 20000).for(i =>
  t = t + f(i)
)
print(t)
"#);
    assert_eq!(output, vec!["60000"]);
}

#[test]
fn test_awaited_promise_from_local_closure_does_not_leak() {
    // Issue #238: a promise returned from a local closure and awaited must be released each call.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { async, await } from "std/async"
var t = 0
range(0, 200000).for(i =>
  val mk = (): Promise<Int32> => async(() => i)
  val r = await(mk())
  t = t + 1
)
print(t)
"#);
    assert_eq!(output, vec!["200000"]);
}

// #265: the same read from a `frozen()` (immutable, cross-thread) value must not write to it.
#[test]
fn test_from_json_record_array_field_frozen_read() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { frozen } from "std/async"
import { length } from "std/array"
type Pt = { "x": Float64, "y": Float64 }
type C = { "pts": Pt[], "w": String | Null }
val j: AnyVal = frozen({ "pts": [{ "x": 1.0, "y": 2.0 }, { "x": 3.0, "y": 4.0 }], "w": null })
match j
  is C =>
    print(j["pts"][1]["x"])
    print(j["pts"][1]["x"])
    print(j["pts"].length())
  else => print("no")
"#);
    assert_eq!(output, vec!["3.0", "3.0", "2"]);
}

// `Shared<R | Null>`: new/get/set/withLock box and project the raw nullable record.
#[test]
fn test_shared_nullable_record_get_index() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { shared, get, set, withLock } from "std/async"
type N = { "v": Int32, "name": String }
val n: N = { "v": 1, "name": "x" }
val init: N | Null = n
val sh = shared(init)
print(get(sh)["v"])
val x = get(sh)
print(x["v"])
print(get(sh) == null)
print(withLock(sh, c => c)["v"])
"#);
    assert_eq!(output, vec!["1", "1", "false", "1"]);
}

#[test]
fn test_stream_param_captured_by_async_thunk_is_not_double_freed() {
    // #283 review: a BORROWED stream param captured by an `async` thunk (CAP_MOVE) was handed to the
    // worker verbatim while its caller also released it -> double free. The env now takes its own
    // reference when the captured stream is not owned in the capturing scope.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { async, await } from "std/async"
import { range, for } from "std/iter"
import { readStream, drain } from "std/stream"
val run = (s: Stream<UInt8[]>): Int32 =>
  val r = async(() => s.drain()).await()
  return match r
    is Error => 1
    else => 0
var t = 0
range(0, 200).for(i => t = t + run(readStream("Cargo.toml")))
print(t)
"#);
    assert_eq!(output, vec!["0"]);
}

#[test]
fn test_async_thunk_with_captured_stream_can_be_spawned_twice() {
    // #423 review: the first spawn used to steal the thunk's stream slot, so a second `async(t)`
    // (likewise `retry` / `parallel([t, t])`) ran with a null stream. The env copy now shares the
    // stream with a retain: the second run sees the (already drained) stream, and the fd is closed
    // exactly once when the last holder drops (ASan: no use-after-free / double free).
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { readStream, lines, collect } from "std/stream"
import { length } from "std/array"
import { toString } from "std/string"
val run = (s: Stream<UInt8[]>): Int32 =>
  val t = () => s.lines().collect()
  val a = async(t).await()
  val b = async(t).await()
  match a
    is Error => print("bad")
    else => print(toString(a.length() > 0))
  match b
    is Error => print("bad")
    else => print(toString(b.length()))
  return 0
print(toString(run(readStream("Cargo.toml"))))
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, false) {
            assert_eq!(output, vec!["true", "0", "0"]);
        }
    }
}

#[test]
fn test_async_thunk_with_composed_stream_runs_inline_without_double_free() {
    // A stream composed with a Lin closure cannot be shared with another thread; the thunk falls
    // back to running inline, and the failed env copy must not release the source's stream.
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { readStream, lines, collect } from "std/stream"
import { map } from "std/iter"
import { length } from "std/array"
import { toString } from "std/string"
val run = (s: Stream<Int32>): Int32 =>
  val r = async(() => s.collect()).await()
  return match r
    is Error => 0
    else => r.length()
print(toString(run(readStream("Cargo.toml").lines().map(l => l.length())) > 0))
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, false) {
            assert_eq!(output, vec!["true"]);
        }
    }
}

#[test]
fn test_promise_on_failed_open_stream_resolves_to_error() {
    // #283 review: `.promise()` on a failed-open stream (an Error map, not a stream) must not share
    // its non-atomic refcount with a worker thread; it resolves eagerly on the calling thread.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { await } from "std/async"
import { range, for } from "std/iter"
import { readStream, promise } from "std/stream"
val f = (): Int32 =>
  val r = readStream("missing.txt").promise().await()
  return match r
    is Error => 1
    else => 0
var t = 0
range(0, 200000).for(i => t = t + f())
print(t)
"#);
    assert_eq!(output, vec!["200000"]);
}

#[test]
fn test_frozen_record_array_append_then_push_and_set_is_mutable() {
    // `append` over a frozen (0xFE-repacked) record array must yield a fresh MUTABLE 0xFD array:
    // sealed `push` / index-set write 8-byte pointer slots, which corrupted a 0xFE stride buffer.
    // (The array is built in a function so its elements are exclusively owned and freeze repacks it.)
    let output = run(r#"import { print } from "std/io"
import { frozen } from "std/async"
import { append, push, length } from "std/array"
type P = { "x": Int32, "name": String }
val mk = (): P[] =>
  var a: P[] = []
  a.push({ "x": 1, "name": "a" })
  a.push({ "x": 2, "name": "b" })
  return a
val b = frozen(mk()).append({ "x": 3, "name": "c" })
b.push({ "x": 4, "name": "d" })
b[0] = { "x": 9, "name": "z" }
print(b.length())
print(b[0]["x"])
print(b[0]["name"])
print(b[1]["name"])
print(b[3]["name"])
"#);
    assert_eq!(output, vec!["4", "9", "z", "b", "d"]);
}

#[test]
fn test_frozen_boxed_union_result_has_its_own_box() {
    // Issue #281: `frozen(x)` over a boxed union value (`T | Error`, e.g. a `fromJson` result) returned
    // the SAME box, so the argument binding and the result were two owners of one non-refcounted shell
    // and both were released at exit (ASan: use-after-free in `lin_tagged_release`; the process hung).
    let output = run(r#"import { print } from "std/io"
import { frozen } from "std/async"
import { fromJson } from "std/json"
type Opt = { "name": String, "nick": String | Null }
type Tree = { "value": Int32, "children": Tree[] }
type Bag = { "o": Opt, "t": Tree }
val raw: AnyVal = { "o": { "name": "a", "nick": null }, "t": { "value": 1, "children": [{ "value": 2, "children": [] }] } }
val r = Bag.fromJson(raw)
val f = frozen(r)
print(f["o"]["name"])
print(f["t"]["children"][0]["value"])
"#);
    assert_eq!(output, vec!["a", "2"]);
}

#[test]
fn test_s7_record_with_a_function_field_crosses_a_thread_without_aliasing_the_closure() {
    // A closure inside a transferred record is deep-copied (it was passed through by pointer: one
    // closure owned by two threads under non-atomic RC). Run under ASan in CI.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { async, await } from "std/async"
import { range, for } from "std/iter"
type W = { "n": Int32, "f": (Int32) => Int32 }
val mk = (k: Int32): W =>
  val add = (v: Int32): Int32 => v + k
  return { "n": k, "f": add }
var total = 0
range(0, 2000).for(i =>
  val w = mk(i)
  val p = async(() => w)
  val r = await(p)
  match r
    is W => total = total + r["f"](1) - i
    else => null
)
print(total)
"#);
    assert_eq!(output, vec!["2000"]);
}

#[test]
fn test_anyval_tagged_array_to_flat_param_frozen_and_shared_copy() {
    // #313 (ADR-009): the flat view of a frozen array reads correctly, and inside `withLock` a push
    // through a flat-array parameter lands in the converted copy, not the shared box.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { parse } from "std/yaml"
import { shared, get, withLock, frozen } from "std/async"
val total = (xs: Int32[]): Int32 => xs[0] + xs[1] + xs[2]
val add = (xs: Int32[]): Null => push(xs, 7)
val f: AnyVal = frozen(parse("[1, 2, 3]"))
print(total(f))
print(total(f))
val a: AnyVal = parse("[1, 2, 3]")
val box = shared(a)
withLock(box, x => add(x))
withLock(box, x => add(x))
print(length(get(box)))
print(a)
"#);
    assert_eq!(output, vec!["6", "6", "3", "[1, 2, 3]"]);
}

#[test]
fn test_s7_record_with_a_var_capturing_function_cannot_cross_a_thread() {
    // A captured `var` cell is a CAP_CELL capture: a function field that captures one is refused (an Error from `await`) instead of sharing the cell across threads.
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_{}.lin", id));
    let bin = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src, r#"import { print } from "std/io"
import { async, await } from "std/async"
type W = { "n": Int32, "f": () => Int32 }
val run = (): Int32 =>
  var cnt = 0
  val bump = (): Int32 =>
    cnt = cnt + 1
    return cnt
  val w: W = { "n": 1, "f": bump }
  val p = async(() => w)
  val r = await(p)
  return match r
    is W => r["f"]()
    else => -1
print(run())
"#).unwrap();
    let c = lin_cmd().args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    let _ = fs::remove_file(&src);
    assert!(c.status.success(), "build failed: {}", String::from_utf8_lossy(&c.stderr));
    let out = std::process::Command::new(&bin).output().unwrap();
    let _ = fs::remove_file(&bin);
    // The copy of the awaited result cannot cross: `await` yields an Error value (the `else` arm), not an exit.
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "-1");
}

#[test]
fn test_s7_record_with_a_stream_capturing_function_cannot_cross_a_thread() {
    // A nested closure that captures a MOVED resource (a Stream) is deep-copied next to its original, so
    // it would be released twice: the transfer is refused (an Error from `await`).
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_{}.lin", id));
    let bin = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src, r#"import { print, stdinStream } from "std/io"
import { async, await } from "std/async"
import { toString } from "std/string"
import { length } from "std/array"
type W = { "n": Int32, "f": () => Int32 }
val run = (): Int32 =>
  val st = stdinStream()
  val g = (): Int32 => 5 + length(toString(st))
  val w: W = { "n": 1, "f": g }
  val p = async(() => w)
  val r = await(p)
  return match r
    is W => r["n"]
    else => -1
print(run())
"#).unwrap();
    let c = lin_cmd().args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    let _ = fs::remove_file(&src);
    assert!(c.status.success(), "build failed: {}", String::from_utf8_lossy(&c.stderr));
    let out = std::process::Command::new(&bin).stdin(std::process::Stdio::null()).output().unwrap();
    let _ = fs::remove_file(&bin);
    // The copy of the awaited result cannot cross: `await` yields an Error value (the `else` arm), not an exit.
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "-1");
}

#[test]
fn test_entry_imported_back_is_one_module_init_once_globals_shared() {
    // #298: a dependency that imports the ENTRY module back (a supported cycle) used to get a
    // second compiled copy of the entry: its `val`s recomputed (init ran twice) and its top-level
    // `var` was a second, unshared global. The entry is now a single module under the import-style
    // symbols its importers call.
    let dir = std::env::temp_dir().join(format!("lin_entry_back_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("main.lin"),
        "import { print } from \"std/io\"\n\
         import { fromB, bump, l, useG } from \"./b\"\n\
         var counter = 0\n\
         export val fromA = (): Int32 => 1\n\
         export val inc = (): Int32 =>\n\
         \x20 counter = counter + 1\n\
         \x20 return counter\n\
         export val peek = (): Int32 => counter\n\
         val mk = (): Int32 =>\n\
         \x20 print(\"init val\")\n\
         \x20 return 5\n\
         export val loud = mk()\n\
         export val ident = <T>(x: T): T => x\n\
         export val dflt = (a: Int32, b: Int32 = 7): Int32 => a + b\n\
         print(fromB())\n\
         print(bump())\n\
         inc()\n\
         print(counter)\n\
         print(bump())\n\
         print(l())\n\
         print(useG())\n").unwrap();
    std::fs::write(dir.join("b.lin"),
        "import { fromA, inc, peek, loud, ident, dflt } from \"./main\"\n\
         export val fromB = (): Int32 => fromA() + 10\n\
         export val bump = (): Int32 => inc() + peek()\n\
         export val l = (): Int32 => loud\n\
         export val useG = (): Int32 => ident(3) + dflt(1)\n").unwrap();

    let bin_path = dir.join("m.out");
    let compile = lin_cmd()
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary");
    let combined = format!("{}{}", String::from_utf8_lossy(&compile.stderr), String::from_utf8_lossy(&compile.stdout));
    assert!(compile.status.success(), "expected the entry-import cycle to compile, got: {combined}");

    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(run_out.status.success(), "stderr: {}", String::from_utf8_lossy(&run_out.stderr));
    let out = String::from_utf8_lossy(&run_out.stdout).to_string();
    // `init val` exactly once (init ran once); `counter` is shared: bump() = inc()+peek() = 1+1 = 2,
    // main's inc() makes it 2, the next bump() = 3+3 = 6.
    assert_eq!(out.lines().collect::<Vec<_>>(), vec!["init val", "11", "2", "2", "6", "5", "11"], "{out}");
}

#[test]
fn test_entry_imported_back_async_first_read_before_definition_inits_once() {
    // #298 review: the entry's `words` is defined AFTER the call that makes four dependency async
    // thunks read it at once. They race to trigger the definition: it must run exactly once
    // (one "defining" line) and no thread may see the uninitialised global.
    let main_src = "import { print } from \"std/io\"\n\
        import { runAll } from \"./b\"\n\
        print(runAll())\n\
        val mk = (): String[] =>\n\
        \x20 print(\"defining\")\n\
        \x20 return [\"a\", \"bb\", \"ccc\"]\n\
        export val words: String[] = mk()\n";
    let b_src = "import { async, await } from \"std/async\"\n\
        import { map, range, for } from \"std/iter\"\n\
        import { length } from \"std/array\"\n\
        import { words } from \"./main\"\n\
        export val runAll = () =>\n\
        \x20 val ps = [0, 1, 2, 3].map(k => async(() =>\n\
        \x20   var t = 0\n\
        \x20   range(0, 20000).for(i =>\n\
        \x20     t = t + length(words[i % 3])\n\
        \x20   )\n\
        \x20   return t\n\
        \x20 ))\n\
        \x20 return ps.map(p => await(p))\n";
    for n in 0..5 {
        let out = run_entry_cycle(&format!("once{n}"), main_src, b_src);
        assert_eq!(out.lines().collect::<Vec<_>>(), vec!["defining", "[39999, 39999, 39999, 39999]"], "{out}");
    }
}

#[test]
fn test_entry_imported_back_record_read_from_async_thunks() {
    // #298 review: a record `val` of the entry read by four dependency async thunks (borrowed, no
    // per-read copy or refcount write on the shared global).
    let main_src = "import { print } from \"std/io\"\n\
        import { runAll } from \"./b\"\n\
        export type P = { \"a\": Int32, \"s\": String }\n\
        export val p: P = { \"a\": 3, \"s\": \"xyz\" }\n\
        print(runAll())\n";
    let b_src = "import { async, await } from \"std/async\"\n\
        import { map, range, for } from \"std/iter\"\n\
        import { length } from \"std/array\"\n\
        import { p } from \"./main\"\n\
        export val runAll = () =>\n\
        \x20 val ps = [0, 1, 2, 3].map(k => async(() =>\n\
        \x20   var t = 0\n\
        \x20   range(0, 20000).for(i =>\n\
        \x20     t = t + p[\"a\"] + length(p[\"s\"])\n\
        \x20   )\n\
        \x20   return t\n\
        \x20 ))\n\
        \x20 return ps.map(f => await(f))\n";
    for n in 0..5 {
        let out = run_entry_cycle(&format!("rec{n}"), main_src, b_src);
        assert_eq!(out.trim(), "[120000, 120000, 120000, 120000]", "{out}");
    }
}

/// #427: `LIN_VERIFY_RC=exact` (which `run_asan_case` turns on) modelled a MOVED `Stream` capture
/// (`CAP_MOVE`) as never consumed, so a closure capturing a stream that is never spawned read as a leak.
#[test]
fn test_exact_verifier_accepts_an_unspawned_stream_capturing_closure() {
    let src = r#"import { print } from "std/io"
import { repeat } from "std/iter"
import { collect } from "std/stream"

val f = (): Int32 =>
  val s = repeat(1, 3)
  val th = () => collect(s)
  return 0
print(f())
"#;
    // The closure owns its moved stream (`release_captures` releases a Move slot), so the verifier's
    // model and the runtime agree: also check there is no leak under ASan.
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, vec!["0"], "asan={asan}");
        }
    }
}

/// Review of #346: `frozen` over an `AnyVal`, a union, a sum type, a `P | Null` and a record, called directly and through a
/// function-typed parameter. `Freeze` hands back a clone of a boxed union but the SAME pointer for the other shapes, so the
/// alias analysis must not call it fresh; any callee that returns its argument's shell would be double-freed under ASan.
/// (`frozen` seals its graph immortal, so the leak detector is off.) Default path and the pass.
#[test]
fn test_frozen_over_union_sum_nullable_and_record_arguments() {
    const SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { frozen } from "std/async"

type V = Int32 | String
type S = { "k": "a", "v": Int32 } | { "k": "b", "w": String }
type P = { "x": Int32, "name": String }

val g = (v: AnyVal): AnyVal => frozen(v)
val h = (v: V): V => frozen(v)
val ap = (f: (AnyVal) => AnyVal, x: AnyVal): AnyVal => f(x)

val gs = (s: S): S => frozen(s)
val gp = (p: P | Null): P | Null => frozen(p)
val gr = (p: P): P => frozen(p)

print(toString(gs({ "k": "a", "v": 3 })))
print(toString(gp({ "x": 1, "name": "n" })))
print(toString(gr({ "x": 2, "name": "m" })))
print(toString(g("hello${length([1])}")))
print(toString(h("world${length([1])}")))
print(toString(h(7)))
print(toString(ap((x: AnyVal): AnyVal => frozen(x), "via${length([1,2])}")))
"#;
    let want: Vec<String> = vec!["{\"k\": \"a\", \"v\": 3}", "{\"x\": 1, \"name\": \"n\"}", "{\"x\": 2, \"name\": \"m\"}", "hello1", "world1", "7", "via2"].iter().map(|s| s.to_string()).collect();
    assert_eq!(run_asan_case(SRC, false, false).expect("build"), want, "plain build");
    if let Some(out) = run_asan_case(SRC, true, false) {
        assert_eq!(out, want, "ASan");
    }

}

// ADR-017: a generic `T | X` parameter unified with a `Y | X` argument binds `T = Y` for any
// concrete shared member `X` (not only `Null`), in the checker and the monomorphizer alike.
#[test]
fn test_generic_union_param_strips_shared_concrete_member() {
    let out = run(r#"
import { print } from "std/io"
import { compact } from "std/array"
val pick = <T>(x: T | String): T[] => []
val orElse = <T>(x: T | String, d: T): T =>
  return match x
    is String => d
    else => x
val v: Int32 | String = 1
val r: Int32[] = pick(v)
print(r)
val w: Int32 | String = "no"
val o: Int32 = orElse(w, 7)
print(o)
val w2: Int32 | String = 5
val o2: Int32 = orElse(w2, 7)
print(o2 + 1)
val src: (Int32 | Null)[] = [1, null, 3]
val b: Int32[] = src.compact()
print(b)
"#);
    assert_eq!(out, vec!["[]", "7", "6", "[1, 3]"]);
}

// ADR-040: `type Worker<Msg, Reply> = opaque` — a worker handle records its handler's message and
// reply types, so `request`/`message` are checked against them.
#[test]
fn test_parameterised_worker_types_request_and_message() {
    let out = run(r#"import { print } from "std/io"
import { worker, request, message, close, Worker } from "std/async"
import { length } from "std/array"

val w: Worker<String, Int32> = worker((m: String): Int32 => length(m), (): Null => null)
val n = request(w, "hello")
message(w, "x")
val len: Int32 = match n
  is Error => 0 - 1
  else => n
print("${len}")
close(w)
"#);
    assert_eq!(out, vec!["5"]);
}

#[test]
fn test_parameterised_worker_rejects_wrong_message_and_mismatched_args() {
    let wrong_msg = run_expect_err(r#"import { worker, request } from "std/async"
val w = worker((m: String): String => m, (): Null => null)
val r = request(w, 5)
"#);
    assert!(wrong_msg.contains("Argument 2 has type Int32, expected String"), "{wrong_msg}");

    // Invariant: a different argument is rejected, and so is widening the arguments to AnyVal.
    let mismatch = run_expect_err(r#"import { worker, Worker } from "std/async"
val w = worker((m: String): String => m, (): Null => null)
val w2: Worker<Int32, String> = w
"#);
    assert!(mismatch.contains("Worker<Int32, String>") && mismatch.contains("Worker<String, String>"), "{mismatch}");

    let into_anyval = run_expect_err(r#"import { worker, Worker } from "std/async"
val w = worker((m: String): String => m, (): Null => null)
val w2: Worker<AnyVal, AnyVal> = w
"#);
    assert!(into_anyval.contains("Worker<"), "{into_anyval}");

    // A bare `Worker` (no arguments) is an error, like any generic alias.
    let bare = run_expect_err(r#"import { worker, Worker } from "std/async"
val w: Worker = worker((m: String): String => m, (): Null => null)
"#);
    assert!(bare.contains("requires 2 type argument"), "{bare}");
}

// #484 (review): the intern map must not be owned by a thread-local, or every worker thread that
// interns (each `async` call is its own OS thread, and LeakSanitizer does not scan exited threads)
// leaks its map and strings. Here the record is pushed and printed INSIDE worker threads.
#[test]
fn test_runtime_interned_names_in_async_workers_do_not_leak_under_asan() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { async, await } from "std/async"

type L = { "v": Int32, "next": L | Null }

val render = (): String =>
  val r: L = { "v": 1, "next": null }
  var ls: L[] = []
  push(ls, r)
  return toString(ls)

val main = (): Null =>
  val a = async(() => render())
  val b = async(() => render())
  print(toString(await(a)))
  print(toString(await(b)))
  print(render())
  null
main()
"#;
    let expected = vec![
        "[{\"v\": 1, \"next\": null}]",
        "[{\"v\": 1, \"next\": null}]",
        "[{\"v\": 1, \"next\": null}]",
    ];
    assert_eq!(run(src), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

// #486: the same packing inside worker threads (linked against lin-runtime-shared) still reads the
// field names from the rodata descriptor, with no per-call allocation and identical output.
#[test]
fn test_record_field_names_are_descriptor_constants_in_threads() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ push }} from "std/array"
import {{ range, for }} from "std/iter"
import {{ async, await }} from "std/async"

type L = {{ "v": Int32, "next": L | Null }}

val render = (i: Int32): String =>
  val r: L = {{ "v": i, "next": null }}
  var ls: L[] = []
  push(ls, r)
  return toString(ls)

range(0, {n}).for(i =>
  val a = async(() => render(i))
  val b = async(() => render(i))
  await(a)
  return await(b)
)
print(await(async(() => render(7))))
"#);
    assert_eq!(run(&prog(3)), vec!["[{\"v\": 7, \"next\": null}]"]);
    assert_no_per_call_leak(prog, "descriptor_field_names_threads");
}

// ADR-040 review: a bare `is Worker` over a union of two Worker instantiations cannot tell them
// apart at runtime, so it must be rejected rather than narrowing to the first member (which sent
// a String to the Int32 handler and printed garbage).
#[test]
fn test_bare_is_worker_over_two_instantiations_is_rejected() {
    let err = run_expect_err(r#"import { worker, request, close, Worker } from "std/async"
import { print } from "std/io"
import { toString } from "std/string"
val ws = worker((s: String): String => "${s}!", () => null)
val wi = worker((n: Int32): Int32 => n + 1, () => null)
val pick = (b: Boolean): Worker<String, String> | Worker<Int32, Int32> => if b then wi else ws
val x = pick(true)
match x
  is Worker => print(toString(request(x, "s")))
  else => print("else")
close(ws)
close(wi)
"#);
    assert!(err.contains("`is Worker` cannot tell"), "unexpected error: {err}");
    assert!(err.contains("Worker<String, String>") && err.contains("Worker<Int32, Int32>"), "{err}");
    // The `if` form is rejected the same way.
    let err2 = run_expect_err(r#"import { worker, close, Worker } from "std/async"
import { print } from "std/io"
val ws = worker((s: String): String => "${s}!", () => null)
val wi = worker((n: Int32): Int32 => n + 1, () => null)
val pick = (b: Boolean): Worker<String, String> | Worker<Int32, Int32> => if b then wi else ws
val x = pick(true)
if x is Worker then print("w")
close(ws)
close(wi)
"#);
    assert!(err2.contains("`is Worker` cannot tell"), "unexpected error: {err2}");
}

// ADR-040 review: `if x is Worker then ...` narrows `Worker<..> | Null` to the Worker member (the
// `if` path used to resolve the bare name, fail, and silently drop the narrowing), and an `is` on
// a generic alias of a Worker (`type W1<T> = Worker<T, T>`) fills the opaque's two arguments.
#[test]
fn test_if_is_worker_narrows_to_the_matching_member() {
    let out = run(r#"import { worker, request, close, Worker } from "std/async"
import { print } from "std/io"
import { toString } from "std/string"
type W1<T> = Worker<T, T>
val wi = worker((n: Int32): Int32 => n + 1, () => null)
val pick = (b: Boolean): Worker<Int32, Int32> | Null => if b then wi else null
val x = pick(true)
if x is Worker then print(toString(request(x, 41)))
match x
  is Worker => print(toString(request(x, 1)))
  else => print("null")
match x
  is W1 => print(toString(request(x, 2)))
  else => print("null")
if x is W1 then print(toString(request(x, 3)))
val kind = (y: String | Worker<Int32, Int32>): String => if y is Worker then "w" else "s"
print(kind("a"))
print(kind(wi))
val none = pick(false)
if none is Worker then print("unreachable") else print("none")
close(wi)
"#);
    assert_eq!(out, vec!["42", "2", "3", "4", "s", "w", "none"]);
}

// ADR-040 review: an annotated binding seeds a bare-lambda handler's `Msg`/`Reply`; with no
// annotation at all, the error is reported at the `worker(...)` call (not a later `request`).
#[test]
fn test_worker_handler_types_infer_from_binding_annotation() {
    let out = run(r#"import { worker, request, message, close, Worker } from "std/async"
import { print } from "std/io"
import { toString } from "std/string"
val w: Worker<Int32, Int32> = worker(n => n + 1, () => null)
message(w, 5)
print(toString(request(w, 41)))
close(w)
"#);
    assert_eq!(out, vec!["42"]);
    let err = run_expect_err(r#"import { worker, request, close } from "std/async"
import { print } from "std/io"
import { toString } from "std/string"
val w = worker(n => n + 1, () => null)
print(toString(request(w, 1)))
close(w)
"#);
    assert!(err.contains("cannot infer the type arguments of this `Worker` handle"), "unexpected error: {err}");
    assert!(err.contains("val w: Worker<Int32, Int32> = worker("), "missing annotation hint: {err}");
    assert!(err.contains(":4:"), "error should point at the worker(...) call on line 4: {err}");
    assert!(!err.contains("generic function 'request'"), "error leaked to the request call: {err}");
}

// ADR-040 re-review: a bare `is Worker` on a value whose type is (or includes) a type parameter
// is rejected. `T` may be specialised to a Worker with OTHER arguments, which the runtime test
// cannot tell apart, and the monomorphizer does not re-check the narrowing: these used to
// narrow to `Worker<Int32, Int32>` (or fall back to `Worker<AnyVal, AnyVal>`) and send the wrong
// message type to the handler (segfault / garbage).
#[test]
fn test_bare_is_worker_on_a_type_parameter_is_rejected() {
    let cases = [
        // `T | Worker<Int32, Int32>`, `match` form, called with a String worker.
        r#"import { worker, request, close, Worker } from "std/async"
import { print } from "std/io"
import { toString } from "std/string"
val f = <T>(x: T | Worker<Int32, Int32>): Int32 =>
  return match x
    is Worker =>
      match request(x, 1)
        is Int32 => 1
        else => 2
    else => 0
val ws = worker((s: String): String => "${s}!", () => null)
print(toString(f(ws)))
close(ws)
"#,
        // `T | Worker<Int32, Int32>`, `if` form.
        r#"import { worker, request, close, Worker } from "std/async"
import { print } from "std/io"
import { toString } from "std/string"
val f = <T>(x: T | Worker<Int32, Int32>): Null =>
  return if x is Worker then print(toString(request(x, 41))) else null
val ws = worker((s: String): String => "${s}!", () => null)
f(ws)
close(ws)
"#,
        // A bare `T`: the `Worker<AnyVal, AnyVal>` fallback would accept any message.
        r#"import { worker, request, close, Worker } from "std/async"
import { print } from "std/io"
import { toString } from "std/string"
val f = <T>(x: T): Null =>
  return if x is Worker then print(toString(request(x, "str"))) else null
val wi = worker((n: Int32): Int32 => n + 1, () => null)
f(wi)
close(wi)
"#,
    ];
    for src in cases {
        let err = run_expect_err(src);
        assert!(err.contains("`is Worker` cannot be checked on a value whose type is (or includes) a type parameter"), "unexpected error: {err}");
    }
}

// ADR-040 re-review: a guard-free `is Worker` arm removes the Worker member from later arms, so
// the `else` arm of `Worker<Int32, Int32> | String` sees a `String`.
#[test]
fn test_is_worker_arm_excludes_the_worker_member_from_else() {
    let out = run(r#"import { worker, request, close, Worker } from "std/async"
import { print } from "std/io"
import { toString } from "std/string"
val wi = worker((n: Int32): Int32 => n + 1, () => null)
val pick = (b: Boolean): Worker<Int32, Int32> | String => if b then wi else "s"
val needS = (s: String): String => "${s}!"
val show = (x: Worker<Int32, Int32> | String): String =>
  return match x
    is Worker => toString(request(x, 1))
    else => needS(x)
print(show(pick(true)))
print(show(pick(false)))
close(wi)
"#);
    assert_eq!(out, vec!["2", "s!"]);
}

/// #533 dropped `rc_insert`'s `Intrinsic::Worker` exclusion from the alias-box use check: a worker's handler and
/// close callback are borrowed (its audited conventions), so workers built over union state stay balanced.
#[test]
fn test_worker_over_union_state_is_balanced_without_the_worker_exclusion() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close } from "std/async"
val tag: String | Int32 = "t${toString(7)}"
val w = worker((m: String | Int32): String | Int32 => if m == tag then "hit" else m, () => null)
print(toString(request(w, "t7")))
print(toString(request(w, 41)))
close(w)
"#;
    assert_eq!(run_rc_exact(src), vec!["hit", "41"]);
    if let Some(out) = run_rc_insert(src, true) {
        assert_eq!(out, vec!["hit", "41"]);
    }
}

/// A negative record-array length inside `async` faults the thunk and surfaces as an `Error` at `await`.
#[test]
fn test_async_record_array_alloc_bad_length_is_error() {
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { arrayAllocateFilled } from "std/array"

type P = { "a": Int64, "b": Int64 }
val n = 0 - 5
val spawnFill = (f: P) => async(() => arrayAllocateFilled(n, f))
val p = spawnFill({ "a": 1, "b": 2 })
val r = await(p)
print(r["type"])
print("continued")
"#;
    assert_eq!(run(src), vec!["error", "continued"]);
}

/// #699: a field write to a sum-typed place narrowed to one variant (by `is`, a `match` arm or a
/// discriminant test) writes into the node itself; the write is visible through the place and through
/// any other binding of the same value, exactly like a record field write.
#[test]
fn test_narrowed_sum_field_write_is_in_place_and_shared_like_a_record() {
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
type Nil = { "k": "nil" }
type Cons = { "k": "cons", "v": Int64, "name": String, "rest": L }
type L = Nil | Cons
type R = { "v": Int64, "name": String }
val run = (): Null =>
  var a: L = { "k": "cons", "v": 1, "name": "a", "rest": { "k": "nil" } }
  val b: L = a
  if a is Cons then
    a["v"] = 5
    a["name"] = "renamed"
  print(toString(b["v"]))
  print(toString(b["name"]))
  val r: R = { "v": 1, "name": "a" }
  val r2: R = r
  r["v"] = 5
  r["name"] = "renamed"
  print(toString(r2["v"]))
  print(toString(r2["name"]))
  match a
    is Cons => a["v"] = 100
    else => null
  print(toString(a["v"]))
  if a["k"] == "cons" then a["v"] = 101
  print(toString(a["v"]))
  if a is Cons then a["rest"] = { "k": "cons", "v": 7, "name": "tail", "rest": { "k": "nil" } }
  match a
    is Cons =>
      match a["rest"]
        is Cons => print(toString(a["rest"]["v"]))
        else => print("nil")
    else => print("none")
  range(0, 3).for(i =>
    if a is Cons then a["v"] = (a["v"] ?? 0) + i
  )
  print(toString(a["v"]))
  null
run()
"##);
    assert_eq!(out, vec!["5", "renamed", "5", "renamed", "100", "101", "7", "104"]);
}

/// #692 review: a sum child assigned into a new node through a `var` is shared by reference, exactly like
/// the same literal bound with `val` and like a nested record field (records are reference types).
#[test]
fn test_sum_child_through_var_is_shared_like_val_and_records() {
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"
type Nil = { "k": "nil" }
type Cons = { "k": "cons", "v": Int64, "rest": L }
type L = Nil | Cons
type H = { "l": L }
type R = { "v": Int64 }
type Box = { "r": R }
val run = (): Null =>
  val l: L = { "k": "cons", "v": 1, "rest": { "k": "nil" } }
  val h: H = { "l": l }
  var viaVar: L = { "k": "nil" }
  viaVar = { "k": "cons", "v": 2, "rest": l }
  val viaVal: L = { "k": "cons", "v": 2, "rest": l }
  val any: AnyVal = h
  any["l"]["v"] = 99
  print(toString(h["l"]["v"]))
  print(toString(viaVar["rest"]["v"]))
  print(toString(viaVal["rest"]["v"]))
  val r: R = { "v": 1 }
  val bx: Box = { "r": r }
  r["v"] = 99
  print(toString(bx["r"]["v"]))
  null
run()
"##);
    assert_eq!(out, vec!["99", "99", "99", "99"]);
}

#[test]
fn test_thread_thunks_reject_shared_module_globals_737() {
    // Directly, through a called function, from `parallel` / `worker`, and a module-level `var`.
    let cases = [
        ("val g: Tree[] = [mk(2)]\ng[0][\"v\"] = 5\nval p = async(() => sumT(g))\nprint(await(p))\n", "module-level `val g`"),
        (
            "val g: Tree[] = [mk(2)]\ng[0][\"v\"] = 5\nval work = (n: Int32): Int32 => sumT(g) + n\nval p = async(() => work(1))\nprint(await(p))\n",
            "through `work`",
        ),
        ("val g: Tree[] = [mk(2)]\ng[0][\"v\"] = 5\nval ps = parallel([() => sumT(g), () => 1])\n", "module-level `val g`"),
        (
            "val g: Tree[] = [mk(2)]\ng[0][\"v\"] = 5\nval w = worker((n: Int32): Int32 => sumT(g) + n, () => null)\nprint(request(w, 1))\nclose(w)\n",
            "module-level `val g`",
        ),
        (
            "var hits = 0\nval bump = (): Int32 =>\n  hits = hits + 1\n  return hits\nval p = async(() => bump())\nprint(await(p))\n",
            "module-level `var hits`",
        ),
    ];
    for (body, want) in cases {
        let err = run_expect_err(&format!("{THREAD_GLOBAL_DECLS}{body}"));
        assert!(err.contains("runs on another thread") && err.contains(want), "{body}\n{err}");
    }

    // Allowed: a `frozen` global read from 4 tasks + main, scalar/string globals, and a local capture.
    let src = format!(
        r#"{THREAD_GLOBAL_DECLS}val kidsOf = (t: Tree): Tree[] => t["kids"]
val g: Tree[] = frozen([mk(3), mk(2)])
val n = 7
val label = "t"
val work = (k: Int32): Int32 => range(0, k).reduce(0, (acc, i) => acc + sumT(g) + sumT(kidsOf(g[i % 2])) + length(g[0]["kids"]) + n)
val local = (): Int32 =>
  val t: Tree[] = [mk(1)]
  val v = await(async(() => sumT(t)))
  return if v is Error then 0 else v
val ps = range(0, 4).map(i => async(() => work(20)))
val mine = work(20)
val got = ps.map(p => await(p))
print(mine)
got.map(r => if r is Error then print(r["message"]) else print(r))
print("${{label}}${{local()}}")
"#
    );
    let out = run(&src);
    assert_eq!(out.len(), 6, "{out:?}");
    assert!(out[1..5].iter().all(|l| *l == out[0]), "{out:?}");
    assert_eq!(out[5], "t4");
    if let Some(asan) = run_asan_case_full(&src, None, true, true, false) {
        assert_eq!(asan, out);
    }
}

#[test]
fn test_thread_thunks_reject_local_val_thunk_and_cross_module_state_788() {
    let proj = TempProject::new(
        "thread_xmod_788",
        &[
            (
                "state.lin",
                "export var hits = 0\n\
                       export val bump = (): Int32 =>\n  hits = hits + 1\n  return hits\n\
                       export val table: Int32[] = [1, 2, 3]\n\
                       export val pure = (n: Int32): Int32 => n + 1\n",
            ),
            (
                "mid.lin",
                "import { bump } from \"./state\"\n\
                     export val viaMid = (): Int32 => bump() + 1\n",
            ),
        ],
    );
    let head = format!(
        "import {{ print }} from \"std/io\"\nimport {{ async, await }} from \"std/async\"\nimport {{ length }} from \"std/array\"\nimport {{ bump, table, pure }} from \"{}\"\nimport {{ viaMid }} from \"{}\"\nvar counter = 0\n",
        proj.path("state"),
        proj.path("mid")
    );
    let cases = [
        ("val f = (): Null =>\n  val t = () => counter + 1\n  print(await(async(t)))\n  null\nf()\n", "module-level `var counter`"),
        ("val p = async(() => bump())\nprint(await(p))\n", "imported from"),
        ("val p = async(bump)\nprint(await(p))\n", "imported from"),
        ("val p = async(() => viaMid())\nprint(await(p))\n", "imported from"),
    ];
    for (body, want) in cases {
        let err = run_expect_err(&format!("{head}{body}"));
        assert!(
            err.contains("runs on another thread") && err.contains(want),
            "{body}\n{err}"
        );
    }
    let out = run(&format!(
        "{head}val p = async(() => pure(1))\nprint(await(p))\n"
    ));
    assert_eq!(out, vec!["2"]);
}

#[test]
fn test_thread_thunks_reject_stream_pipeline_stage_state_788() {
    let head = "import { print } from \"std/io\"\nimport { await } from \"std/async\"\nimport { readStream, lines, promise } from \"std/stream\"\nimport { map } from \"std/iter\"\nvar counter = 0\nval table: Int32[] = [1, 2]\nval offset = 3\n";
    let cases = [
        "val p = readStream(\"/dev/null\").lines().map(l => counter + 1).promise()\nprint(await(p))\n",
        "val s = readStream(\"/dev/null\").lines().map(l => counter + 1)\nval p = s.promise()\nprint(await(p))\n",
        "val bump = (l: String): Int32 => counter + 1\nval p = readStream(\"/dev/null\").lines().map(bump).promise()\nprint(await(p))\n",
    ];
    for body in cases {
        let err = run_expect_err(&format!("{head}{body}"));
        assert!(
            err.contains("runs on another thread") && err.contains("module-level `var counter`"),
            "{body}\n{err}"
        );
    }
    let out = run(&format!("{head}val p = readStream(\"/dev/null\").lines().map(l => offset + 1).promise()\nprint(await(p))\n"));
    assert_eq!(out, vec!["null"]);
}

#[test]
fn test_thread_global_check_holes_788() {
    let pre = "import { print } from \"std/io\"\nimport { map, range } from \"std/iter\"\nimport { async as go, async, await, parallel } from \"std/async\"\nimport { push } from \"std/array\"\n";
    let cases = [
        // a renamed spawn import is still a spawn
        (
            "var counter = 1\nval r = go(() => [1, 2].map(x => counter + x))\n",
            "counter",
        ),
        (
            "val xs = [1, 2, 3]\nxs.push(4)\nval r = go(() => xs[0])\n",
            "module-level `val xs`",
        ),
        // a factory returns the function that runs on the other thread
        (
            "val xs = [1, 2, 3]\nxs.push(4)\nval mk = () => () => xs[0]\nval r = async(mk())\n",
            "module-level `val xs`",
        ),
        // a function stored in a module record
        (
            "val xs = [1, 2, 3]\nxs.push(4)\nval cfg = { \"job\": () => xs[0] }\nval r = async(cfg[\"job\"])\n",
            "module-level `val xs`",
        ),
        // thunks inside a module-level array handed to `parallel`
        (
            "val xs = [1, 2, 3]\nxs.push(4)\nval tasks = [() => xs[0], () => 2]\nval r = parallel(tasks)\n",
            "module-level `val xs`",
        ),
        // a factory that returns a named module function
        (
            "val xs = [1, 2, 3]\nxs.push(4)\nval job = () => xs[0]\nval mk = () => job\nval r = async(mk())\n",
            "module-level `val xs`",
        ),
        // a module `val` closure over a `var` cell
        (
            "val make = () =>\n  var c = 0\n  return () =>\n    c = c + 1\n    return c\nval bump = make()\nval r = async(() => bump())\n",
            "closure over the mutable variable `c`",
        ),
        (
            "val make = () =>\n  var c = 0\n  return () =>\n    c = c + 1\n    return c\nval bump = make()\nval r = async(bump)\n",
            "closure over the mutable variable `c`",
        ),
    ];
    for (body, want) in cases {
        let err = run_expect_err(&format!("{pre}{body}"));
        assert!(err.contains(want) && (err.contains("another thread") || err.contains("async thunk captures")), "{body}\n{err}");
    }
    let ok = format!(
        "{pre}val n = 4\nval tasks = [() => n, () => n + 1]\nval cfg = {{ \"job\": () => n * 2 }}\nval mk = () => () => n + 10\nprint(parallel(tasks))\nprint(await(go(cfg[\"job\"])))\nprint(await(async(mk())))\n"
    );
    assert_eq!(run(&ok), vec!["[4, 5]", "8", "14"]);

    // A factory's internal closures do not make the function it returns shared state.
    let internal_var = format!(
        "{pre}val make = () =>\n  var acc = 0\n  [1, 2].for(x => acc = acc + x)\n  return () => 42\nval f = make()\nval r = async(f)\nprint(await(r))\n"
    );
    let internal_var = internal_var.replace("import { map, range }", "import { for, map, range }");
    assert_eq!(run(&internal_var), vec!["42"]);

    // A local that shadows a renamed spawn import is an ordinary call.
    let shadow = format!(
        "{pre}val spawn = (f: () => Int32): Int32 => f()\nvar counter = 1\nprint(spawn(() => counter))\n"
    );
    assert_eq!(run(&shadow), vec!["1"]);
}

// `iterOf` over a recursive record field and a top-level `for` over a narrowed `fromJson` field read
// valid memory and the right values (checked under ASan).
#[test]
fn test_iterof_recursive_field_and_toplevel_for_over_narrowed_field_737() {
    let src = r##"import { print } from "std/io"
import { iterOf, for } from "std/iter"
import { length } from "std/array"
import { fromJson } from "std/json"
type Tree = { "v": Int32, "kids": Tree[] }
val mk = (d: Int32): Tree => if d == 0 then { "v": 1, "kids": [] } else { "v": d, "kids": [mk(d - 1), mk(d - 1)] }
val t = mk(3)
var n = 0
iterOf(t["kids"]).for(k => n = n + k["v"])
print(n)
val lenP = (a: Tree[]): Int32 => length(a)
val j: AnyVal = { "v": 1, "kids": [{ "v": 2, "kids": [] }, { "v": 3, "kids": [] }] }
val r = Tree.fromJson(j)
if r is Tree then
  for(r["kids"], k => print("${k["v"]} ${lenP(r["kids"])}"))
"##;
    let want = vec!["4", "2 2", "3 2"];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, want);
    }
}

fn build_main_in(proj: &TempProject, main_src: &str) -> (bool, String) {
    let main_path = proj.path("main.lin");
    fs::write(&main_path, main_src).unwrap();
    let out = lin_cmd()
        .args(["build", &main_path, "-o", &proj.path("main.bin")])
        .current_dir(proj.path(""))
        .output()
        .expect("failed to invoke lin binary");
    (
        out.status.success(),
        format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout)),
    )
}

#[test]
fn test_thread_check_follows_an_imported_module_edited_between_builds_788() {
    let proj = TempProject::new("thread_cache_788", &[("state.lin", "export val bump = (): Int32 => 1\n")]);
    let main = format!(
        "import {{ print }} from \"std/io\"\nimport {{ async, await }} from \"std/async\"\nimport {{ bump }} from \"{}\"\nprint(await(async(() => bump())))\n",
        proj.path("state")
    );
    let (ok, msg) = build_main_in(&proj, &main);
    assert!(ok, "{msg}");
    fs::write(
        proj.path("state.lin"),
        "var hits = 0\nexport val bump = (): Int32 =>\n  hits = hits + 1\n  return hits\n",
    )
    .unwrap();
    let (ok, msg) = build_main_in(&proj, &main);
    assert!(!ok && msg.contains("runs on another thread"), "{msg}");
}

#[test]
fn test_stream_pipeline_builder_calls_run_on_the_calling_thread_788() {
    let src = r#"import { print } from "std/io"
import { await } from "std/async"
import { readStream, lines, promise } from "std/stream"
import { map } from "std/iter"
var reads = 0
val logPath = (): String =>
  reads = reads + 1
  return "/dev/null"
val p = readStream(logPath()).lines().map(l => 1).promise()
print(await(p))
print(reads)
"#;
    assert_eq!(run(src), vec!["null", "1"]);
    assert_eq!(run_rc_exact(src), vec!["null", "1"]);
    if let Some(asan) = run_asan_case_full(src, None, true, true, false) {
        assert_eq!(asan, vec!["null", "1"]);
    }
}

#[test]
fn test_exported_closure_over_var_is_shared_state_across_modules_788() {
    let proj = TempProject::new("thread_closure_788", &[(
        "counter.lin",
        "val makeCounter = (): (() => Int32) =>\n  var c = 0\n  return () =>\n    c = c + 1\n    return c\nexport val next = makeCounter()\nexport val twice = (): Int32 => next() + next()\n",
    )]);
    for call in ["next()", "twice()"] {
        let main = format!(
            "import {{ print }} from \"std/io\"\nimport {{ async, await }} from \"std/async\"\nimport {{ next, twice }} from \"{}\"\nprint(await(async(() => {call})))\n",
            proj.path("counter")
        );
        let (ok, msg) = build_main_in(&proj, &main);
        assert!(!ok && msg.contains("runs on another thread"), "{call}: {msg}");
    }
}

#[test]
fn test_shared_state_crosses_an_import_cycle_788() {
    let proj = TempProject::new("thread_cycle_788", &[
        (
            "a.lin",
            "import { fromB } from \"./b\"\nvar hits = 0\nexport val bumpA = (): Int32 =>\n  hits = hits + 1\n  return hits\nexport val useB = (): Int32 => fromB()\n",
        ),
        (
            "b.lin",
            "import { bumpA } from \"./a\"\nexport val fromB = (): Int32 => bumpA()\nexport val callsA = (): Int32 => bumpA()\n",
        ),
    ]);
    for (name, from) in [("bumpA", "a"), ("callsA", "b"), ("useB", "a")] {
        let main = format!(
            "import {{ print }} from \"std/io\"\nimport {{ async, await }} from \"std/async\"\nimport {{ {name} }} from \"{}\"\nprint(await(async(() => {name}())))\n",
            proj.path(from)
        );
        let (ok, msg) = build_main_in(&proj, &main);
        assert!(!ok && msg.contains("runs on another thread"), "{name}: {msg}");
    }
}

const READONLY_HEAD: &str = "import { print } from \"std/io\"\nimport { async, await, frozen } from \"std/async\"\nimport { length, push, slice, sort, at } from \"std/array\"\nimport { map, range, reduce, filter, for, find } from \"std/iter\"\nimport { toString } from \"std/string\"\ntype Cfg = { \"a\": Int32, \"b\": Int32 }\nval g: Int32[] = [1, 2, 3]\nval gg: Int32[][] = [[1], [2]]\nval cfg: Cfg = { \"a\": 1, \"b\": 2 }\nval m: { String: Int32 } = { \"a\": 1 }\n";

fn thread_reads(what: &str) -> String {
    format!("val p = async(() => {what})\nprint(await(p))\n")
}

// ADR-042 (#788c): a thread may read a module-level aggregate only if nothing in the program can mutate it.
#[test]
fn test_thread_reads_of_a_module_aggregate_are_rejected_when_it_is_mutated_788() {
    let read_g = thread_reads("g[0] + length(g)");
    let read_gg = thread_reads("gg[0][0] + length(gg)");
    let read_cfg = thread_reads("cfg[\"a\"]");
    let read_m = thread_reads("m[\"a\"] ?? 0");
    let cases: Vec<(&str, &str, &str)> = vec![
        ("push", "g.push(4)\n", "g"),
        ("element write", "g[0] = 9\n", "g"),
        ("alias", "val h = g\nh.push(1)\n", "g"),
        ("var alias", "var cur = g\ncur.push(1)\n", "g"),
        ("parameter alias", "val grow = (xs: Int32[]): Null => xs.push(1)\ngrow(g)\n", "g"),
        ("never-called function", "val adder = (x: Int32): Null => g.push(x)\n", "g"),
        ("returned alias", "val get = (): Int32[] => g\nget().push(1)\n", "g"),
        ("held in a container", "val boxes = [g]\nboxes[0].push(1)\n", "g"),
        ("callback", "[1, 2].for(x => g.push(x))\n", "g"),
        ("nested push", "gg[0].push(5)\n", "gg"),
        ("nested element write", "gg[0][0] = 5\n", "gg"),
        ("element taken first", "val inner = gg[1]\ninner[0] = 7\n", "gg"),
        ("field write", "cfg[\"a\"] = 5\n", "cfg"),
        ("map write", "val k: String = \"z\"\nm[k] = 5\n", "m"),
    ];
    for (name, mutation, global) in cases {
        let read = match global {
            "g" => &read_g,
            "gg" => &read_gg,
            "m" => &read_m,
            _ => &read_cfg,
        };
        let (ok, msg) = check_source(&format!("{READONLY_HEAD}{mutation}{read}"));
        assert!(
            !ok && msg.contains("runs on another thread") && msg.contains(&format!("`val {global}`")),
            "{name}: {msg}"
        );
    }
}

#[test]
fn test_thread_reads_of_an_unmutated_module_aggregate_are_allowed_788() {
    let src = format!(
        r#"{READONLY_HEAD}type Row = {{ "name": String, "n": Int32 }}
val rows: Row[] = [{{ "name": "a", "n": 3 }}, {{ "name": "b", "n": 1 }}]
val ages: {{ String: Int32 }} = {{ "ann": 30, "bob": 25 }}
val alias = g
val work = (k: Int32): Int32 =>
  return range(0, k).reduce(0, (acc, i) =>
    val copy = g.slice(0, 2)
    copy.push(i)
    val local: Int32[] = []
    local.push(alias[i % 3])
    val firstRow = rows[0]
    return acc + length(g) + g[i % 3] + gg[1][0] + cfg["b"] + length(copy) + length(local) + rows.filter(r => r["n"] > 1).length() + firstRow["n"] + (ages["ann"] ?? 0)
  )
val ps = range(0, 4).map(i => async(() => work(2000)))
val mine = work(2000)
print(mine)
ps.map(p => print(await(p)))
"#
    );
    let out = run(&src);
    assert_eq!(out.len(), 5, "{out:?}");
    assert!(out[1..].iter().all(|l| *l == out[0]), "{out:?}");
    assert_eq!(out[0], "93999");
    if let Some(asan) = run_asan_case_full(&src, None, true, true, false) {
        assert_eq!(asan, out);
    }
}

fn check_main_in(proj: &TempProject, main_src: &str) -> (bool, String) {
    let main_path = proj.path("main.lin");
    fs::write(&main_path, main_src).unwrap();
    let out = lin_cmd()
        .args(["check", &main_path])
        .current_dir(proj.path(""))
        .output()
        .expect("failed to invoke lin binary");
    (
        out.status.success(),
        format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout)),
    )
}

const SHARED_TABLES_LIB: &str = "export type Row = { \"name\": String, \"n\": Int32 }\n\
     export val table: Int32[] = [1, 2, 3]\n\
     export val rows: Row[] = [{ \"name\": \"a\", \"n\": 1 }]\n\
     export val readTable = (): Int32 => table[0] + rows[0][\"n\"]\n";

fn shared_tables_main(proj: &TempProject, mutation: &str, thread_body: &str) -> String {
    format!(
        "import {{ print }} from \"std/io\"\nimport {{ async, await }} from \"std/async\"\nimport {{ push, length }} from \"std/array\"\nimport {{ for }} from \"std/iter\"\nimport {{ Row, table, rows, readTable }} from \"{}\"\n{mutation}val p = async(() => {thread_body})\nprint(await(p))\n",
        proj.path("lib")
    )
}

#[test]
fn test_cross_module_thread_reads_follow_mutation_anywhere_in_the_program_788() {
    // A mutation in the defining module, in the importer, in a third module, through a parameter
    // alias and through a nested element each make the thread's read an error.
    let proj = TempProject::new(
        "thread_ro_xmod_788",
        &[
            (
                "lib.lin",
                "import { push } from \"std/array\"\n\
                 export type Row = { \"name\": String, \"n\": Int32 }\n\
                 export val table: Int32[] = [1, 2, 3]\n\
                 export val rows: Row[] = [{ \"name\": \"a\", \"n\": 1 }]\n\
                 export val readTable = (): Int32 => table[0] + rows[0][\"n\"]\n",
            ),
            (
                "grows.lin",
                "import { push } from \"std/array\"\nimport { table } from \"./lib\"\nexport val grow = (): Null => table.push(4)\n",
            ),
            (
                "bumps.lin",
                "import { Row } from \"./lib\"\nexport val bump = (xs: Row[]): Null =>\n  xs[0][\"n\"] = 7\n  null\n",
            ),
        ],
    );
    let grows = proj.path("grows");
    let bumps = proj.path("bumps");
    let cases: Vec<(&str, String, &str, &str)> = vec![
        ("importer push", "table.push(9)\n".to_string(), "table[0]", "table"),
        ("importer element write", "table[1] = 9\n".to_string(), "length(table)", "table"),
        ("importer nested write", "rows[0][\"n\"] = 5\n".to_string(), "rows[0][\"n\"]", "rows"),
        ("function reaching it", "rows[0][\"n\"] = 5\n".to_string(), "readTable()", "rows"),
        (
            "other module, never called",
            format!("import {{ grow }} from \"{grows}\"\n"),
            "table[0]",
            "table",
        ),
        (
            "parameter alias in another module",
            format!("import {{ bump }} from \"{bumps}\"\nbump(rows)\n"),
            "readTable()",
            "rows",
        ),
        ("alias then write", "val r0 = rows[0]\nr0[\"n\"] = 3\n".to_string(), "readTable()", "rows"),
        ("callback", "[1].for(x => table.push(x))\n".to_string(), "table[0]", "table"),
    ];
    for (name, mutation, read, global) in cases {
        let (ok, msg) = check_main_in(&proj, &shared_tables_main(&proj, &mutation, read));
        assert!(
            !ok && msg.contains("runs on another thread") && msg.contains(&format!("`{global}`")),
            "{name}: {msg}"
        );
    }
    // Reading without mutating, directly and through a function of the defining module, is fine.
    let main = shared_tables_main(&proj, "", "table[0] + length(table) + readTable() + rows[0][\"n\"]");
    assert_eq!(run_in(&proj, &main), vec!["7"]);
}

fn run_in(proj: &TempProject, main_src: &str) -> Vec<String> {
    let main_path = proj.path("main.lin");
    fs::write(&main_path, main_src).unwrap();
    let out = lin_cmd()
        .args(["build", &main_path, "-o", &proj.path("main.bin")])
        .current_dir(proj.path(""))
        .output()
        .expect("failed to invoke lin binary");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let run = Command::new(proj.path("main.bin")).output().expect("failed to run the program");
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    String::from_utf8_lossy(&run.stdout).lines().map(|l| l.to_string()).collect()
}

#[test]
fn test_thread_read_check_sees_a_mutation_added_to_another_module_between_builds_788() {
    // The importer and the defining module are unchanged and cached; only a third module is edited.
    let proj = TempProject::new(
        "thread_ro_cache_788",
        &[
            ("lib.lin", SHARED_TABLES_LIB),
            ("other.lin", "export val noop = (): Int32 => 1\n"),
        ],
    );
    let main = format!(
        "import {{ print }} from \"std/io\"\nimport {{ async, await }} from \"std/async\"\nimport {{ table }} from \"{}\"\nimport {{ noop }} from \"{}\"\nprint(await(async(() => table[0] + noop())))\n",
        proj.path("lib"),
        proj.path("other")
    );
    let (ok, msg) = build_main_in(&proj, &main);
    assert!(ok, "{msg}");
    let (ok, msg) = build_main_in(&proj, &main);
    assert!(ok, "{msg}");
    fs::write(
        proj.path("other.lin"),
        format!(
            "import {{ push }} from \"std/array\"\nimport {{ table }} from \"{}\"\nexport val noop = (): Int32 =>\n  table.push(1)\n  return 1\n",
            proj.path("lib")
        ),
    )
    .unwrap();
    let (ok, msg) = build_main_in(&proj, &main);
    assert!(!ok && msg.contains("runs on another thread") && msg.contains("`table`"), "{msg}");
}

// Real threads reading imported tables nothing mutates, under ASan and the exact-RC verifier.
#[test]
fn test_threads_share_read_only_imported_tables_under_asan_788() {
    let lib = "import { push } from \"std/array\"\n\
         export type Row = { \"name\": String, \"tags\": String[] }\n\
         val build = (): Row[] =>\n  val out: Row[] = []\n  out.push({ \"name\": \"a\", \"tags\": [\"x\", \"y\"] })\n  out.push({ \"name\": \"b\", \"tags\": [\"z\"] })\n  return out\n\
         export val rows: Row[] = build()\n\
         export val weights: { String: Int32 } = { \"a\": 3, \"b\": 4 }\n\
         export val primes: Int32[] = [2, 3, 5, 7, 11]\n";
    let main = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { length } from "std/array"
import { map, range, reduce } from "std/iter"
import { toString } from "std/string"
import { rows, weights, primes } from "./{LIB}"
val work = (): Int64 =>
  return range(0, 50000).reduce(0, (acc: Int64, i: Int32): Int64 =>
    val r = rows[i % 2]
    val keep = [r["tags"], r["tags"], rows[0]["tags"]]
    return acc + keep.length() + length(r["tags"]) + (weights[r["name"]] ?? 0) + primes[i % 5]
  )
val ps = range(0, 4).map(i => async(work))
print(toString(ps.map(p => await(p))))
"#;
    if let Some(out) = run_asan_case_full(main, Some(lib), true, true, false) {
        assert_eq!(out.len(), 1, "{out:?}");
        let first = out[0].trim_matches(|c| c == '[' || c == ']').split(", ").map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(first.len(), 4, "{out:?}");
        assert!(first.iter().all(|v| *v == first[0]), "{out:?}");
    }
}

// The analysis fails closed on aliasing it cannot see directly: values reached through a called
// function's result and through a closure built by a call.
#[test]
fn test_thread_reads_reach_aliases_through_calls_and_closures_788() {
    let head = "import { print } from \"std/io\"\nimport { async, await } from \"std/async\"\nimport { push } from \"std/array\"\nval g: Int32[] = [1, 2, 3]\nval getG = (): Int32[] => g\n";
    let rejected = [
        // the global's initialiser calls a function that returns another global
        ("val h: Int32[] = getG()\ng.push(4)\nval p = async(() => h[0])\nprint(await(p))\n", "`h`"),
        // a closure built by a call over a global the program mutates
        (
            "val lookup = (xs: Int32[]) => () => xs[0]\nval f = lookup(g)\ng.push(4)\nval p = async(f)\nprint(await(p))\n",
            "`f`",
        ),
        (
            "val lookup = (xs: Int32[]) => () => xs[0]\nval f = lookup(g)\ng.push(4)\nval p = async(() => f())\nprint(await(p))\n",
            "`f`",
        ),
        // the closure itself writes the captured global
        (
            "val adder = (xs: Int32[]) => () => xs.push(1)\nval f = adder(g)\nval p = async(f)\nprint(await(p))\n",
            "`f`",
        ),
        // the closure reads a different global its builder returns it from
        (
            "val mk = () => () => g[0]\nval f = mk()\ng.push(4)\nval p = async(f)\nprint(await(p))\n",
            "`f`",
        ),
    ];
    for (body, want) in rejected {
        let (ok, msg) = check_source(&format!("{head}{body}"));
        assert!(!ok && msg.contains("runs on another thread") && msg.contains(want), "{body}\n{msg}");
    }
    let accepted = [
        "val h: Int32[] = getG()\nval p = async(() => h[0])\nprint(await(p))\n",
        "val lookup = (xs: Int32[]) => () => xs[0]\nval f = lookup(g)\nval p = async(f)\nprint(await(p))\n",
    ];
    for body in accepted {
        let (ok, msg) = check_source(&format!("{head}{body}"));
        assert!(ok, "{body}\n{msg}");
    }
}

/// Far more tasks wait on tasks at once than there are threads kept parked: each still gets a
/// thread, so none is queued behind one that is waiting for it.
#[test]
fn test_async_tasks_awaiting_tasks_do_not_deadlock() {
    let out = run_with_timeout(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, reduce } from "std/iter"
import { async, await } from "std/async"

val value = (r: Int32 | Error): Int32 => if r is Int32 then r else -1000000

val tree = (depth: Int32): Int32 =>
  if depth == 0 then return 1
  val d = depth - 1
  val left = async(() => tree(d))
  val right = async(() => tree(d))
  return value(await(left)) + value(await(right))

val chain = (n: Int32): Int32 =>
  if n == 0 then return 0
  val m = n - 1
  return 1 + value(await(async(() => chain(m))))

range(0, 3).for(i => print("${tree(8)} ${chain(300)}"))
"#, "async_nested", 120);
    assert_eq!(out, "256 300\n256 300\n256 300\n");
}

/// A fault reaches the `await` of its own task and no later task on the same thread.
#[test]
fn test_async_fault_stays_with_its_task() {
    let out = run(r#"import { print } from "std/io"
import { range, for, reduce } from "std/iter"
import { async, await } from "std/async"

val xs: Int32[] = [7]
val bad = range(0, 500).reduce(0, (wrong, i) =>
  val index = if i % 3 == 0 then 5 else 0
  val r = await(async(() => xs[index]))
  val ok = if r is Error then i % 3 == 0 else i % 3 != 0
  return if ok then wrong else wrong + 1)
print("${bad}")
"#);
    assert_eq!(out, ["0"]);
}

/// `race`, `timeout` and `parallel` over tasks that settle at different times.
#[test]
fn test_async_waiting_wakes_on_settlement() {
    let out = run_with_timeout(r#"import { print } from "std/io"
import { range, for, map, reduce } from "std/iter"
import { async, await, race, timeout, parallel } from "std/async"
import { sleep } from "std/time"

val after = (ms: Int32, v: Int32): Int32 =>
  sleep(ms)
  return v

val slow = async(() => after(400, 1))
val fast = async(() => after(20, 2))
print("${await(race([slow, fast]))}")
print("${await(timeout(async(() => after(400, 3)), 10))}")
print("${await(timeout(async(() => after(10, 4)), 5000))}")
print("${parallel([slow, fast])}")
range(0, 200).for(i =>
  val won = await(race([async(() => i), async(() => i)]))
  if won != i then print("wrong ${won}"))
val running = async(() => after(60000, 5))
print("done")
"#, "async_waiting", 30);
    assert_eq!(out, "2\nnull\n4\n[1, 2]\ndone\n");
}

// A thread parked between tasks takes no signal, so one sent while the program is handling the last
// stays pending for the next `waitSignal`.
#[cfg(unix)]
#[test]
fn test_a_second_signal_waits_while_the_first_is_handled_after_async() {
    let out = run(r#"
import { print } from "std/io"
import { async, await } from "std/async"
import { sleep } from "std/time"
import { waitSignal } from "std/signal"
import { exec } from "std/process"

print("task ${async(() => 1).await()}")
// The signals are sent by a process left behind by the shell, whose parent is this program.
exec("sh", ["-c", "(sleep 0.3; kill -15 $PPID; sleep 0.2; kill -15 $PPID) >/dev/null 2>&1 &"])
print("got ${waitSignal(15)}")
sleep(600)
print("got ${waitSignal(15)}")
"#);
    assert_eq!(out, vec!["task 1", "got 15", "got 15"]);
}

// An await that may hand the result over leaves every other holder of the value with its own.
#[test]
fn test_await_result_is_independent_of_everything_else_that_holds_it() {
    let out = run(r#"
import { print } from "std/io"
import { async, await, race, threadPool, poolAsync } from "std/async"
import { push } from "std/array"
import { toString } from "std/string"

val global = [1, 2]

val twice = (): Null =>
  val p = async(() => [1, 2])
  val a = p.await()
  if a is Int32[] then a.push(3)
  val b = p.await()
  if b is Int32[] then b.push(4)
  print("twice ${a.toString()} ${b.toString()}")

val alsoInAList = (): Null =>
  val p = async(() => [1, 2])
  val held = [p]
  val a = p.await()
  if a is Int32[] then a.push(3)
  val b = held[0].await()
  print("held ${a.toString()} ${b.toString()}")

val fromAGlobal = (): Null =>
  val p = async(() => global)
  val a = p.await()
  if a is Int32[] then a.push(3)
  print("global ${a.toString()} ${global.toString()}")

val insideAGlobal = (): Null =>
  val p = async(() => { "xs": global })
  val a = p.await()
  if a is { "xs": Int32[] } then
    val xs = a["xs"] ?? []
    xs.push(3)
  print("inside ${a.toString()} ${global.toString()}")

val oneListTwice = (): Null =>
  val p = async(() =>
    val x = [1]
    return [x, x]
  )
  val a = p.await()
  if a is Int32[][] then a[0].push(2)
  print("shared ${a.toString()}")

val dropped = (): Null =>
  val p = async(() => ["never awaited"])
  print("dropped")

val faulted = (): Null =>
  val p = async(() =>
    val xs = [1]
    return [xs[5]]
  )
  match p.await()
    is Error => print("faulted")
    else => print("no fault")

val nested = (): Null =>
  val p = async(() => async(() => ["deep"]))
  print("nested ${p.await().toString()}")

val raced = (): Null =>
  val p = race([async(() => ["first"])])
  print("raced ${p.await().toString()}")

val pooled = (): Null =>
  val pool = threadPool(2)
  val p = pool.poolAsync(() => { "name": "pooled", "tags": ["a", "b"] })
  print(p.await().toString())

twice()
alsoInAList()
fromAGlobal()
insideAGlobal()
oneListTwice()
dropped()
faulted()
nested()
raced()
pooled()
"#);
    assert_eq!(out, vec![
        "twice [1, 2, 3] [1, 2, 4]",
        "held [1, 2, 3] [1, 2]",
        "global [1, 2, 3] [1, 2]",
        r#"inside {"xs": [1, 2, 3]} [1, 2]"#,
        "shared [[1, 2], [1]]",
        "dropped",
        "faulted",
        r#"nested ["deep"]"#,
        r#"raced ["first"]"#,
        r#"{"name": "pooled", "tags": ["a", "b"]}"#,
    ]);
}

// The last await of a promise takes a result that nothing else holds instead of copying it.
#[test]
fn test_last_await_does_not_copy_the_result() {
    let program = |body: &str| format!(r#"
import {{ print }} from "std/io"
import {{ async, await }} from "std/async"
import {{ range, map }} from "std/iter"
import {{ length }} from "std/array"
import {{ toString }} from "std/string"

type Row = {{ "id": Int32, "name": String }}

val once = (): Null =>
  val p = async(() => range(0, 1000).map(i => {{ "id": i, "name": "row ${{i}}" }}))
{body}

once()
"#);
    let last = program(r#"  match p.await()
    is Error => print("failed")
    else => print("done")"#);
    let kept = program(r#"  match p.await()
    is Error => print("failed")
    else => print("done")
  match p.await()
    is Error => print("failed")
    else => null"#);
    let Some((live, moved)) = leak_counts_with_leak_runtime_env(&last, "await_last", &[]) else { return };
    let Some((live_kept, copied)) = leak_counts_with_leak_runtime_env(&kept, "await_kept", &[]) else { return };
    // The thread that stays parked for the next task holds a little: none of it grows with the rows.
    assert!(live < 10 && live == live_kept, "leaked: {live} and {live_kept}");
    // Twice awaited: the rows are built once, copied by the first await and handed over by the last.
    assert!(moved < 2600, "last await copied: {moved} allocations");
    assert!(copied > moved + 1500, "the first of two awaits must copy: {copied} against {moved}");
}

// A capture or a message that is handed to the other thread leaves every other holder with its own.
#[test]
fn test_values_sent_to_a_thread_are_independent_of_everything_else_that_holds_them() {
    let out = run(r#"
import { print } from "std/io"
import { async, await, parallel, retry, threadPool, poolAsync, worker, request, message, close } from "std/async"
import { push, length } from "std/array"
import { range, map, reduce } from "std/iter"
import { toString } from "std/string"

type Row = { "id": Int32, "name": String }

val rows = (): Row[] => range(0, 3).map(i => { "id": i, "name": "row ${i}" })

val ids = (xs: Row[]): Int32 => xs.reduce(0, (a, r) => a + r["id"])

val grow = (xs: Int32[]): Int32 =>
  xs.push(9)
  return xs.length()

val show = (got: Int32 | Error): String =>
  return match got
    is Error => "error"
    else => got.toString()

val usedAfter = (): Null =>
  val xs = [1]
  val p = async(() => grow(xs))
  print("after ${show(p.await())} ${xs.toString()}")

val twoThunks = (): Null =>
  val xs = [1]
  val a = async(() => grow(xs))
  val b = async(() => grow(xs))
  print("two ${show(a.await())} ${show(b.await())}")

val sameThunkAgain = (): Null =>
  val xs = [1]
  val f = () => grow(xs)
  val a = async(f)
  val b = async(f)
  print("again ${show(a.await())} ${show(b.await())}")

val inALoop = (): Null =>
  val xs = [1]
  val ps = range(0, 3).map(i => async(() => grow(xs)))
  print("loop ${ps.map(p => show(p.await())).toString()}")

val retried = (): Null =>
  val xs = [1]
  val p = retry(() => grow(xs), 3)
  print("retry ${show(p.await())}")

val aParameter = (xs: Int32[]): Null =>
  val p = async(() => grow(xs))
  print("param ${show(p.await())}")

val heldInAList = (): Null =>
  val xs = [1]
  val held = [xs]
  val p = async(() => grow(xs))
  print("held ${show(p.await())} ${held.toString()}")

val oneThingTwice = (): Null =>
  val x = [1]
  val both = [x, x]
  val p = async(() =>
    both[0].push(2)
    return both.toString()
  )
  match p.await()
    is Error => print("failed")
    else => print("twice kept")

val dropped = (): Null =>
  val xs = rows()
  val p = async(() => ids(xs))
  print("dropped")

val everyKind = (): Null =>
  val records = rows()
  val record = { "id": 7, "name": "seven ${1}" }
  var building: { String: Int32 } = {}
  building["a ${1}"] = 1
  val dict = building
  val text = "text ${2}"
  val numbers = [1, 2, 3]
  val p = async(() => "${ids(records)} ${record["name"]} ${dict.toString()} ${text} ${numbers.length()}")
  match p.await()
    is Error => print("failed")
    else => print("kinds sent")

val pooled = (): Null =>
  val pool = threadPool(2)
  val xs = rows()
  val p = pool.poolAsync(() => ids(xs))
  print("pooled ${show(p.await())}")

val asked = (): Null =>
  val w = worker((xs: Int32[]) => grow(xs), () => null)
  val kept = [1]
  val a = w.request(kept)
  print("kept ${show(a)} ${kept.toString()}")
  val held = [[1]]
  val b = w.request(held[0])
  print("element ${show(b)} ${held.toString()}")
  val xs = [1, 2]
  print("last ${show(w.request(xs))}")
  val ys = [1, 2, 3]
  w.message(ys)
  val zs = [1]
  print("then ${show(w.request(zs))}")
  w.close()

val askedForMaps = (): Null =>
  val w = worker((m: { String: Int32 }) => m.toString(), () => null)
  var building: { String: Int32 } = {}
  building["k"] = 1
  val m = building
  print("map ${w.request(m).toString()}")
  w.close()

usedAfter()
twoThunks()
sameThunkAgain()
inALoop()
retried()
aParameter([1])
heldInAList()
oneThingTwice()
dropped()
everyKind()
pooled()
asked()
askedForMaps()
"#);
    assert_eq!(out, vec![
        "after 2 [1]",
        "two 2 2",
        "again 2 2",
        r#"loop ["2", "2", "2"]"#,
        "retry 2",
        "param 2",
        "held 2 [[1]]",
        "twice kept",
        "dropped",
        "kinds sent",
        "pooled 3",
        "kept 2 [1]",
        "element 2 [[1]]",
        "last 3",
        "then 2",
        r#"map {"k": 1}"#,
    ]);
}

// Data built for a thunk or a worker and not used again is moved there, not copied.
#[test]
fn test_data_sent_and_not_used_again_is_not_copied() {
    let program = |send: &str| format!(r#"
import {{ print }} from "std/io"
import {{ async, await, worker, request, close, Worker }} from "std/async"
import {{ range, map }} from "std/iter"
import {{ length }} from "std/array"

type Row = {{ "id": Int32, "name": String }}

val once = (w: Worker<Row[], Int32>): Null =>
  val xs = range(0, 1000).map(i => {{ "id": i, "name": "row ${{i}}" }})
{send}

val w = worker((xs: Row[]) => xs.length(), () => null)
once(w)
w.close()
"#);
    for (tag, send) in [
        ("async", "  val p = async(() => xs.length())\n  match p.await()\n    is Error => print(\"failed\")\n    else => print(\"done\")"),
        ("request", "  match w.request(xs)\n    is Error => print(\"failed\")\n    else => print(\"done\")"),
    ] {
        let moved = program(send);
        let copied = program(&format!("{send}\n  print(\"${{xs.length()}}\")"));
        let Some((live, moved)) = leak_counts_with_leak_runtime_env(&moved, &format!("{tag}_moved"), &[]) else { return };
        let Some((live_copied, copied)) = leak_counts_with_leak_runtime_env(&copied, &format!("{tag}_copied"), &[]) else { return };
        assert!(live < 10 && live == live_copied, "{tag} leaked: {live} and {live_copied}");
        assert!(moved < 2600, "{tag} copied: {moved} allocations");
        assert!(copied > moved + 1500, "{tag} must copy a list used again: {copied} against {moved}");
    }
}

// A record held in a `Shared` cell is the value `withLock` hands to its callback, so a write there is
// kept; it used to reach a copy read out of a map.
#[test]
fn test_with_lock_writes_to_a_shared_record_are_kept() {
    let out = run(r#"
import { print } from "std/io"
import { shared, get, set, withLock, threadPool, poolAsync, await } from "std/async"
import { map, range, for } from "std/iter"
import { push } from "std/array"

type Row = { "n": Int32, "label": String, "tags": String[], "inner": { "x": Int32 } }

val s = shared({ "n": 0, "label": "start", "tags": ["a"], "inner": { "x": 1 } })
s.withLock(r =>
  r["label"] = "written"
  r["inner"]["x"] = 2
  r["tags"].push("b")
  return null)
print("${s.get()}")
val before = s.get()
var held = s.get()
s.withLock(r =>
  held = r
  return null)
s.set({ "n": 5, "label": "next", "tags": [], "inner": { "x": 3 } })
print("${held["label"]} ${before["label"]} ${s.get()["label"]}")

val pool = threadPool(4)
val tasks = range(0, 8).map(t => pool.poolAsync(() =>
  range(0, 500).for(i =>
    s.withLock(r =>
      r["n"] = r["n"] + 1
      r["label"] = "t${i}"
      return null))
  return s.get()))
tasks.for(p =>
  val done = p.await())
print("${s.get()["n"]}")
"#);
    assert_eq!(out, vec![
        r#"{"n": 0, "label": "written", "tags": ["a", "b"], "inner": {"x": 2}}"#,
        "written written next",
        "4005",
    ]);
}

#[test]
fn test_records_cross_threads_without_becoming_maps() {
    let source = r#"
import { print } from "std/io"
import { worker, message, request, close, shared, get, set } from "std/async"
import { keys } from "std/object"

type Node = { "v": Int32, "next": Node | Null }
type Row = { "id": Int64, "name": String, "tags": String[], "attrs": { String: Int32 }, "note": String | Null, "inner": { "x": Float64 }, "chain": Node }

val row: Row = { "id": 7, "name": "seven", "tags": ["t"], "attrs": { "a": 1 }, "note": null, "inner": { "x": 0.5 }, "chain": { "v": 1, "next": { "v": 2, "next": null } } }
val w = worker((r: Row): Row => r, () => null)
w.message(row)
val back = w.request(row)
if !(back is Error) then
  print("${back}")
  print("${back.keys()} ${back == row} ${back is Row}")
w.close()

val s = shared(row)
s.set(row)
print("${s.get() == row}")
"#;
    assert_eq!(run(source), vec![
        r#"{"id": 7, "name": "seven", "tags": ["t"], "attrs": {"a": 1}, "note": null, "inner": {"x": 0.5}, "chain": {"v": 1, "next": {"v": 2, "next": null}}}"#,
        r#"["id", "name", "tags", "attrs", "note", "inner", "chain"] true true"#,
        "true",
    ]);
    let ir = build_ir(source);
    for intrinsic in ["request", "message", "shared", "set"] {
        let calls: Vec<&str> = ir
            .split("\ndefine ")
            .filter(|f| f.lines().next().unwrap_or("").contains(&format!("\"{intrinsic}$SObj")))
            .collect();
        assert!(!calls.is_empty(), "no `{intrinsic}` wrapper for a record in the IR");
        assert!(calls.iter().all(|f| !f.contains("@lin_map_alloc")), "`{intrinsic}` builds a map from a record");
    }
}

#[test]
fn test_parallel_tasks_have_private_copies_of_lists_of_flat_records() {
    let source = r#"
import { print } from "std/io"
import { parallel } from "std/async"
import { range, map } from "std/iter"
import { slice, push, length } from "std/array"

type Item = { "id": Int32, "qty": Int32 }

val items: Item[] = range(0, 3000).map(i => { "id": i, "qty": 1 })
val nums: Int32[] = range(0, 100).map(i => i)

val bump = (part: Item[], by: Int32): Int32 =>
  range(0, part.length()).for(i => part[i]["qty"] = part[i]["qty"] + by)
  part.push({ "id": by, "qty": by })
  return range(0, part.length()).reduce(0, (acc: Int32, i: Int32): Int32 => acc + part[i]["qty"])

val run = (): Null =>
  val local: Item[] = range(0, 3000).map(i => { "id": i, "qty": 1 })
  val head = local.slice(0, 2000)
  val tail = local.slice(1000, 3000)
  val shared = items.slice(1000, 3000)
  val ns = nums.slice(10, 20)
  val suffix = "s"
  val thunk = () => bump(shared, 3)
  print(toString(parallel([() => bump(head, 1), () => bump(tail, 2), () => bump(local, 4), thunk, thunk])))
  print(toString(parallel([() => "${ns[0]}${suffix}", () => "${ns.length()}${suffix}"])))
  head[0]["qty"] = 100
  items[1000]["qty"] = 7
  print("${head[0]["qty"]} ${local[0]["qty"]} ${tail[0]["qty"]} ${shared[0]["qty"]} ${items[1000]["qty"]} ${local.length()} ${head.length()}")

run()
"#;
    let source = format!("import {{ toString }} from \"std/string\"\nimport {{ for, reduce }} from \"std/iter\"{source}");
    assert_eq!(run(&source), vec![
        "[4001, 6002, 15004, 8003, 8003]",
        r#"["10s", "10s"]"#,
        "100 100 1 7 7 3000 2000",
    ]);
}

#[test]
fn test_parallel_results_that_are_the_captured_lists_are_independent() {
    let source = r#"
import { print } from "std/io"
import { parallel, async, await } from "std/async"
import { range, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

type Item = { "id": Int32 }

val run = (): Null =>
  val xs: Item[] = range(0, 3).map(i => { "id": i })
  val never = async(() => xs)
  val got = parallel([() => xs, () => xs])
  xs[0]["id"] = 50
  xs.push({ "id": 3 })
  val a = got[0]
  val b = got[1]
  if !(a is Error) then
    if !(b is Error) then
      a[1]["id"] = 9
      a.push({ "id": 4 })
      print("${a} ${b} ${xs}")

run()
"#;
    assert_eq!(run(source), vec![
        r#"[{"id": 0}, {"id": 9}, {"id": 2}, {"id": 4}] [{"id": 0}, {"id": 1}, {"id": 2}] [{"id": 50}, {"id": 1}, {"id": 2}, {"id": 3}]"#,
    ]);
}

#[test]
fn test_parallel_captures_of_nested_and_union_values_and_a_faulting_task() {
    let source = r#"
import { print } from "std/io"
import { parallel } from "std/async"
import { range, map } from "std/iter"
import { slice, push, length } from "std/array"
import { toString } from "std/string"

type Flat = { "n": Int32 }
type Deep = { "name": String, "tags": String[], "attrs": { String: Int32 }, "note": Int32 | String }

val run = (): Null =>
  val flat: Flat[] = range(0, 4).map(i => { "n": i })
  val deep: Deep[] = [{ "name": "a", "tags": ["t"], "attrs": { "k": 1 }, "note": "x" }, { "name": "b", "tags": [], "attrs": {}, "note": 2 }]
  val mixed: (Flat | String)[] = [{ "n": 1 }, "one"]
  val words = ["p", "q"]
  val part = flat.slice(1, 3)
  val out = parallel([
    () => toString(part),
    () => part[9]["n"],
    () => "${deep} ${mixed} ${words}",
    () => part.length()
  ])
  print(toString(out[0]))
  print("${out[1] is Error}")
  print(toString(out[2]))
  print(toString(out[3]))
  print(toString(part))

run()
"#;
    assert_eq!(run(source), vec![
        r#"[{"n": 1}, {"n": 2}]"#,
        "true",
        r#"[{"name": "a", "tags": ["t"], "attrs": {"k": 1}, "note": "x"}, {"name": "b", "tags": [], "attrs": {}, "note": 2}] [{"n": 1}, "one"] ["p", "q"]"#,
        "2",
        r#"[{"n": 1}, {"n": 2}]"#,
    ]);
}

/// Build and run `source`, expecting a segmentation fault: what it wrote to stderr.
#[cfg(target_os = "linux")]
fn segfault_stderr(source: &str) -> String {
    use std::os::unix::process::ExitStatusExt;
    let bin_path = compiled_ok(lin_cmd(), source);
    let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
    assert_eq!(out.status.signal(), Some(11), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stderr).into_owned()
}

// A sanitiser reports faults itself, and the runtime leaves its handler in place.
#[cfg(target_os = "linux")]
#[test]
fn test_stack_overflow_says_so_on_every_kind_of_thread() {
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let decls = r#"import { print } from "std/io"
import { async, await, threadPool, poolAsync, worker, request } from "std/async"
val walk = (n: Int32): Int32 =>
  val a = [n]
  val below = walk(n + 1)
  return below + a[0]
"#;
    for use_it in [
        "print(walk(0))",
        "val first = await(async(() => 1))\nprint(await(async(() => walk(0))))",
        "print(await(poolAsync(threadPool(2), () => walk(0))))",
        "val w = worker((n: Int32): Int32 => walk(n), () => null)\nprint(w.request(1))",
    ] {
        let stderr = segfault_stderr(&format!("{decls}{use_it}\n"));
        assert!(stderr.starts_with("Runtime error: stack overflow:"), "{use_it}: {stderr:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn test_other_segfault_is_not_called_a_stack_overflow() {
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let dir = workspace_root().join("target");
    let (c, object, lib) =
        (dir.join("lin_test_wild.c"), dir.join("lin_test_wild.o"), dir.join("lin_test_wild.a"));
    std::fs::write(&c, "int lin_test_wild(long at) { return *(volatile int *)at; }\n").unwrap();
    let built = std::process::Command::new("cc").args(["-c", "-fPIC", "-o"]).arg(&object).arg(&c).status();
    assert!(built.expect("cc").success());
    let archived = std::process::Command::new("ar").arg("rcs").arg(&lib).arg(&object).status();
    assert!(archived.expect("ar").success());
    let decls = format!(
        "import {{ print }} from \"std/io\"\nimport {{ async, await }} from \"std/async\"\n\
         import foreign \"{}\"\n  val lin_test_wild: (Int64) => Int32\n",
        lib.display()
    );
    for use_it in ["print(lin_test_wild(16i64))", "print(await(async(() => lin_test_wild(16i64))))"] {
        assert_eq!(segfault_stderr(&format!("{decls}{use_it}\n")), "", "{use_it}");
    }
}

const G_HEAD: &str = "import { print } from \"std/io\"\nimport { async, await } from \"std/async\"\nimport { push, length } from \"std/array\"\ntype Day = { \"year\": Int32 }\nval g: Day[] = [{ \"year\": 2026 }]\nval bump = (d: Day[]): Null => d.push({ \"year\": 1 })\nval p = async(() => length(g))\nprint(await(p))\n";

// A constant is refused only when it can reach the call the analysis cannot resolve.
#[test]
fn test_a_thread_reads_a_constant_which_no_unresolved_call_can_reach() {
    let library = r#"import { findMap } from "std/iter"

val search = (entries: AnyVal[], open: (AnyVal) => Null): Null =>
  entries.findMap(entry => open(entry["name"]))

export val quiet = (): Null => null
"#;
    let util = r#"import { quiet } from "./library"

export type Day = { "year": Int32 }
export val TODAY: Day = { "year": 2026 }
"#;
    let main = r#"import { async, await } from "std/async"
import { print } from "std/io"
import { TODAY } from "./util"

val yearOf = (): Int32 => TODAY["year"]
val show = (x: AnyVal): Null => print(x)
val box = { "f": show }
box["f"](1)

val read = await(async(() => yearOf()))
print("${read}")
"#;
    let proj = TempProject::new("unreachable_constant", &[("main.lin", main), ("util.lin", util), ("library.lin", library)]);
    let out = lin_cmd().args(["run", &proj.path("main.lin")]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1\n2026\n", "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn test_a_thread_read_is_refused_when_the_value_reaches_an_unresolved_call() {
    let unresolved = "val box = { \"f\": bump }\nval u = box[\"f\"]\n";
    let cases = [
        ("argument", format!("{unresolved}u(g)\n")),
        ("in a record", format!("{unresolved}val h = {{ \"v\": g }}\nu(h[\"v\"])\n")),
        ("in a list", format!("{unresolved}val h = [g]\nu(h[0])\n")),
        ("in a map", format!("{unresolved}val m: {{ String: Day[] }} = {{ \"a\": g }}\nu(m[\"a\"] ?? [])\n")),
        ("through a var", format!("{unresolved}var v = g\nu(v)\n")),
        ("as AnyVal", "val w = (d: AnyVal): Null => print(d)\nval box = { \"f\": w }\nbox[\"f\"](g)\n".to_string()),
        ("a closure which captures it", "val run = (t: () => Day[]): Null => bump(t())\nval box = { \"f\": run }\nbox[\"f\"](() => g)\n".to_string()),
        ("a closure which returns it", "val box = { \"f\": () => g }\nbump(box[\"f\"]())\n".to_string()),
        ("a closure's result in a callback", "val box = { \"f\": () => g }\nval each = (cb: (Day[]) => Null): Null => cb(box[\"f\"]())\neach(d => bump(d))\n".to_string()),
    ];
    for (name, body) in cases {
        let (ok, msg) = check_source(&format!("{G_HEAD}{body}"));
        assert!(!ok && msg.contains("the program mutates `g`"), "{name}: {msg}");
    }
}

#[test]
fn test_a_thread_read_is_refused_when_the_value_reaches_an_unresolved_call_in_another_module() {
    let lib = r#"export val call = (run: (AnyVal) => Null, value: AnyVal): Null =>
  val box = { "f": run }
  box["f"](value)

export val hand = (supply: () => Int32[][]): () => Int32[][] =>
  val box = { "f": supply }
  return box["f"]
"#;
    let head = "import { print } from \"std/io\"\nimport { async, await } from \"std/async\"\nimport { push, length } from \"std/array\"\nimport { call, hand } from \"./lib\"\nval g: Int32[][] = [[1]]\nval p = async(() => length(g))\nprint(await(p))\n";
    for (name, body) in [
        ("argument", "call(x => print(x), g)\n"),
        ("closure", "hand(() => g)()[0].push(2)\n"),
    ] {
        let proj = TempProject::new("unresolved_in_lib", &[("main.lin", &format!("{head}{body}")), ("lib.lin", lib)]);
        let out = lin_cmd().args(["check", &proj.path("main.lin")]).output().unwrap();
        let msg = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && msg.contains("the program mutates `g`"), "{name}: {msg}");
    }
}
