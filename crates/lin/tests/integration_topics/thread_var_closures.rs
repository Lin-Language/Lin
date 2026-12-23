//! A function that reaches a module-level `var` never runs on another thread (ADR-042), however it
//! gets to the spawn.

use super::*;

const PRELUDE: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await, parallel, retry, threadPool, poolAsync, worker, request, shared, get } from "std/async"
var n = 1
val g = (x: Int32): Int32 => x + n
val pure = (x: Int32): Int32 => x + 1
"#;

#[test]
fn test_a_var_reaching_function_named_through_a_val_is_refused() {
    for spawn in [
        "val h = g\nval p = async(() => h(1))",
        "val h: Function = g\nval p = async(() => h(1))",
        "val h = g\nval h2 = h\nval p = async(() => h2(1))",
        "val r = { \"f\": g, \"p\": pure }\nval p = async(() => r[\"f\"](1))",
        "val r = { \"a\": { \"b\": [g] } }\nval p = async(() => r[\"a\"][\"b\"][0](1))",
        "val r = [pure, g]\nval h = r[1]\nval p = async(() => h(1))",
        "val { f } = { \"f\": g }\nval p = async(() => f(1))",
        "val [f] = [g]\nval p = async(() => f(1))",
        "val h = if n > 0 then g else pure\nval p = async(() => h(1))",
        "val h = match n\n  is Int32 => g\n  else => pure\nval p = async(() => h(1))",
        "val mk = () => g\nval h = mk()\nval p = async(() => h(1))",
        "val go = () =>\n  val h = g\n  return async(() => h(1))\nval p = go()",
        "val h = g\nval p = parallel([() => pure(1), () => h(1)])",
    ] {
        let err = run_expect_err(&format!("{PRELUDE}{spawn}\nn = 100\n"));
        assert!(err.contains("runs on another thread") && err.contains("var n"), "{spawn}: {err}");
    }
}

