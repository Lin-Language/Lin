use super::*;
use std::process::Command;

fn assert_narrowing_rejected(src: &str) {
    let (ok, msg) = check_source(src);
    assert!(!ok, "expected a type error, got success for:\n{src}");
    assert!(msg.contains("Cannot apply operator"), "unexpected diagnostic: {msg}");
}

#[test]
fn test_stale_narrowing_rejected_sibling_branch_assignment_reaches_the_join() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
val f = (c: Boolean): Int32 =>
  var x: Int32 | Null = 5
  return if x == null then 0 else
    if c then x = null
    x + 1
print("${f(false)}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_created_before_a_later_assignment() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
val f = (): Int32 =>
  var x: Int32 | Null = 5
  return if x == null then 0 else
    val get = (): Int32 => x + 1
    x = null
    get()
print("${f()}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_cleared_through_a_later_closure() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
val f = (): Int32 =>
  var x: Int32 | Null = 5
  return if x == null then 0 else
    val get = (): Int32 => x + 1
    val clear = (): Null =>
      x = null
      null
    clear()
    get()
print("${f()}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_call_of_a_reachable_assigning_closure() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
val f = (): Int32 =>
  var x: Int32 | Null = 5
  val clear = (): Null =>
    x = null
    null
  return if x == null then 0 else
    clear()
    x + 1
print("${f()}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_assigned_value_with_another_representation() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
type R = { "a": Int32 }
val f = (): Int32 =>
  var x: Int64 | Null = 5
  return if x == null then 0 else
    x = 7i32
    x + 1
print("${f()}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_loop_callback_reads_a_var_it_assigns() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, range, map, reduce, while } from "std/iter"

val f = (): Int32 =>
  var x: Int32 | Null = 4
  var s = 0
  return if x == null then 0 else
    range(0, 3).for(i =>
      s = s + x + 1
      x = null
    )
    s
"##);
}

#[test]
fn test_stale_narrowing_rejected_while_callback() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, range, map, reduce, while } from "std/iter"

val f = (): Int32 =>
  var x: Int32 | Null = 4
  var s = 0
  var i = 0
  return if x == null then 0 else
    while(() =>
      s = s + x + 1
      x = null
      i = i + 1
      return i < 3
    )
    s
"##);
}

#[test]
fn test_stale_narrowing_rejected_map_callback() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, range, map, reduce, while } from "std/iter"

val f = (): Int32[] =>
  var x: Int32 | Null = 4
  return if x == null then [] else
    range(0, 3).map(i =>
      val r = x + 1
      x = null
      return r
    )
"##);
}

#[test]
fn test_stale_narrowing_rejected_reduce_callback() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, range, map, reduce, while } from "std/iter"

val f = (): Int32 =>
  var x: Int32 | Null = 4
  return if x == null then 0 else
    range(0, 3).reduce(0, (acc, i) =>
      val r = acc + i + x
      x = null
      return r
    )
"##);
}

#[test]
fn test_stale_narrowing_rejected_nested_callbacks() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, range, map, reduce, while } from "std/iter"

val f = (): Int32 =>
  var x: Int32 | Null = 4
  var s = 0
  return if x == null then 0 else
    range(0, 2).for(i =>
      range(0, 2).for(j =>
        s = s + x
        x = null
      )
    )
    s
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_defined_before_the_clear() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, range, map, reduce, while } from "std/iter"

val f = (): Int32 =>
  var x: Int32 | Null = 4
  val clear = (): Null =>
    x = null
    null
  return if x == null then 0 else
    val read = (): Int32 => x + 1
    clear()
    read()
"##);
}

