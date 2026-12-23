//! An inline record parameter keeps the caller's record type (a hidden generic parameter bounded by the declared
//! fields): results keep their extra fields, writes reach the caller's record, and a function used as a value takes
//! exactly its declared fields.

#[allow(unused_imports)]
use super::*;

fn bud_program(n: usize) -> (String, Vec<String>) {
    let mut src = String::from("import { print } from \"std/io\"\nval bump = (r: { \"s\": Int32 }): Int32 =>\n  r[\"s\"] = r[\"s\"] + 1\n  return r[\"s\"]\n");
    let mut want = Vec::new();
    for i in 0..n {
        src.push_str(&format!("type L{i} = {{ \"s\": Int32, \"f{i}\": Int32 }}\nval v{i}: L{i} = {{ \"s\": {i}, \"f{i}\": 1 }}\nbump(v{i})\nprint(v{i}[\"s\"])\n"));
        want.push((i + 1).to_string());
    }
    (src, want)
}

#[test]
fn test_inline_param_result_keeps_the_callers_record_type() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, reduce } from "std/iter"
import { async, await } from "std/async"
type Acc = { "balance": Int32, "owner": String }
type Base = { "balance": Int32 }
val ident = (a: { "balance": Int32 }) => a
val acc: Acc = { "balance": 5, "owner": "ann" }
print(ident(acc)["owner"])
val accs: Acc[] = [{ "balance": 1, "owner": "a" }, { "balance": 2, "owner": "b" }]
print(toString(accs.map(ident)[1]["owner"]))
print(toString(accs.map(e => ident(e))[0]["owner"]))
print(toString(accs.filter(a => a["balance"] > 1)[0]["owner"]))
val sum = (t: Int32, a: { "balance": Int32 }) => t + a["balance"]
print(toString(accs.reduce(0, sum)))
val dflt = (a: { "balance": Int32 }, k: Int32 = 3) => a["balance"] + k
print(toString(dflt(acc)))
val down = (a: { "balance": Int32 }, n: Int32) =>
  if n == 0 then return a
  return down(a, n - 1)
print(down(acc, 3)["owner"])
val withB = (a: Base & { "tag": String }) => a
val ab = { "balance": 1, "tag": "t", "extra": true }
print(toString(withB(ab)["extra"]))
val bump = (a: { "balance": Int32 }) =>
  a["balance"] = a["balance"] + 1
  return a
val p = async(() =>
  val loc: Acc = { "balance": 9, "owner": "z" }
  return bump(loc)["owner"]
)
print(toString(await(p)))
"##;
    let want = vec!["ann", "b", "a", "b", "3", "8", "ann", "true", "z"];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
}

#[test]
fn test_inline_param_overloads_rank_by_the_declared_fields() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
val name = (a: { "balance": Int32 }) => "balance ${a["balance"]}"
val name = (a: { "owner": String }) => "owner ${a["owner"]}"
val name = (a: { "owner": String, "balance": Int32 }) => "both ${a["owner"]}"
print(name({ "balance": 1, "x": true }))
print(name({ "owner": "o", "x": true }))
print(name({ "owner": "o", "balance": 2, "x": true }))
"##;
    assert_eq!(run(src), vec!["balance 1", "owner o", "both o"]);
}

#[test]
fn test_inline_param_function_values_take_exactly_the_declared_fields() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
type Acc = { "balance": Int32, "owner": String }
type Wide = { "balance": Int32, "owner": String, "extra": Int32 }
val bump = (a: { "balance": Int32 }) =>
  a["balance"] = a["balance"] + 1
  return a
val acc: Acc = { "balance": 5, "owner": "ann" }
val wide: Wide = { "balance": 7, "owner": "w", "extra": 1 }
type H = { "run": ({ "balance": Int32 }) => { "balance": Int32 } }
val hs: H[] = [{ "run": bump }]
val ex: { "balance": Int32 } = { "balance": 1 }
hs[0]["run"](ex)
print(toString(ex["balance"]))
hs[0]["run"](acc)
print(toString(acc["balance"]))
val f: ({ "balance": Int32 }) => Int32 = (a) => a["balance"] * 2
print(toString(f(wide)))
"##;
    let want = vec!["2", "5", "14"];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    let wider = run_expecting_fault(&src.replace("hs[0][\"run\"](acc)", "hs[0][\"run\"](wide)"));
    assert!(wider.contains("this record is a copy holding only `balance`"), "{wider}");
}

#[test]
fn test_inline_param_looser_declared_field_is_read_through_a_conversion() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
type Acc = { "balance": Int32, "owner": String }
val loose = (a: { "balance": Int32 | String }) => toString(a["balance"])
val acc: Acc = { "balance": 5, "owner": "ann" }
print(loose(acc))
"##;
    assert_eq!(run(src), vec!["5"]);
    let err = run_expect_err(r##"import { print } from "std/io"
type Acc = { "balance": Int32, "owner": String }
val set = (a: { "balance": Int32 | String }) =>
  a["balance"] = "text"
  return null
val acc: Acc = { "balance": 5, "owner": "ann" }
set(acc)
"##);
    assert!(err.contains("writes a[\"balance\"] as"), "{err}");
    assert!(!err.contains("$rec"), "{err}");
}

#[test]
fn test_inline_param_union_argument_instantiates_at_the_union() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
val common = (a: { "balance": Int32 }) => a["balance"]
type Sh = { "kind": "c", "balance": Int32, "r": Int32 } | { "kind": "s", "balance": Int32, "w": Int32 }
val u: Sh = { "kind": "c", "balance": 4, "r": 1 }
print(toString(common(u)))
val lst: Sh[] = [{ "kind": "c", "balance": 4, "r": 1 }, { "kind": "s", "balance": 6, "w": 1 }]
var tot = 0
range(0, 2).for(i => tot = tot + common(lst[i]))
print(toString(tot))
val kind = (r: { "kind": String }): Boolean => r["kind"] == "c"
var cs = 0
range(0, 2).for(i => cs = cs + (if kind(lst[i]) then 1 else 0))
print(toString(cs))
"##;
    let want = vec!["4", "10", "1"];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
}

#[test]
fn test_inline_param_returning_the_whole_parameter_keeps_the_callers_layout() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "n": Int32, "in": Acc }
type Bag = { "items": Acc[], "n": Int32 }
val h: Holder = { "n": 1, "in": { "balance": 100, "owner": "Ann" } }
val f = (a: { "n": Int32, "in": { "balance": Int32 } }) => a
val r = f(h)
val o: String = r["in"]["owner"]
print(o)
val all: Holder[] = [h].map(f)
print(all[0]["in"]["owner"])
val g = (a: { "n": Int32, "in": { "balance": Int32 } }) =>
  a["n"] = 5
  return a