#[test]
fn test_a_pure_function_beside_a_var_reaching_one_still_runs_on_a_thread() {
    let out = run(&format!(
        "{PRELUDE}val r = {{ \"f\": g, \"p\": pure }}
val l = [g, pure]
val h = l[1]
val a = async(() => r[\"p\"](1))
val b = async(() => h(2))
n = 100
print(await(a))
print(await(b))
"
    ));
    assert_eq!(out, vec!["2", "3"]);
}

#[test]
fn test_a_var_reaching_function_sent_as_a_value_runs_on_the_spawning_thread() {
    // Each thunk runs inline at the spawn, so it reads `n` before the assignment.
    for spawn in [
        "async(() => h(1))",
        "retry(() => h(1), 1)",
        "poolAsync(threadPool(2), () => h(1))",
    ] {
        for ty in ["(Int32) => Int32", "Function"] {
            let out = run(&format!(
                "{PRELUDE}val go = (h: {ty}): Null =>
  val p = {spawn}
  n = 100
  return print(await(p))
go(g)
"
            ));
            assert_eq!(out, vec!["2"], "{spawn} {ty}");
        }
    }
    let out = run(&format!(
        "{PRELUDE}val go = (h: (Int32) => Int32): Null =>
  val r = {{ \"a\": [{{ \"f\": h }}] }}
  val p = async(() => r[\"a\"][0][\"f\"](1))
  val q = parallel([() => h(2)])
  n = 100
  print(await(p))
  return print(q)
go(g)
"
    ));
    assert_eq!(out, vec!["2", "[3]"]);
}

#[test]
fn test_a_var_writing_function_sent_as_a_value_keeps_its_writes_on_the_spawning_thread() {
    let out = run(&format!(
        "{PRELUDE}val bump = (x: Int32): Int32 =>
  n = n + x
  return n
val go = (h: (Int32) => Int32): Null =>
  val p = async(() => h(1))
  print(await(p))
  return print(n)
go(bump)
"
    ));
    assert_eq!(out, vec!["2", "2"]);
}

#[test]
fn test_a_var_reaching_function_cannot_be_copied_to_another_thread() {
    for body in [
        "val go = (h: (Int32) => Int32): Null =>\n  val s = shared({ \"f\": h })\n  return print(get(s)[\"f\"](1))\ngo(g)",
        "val go = (h: (Int32) => Int32): Null =>\n  val w = worker((m: Int32): Int32 => h(m), () => null)\n  return print(request(w, 1))\ngo(g)",
    ] {
        let out = run_expecting_fault(&format!("{PRELUDE}{body}\n"));
        assert!(out.contains("module-level `var`"), "{body}: {out}");
    }
}

#[test]
fn test_a_stream_pipeline_with_a_var_reaching_stage_is_driven_on_the_spawning_thread() {
    let dir = std::env::temp_dir().join(format!("lin_thread_stream_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("in.txt");
    fs::write(&input, "a\nb\n").unwrap();
    let out = run(&format!(
        "import {{ print }} from \"std/io\"
import {{ await }} from \"std/async\"
import {{ map }} from \"std/iter\"
import {{ promise, lines, readStream }} from \"std/stream\"
var n = 1
val g = (x: String): String => \"${{x}}${{n}}\"
val go = (h: (String) => String): Null =>
  val p = readStream(\"{}\").lines().map(x => h(x)).map(x => print(x)).promise()
  n = 100
  await(p)
  return null
go(g)
",
        input.display()
    ));
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(out, vec!["a1", "b1"]);
}

#[test]
fn test_imported_var_reaching_functions_stay_on_their_thread() {
    let dir = std::env::temp_dir().join(format!("lin_thread_import_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("lib.lin"),
        "var n = 1
export val g = (x: Int32): Int32 => x + n
export val h = g
export val r = { \"f\": g, \"p\": (x: Int32): Int32 => x }
export val bump = (): Null =>
  n = 100
  return null
",
    )
    .unwrap();
    let head = "import { print } from \"std/io\"\nimport { async, await } from \"std/async\"\nimport { g, h, r, bump } from \"./lib\"\n";
    let main = dir.join("main.lin");
    let lin = |body: &str| {
        fs::write(&main, format!("{head}{body}\n")).unwrap();
        lin_cmd().args(["run", main.to_str().unwrap()]).output().unwrap()
    };
    for body in [
        "val p = async(() => h(1))",
        "val k = h\nval p = async(() => k(1))",
        "val p = async(() => r[\"f\"](1))",
    ] {
        let out = lin(body);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && err.contains("runs on another thread"), "{body}: {err}");
    }
    let out = lin("val go = (f: (Int32) => Int32): Null =>
  val p = async(() => f(1))
  bump()
  return print(await(p))
go(g)
val q = async(() => r[\"p\"](7))
print(await(q))");
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().collect::<Vec<_>>(), vec!["2", "7"], "{}", String::from_utf8_lossy(&out.stderr));
}

const BUMP: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, map } from "std/iter"
import { at } from "std/array"
import { async, await, parallel } from "std/async"
var n = 0
val bump = (x: Int32): Int32 =>
  n = n + x
  return n
val pure = (x: Int32): Int32 => x + 1
val i = 1
val k = "b"
"#;

#[test]
fn test_a_var_reaching_member_picked_at_runtime_is_refused() {
    for body in [
        "val tasks = [bump, bump]\nval p = async(() => tasks[i](1))",
        "val tasks = [pure, bump]\nval p = async(() => tasks[i](1))",
        "val tasks = [pure, bump]\nval h = tasks[i]\nval p = async(() => h(1))",
        "val tasks = { \"a\": pure, \"b\": bump }\nval p = async(() =>\n  val h = tasks[k]\n  return if h != null then h(1) else 0\n)",
        "val tasks = [{ \"f\": bump }]\nval p = async(() => tasks[i][\"f\"](1))",
        "val some = [bump]\nval tasks = [pure, ...some]\nval p = async(() => tasks[i](1))",
        "val some = { \"b\": bump }\nval tasks = { \"a\": pure, ...some }\nval p = async(() =>\n  val h = tasks[k]\n  return if h != null then h(1) else 0\n)",
        "val some = { \"b\": bump }\nval tasks = { \"a\": pure, ...some }\nval p = async(() => tasks[\"b\"](1))",
        "val [first, ...tasks] = [pure, bump]\nval p = async(() => tasks[0](1))",
        "val { a, ...tasks } = { \"a\": pure, \"b\": bump }\nval p = async(() => tasks[\"b\"](1))",
        "val tasks = [pure, bump]\nval p = async(() => tasks.for(f => print(f(1))))",
        "val tasks = [pure, bump]\nval p = async(() => tasks.map(f => f(1)))",
        "val tasks = [pure, bump]\nval p = async(() => tasks.at(i))",
        "val tasks = [pure, bump]\nval run = () => tasks[i](1)\nval p = async(() => run())",
        "val tasks = [pure, bump]\nval other = tasks\nval p = async(() => other[i](1))",
    ] {
        let err = run_expect_err(&format!("{BUMP}{body}\nn = 100\n"));
        assert!(err.contains("runs on another thread") && err.contains("var n"), "{body}: {err}");
    }
}

#[test]
fn test_a_table_of_pure_functions_and_a_literal_pick_stay_allowed() {
    let out = run(&format!(
        "{BUMP}val table = [pure, (x: Int32): Int32 => x * 10]
val mixed = {{ \"a\": pure, \"b\": bump, \"name\": \"t\" }}
val counts = {{ \"seen\": n }}
val a = async(() => table[i](1))
val b = async(() => table.map(f => f(2)))
val c = async(() => mixed[\"a\"](3))
val d = async(() => mixed[\"name\"])
val e = async(() => counts[k])
print(await(a))
print(await(b))
print(await(c))
print(await(d))
print(await(e))
"
    ));
    assert_eq!(out, vec!["10", "[3, 20]", "4", "t", "null"]);
}

#[test]
fn test_an_imported_table_with_a_var_reaching_member_is_refused_when_picked_at_runtime() {
    let dir = std::env::temp_dir().join(format!("lin_thread_table_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("lib.lin"),
        "var n = 0
val bump = (x: Int32): Int32 =>
  n = n + x
  return n
val pure = (x: Int32): Int32 => x + 1
export val tasks = [pure, bump]
export val spread = [pure, ...tasks]
export val table = [pure, pure]
",
    )
    .unwrap();
    let head = "import { print } from \"std/io\"\nimport { for } from \"std/iter\"\nimport { async, await } from \"std/async\"\nimport { tasks, spread, table } from \"./lib\"\nval i = 1\n";
    let main = dir.join("main.lin");
    let lin = |body: &str| {
        fs::write(&main, format!("{head}{body}\n")).unwrap();
        lin_cmd().args(["run", main.to_str().unwrap()]).output().unwrap()
    };
    for body in [
        "val p = async(() => tasks[i](1))",
        "val p = async(() => tasks.for(f => print(f(1))))",
        "val p = async(() => spread[i](1))",
    ] {
        let out = lin(body);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && err.contains("runs on another thread"), "{body}: {err}");
    }
    let out = lin("val a = async(() => table[i](1))\nval b = async(() => tasks[0](2))\nprint(await(a))\nprint(await(b))");
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().collect::<Vec<_>>(), vec!["2", "3"], "{}", String::from_utf8_lossy(&out.stderr));
}
