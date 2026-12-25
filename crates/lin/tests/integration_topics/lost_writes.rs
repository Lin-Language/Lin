//! A write must never land silently on a copy (#1036). A named record type holds exactly its declared
//! fields, so a record of another layout handed to it is converted to a copy: a call whose callee
//! writes through such a parameter is a compile error naming the value, the function, the parameter
//! and the write. A value that is an `AnyVal` narrowed to a record may be exactly that record at run
//! time, so there the finding is a warning.

#[allow(unused_imports)]
use super::*;

const HDR: &str = r##"import { print } from "std/io"
import { for, map } from "std/iter"
import { async, await } from "std/async"
import { push } from "std/array"
type User = { "name": String, "age": Int32 }
type Named = { "name": String }
val rename = (n: Named): Null =>
  n["name"] = "Bob"
  return null
val user: User = { "name": "Al", "age": 3 }
"##;

/// `lin check` output and whether it succeeded, for a program that is only type-checked.
fn check(source: &str) -> (bool, String) {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = workspace_root().join(format!("target/lin_lost_{}.lin", id));
    fs::write(&path, source).unwrap();
    let out = lin_cmd().args(["check", path.to_str().unwrap()]).current_dir(workspace_root()).output().unwrap();
    let _ = fs::remove_file(&path);
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout)))
}

fn refused(body: &str) {
    let (ok, text) = check(&format!("{HDR}{body}"));
    assert!(!ok && text.contains("would not reach"), "expected a lost-write error for:\n{body}\ngot: {text}");
}

fn accepted(body: &str) {
    let (ok, text) = check(&format!("{HDR}{body}"));
    assert!(ok && !text.contains("arning"), "expected no error and no warning for:\n{body}\ngot: {text}");
}

fn warned(body: &str) {
    let (ok, text) = check(&format!("{HDR}{body}"));
    assert!(ok && text.contains("may"), "expected a warning only for:\n{body}\ngot: {text}");
}

/// Build the modules of a program in a directory and return whether the build succeeded with its text.
fn check_modules(files: &[(&str, &str)]) -> (bool, String) {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = workspace_root().join(format!("target/lin_lost_dir_{}", id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for (name, src) in files {
        fs::write(dir.join(name), src).unwrap();
    }
    let out = lin_cmd().args(["check", dir.join("main.lin").to_str().unwrap()]).current_dir(workspace_root()).output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout)))
}

#[test]
fn test_write_through_a_copied_named_parameter_is_refused() {
    refused("rename(user)\n");
    refused("user.rename()\n");
    refused("val f = rename\nf(user)\n");
    refused("val viaAlias = (n: Named): Null =>\n  val m = n\n  m[\"name\"] = \"Bob\"\n  return null\nviaAlias(user)\n");
    refused("val viaVar = (n: Named): Null =>\n  var m = n\n  m[\"name\"] = \"Bob\"\n  return null\nviaVar(user)\n");
    refused("val outer = (n: Named): Null =>\n  rename(n)\n  return null\nouter(user)\n");
    refused("val mk = (n: Named): (() => Null) =>\n  return () => rename(n)\nmk(user)\n");
    refused("val rd = (x: Int32, n: Named = user): Null =>\n  n[\"name\"] = \"Bob\"\n  return null\nrd(1)\n");
    refused("val inl = (n: { \"name\": String }): Null =>\n  rename(n)\n  return null\ninl(user)\n");
}

#[test]
fn test_the_error_names_the_value_the_function_and_the_write() {
    let (ok, text) = check(&format!("{HDR}rename(user)\n"));
    assert!(!ok);
    assert!(text.contains("`user` is a User"), "{text}");
    assert!(text.contains("'rename' takes a `Named`"), "{text}");
    assert!(text.contains("n[\"name\"]"), "{text}");
    assert!(text.contains("val copy: Named = user"), "{text}");
    assert!(text.contains("inline record type"), "{text}");
}

#[test]
fn test_writes_of_every_shape_through_a_copy_are_refused() {
    refused("val ew = (ns: Named[]): Null =>\n  ns[0][\"name\"] = \"B\"\n  return null\nval us: User[] = [user]\new(us)\n");
    refused("val stored = (n: Named): Null =>\n  val l = [n]\n  l[0][\"name\"] = \"Bob\"\n  return null\nstored(user)\n");
    refused("val viaAsync = (n: Named): Null =>\n  val p = async(() => rename(n))\n  await(p)\n  return null\nviaAsync(user)\n");
    refused("val id = (n: Named): Named => n\nval c = id(user)\nc[\"name\"] = \"Z\"\n");
    refused("type Team = { \"lead\": User, \"size\": Int32 }\ntype NTeam = { \"lead\": Named }\nval rl = (t: NTeam): Null =>\n  t[\"lead\"][\"name\"] = \"Bob\"\n  return null\nval team: Team = { \"lead\": user, \"size\": 1 }\nrl(team)\n");
}

#[test]
fn test_calls_through_library_functions_and_function_values_are_refused() {
    refused("val us: User[] = [user]\nus.for(rename)\n");
    refused("val us: User[] = [user]\nus.for(u => rename(u))\n");
    refused("val us: User[] = [user]\nval r = us.map(rename)\n");
    refused("val g: ({ \"name\": String }) => Null = rename\ng(user)\n");
}

#[test]
fn test_overloads_and_imports_are_refused() {
    refused("val w = (n: Named): Null =>\n  n[\"name\"] = \"Bob\"\n  return null\nval w = (i: Int32): Null => null\nw(user)\n");
    let (ok, text) = check_modules(&[
        ("lib.lin", "export type Named = { \"name\": String }\nexport val rename = (n: Named): Null =>\n  n[\"name\"] = \"Bob\"\n  return null\n"),
        ("main.lin", "import { rename } from \"./lib\"\ntype User = { \"name\": String, \"age\": Int32 }\nval user: User = { \"name\": \"Al\", \"age\": 3 }\nrename(user)\n"),
    ]);
    assert!(!ok && text.contains("would not reach"), "{text}");
}

#[test]
fn test_unions_and_sum_variants_are_refused() {
    refused("val ru = (x: Named | Null): Null =>\n  if x != null then x[\"name\"] = \"Bob\"\n  return null\nru(user)\n");
    let sum = "type Circle = { \"kind\": \"circle\", \"r\": Int32 }\ntype Sq = { \"kind\": \"sq\", \"s\": Int32 }\ntype Shape = Circle | Sq\nval sh: Shape = { \"kind\": \"circle\", \"r\": 1 }\n";
    refused(&format!("{sum}val grow = (c: Circle): Null =>\n  c[\"r\"] = 99\n  return null\nmatch sh\n  is Circle => grow(sh)\n  else => null\n"));
}

#[test]
fn test_write_through_a_copy_made_after_an_is_test_is_refused() {
    refused("type Opt = { \"name\": String | Null }\nval o: Opt = { \"name\": \"Al\" }\nmatch o\n  is Named => rename(o)\n  else => null\n");
    refused("val u2: User | Int32 = user\nmatch u2\n  is Named => rename(u2)\n  else => null\n");
}

#[test]
fn test_a_value_that_may_be_exactly_the_record_is_warned_about() {
    warned("val ra = (x: AnyVal): Null =>\n  match x\n    is Named => rename(x)\n    else => null\n  return null\nra(user)\n");
    warned("val ra = (x: AnyVal): Null =>\n  match x\n    is Named =>\n      var v = x\n      v[\"name\"] = \"Bob\"\n    else => null\n  return null\nra(user)\n");
    warned("val ra = (x: AnyVal): Null =>\n  match x\n    is Named =>\n      val l = [x]\n      l[0][\"name\"] = \"Bob\"\n    else => null\n  return null\nra(user)\n");
}

#[test]
fn test_a_warned_program_still_builds_and_runs() {
    let src = format!(
        "{HDR}val ra = (x: AnyVal): Null =>\n  match x\n    is Named => rename(x)\n    else => null\n  return null\nval exact: Named = {{ \"name\": \"Al\" }}\nra(exact)\nprint(exact[\"name\"])\n"
    );
    assert_eq!(run(&src), &["Bob"]);
}

#[test]
fn test_calls_that_lose_no_write_are_accepted() {
    accepted("val read = (n: Named): String => n[\"name\"]\nprint(read(user))\n");
    accepted("rename({ \"name\": \"x\", \"age\": 4 })\n");
    accepted("val mkU = (): User => { \"name\": \"x\", \"age\": 4 }\nrename(mkU())\n");
    accepted("val exact: Named = { \"name\": \"Al\" }\nrename(exact)\n");
    accepted("val copy: Named = user\nrename(copy)\n");
    accepted("val id = (n: Named): Named => n\nval c = id(user)\nprint(c[\"name\"])\n");
    accepted("val inl = (n: { \"name\": String }): Null =>\n  n[\"name\"] = \"Cy\"\n  return null\ninl(user)\n");
    accepted("val inl = (n: { \"name\": String }): Null =>\n  n[\"name\"] = \"Cy\"\n  return null\nval f: ({ \"name\": String }) => Null = inl\nf(user)\n");
    accepted("val inl = (n: { \"name\": String }): Null =>\n  n[\"name\"] = \"Cy\"\n  return null\nval g: (Named) => Null = inl\ng(user)\n");
    accepted("type Team = { \"lead\": User, \"size\": Int32 }\ntype LTeam = { \"lead\": User }\nval rl = (t: LTeam): Null =>\n  t[\"lead\"][\"name\"] = \"Ed\"\n  return null\nval team: Team = { \"lead\": user, \"size\": 1 }\nrl(team)\n");
    accepted("val call = (g: (Named) => Null, u: User): Null =>\n  g(u)\n  return null\ncall(rename, user)\n");
}