val gr: Holder = g(h)
print("${gr} ${h["n"]}")
val acc: Acc = { "balance": 100, "owner": "Ann" }
val loose = (a: { "balance": Int32 | String }) => a
val lr = loose(acc)
val n: Int32 = lr["balance"]
print("${n} ${lr}")
val bag: Bag = { "items": [acc], "n": 1 }
val items = (a: { "items": { "balance": Int32 }[] }) => a
print(items(bag)["items"][0]["owner"])
"##;
    let want = vec!["Ann", "Ann", r#"{"n": 5, "in": {"balance": 100, "owner": "Ann"}} 5"#, r#"100 {"balance": 100, "owner": "Ann"}"#, "Ann"];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_inline_param_writes_through_a_union_or_join_reach_the_caller_record() {
    let src = r##"import { print } from "std/io"
type Acc = { "balance": Int32, "owner": String }
type Base = { "balance": Int32 }
val a: Acc = { "balance": 1, "owner": "o" }
val w = (x: { "balance": Int32 }, c: Boolean) =>
  val p = if c then x else { "balance": 0 }
  p["balance"] = 9
  return p["balance"]
print("${w(a, true)} ${a}")
print("${w(a, false)} ${a}")
val dflt = (x: { "balance": Int32 }, use: Boolean) => if use then x else { "balance": 0 }
val r = dflt(a, true)
r["balance"] = 5
print("${r} ${a}")
val r2 = dflt(a, false)
r2["balance"] = 6
print("${r2} ${a}")
val arr = (x: { "balance": Int32 }) => [x, { "balance": 0 }]
val ar = arr(a)
ar[0]["balance"] = 3
ar[1]["balance"] = 4
print("${ar} ${a}")
val b: Base = { "balance": 2 }
val pick = (c: Boolean): Acc | Base => if c then a else b
val u = pick(true)
u["balance"] = 7
print("${u} ${a}")
"##;
    let want = vec![
        r#"9 {"balance": 9, "owner": "o"}"#,
        r#"9 {"balance": 9, "owner": "o"}"#,
        r#"{"balance": 5, "owner": "o"} {"balance": 5, "owner": "o"}"#,
        r#"{"balance": 6} {"balance": 5, "owner": "o"}"#,
        r#"[{"balance": 3, "owner": "o"}, {"balance": 4}] {"balance": 3, "owner": "o"}"#,
        r#"{"balance": 7, "owner": "o"} {"balance": 7, "owner": "o"}"#,
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_inline_param_stores_of_a_new_record_are_judged_per_call() {
    let src = r##"import { print } from "std/io"
import { push } from "std/array"
val f = (a: { "balance": Int32 }) =>
  var cur = a
  cur = { "balance": 1 }
  return cur
val g = (a: { "balance": Int32 }) =>
  val all = [a]
  all.push({ "balance": 1 })
  return all
val h = (a: { "balance": Int32 }, b: { "balance": Int32 }) =>
  var cur = a
  cur = b
  return cur
print(f({ "balance": 2, "x": 1 }))
print(g({ "balance": 2, "x": 1 }))
print(h({ "balance": 2, "x": 1 }, { "balance": 3, "y": 2 }))
print(f({ "balance": 2 }))
print(g({ "balance": 2 }))
"##;
    let want = vec![
        r#"{"balance": 1}"#,
        r#"[{"balance": 2, "x": 1}, {"balance": 1}]"#,
        r#"{"balance": 3, "y": 2}"#,
        r#"{"balance": 1}"#,
        r#"[{"balance": 2}, {"balance": 1}]"#,
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
}

#[test]
fn test_inline_param_array_and_map_adds_are_accepted_for_the_exact_caller_and_refused_for_a_wider_one() {
    let body = |decl: &str, f: &str, call: &str| format!(
        "import {{ print }} from \"std/io\"\nimport {{ push, length }} from \"std/array\"\nimport {{ concat, for, range }} from \"std/iter\"\n{decl}\n{f}\n{call}\n"
    );
    let forms: Vec<(&str, &str, &str, &str, &str)> = vec![
        ("push", "val f = (xs: { \"balance\": Int32 }[]): Null =>\n  push(xs, { \"balance\": 9 })\n  return null", "[{ \"balance\": 1 }]", "[{ \"balance\": 1, \"id\": 5 }]", "f(b)\nprint(\"${b}\")"),
        ("set", "val f = (xs: { \"balance\": Int32 }[]): Null =>\n  xs[0] = { \"balance\": 9 }\n  return null", "[{ \"balance\": 1 }]", "[{ \"balance\": 1, \"id\": 5 }]", "f(b)\nprint(\"${b}\")"),
        ("map", "val f = (m: { String: { \"balance\": Int32 } }): Null =>\n  m[\"k\"] = { \"balance\": 9 }\n  return null", "{ \"a\": { \"balance\": 1 } }", "{ \"a\": { \"balance\": 1, \"id\": 5 } }", "f(b)\nprint(\"${b}\")"),
        ("callback", "val f = (xs: { \"balance\": Int32 }[]): Null =>\n  range(0, 1).for(i => push(xs, { \"balance\": 9 }))\n  return null", "[{ \"balance\": 1 }]", "[{ \"balance\": 1, \"id\": 5 }]", "f(b)\nprint(\"${b}\")"),
        ("mixed", "val f = (xs: { \"balance\": Int32 }[]): { \"balance\": Int32 }[] =>\n  val fresh: { \"balance\": Int32 }[] = [{ \"balance\": 9 }]\n  return if length(xs) > 5 then xs else fresh", "[{ \"balance\": 1 }]", "[{ \"balance\": 1, \"id\": 5 }]", "val r = f(b)\nr[0][\"balance\"] = 3\nprint(\"${r}\")"),
    ];
    let want_exact = [
        r#"[{"balance": 1}, {"balance": 9}]"#,
        r#"[{"balance": 9}]"#,
        r#"{"a": {"balance": 1}, "k": {"balance": 9}}"#,
        r#"[{"balance": 1}, {"balance": 9}]"#,
        r#"[{"balance": 3}]"#,
    ];
    for ((name, f, exact, wide, call), want) in forms.iter().zip(want_exact) {
        let (ty_e, ty_w) = if *name == "map" { ("{ String: Base }", "{ String: Base }") } else { ("Base[]", "Base[]") };
        let src = body("type Base = { \"balance\": Int32 }", f, &format!("val b: {ty_e} = {exact}\n{call}"));
        assert_eq!(run(&src), vec![want.to_string()], "{name} exact");
        let src = body("type Base = { \"balance\": Int32, \"id\": Int32 }", f, &format!("val b: {ty_w} = {wide}\n{call}"));
        let err = run_expect_err(&src);
        assert!(err.contains("`b` is a") && err.contains("'f'"), "{name} wide: {err}");
    }
}

#[test]
fn test_inline_param_past_the_specialisation_budget_gives_the_same_results() {
    let (src, want) = bud_program(60);
    assert_eq!(run(&src), want);
    assert_eq!(run_rc_exact(&src), want);
}

#[test]
fn test_inline_param_cross_module_cold_and_warm_cache() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_recgen_{}", id));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);
    fs::write(dir.join("lib.lin"), r#"export val bump = (a: { "balance": Int32 }) =>
  a["balance"] = a["balance"] + 1
  return a
export val ident = (a: { "balance": Int32 }) => a
"#).unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, r#"import { print } from "std/io"
import { toString } from "std/string"
import { bump, ident } from "./lib"
type Acc = { "balance": Int32, "owner": String }
val acc: Acc = { "balance": 5, "owner": "ann" }
print(bump(acc)["owner"])
print(toString(acc["balance"]))
print(ident(acc)["owner"])
"#).unwrap();
    let bin = dir.join("main_bin");
    for pass in ["cold", "warm"] {
        let out = lin_cmd()
            .args(["build", main.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .unwrap();
        assert!(out.status.success(), "{pass}: {}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
        let run_out = Command::new(&bin).output().unwrap();
        let stdout = String::from_utf8_lossy(&run_out.stdout);
        assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["ann", "6", "ann"], "{pass}");
    }
    assert!(dir.join(".lin-cache").exists(), "the warm pass must have used a cache directory");

    fs::write(&main, r#"import { print } from "std/io"
import { bump } from "./lib"
val f = (a: { "balance": Int32 }) => a["balance"]
val bad = { "balance": "no" }
print(bump(bad))
"#).unwrap();
    let out = lin_cmd().args(["build", main.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).to_string() + &String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("Argument 1 has type"), "{err}");
    assert!(!err.contains("$rec"), "{err}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_inline_param_annotated_local_takes_exactly_the_declared_fields() {
    let src = r##"import { print } from "std/io"
type Acc = { "balance": Int32, "owner": String }
type Bal = { "balance": Int32 }
val ex: Bal = { "balance": 1 }
val acc: Acc = { "balance": 5, "owner": "o" }
val f = (p: { "balance": Int32 }) =>
  val view: { "balance": Int32 } = p
  view["balance"] = 9
  return p["balance"]
print("${f(ex)} ${ex}")
print("${f(acc)} ${acc}")
val b: Bal = ex
b["balance"] = 3
print("${ex}")
val c: Bal = acc
c["balance"] = 4
print("${acc}")
"##;
    let want = vec![r#"9 {"balance": 9}"#, r#"5 {"balance": 5, "owner": "o"}"#, r#"{"balance": 3}"#, r#"{"balance": 5, "owner": "o"}"#];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
}

#[test]
fn test_inline_param_write_into_a_wider_nested_record_reaches_the_caller() {
    let src = r##"import { print } from "std/io"
type Acc = { "balance": Int32, "owner": String }
type Caller = { "n": Int32, "in": Acc, "z": String }
val c: Caller = { "n": 1, "in": { "balance": 2, "owner": "Ann" }, "z": "zz" }
val f = (a: { "n": Int32, "in": { "balance": Int32 } }) =>
  a["in"]["balance"] = 55
  return a
val rr = f(c)
print("${c["in"]["balance"]} ${c["in"]["owner"]} ${rr["in"]["owner"]}")
"##;
    let want = vec!["55 Ann Ann"];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
}

#[test]
fn test_inline_param_join_only_read_is_typed_at_the_declared_record() {
    let src = r##"import { print } from "std/io"
type W = { "s": Int32, "t": String }
val pick = (o: { "s": Int32 }, c: Boolean, k: Int32): Int32 =>
  val p = if c then o else { "s": k }
  return p["s"] + 1
val bump = (o: { "s": Int32 }, c: Boolean): Int32 =>
  val p = if c then o else { "s": 5 }
  p["s"] = p["s"] + 1
  return p["s"]
val w: W = { "s": 3, "t": "x" }
print("${pick(w, true, 9)} ${pick(w, false, 9)}")
print("${bump(w, true)} ${bump(w, false)} ${w}")
"##;
    let want = vec!["4 10", r#"4 6 {"s": 4, "t": "x"}"#];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
}

#[test]
fn test_inline_param_read_only_join_sees_later_writes_to_the_source() {
    let cases: Vec<(&str, &str)> = vec![
        (r##"import { print } from "std/io"
import { range, for } from "std/iter"
type Acc = { "balance": Int32, "owner": String }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val bump = (): Null => acc["balance"] = 55
val f = (a: { "balance": Int32 }, c: Boolean): Int32 =>
  val p = if c then a else { "balance": 1 }
  a["balance"] = 9
  return p["balance"]
print("${f(acc, true)}")
"##, "9"),
        (r##"import { print } from "std/io"
import { range, for } from "std/iter"
type Acc = { "balance": Int32, "owner": String }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val bump = (): Null => acc["balance"] = 55
val f = (a: { "balance": Int32 }, c: Boolean): Int32 =>
  val p = if c then a else { "balance": 1 }
  bump()
  return p["balance"]
print("${f(acc, true)}")
"##, "55"),
        (r##"import { print } from "std/io"
import { range, for } from "std/iter"
type Acc = { "balance": Int32, "owner": String }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val bump = (): Null => acc["balance"] = 55
val f = (a: { "balance": Int32 }, c: Boolean): Int32 =>
  val p = if c then a else { "balance": 1 }
  val b = a
  b["balance"] = 8
  return p["balance"]
print("${f(acc, true)}")
"##, "8"),
        (r##"import { print } from "std/io"
import { range, for } from "std/iter"
type Acc = { "balance": Int32, "owner": String }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val bump = (): Null => acc["balance"] = 55
val f = (a: { "balance": Int32 }, c: Boolean): Int32 =>
  val p = if c then a else { "balance": 1 }
  var t = 0
  range(0, 3).for(i =>
    t = t + p["balance"]
    a["balance"] = a["balance"] + 1
  )
  return t
print("${f(acc, true)}")
"##, "303"),
        (r##"import { print } from "std/io"
import { range, for } from "std/iter"
type Acc = { "balance": Int32, "owner": String }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val bump = (): Null => acc["balance"] = 55
val f = (a: { "in": { "balance": Int32 } }, c: Boolean): Int32 =>
  val p = if c then a else { "in": { "balance": 1 } }
  val i = p["in"]
  i["balance"] = 6
  return a["in"]["balance"]
type H = { "in": { "balance": Int32 }, "z": Int32 }
val h: H = { "in": { "balance": 2 }, "z": 1 }
print("${f(h, true)}")
"##, "6"),
    ];
    for (src, want) in cases {
        assert_eq!(run(src), vec![want]);
        assert_eq!(run_rc_exact(src), vec![want]);
    }
}

#[test]
fn test_inline_param_looser_array_field_is_read_but_not_written() {
    let head = r##"import { print } from "std/io"
import { push } from "std/array"
type H = { "items": String[], "n": Int32 }
val h: H = { "items": ["a"], "n": 1 }
"##;
    let read = format!("{head}import {{ length }} from \"std/array\"\nval f = (a: {{ \"items\": (Int32 | String)[] }}) => length(a[\"items\"])\nprint(\"${{f(h)}} ${{h}}\")\n");
    assert_eq!(run(&read), vec![r#"1 {"items": ["a"], "n": 1}"#]);
    let returned = format!("{head}val f = (a: {{ \"items\": (Int32 | String)[] }}) => a[\"items\"]\nval r = f(h)\npush(r, 5)\nprint(\"${{h}}\")\n");
    let err = run_expect_err(&returned);
    assert!(err.contains("returns or stores `a[\"items\"]`"), "{err}");
    let push_it = format!("{head}val f = (a: {{ \"items\": (Int32 | String)[] }}) =>\n  push(a[\"items\"], 5)\n  return 0\nf(h)\nprint(\"${{h}}\")\n");
    let err = run_expect_err(&push_it);
    assert!(err.contains("passes a[\"items\"] to 'push'"), "{err}");
    let set_it = format!("{head}val f = (a: {{ \"items\": (Int32 | String)[] }}) =>\n  a[\"items\"][0] = 5\n  return 0\nf(h)\nprint(\"${{h}}\")\n");
    let err = run_expect_err(&set_it);
    assert!(err.contains("writes a[\"items\"][..] as Int32 | String"), "{err}");
}

const TAKE_B: &str = "import { print } from \"std/io\"\nval take = (o: { \"b\": Int32 }): Int32 => o[\"b\"]\n";

#[test]
fn test_inline_param_record_literal_is_checked_against_the_declared_fields() {
    let refused = [
        "val n: Int64 = 10000000000\nprint(\"${take({ \"b\": n })}\")\n",
        "val f = (n: Int64): Int32 => take({ \"b\": if n > 0 then n else 999 })\nprint(\"${f(10000000000)}\")\n",
        "val f = (n: Float64): Int32 => take({ \"b\": if n > 0.0 then n else 999 })\nprint(\"${f(2.5)}\")\n",
        "val f = (n: Number): Int32 => take({ \"b\": if n > 0 then n else 999 })\nval n: Int64 = 10000000000\nprint(\"${f(n)}\")\n",
        "val x: Int64 | Int32 = 5\nprint(\"${take({ \"b\": x })}\")\n",
        "print(\"${take({ \"b\": \"s\", \"x\": 1 })}\")\n",
        "val take2 = (o: { \"in\": { \"b\": Int32 } }): Int32 => o[\"in\"][\"b\"]\nval n: Int64 = 1\nprint(\"${take2({ \"in\": { \"b\": n } })}\")\n",
        "val take2 = (o: { \"xs\": Int32[] }): Int32 => o[\"xs\"][0]\nval n: Int64 = 1\nprint(\"${take2({ \"xs\": [n] })}\")\n",
    ];
    for body in refused {
        let err = run_expect_err(&format!("{TAKE_B}{body}"));
        assert!(!err.is_empty(), "{body}");
    }
}

#[test]
fn test_inline_param_record_literal_widens_and_converts_like_a_record_type() {
    let src = format!(
        "{TAKE_B}val f = (n: Number): Int32 => take({{ \"b\": n }})\nval g = (n: Number): Int32 => take({{ \"b\": if n > 0 then n else 999 }})\nval u: UInt32 = 4\nval i8: Int8 = 6\nval i: Int32 = 5\nprint(\"${{g(i)}} ${{g(i8)}}\")\nprint(\"${{f(i)}} ${{f(i8)}}\")\nval w = (n: UInt32): Int32 => take({{ \"b\": if n > 0 then 1 else 2 }})\nprint(\"${{w(u)}}\")\n"
    );
    assert_eq!(run(&src), vec!["5 6", "5 6", "1"]);
}

#[test]
fn test_inline_param_default_record_is_checked_against_the_declared_fields() {
    let src = "import { print } from \"std/io\"\nval f = (o: { \"b\": Float32 }, d: { \"b\": Float32 } = { \"b\": 1 }): Float32 => o[\"b\"] + d[\"b\"]\nval v: Float32 = 4.0\nprint(\"${f({ \"b\": v })}\")\n";
    assert_eq!(run(src), vec!["5.0"]);
}

#[test]
fn test_inline_param_array_elements_are_the_callers_records() {
    let src = r##"import { print } from "std/io"
import { for, map, reduce } from "std/iter"
type Acc = { "balance": Int32, "owner": String }
val mk = (b: Int32, o: String): Acc => { "balance": b, "owner": o }
val a1 = mk(1, "a")
val a2 = mk(2, "b")
val arr: Acc[] = [a1, a2]
val bump = (xs: { "balance": Int32 }[]): Null =>
  xs.for(x => x["balance"] = x["balance"] + 1)
  return null
bump(arr)
print("${arr}")
val first = (xs: { "balance": Int32 }[]) => xs[0]
val f = first(arr)
f["balance"] = 50
print("${f["owner"]} ${a1}")
val total = (xs: { "balance": Int32 }[]): Int32 => xs.map(x => x["balance"]).reduce(0, (a, b) => a + b)
print("${total(arr)} ${total([{ "balance": 4 }, { "balance": 5 }])}")
val dflt = (xs: { "balance": Int32 }[] = [{ "balance": 3 }]): Int32 => xs[0]["balance"]
print("${dflt()} ${dflt(arr)}")
arr.bump()
print("${arr}")
"##;
    assert_eq!(
        run(src),
        vec![
            r#"[{"balance": 2, "owner": "a"}, {"balance": 3, "owner": "b"}]"#,
            r#"a {"balance": 50, "owner": "a"}"#,
            "53 9",
            "3 50",
            r#"[{"balance": 51, "owner": "a"}, {"balance": 4, "owner": "b"}]"#,
        ]
    );
}

#[test]
fn test_inline_param_nested_arrays_and_maps_are_the_callers_records() {
    let src = r##"import { print } from "std/io"
type Acc = { "balance": Int32, "owner": String }
val a1: Acc = { "balance": 1, "owner": "a" }
val a2: Acc = { "balance": 2, "owner": "b" }
val nested = (xss: { "balance": Int32 }[][]): Null =>
  xss[0][0]["balance"] = 77
  return null
val na: Acc[][] = [[a2]]
nested(na)
print("${a2}")
val setm = (m: { String: { "balance": Int32 } }): Null =>
  m["x"]["balance"] = 9
  return null
val mm: { String: Acc } = { "x": a1 }
setm(mm)
print("${a1}")
val pick = (m: { String: { "balance": Int32 } }) => m["x"]
val got = pick(mm)
if got is Null then print("none") else print("${got["owner"]}")
"##;
    assert_eq!(run(src), vec![r#"{"balance": 77, "owner": "b"}"#, r#"{"balance": 9, "owner": "a"}"#, "a"]);
}

#[test]
fn test_inline_param_array_refuses_a_record_that_is_not_the_callers() {
    let push = run_expect_err(r##"import { push } from "std/array"
type Acc = { "balance": Int32, "owner": String }
val add = (xs: { "balance": Int32 }[]): Null =>
  xs.push({ "balance": 1 })
  return null
val arr: Acc[] = []
add(arr)
"##);
    assert!(push.contains("`arr` is a Acc[], but 'add' passes `xs` to 'push', which writes through it"), "{push}");
    let set = run_expect_err(r##"type Acc = { "balance": Int32, "owner": String }
val set0 = (xs: { "balance": Int32 }[]): Null =>
  xs[0] = { "balance": 1 }
  return null
val arr: Acc[] = [{ "balance": 2, "owner": "a" }]
set0(arr)
"##);
    assert!(set.contains("`arr` is a Acc[], but 'set0' writes `xs[..]`"), "{set}");
    let map = run_expect_err(r##"type Acc = { "balance": Int32, "owner": String }
val set0 = (m: { String: { "balance": Int32 } }): Null =>
  m["a"] = { "balance": 1 }
  return null
val mm: { String: Acc } = { "a": { "balance": 2, "owner": "a" } }
set0(mm)
"##);
    assert!(map.contains("`mm` is a { String: Acc }, but 'set0' writes `m[..]`"), "{map}");
}

#[test]
fn test_looser_record_array_view_refuses_a_write_that_would_reach_a_copy() {
    let err = run_expect_err(r##"import { print } from "std/io"
import { for } from "std/iter"
type Acc = { "balance": Int32, "owner": String }
val arr: Acc[] = [{ "balance": 100, "owner": "Ann" }]
val bump = (xs: { "balance": Int32 }[] | Null): Null =>
  if xs is Null then return null
  xs.for(x => x["balance"] = x["balance"] + 1)
  return null
bump(arr)
print("${arr}")
"##);
    assert!(err.contains("`arr` is a Acc[]") && err.contains("into an element that is a copy"), "{err}");
    let read = run(r##"import { print } from "std/io"
type Acc = { "balance": Int32, "owner": String }
val arr: Acc[] = [{ "balance": 100, "owner": "Ann" }]
val rd = (xs: { "balance": Int32 }[] | Null): Int32 =>
  if xs is Null then return 0
  return xs[0]["balance"]
print("${rd(arr)}")
"##);
    assert_eq!(read, vec!["100"]);
}

#[test]
fn test_inline_param_array_returned_under_its_declared_type_keeps_the_callers_element_type() {
    let src = r##"import { print } from "std/io"
val same = (x: { "n": Int32 }[]): { "n": Int32 }[] => x
val first = (m: { String: { "n": Int32 } }): { String: { "n": Int32 } } => m
val z: { "n": Int32 }[] = [{ "n": 1 }]
val m: { String: { "n": Int32 } } = { "a": { "n": 2 } }
val r = same(z)
r[0]["n"] = 5
val q = first(m)
q["a"]["n"] = 6
print("${z[0]["n"]} ${m["a"]["n"]}")
"##;
    assert_eq!(run(src), vec!["5 6"]);
}

#[test]
fn test_is_on_an_element_of_an_inline_array_parameter_keeps_the_callers_record() {
    let src = r##"import { print } from "std/io"
import { length } from "std/array"
type User = { "name": String | Null }
type Wide = { "name": String | Null, "age": Int32 }
type Named = { "name": String }
val need = (s: String): Int32 => length(s)
val f = (us: { "name": String | Null }[]): Int32 =>
  val u = us[0]
  match u
    is Named =>
      u["name"] = "Bob"
      return need(u["name"])
    else => return -1
val wide: Wide[] = [{ "name": "Al", "age": 3 }]
val ex: User[] = [{ "name": "Al" }]
print("${f(wide)} ${wide[0]["name"]} ${wide[0]["age"]}")
print("${f(ex)} ${ex[0]["name"]}")
"##;
    assert_eq!(run(src), vec!["3 Bob 3", "3 Bob"]);
}

#[test]
fn test_inline_param_array_add_through_function_values_and_callbacks() {
    let src = r##"import { print } from "std/io"
import { push } from "std/array"
import { for } from "std/iter"
type Base = { "balance": Int32 }
val add = (xs: { "balance": Int32 }[]): Null =>
  push(xs, { "balance": 9 })
  return null
val bs: Base[] = [{ "balance": 1 }]
val g = add
g(bs)
val each = (lists: Base[][]): Null =>
  lists.for(l => add(l))
  return null
each([bs])
[bs].for(add)
print("${bs}")
"##;
    assert_eq!(run(src), vec![r#"[{"balance": 1}, {"balance": 9}, {"balance": 9}, {"balance": 9}]"#]);
}

#[test]
fn test_inline_param_record_returned_under_its_declared_type_keeps_the_callers_record() {
    let src = r##"import { print } from "std/io"
type Acc = { "v": Int32, "w": String }
val same = (a: { "v": Int32 }): { "v": Int32 } => a
val viaIf = (a: { "v": Int32 }, c: Boolean): { "v": Int32 } =>
  if c then return a
  return a
val fresh = (a: { "v": Int32 }): { "v": Int32 } => { "v": a["v"] + 1 }
val mixed = (a: { "v": Int32 }, c: Boolean): { "v": Int32 } =>
  if c then return a
  return { "v": 0 }
val c0: Acc = { "v": 1, "w": "x" }
val r = same(c0)
r["v"] = 5
print("${c0["v"]} ${r["w"]}")
val s = viaIf(c0, true)
s["v"] = 6
print("${c0["v"]} ${s["w"]}")
val f = fresh(c0)
f["v"] = 99
print("${c0["v"]} ${f["v"]}")
val m = mixed(c0, true)
m["v"] = 7
print("${c0["v"]}")
"##;
    assert_eq!(run(src), vec!["5 x", "6 x", "6 99", "7"]);
}

#[test]
fn test_inline_param_local_array_returned_under_its_declared_type_shares_the_callers_record() {
    let src = r##"import { print } from "std/io"
import { push } from "std/array"
type Base = { "v": Int32 }
type Acc = { "v": Int32, "id": Int32 }
val wrap = (p: { "v": Int32 }): { "v": Int32 }[] =>
  val l = [p]
  return l
val wrapMixed = (p: { "v": Int32 }): { "v": Int32 }[] =>
  val l = [p]
  push(l, { "v": 9 })
  return l
val b: Base = { "v": 1 }
val w: Acc = { "v": 1, "id": 5 }
val rb = wrap(b)
rb[0]["v"] = 77
val rw = wrap(w)
rw[0]["v"] = 78
print("${b["v"]} ${w["v"]} ${rw[0]["id"]}")
val m = wrapMixed(b)
m[0]["v"] = 5
print("${b["v"]} ${m[1]["v"]}")
"##;
    assert_eq!(run(src), vec!["77 78 5", "5 9"]);
}

#[test]
fn test_inline_param_second_alias_of_a_local_array_may_store_a_record_of_its_own() {
    let src = r##"import { print } from "std/io"
import { push } from "std/array"
type Base = { "v": Int32 }
type Acc = { "v": Int32, "id": Int32 }
val f = (p: { "v": Int32 }) =>
  val l = [p]
  val l2 = l
  push(l2, { "v": 9 })
  l[0]["v"] = 50
  return l
val b: Base = { "v": 1 }
val w: Acc = { "v": 1, "id": 5 }
val rb = f(b)
val rw = f(w)
print("${b["v"]} ${w["v"]} ${rb[1]["v"]} ${rw[1]["v"]}")
"##;
    assert_eq!(run(src), vec!["50 50 9 9"]);
}

fn assert_no_internal_names(msg: &str) {
    assert!(!msg.contains("?T"), "an internal type parameter name leaked into the message: {msg}");
}

#[test]
fn test_inline_param_stored_into_a_container_of_the_declared_record_is_refused_for_a_wider_caller() {
    let head = r##"import { print } from "std/io"
import { push } from "std/array"
type Base = { "v": Int32 }
type Acc = { "v": Int32, "id": Int32 }
val add = (xs: { "v": Int32 }[], p: { "v": Int32 }): Null =>
  push(xs, p)
  p["v"] = 50
  return null
val keep = (p: { "v": Int32 }): { "v": Int32 }[] =>
  val out: { "v": Int32 }[] = []
  push(out, p)
  return out
"##;
    let exact = run(&format!("{head}val b: Base[] = [{{ \"v\": 1 }}]\nval c: Base = {{ \"v\": 1 }}\nadd(b, c)\nval k = keep(c)\nk[0][\"v\"] = 7\nprint(\"${{b}} ${{c[\"v\"]}}\")\n"));
    assert_eq!(exact, vec![r#"[{"v": 1}, {"v": 7}] 7"#]);
    let wide = run_expect_err(&format!("{head}val b: Base[] = [{{ \"v\": 1 }}]\nval c: Acc = {{ \"v\": 1, \"id\": 5 }}\nadd(b, c)\n"));
    assert!(wide.contains("`c` is a Acc, but 'add' stores its `p` parameter with 'push'"), "{wide}");
    assert_no_internal_names(&wide);
    let local = run(&format!("{head}val c: Acc = {{ \"v\": 1, \"id\": 5 }}\nprint(\"${{keep(c)}}\")\n"));
    assert_eq!(local, vec![r#"[{"v": 1}]"#]);
}

#[test]
fn test_inline_param_a_local_function_that_shadows_a_harmless_one_is_judged_as_what_it_is() {
    let err = run_expect_err(r##"import { print } from "std/io"
import { push } from "std/array"
type Acc = { "v": Int32, "id": Int32 }
val touch = (ys: { "v": Int32 }[]): Null =>
  ys[0]["v"] = 1
  return null
val f = (xs: { "v": Int32 }[]): Null =>
  val touch = (ys: { "v": Int32 }[]): Null =>
    push(ys, { "v": 9 })
    return null
  touch(xs)
  return null
val b: Acc[] = [{ "v": 5, "id": 1 }]
f(b)
print("${b}")
"##);
    assert!(err.contains("`b` is a Acc[], but 'f' passes `xs` to 'push', which writes through it"), "{err}");
    assert_no_internal_names(&err);
}

/// `body` run once with the caller's records typed exactly as the parameter declares them (`Base`) and once with
/// records that carry more fields (`Acc`, which adds `owner`): `{R}` stands for the record type, `{lit}` for a
/// literal of it, `{lit2}` for a second one.
fn both_callers(body: &str) -> (Vec<String>, Vec<String>) {
    let head = "import { print } from \"std/io\"\nimport { length, push, at } from \"std/array\"\nimport { for, map, filter, reduce } from \"std/iter\"\ntype Base = { \"balance\": Int32 }\ntype Acc = { \"balance\": Int32, \"owner\": String }\n";
    let exact = body.replace("{R}", "Base").replace("{lit}", "{ \"balance\": 1 }").replace("{lit2}", "{ \"balance\": 2 }");
    let wide = body.replace("{R}", "Acc").replace("{lit}", "{ \"balance\": 1, \"owner\": \"Ann\" }").replace("{lit2}", "{ \"balance\": 2, \"owner\": \"Bob\" }");
    (run(&format!("{head}{exact}")), run(&format!("{head}{wide}")))
}

#[test]
fn test_inline_param_a_var_that_is_later_given_a_record_of_its_own_still_writes_to_the_callers_record() {
    let (exact, wide) = both_callers(
        r##"val a: {R} = {lit}
val f = (x: { "balance": Int32 }): Null =>
  var cur = x
  cur["balance"] = 7
  cur = { "balance": 1 }
  cur["balance"] = 8
  return null
f(a)
print("${a["balance"]}")
val g = (x: { "balance": Int32 }) =>
  var cur = x
  if x["balance"] > 5 then cur = { "balance": 1 }
  return cur
val a2: {R} = {lit}
val r = g(a2)
r["balance"] = 3
print("${a2["balance"]} ${r["balance"]}")
val r2 = g(a)
r2["balance"] = 4
print("${a["balance"]} ${r2["balance"]}")
"##,
    );
    assert_eq!(exact, vec!["7", "3 3", "7 4"]);
    assert_eq!(wide, vec!["7", "3 3", "7 4"]);
}

#[test]
fn test_inline_param_a_local_array_of_the_parameter_given_a_record_of_its_own_keeps_the_callers_record() {
    let (exact, wide) = both_callers(
        r##"val a: {R} = {lit}
val f = (x: { "balance": Int32 }) =>
  val l = [x]
  push(l, { "balance": 1 })
  l.for(y => y["balance"] = y["balance"] + 5)
  return l
val r = f(a)
r[0]["balance"] = r[0]["balance"] + 100
print("${a["balance"]} ${length(r)} ${r[1]["balance"]}")
"##,
    );
    assert_eq!(exact, vec!["106 2 6"]);
    assert_eq!(wide, vec!["106 2 6"]);
}

#[test]
fn test_inline_param_array_parameters_are_decided_one_by_one() {
    let (exact, wide) = both_callers(
        r##"val a: {R} = {lit}
val b: {R} = {lit2}
val accs: {R}[] = [a, b]
val f = (xs: { "balance": Int32 }[], out: { "balance": Int32 }[]): Null =>
  xs.for(x => x["balance"] = 50)
  push(out, { "balance": 3 })
  return null
val out: Base[] = []
f(accs, out)
print("${a["balance"]} ${b["balance"]} ${out[0]["balance"]}")
"##,
    );
    assert_eq!(exact, vec!["50 50 3"]);
    assert_eq!(wide, vec!["50 50 3"]);
    let refused = run_expect_err(
        r##"import { push } from "std/array"
import { for } from "std/iter"
type Acc = { "balance": Int32, "owner": String }
val f = (xs: { "balance": Int32 }[], out: { "balance": Int32 }[]): Null =>
  xs.for(x => x["balance"] = 50)
  push(out, { "balance": 3 })
  return null
val accs: Acc[] = [{ "balance": 1, "owner": "Ann" }]
val out: Acc[] = []
f(accs, out)
"##,
    );
    assert!(refused.contains("`out` is a Acc[], but 'f' passes `out` to 'push', which writes through it"), "{refused}");
    assert_no_internal_names(&refused);
}

#[test]
fn test_inline_param_a_chain_of_functions_that_ends_in_a_store_is_judged_for_each_caller() {
    let body = r##"val f = (xs: { "balance": Int32 }[]): Null =>
  push(xs, { "balance": 4 })
  return null
val g = (ys: { "balance": Int32 }[]): Null => f(ys)
val h = (zs: { "balance": Int32 }[]): Null => g(zs)
val bs: {R}[] = [{lit}]
h(bs)
print("${length(bs)}")
"##;
    let head = "import { print } from \"std/io\"\nimport { length, push } from \"std/array\"\ntype Base = { \"balance\": Int32 }\ntype Acc = { \"balance\": Int32, \"owner\": String }\n";
    let exact = run(&format!("{head}{}", body.replace("{R}", "Base").replace("{lit}", "{ \"balance\": 1 }")));
    assert_eq!(exact, vec!["2"]);
    let wide = run_expect_err(&format!("{head}{}", body.replace("{R}", "Acc").replace("{lit}", "{ \"balance\": 1, \"owner\": \"Ann\" }")));
    assert!(wide.contains("`bs` is a Acc[], but 'h' passes `zs` to 'g'") || wide.contains("which writes through it"), "{wide}");
    assert_no_internal_names(&wide);
}

#[test]
fn test_inline_param_a_chain_of_reads_and_element_writes_reaches_the_callers_records_for_each_caller() {
    let (exact, wide) = both_callers(
        r##"val bump = (xs: { "balance": Int32 }[]) =>
  xs.for(x => x["balance"] = x["balance"] + 1)
  return xs
val twice = (ys: { "balance": Int32 }[]) =>
  bump(ys)
  return bump(ys)
val total = (zs: { "balance": Int32 }[]): Int32 => zs.reduce(0, (s, z) => s + z["balance"])
val accs: {R}[] = [{lit}, {lit2}]
val r = twice(accs)
r[0]["balance"] = r[0]["balance"] + 10
print("${accs[0]["balance"]} ${total(accs)} ${length(r)}")
"##,
    );
    assert_eq!(exact, vec!["13 17 2"]);
    assert_eq!(wide, vec!["13 17 2"]);
}

#[test]
fn test_inline_param_an_element_var_that_is_later_given_a_record_of_its_own_writes_to_the_callers_record() {
    let (exact, wide) = both_callers(
        r##"val f = (xs: { "balance": Int32 }[]) =>
  var best = xs[0]
  best["balance"] = 50
  if length(xs) > 5 then best = { "balance": 1 }
  return best
val accs: {R}[] = [{lit}]
val r = f(accs)
r["balance"] = r["balance"] + 1
print("${r["balance"]} ${accs[0]["balance"]}")
"##,
    );
    assert_eq!(exact, vec!["51 51"]);
    assert_eq!(wide, vec!["51 51"]);
}

#[test]
fn test_inline_param_a_spread_of_the_parameter_keeps_the_callers_records() {
    let (exact, wide) = both_callers(
        r##"val f = (xs: { "balance": Int32 }[]) =>
  val ys = [...xs]
  ys[0]["balance"] = 9
  return ys
val accs: {R}[] = [{lit}, {lit2}]
val r = f(accs)
print("${accs[0]["balance"]} ${length(r)}")
"##,
    );
    assert_eq!(exact, vec!["9 2"]);
    assert_eq!(wide, vec!["9 2"]);
}

#[test]
fn test_inline_param_a_spread_of_the_parameter_beside_a_record_of_its_own_is_judged_per_caller() {
    let body = r##"val f = (xs: { "balance": Int32 }[]) =>
  val ys = [...xs, { "balance": 5 }]
  ys[0]["balance"] = 9
  return ys
val accs: {R}[] = [{lit}]
val r = f(accs)
print("${accs[0]["balance"]} ${length(r)}")
"##;
    let head = "import { print } from \"std/io\"\nimport { length } from \"std/array\"\ntype Base = { \"balance\": Int32 }\ntype Acc = { \"balance\": Int32, \"owner\": String }\n";
    let exact = run(&format!("{head}{}", body.replace("{R}", "Base").replace("{lit}", "{ \"balance\": 1 }")));
    assert_eq!(exact, vec!["9 2"]);
    let wide = run(&format!("{head}{}", body.replace("{R}", "Acc").replace("{lit}", "{ \"balance\": 1, \"owner\": \"Ann\" }")));
    assert_eq!(wide.len(), 1, "{wide:?}");
}

#[test]
fn test_inline_param_array_chain_through_another_module_is_judged_for_each_caller() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_recgen_arr_{}", id));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);
    fs::write(dir.join("lib.lin"), r#"import { push } from "std/array"
import { for } from "std/iter"
export val add = (xs: { "v": Int32 }[]): Null =>
  push(xs, { "v": 9 })
  return null
export val bump = (xs: { "v": Int32 }[]) =>
  xs.for(x => x["v"] = x["v"] + 1)
  return xs
"#).unwrap();
    let head = r#"import { print } from "std/io"
import { add, bump } from "./lib"
type Base = { "v": Int32 }
type Acc = { "v": Int32, "id": Int32 }
val viaAdd = (ys: { "v": Int32 }[]): Null => add(ys)
val viaBump = (ys: { "v": Int32 }[]) => bump(ys)
val bs: Base[] = [{ "v": 1 }]
val accs: Acc[] = [{ "v": 1, "id": 5 }]
"#;
    let build = |tail: &str| {
        let main = dir.join("main.lin");
        fs::write(&main, format!("{head}{tail}")).unwrap();
        let bin = dir.join("main_bin");
        let out = lin_cmd().args(["build", main.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws).output().unwrap();
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).to_string() + &String::from_utf8_lossy(&out.stdout));
        }
        let run_out = Command::new(&bin).output().unwrap();
        let _ = fs::remove_file(&bin);
        Ok(String::from_utf8_lossy(&run_out.stdout).lines().map(str::to_string).collect::<Vec<_>>())
    };
    for pass in ["cold", "warm"] {
        let ok = build("viaAdd(bs)\nval r = viaBump(accs)\nprint(\"${bs} ${accs} ${r[0][\"id\"]}\")\n").unwrap();
        assert_eq!(ok, vec![r#"[{"v": 1}, {"v": 9}] [{"v": 2, "id": 5}] 5"#], "{pass}");
        let err = build("viaAdd(accs)\n").unwrap_err();
        assert!(err.contains("`accs` is a Acc[], but 'viaAdd' passes `ys` to 'add', which writes through it") || err.contains("`accs` is a Acc[], but 'viaAdd'"), "{pass}: {err}");
        assert_no_internal_names(&err);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_inline_param_check_time_grows_in_proportion_to_the_number_of_functions() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_recgen_time_{}", id));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);
    let source = |n: usize| {
        let mut s = String::from("import { push } from \"std/array\"\nimport { for } from \"std/iter\"\n");
        for i in 0..n {
            s.push_str(&format!("val f{i} = (xs: {{ \"b\": Int32 }}[]): Null =>\n  push(xs, {{ \"b\": {i} }})\n  xs.for(x => x[\"b\"] = x[\"b\"] + 1)\n  return null\n"));
        }
        s.push_str("val bs: { \"b\": Int32 }[] = []\nf0(bs)\n");
        s
    };
    let fastest = |n: usize| {
        let file = dir.join(format!("m{n}.lin"));
        fs::write(&file, source(n)).unwrap();
        (0..3)
            .map(|_| {
                let t = std::time::Instant::now();
                let out = lin_cmd().args(["check", file.to_str().unwrap()]).current_dir(&ws).output().unwrap();
                assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
                t.elapsed()
            })
            .min()
            .unwrap()
    };
    let small = fastest(30);
    let large = fastest(300);
    let _ = fs::remove_dir_all(&dir);
    assert!(large < small * 30, "checking 300 functions took {large:?} against {small:?} for 30: more than linear growth");
}

#[test]
fn test_inline_param_declared_record_return_binds_the_parameter_the_body_returns_through_a_chain() {
    let (exact, wide) = both_callers(
        r##"val pick = (a: { "balance": Int32 }, b: { "balance": Int32 }): { "balance": Int32 } => b
val outer = (a: { "balance": Int32 }, b: { "balance": Int32 }): { "balance": Int32 } => pick(a, b)
val wrap = (p: { "balance": Int32 }): { "balance": Int32 }[] =>
  val l = [p]
  p["balance"] = p["balance"] + 100
  return l
val wrapAgain = (p: { "balance": Int32 }): { "balance": Int32 }[] => wrap(p)
val a: {R} = {lit}
val b: {R} = {lit2}
val r = outer(a, b)
r["balance"] = r["balance"] + 1000
val rs = wrapAgain(a)
rs[0]["balance"] = rs[0]["balance"] + 10000
print("${a["balance"]} ${b["balance"]} ${r["balance"]} ${rs[0]["balance"]}")
"##,
    );
    assert_eq!(exact, vec!["10101 1002 1002 10101"]);
    assert_eq!(wide, vec!["10101 1002 1002 10101"]);
}

#[test]
fn test_inline_param_stored_through_another_function_is_refused_for_a_wider_caller() {
    let head = r##"import { print } from "std/io"
import { push } from "std/array"
type Base = { "v": Int32 }
type Acc = { "v": Int32, "id": Int32 }
val add = (xs: { "v": Int32 }[], p: { "v": Int32 }): Null =>
  push(xs, p)
  return null
val via = (ys: { "v": Int32 }[], q: { "v": Int32 }): Null => add(ys, q)
val b: Base[] = [{ "v": 1 }]
"##;
    let exact = run(&format!("{head}val c: Base = {{ \"v\": 2 }}\nvia(b, c)\nc[\"v\"] = 3\nprint(\"${{b}}\")\n"));
    assert_eq!(exact, vec![r#"[{"v": 1}, {"v": 3}]"#]);
    let wide = run_expect_err(&format!("{head}val c: Acc = {{ \"v\": 2, \"id\": 5 }}\nvia(b, c)\n"));
    assert!(wide.contains("`c` is a Acc, but 'via' stores its `q` parameter with 'push'"), "{wide}");
    assert_no_internal_names(&wide);
}

#[test]
fn test_inline_param_declared_record_return_joining_the_parameter_with_a_record_of_its_own_gives_the_callers_record() {
    let r = r#"{ "balance": Int32 }"#;
    let shapes: Vec<(&str, String, bool, &str)> = vec![
        ("if/else", format!("(p: {r}, c: Boolean): {r} => if c then p else {{ \"balance\": 5 }}"), false, "9 2 9 7"),
        ("else/if", format!("(p: {r}, c: Boolean): {r} => if c then {{ \"balance\": 5 }} else p"), false, "7 2 9 7"),
        ("match", format!("(p: {r}, c: Boolean): {r} =>\n  return match c\n    is true => p\n    else => {{ \"balance\": 5 }}"), false, "9 2 9 7"),
        ("nested if", format!("(p: {r}, c: Boolean): {r} => if c then (if p[\"balance\"] > 100 then {{ \"balance\": 6 }} else p) else {{ \"balance\": 5 }}"), false, "9 2 9 7"),
        ("early return", format!("(p: {r}, c: Boolean): {r} =>\n  if c then return p\n  return {{ \"balance\": 5 }}"), false, "9 2 9 7"),
        ("two parameters", format!("(p: {r}, q: {r}, c: Boolean): {r} => if c then p else q"), true, "9 7 9 7"),
        ("two parameters and a record", format!("(p: {r}, q: {r}, c: Boolean): {r} => if c then p else (if p[\"balance\"] > 100 then q else {{ \"balance\": 5 }})"), true, "9 2 9 7"),
        ("val", format!("(p: {r}, c: Boolean): {r} =>\n  val u = if c then p else {{ \"balance\": 5 }}\n  return u"), false, "9 2 9 7"),
        ("alias", format!("(p: {r}, c: Boolean): {r} =>\n  val u = p\n  return if c then u else {{ \"balance\": 5 }}"), false, "9 2 9 7"),
        ("var", format!("(p: {r}, c: Boolean): {r} =>\n  var cur = {{ \"balance\": 5 }}\n  if c then cur = p\n  return cur"), false, "9 2 9 7"),
        ("coalesce", format!("(p: {r}, c: Boolean): {r} =>\n  val n = if c then p else null\n  return n ?? {{ \"balance\": 5 }}"), false, "9 2 9 7"),
    ];
    for (name, f, two, want) in shapes {
        let args = |c: &str| if two { format!("a, b, {c}") } else { format!("a, {c}") };
        let body = format!(
            "val f = {f}\nval a: {{R}} = {{lit}}\nval b: {{R}} = {{lit2}}\nval r1 = f({})\nr1[\"balance\"] = 9\nval r2 = f({})\nr2[\"balance\"] = 7\nprint(\"${{a[\"balance\"]}} ${{b[\"balance\"]}} ${{r1[\"balance\"]}} ${{r2[\"balance\"]}}\")\n",
            args("true"),
            args("false")
        );
        let (exact, wide) = both_callers(&body);
        assert_eq!(exact, vec![want.to_string()], "{name}, exact caller");
        assert_eq!(wide, vec![want.to_string()], "{name}, wider caller");
    }
}

#[test]
fn test_inline_param_declared_record_return_joined_through_siblings_recursion_and_dot_calls() {
    let (exact, wide) = both_callers(
        r##"val f = (p: { "balance": Int32 }, c: Boolean): { "balance": Int32 } => if c then p else { "balance": 5 }
val g = (p: { "balance": Int32 }): { "balance": Int32 } => f(p, true)
val h = (p: { "balance": Int32 }): { "balance": Int32 } => p.g()
val rec = (p: { "balance": Int32 }, n: Int32): { "balance": Int32 } => if n == 0 then p else rec(p, n - 1)
val a: {R} = {lit}
val r = h(a)
r["balance"] = 9
print("${a["balance"]}")
val s = a.f(true)
s["balance"] = 10
print("${a["balance"]}")
val t = rec(a, 3)
t["balance"] = 11
print("${a["balance"]}")
val u = a.g()
u["balance"] = 12
print("${a["balance"]}")
"##,
    );
    assert_eq!(exact, vec!["9", "10", "11", "12"]);
    assert_eq!(wide, vec!["9", "10", "11", "12"]);
}

#[test]
fn test_inline_param_array_and_map_literal_arguments_take_their_element_type_from_existing_records() {
    let (exact, wide) = both_callers(
        r##"val bump = (xs: { "balance": Int32 }[]): Null =>
  xs.for(x => x["balance"] = 20)
  return null
val bumpMap = (m: { String: { "balance": Int32 } }): Null =>
  m["k"]["balance"] = 30
  return null
val top = (xs: { "balance": Int32 }[]) => xs[0]
val a: {R} = {lit}
val b: {R} = {lit2}
bump([a, b])
print("${a["balance"]} ${b["balance"]}")
val c: {R} = {lit}
bump([c, { "balance": 5 }])
print("${c["balance"]}")
val d: {R} = {lit}
bumpMap({ "k": d })
print("${d["balance"]}")
val e: {R} = {lit}
val es = [e]
bump(es)
print("${e["balance"]}")
val f: {R} = {lit}
bump([...[f], f])
print("${f["balance"]}")
val g: {R} = {lit}
val first = top([g])
first["balance"] = 40
print("${g["balance"]}")
bump([{ "balance": 7 }])
"##,
    );
    assert_eq!(exact, vec!["20 20", "20", "30", "20", "20", "40"]);
    assert_eq!(wide, vec!["20 20", "20", "30", "20", "20", "40"]);
}

#[test]
fn test_inline_param_literal_records_inside_a_literal_argument_keep_the_declared_field_types() {
    let out = run(r##"import { print } from "std/io"
type Acc = { "n": Int64, "owner": String }
val a: Acc = { "n": 1, "owner": "Ann" }
val first = (xs: { "n": Int64 }[]): Int64 => xs[0]["n"]
val total = (xs: { "n": Int64 }[]): Int64 => xs[0]["n"] + xs[1]["n"]
print("${first([{ "n": -44 }])} ${total([a, { "n": -44 }])}")
"##);
    assert_eq!(out, vec!["-44 -43"]);
}

#[test]
fn test_inline_param_a_record_holding_the_parameter_that_is_later_given_a_record_of_its_own_shares_the_callers_record() {
    let (exact, wide) = both_callers(
        r##"val f = (p: { "balance": Int32 }, c: Boolean): Int32 =>
  val box = { "n": 1, "r": p }
  if c then box["r"] = { "balance": 2 }
  box["r"]["balance"] = 50
  return box["n"]
val g = (p: { "balance": Int32 }): Null =>
  val box = { "r": p }
  box["r"] = { "balance": 2 }
  return null
val a: {R} = {lit}
f(a, false)
print("${a["balance"]}")
val b: {R} = {lit}
f(b, true)
print("${b["balance"]}")
val c: {R} = {lit}
g(c)
g({ "balance": 1 })
print("${c["balance"]}")
"##,
    );
    assert_eq!(exact, vec!["50", "1", "1"]);
    assert_eq!(wide, vec!["50", "1", "1"]);
}

#[test]
fn test_inline_param_a_mismatch_between_two_records_of_the_same_shape_does_not_print_the_type_twice() {
    let err = run_expect_err(
        r##"import { print } from "std/io"
val f = (p: { "balance": Int32 }): Null =>
  val h = { "r": { "x": p } }
  h["r"]["x"] = { "balance": 3 }
  return null
f({ "balance": 1 })
"##,
    );
    assert!(!err.contains("Expected type"), "{err}");
    assert!(err.contains("inline record parameter"), "{err}");
    assert_no_internal_names(&err);
}

// A nested record of an inline record parameter is the caller's: a write through any of these names
// reaches it, whatever other fields it has (#1114).
#[test]
fn test_a_write_through_a_nested_record_of_a_wider_caller_reaches_it() {
    let src = r##"import { print } from "std/io"
val direct = (h: { "a": { "b": { "n": Int32 } } }): Null =>
  h["a"]["b"]["n"] = 7
  return null
val chain = (h: { "a": { "b": { "n": Int32 } } }): Null =>
  val m = h["a"]
  val k = m["b"]
  k["n"] = k["n"] + 1
  m["b"]["n"] = m["b"]["n"] + 1
  return null
val destructured = (h: { "a": { "b": { "n": Int32 } } }): Null =>
  val { b } = h["a"]
  b["n"] = b["n"] + 1
  return null
val picked = (h: { "r": { "n": Int32 }, "s": { "n": Int32 } }, first: Boolean): Null =>
  val r = if first then h["r"] else h["s"]
  r["n"] = 50
  return null
val matched = (h: { "r": { "n": Int32 }, "s": { "n": Int32 } }): Null =>
  val r = match h["r"]["n"]
    is 50 => h["r"]
    else => h["s"]
  r["n"] = r["n"] + 1
  return null
val rebound = (h: { "r": { "n": Int32 }, "s": { "n": Int32 } }): Null =>
  var r = h["r"]
  r["n"] = 3
  r = h["s"]
  r["n"] = 4
  return null
val o = { "a": { "b": { "n": 1, "q": "q" }, "w": 1.5 } }
direct(o)
print(o)
chain(o)
print(o)
destructured(o)
print(o)
val p = { "r": { "n": 1, "e": "e" }, "s": { "n": 2, "e": "f" } }
picked(p, true)
picked(p, false)
print(p)
matched(p)
print(p)
rebound(p)
print(p)
"##;
    let want = [
        r#"{"a": {"b": {"n": 7, "q": "q"}, "w": 1.5}}"#,
        r#"{"a": {"b": {"n": 9, "q": "q"}, "w": 1.5}}"#,
        r#"{"a": {"b": {"n": 10, "q": "q"}, "w": 1.5}}"#,
        r#"{"r": {"n": 50, "e": "e"}, "s": {"n": 50, "e": "f"}}"#,
        r#"{"r": {"n": 51, "e": "e"}, "s": {"n": 50, "e": "f"}}"#,
        r#"{"r": {"n": 3, "e": "e"}, "s": {"n": 4, "e": "f"}}"#,
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// A nested record that has to be copied for the use made of it: a write would not reach the caller's
// record, so the call with a wider record is refused.
#[test]
fn test_a_write_to_a_copy_of_a_nested_record_is_refused() {
    let prelude = r##"import { print } from "std/io"
import { push } from "std/array"
import { for } from "std/iter"
type N = { "n": Int32 }
val named = (x: N): Null =>
  x["n"] = 5
  return null
val same = <T>(x: T, k: Int32): T => x
val inner = (h: { "r": { "n": Int32 } }): N => h["r"]
"##;
    let bodies = [
        "  named(h[\"r\"])\n",
        "  val xs = [h[\"r\"]]\n  xs[0][\"n\"] = 5\n",
        "  val box = { \"in\": h[\"r\"] }\n  box[\"in\"][\"n\"] = 5\n",
        "  val keep: N[] = []\n  keep.push(h[\"r\"])\n",
        "  [h[\"r\"]].for(x => x[\"n\"] = 5)\n",
        "  val r = same(h[\"r\"], 1)\n  r[\"n\"] = 5\n",
        "  val r = inner(h)\n  r[\"n\"] = 5\n",
        "  var r: N = { \"n\": 0 }\n  if h[\"r\"][\"n\"] > 0 then\n    r = h[\"r\"]\n  r[\"n\"] = 5\n",
    ];
    for body in bodies {
        let define = format!("{prelude}val f = (h: {{ \"r\": {{ \"n\": Int32 }} }}): Null =>\n{body}  return null\n");
        let err = run_expect_err(&format!("{define}val o = {{ \"r\": {{ \"n\": 1, \"e\": \"e\" }} }}\nf(o)\n"));
        assert!(err.contains("would not reach"), "{body}: {err}");
        // A caller whose record is exactly the declared one is unaffected.
        run(&format!("{define}val o = {{ \"r\": {{ \"n\": 1 }} }}\nf(o)\n"));
    }
}

// Reading a copy of a nested record is allowed, and an annotation asks for a copy of its own.
#[test]
fn test_a_copy_of_a_nested_record_may_be_read() {
    let src = r##"import { print } from "std/io"
type N = { "n": Int32 }
val show = (x: N): Null => print(x)
val f = (h: { "r": { "n": Int32 } }): Null =>
  show(h["r"])
  val c: N = h["r"]
  print(c)
  print([h["r"]])
  print({ "in": h["r"] })
  var own: N = h["r"]
  own["n"] = 5
  print(own)
  return null
val o = { "r": { "n": 1, "e": "e" } }
f(o)
print(o)
"##;
    assert_eq!(run(src), [r#"{"n": 1}"#, r#"{"n": 1}"#, r#"[{"n": 1}]"#, r#"{"in": {"n": 1}}"#, r#"{"n": 5}"#, r#"{"r": {"n": 1, "e": "e"}}"#]);
}

// The refusal holds where the call is inside an imported module.
#[test]
fn test_a_lost_nested_write_is_refused_across_modules() {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let lib = format!("lin_nested_lib_{id}");
    let mid = format!("lin_nested_mid_{id}");
    let main = ws.join(format!("target/lin_nested_main_{id}.lin"));
    fs::write(
        ws.join(format!("target/{lib}.lin")),
        "type N = { \"n\": Int32 }\nval named = (x: N): Null =>\n  x[\"n\"] = 10\n  return null\nexport val bad = (h: { \"r\": { \"n\": Int32 } }): Null => named(h[\"r\"])\n",
    )
    .unwrap();
    fs::write(
        ws.join(format!("target/{mid}.lin")),
        format!("import {{ bad }} from \"./{lib}\"\nexport val go = (): Null =>\n  val o = {{ \"r\": {{ \"n\": 1, \"e\": \"e\" }} }}\n  bad(o)\n  return null\n"),
    )
    .unwrap();
    for source in [
        format!("import {{ bad }} from \"./{lib}\"\nval o = {{ \"r\": {{ \"n\": 1, \"e\": \"e\" }} }}\nbad(o)\n"),
        format!("import {{ go }} from \"./{mid}\"\ngo()\n"),
    ] {
        fs::write(&main, source).unwrap();
        let out = lin_cmd().args(["build", main.to_str().unwrap(), "-o", main.with_extension("").to_str().unwrap()]).output().unwrap();
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("would not reach"), "{err}");
    }
    for f in [main, ws.join(format!("target/{lib}.lin")), ws.join(format!("target/{mid}.lin"))] {
        let _ = fs::remove_file(f);
    }
}

// A record stored or handed on out of an inline record parameter is refused for a wider caller, and the
// error names the binding that keeps only the declared fields, which works wherever the copy goes.
#[test]
fn test_the_refusal_to_keep_a_copy_names_a_binding_that_works() {
    let program = |body: &str| {
        format!(
            r##"import {{ print }} from "std/io"
import {{ push }} from "std/array"
type Addr = {{ "city": String }}
type Box = {{ "last": Addr }}
val f = (u: {{ "addr": {{ "city": String }} }}): Null =>
{body}
  return null
val o = {{ "addr": {{ "city": "Leeds", "zip": "LS1" }} }}
f(o)
print(o)
"##
        )
    };
    let forms = [
        ("  val seen: Addr[] = []\n  seen.push(KEPT)\n  print(seen)", r#"[{"city": "Leeds"}]"#),
        ("  val by: {{ String: Addr }} = {{}}\n  by[\"a\"] = KEPT\n  print(by)", r#"{"a": {"city": "Leeds"}}"#),
        ("  val box: Box = {{ \"last\": {{ \"city\": \"York\" }} }}\n  box[\"last\"] = KEPT\n  print(box)", r#"{"last": {"city": "Leeds"}}"#),
        ("  val kept = KEPT\n  val get = (): String => kept[\"city\"]\n  val gets: (() => String)[] = []\n  gets.push(get)\n  print(gets[0]())", "Leeds"),
    ];
    for (form, want) in forms {
        let form = form.replace("{{", "{").replace("}}", "}");
        let direct = program(&form.replace("KEPT", "u[\"addr\"]"));
        let bound = program(&format!(
            "  val part: {{ \"city\": String }} = u[\"addr\"]\n{}",
            form.replace("KEPT", "part")
        ));
        let out = run(&bound);
        assert_eq!(out, [want, r#"{"addr": {"city": "Leeds", "zip": "LS1"}}"#], "{bound}");
        if let Some(out) = run_asan_case(&bound, false, false) {
            assert_eq!(out.len(), 2);
        }
        if !direct.contains("val kept =") {
            let err = run_expect_err(&direct);
            assert!(err.contains(r#"bind it first: `val part: { "city": String } = u["addr"]`"#), "{direct}\n{err}");
        }
    }
}
