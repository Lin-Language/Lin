//! A name is one module's binding: what other modules call their functions never changes which
//! function it means.

use super::*;

fn build_and_run(dir: &TempProject, what: &str) -> String {
    let bin = dir.path("main.out");
    let build = lin_cmd()
        .args(["build", &dir.path("main.lin"), "-o", &bin])
        .output()
        .expect("failed to run lin");
    assert!(
        build.status.success(),
        "{what}: build failed\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let out = Command::new(&bin).output().expect("failed to run the program");
    assert!(out.status.success(), "{what}: {}\n{}", out.status, String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const DEP: &str = "export val f = (x: Int32): String => \"dep\"\n";

/// `f` called directly, passed as a value (which an overload set cannot be) and captured; `n` keeps
/// the closures' names apart within a body while every module uses the same ones.
fn uses(n: usize, arg: &str, indent: &str, value: bool) -> (String, String) {
    let binds = format!("{indent}val cap{n} = () => f({arg})\n");
    let passed = if value { format!("${{[{arg}].map(f)[0]}},") } else { String::new() };
    (binds, format!("${{f({arg})}},{passed}${{cap{n}()}}"))
}

/// A body naming what each use of `f` reached, and the expected text.
fn calls(args: &[(&str, &str)], indent: &str, value: bool) -> (String, String, String) {
    let mut binds = String::new();
    let mut texts = Vec::new();
    let mut want = Vec::new();
    for (n, (arg, tag)) in args.iter().enumerate() {
        let (b, t) = uses(n, arg, indent, value);
        binds.push_str(&b);
        texts.push(t);
        want.push(vec![*tag; 2 + value as usize].join(","));
    }
    (binds, texts.join(";"), want.join(";"))
}

fn literal(ty: &str) -> &'static str {
    if ty == "Int32" {
        "1"
    } else {
        "\"a\""
    }
}

fn lib_module(kind: &str) -> (String, String) {
    let head = "import { map } from \"std/iter\"\n";
    let define = |export: &str, indent: &str, ty: &str| format!("{indent}{export}val f = (x: {ty}): String => \"lib\"\n");
    let (args, prelude, inner): (&[(&str, &str)], String, String) = match kind {
        "local" => (&[("1", "lib")], String::new(), define("", "  ", "Int32")),
        "private" => (&[("1", "lib")], define("", "", "Int32"), String::new()),
        "export" => (&[("1", "lib")], define("export ", "", "Int32"), String::new()),
        "import" => (&[("1", "dep")], "import { f } from \"./dep\"\n".into(), String::new()),
        "overload" => (
            &[("1", "dep"), ("\"a\"", "lib")],
            format!("import {{ f }} from \"./dep\"\n{}", define("export ", "", "String")),
            String::new(),
        ),
        _ => unreachable!(),
    };
    let (binds, text, want) = calls(args, "  ", kind != "overload");
    (format!("{head}{prelude}export val viaLib = (): String =>\n{inner}{binds}  return \"{text}\"\n"), want)
}

fn main_module(kind: &str, ty: &str) -> (String, String) {
    let head = "import { print } from \"std/io\"\nimport { map } from \"std/iter\"\nimport { viaLib } from \"./lib\"\n";
    let define = |export: &str, indent: &str, ty: &str| format!("{indent}{export}val f = (x: {ty}): String => \"main\"\n");
    if kind == "local" {
        let (binds, text, want) = calls(&[(literal(ty), "main")], "  ", true);
        let body = define("", "  ", ty);
        return (format!("{head}val go = (): String =>\n{body}{binds}  return \"{text}\"\nprint(go())\nprint(viaLib())\n"), want);
    }
    let (args, prelude): (Vec<(&str, &str)>, String) = match kind {
        "private" => (vec![(literal(ty), "main")], define("", "", ty)),
        "export" => (vec![(literal(ty), "main")], define("export ", "", ty)),
        "import" => (vec![("1", "dep")], "import { f } from \"./dep\"\n".into()),
        "import-lib" => (vec![(literal(ty), "lib")], "import { f } from \"./lib\"\n".into()),
        "overload" => (
            vec![("1", "dep"), ("\"a\"", "main")],
            format!("import {{ f }} from \"./dep\"\n{}", define("export ", "", "String")),
        ),
        _ => unreachable!(),
    };
    let (binds, text, want) = calls(&args, "", kind != "overload");
    (format!("{head}{prelude}{binds}print(\"{text}\")\nprint(viaLib())\n"), want)
}

fn check_against(lib_kind: &str) {
    let (lib, lib_want) = lib_module(lib_kind);
    let mut mains = vec![
        ("local", "Int32"),
        ("local", "String"),
        ("private", "Int32"),
        ("private", "String"),
        ("export", "Int32"),
        ("export", "String"),
        ("import", "Int32"),
        ("overload", "String"),
    ];
    match lib_kind {
        "export" => mains.push(("import-lib", "Int32")),
        "overload" => mains.push(("import-lib", "String")),
        _ => {}
    }
    let mut failures = Vec::new();
    for (kind, ty) in mains {
        let what = format!("lib {lib_kind}, main {kind} of {ty}");
        let (main, main_want) = main_module(kind, ty);
        let dir = TempProject::new("name_clash", &[("dep.lin", DEP), ("lib.lin", &lib), ("main.lin", &main)]);
        let got = std::panic::catch_unwind(|| build_and_run(&dir, &what));
        match got {
            Ok(out) if out == format!("{main_want}\n{lib_want}\n") => {}
            Ok(out) => failures.push(format!("{what}: printed {out:?}")),
            Err(_) => failures.push(what),
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn test_name_clash_with_a_local_function_in_an_import() {
    check_against("local");
}

#[test]
fn test_name_clash_with_a_private_function_in_an_import() {
    check_against("private");
}

#[test]
fn test_name_clash_with_an_export() {
    check_against("export");
}

#[test]
fn test_name_clash_with_a_name_an_import_imports() {
    check_against("import");
}

#[test]
fn test_name_clash_with_an_overload_of_an_import_in_an_import() {
    check_against("overload");
}

/// Private and local helpers of one name in several modules, with defaults, a generic and a call from
/// another thread: each has wrappers and adapters named after it.
#[test]
fn test_helpers_of_one_name_in_three_modules_keep_their_own_wrappers() {
    let lib = |tag: &str| {
        format!(
            r#"import {{ map }} from "std/iter"
import {{ async, await }} from "std/async"

val helper = (x: Int32, sep: Int32 = 9): String => "{tag}:${{sep}}:${{x}}"
val same = <T>(x: T): T => x

export val {tag} = (): String =>
  val local = (x: Int32, sep: Int32 = 8): String => "{tag}l:${{sep}}:${{x}}"
  val later = async(() => helper(3))
  val waited = later.await()
  val threaded = if waited is Error then "error" else waited
  return "${{helper(1)}} ${{[2].map(helper)[0]}} ${{local(4)}} ${{[6].map(local)[0]}} ${{same(7)}} ${{same("s")}} ${{threaded}}"
"#
        )
    };
    let main = r#"import { print } from "std/io"
import { map } from "std/iter"
import { a } from "./a"
import { b } from "./b"

val helper = (x: Int32, sep: Int32 = 7): String => "m:${sep}:${x}"
val same = <T>(x: T): T => x

val go = (): String =>
  val local = (x: Int32, sep: Int32 = 6): String => "ml:${sep}:${x}"
  return "${helper(1)} ${[2].map(helper)[0]} ${local(4)} ${[6].map(local)[0]} ${same(7)} ${same("s")}"

print(go())
print(a())
print(b())
"#;
    let dir = TempProject::new("name_clash_wrappers", &[("a.lin", &lib("a")), ("b.lin", &lib("b")), ("main.lin", main)]);
    let line = |t: &str| format!("{t}:9:1 {t}:0:2 {t}l:8:4 {t}l:0:6 7 s {t}:9:3\n");
    let want = format!("m:7:1 m:0:2 ml:6:4 ml:0:6 7 s\n{}{}", line("a"), line("b"));
    assert_eq!(build_and_run(&dir, "three modules"), want);
}

/// The names the report came with: an export sharing a name with a stdlib import, a generic one, and
/// a value that is not a function.
#[test]
fn test_exports_named_like_stdlib_imports() {
    let lib = r#"import { push, length } from "std/array"
import { reverse } from "std/array"

export val push = (into: Int32[], a: Int32, b: Int32): Null =>
  into.push(a)
  into.push(b)

export val reverse = <T>(x: T, times: Boolean): T => x

export val length = 5
"#;
    let main = r#"import { print } from "std/io"
import { push, reverse, length } from "./lib"
import { length as size } from "std/array"

val xs: Int32[] = []
push(xs, 1, 2)
print(size(xs))
print(reverse("same", true))
print(length)
"#;
    let dir = TempProject::new("name_clash_std", &[("lib.lin", lib), ("main.lin", main)]);
    assert_eq!(build_and_run(&dir, "stdlib names"), "2\nsame\n5\n");
}

/// Going from one definition of an exported name to two and back changes the symbols the importer
/// calls, so what was cached for it must not be reused.
#[test]
fn test_importer_follows_an_export_becoming_overloaded_and_back() {
    let one = "import { f } from \"./dep\"\nexport val f = (x: String): String => \"${f(1)} one ${x}\"\n";
    let two = "import { f } from \"./dep\"\nexport val f = (x: String): String => \"${f(1)} two ${x}\"\n\
               export val f = (x: Boolean): String => \"flag ${x}\"\n";
    let main = "import { print } from \"std/io\"\nimport { f } from \"./lib\"\nprint(f(\"a\"))\n";
    let dir = TempProject::new("name_clash_cache", &[("dep.lin", DEP), ("lib.lin", one), ("main.lin", main)]);
    for (lib, want) in [(one, "dep one a\n"), (two, "dep two a\n"), (one, "dep one a\n"), (two, "dep two a\n")] {
        fs::write(dir.path("lib.lin"), lib).unwrap();
        assert_eq!(build_and_run(&dir, lib), want);
    }
}

/// The first member of this cycle cannot be checked before the second has published its types.
#[test]
fn test_annotated_constant_keeps_its_type_across_a_cyclic_import() {
    let a = "import { g } from \"./b\"\nexport val FLAG: UInt8 = 1u8\ng([1u8])\n";
    let b = "import { FLAG } from \"./a\"\nexport val g = (xs: UInt8[]): Null =>\n\x20 xs[0] = FLAG | FLAG\n";
    let main = "import { FLAG } from \"./a\"\nimport { print } from \"std/io\"\nval y: UInt8 = FLAG | FLAG\nprint(y)\n";
    let dir = TempProject::new("name_clash_cycle", &[("a.lin", a), ("b.lin", b), ("main.lin", main)]);
    assert_eq!(build_and_run(&dir, "cycle constant"), "1\n");
}

/// The symbol codegen gives export `name` of the module imported as `path`.
fn export_symbol(path: &str, name: &str) -> String {
    let readable: String = path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let hash = path.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    format!("{readable}_h{hash:016x}_{name}")
}

/// A local function written with the text of another module's symbol, compiled before the export.
#[test]
fn test_local_function_named_like_an_export_symbol_does_not_take_its_place() {
    for (module, symbol, import, call, want) in [
        ("./b", export_symbol("./b", "g"), "import { g } from \"./b\"\n", "g()", "export"),
        ("std/string", "std_string_toUpper".to_string(), "import { toUpper } from \"std/string\"\n", "\"a\".toUpper()", "A"),
    ] {
        let squat = format!("export val viaDep = (): String =>\n  val {symbol} = (): String => \"local\"\n  return {symbol}()\n");
        let main = format!("import {{ print }} from \"std/io\"\nimport {{ viaDep }} from \"./dep\"\n{import}print(viaDep())\nprint({call})\n");
        let dir = TempProject::new("symbol_clash", &[("b.lin", "export val g = (): String => \"export\"\n"), ("dep.lin", &squat), ("main.lin", &main)]);
        assert_eq!(build_and_run(&dir, module), format!("local\n{want}\n"), "{module}");
    }
}
