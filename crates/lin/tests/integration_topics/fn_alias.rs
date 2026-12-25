//! A top-level `val` that only names a function is called as that function, with the behaviour of a
//! call through the value.

use super::*;

const LIB: &str = r#"
export val step = (x: Int32): Int32 => x * 3 + 1
export val add = (x: Int32, y: Int32 = 10): Int32 => x + y
export val same = <T>(x: T): T => x
"#;

const RE: &str = r#"
import { step as step0, add as add0, same as same0 } from "./lib"

export val step = step0
export val add = add0
export val same = same0
export val local = (x: Int32): Int32 => x - 1
export val other = local
export val wide: (Int32) => AnyVal = step0
export val boom = (x: Int32): Int32 => x + [1][5]
export val bang = boom
"#;

const AGAIN: &str = r#"
import { step as s, other as o, add as a } from "./re"

export val go = s
export val gone = o
export val plus = a
"#;

const MAIN: &str = r#"
import { print } from "std/io"
import { map } from "std/iter"
import { toString } from "std/string"
import { step, add, same, other, wide, bang } from "./re"
import { go, gone, plus } from "./again"
import { step as direct } from "./lib"

val s = step
val t = s
val mine = (x: Int32): Int32 => x * 100
val m = mine
val twice = (x: Int32): Int32 => t(s(x)) + m(x)

print(toString([step(1), go(2), s(3), t(4), gone(5), other(6), twice(1)]))
print(toString([add(1, 2), add(1), plus(3, 4), plus(3)]))
print(toString([same(1), same(2)]))
print(toString(wide(2)))
print(toString([1, 2].map(go).map(s).map(m)))
print(toString(go(1) == direct(1)))
val f = () => go(9) + gone(9)
print(toString(f()))
print(toString(bang(1)))
"#;

fn build(dir: &TempProject, envs: &[(&str, &str)]) -> std::process::Output {
    let bin = dir.path("main.out");
    let build = lin_cmd()
        .args(["build", &dir.path("main.lin"), "-o", &bin])
        .envs(envs.iter().copied())
        .output()
        .expect("failed to run lin");
    assert!(build.status.success(), "{}", String::from_utf8_lossy(&build.stderr));
    Command::new(&bin).output().expect("failed to run the program")
}

#[test]
fn test_calls_through_aliases_of_aliases() {
    let dir = TempProject::new("alias", &[("lib.lin", LIB), ("re.lin", RE), ("again.lin", AGAIN), ("main.lin", MAIN)]);
    let out = build(&dir, &[]);
    let want = ["[4, 7, 10, 13, 4, 5, 113]", "[3, 11, 7, 13]", "[1, 2]", "7", "[1300, 2200]", "true", "36"];
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().collect::<Vec<_>>(), want);
    // The fault is the function's own, reached through the alias.
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(err.contains("array index 5 out of bounds"), "{err}");
}

#[test]
fn test_a_call_through_an_alias_is_direct() {
    let main = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { step } from "./re"

val s = step
val f = (n: Int32): Int32 => step(n) + s(n)
print(toString(f(1)))
"#;
    let dir = TempProject::new("alias_ir", &[("lib.lin", LIB), ("re.lin", RE), ("main.lin", main)]);
    let out = build(&dir, &[("LIN_EMIT_IR", "1"), ("LIN_NO_OPT", "1")]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "8\n");
    let ir = fs::read_to_string(dir.path("main.out.ll")).expect("no .ll emitted");
    let body = ir.split("\ndefine ").find(|f| f.lines().next().is_some_and(|l| l.contains("@f("))).expect("no f");
    let body = &body[..body.find("\n}").unwrap_or(body.len())];
    assert!(body.matches("_step(i32").count() == 2 && !body.contains("%ir_ind"), "{body}");
}

#[test]
fn test_aliases_across_an_import_cycle() {
    let x = r#"
import { pong } from "./y"

export val ping = (n: Int32): Int32 =>
  if n <= 0 then 0 else pong(n - 1) + 1

export val pinged = ping
"#;
    let y = r#"
import { ping, pinged } from "./x"

export val pong = (n: Int32): Int32 =>
  if n <= 0 then 0 else ping(n - 1) + 1

export val again = (n: Int32): Int32 => pinged(n)
export val ponged = pong
"#;
    let main = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { pinged } from "./x"
import { again, ponged } from "./y"

print(toString([pinged(5), again(6), ponged(7)]))
"#;
    let dir = TempProject::new("alias_cycle", &[("x.lin", x), ("y.lin", y), ("main.lin", main)]);
    assert_eq!(String::from_utf8_lossy(&build(&dir, &[]).stdout), "[5, 6, 7]\n");
}

/// Rebuilding after a `val` stops being an alias must not use what was cached of it.
#[test]
fn test_an_alias_that_becomes_a_function_is_checked_again() {
    let main = "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\nimport { step } from \"./re\"\nprint(toString(step(1)))\n";
    let dir = TempProject::new("alias_cache", &[("lib.lin", LIB), ("re.lin", RE), ("main.lin", main)]);
    assert_eq!(String::from_utf8_lossy(&build(&dir, &[]).stdout), "4\n");
    let changed = RE.replace("export val step = step0\n", "export val step = (x: Int32): Int32 => step0(x) * 2\n");
    fs::write(dir.path("re.lin"), changed).unwrap();
    assert_eq!(String::from_utf8_lossy(&build(&dir, &[]).stdout), "8\n");
}

/// `replace` reaches the same calls whether it mocks the alias or the function it names.
#[test]
fn test_replacing_an_alias_or_the_function_it_names() {
    let lib = "export val step = (x: Int32): Int32 => x * 3 + 1\n";
    let re = "import { step as step0 } from \"./lib\"\n\nexport val step = step0\nexport val inner = (x: Int32): Int32 => step(x)\n";
    for (target, want) in [("step", "[101, 101, 4, 101]"), ("original", "[101, 101, 101, 101]")] {
        let test = format!(
            r#"import {{ expect, toBe, test, suite, run }} from "std/test"
import {{ toString }} from "std/string"
import {{ step, inner }} from "./re"
import {{ step as original }} from "./lib"

replace {target} = (x: Int32): Int32 => 100 + x

val s = step
val all = suite("mock", [
  test("reaches", () => [expect(toString([step(1), inner(1), original(1), s(1)])).toBe("{want}")])
])

run([all])
"#
        );
        let dir = TempProject::new("alias_mock", &[("lib.lin", lib), ("re.lin", re), ("main.test.lin", &test)]);
        let out = lin_cmd().args(["test", &dir.path("main.test.lin")]).output().expect("failed to run lin test");
        assert!(out.status.success(), "{target}: {}", String::from_utf8_lossy(&out.stdout));
    }
}