#[test]
fn test_accepted_calls_keep_their_writes() {
    let src = format!(
        r##"{HDR}val inl = (n: {{ "name": String }}): Null =>
  n["name"] = "Cy"
  return null
inl(user)
print(user["name"])
val f: ({{ "name": String }}) => Null = inl
user["name"] = "Dd"
f(user)
print(user["name"])
val copy: Named = user
rename(copy)
print("${{copy["name"]}} ${{user["name"]}}")
"##
    );
    assert_eq!(run(&src), &["Cy", "Cy", "Bob Cy"]);
}

const BEST: &str = r##"import { print } from "std/io"
import { reduce } from "std/iter"
type Acc = { "v": Int32, "id": Int32 }
type Base = { "v": Int32 }
val best = (xs: { "v": Int32 }[]) => xs.reduce({ "v": 0 }, (acc, x) => if x["v"] > acc["v"] then x else acc)
"##;

/// #1041: a record-literal seed over an inline record array parameter gives the caller's record when the
/// result is an element, and the fresh seed otherwise.
#[test]
fn test_reduce_with_a_record_seed_returns_the_callers_record() {
    let src = format!(
        r##"{BEST}val b: Acc[] = [{{ "v": 3, "id": 2 }}, {{ "v": 1, "id": 9 }}]
val r = best(b)
r["v"] = 50
print("${{b}}")
val none: Acc[] = []
val s = best(none)
s["v"] = 7
print("${{s}} ${{none}}")
val e: Base[] = [{{ "v": 4 }}]
val t = best(e)
t["v"] = 60
print("${{e}}")
"##
    );
    assert_eq!(run(&src), &[r#"[{"v": 50, "id": 2}, {"v": 1, "id": 9}]"#, "{\"v\": 7} []", r#"[{"v": 60}]"#]);
}

const NARROWED: &str = r##"import { print } from "std/io"
import { for } from "std/iter"
type Base = { "v": Int32 }
type Acc = { "v": Int32, "id": Int32 }
type Opt = { "v": Int32 | Null }
val hw = (q: Base): Null =>
  q["v"] = q["v"] + 1000
  return null
val hwi = (q: { "v": Int32 }): Null =>
  q["v"] = q["v"] + 2000
  return null
"##;

#[test]
fn test_a_narrowed_value_in_an_array_literal_passed_to_a_callback_is_not_lost_silently() {
    let nullable = |f: &str| {
        format!(
            "{NARROWED}{f}\nval c: Opt = {{ \"v\": 1 }}\nmatch c\n  is Base =>\n    [c].for(f)\n    null\n  else => print(\"else\")\nprint(\"root ${{c[\"v\"] ?? -1}}\")\n"
        )
    };
    let through_helper = nullable("val f = (p: { \"v\": Int32 }) =>\n  hw(p)\n  return null");
    let (ok, text) = check(&through_helper);
    assert!(!ok && text.contains("would not reach"), "got: {text}");
    let through_inline = nullable("val f = (p: { \"v\": Int32 }) =>\n  hwi(p)\n  return null");
    let (ok, text) = check(&through_inline);
    assert!(!ok && text.contains("would not reach"), "got: {text}");
    let any = format!(
        "{NARROWED}val f = (p: {{ \"v\": Int32 }}) =>\n  hw(p)\n  return null\nval a: Acc = {{ \"v\": 1, \"id\": 5 }}\nval c: AnyVal = a\nmatch c\n  is Base =>\n    [c].for(f)\n    null\n  else => print(\"else\")\nprint(\"root ${{a[\"v\"]}}\")\n"
    );
    let (ok, text) = check(&any);
    assert!(ok && text.contains("may"), "got: {text}");
}

#[test]
fn test_scan_with_a_record_seed_returns_the_callers_records() {
    let src = r##"import { print } from "std/io"
import { scan } from "std/array"
type Acc = { "v": Int32, "id": Int32 }
val b: Acc[] = [{ "v": 3, "id": 2 }]
val f = (xs: { "v": Int32 }[]) => xs.scan({ "v": 0 }, (acc, x) => if x["v"] > acc["v"] then x else acc)
val r = f(b)
r[1]["v"] = 50
print(b[0]["v"])
print(r)
val e: Acc[] = []
print(f(e))
"##;
    assert_eq!(run(src), &["50", r#"[{"v": 0}, {"v": 50, "id": 2}]"#, r#"[{"v": 0}]"#]);
}

/// A record put in a union stays the caller's record, whether the member it fits is named or inline,
/// through aliases and `T`-typed flows.
#[test]
fn test_a_record_in_a_union_stays_the_callers_record_through_aliases_and_generics() {
    let case = |decl: &str, ut: &str, body: &str| {
        let write = "match v\n  is Int32 => null\n  else =>\n    v[\"name\"] = \"Bob\"\n    null\nprint(user[\"name\"])\n";
        let src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ push }} from \"std/array\"\ntype User = {{ \"name\": String, \"age\": Int32 }}\nval user: User = {{ \"name\": \"Al\", \"age\": 3 }}\n{decl}{}{write}",
            body.replace("UT", ut)
        );
        run(&src).join(" ")
    };
    let flows = [
        "val v: UT = user\n",
        "val a: UT[] = []\npush(a, user)\nval v = a[0]\n",
        "val idf = <T>(t: T): T => t\nval v: UT = idf(user)\n",
    ];
    for flow in flows {
        assert_eq!(case("type N = { \"name\": String }\n", "(N | Int32)", flow), "Bob", "named member: {flow}");
        assert_eq!(case("type N0 = { \"name\": String }\ntype N = N0\n", "(N | Int32)", flow), "Bob", "aliased named member: {flow}");
        assert_eq!(case("", "({ \"name\": String } | Int32)", flow), "Bob", "inline member: {flow}");
        assert_eq!(case("type U2 = { \"name\": String } | Int32\n", "U2", flow), "Bob", "aliased inline union: {flow}");
    }
}

#[test]
fn test_a_wider_record_in_a_union_parameter_is_written_without_refusal() {
    let src = format!(
        "{NARROWED}val f = (p: Base | Int32) =>\n  match p\n    is Base =>\n      p[\"v\"] = 9\n      null\n    else => null\n  return null\nval c: Acc = {{ \"v\": 1, \"id\": 5 }}\nf(c)\nprint(\"root ${{c[\"v\"]}}\")\n"
    );
    let (ok, text) = check(&src);
    assert!(ok && !text.contains("arning"), "got: {text}");
}

/// #1042 is by design: an array declared with a named element type holds records of exactly that type,
/// so storing a wider record in it is an explicit copy, as in `val v: Named = user`.
#[test]
fn test_storing_a_wider_record_in_a_declared_named_array_is_an_explicit_copy() {
    accepted("val names: Named[] = []\nnames.push(user)\nnames[0][\"name\"] = \"Al\"\n");
    accepted("val names: Named[] = [user]\nnames[0][\"name\"] = \"Al\"\n");
    accepted("val names: Named[] = [user]\nnames[0] = user\nnames[0][\"name\"] = \"Al\"\n");
    accepted("val names: Named[] = []\nnames.push(user)\nnames.for(n => n[\"name\"] = \"Al\")\n");
    accepted("val v: Named = user\nv[\"name\"] = \"Al\"\n");
}

#[test]
fn test_a_write_to_an_element_of_a_declared_named_array_changes_the_copy_not_the_original() {
    let out = run(&format!(
        "{HDR}val names: Named[] = []\nnames.push(user)\nnames[0][\"name\"] = \"Z\"\nprint(\"${{names}}\")\nprint(user[\"name\"])\n"
    ));
    assert_eq!(out, vec![r#"[{"name": "Z"}]"#.to_string(), "Al".to_string()]);
}

/// #1044: a declared inline record return that hands back a module value or a call result keeps the
/// value's own record.
const WIDE: &str = r##"import { print } from "std/io"
type Acc = { "balance": Int32, "owner": String }
val g: Acc = { "balance": 1, "owner": "Ann" }
"##;

#[test]
fn test_a_declared_record_return_of_a_global_keeps_the_callers_record() {
    let src = format!(
        r##"{WIDE}val f = (): {{ "balance": Int32 }} => g
val r = f()
r["balance"] = 5
print("${{g["balance"]}}")
print("${{f()["owner"]}}")
"##
    );
    assert_eq!(run(&src), &["5", "Ann"]);
}

#[test]
fn test_a_declared_record_return_of_a_call_result_keeps_the_callers_record() {
    let src = format!(
        r##"{WIDE}val mk = (): Acc => g
val f = (): {{ "balance": Int32 }} => mk()
val r = f()
r["balance"] = 6
print("${{g["balance"]}}")
val h = (c: Boolean): {{ "balance": Int32 }} => if c then g else {{ "balance": 0 }}
val s = h(true)
s["balance"] = 8
val t = h(false)
t["balance"] = 9
print("${{g["balance"]}} ${{t["balance"]}}")
"##
    );
    assert_eq!(run(&src), &["6", "8 9"]);
}

#[test]
fn test_a_record_return_of_a_function_that_builds_its_result_is_unchanged() {
    let src = format!(
        r##"{WIDE}val mk = (): Acc => {{ "balance": 7, "owner": "Z" }}
val f = (): {{ "balance": Int32 }} => mk()
print("${{f()}}")
val fs: (() => {{ "balance": Int32 }})[] = [f]
print("${{fs[0]()}}")
"##
    );
    assert_eq!(run(&src), &[r#"{"balance": 7}"#, r#"{"balance": 7}"#]);
}

#[test]
fn test_a_function_value_of_a_wider_return_is_usable_as_the_declared_one() {
    let src = format!(
        r##"{WIDE}val f = (): {{ "balance": Int32 }} => g
val fs: (() => {{ "balance": Int32 }})[] = [f]
val c = fs[0]()
print("${{c}}")
val h: () => {{ "balance": Int32 }} = f
print("${{h()}}")
"##
    );
    assert_eq!(run(&src), &[r#"{"balance": 1}"#, r#"{"balance": 1}"#]);
}

/// #1048: a variant handed to a parameter of its sum type is a copy.
const SUM: &str = r##"import { print } from "std/io"
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "s": String }
type S = A | B
val a: A = { "k": "a", "v": 1 }
"##;

#[test]
fn test_a_variant_handed_to_a_sum_parameter_that_writes_is_refused_with_the_reason() {
    let src = format!(
        "{SUM}val bump = (s: S): S =>\n  match s\n    is A => s[\"v\"] = s[\"v\"] + 1\n    is B => s[\"s\"] = \"x\"\n  return s\nbump(a)\n"
    );
    let (ok, text) = check(&src);
    assert!(!ok && text.contains("would not reach `a`") && text.contains("a sum value is its own node") && text.contains("`s: A`"), "{text}");
}

#[test]
fn test_the_remedies_for_a_sum_parameter_keep_the_write() {
    let src = format!(
        "{SUM}val bumpA = (x: A): Null =>\n  x[\"v\"] = x[\"v\"] + 1\n  return null\nbumpA(a)\nprint(\"${{a[\"v\"]}}\")\nval bump = (s: S): S =>\n  match s\n    is A => s[\"v\"] = s[\"v\"] + 1\n    is B => s[\"s\"] = \"x\"\n  return s\nval sum: S = a\nval out = bump(sum)\nprint(\"${{out}}\")\n"
    );
    assert_eq!(run(&src), &["2", r#"{"k": "a", "v": 3}"#]);
}

#[test]
fn test_a_write_to_a_copy_returned_by_a_function_is_refused() {
    let wide = "type Acc = { \"balance\": Int32, \"owner\": String }\ntype Base = { \"balance\": Int32 }\nval g = { \"balance\": 1, \"owner\": \"Ann\" }\n";
    let refused_src = |body: &str| {
        let (ok, text) = check(&format!("{HDR}{wide}{body}"));
        assert!(!ok && text.contains("the function returns a") && text.contains("would not reach"), "expected a refusal for:\n{body}\ngot: {text}");
    };
    refused_src("val f = (): { \"balance\": Int32 } => g\nval r = f()\nr[\"balance\"] = 5\n");
    refused_src("val f = (): Base => g\nval r = f()\nr[\"balance\"] = 5\n");
    refused_src("val holder = { \"acc\": g }\nval f = (): Base => holder[\"acc\"]\nf()[\"balance\"] = 5\n");
    refused_src("val f = (p: { \"acc\": Acc }): Base => p[\"acc\"]\nval r = f({ \"acc\": g })\nr[\"balance\"] = 5\n");
}

#[test]
fn test_a_returned_record_that_the_function_builds_is_written_freely() {
    let wide = "type Acc = { \"balance\": Int32, \"owner\": String }\ntype Base = { \"balance\": Int32 }\nval g: Acc = { \"balance\": 1, \"owner\": \"Ann\" }\n";
    for body in [
        "val f = (): Base => { \"balance\": 2 }\nval r = f()\nr[\"balance\"] = 5\n",
        "val f = (): Base =>\n  val tmp = { \"balance\": 2, \"owner\": \"x\" }\n  return tmp\nval r = f()\nr[\"balance\"] = 5\n",
        "val f = (): Base => { ...g }\nval r = f()\nr[\"balance\"] = 5\n",
        "val mk = (): Acc => { \"balance\": 3, \"owner\": \"y\" }\nval f = (): Base => mk()\nval r = f()\nr[\"balance\"] = 5\n",
        "val f = (): Acc => g\nval r = f()\nr[\"balance\"] = 5\n",
        "val f = (): Base => g\nprint(f()[\"balance\"])\n",
    ] {
        let (ok, text) = check(&format!("{HDR}{wide}{body}"));
        assert!(ok && !text.contains("arning"), "expected no error and no warning for:\n{body}\ngot: {text}");
    }
}

#[test]
fn test_a_declared_record_return_of_an_imported_value_or_function_keeps_the_record() {
    let (ok, text) = check_modules(&[
        ("m.lin", "export type Acc = { \"balance\": Int32, \"owner\": String }\nexport val g: Acc = { \"balance\": 1, \"owner\": \"Ann\" }\nexport val mk = (): Acc => g\n"),
        (
            "main.lin",
            "import { g, mk } from \"./m\"\nval f = (): { \"balance\": Int32 } => g\nval f2 = (): { \"balance\": Int32 } => mk()\nval r = f()\nr[\"balance\"] = 5\nval r2 = f2()\nr2[\"balance\"] = 6\n",
        ),
    ]);
    assert!(ok && !text.contains("would not reach"), "got: {text}");
}

#[test]
fn test_annotating_a_variant_with_its_sum_is_a_copy_whether_or_not_the_sum_is_nullable() {
    for union in ["P | Q", "P | Q | Null"] {
        let out = run(&format!(
            r##"import {{ print }} from "std/io"
type P = {{ "t": "p", "f": Int32[] }}
type Q = {{ "t": "q", "f": Int32 }}
type W = {{ "t": "p", "f": Int32[] | Int32 }}
val s: P = {{ "t": "p", "f": [41] }}
val v: {union} = s
match v
  is W =>
    v["f"] = [48]
    print(v)
  else => print("q")
print(s)
"##
        ));
        assert_eq!(out, vec![r#"{"t": "p", "f": [48]}"#, r#"{"t": "p", "f": [41]}"#], "{union}");
    }
}

#[test]
fn test_a_literal_in_a_nullable_tagged_union_slot_is_read_back_as_itself() {
    let out = run(
        r#"
import { print } from "std/io"
type X = { "k": "a", "n": Int32 } | { "k": "b", "s": String }
type W = { "g": X | Null }
val put = (g: X): Null =>
  if g["k"] == "a" then g["n"] = 9
  return null
val show = (w: W): Null =>
  val g = w["g"]
  if g != null then put(g)
  print(w)
  return null
val get = (): W => { "g": { "k": "a", "n": 5 } }
val bound: W = { "g": { "k": "a", "n": 5 } }
show(bound)
show(get())
val spread: W = { ...get(), "g": { "k": "a", "n": 5 } }
show(spread)
var assigned: W = { "g": null }
assigned["g"] = { "k": "a", "n": 5 }
show(assigned)
val xs: (X | Null)[] = [{ "k": "a", "n": 5 }, null]
val x = xs[0]
if x != null then put(x)
print(xs)
val t: [X | Null, Int32] = [{ "k": "a", "n": 5 }, 1]
val first = t[0]
if first != null then put(first)
print(t)
"#,
    );
    let w = r#"{"g": {"k": "a", "n": 9}}"#;
    assert_eq!(
        out,
        vec![w, w, w, w, r#"[{"k": "a", "n": 9}, null]"#, r#"[{"k": "a", "n": 9}, 1]"#]
    );
}

#[test]
fn test_a_record_converted_to_another_sum_layout_is_writable_at_every_depth() {
    let out = run(
        r#"
import { print } from "std/io"
type C = { "c": "p", "n": Int32 } | { "c": "q", "s": String }
type D = { "c": "p", "n": Int32 | String } | { "c": "q", "s": String }
type S = { "k": "a", "ch": C } | { "k": "b", "s": String }
type X = { "k": "a", "ch": D } | { "k": "b", "s": String }
type H = { "g": S }
type HN = { "g": S | Null }
type W = { "g": X | Null }
val write = (w: W): Null =>
  val k = w["g"]
  if k != null then
    if k["k"] == "a" then
      val ch = k["ch"]
      if ch["c"] == "p" then ch["n"] = "deep"
  print(w)
  return null
val h: H = { "g": { "k": "a", "ch": { "c": "p", "n": 5 } } }
val a: W = h
write(a)
print(h)
val hn: HN = { "g": { "k": "a", "ch": { "c": "p", "n": 5 } } }
val b: W = hn
write(b)
print(hn)
val empty: HN = { "g": null }
val c: W = empty
write(c)
"#,
    );
    let copy = r#"{"g": {"k": "a", "ch": {"c": "p", "n": "deep"}}}"#;
    let own = r#"{"g": {"k": "a", "ch": {"c": "p", "n": 5}}}"#;
    assert_eq!(out, vec![copy, own, copy, own, r#"{"g": null}"#]);
}

#[test]
fn test_a_write_through_a_converted_nullable_sum_field_stays_in_the_right_record() {
    let out = run(
        r#"
import { print } from "std/io"
type C = { "c": "p", "n": Int32 } | { "c": "q", "s": String }
type D = { "c": "p", "n": Int32 | String } | { "c": "q", "s": String } | { "c": "r", "z": Float64 }
type S = { "k": "a", "ch": C } | { "k": "b", "s": String }
type X = { "k": "a", "ch": D } | { "k": "b", "s": String }
type H = { "g": S }
type W = { "g": X | Null }
val put = (g: X): Null =>
  if g["k"] == "a" then g["ch"] = { "c": "r", "z": 1.5 }
  return null
val own: W = { "g": { "k": "a", "ch": { "c": "p", "n": 5 } } }
val g = own["g"]
if g != null then put(g)
print(own)
val h: H = { "g": { "k": "a", "ch": { "c": "p", "n": 5 } } }
val w: W = h
val k = w["g"]
if k != null then put(k)
print(w)
print(h)
"#,
    );
    let written = r#"{"g": {"k": "a", "ch": {"c": "r", "z": 1.5}}}"#;
    assert_eq!(out, vec![written, written, r#"{"g": {"k": "a", "ch": {"c": "p", "n": 5}}}"#]);
}

#[test]
fn test_a_sum_that_contains_itself_is_converted_into_another_layout() {
    let types = r#"
import { print } from "std/io"
type A = { "k": "add", "n": Int32, "l": E }
type E = { "k": "n", "v": Int32 } | A
type B = { "k": "add", "n": Int32 | String, "l": F }
type F = { "k": "n", "v": Int32 } | B
"#;
    let bind = r#"
val w: HF = h
print(w["id"])
val g = w["g"]
if g is B then print(g["n"])
"#;
    for (g, hf) in [("E", "F"), ("E | Null", "F | Null")] {
        let records = format!("type H = {{ \"g\": {g}, \"id\": Int32 }}\ntype HF = {{ \"g\": {hf}, \"id\": Int32 }}\n");
        for (value, held, n) in [
            (r#"
val x: E = { "k": "add", "n": 1, "l": { "k": "n", "v": 5 } }
"#, "x", "1"),
            (r#"
val x: E = { "k": "add", "n": 1, "l": { "k": "n", "v": 5 } }
val y: E = { "k": "add", "n": 2, "l": x }
"#, "y", "2"),
            (r#"
val x: E = { "k": "add", "n": 1, "l": { "k": "n", "v": 5 } }
if x is A then x["l"] = x
"#, "x", "1"),
            (r#"
val x: E = { "k": "add", "n": 1, "l": { "k": "n", "v": 5 } }
val y: E = { "k": "add", "n": 2, "l": x }
if x is A then x["l"] = y
"#, "x", "1"),
        ] {
            let program = format!("{types}{records}{value}val h: H = {{ \"g\": {held}, \"id\": 1 }}{bind}");
            assert_eq!(run(&program), vec!["1", n], "{program}");
        }
    }
}

#[test]
fn test_a_record_copy_holds_its_own_copy_of_a_sum_field() {
    let program = r#"
import { print } from "std/io"
type A = { "k": "add", "n": Int32, "l": E }
type E = { "k": "n", "v": Int32 } | A
type B = { "k": "add", "n": Int32 | String, "l": F }
type F = { "k": "n", "v": Int32 } | B
type H = { "g": E | Null, "id": Int32 }
type HF = { "g": F | Null, "id": Int32 }
val x: E = { "k": "add", "n": 1, "l": { "k": "n", "v": 5 } }
if x is A then x["l"] = x
val h: H = { "g": x, "id": 1 }
val w: HF = h
val g = w["g"]
if g is B then
  g["n"] = "text"
  val below = g["l"]
  if below is B then print(below["n"])
val old = h["g"]
if old is A then print(old["n"] + 1)
"#;
    assert_eq!(run(program), vec!["text", "2"]);
}

#[test]
fn test_a_literal_in_an_inline_record_union_slot_is_read_back_as_itself() {
    let types = r#"
import { print } from "std/io"
type Leaf = { "type": "leaf" }
type Node = { "type": "node", "f0": Tree | Null, "n": Int32 }
type Tree = Leaf | Node
type R = { "t": Tree | Null }
"#;
    let node = r#"{ "type": "node", "f0": null, "n": 1 }"#;
    let write = |read: &str| format!("val g = {read}\nif g is Node then g[\"n\"] = 63\nprint(v)\n");
    let written = r#"{"t": {"type": "node", "f0": null, "n": 63}}"#;
    let inline = r#"{ "t": Tree | Null }"#;
    let literal = format!("{{ \"t\": {node} }}");
    for bind in [
        format!("val v: {inline} = {literal}\n"),
        format!("var v: {inline} = {literal}\n"),
        format!("var v: {inline} = {{ \"t\": null }}\nv = {literal}\n"),
        format!("val base: {inline} = {{ \"t\": null }}\nval v: {inline} = {{ ...base, \"t\": {node} }}\n"),
        format!("val make = (): {inline} => {literal}\nval v = make()\n"),
        format!("val v: R = {literal}\n"),
    ] {
        let program = format!("{types}{bind}{}", write("v[\"t\"]"));
        assert_eq!(run(&program), vec![written], "{program}");
    }
    let nested = format!("{types}val v: {{ \"o\": {inline} }} = {{ \"o\": {literal} }}\n{}", write("v[\"o\"][\"t\"]"));
    assert_eq!(run(&nested), vec![format!("{{\"o\": {written}}}")], "{nested}");
}

/// A record passed out of a union that may hold it as a sum's node may be copied, whatever else the
/// union holds, and the call says so.
#[test]
fn test_a_variant_passed_out_of_a_union_holding_a_sum_and_more_warns() {
    for other in ["Int32", "String", "Int32[]", "{ String: Int32 }", "Other"] {
        let src = format!(
            r#"import {{ print }} from "std/io"
type Leaf = {{ "type": "leaf", "n": Int32 }}
type Node = {{ "type": "node", "f0": {{ String: Int32 }}, "n": Int32 }}
type Tree = Leaf | Node
type Other = {{ "q": Int32 }}
val v: {{ "t": Tree | {other} }} = {{ "t": {{ "type": "node", "f0": {{ "c": 6 }}, "n": 3 }} }}
val set = (x: Node): Null => x["n"] = 37
val g = v["t"]
if g is Node then set(g)
print(v)
"#
        );
        let (_, warnings) = check_source(&src);
        assert!(warnings.contains("may pass a copy of `g`"), "{other}: {warnings}");
    }
}

/// A recursive sum whose variant holds a literal-union field is boxed: a write after narrowing
/// reaches the variant, so nothing is reported.
#[test]
fn test_a_write_to_a_narrowed_nullable_sum_variant_with_a_literal_field_is_not_reported() {
    let forms = [
        "  val m: R[] = [g]\n  val d = m[0]\n  d[\"u\"] = NEW\n",
        "  val m: { String: R } = { \"k\": g }\n  val d = m[\"k\"]\n  if d != null then\n    d[\"u\"] = NEW\n",
        "  set(g)\n",
        "  val a: AnyVal = g\n  a[\"u\"] = NEW\n",
    ];
    for (field, old, new, printed) in
        [("1 | 2", "2", "1", "1"), ("\"x\" | \"y\"", "\"y\"", "\"x\"", "x")]
    {
        for form in forms {
            let src = format!(
                r#"import {{ print }} from "std/io"
type R = {{ "type": "r", "u": {field}, "next": T | Null }}
type L = {{ "type": "l", "n": Int32 }}
type T = L | R
val set = (r: R): Null => r["u"] = {new}
val h: (T | Null)[] = [{{ "type": "r", "u": {old}, "next": null }}]
val g = h[0]
if g is R then
{}  print(g["u"])
val last = h[0]
if last is R then
  print(last["u"])
"#,
                form.replace("NEW", new)
            );
            let (ok, text) = check(&src);
            assert!(ok && !text.contains("may go"), "expected no diagnostic for:\n{src}\ngot: {text}");
            assert_eq!(run(&src), &[printed, printed], "{src}");
        }
    }
}

/// `(T first, R first)` variant declarations of a record that names its sum, with a write to the
/// narrowed value as a parameter, through a list and through a closure.
fn narrowed_variant_program(sum_first: bool, annotation: &str, write: &str) -> String {
    let sum = "type T = L | R";
    let variant = r#"type R = { "type": "r", "u": Int32, "next": T | Null }"#;
    let (first, second) = if sum_first { (sum, variant) } else { (variant, sum) };
    format!(
        r#"import {{ print }} from "std/io"
import {{ push }} from "std/array"
type L = {{ "type": "l", "n": Int32 }}
{first}
{second}
val h: {annotation} = {{ "type": "r", "u": 1, "next": null }}
val g = h
{write}
print(h)
"#
    )
}

const PARAM_WRITE: &str = "val set = (x: R): Null =>\n  x[\"u\"] = 2\n  return null\nif g is R then\n  set(g)";
const PUSH_WRITE: &str = "if g is R then\n  val e: R[] = []\n  e.push(g)\n  e[0][\"u\"] = 2";
const CLOSURE_WRITE: &str = "if g is R then\n  val f = (): Null =>\n    g[\"u\"] = 2\n    return null\n  f()";

#[test]
fn test_a_write_to_a_narrowed_variant_reaches_it_when_the_sum_is_declared_first() {
    for annotation in ["T", "T | Null"] {
        for write in [PARAM_WRITE, PUSH_WRITE, CLOSURE_WRITE] {
            let src = narrowed_variant_program(true, annotation, write);
            let (ok, text) = check(&src);
            assert!(ok && !text.contains("arning"), "{src}\ngot: {text}");
            assert_eq!(run(&src), &[r#"{"type": "r", "u": 2, "next": null}"#], "{src}");
        }
    }
}

/// With the variant declared first the value is held boxed: the write may go to a copy, which is
/// warned about for a `T | Null` value and refused for a `T` one.
#[test]
fn test_a_write_to_a_narrowed_variant_declared_before_its_sum() {
    for write in [PARAM_WRITE, PUSH_WRITE] {
        let src = narrowed_variant_program(false, "T | Null", write);
        let (ok, text) = check(&src);
        assert!(ok && text.contains("may"), "{src}\ngot: {text}");
        assert_eq!(run(&src), &[r#"{"type": "r", "u": 1, "next": null}"#], "{src}");
        let src = narrowed_variant_program(false, "T", write);
        let (ok, text) = check(&src);
        assert!(!ok, "{src}\ngot: {text}");
    }
}

/// The ways a value enters a slot typed differently from its own: a write through what arrived must
/// leave the source as it was. `{w}` writes through `w`, and `leaf` is the source. A new way in
/// belongs here.
const WAYS: &[(&str, &str)] = &[
    ("fnvalarg", r##"val f = (x: T): T => x
val g: (S) => T = f
val w = g(leaf)
{w}"##),
    ("fnvalret", r##"val f = (): S => leaf
val g: () => T = f
val w = g()
{w}"##),
    ("fnvalpassed", r##"val f = (x: T): T => x
val call = (g: (S) => T): T => g(leaf)
val w = call(f)
{w}"##),
    ("fnvalmap", r##"val f = (x: T): T => x
val xs: S[] = [leaf]
val w = xs.map(f)[0]
{w}"##),
    ("fnvalstores", r##"val kept: T[] = []
val f = (x: T): Null =>
  kept.push(x)
  return null
val g: (S) => Null = f
g(leaf)
val w = kept[0]
{w}"##),
    ("val", r##"val w: T = leaf
{w}"##),
    ("var", r##"var w: T = leaf
{w}"##),
    ("assign", r##"var w: T = zero
w = leaf
{w}"##),
    ("nullable", r##"val n: S | Null = leaf
val m: T | Null = n
val w: T = m ?? zero
{w}"##),
    ("fieldlit", r##"val h: { "g": T } = { "g": leaf }
val w = h["g"]
{w}"##),
    ("fieldnamed", r##"val h: HT = { "g": leaf }
val w = h["g"]
{w}"##),
    ("fieldassign", r##"val h: { "g": T } = { "g": zero }
h["g"] = leaf
val w = h["g"]
{w}"##),
    ("recconv", r##"val h: HS = { "g": leaf }
val j: HT = h
val w = j["g"]
{w}"##),
    ("elemlit", r##"val ws: T[] = [leaf]
val w = ws[0]
{w}"##),
    ("elemassign", r##"val ws: T[] = [zero]
ws[0] = leaf
val w = ws[0]
{w}"##),
    ("maplit", r##"val ws: { String: T } = { "a": leaf }
val w = ws["a"] ?? zero
{w}"##),
    ("mapassign", r##"val ws: { String: T } = {}
ws["a"] = leaf
val w = ws["a"] ?? zero
{w}"##),
    ("push", r##"val ws: T[] = []
ws.push(leaf)
val w = ws[0]
{w}"##),
    ("set", r##"val ws: T[] = [zero]
ws.set(0, leaf)
val w = ws[0]
{w}"##),
    ("append", r##"val e: T[] = []
val ws: T[] = e.append(leaf)
val w = ws[0]
{w}"##),
    ("prepend", r##"val e: T[] = []
val ws: T[] = e.prepend(leaf)
val w = ws[0]
{w}"##),
    ("concat", r##"val e: T[] = []
val ws: T[] = e.concat([leaf])
val w = ws[0]
{w}"##),
    ("retstmt", r##"val f = (c: Boolean): T =>
  if c then return leaf
  return zero
val w = f(true)
{w}"##),
    ("closret", r##"val f = (x: S): T => x
val w = f(leaf)
{w}"##),
    ("generic", r##"val id = <X>(x: X): X => x
val w: T = id(leaf)
{w}"##),
    ("genericpair", r##"val pick = <X>(a: X, b: X): X => b
val w: T = pick(zero, leaf)
{w}"##),
    ("spreadrec", r##"val h: { "g": S } = { "g": leaf }
val j: { "g": T } = { ...h }
val w = j["g"]
{w}"##),
    ("spreadover", r##"val h: { "g": T } = { "g": zero }
val j: { "g": T } = { ...h, "g": leaf }
val w = j["g"]
{w}"##),
    ("spreadmixed", r##"val xs: S[] = [leaf]
val ws: T[] = [...xs, zero]
val w = ws[0]
{w}"##),
    ("spreadfield", r##"val xs: S[] = [leaf]
val h: { "l": T[] } = { "l": [...xs] }
val ws = h["l"]
val w = ws[0]
{w}"##),
    ("objspread", r##"val r: HS = { "g": leaf }
val h: HT = { ...r }
val w = h["g"]
{w}"##),
    ("spreadlist", r##"val xs: S[] = [leaf]
val ws: T[] = [...xs]
val w = ws[0]
{w}"##),
    ("paramdefault", r##"val f = (w: T = leaf): T => w
val w = f()
{w}"##),
    ("destrparam", r##"val f = ({ g }: { "g": T }): T => g
val w = f({ "g": leaf })
{w}"##),
    ("flatmap", r##"val ws: T[] = [1].flatMap((i: Int32): T[] => [leaf])
val w = ws[0]
{w}"##),
    ("destrfield", r##"val h: { "g": S } = { "g": leaf }
val { g } = h
val w: T = g
{w}"##),
    ("async", r##"val p = async((): T => leaf)
val r = await(p)
if r is Error then print("err")
else
  val w: T = r
{iw}"##),
    ("mapiter", r##"val xs: S[] = [leaf]
val ws: T[] = xs.map((x: S): T => x)
val w = ws[0]
{w}"##),
    ("mapiterbare", r##"val xs: S[] = [leaf]
val ws: T[] = xs.map(x => x)
val w = ws[0]
{w}"##),
    ("reduceinit", r##"val w: T = [1].reduce(leaf, (acc: T, x: Int32): T => acc)
{w}"##),
    ("ifjoin", r##"val c = true
val w: T = if c then leaf else zero
{w}"##),
    ("matchjoin", r##"val w: T = match 1
  is Int32 => leaf
  else => zero
{w}"##),
    ("coalesce", r##"val n: S | Null = leaf
val w: T = n ?? zero
{w}"##),
    ("capture", r##"val f = (): T => leaf
val k = (): T => f()
val w = k()
{w}"##),
    ("tuple", r##"val t: [T, Int32] = [leaf, 1]
val w = t[0]
{w}"##),
];

/// Ways a local function takes as they stand only at the top level of a module.
const TOP_LEVEL: &[&str] = &["destrparam"];

/// The checker refuses these where a recursive sum declared after its records is a node: a write
/// through a binding annotated with the type `is` narrowed it to.
const REFUSED_NODE: &[&str] = &["async"];

/// Name, types, source binding, and whether the families are sums, whose write needs an `is`.
const FAMILIES: &[(&str, &str, &str, bool)] = &[
    ("prec", r##"type S = { "k": "a", "v": Int32 }
type T = { "k": "a", "v": Int32 | String }
val zero: T = { "k": "a", "v": 0 }"##, r##"val leaf: S = { "k": "a", "v": 5 }"##, false),
    ("mrec", r##"type S = { "k": "a", "v": Int32, "one": S | String | Null }
type T = { "k": "a", "v": Int32 | String, "one": T | String | Null }
val zero: T = { "k": "a", "v": 0, "one": null }"##, r##"val leaf: S = { "k": "a", "v": 5, "one": null }"##, false),
    ("rsum", r##"type S = A | B
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "l": S, "r": S }
type T = TA | TB
type TA = { "k": "a", "v": Int32 | String }
type TB = { "k": "b", "l": T, "r": T }
val zero: T = { "k": "a", "v": 0 }"##, r##"val leaf: S = { "k": "a", "v": 5 }"##, true),
    ("nsum", r##"type S = A | B
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "l": S | Null }
type T = TA | TB
type TA = { "k": "a", "v": Int32 | String }
type TB = { "k": "b", "l": T | Null }
val zero: T = { "k": "a", "v": 0 }"##, r##"val leaf: S = { "k": "a", "v": 5 }"##, true),
    ("krec", r##"type S = { "k": "a", "v": Int32, "one": S | Null }
type T = { "k": "a", "v": Int32 | String, "one": T | Null }
val zero: T = { "k": "a", "v": 0, "one": null }"##, r##"val leaf: S = { "k": "a", "v": 5, "one": null }"##, false),
    ("fsum-records-first", r##"type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "n": Int32 }
type TA = { "k": "a", "v": Int32 | String }
type TB = { "k": "b", "n": Int32 | Null }
type S = A | B
type T = TA | TB
val zero: T = { "k": "a", "v": 0 }"##, r##"val leaf: S = { "k": "a", "v": 5 }"##, true),
    ("rsum-records-first", r##"type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "l": S, "r": S }
type TA = { "k": "a", "v": Int32 | String }
type TB = { "k": "b", "l": T, "r": T }
type S = A | B
type T = TA | TB
val zero: T = { "k": "a", "v": 0 }"##, r##"val leaf: S = { "k": "a", "v": 5 }"##, true),
    ("nsum-records-first", r##"type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "l": S | Null }
type TA = { "k": "a", "v": Int32 | String }
type TB = { "k": "b", "l": T | Null }
type S = A | B
type T = TA | TB
val zero: T = { "k": "a", "v": 0 }"##, r##"val leaf: S = { "k": "a", "v": 5 }"##, true),
];

fn indented(text: &str) -> String {
    text.lines().map(|line| format!("  {line}")).collect::<Vec<_>>().join("\n")
}

#[test]
fn a_write_through_a_slot_of_another_type_leaves_the_source() {
    let imports = r##"import { print } from "std/io"
import { push, set, append, prepend } from "std/array"
import { map, for, range, reduce, filter, find, concat, flatMap } from "std/iter"
import { async, await } from "std/async"
"##;
    for &(family, types, leaf, sum) in FAMILIES {
        let write = if sum { "if w is TA then\n  w[\"v\"] = \"text\"\nif w is TA then print(w[\"v\"])" } else { "w[\"v\"] = \"text\"\nprint(w[\"v\"])" };
        let check = |name: &str| {
            let print = format!("print(\"{name} ${{leaf[\"v\"] + 1}}\")");
            if sum { format!("if leaf is A then {print}") } else { print }
        };
        let head = format!("{imports}{types}\ntype HS = {{ \"g\": S }}\ntype HT = {{ \"g\": T }}\n");
        let body = |way: &str| way.replace("{w}", write).replace("{iw}", &indented(write));
        let mut together = head.clone();
        let mut expected = Vec::new();
        for &(name, way) in WAYS {
            if family.ends_with("records-first") && REFUSED_NODE.contains(&name) {
                continue;
            }
            if TOP_LEVEL.contains(&name) {
                let alone = format!("{head}{leaf}\n{}\n{}\n", body(way), check(name));
                assert_eq!(run(&alone), vec!["text".to_string(), format!("{name} 6")], "{family}: {name}");
                continue;
            }
            together += &format!("val w_{name} = (): Null =>\n  {leaf}\n{}\n  {}\n  return null\nw_{name}()\n", indented(&body(way)), check(name));
            expected.extend(["text".to_string(), format!("{name} 6")]);
        }
        assert_eq!(run(&together), expected, "{family}");
    }
}

#[test]
fn a_copy_of_a_record_that_contains_itself_contains_the_copy() {
    let head = r##"import { print } from "std/io"
import { push } from "std/array"
type S = { "v": Int32, "next": S | Null }
type W = { "v": Int32 | String, "next": W | Null }
val s: S = { "v": 1, "next": null }
s["next"] = s
"##;
    for bind in ["val w: W = s", "val l: W[] = [s]\nval w = l[0]", "val l: W[] = []\nl.push(s)\nval w = l[0]"] {
        let program = format!("{head}{bind}\nw[\"v\"] = \"ring\"\nval n = w[\"next\"]\nif n != null then print(\"${{n[\"v\"]}} ${{s[\"v\"]}}\")\n");
        assert_eq!(run(&program), vec!["ring 1"], "{program}");
    }
}

#[test]
fn a_literal_stored_where_a_sum_or_something_else_goes_is_stored_whole() {
    let node = r#"{ "type": "node", "f": { "type": "node", "f": null, "n": 4 }, "n": 7 }"#;
    let shown = r#"{"type": "node", "f": {"type": "node", "f": null, "n": 4}, "n": 7}"#;
    let slots = [
        ("val h: { \"t\": Tree | OTHER } = { \"t\": leaf }\nh[\"t\"] = NODE", format!("{{\"t\": {shown}}}")),
        ("val h: (Tree | OTHER | Null)[] = [leaf]\nh[0] = NODE", format!("[{shown}]")),
        ("val h: { String: Tree | OTHER } = { \"k\": leaf }\nh[\"k\"] = NODE", format!("{{\"k\": {shown}}}")),
        ("val h: (Tree | OTHER)[] = []\npush(h, NODE)", format!("[{shown}]")),
        ("val h: { \"t\": Tree | OTHER }[] = []\nh.push({ \"t\": NODE })", format!("[{{\"t\": {shown}}}]")),
    ];
    for declared in [r#"{ "o": Int32 }"#, "Int32", "String"] {
        for (slot, expected) in &slots {
            let program = format!(
                "import {{ print }} from \"std/io\"\nimport {{ push }} from \"std/array\"\ntype Leaf = {{ \"type\": \"leaf\", \"n\": Int32 }}\ntype Node = {{ \"type\": \"node\", \"f\": Tree | Null, \"n\": Int32 }}\ntype Tree = Leaf | Node\nval leaf: Leaf = {{ \"type\": \"leaf\", \"n\": 0 }}\n{}\nprint(h)\n",
                slot.replace("OTHER", declared).replace("NODE", node)
            );
            assert_eq!(run(&program), vec![expected.clone()], "{program}");
        }
    }
}

/// The element type a generic call takes from the literal is narrower than the list's.
#[test]
fn pushing_a_narrower_literal_pushes_into_the_list_itself() {
    let program = r#"import { print } from "std/io"
import { push } from "std/array"
type Node = { "type": "node", "f0": Tree | Null, "f1": { String: Tree }, "f2": 1 | 2, "n": Int32 }
type Leaf = { "type": "leaf", "n": Int32 }
type Tree = Leaf | Node
type Other = { "o": Int32 }
val leaf: Leaf = { "type": "leaf", "n": 2 }
val v2: Node = { "type": "node", "f0": leaf, "f1": { "k0": leaf }, "f2": 2, "n": 8 }
val l: { "t": Tree | Other | Null }[] = []
l.push({ "t": { "type": "node", "f0": v2, "f1": { "k0": leaf }, "f2": 1, "n": 7 } })
print(l)
"#;
    let leaf = r#"{"type": "leaf", "n": 2}"#;
    let v2 = format!(r#"{{"type": "node", "f0": {leaf}, "f1": {{"k0": {leaf}}}, "f2": 2, "n": 8}}"#);
    let expected = format!(r#"[{{"t": {{"type": "node", "f0": {v2}, "f1": {{"k0": {leaf}}}, "f2": 1, "n": 7}}}}]"#);
    assert_eq!(run(program), vec![expected], "{program}");
}

/// A lambda with no annotation converts nothing, so a write to an element of a list built from a
/// narrowed union held boxed reaches the union's record.
#[test]
fn a_lambda_over_a_list_of_a_narrowed_boxed_union_writes_it() {
    let imports = r##"import { print } from "std/io"
import { for } from "std/iter"
type L = { "type": "l", "n": Int32 }
"##;
    let write = "[g].for(x =>\n      x[\"u\"] = 2\n      return null\n    )";
    let matched = format!("match g\n  is R =>\n    {write}\n  else => null");
    let otherwise = format!("if g is L then\n  print(\"l\")\nelse\n  {}", write.replace("\n    ", "\n  "));
    for (field, ty, arm) in [("1 | 2", "T", &matched), ("1 | 2", "T | Null", &otherwise), ("Int32", "T | Null", &otherwise)] {
        let program = format!(
            "{imports}type R = {{ \"type\": \"r\", \"u\": {field}, \"next\": T | Null }}\ntype T = L | R\nval h: {ty} = {{ \"type\": \"r\", \"u\": 1, \"next\": null }}\nval g = h\n{arm}\nprint(h)\n"
        );
        assert_eq!(run(&program), vec![r#"{"type": "r", "u": 2, "next": null}"#.to_string()], "{program}");
    }
}

#[test]
fn a_concat_bound_to_a_list_of_other_field_types_leaves_the_source() {
    let families = [
        ("type S = { \"k\": \"a\", \"v\": Int32 }\ntype T = { \"k\": \"a\", \"v\": Int32 | String }", "{ \"k\": \"a\", \"v\": 5 }"),
        (
            "type S = { \"k\": \"a\", \"v\": Int32, \"one\": S | String | Null }\ntype T = { \"k\": \"a\", \"v\": Int32 | String, \"one\": T | String | Null }",
            "{ \"k\": \"a\", \"v\": 5, \"one\": null }",
        ),
    ];
    let binds = [
        "val ws: T[] = xs.concat(xs)",
        "val ts: T[] = []\nval ws: T[] = xs.concat(ts)",
        "val ts: T[] = []\nval ws: T[] = ts.concat(xs)",
        "val id = (l: T[]): T[] => l\nval ws = id(xs.concat(xs))",
        "val h: { \"f\": T[] } = { \"f\": xs.concat(xs) }\nval ws = h[\"f\"]",
    ];
    for (types, leaf) in families {
        for bind in binds {
            let program = format!(
                "import {{ print }} from \"std/io\"\nimport {{ concat }} from \"std/iter\"\n{types}\nval leaf: S = {leaf}\nval xs: S[] = [leaf]\n{bind}\nval w = ws[0]\nw[\"v\"] = \"text\"\nprint(\"${{ws[0][\"v\"]}} ${{leaf[\"v\"] + 1}} ${{xs[0][\"v\"] + 1}}\")\n"
            );
            assert_eq!(run(&program), vec!["text 6 6"], "{program}");
        }
    }
}

#[test]
fn a_tuple_bound_to_a_tuple_of_other_record_types_is_a_copy_that_takes_writes() {
    let types = [
        "type R = { \"n\": Int32 }\ntype W = { \"n\": Int32, \"s\": String }\nval a: W = { \"n\": 1, \"s\": \"s\" }",
        "type R = { \"n\": Int32 | String, \"l\": Int32[] }\ntype W = { \"s\": String, \"l\": Int32[], \"n\": Int32 }\nval a: W = { \"n\": 1, \"l\": [1], \"s\": \"s\" }",
    ];
    let binds = [
        "val v: [W, Int32] = [a, 2]\nval u: [R, Int32] = v",
        "val u: [R, Int32] = [a, 2]",
        "val f = (): [W, Int32] => [a, 2]\nval u: [R, Int32] = f()",
        "val v: [W | Null, Int32] = [a, 2]\nval u: [R | Null, Int32] = v",
        "val v: [[W, Int32], Int32] = [[a, 2], 3]\nval n: [[R, Int32], Int32] = v\nval u = n[0]",
    ];
    for (types, bind) in types.iter().flat_map(|types| binds.iter().map(move |bind| (types, bind))) {
        let program = format!(
            "import {{ print }} from \"std/io\"\n{types}\n{bind}\nval h = u[0]\nif h is R then h[\"n\"] = 9\nval g = u[0]\nif g is R then print(\"${{g[\"n\"]}} ${{a[\"n\"]}}\")\n"
        );
        assert_eq!(run(&program), vec!["9 1"], "{program}");
    }
}

#[test]
fn a_write_into_a_record_inside_a_tuple_passed_as_a_narrower_tuple_is_refused() {
    let program = "import { print } from \"std/io\"\ntype R = { \"n\": Int32 }\ntype W = { \"n\": Int32, \"s\": String }\nval w = (p: [R, Int32]): Null =>\n  p[0][\"n\"] = 9\n  return null\nval v: [W, Int32] = [{ \"n\": 1, \"s\": \"s\" }, 2]\nw(v)\nprint(v[0][\"n\"])\n";
    let (ok, errors) = check(program);
    assert!(!ok && errors.contains("that write would not reach `v`"), "{errors}");
    assert!(errors.contains("declare the parameter with its type (`p: [W, Int32]`)"), "{errors}");
}

#[test]
fn a_tuple_whose_records_differ_only_by_a_literal_type_is_shared() {
    let program = "import { print } from \"std/io\"\ntype R = { \"n\": Int32, \"k\": String, \"m\": Int32 }\ntype W = { \"n\": Int32, \"k\": \"a\", \"m\": 1 | 2 }\nval f = (p: [R, Int32]): Null =>\n  p[0][\"n\"] = 9\n  return null\nval v: [W, Int32] = [{ \"n\": 1, \"k\": \"a\", \"m\": 1 }, 2]\nf(v)\nprint(v[0][\"n\"])\n";
    assert_eq!(run(program), vec!["9"]);
}

/// A packed variant narrowed to its record is a copy, wherever a call takes it (#1360). The writes
/// should arrive once a shared sum is kept boxed; these warnings then go.
#[test]
fn test_a_write_to_a_narrowed_packed_variant_that_came_through_a_call_is_warned_about() {
    let forms = [
        "  val e = [g].map(x => x)\n  e[0][\"u\"] = 2\n",
        "  val e = [g].filter(x => true)\n  e[0][\"u\"] = 2\n",
        "  val e = [g].reduce(g, (a, x) => x)\n  e[\"u\"] = 2\n",
        "  val d: R[] = []\n  val e = add(d, g)\n  e[0][\"u\"] = 2\n",
        "  val f = (): R => g\n  val e = f()\n  e[\"u\"] = 2\n",
        "  call(y =>\n    y[\"u\"] = 2\n    return null\n  , g)\n",
    ];
    for form in forms {
        let src = format!(
            r#"import {{ print }} from "std/io"
import {{ push }} from "std/array"
import {{ map, filter, reduce }} from "std/iter"
type L = {{ "type": "l", "n": Int32 }}
type T = L | R
type R = {{ "type": "r", "u": Int32 }}
val add = <E>(a: E[], x: E): E[] =>
  a.push(x)
  return a
val call = (f: (R) => Null, x: R): Null => f(x)
val g: T | Null = {{ "type": "r", "u": 1 }}
if g is L || g == null then
  print("l")
else
{form}print(g)
"#
        );
        let (ok, text) = check(&src);
        assert!(ok && text.contains("may go to a copy"), "expected a warning for:\n{src}\ngot: {text}");
        assert_eq!(run(&src), &[r#"{"type": "r", "u": 1}"#], "{src}");
    }
}

#[test]
fn test_a_write_to_what_a_call_built_afresh_from_a_narrowed_variant_is_not_reported() {
    let src = r#"import { print } from "std/io"
import { map } from "std/iter"
type L = { "type": "l", "n": Int32 }
type T = L | R
type R = { "type": "r", "u": Int32 }
val g: T | Null = { "type": "r", "u": 1 }
if g is L || g == null then
  print("l")
else
  val e = [g].map(x => { ...x })
  e[0]["u"] = 2
  print(e[0]["u"])
  print([g].map(x => x["u"] + 1))
"#;
    let (ok, text) = check(src);
    assert!(ok && !text.contains("copy"), "{text}");
    assert_eq!(run(src), ["2", "[2]"]);
}

/// Records held as maps that are widened only in a scalar field, beside a field whose type keeps them
/// held as maps: the declarations, and the literal of an `S`.
const MAP_HELD: [(&str, &str); 2] = [
    (
        "type L = { \"t\": \"l\", \"n\": Int32 }\ntype N = { \"t\": \"n\", \"c\": E[] }\ntype E = L | N\ntype S = { \"k\": \"a\", \"v\": Int32, \"kids\": E[] | Null }\ntype T = { \"k\": \"a\", \"v\": Int32 | String, \"kids\": E[] | Null }",
        "{ \"k\": \"a\", \"v\": 5, \"kids\": null }",
    ),
    (
        "type R = { \"n\": Int32, \"kids\": R[] | Null }\ntype S = { \"k\": \"a\", \"v\": Int32, \"kids\": R[] | Null }\ntype T = { \"k\": \"a\", \"v\": Int32 | String, \"kids\": R[] | Null }",
        "{ \"k\": \"a\", \"v\": 5, \"kids\": null }",
    ),
];

#[test]
fn a_record_held_as_a_map_is_copied_where_a_field_is_widened() {
    let binds = [
        "val w: T = leaf",
        "var w: T = leaf",
        "val ws: T[] = [leaf]\nval w = ws[0]",
        "val ws: T[] = []\nws.push(leaf)\nval w = ws[0]",
        "val e: T[] = []\nval ws: T[] = e.concat([leaf])\nval w = ws[0]",
        "val h: { \"g\": T } = { \"g\": leaf }\nval w = h[\"g\"]",
        "val f = (x: S): T => x\nval w = f(leaf)",
    ];
    for (types, leaf) in MAP_HELD {
        let declared: Vec<&str> = types.lines().collect();
        for types in [declared.join("\n"), declared.iter().rev().copied().collect::<Vec<_>>().join("\n")] {
            for bind in binds {
                let program = format!(
                    "import {{ print }} from \"std/io\"\nimport {{ push }} from \"std/array\"\nimport {{ concat }} from \"std/iter\"\n{types}\nval leaf: S = {leaf}\n{bind}\nif w is Null then print(\"?\") else\n  w[\"v\"] = \"text\"\n  print(\"${{w[\"v\"]}} ${{leaf[\"v\"] + 1}}\")\n"
                );
                assert_eq!(run(&program), vec!["text 6"], "{program}");
            }
        }
    }
}

#[test]
fn a_record_held_as_a_map_is_not_passed_to_a_parameter_that_writes_a_widened_field() {
    let types = "type D = { \"n\": Int32, \"in\": D[] | Int32 }\ntype W = { \"n\": Int32 | String, \"in\": D[] | Int32 }\nval d: D = { \"n\": 1, \"in\": 1 }";
    let writing = format!("{types}\nval f = (w: W): Null => w[\"n\"] = \"text\"\nf(d)\n");
    let (ok, errors) = check(&writing);
    assert!(!ok && errors.contains("that write would not reach `d`"), "{errors}");
    let reading = format!(
        "import {{ print }} from \"std/io\"\n{types}\nval f = (w: W): Null => print(w[\"n\"])\nf(d)\n"
    );
    assert_eq!(run(&reading), vec!["1"]);
}

#[test]
fn a_record_held_as_a_map_is_shared_with_a_parameter_only_where_nothing_can_write_it() {
    let head = "import { print } from \"std/io\"\nimport { for } from \"std/iter\"\ntype D = { \"n\": Int32, \"in\": D[] | Int32 }\ntype W = { \"n\": Int32 | String, \"in\": D[] | Int32 }\nval d: D = { \"n\": 1, \"in\": 1 }\nval write = (x: W): Null => x[\"n\"] = \"text\"";
    for refused in [
        "val f = (w: W): Null => write(w)",
        "val f = (w: W): Null =>\n  val a = if true then w else w\n  a[\"n\"] = \"text\"\n  return null",
        "val f = (w: W): Null =>\n  val g = (): Null => w[\"n\"] = \"text\"\n  return g()",
        "val f = (w: W): Null =>\n  val o = { \"x\": w }\n  write(o[\"x\"])\n  return null",
    ] {
        let program = format!("{head}\n{refused}\nf(d)\n");
        let (ok, errors) = check(&program);
        assert!(!ok && errors.contains("that write would not reach `d`"), "{program}\n{errors}");
    }
    // Where the write cannot be traced the callee is handed a copy.
    for copied in [
        "val f = (w: W, g: (W) => Null): Null => g(w)\nf(d, write)",
        "val f = (w: W): Null => [w].for(y => write(y))\nf(d)",
    ] {
        let program = format!("{head}\n{copied}\nprint(d[\"n\"] + 1)\n");
        assert_eq!(run(&program), vec!["2"], "{program}");
    }
}

#[test]
fn a_sum_converted_to_one_that_widens_a_variant_field_is_copied() {
    let head = "import { print } from \"std/io\"\nimport { push } from \"std/array\"\ntype L = { \"t\": \"l\", \"v\": Int32 }\ntype N = { \"t\": \"n\", \"v\": Int32, \"c\": E[] }\ntype E = L | N\ntype WL = { \"t\": \"l\", \"v\": Int32 | String }\ntype W = WL | N\nval leaf: E = { \"t\": \"l\", \"v\": 5 }\nval none: W = { \"t\": \"n\", \"v\": 0, \"c\": [] }";
    for bind in [
        "val w: W = leaf",
        "var w: W = leaf",
        "val h: { \"g\": W } = { \"g\": leaf }\nval w = h[\"g\"]",
        "val ws: W[] = [leaf]\nval w = ws[0]",
        "val ws: W[] = []\nws.push(leaf)\nval w = ws[0]",
        "val ws: { String: W } = { \"a\": leaf }\nval w = ws[\"a\"] ?? none",
        "val f = (): W => leaf\nval w = f()",
        "val e: E | Null = leaf\nval n: W | Null = e\nval w = n ?? none",
    ] {
        let program = format!("{head}\n{bind}\nif w is WL then w[\"v\"] = \"text\"\nif w is WL then print(w[\"v\"])\nif leaf is L then print(leaf[\"v\"] + 1)\n");
        assert_eq!(run(&program), vec!["text", "6"], "{program}");
    }
    // Where every value of the wider type is one of the sum's, the record is the same one.
    let shared = format!("{head}\nval w: E | String = leaf\nif w is L then w[\"v\"] = 8\nif leaf is L then print(leaf[\"v\"])\n");
    assert_eq!(run(&shared), vec!["8"]);
}

#[test]
fn a_write_that_is_only_possibly_lost_is_a_warning() {
    let head = "import { print } from \"std/io\"\nimport { for } from \"std/iter\"\ntype D = { \"n\": Int32, \"in\": D[] | Int32 }\ntype W = { \"n\": Int32 | String, \"in\": D[] | Int32 }\nval d: D = { \"n\": 1, \"in\": 1 }\nval write = (x: W): Null => x[\"n\"] = \"text\"";
    let message = "`d` is a D, but 'f' takes a `W`, which holds exactly its own fields, so the call passes a copy of `d`; 'f' may write a record in `w`, and that write may not reach `d`";
    for body in [
        // The callback beside `w` is assumed to be handed it.
        "val call = (a: W, g: (W) => Null): Null => g({ \"n\": 2, \"in\": 1 })\nval f = (w: W): Null => call(w, y => write(y))",
        "val f = (w: W): Null => [w].for(y => write(y))",
    ] {
        let program = format!("{head}\n{body}\nf(d)\nprint(d[\"n\"] + 1)\n");
        let (ok, text) = check(&program);
        assert!(ok && text.contains(message), "{program}\n{text}");
        assert_eq!(run(&program), vec!["2"], "{program}");
    }
}

#[test]
fn a_nested_record_is_not_refused_over_a_write_that_is_only_possibly_lost() {
    let program = "import { print } from \"std/io\"\ntype D = { \"n\": Int32 }\nval write = (x: D): Null => x[\"n\"] = 9\nval call = (a: D, g: (D) => Null): Null => g({ \"n\": 2 })\nval f = (w: { \"in\": D }): Null => call(w[\"in\"], y => write(y))\nval d = { \"in\": { \"n\": 1, \"z\": 1 } }\nf(d)\nprint(d[\"in\"][\"n\"])\n";
    assert_eq!(run(program), vec!["1"]);
}

const COPIED: &str = "` was copied there, because it went into a tagged union";

fn tagged(order: &str, body: &str) -> String {
    let union = "type T = Leaf | Br\n";
    let records = "type Leaf = { \"kind\": \"leaf\", \"n\": Int32 }\ntype Br = { \"kind\": \"br\", \"kids\": T[], \"m\": { String: T } }\n";
    let types = if order == "first" { format!("{union}{records}") } else { format!("{records}{union}") };
    format!("import {{ print }} from \"std/io\"\nimport {{ push, set, insertAt }} from \"std/array\"\nimport {{ for, range }} from \"std/iter\"\n{types}val go = (): Null =>\n  val b: Br = {{ \"kind\": \"br\", \"kids\": [], \"m\": {{}} }}\n  val xs: T[] = []\n  var l: Leaf = {{ \"kind\": \"leaf\", \"n\": 1 }}\n{body}\n  return null\ngo()\n")
}

#[test]
fn a_write_to_a_record_copied_into_a_tagged_union_is_a_warning() {
    let stores = [
        ("xs.push(l)", "xs"),
        ("push(xs, l)", "xs"),
        ("xs.insertAt(0, l)", "xs"),
        ("xs.push({ \"kind\": \"leaf\", \"n\": 0 })\n  xs.set(0, l)", "xs"),
        ("xs.push({ \"kind\": \"leaf\", \"n\": 0 })\n  xs[0] = l", "xs"),
        ("b[\"kids\"].push(l)", "b[\"kids\"]"),
        ("val g: T[][] = [xs]\n  g[0].push(l)", "xs"),
        ("b[\"m\"][\"a\"] = l", "b[\"m\"]"),
        ("if 1 > 0 then xs.push(l)", "xs"),
        ("range(0, 1).for(i => xs.push(l))", "xs"),
    ];
    for (store, read) in stores {
        let program = tagged("last", &format!("  {store}\n  l[\"n\"] = 2\n  print({read})"));
        let (ok, text) = check(&program);
        assert!(ok && text.contains(COPIED), "{program}\n{text}");
        // The warning is true: the stored value keeps what it held.
        assert!(!run(&program)[0].contains("\"n\": 2"), "{program}");
    }
    // A store on one turn of a loop, the write on the next.
    let program = tagged("last", "  range(0, 2).for(i =>\n    l[\"n\"] = i\n    xs.push(l))\n  print(xs)");
    let (ok, text) = check(&program);
    assert!(ok && text.contains(COPIED), "{program}\n{text}");
}

#[test]
fn a_write_the_stored_record_sees_or_never_needed_to_is_not_warned_about() {
    for (order, body) in [
        // Nothing is written afterwards.
        ("last", "  xs.push(l)\n  print(xs)"),
        ("last", "  l[\"n\"] = 2\n  xs.push(l)\n  print(xs)"),
        ("last", "  xs.push({ \"kind\": \"leaf\", \"n\": 1 })\n  l[\"n\"] = 2"),
        ("last", "  val t: T = { \"kind\": \"leaf\", \"n\": 1 }\n  xs.push(t)\n  if t[\"kind\"] == \"leaf\" then t[\"n\"] = 2"),
        ("last", "  range(0, 2).for(i =>\n    val f: Leaf = { \"kind\": \"leaf\", \"n\": 1 }\n    f[\"n\"] = i\n    xs.push(f))"),
        ("last", "  xs.push(l)\n  l = { \"kind\": \"leaf\", \"n\": 1 }\n  l[\"n\"] = 2"),
        // The record is shared: a recursive union named before its records stays boxed.
        ("first", "  b[\"kids\"].push(l)\n  l[\"n\"] = 2"),
        ("first", "  b[\"m\"][\"a\"] = l\n  l[\"n\"] = 2"),
    ] {
        let program = tagged(order, body);
        let (ok, text) = check(&program);
        assert!(ok && !text.contains(COPIED), "{program}\n{text}");
    }
    let untagged = "import { push } from \"std/array\"\ntype A = { \"n\": Int32 }\ntype B = { \"s\": String }\nval xs: (A | B)[] = []\nval a: A = { \"n\": 1 }\nxs.push(a)\na[\"n\"] = 2\n";
    let (ok, text) = check(untagged);
    assert!(ok && !text.contains(COPIED), "{text}");
}

#[test]
fn callbacks_nested_deep_are_checked_quickly_and_across_turns() {
    let mut inner = String::from("l[\"n\"] = 2\nxs.push(l)\n");
    for d in (0..15).rev() {
        inner = format!("range(0, 1).for(i{d} =>\n{})\n", inner.lines().map(|line| format!("  {line}\n")).collect::<String>().trim_end());
    }
    let body = inner.lines().map(|line| format!("  {line}\n")).collect::<String>();
    let program = tagged("last", &format!("{body}  print(xs)"));
    let started = std::time::Instant::now();
    let (ok, text) = check(&program);
    assert!(ok && text.contains(COPIED), "{program}\n{text}");
    assert!(started.elapsed().as_secs() < 20);
    // The write is before the store in the text, and after it on the next turn of the outermost loop,
    // or of an inner one, with the record declared between the two.
    for body in [
        "  range(0, 2).for(i =>\n    range(0, 1).for(j =>\n      l[\"n\"] = i\n      xs.push(l)))",
        "  range(0, 1).for(i =>\n    var f: Leaf = { \"kind\": \"leaf\", \"n\": 1 }\n    range(0, 2).for(j =>\n      f[\"n\"] = j\n      xs.push(f)))",
    ] {
        let program = tagged("last", &format!("{body}\n  print(xs)"));
        let (ok, text) = check(&program);
        assert!(ok && text.contains(COPIED), "{program}\n{text}");
    }
}

#[test]
fn a_store_in_one_function_says_nothing_about_the_same_names_elsewhere() {
    let head = "import { print } from \"std/io\"\nimport { push } from \"std/array\"\nimport { for, range } from \"std/iter\"\ntype Leaf = { \"kind\": \"leaf\", \"n\": Int32 }\ntype Br = { \"kind\": \"br\", \"kids\": T[] }\ntype T = Leaf | Br\n";
    for rest in [
        // Two functions of one shape, of which only the first stores.
        "val one = (xs: T[], l: Leaf): Null =>\n  xs.push(l)\n  return null\nval two = (xs: T[], l: Leaf): Null =>\n  l[\"n\"] = 2\n  print(xs)\n  return null\n",
        // A record declared again on each turn, and a module's of the same name written outside.
        "val l: Leaf = { \"kind\": \"leaf\", \"n\": 1 }\nval f = (xs: T[]): Null => range(0, 2).for(i =>\n  val g: Leaf = { \"kind\": \"leaf\", \"n\": i }\n  g[\"n\"] = 2\n  xs.push(g))\nl[\"n\"] = 2\n",
    ] {
        let program = format!("{head}{rest}");
        let (ok, text) = check(&program);
        assert!(ok && !text.contains(COPIED), "{program}\n{text}");
    }
    // Without the import, the name is free for a parameter or a local function, which store nothing.
    let head = head.replace("import { push } from \"std/array\"\n", "");
    for rest in [
        "val f = (push: (T[], Leaf) => Null, xs: T[], l: Leaf): Null =>\n  push(xs, l)\n  l[\"n\"] = 2\n  return null\n",
        "val f = (xs: T[], l: Leaf): Null =>\n  val push = (ys: T[], v: Leaf): Null => print(v)\n  push(xs, l)\n  l[\"n\"] = 2\n  return null\n",
    ] {
        let program = format!("{head}{rest}");
        let (ok, text) = check(&program);
        assert!(ok && !text.contains(COPIED), "{program}\n{text}");
    }
}

// #1419
const NARROWED_VARIANT: &str = r#"import { print } from "std/io"
type R = { "type": "r", "u": Int32, "next": T | Null }
type L = { "type": "l", "n": Int32 }
type T = L | R
val h: T = { "type": "r", "u": 1, "next": { "type": "r", "u": 1, "next": null } }
val set = (r: R): Null => r["u"] = 2
val call = (f: (R) => Null, r: R): Null => f(r)
val apply = <A>(a: A, f: (A) => Null): Null => f(a)
"#;

#[test]
fn test_a_lost_write_through_a_function_argument_or_a_child_is_reported() {
    let called = |body: &str| format!("val run = (g: T | Null): Null =>\n  if g is R then\n    {body}\n  return null\nrun(h)\n");
    for body in [
        "call(set, g)",
        "call((x): Null => x[\"u\"] = 2, g)",
        "apply(g, set)",
        "val c = g[\"next\"]\n    if c is R then\n      val m: R[] = [c]\n      m[0][\"u\"] = 2",
        "val c = g[\"next\"]\n    if c is R then\n      val m = c\n      m[\"u\"] = 2",
    ] {
        let src = format!("{NARROWED_VARIANT}{}", called(body));
        let (ok, text) = check_source(&src);
        assert!(ok && text.contains("copy"), "{src}\n{text}");
    }
    let twice = format!(
        "{NARROWED_VARIANT}val outer = (r: R, f: (R) => Null): Null => call(f, r)\n{}",
        called("outer(g, set)")
    );
    let (ok, text) = check_source(&twice);
    assert!(ok && text.contains("may pass a copy of `g`"), "{text}");
}

#[test]
fn test_a_function_argument_that_only_reads_a_narrowed_variant_is_not_reported() {
    for body in ["call((x): Null => print(x[\"u\"]), g)", "apply(g, (x: R): Null => print(x[\"u\"]))"] {
        let src = format!("{NARROWED_VARIANT}val run = (g: T | Null): Null =>\n  if g is R then\n    {body}\n  return null\nrun(h)\n");
        let (ok, text) = check_source(&src);
        assert!(ok && !text.contains("copy"), "{src}\n{text}");
        assert_eq!(run(&src), &["1"], "{src}");
    }
}
