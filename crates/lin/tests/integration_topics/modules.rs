use super::*;

#[test]
fn test_default_args_cross_module() {
    // An imported function's defaults are filled by an adapter emitted in the
    // defining module and called by symbol from the importer.
    let dir = std::env::temp_dir().join(format!("lin_da_xmod_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("lib.lin"),
        "export val scale = (x: Int32, factor: Int32 = 2) => x * factor\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ scale }} from "{}/lib"
print(toString(scale(5)))
print(toString(scale(5, 3)))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["10", "15"]);
}

#[test]
fn test_imported_vals_in_import_cycle() {
    let proj = TempProject::new("val_cycle", &[
        ("a.lin", "import { length } from \"std/array\"\n\
                   import { bTable } from \"./b\"\n\
                   export val aTable: Int64[] = [1, 2]\n\
                   export val total = (): Int64 => bTable.length() + aTable.length()\n"),
        ("b.lin", "import { length } from \"std/array\"\n\
                   import { aTable } from \"./a\"\n\
                   export val bTable: Int64[] = [10, 20, 30]\n\
                   export val bSeesA = (): Int64 => aTable.length()\n"),
    ]);
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ total }} from "{}"
import {{ bSeesA }} from "{}"
print(toString(total()))
print(toString(bSeesA()))
"#, proj.path("a"), proj.path("b"));
    assert_eq!(run(&main), vec!["5", "2"]);
}

#[test]
fn test_imported_val_read_during_its_own_initialisation_faults() {
    let proj = TempProject::new("val_reentrant", &[(
        "lib.lin",
        "export val f = (): Int64 => g()\n\
         export val x: Int64 = f()\n\
         export val g = (): Int64 => x\n",
    )]);
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ x }} from "{}"
print(toString(x))
"#, proj.path("lib"));
    let err = run_expecting_fault(&main);
    assert!(err.contains("value `x` read during its own initialisation"), "got: {err}");
}