#[test]
fn test_narrowing_kept_callback_assignment_before_the_test_does_not_invalidate_it() {
    assert_eq!(run(r##"import { print } from "std/io"
import { for } from "std/iter"
val f = (xs: Int32[]): Int32 =>
  var best: Int32 | Null = null
  xs.for(i => best = i)
  return if best != null then
    print("found")
    best + 1
  else 0
print("${f([3, 4])} ${f([])}")
"##), vec!["found", "5 0"]);
}

#[test]
fn test_narrowing_kept_sibling_branches_do_not_affect_each_other() {
    assert_eq!(run(r##"import { print } from "std/io"
val f = (c: Boolean): Int32 =>
  var x: Int32 | Null = 5
  var r = 0
  return if x == null then 0 else
    if c then x = null else r = x + 1
    r
print("${f(true)} ${f(false)}")
"##), vec!["0 6"]);
}

#[test]
fn test_narrowing_kept_assignment_of_the_same_member_keeps_the_narrowing() {
    assert_eq!(run(r##"import { print } from "std/io"
val f = (): Int32 =>
  var x: Int32 | Null = 5
  return if x == null then 0 else
    x = x + 2
    x + 1
val g = (): Int64 =>
  var y: Int64 | Null = 5
  return if y == null then 0 else
    y = 7
    y + 1
print("${f()} ${g()}")
"##), vec!["8 8"]);
}

#[test]
fn test_narrowing_kept_closure_assigning_a_var_it_does_not_read_as_narrowed() {
    assert_eq!(run(r##"import { print } from "std/io"
import { for } from "std/iter"
val f = (xs: Int32[]): Int32 =>
  var x: Int32 | Null = 4
  var s = 0
  return if x == null then 0 else
    xs.for(i => s = s + x + i)
    s
print("${f([1, 2])}")
"##), vec!["11"]);
}

#[test]
fn test_narrowing_kept_closure_reads_an_outer_var_at_its_declared_type() {
    assert_eq!(run(r##"import { print } from "std/io"
val f = (i: Int32 | Null): Int32 =>
  var x: Int32 | Null = i
  return if x == null then 0 else
    val read = (): Int32 => x + 1
    read()
val g = (i: Int32 | Null): Int32 =>
  val x: Int32 | Null = i
  return if x == null then 0 else
    val read = (): Int32 => x + 1
    read()
print("${f(4)} ${f(null)} ${g(7)}")
"##), vec!["5 0 8"]);
}


#[test]
fn test_stale_narrowing_rejected_closure_pushed_inside_a_finished_callback() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, map, reduce } from "std/iter"
import { push, set } from "std/array"
val f = (xs: Int32[]): Int32 =>
  var x: Int32 | Null = 4
  val fs: (() => Null)[] = []
  xs.for(i => fs.push(() => x = null))
  return if x != null then
    fs.for(g => g())
    x + 1
  else 0
print("${f([1])}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_pushed_directly() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, map, reduce } from "std/iter"
import { push, set } from "std/array"
val f = (xs: Int32[]): Int32 =>
  var x: Int32 | Null = 4
  val fs: (() => Null)[] = []
  fs.push(() => x = null)
  return if x != null then
    fs.for(g => g())
    x + 1
  else 0
print("${f([1])}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_returned_by_a_map_callback() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, map, reduce } from "std/iter"
import { push, set } from "std/array"
val f = (xs: Int32[]): Int32 =>
  var x: Int32 | Null = 4
  val made = xs.map(i => () => x = null)
  return if x != null then
    made.for(g => g())
    x + 1
  else 0
print("${f([1])}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_stored_with_set() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, map, reduce } from "std/iter"
import { push, set } from "std/array"
val f = (xs: Int32[]): Int32 =>
  var x: Int32 | Null = 4
  val fs: (() => Null)[] = []
  fs.push(() => null)
  fs.set(0, () => x = null)
  return if x != null then
    fs.for(g => g())
    x + 1
  else 0
print("${f([1])}")
"##);
}

#[test]
fn test_stale_narrowing_rejected_closure_kept_as_reduce_accumulator() {
    assert_narrowing_rejected(r##"import { print } from "std/io"
import { for, map, reduce } from "std/iter"
import { push, set } from "std/array"
val f = (xs: Int32[]): Int32 =>
  var x: Int32 | Null = 4
  val fs: (() => Null)[] = []
  val kept = xs.reduce((): Int32 | Null => x, (acc: () => Int32 | Null, i: Int32): (() => Int32 | Null) => () => x = null)
  kept()
  return if x != null then
    fs.for(g => g())
    x + 1
  else 0
print("${f([1])}")
"##);
}

// #1374: a later part of a condition can change what an earlier part tested.
#[test]
fn test_stale_narrowing_rejected_call_later_in_the_condition() {
    let prelude = "import { print } from \"std/io\"\n\
        type O = { \"o\": Int32 | Null }\n\
        val o: O = { \"o\": 1 }\n\
        var x: Int32 | Null = 1\n\
        val clear = (): Boolean =>\n  x = null\n  o[\"o\"] = null\n  return true\n\
        val keep = (): Boolean =>\n  x = null\n  o[\"o\"] = null\n  return false\n";
    for place in ["x", "o[\"o\"]"] {
        for body in [
            "  if P != null && clear() then return P + 1\n  return 0\n",
            "  if P != null && true && clear() then return P + 1\n  return 0\n",
            "  if P != null && clear() && P + 1 > 0 then return 1\n  return 0\n",
            "  if P == null || keep() then return 0 else return P + 1\n",
            "  if !(P == null || keep()) then return P + 1\n  return 0\n",
            "  if P == null || keep() then return 0\n  return P + 1\n",
            "  return if P != null && clear() then P + 1 else 0\n",
        ] {
            let src = format!("{prelude}val f = (): Int32 =>\n{}print(f())\n", body.replace('P', place));
            assert_narrowing_rejected(&src);
        }
    }
    for body in [
        "  match 1\n    is Int32 when x != null && clear() => return x + 1\n    else => return 0\n",
        "  match x\n    is Int32 when clear() => return x + 1\n    else => return 0\n",
    ] {
        assert_narrowing_rejected(&format!("{prelude}val f = (): Int32 =>\n{body}print(f())\n"));
    }
}

#[test]
fn test_condition_narrowing_survives_what_cannot_change_the_value() {
    assert_union_case(
        r##"import { print } from "std/io"
import { length } from "std/iter"
type O = { "o": String | Null, "n": Int32 | Null }
val o: O = { "o": "abc", "n": 1 }
var x: Int32 | Null = 1
val clear = (): Boolean =>
  x = null
  return true
val long = (s: String): Boolean => s.length() > 2
val twice = (s: String): Boolean => long(s) && long(s)
val field = (): String =>
  if o["o"] != null && twice(o["o"]) && o["o"].length() > 0 then
    val s: String = o["o"]
    return s
  return "no"
val after = (): Int32 =>
  if o["n"] == null || !long("abc") then return 0
  return o["n"] + 1
val tested = (): Int32 =>
  if clear() && x != null then return x + 1
  x = 4
  if x != null && clear() && x != null then return x + 1
  x = 4
  if x != null && long("abc") then return x + 1
  return 0
print(field())
print(after())
print(tested())
"##,
        &["abc", "2", "5"],
    );
}

const CONDITION_LIB: &str = r##"export type U = { "name": String, "email": String | Null }
export val ok = (s: String | Null): Boolean => s != null
export val okU = (u: U): Boolean => u["name"] == "a"
"##;

#[test]
fn test_condition_narrowing_stands_where_a_later_operand_only_might_write() {
    let source = r##"import { print } from "std/io"
import { contains } from "std/array"
import { some } from "std/iter"
import { U, ok, okU } from "./{LIB}"
val need = (s: String): String => "${s}!"
val u: U = { "name": "a", "email": "a@b" }
var v: String | Null = "w"
val main = (): Null =>
  if u["email"] != null && ok(u["email"]) then print(need(u["email"]))
  if u["email"] != null && ok(u["name"]) then print(need(u["email"]))
  if u["email"] != null && okU(u) then print(need(u["email"]))
  if u["email"] != null && ["a@b"].some(e => e == u["email"]) then print(need(u["email"]))
  if u["email"] != null && ["a@b"].contains(u["email"]) && later(u["email"]) then print(need(u["email"]))
  if v != null && ok(v) then print(need(v))
  if !(u["email"] == null || !ok(u["email"])) then print(need(u["email"]))
  return null
val record = (r: U, f: (String) => Boolean): Null =>
  if r["email"] != null && f(r["email"]) then print(need(r["email"]))
  return null
val early = (): Null =>
  if u["email"] == null || !ok(u["email"]) then return null
  print(need(u["email"]))
  return null
val later = (s: String): Boolean => s != ""
main()
record(u, s => s == "a@b")
early()
"##;
    let want = ["a@b!", "a@b!", "a@b!", "a@b!", "a@b!", "w!", "a@b!", "a@b!", "a@b!"];
    assert_eq!(run_asan_case_lib(source, Some(CONDITION_LIB), false, false).expect("build"), want);
    if let Some(out) = run_asan_case_lib(source, Some(CONDITION_LIB), true, true) {
        assert_eq!(out, want);
    }
}

/// `source` prints `before`, then faults naming `place`, optimised, unoptimised and under ASan.
fn assert_stale_read_faults(source: &str, before: &str, place: &str) {
    assert_changed_read_faults(source, None, before, place, "by a later part of the same condition");
}

fn assert_changed_read_faults(source: &str, lib: Option<&str>, before: &str, place: &str, cause: &str) {
    let want = format!("`{place}` was tested, then changed {cause}");
    let lib_name = lib.map(|lib| {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let name = format!("lin_stale_lib_{id}");
        std::fs::write(workspace_root().join(format!("target/{name}.lin")), lib).expect("write lib");
        name
    });
    let source = &source.replace("{LIB}", lib_name.as_deref().unwrap_or(""));
    let check = |cmd: Command, how: &str| {
        let bin = compiled_ok(cmd, source);
        let out = Command::new(&bin).output().expect("failed to run binary");
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.code(), Some(1), "{how}: {source}\n{stderr}");
        assert_eq!(stdout.trim_end(), before, "{how}: {source}");
        assert!(stderr.contains(&want) && !stderr.contains("AddressSanitizer"), "{how}: {source}\n{stderr}");
    };
    check(lin_cmd(), "optimised");
    let mut unoptimised = lin_cmd();
    unoptimised.env("LIN_NO_OPT", "1");
    check(unoptimised, "unoptimised");
    if leak_runtime::fresh_asan_runtime().is_some() {
        let mut asan = lin_cmd();
        asan.env("LIN_SANITIZE", "address").env_remove("LIN_RUNTIME_LIB");
        check(asan, "ASan");
    }
}

#[test]
fn test_stale_condition_narrowing_faults_on_a_field_a_variable_and_a_map() {
    let head = "import { print } from \"std/io\"\nval need = (s: String): String => \"${s}!\"\n";
    assert_stale_read_faults(
        &format!(
            r#"{head}type O = {{ "o": String | Null }}
val o: O = {{ "o": "a" }}
val clear = (b: Boolean): Boolean =>
  if b then o["o"] = null
  return true
val f = (b: Boolean): String =>
  if o["o"] != null && clear(b) then return need(o["o"])
  return ""
print(f(false))
print(f(true))
"#
        ),
        "a!",
        "o[\"o\"]",
    );
    assert_stale_read_faults(
        &format!(
            r#"{head}val f = (b: Boolean): String =>
  var x: String | Null = "v"
  val clear = (): Boolean =>
    if b then x = null
    return true
  if x != null && clear() then return need(x)
  return ""
print(f(false))
print(f(true))
"#
        ),
        "v!",
        "x",
    );
    assert_stale_read_faults(
        r#"import { print } from "std/io"
val m: { String: Int32 | Null } = { "a": 1 }
val f = (k: String, g: () => Boolean): Int32 =>
  if m[k] != null && g() then return m[k] + 1
  return 0
print(f("a", () => true))
print(f("a", (): Boolean =>
  m["a"] = null
  return true))
"#,
        "2",
        "m[k]",
    );
}

#[test]
fn test_stale_condition_narrowing_faults_for_any_narrowed_type() {
    // The closure that writes is defined after the function that tests.
    let program = |declare: &str, test: &str, read: &str, change: &str| {
        format!(
            r#"import {{ print }} from "std/io"
type R = {{ "n": Int32 }}
type A = {{ "t": "a", "s": String }}
type B = {{ "t": "b", "n": Int32 }}
type N = {{ "k": "n", "v": Int32, "next": E | Null }}
type L = {{ "k": "l", "s": String }}
type E = N | L
{declare}
val need = (a: A): String => a["s"]
val text = (s: String): String => s
val f = (g: () => Boolean): String =>
  if {test} && g() then return "${{{read}}}"
  return ""
print(f(() => true))
print(f((): Boolean =>
  x = {change}
  return true))
"#
        )
    };
    for (declare, test, read, change, before) in [
        ("var x: Int32 | Null = 1", "x != null", "x + 1", "null", "2"),
        ("var x: R | Null = { \"n\": 4 }", "x != null", "x[\"n\"]", "null", "4"),
        ("var x: Int32 | String = \"abc\"", "x is String", "text(x)", "5", "abc"),
        ("var x: A | B = { \"t\": \"a\", \"s\": \"hi\" }", "x[\"t\"] == \"a\"", "need(x)", "{ \"t\": \"b\", \"n\": 2 }", "hi"),
        ("var x: E = { \"k\": \"l\", \"s\": \"yes\" }", "x[\"k\"] == \"l\"", "x[\"s\"]", "{ \"k\": \"n\", \"v\": 1, \"next\": null }", "yes"),
    ] {
        assert_stale_read_faults(&program(declare, test, read, change), before, "x");
    }
}

#[test]
fn test_a_checked_read_passed_to_a_writer_is_reported_as_any_narrowed_read_is() {
    let src = r##"import { print } from "std/io"
type R = { "type": "r", "u": Int32 }
type L = { "type": "l", "n": Int32 }
type T = L | R
val set = (r: R): Null => r["u"] = 2
val run = (g: T, ok: () => Boolean): Null =>
  var c: T | Null = g
  val reset = (): Null => c = null
  if c is R && ok() then
    set(c)
  return null
run({ "type": "r", "u": 1 }, () => true)
"##;
    let (ok, text) = check_source(src);
    assert!(ok && text.contains("may pass a copy of `c`"), "{text}");
}

const AFTER_CALL_HEAD: &str = r##"import { print } from "std/io"
var x: String | Int32 = "text"
val need = (s: String): String => "${s}!"
"##;

const AFTER_CALL_TAIL: &str = r##"val g = (): Int32 =>
  x = 5
  return 1
print(f(() => 1))
print(f(g))
"##;

/// A function declared after the test, and so unknown where the call is checked.
#[test]
fn test_narrowing_is_tested_after_a_call_to_a_function_declared_later() {
    let bodies = [
        "  if x is String then\n    val b = g()\n    return need(x)\n  return \"none\"\n",
        "  if x is Int32 then return \"none\"\n  val b = g()\n  return need(x)\n",
        "  if x is Int32 then\n    return \"none\"\n  else\n    val b = g()\n  return need(x)\n",
        "  if x is String then\n    if 1 > 0 then\n      val b = g()\n    return need(x)\n  return \"none\"\n",
        "  return match x\n    is String when g() > 0 => need(x)\n    else => \"none\"\n",
        "  return match x\n    is String =>\n      val b = g()\n      need(x)\n    else => \"none\"\n",
        "  val inner = (): String =>\n    if x is String then\n      val b = g()\n      return need(x)\n    return \"none\"\n  return inner()\n",
        "  if x is String then\n    val ys = [1].map(i => g())\n    return need(x)\n  return \"none\"\n",
        "  if x is String then\n    val n = [1].reduce(0, (a, i) => g())\n    return \"${need(x)}\"\n  return \"none\"\n",
    ];
    for body in bodies {
        let source = format!(
            "import {{ map, reduce }} from \"std/iter\"\n{AFTER_CALL_HEAD}val f = (g: () => Int32): String =>\n{body}{AFTER_CALL_TAIL}"
        );
        assert_changed_read_faults(&source, None, "text!", "x", "by a call");
    }
}

#[test]
fn test_narrowing_is_tested_after_a_call_in_a_loop_at_module_level_and_of_an_import() {
    // Read early in a turn of a loop, written late in the turn before.
    let source = format!(
        r##"import {{ range, for }} from "std/iter"
{AFTER_CALL_HEAD}val f = (g: () => Int32): Null =>
  range(0, 3).for(i =>
    if x is String then
      g()
      print(need(x))
  )
f(() => 1)
val g = (): Int32 =>
  x = 5
  return 1
f(g)
"##
    );
    assert_changed_read_faults(&source, None, "text!\ntext!\ntext!", "x", "by a call");
    let source = format!(
        r##"{AFTER_CALL_HEAD}if x is String then
  g()
  print(need(x))
  g()
  print(need(x))
val g = (): Null =>
  x = 5
  return null
"##
    );
    assert_changed_read_faults(&source, None, "", "x", "by a call");
    let source = r##"import { print } from "std/io"
import { call } from "./{LIB}"
var n: Int32 | Null = 1
val f = (g: () => Null): Int32 =>
  if n != null then
    call(g)
    return n + 1
  return 0
print(f(() => null))
print(f((): Null => n = null))
"##;
    let lib = "export val call = (g: () => Null): Null => g()\n";
    assert_changed_read_faults(source, Some(lib), "2", "n", "by a call");
}

#[test]
fn test_narrowing_of_any_union_and_of_a_local_var_is_tested_after_a_call() {
    let source = r##"import { print } from "std/io"
type R = { "n": Int32 }
var x: R | Null = { "n": 4 }
val f = (g: () => Null): Int32 =>
  if x != null then
    g()
    return x["n"]
  return 0
print(f(() => null))
print(f((): Null => x = null))
"##;
    assert_changed_read_faults(source, None, "4", "x", "by a call");
    let source = r##"import { print } from "std/io"
val outer = (): String =>
  var y: String | Int32 = "loc"
  val f = (g: () => Null): String =>
    if y is String then
      g()
      return "s ${y}"
    return "none"
  val set = (): Null => y = 5
  print(f(() => null))
  return f(set)
print(outer())
"##;
    assert_changed_read_faults(source, None, "s loc", "y", "by a call");
}

#[test]
fn test_narrowing_across_calls_that_cannot_write_or_are_tested_again_is_accepted() {
    let source = r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { length, push } from "std/array"
type R = { "n": Int32 }
var x: R | Null = { "n": 4 }
var s: String | Int32 = "text"
var total = 0
val seen: Int32[] = []
val note = (n: Int32): Null =>
  seen.push(n)
  total = total + n
  return null
val need = (v: String): String => "${v}!"
val read = (g: () => Null): String =>
  if x != null then
    note(x["n"])
    range(0, 2).for(i => note(i))
    print("${seen.length()} ${total} ${x["n"]}")
  if s is String then
    g()
    if s is String then return need(s)
    return "changed"
  return "none"
print(read(() => null))
print(read((): Null => s = 5))
val drop = (): Null => x = null
drop()
print(x is Null)
"##;
    assert_union_case(source, &["3 5 4", "text!", "6 10 4", "changed", "true"]);
}

/// A test the program makes after the call is enough, and one that proves less than the earlier
/// narrowing said is not.
#[test]
fn test_a_test_after_a_call_settles_only_what_it_proves() {
    let source = r##"import { print } from "std/io"
var x: String | Int32 | Boolean = "text"
val need = (s: String): String => "${s}!"
val f = (g: () => Null): String =>
  if x is Boolean then return "boolean"
  g()
  if x != "other" then
    return match x
      is String => need(x)
      else => "number ${x}"
  return "other"
print(f(() => null))
print(f((): Null => x = 7))
"##;
    assert_union_case(source, &["text!", "number 7"]);
    let source = r##"import { print } from "std/io"
var x: String | Int32 | Boolean = "text"
val f = (g: () => Null): String =>
  if x is Boolean then return "boolean"
  g()
  if x != "other" then return "${x}"
  return "other"
print(f(() => null))
print(f((): Null => x = true))
"##;
    assert_changed_read_faults(source, None, "text", "x", "by a call");
}