#[test]
fn test_imported_val_whose_initialiser_faults_errors_every_reader_without_hanging() {
    let proj = TempProject::new("val_faulting_init", &[(
        "lib.lin",
        "export val pick = (n: Int64): Int64 => [1, 2][n]\n\
         export val boom: Int64 = pick(5)\n",
    )]);
    let main = format!(r#"import {{ print }} from "std/io"
import {{ async, await }} from "std/async"
import {{ boom }} from "{}"
val a = async(() => boom)
val b = async(() => boom)
val ra = await(a)
val rb = await(b)
print(if ra is Error then "error" else "value")
print(if rb is Error then "error" else "value")
"#, proj.path("lib"));
    let out = run_with_timeout(&main, "val_faulting_init", 20);
    assert_eq!(out.lines().collect::<Vec<_>>(), vec!["error", "error"]);
}

#[test]
fn test_imported_fn_uses_module_level_val() {
    // Regression: a top-level non-function `val` referenced inside an EXPORTED function
    // mis-lowered in the import path (lower_import_module never registered the val, so the
    // reference resolved to an unmaterialised temp → codegen panic "undefined rhs temp").
    // Covers: float val, string val, a val referencing another val, and a val used in
    // multiple exported functions — all read through their `__val` wrappers.
    let dir = std::env::temp_dir().join(format!("lin_modval_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("lib.lin"),
        "val K = 0.1\n\
         val GREETING = \"Hi, \"\n\
         val BASE = 10\n\
         val DOUBLE = BASE * 2\n\
         export val f = (x: Float64): Float64 =>\n  return \
           if x == 1.0 then x + K\n  \
           else x\n\
         export val greet = (name: String): String => \"${GREETING}${name}\"\n\
         export val addBase = (x: Int32): Int32 => x + BASE\n\
         export val addDouble = (x: Int32): Int32 => x + DOUBLE\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ f, greet, addBase, addDouble }} from "{}/lib"
print(toString(f(1.0)))
print(greet("World"))
print(toString(addBase(5)))
print(toString(addDouble(5)))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["1.1", "Hi, World", "15", "25"]);
}

#[test]
fn test_imported_fn_passed_as_value() {
    // Regression: an imported top-level function referenced as a VALUE (not called) was
    // dropped in IR lowering — the LocalGet branch had no `import_fn_slots` case, so the
    // slot fell through to a placeholder that emitted no instruction and codegen silently
    // dropped the argument ("Incorrect number of arguments passed to called function!").
    // Both forms below pass an imported fn as a value: as a higher-order arg to `map`, and
    // bound to a local `val` then called. (A local fn used the same way always worked.)
    let dir = std::env::temp_dir().join(format!("lin_impfnval_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("lib.lin"),
        "export val double = (x: Int32): Int32 => x * 2\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ map }} from "std/iter"
import {{ double }} from "{}/lib"
val doubled = [1, 2, 3].map(double)
print(toString(doubled))
val f = double
print(toString(f(21)))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["[2, 4, 6]", "42"]);
}

#[test]
fn test_imported_polymorphic_recursion_stays_boxed_without_budget_warning() {
    // An imported generic that recurses at a strictly larger type is not specialised level by
    // level: it builds without the specialization-budget warning.
    let dir = std::env::temp_dir().join(format!("lin_polyrec_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("lib.lin"),
        "export val nest = <T>(x: T, n: Int32): Int32 =>\n  \
           return if n <= 0 then 0 else 1 + nest([x], n - 1)\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ nest }} from "{}/lib"
print(toString(nest(1, 4)))
"#, dir.to_str().unwrap());
    let (stderr, out) = run_with_spec_budget(&main, "50");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!stderr.contains("specialization budget"), "unexpected budget warning:\n{}", stderr);
    assert_eq!(out, vec!["4"]);
}

#[test]
fn test_imported_mutual_polymorphic_recursion_stays_boxed_without_budget_warning() {
    // Two imported generics that call each other at a larger type each round are not specialised
    // level by level: the build has no specialization-budget warning.
    let dir = std::env::temp_dir().join(format!("lin_mutrec_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("lib.lin"),
        "val other = <T>(x: T, n: Int32): Int32 =>\n  return \
           if n <= 0 then 0 else 1 + nest([x], n - 1)\n\
         export val nest = <T>(x: T, n: Int32): Int32 => other(x, n)\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ nest }} from "{}/lib"
print(toString(nest(1, 4)))
"#, dir.to_str().unwrap());
    let (stderr, out) = run_with_spec_budget(&main, "50");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!stderr.contains("specialization budget"), "unexpected budget warning:\n{}", stderr);
    assert_eq!(out, vec!["4"]);
}

#[test]
fn test_imported_type_used_in_annotation() {
    // An exported `type` decl can be imported and used in type position in a dependent
    // module — covering a plain object type, an aliased import (`as`), and a generic type.
    // Previously these failed with "Unknown type" because exported type decls were dropped
    // at the module boundary (only value exports were threaded into the importer's checker).
    let dir = std::env::temp_dir().join(format!("lin_imptype_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("lib.lin"),
        "export type Point = { \"x\": Int32, \"y\": Int32 }\n\
         export type Wrapped<T> = { \"value\": T }\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ Point, Wrapped as W }} from "{}/lib"
val sum = (p: Point): Int32 => p["x"] + p["y"]
val unwrap = (w: W<Int32>): Int32 => w["value"]
print(toString(sum({{ "x": 3, "y": 4 }})))
print(toString(unwrap({{ "value": 99 }})))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["7", "99"]);
}

#[test]
fn test_imported_type_unknown_without_import() {
    // The type is only visible when imported: using `Point` without importing it from the
    // module that exports it is still "Unknown type" (the registration is scoped to imports).
    let dir = std::env::temp_dir().join(format!("lin_imptype_neg_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("lib.lin"),
        "export type Point = { \"x\": Int32, \"y\": Int32 }\n").unwrap();
    // Import a VALUE-less binding-free module reference: import nothing type-related, then
    // reference Point. (We import a dummy to make the module a dependency at all.)
    let main = format!(r#"import {{ print }} from "std/io"
val sum = (p: Point): Int32 => p["x"]
print("unused")
"#);
    let _ = &dir; // lib not imported on purpose
    let err = run_expect_err(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(err.contains("Unknown type 'Point'"), "got: {}", err);
}

#[test]
fn test_circular_import_function_reference_compiles_not_stack_overflow() {
    // Originally this was a hard error (and earlier a stack overflow): a cyclic import
    // (a -> b -> a). Cyclic FUNCTION references are now supported (SCC type-checking), so this
    // program compiles and runs — `a.fromA` and `b.fromB` reference each other across the import
    // boundary, and `a`'s top-level `val x = fromB()` calls into the cycle once at init (which
    // terminates). The stack-overflow regression is still guarded: resolution loads the graph once
    // and never recurses forever; a genuine non-terminating *value* cycle is rejected cleanly
    // (see test_cyclic_imports_value_init_cycle_still_errors).
    let dir = std::env::temp_dir().join(format!("lin_import_cycle_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("a.lin"),
        "import { fromB } from \"b\"\n\
         export val fromA = (): Int32 => 1\n\
         val x = fromB()\n").unwrap();
    std::fs::write(dir.join("b.lin"),
        "import { fromA } from \"a\"\n\
         export val fromB = (): Int32 => fromA()\n").unwrap();

    let bin_path = dir.join("a.out");
    let compile = lin_cmd()
        .args(["build", dir.join("a.lin").to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");

    let stderr = String::from_utf8_lossy(&compile.stderr).to_string();
    let stdout = String::from_utf8_lossy(&compile.stdout).to_string();
    let combined = format!("{stderr}{stdout}");

    assert!(compile.status.success(),
        "expected the function-reference cycle to compile, got: {combined}");

    // It must also run cleanly (terminate, exit 0) — not crash.
    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(run_out.status.success(),
        "expected clean run, got stderr: {}", String::from_utf8_lossy(&run_out.stderr));
}

#[test]
fn test_diamond_imports_are_not_false_cycles() {
    // A module imported by two different paths (a diamond) is NOT a cycle. Resolution
    // pops each module from the visiting stack when done, so the shared dependency is
    // reached twice without being flagged.
    let dir = std::env::temp_dir().join(format!("lin_import_diamond_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("shared.lin"),
        "export val base = (): Int32 => 10\n").unwrap();
    std::fs::write(dir.join("left.lin"),
        "import { base } from \"shared\"\n\
         export val viaLeft = (): Int32 => base() + 1\n").unwrap();
    std::fs::write(dir.join("right.lin"),
        "import { base } from \"shared\"\n\
         export val viaRight = (): Int32 => base() + 2\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ viaLeft }} from "{d}/left"
import {{ viaRight }} from "{d}/right"
print(toString(viaLeft() + viaRight()))
"#, d = dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["23"]);
}

#[test]
fn test_cyclic_imports_mutual_recursion_unannotated() {
    // THE no-userland-change case: two modules whose functions are mutually recursive
    // across the import boundary, with NO return-type annotations. `a.isEven` calls
    // `b.isOdd` and vice-versa. This must compile and run as written (SCC type-checking).
    let dir = std::env::temp_dir().join(format!("lin_cyc_mutrec_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("a.lin"),
        "import { isOdd } from \"b\"\n\
         export val isEven = (n: Int32) => if n == 0 then true else isOdd(n - 1)\n").unwrap();
    std::fs::write(dir.join("b.lin"),
        "import { isEven } from \"a\"\n\
         export val isOdd = (n: Int32) => if n == 0 then false else isEven(n - 1)\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ isEven }} from "{d}/a"
print(toString(isEven(10)))
print(toString(isEven(7)))
"#, d = dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["true", "false"]);
}

#[test]
fn test_cyclic_imports_value_init_cycle_still_errors() {
    // A genuine value-init cycle: a.x reads b.y at module-init time and b.y reads a.x.
    // This is infinite init recursion and must remain a clean compile error (not a hang
    // or stack overflow), even though function-reference cycles are now allowed.
    let dir = std::env::temp_dir().join(format!("lin_cyc_valinit_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("a.lin"),
        "import { y } from \"b\"\n\
         export val x = y + 1\n").unwrap();
    std::fs::write(dir.join("b.lin"),
        "import { x } from \"a\"\n\
         export val y = x + 1\n").unwrap();

    let bin_path = dir.join("a.out");
    let compile = lin_cmd()
        .args(["build", dir.join("a.lin").to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let stderr = String::from_utf8_lossy(&compile.stderr).to_string();
    let stdout = String::from_utf8_lossy(&compile.stdout).to_string();
    let combined = format!("{stderr}{stdout}");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(!compile.status.success(), "expected failure, got success: {combined}");
    assert!(
        combined.contains("circular") || combined.contains("cycle") || combined.contains("init"),
        "expected a value-init cycle diagnostic, got: {combined}"
    );
}

#[test]
fn test_cyclic_imports_exported_type_alias_across_cycle() {
    // ADR-033: an exported `type` alias defined in one cycle member, imported and used in TYPE
    // position by another member of the same SCC, must resolve (not "Unknown type 'T'"). `a`
    // defines `type T` and imports the VALUE `useT` from `b`; `b` imports the TYPE `T` from `a`
    // and annotates a parameter with it. Both must check, and the record must flow across the
    // boundary with a consistent representation (sealed record, not a boxed map) so `useT` reads
    // the right value back.
    let dir = std::env::temp_dir().join(format!("lin_cyc_typealias_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("a.lin"),
        "import { useT } from \"b\"\n\
         export type T = { \"x\": Int32 }\n\
         export val g = (): Int32 => useT({ \"x\": 5 })\n").unwrap();
    std::fs::write(dir.join("b.lin"),
        "import { T } from \"a\"\n\
         export val useT = (t: T): Int32 => t[\"x\"]\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ g }} from "{d}/a"
print(toString(g()))
"#, d = dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["5"]);
}

#[test]
fn test_cyclic_imports_exported_type_alias_three_module_cycle() {
    // ADR-033, 3-module SCC A -> B -> C -> A: a `type P` defined in A is imported and used in
    // TYPE position by C (two hops away around the cycle). The cross-cycle type import must
    // resolve and the value flows back through B's pass-through call.
    let dir = std::env::temp_dir().join(format!("lin_cyc_type3_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("A.lin"),
        "import { fromB } from \"B\"\n\
         export type P = { \"v\": Int32 }\n\
         export val a = (): Int32 => fromB()\n").unwrap();
    std::fs::write(dir.join("B.lin"),
        "import { fromC } from \"C\"\n\
         export val fromB = (): Int32 => fromC()\n").unwrap();
    std::fs::write(dir.join("C.lin"),
        "import { P } from \"A\"\n\
         export val fromC = (): Int32 => useP({ \"v\": 7 })\n\
         export val useP = (p: P): Int32 => p[\"v\"]\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ a }} from "{d}/A"
print(toString(a()))
"#, d = dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["7"]);
}

#[test]
fn test_cyclic_imports_mutually_referencing_type_aliases() {
    // ADR-033: two type aliases that reference each other ACROSS the cycle — `Outer` (in m1)
    // wraps `Inner` (in m2), and `Inner`'s defining module imports `Outer`. Both modules export
    // a type the other imports in type position; both must resolve and the nested record must
    // round-trip.
    let dir = std::env::temp_dir().join(format!("lin_cyc_mutual_types_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("m1.lin"),
        "import { Inner } from \"m2\"\n\
         export type Outer = { \"inner\": Inner }\n\
         export val mk = (): Outer => { \"inner\": { \"n\": 9 } }\n").unwrap();
    std::fs::write(dir.join("m2.lin"),
        "import { Outer } from \"m1\"\n\
         export type Inner = { \"n\": Int32 }\n\
         export val readN = (o: Outer): Int32 => o[\"inner\"][\"n\"]\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ mk }} from "{d}/m1"
import {{ readN }} from "{d}/m2"
print(toString(readN(mk())))
"#, d = dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["9"]);
}

#[test]
fn test_acyclic_undefined_type_still_errors() {
    // Guard: the cross-cycle type-alias seeding (ADR-033) must NOT mask a genuinely undefined
    // type in an ordinary acyclic module — that still has to be a clean "Unknown type" error.
    let dir = std::env::temp_dir().join(format!("lin_acyc_undeftype_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let only = dir.join("only.lin");
    std::fs::write(&only,
        "export val f = (x: Nonexistent): Int32 => 1\n").unwrap();
    let out = lin_cmd()
        .args(["check", only.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!out.status.success(), "expected a check failure, got success: {combined}");
    assert!(
        combined.contains("Unknown type 'Nonexistent'"),
        "expected 'Unknown type' diagnostic, got: {combined}"
    );
}

#[test]
fn test_missing_relative_import_gives_module_not_found_with_tried_path() {
    // A missing relative import should also produce a "module not found" with the path we tried,
    // rather than a raw io error. No stdlib note / suggestion for non-`std/` imports.
    let dir = std::env::temp_dir().join(format!("lin_missing_rel_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(
        dir.join("main.lin"),
        "import { x } from \"./nope\"\nprint(\"hi\")\n",
    )
    .unwrap();

    let bin_path = dir.join("a.out");
    let compile = lin_cmd()
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let stderr = String::from_utf8_lossy(&compile.stderr).to_string();
    let stdout = String::from_utf8_lossy(&compile.stdout).to_string();
    let combined = format!("{stderr}{stdout}");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(!compile.status.success(), "expected failure, got success: {combined}");
    assert!(combined.contains("module not found"), "expected 'module not found', got: {combined}");
    assert!(combined.contains("./nope"), "expected the import path, got: {combined}");
    assert!(combined.contains("nope.lin"), "expected the tried path, got: {combined}");
    assert!(
        !combined.contains("not a built-in stdlib module"),
        "non-std import should not get the stdlib note, got: {combined}"
    );
}

#[test]
fn test_parse_error_in_imported_module_points_at_imported_file() {
    // Regression: parse errors from an imported `.lin` module were previously rendered against
    // the ENTRY file's path (file: None → fell back to entry), with a byte offset that pointed
    // at a nonsensical location (e.g. inside the import-path string). The fix tags parse-error
    // diagnostics with the imported file's absolute path, so the renderer uses that file's source.
    //
    // Layout: main.lin has two stdlib imports before the relative import so that the line of
    // `import … from "./broken"` is NOT line 1 — this makes the test more sensitive to the
    // wrong-offset mis-attribution that the bug produced.
    let dir = std::env::temp_dir().join(format!("lin_parse_err_loc_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);

    // broken.lin has a genuine syntax error on line 1: a function-type annotation written with
    // a colon instead of an arrow (`(a: Int32): Int32` is a value-returning function call
    // annotation that triggers "expected Arrow, got Colon" from the type parser).
    std::fs::write(
        dir.join("broken.lin"),
        "type T = (a: Int32): Int32\nexport val x = 42\n",
    )
    .unwrap();

    // main.lin: two stdlib imports above the relative import so the broken import is on line 3,
    // not line 1 — making the wrong-offset attribution visibly wrong.
    std::fs::write(
        dir.join("main.lin"),
        "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\nimport { x } from \"./broken\"\nprint(toString(x))\n",
    )
    .unwrap();

    let out = lin_cmd()
        .args(["check", dir.join("main.lin").to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let combined = format!("{stderr}{stdout}");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(!out.status.success(), "expected check failure, got success: {combined}");
    // The diagnostic must name broken.lin — not main.lin.
    assert!(
        combined.contains("broken.lin"),
        "expected 'broken.lin' in error output, got:\n{combined}"
    );
    assert!(
        !combined.contains("main.lin"),
        "error must NOT point at main.lin (wrong file attribution), got:\n{combined}"
    );
    // The error text from the parser must be visible.
    assert!(
        combined.contains("expected Arrow"),
        "expected parse error text 'expected Arrow' in output, got:\n{combined}"
    );
}

#[test]
fn test_import_unknown_export_is_compile_error_with_cross_module_hint() {
    // `std/stream` exists and is resolved, but does NOT export `gunzip` (that lives in
    // `std/compress`). The checker must reject this at TYPE-CHECK time with an actionable
    // cross-module suggestion — NOT let it slip through to a mangled link-time
    // `undefined reference to std_stream_gunzip__val`.
    let dir = std::env::temp_dir().join(format!("lin_bad_export_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(
        dir.join("main.lin"),
        "import { print } from \"std/io\"\nimport { gunzip } from \"std/stream\"\nprint(\"hi\")\n",
    )
    .unwrap();

    let bin_path = dir.join("a.out");
    let compile = lin_cmd()
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let stderr = String::from_utf8_lossy(&compile.stderr).to_string();
    let stdout = String::from_utf8_lossy(&compile.stdout).to_string();
    let combined = format!("{stderr}{stdout}");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(!compile.status.success(), "expected failure, got success: {combined}");
    assert!(combined.contains("has no export"), "expected 'has no export', got: {combined}");
    assert!(combined.contains("gunzip"), "expected the export name, got: {combined}");
    assert!(
        combined.contains("exported by \"std/compress\""),
        "expected the cross-module hint to std/compress, got: {combined}"
    );
    // Crucially: caught BEFORE the linker, so no mangled-symbol jargon should appear.
    assert!(
        !combined.contains("undefined reference"),
        "should be caught at type-check, not link, got: {combined}"
    );
}

#[test]
fn test_import_typo_export_suggests_within_module() {
    // `readStrea` is a typo of `std/stream`'s real export `readStream`. No OTHER module exports
    // `readStrea`, so the diagnostic falls back to a within-module did-you-mean.
    let dir = std::env::temp_dir().join(format!("lin_typo_export_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(
        dir.join("main.lin"),
        "import { print } from \"std/io\"\nimport { readStrea } from \"std/stream\"\nprint(\"hi\")\n",
    )
    .unwrap();

    let bin_path = dir.join("a.out");
    let compile = lin_cmd()
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let stderr = String::from_utf8_lossy(&compile.stderr).to_string();
    let stdout = String::from_utf8_lossy(&compile.stdout).to_string();
    let combined = format!("{stderr}{stdout}");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(!compile.status.success(), "expected failure, got success: {combined}");
    assert!(combined.contains("has no export"), "expected 'has no export', got: {combined}");
    assert!(
        combined.contains("did you mean `readStream`?"),
        "expected the within-module did-you-mean, got: {combined}"
    );
}

#[test]
fn test_cache_invalidated_when_import_signature_changes() {
    // Regression for the stale-cache bug: a CACHED imported module's cache key MUST incorporate the
    // signatures of the modules IT imports, not just its own source bytes.
    //
    // Three modules: main.lin -> m.lin -> a.lin. `m.lin` is the cached intermediary — it imports
    // `getVal` from `a.lin` and uses the result as an Int32 (`getVal() + 1`). The main module is
    // always re-checked, so the bug only manifests through an imported (cacheable) module like m.lin.
    //   - Build #1: `a.lin` exports `getVal(): Int32`. m.lin checks clean and its `.typed` is cached.
    //   - Build #2: `a.lin`'s `getVal` is changed to return `String` (its SIGNATURE changes), while
    //     m.lin AND main.lin are left BYTE-IDENTICAL.
    //
    // With the old key (sha256 of m.lin's own source only), m.lin's `.typed` from build #1 — checked
    // against the OLD Int32 `getVal` — is reloaded unchanged. `getVal() + 1` is never re-checked, so
    // codegen lowers it as integer arithmetic over a value that is now a String pointer: a silent
    // miscompilation (on current master this surfaces as a codegen panic). With the fix, m.lin's key
    // folds in a.lin's NEW signature hash, so m.lin is re-checked against the String `getVal` and a
    // clean type error surfaces. This test FAILS on master (build #2 panics / wrongly succeeds) and
    // passes after the fix (build #2 fails with a clean type error).
    let dir = std::env::temp_dir().join(format!("lin_cache_import_sig_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);

    // a.lin v1: getVal returns Int32.
    std::fs::write(dir.join("a.lin"),
        "export val getVal = (): Int32 => 42\n").unwrap();
    // m.lin (the cached intermediary): uses getVal() as an Int32. Written once and NEVER changed.
    let m_src = "import { getVal } from \"a\"\nexport val total = (): Int32 => getVal() + 1\n";
    std::fs::write(dir.join("m.lin"), m_src).unwrap();
    // main.lin: drives m.lin's `total`. Written once and NEVER changed.
    let main_src = "import { total } from \"m\"\n\
         import { print } from \"std/io\"\n\
         import { toString } from \"std/string\"\n\
         print(toString(total()))\n";
    std::fs::write(dir.join("main.lin"), main_src).unwrap();

    let bin_path = dir.join("main.out");

    // Build #1: must succeed and populate .lin-cache (m.lin checked against Int32 getVal).
    let build1 = lin_cmd()
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    assert!(build1.status.success(),
        "build #1 should succeed, got:\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&build1.stderr),
        String::from_utf8_lossy(&build1.stdout));
    assert!(dir.join(".lin-cache").exists(), "build #1 should have written a .lin-cache");

    // Change a.lin's EXPORTED SIGNATURE: getVal now returns String. m.lin / main.lin are untouched.
    std::fs::write(dir.join("a.lin"),
        "export val getVal = (): String => \"hi\"\n").unwrap();
    // Sanity: the cached intermediary and entry point are still byte-identical.
    assert_eq!(std::fs::read_to_string(dir.join("m.lin")).unwrap(), m_src);
    assert_eq!(std::fs::read_to_string(dir.join("main.lin")).unwrap(), main_src);

    // Build #2: m.lin must be re-checked against the NEW (String) getVal, so `getVal() + 1` is now a
    // type error. If the cache key ignored a.lin's signature, the stale m.lin .typed would be reused
    // (codegen panic / silent miscompile).
    let build2 = lin_cmd()
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary");
    let stderr = String::from_utf8_lossy(&build2.stderr).to_string();
    let stdout = String::from_utf8_lossy(&build2.stdout).to_string();
    let combined = format!("{stderr}{stdout}");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(!build2.status.success(),
        "build #2 should FAIL: m.lin must be re-checked against the changed `getVal` signature \
         (String, not Int32), making `getVal() + 1` a type error. A success means the stale \
         (import-signature-blind) cache entry was reused. Output:\n{combined}");
    // It must fail CLEANLY (a type/check error), not panic in codegen on the stale IR.
    assert!(!combined.contains("panicked"),
        "build #2 should fail with a clean type error, not a codegen panic on stale cached IR:\n{combined}");
    assert!(combined.contains("String") || combined.contains("Int32") || combined.to_lowercase().contains("type"),
        "expected a type error mentioning the String/Int32 mismatch, got:\n{combined}");
}

#[test]
fn test_cyclic_imports_peer_dependent_return_boundary_gap() {
    // Documents the KNOWN boundary-soundness gap in cyclic-import inference (ADR-033).
    // A 3-module cycle a -> b -> c -> a where the only literal lives in `fromC`, and
    // `fromA`/`fromB` get their return type only by calling through a peer.
    //
    // RUNTIME is correct: codegen calls the real symbol, so `fromA(3)` returns "done".
    // STATIC TYPE is lost at the boundary: `fromA`'s return type flows through a peer call,
    // so the single-round SCC fixed point leaves it permissive/unsolved — a consumer can
    // bind the (actually-String) result to Int32 with NO type error. That missed error is
    // the gap. If a future change iterates Phase 2 to convergence (or fails closed by
    // requiring an annotation), the second half of this test should start failing — update
    // ADR-033 and flip the assertion when it does.
    let dir = std::env::temp_dir().join(format!("lin_cyc_peerret_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("a.lin"),
        "import { fromB } from \"b\"\n\
         export val fromA = (n: Int32) => fromB(n)\n").unwrap();
    std::fs::write(dir.join("b.lin"),
        "import { fromC } from \"c\"\n\
         export val fromB = (n: Int32) => fromC(n)\n").unwrap();
    std::fs::write(dir.join("c.lin"),
        "import { fromA } from \"a\"\n\
         export val fromC = (n: Int32) => if n == 0 then \"done\" else fromA(n - 1)\n").unwrap();

    // 1. It compiles and RUNS correctly (prints "done").
    let main = format!(r#"import {{ print }} from "std/io"
import {{ fromA }} from "{d}/a"
print(fromA(3))
"#, d = dir.to_str().unwrap());
    let output = run(&main);
    assert_eq!(output, vec!["done"], "runtime result must be correct regardless of the type gap");

    // 2. The gap: binding the (actually-String) result to Int32 is wrongly ACCEPTED,
    //    because the peer-dependent return type is permissive at the module boundary.
    let bad = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ fromA }} from "{d}/a"
val k: Int32 = fromA(3)
print(toString(k))
"#, d = dir.to_str().unwrap());
    let bad_path = dir.join("bad.lin");
    std::fs::write(&bad_path, &bad).unwrap();
    let check = lin_cmd()
        .args(["check", bad_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let check_out = format!("{}{}",
        String::from_utf8_lossy(&check.stderr), String::from_utf8_lossy(&check.stdout));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(check.status.success(),
        "ADR-033 boundary gap: binding a peer-dependent cyclic return to Int32 is currently \
         accepted. If this now FAILS, the gap was closed — flip this assertion and update ADR-033. \
         got: {check_out}");
}

#[test]
fn test_from_as_function_name_with_imports() {
    // `from` usable as a function name in a file that still uses `from` as the import
    // separator -- confirms imports remain unbroken alongside identifier use.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val from = (x: Int32): Int32 =>
  return x + 1

print(toString(from(6)))
"#);
    assert_eq!(output, vec!["7"]);
}

#[test]
fn test_import_aliasing() {
    let output = run(r#"import { print } from "std/io"
import { trim } from "std/string"

import { trim as t } from "std/string"
val result = "  hi  ".t()
print(result)
"#);
    assert_eq!(output, vec!["hi"]);
}

#[test]
fn test_multiline_import() {
    let output = run(r#"import { print } from "std/io"

import {
  trim,
  toUpper
} from "std/string"

print("  hello  ".trim().toUpper())
"#);
    assert_eq!(output, vec!["HELLO"]);
}

#[test]
fn test_server_path_match() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

import { matchPath } from "std/http"
val m = matchPath("/users/42/posts/7", "/users/:id/posts/:postId")
print(m["id"])
print(m["postId"])
val none = matchPath("/products/5", "/users/:id")
print(toString(none))
"#);
    assert_eq!(output, vec!["42", "7", "null"]);
}

#[test]
fn test_check_rejects_import_dependent_type_error() {
    // `trim` is imported as `(s: String): String`; calling it with an Int32 is a type error
    // that is only visible once the import has been resolved.
    let (ok, output) = check_source(
        r#"import { trim } from "std/string"
val x = trim(42)
"#,
    );
    assert!(
        !ok,
        "expected `lin check` to reject trim(42), but it passed:\n{}",
        output
    );
    assert!(
        output.contains("expected String"),
        "expected an argument-type error, got:\n{}",
        output
    );
}

#[test]
fn test_check_accepts_valid_imported_symbol_program() {
    let (ok, output) = check_source(
        r#"import { trim } from "std/string"
import { print } from "std/io"
val x = trim("  hi  ")
print(x)
"#,
    );
    assert!(
        ok,
        "expected `lin check` to accept a valid imported-symbol program, got:\n{}",
        output
    );
    assert!(
        output.contains("Type check passed"),
        "expected success message, got:\n{}",
        output
    );
}

/// Regression: a top-level mutable `var` in an IMPORTED module, mutated by an
/// EXPORTED function, used to panic codegen ("Binary: undefined lhs temp Temp(0)") because the
/// import lowering never set up the module global / its initialiser — the exported mutator
/// referenced an SSA temp that the (non-existent) `main` would have produced. The var must now be
/// a once-initialised module global with shared, persistent state across exported entry points.
#[test]
fn test_imported_module_var_mutated_by_export() {
    let lin_bin = lin_bin();
    if !lin_bin.exists() {
        eprintln!("SKIP test_imported_module_var_mutated_by_export: lin binary not built");
        return;
    }

    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_impvar_{}", id));
    let _ = fs::create_dir_all(&dir);
    let src_path = dir.join("main.lin");
    let bin_path = dir.join("impvar_bin");

    // Imported module: non-zero-initialised top-level `var`, an exported mutator that
    // increments it, and an exported reader that observes the shared persistent state.
    fs::write(dir.join("counter.lin"),
        r#"var counter = 10
export val nextId = (): Int32 =>
  counter = counter + 1
  return counter
export val peek = (): Int32 => counter
"#).unwrap();

    fs::write(&src_path,
        r#"import { nextId, peek } from "./counter"
import { print } from "std/io"
import { toString } from "std/string"
print("${toString(peek())} ${toString(nextId())} ${toString(nextId())} ${toString(peek())}")
"#).unwrap();

    let compile = Command::new(&lin_bin)
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    assert!(
        compile.status.success(),
        "imported-var program compilation failed:\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&compile.stderr),
        String::from_utf8_lossy(&compile.stdout),
    );

    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = fs::remove_dir_all(&dir);
    assert!(
        run_out.status.success(),
        "runtime error:\nstderr: {}",
        String::from_utf8_lossy(&run_out.stderr),
    );
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    let lines: Vec<String> = stdout.lines().filter(|l| !l.is_empty()).map(|l| l.to_string()).collect();
    // peek=10 (init respected), then two increments to 11 and 12, then peek sees the shared 12.
    assert_eq!(lines, vec!["10 11 12 12"]);
}

/// Stage 3 (declaration identity): a recursive sum that reaches `main` only THROUGH a middle
/// module (re-exported as an alias and via function signatures) next to a same-named, differently
/// shaped local recursive record must stay distinct, and must stay distinct again on a WARM build
/// (typed modules restored from `.lin-cache`, declarations re-registered from `TypedModule.decls`).
#[test]
fn test_declaration_identity_through_reexport_and_cache_restore() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_declid_{}", id));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);
    fs::write(dir.join("lib.lin"), r#"export type Node = { "kind": "leaf", "v": Int32 } | { "kind": "pair", "l": Node, "r": Node }
export val leaf = (v: Int32): Node => { "kind": "leaf", "v": v }
export val pair = (l: Node, r: Node): Node => { "kind": "pair", "l": l, "r": r }
export val total = (n: Node): Int32 =>
  return match n
    is { "kind": "leaf", "v": v } => v
    is { "kind": "pair", "l": l, "r": r } => total(l) + total(r)
"#).unwrap();
    // `mid` never declares a Node of its own; it re-exports lib's under another name and wraps it.
    fs::write(dir.join("mid.lin"), r#"import { Node, leaf, pair, total } from "./lib"
export type Tree = Node
export val two = (a: Int32, b: Int32): Tree => pair(leaf(a), leaf(b))
export val sum = (t: Tree): Int32 => total(t)
"#).unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, r#"import { print } from "std/io"
import { Tree, two, sum } from "./mid"
type Node = { "name": String, "kids": Node[] }

val kind = (x: Tree | Node): String =>
  return match x
    is Tree => "tree"
    is Node => "local"
val total = (x: Tree | Node): Int32 =>
  return match x
    is Tree => sum(x)
    else => 0
val local: Node = { "name": "a", "kids": [] }
print(kind(two(1, 2)))
print(kind(local))
print(total(two(3, 4)))
print(total(local))
"#).unwrap();
    let bin = dir.join("main_bin");
    // Cold build, then a warm one (the typed modules are now cached under `.lin-cache`).
    for pass in ["cold", "warm"] {
        let out = lin_cmd()
            .args(["build", main.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .unwrap();
        assert!(out.status.success(), "{pass}: {}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
        let run_out = Command::new(&bin).output().unwrap();
        let stdout = String::from_utf8_lossy(&run_out.stdout);
        assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["tree", "local", "7", "0"], "{pass}");
    }
    assert!(dir.join(".lin-cache").exists(), "the warm pass must have used a cache directory");
    let _ = fs::remove_dir_all(&dir);
}

/// #296: two modules reached by the SAME import spelling from different directories are different
/// modules; values (and the cache and symbol names) must not be conflated.
#[test]
fn test_same_spelled_imports_from_different_directories_keep_distinct_values() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_leaf_vals_{}", id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("a")).unwrap();
    fs::create_dir_all(dir.join("b")).unwrap();
    fs::write(dir.join("a/leaf.lin"), "export val v = (): Int32 => 1\n").unwrap();
    fs::write(dir.join("b/leaf.lin"), "export val v = (): Int32 => 2\n").unwrap();
    let mid = "import { v } from \"./leaf\"\nexport val get = (): Int32 => v()\n";
    fs::write(dir.join("a/mid.lin"), mid).unwrap();
    fs::write(dir.join("b/mid.lin"), mid).unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, "import { print } from \"std/io\"\nimport { get as ga } from \"./a/mid\"\nimport { get as gb } from \"./b/mid\"\nprint(ga())\nprint(gb())\n").unwrap();
    let bin = dir.join("main_bin");
    for pass in ["cold", "warm"] {
        let out = lin_cmd()
            .args(["build", main.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .unwrap();
        assert!(out.status.success(), "{pass}: {}", String::from_utf8_lossy(&out.stderr));
        let run_out = Command::new(&bin).output().unwrap();
        let stdout = String::from_utf8_lossy(&run_out.stdout);
        assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["1", "2"], "{pass}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// #296 review: sanitising `/` and `-` to `_` made `./a_b/leaf`, `./a/b_leaf` and `./a-b/leaf` share
/// one symbol prefix; their exports must stay distinct.
#[test]
fn test_lossy_module_key_mangling_does_not_collide_symbols() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_mangle_{}", id));
    let _ = fs::remove_dir_all(&dir);
    for (d, f, n) in [("a_b", "leaf", 1), ("a", "b_leaf", 2), ("a-b", "leaf", 3)] {
        fs::create_dir_all(dir.join(d)).unwrap();
        fs::write(dir.join(d).join(format!("{f}.lin")), format!("export val v = (): Int32 => {n}\n")).unwrap();
    }
    let main = dir.join("main.lin");
    fs::write(&main, "import { print } from \"std/io\"\nimport { v as v1 } from \"./a_b/leaf\"\nimport { v as v2 } from \"./a/b_leaf\"\nimport { v as v3 } from \"./a-b/leaf\"\nprint(v1())\nprint(v2())\nprint(v3())\n").unwrap();
    let bin = dir.join("main_bin");
    let out = lin_cmd().args(["build", main.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let run_out = Command::new(&bin).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).lines().collect::<Vec<_>>(), vec!["1", "2", "3"]);
    let _ = fs::remove_dir_all(&dir);
}

/// #296 review: a module reached through a symlink resolves its own imports from its REAL directory.
#[cfg(unix)]
#[test]
fn test_symlinked_module_resolves_its_imports_from_its_real_directory() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_symlink_{}", id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("real")).unwrap();
    fs::create_dir_all(dir.join("link")).unwrap();
    fs::write(dir.join("real/dep.lin"), "export val d = (): Int32 => 7\n").unwrap();
    fs::write(dir.join("real/mod.lin"), "import { d } from \"./dep\"\nexport val m = (): Int32 => d()\n").unwrap();
    std::os::unix::fs::symlink(dir.join("real/mod.lin"), dir.join("link/mod.lin")).unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, "import { print } from \"std/io\"\nimport { m } from \"./link/mod\"\nprint(m())\n").unwrap();
    let bin = dir.join("main_bin");
    let out = lin_cmd().args(["build", main.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    let run_out = Command::new(&bin).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "7");
    let _ = fs::remove_dir_all(&dir);
}

/// #295 review (1): two modules with IDENTICAL source but different resolved imports must not share
/// declaration ids. `a/types.lin` and `b/types.lin` are byte-identical; each `./leaf` differs. The
/// recursive `Wrap` of one must never be resolved through the other (cold and warm build).
#[test]
fn test_identical_source_modules_with_different_imports_keep_distinct_declarations() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_tag_{}", id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("a")).unwrap();
    fs::create_dir_all(dir.join("b")).unwrap();
    fs::write(dir.join("a/leaf.lin"), "export type Leaf = { \"x\": Int32 }\n").unwrap();
    fs::write(dir.join("b/leaf.lin"), "export type Leaf = { \"name\": String }\n").unwrap();
    let types = "import { Leaf } from \"./leaf\"\nexport type Wrap = { \"item\": Leaf, \"next\": Wrap | Null }\n";
    fs::write(dir.join("a/types.lin"), types).unwrap();
    fs::write(dir.join("b/types.lin"), types).unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, r#"import { print } from "std/io"
import { Wrap as WA } from "./a/types"
import { Wrap as WB } from "./b/types"

val ax = (w: WA): Int32 => w["item"]["x"]
val bn = (w: WB): String => w["item"]["name"]
val a: WA = { "item": { "x": 1 }, "next": { "item": { "x": 2 }, "next": null } }
val b: WB = { "item": { "name": "p" }, "next": null }
print(ax(a))
print(bn(b))
"#).unwrap();
    let bin = dir.join("main_bin");
    for pass in ["cold", "warm"] {
        let out = lin_cmd()
            .args(["build", main.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
        assert!(out.status.success(), "{pass}: {text}");
        assert!(!text.contains("does not exist on this object type"), "{pass}: {text}");
        let run_out = Command::new(&bin).output().unwrap();
        let stdout = String::from_utf8_lossy(&run_out.stdout);
        assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["1", "p"], "{pass}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_entry_imported_back_definition_side_effect_runs_once_when_read_early() {
    let main_src = "import { print } from \"std/io\"\n\
        import { early } from \"./b\"\n\
        print(early())\n\
        val mk = (): Int32 =>\n\
        \x20 print(\"defining\")\n\
        \x20 return 7\n\
        export val seven = mk()\n\
        print(seven)\n";
    let b_src = "import { seven } from \"./main\"\n\
        export val early = (): Int32 => seven + 1\n";
    let out = run_entry_cycle("once", main_src, b_src);
    assert_eq!(out.lines().collect::<Vec<_>>(), vec!["defining", "8", "7"], "{out}");
}

/// An exported function of an imported module keeps its bounds check even when every call the module
/// itself contains passes a non-negative index: other modules call it too (issue #597 review).
#[test]
fn test_imported_exported_function_keeps_its_bounds_check() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let lib_name = format!("lin_test_bounds_lib_{id}");
    let lib_path = ws.join(format!("target/{lib_name}.lin"));
    let src_path = ws.join(format!("target/lin_test_bounds_{id}.lin"));
    let bin_path = ws.join(format!("target/lin_test_bounds_{id}"));
    fs::write(&lib_path, r#"export val get = (i: Int32): Int32 =>
  val a: Int32[] = [10, 20, 30]
  return if i < 3 then a[i] else -1
export val internal = (): Int32 => get(1)
"#).unwrap();
    fs::write(&src_path, format!(r#"import {{ print }} from "std/io"
import {{ get, internal }} from "./{lib_name}"
print(internal())
print(get(-1))
"#)).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    let _ = fs::remove_file(&lib_path);
    assert!(compile.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&compile.stderr));
    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = fs::remove_file(&bin_path);
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).lines().collect::<Vec<_>>(), vec!["20"]);
    assert!(!run_out.status.success(), "get(-1) must fault, not read out of bounds");
    let stderr = String::from_utf8_lossy(&run_out.stderr);
    assert!(stderr.contains("out of bounds"), "expected an out-of-bounds fault, got stderr:\n{stderr}");
}

/// A dependent's cache key folds in each import's signature hash, so rebuilding unchanged sources
/// must find every entry again: a signature of many exports serializes the same way each time.
#[test]
fn test_rebuilding_unchanged_modules_writes_no_new_cache_entries() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_cache_stable_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let lib: String = names.iter().map(|n| format!("export type T{n} = {{ \"{n}\": Int32 }}\nexport val {n} = (): Int32 => 1\n")).collect();
    fs::write(dir.join("lib.lin"), lib).unwrap();
    fs::write(dir.join("mid.lin"), "import { a, h } from \"./lib\"\nexport val both = (): Int32 => a() + h()\n").unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, "import { print } from \"std/io\"\nimport { both } from \"./mid\"\nprint(both())\n").unwrap();
    let bin = dir.join("main_bin");
    let build = || lin_cmd().args(["build", main.to_str().unwrap(), "-o", bin.to_str().unwrap()]).output().unwrap();
    let printed = || String::from_utf8_lossy(&Command::new(&bin).output().unwrap().stdout).trim().to_string();
    let entries = || {
        assert!(build().status.success());
        let mut names: Vec<_> = fs::read_dir(cache_entry_dir(&dir)).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    };
    let first = entries();
    assert!(!first.is_empty());
    for _ in 0..3 {
        assert_eq!(entries(), first);
    }
    // A changed body is read by the next build, and so is a changed export by the importers that
    // did not change themselves.
    let lib = fs::read_to_string(dir.join("lib.lin")).unwrap();
    fs::write(dir.join("lib.lin"), lib.replace("val h = (): Int32 => 1", "val h = (): Int32 => 2")).unwrap();
    assert!(entries().len() > first.len());
    assert_eq!(printed(), "3");
    fs::write(dir.join("lib.lin"), lib.replace("val h = (): Int32 => 1", "val h = (): String => \"x\"")).unwrap();
    let out = build();
    assert!(!out.status.success(), "`mid` must be checked against the new type of `h`");
    let _ = fs::remove_dir_all(&dir);
}
