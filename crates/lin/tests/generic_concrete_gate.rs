// Generic `Number` gate (#508): a `Number` body specialised at a type must compute what master's
// specialisation computes. This PR checks generic instantiations against concrete parameter types
// (#508) and must not change how master types literals in a generic body.
//
// Every program below is built with a `Number` parameter at 8 instantiation types (and the fixed
// programs as written). Master's outputs are recorded in `generic_concrete_gate.expected` (produced
// by this test with `LIN_GATE_RECORD=<master lin binary>`). For a row:
//
// - master accepted it: this branch must print the same output, unless the row is listed below as a
//   #508 hole (master printed a wrong value; this branch rejects it), a tightening (rejected, and the
//   equivalent concrete program is rejected too), or a fix (this branch prints the concrete program's
//   value where master's generic was wrong for a reason other than literal typing);
// - master rejected it or crashed: this branch must reject it too, or print the concrete program's
//   output.
//
// Every failing row is reported together. Literal typing that differs between master's generic and
// the concrete program (`if n > 0 then n else 300` at `Int64` truncates) is a known follow-up, not
// this gate's subject: the gate pins it to master.
//
// Run with: cargo test -p lin --test generic_concrete_gate (LIN_GATE_SHAPES=a,b for a subset,
// LIN_GATE_SAMPLE=1 for the sample `scripts/pre-push.sh` runs, LIN_GATE_VERBOSE=1 to print every row)

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

#[path = "common/lld.rs"]
mod lld;

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf()
}

/// Build and run `source` (plus `extra` modules beside it) with `lin`: `Ok(output)` or `Err(first
/// error line)`.
fn build_and_run(lin: &Path, source: &str, extra: &[(&str, String)]) -> Result<String, String> {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/generic_gate/g{}_{}", std::process::id(), id));
    let _ = fs::create_dir_all(&dir);
    let src = dir.join("main.lin");
    let bin = dir.join("main");
    fs::write(&src, source).unwrap();
    for (name, text) in extra {
        fs::write(dir.join(name), text).unwrap();
    }
    let mut cmd = Command::new(lin);
    lld::use_lld(&mut cmd);
    // Link with the runtime built beside this `lin` (the master binary when recording).
    let runtime = lin.with_file_name("liblin_runtime.a");
    if runtime.exists() {
        cmd.env("LIN_RUNTIME_LIB", runtime);
    }
    let out = cmd
        .env("LIN_NO_OPT", "1")
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("run `cargo build -p lin` first");
    let result = if !out.status.success() {
        let text = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
        let first = text
            .lines()
            .map(|l| l.replace("\u{1b}[31m", "").replace("\u{1b}[0m", ""))
            .find(|l| l.contains("rror") || l.contains("panicked"))
            .unwrap_or_else(|| text.lines().next().unwrap_or("").to_string());
        Err(first.chars().take(140).collect())
    } else {
        let run = Command::new(&bin).output().expect("run binary");
        if !run.status.success() {
            Err(format!("runtime failure: {}", String::from_utf8_lossy(&run.stderr).lines().next().unwrap_or("")))
        } else {
            Ok(String::from_utf8_lossy(&run.stdout).lines().filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" | "))
        }
    };
    let _ = fs::remove_dir_all(&dir);
    result
}

const TYPES: &[&str] = &["UInt8", "Int8", "Int16", "UInt32", "Int64", "UInt64", "Float32", "Float64"];

/// Three scalar probe values for a type: zero, a small one (negative when signed), and a large one.
fn scalars(t: &str) -> [&'static str; 3] {
    match t {
        "UInt8" => ["0", "4", "255"],
        "Int8" => ["0", "-3", "127"],
        "Int16" => ["0", "-3", "32767"],
        "UInt32" => ["0", "4", "4294967295"],
        "Int64" => ["0", "-3", "9000000000"],
        "UInt64" => ["0", "4", "10000000000"],
        "Float32" | "Float64" => ["0.0", "-3.0", "2.5"],
        _ => unreachable!(),
    }
}

/// A two-element array probe for a type.
fn array(t: &str) -> &'static str {
    match t {
        "Int8" => "[100, 100]",
        "Int64" => "[9000000000, 1]",
        "UInt64" => "[10000000000, 1]",
        "Float32" | "Float64" => "[2.5, 1.5]",
        _ => "[200, 100]",
    }
}

/// (name, definitions with `P` for the parameter type, takes an array). Each shape defines `f`;
/// scalar shapes call `f(v)` for the three probe values, array shapes call `f(xs)` once.
const SHAPES: &[(&str, &str, bool)] = &[
    ("if_lit", "val f = (n: P) => if n > 0 then n else 300", false),
    ("if_lit_declP", "val f = (n: P): P => if n > 0 then n else 7", false),
    ("if_lit_declP_wrap", "val h = (n: P): P => if n > 0 then n else 0\nval f = (n: P) => h(n) + 1", false),
    ("if_lit_declP_big", "val f = (n: P): P => if n > 0 then n else 300", false),
    ("if_lit_declI32", "val f = (n: P): Int32 => if n > 0 then n else 300", false),
    ("match_arms", "val f = (n: P) => match n > 0\n  is true => n\n  else => 300", false),
    ("match_arms3", "val f = (n: P) => match n\n  is 0 => 11\n  is 4 => n\n  else => 12", false),
    ("nested_if", "val f = (n: P) => if n > 10 then n else if n > 0 then 1 else 500", false),
    ("nested_if_inner", "val f = (n: P) => if n > 0 then (if n > 10 then 2 else n) else 500", false),
    ("plus_lit", "val f = (n: P) => n + 1", false),
    ("lit_minus", "val f = (n: P) => 1 - n", false),
    ("mul_lit_chain", "val f = (n: P) => (n + 1) * 2", false),
    ("lit_lit_n", "val f = (n: P) => 1 + 5 + n", false),
    ("compound_n", "val f = (n: P) =>\n  var acc = n\n  acc = acc + 1\n  return acc", false),
    ("compound_0", "val f = (n: P) =>\n  var acc = 0\n  acc = acc + n\n  return acc", false),
    ("assign_if", "val f = (n: P) =>\n  var acc = n\n  acc = if acc > 10 then acc else 0\n  return acc", false),
    ("cmp_lit", "val f = (n: P) => n > 3", false),
    ("cmp_eq_big", "val f = (n: P) => n == 300", false),
    ("cmp_lt_big", "val f = (n: P) => n < 1000000", false),
    ("rec_ret", "val f = (n: P): { \"b\": Int32 } => { \"b\": if n > 0 then n else 999 }", false),
    ("rec_arg", "val take = (o: { \"b\": Int32 }): Int32 => o[\"b\"]\nval f = (n: P): Int32 => take({ \"b\": if n > 0 then n else 999 })", false),
    ("rec_ret_P", "val f = (n: P) => { \"b\": if n > 0 then n else 9 }", false),
    ("arr_ret", "val f = (n: P): Int32[] => [if n > 0 then n else 999, 5]", false),
    ("arr_arg", "val first = (xs: Int32[]): Int32 => xs[0]\nval f = (n: P): Int32 => first([if n > 0 then n else 999])", false),
    ("reduce0", "val f = (xs: P[]) => xs.reduce(0, (a, b, i) => a + b)", true),
    ("reduce0f", "val f = (xs: P[]) => xs.reduce(0.0, (a, b, i) => a + b)", true),
    ("reduce_count", "val f = (xs: P[]) => xs.reduce(0, (c, x, i) => if x > 0 then c + 1 else c)", true),
    ("map_lit", "val f = (xs: P[]) => xs.map(x => 7)", true),
    ("map_iflit", "val f = (xs: P[]) => xs.map(x => if x > 50 then x else 0)", true),
    ("map_plus", "val f = (xs: P[]) => xs.map(x => x + 1)", true),
    ("float_branch", "val f = (n: P) => if n > 0 then n else 2.5", false),
    ("float_op", "val f = (n: P) => n + 0.5", false),
    ("float_op_mul", "val f = (n: P) => n * 2.0", false),
    ("neg_branch", "val f = (n: P) => if n > 0 then n else -1", false),
    ("neg_op", "val f = (n: P) => n + -1", false),
    ("neg_op_declP", "val f = (n: P): P => n - -1", false),
    ("litonly", "val f = (n: P) => if n > 0 then 1 else 2", false),
    ("litonly_declP", "val f = (n: P): P => if n > 0 then 1 else 2", false),
    ("litonly_declP_use", "val h = (n: P): P => if n > 0 then 1 else 2\nval f = (n: P) => h(n) + n", false),
    ("litonly_match", "val f = (n: P) => match n > 0\n  is true => 1\n  else => 2", false),
    ("under_plus", "val f = (n: P) => (if n > 3 then n else 1000) + 1", false),
    ("ret_lit_declP", "val f = (n: P): P => 5", false),
    // `apply`'s `Number`s are independent variables, so it is written with `Number` in both
    // programs: the callback's parameter is bound by the call (#525 round 8).
    ("callback_top", "val apply = (x: Number, g: (Number) => Number) => g(x)\nprint(apply(3, y => y * 2))\nval f = (n: P) => n", false),
    ("rec_partition", "type R = { \"v\": Int32, \"k\": String }\nval xs: R[] = [{ \"v\": 1, \"k\": \"a\" }, { \"v\": 5, \"k\": \"b\" }, { \"v\": 9, \"k\": \"a\" }]\nval f = (n: P) =>\n  val parts = xs.partition(r => r[\"v\"] >= n)\n  return length(parts[0]) * 10 + length(parts[1])", false),
    ("rec_closure", "type R = { \"v\": Int32, \"k\": String }\nval mk = (n: P): (R) => Boolean => (r: R): Boolean => r[\"v\"] >= n\nval f = (n: P) => mk(n)({ \"v\": 5, \"k\": \"b\" })", false),
    ("rec_groupby", "type R = { \"v\": Int32, \"k\": String }\nval xs: R[] = [{ \"v\": 1, \"k\": \"a\" }, { \"v\": 5, \"k\": \"b\" }, { \"v\": 9, \"k\": \"a\" }]\nval f = (n: P) =>\n  val g = xs.groupBy(r => if r[\"v\"] >= n then \"hi\" else \"lo\")\n  return length(g[\"hi\"]) * 10 + length(g[\"lo\"])", false),
    ("callback", "val apply = (x: Number, g: (Number) => Number) => g(x)\nval f = (n: P) => apply(n, y => y * 2)", false),
];

/// Whole programs: `@P@` is the parameter type, `@T@` the instantiation type, `@V0@`..`@V2@` its
/// probe values; the extra modules (also with `@P@`) are written beside the program. These are the
/// #525 round-8 review's composition probes: a re-joined result flowing into a `var`, a closure, a
/// `map`, another generic, a record, an array, an import, a long chain, a `Number | Null`.
const TEMPLATES: &[(&str, &str, &[(&str, &str)])] = &[
    // A record of the instantiated number built in one function, returned and read in another: at a
    // concrete type the record is held by value (`lin_ir::copy`), in the generic body it is not.
    ("copy_rec", r#"import { print } from "std/io"
val mk = (n: @P@, m: @P@) => { "a": n, "b": m + 1 }
val pick = (n: @P@)@RET@ =>
  val r = mk(n, n)
  val s = mk(r["b"], n)
  return if n > 0 then r["a"] + s["b"] else r["b"] + s["a"]
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(pick(v0))
print(pick(v1))
print(pick(v2))
"#, &[]),
    ("arr_direct", r#"import { print } from "std/io"
val f = (n: @P@) => [if n > 0 then n else 300, n]
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("chain20", r#"import { print } from "std/io"
val h0 = (n: @P@) => if n > 0 then n else 300
val h1 = (n: @P@) => h0(n) + 1
val h2 = (n: @P@) => h1(n) + 1
val h3 = (n: @P@) => h2(n) + 1
val h4 = (n: @P@) => h3(n) + 1
val h5 = (n: @P@) => h4(n) + 1
val h6 = (n: @P@) => h5(n) + 1
val h7 = (n: @P@) => h6(n) + 1
val h8 = (n: @P@) => h7(n) + 1
val h9 = (n: @P@) => h8(n) + 1
val h10 = (n: @P@) => h9(n) + 1
val h11 = (n: @P@) => h10(n) + 1
val h12 = (n: @P@) => h11(n) + 1
val h13 = (n: @P@) => h12(n) + 1
val h14 = (n: @P@) => h13(n) + 1
val h15 = (n: @P@) => h14(n) + 1
val h16 = (n: @P@) => h15(n) + 1
val h17 = (n: @P@) => h16(n) + 1
val h18 = (n: @P@) => h17(n) + 1
val h19 = (n: @P@) => h18(n) + 1
val h20 = (n: @P@) => h19(n) + 1
val f = (n: @P@) => h20(n)
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("clo_direct", r#"import { print } from "std/io"
val f = (n: @P@) => () => if n > 0 then n else 300
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0)())
print(f(v1)())
print(f(v2)())
"#, &[]),
    ("clo_plus", r#"import { print } from "std/io"
val f = (n: @P@) =>
  val c = () => if n > 0 then n else 300
  return c() + 1
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("eq_direct", r#"import { print } from "std/io"
val f = (n: @P@) => (if n > 0 then n else 300) == 300
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("eq_lit", r#"import { print } from "std/io"
val f = (n: @P@) => n == 4 || n == 255
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("interp_direct", r#"import { print } from "std/io"
val f = (n: @P@) => "r=${if n > 0 then n else 300}"
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("loop_lit", r#"import { print } from "std/io"
import { while } from "std/iter"
val f = (n: @P@) =>
  var acc = 0
  var i = 0
  while(() =>
    acc = if acc > 100 then acc else acc + n
    i = i + 1
    return i < 3
  )
  return acc
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("loop_var", r#"import { print } from "std/io"
import { while } from "std/iter"
val f = (n: @P@) =>
  var acc = n
  var i = 0
  while(() =>
    acc = acc + 100
    i = i + 1
    return i < 3
  )
  return acc
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("match_lit", r#"import { print } from "std/io"
val f = (n: @P@) => match n
  is 0 => 300
  is 4 => n + 1
  else => n
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("minmax", r#"import { print } from "std/io"
import { min, max } from "std/array"
val f = (n: @P@) => [min([n, 3]), max([n, 300])]
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("minmax2", r#"import { print } from "std/io"
import { min, max } from "std/array"
val f = (n: @P@) => max([n, n + 1])
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("mutual", r#"import { print } from "std/io"
val ev = (n: @P@) => if n <= 0 then 1 else od(n - 1)
val od = (n: @P@) => if n <= 0 then 300 else ev(n - 1)
val f = (n: @P@) => if n > 10 then n else ev(n)
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("nest_arg", r#"import { print } from "std/io"
val h = (n: @P@) => if n > 0 then n else 300
val g = (m: Number) => m + 1
val f = (n: @P@) => g(h(n))
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("nest_arr", r#"import { print } from "std/io"
val h = (n: @P@) => if n > 0 then n else 300
val f = (n: @P@) => [h(n), n]
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("nest_clo", r#"import { print } from "std/io"
val h = (n: @P@) => if n > 0 then n else 300
val f = (n: @P@) => () => h(n) + 1
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0)())
print(f(v1)())
print(f(v2)())
"#, &[]),
    ("nest_eq", r#"import { print } from "std/io"
val h = (n: @P@) => if n > 0 then n else 300
val f = (n: @P@) => h(n) == 300
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("nest_interp", r#"import { print } from "std/io"
val h = (n: @P@) => if n > 0 then n else 300
val f = (n: @P@) => "r=${h(n)}"
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("nest_rec", r#"import { print } from "std/io"
val h = (n: @P@) => if n > 0 then n else 300
val f = (n: @P@) => { "a": h(n), "b": n }
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("nest_tostr", r#"import { print } from "std/io"
import { toString } from "std/string"
val h = (n: @P@) => if n > 0 then n else 300
val f = (n: @P@) => h(n).toString()
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("nest_val", r#"import { print } from "std/io"
val h = (n: @P@) => if n > 0 then n else 300
val g = (m: Number) => m * 2
val f = (n: @P@) =>
  val x = h(n)
  return g(x)
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("null_coal", r#"import { print } from "std/io"
val f = (n: @P@ | Null) => n ?? 300
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("null_join", r#"import { print } from "std/io"
val g = (n: @P@ | Null) => if n == null then 300 else n
val f = (n: @P@) => g(n)
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("null_ret", r#"import { print } from "std/io"
val f = (n: @P@) => if n > 0 then n else null
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("recur", r#"import { print } from "std/io"
val f = (n: @P@): @P@ => if n <= 0 then 0 else if n > 10 then n else n + f(n - 1)
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("recur_lit", r#"import { print } from "std/io"
val f = (n: @P@) => if n <= 0 then 300 else f(n - 1)
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("tostr_direct", r#"import { print } from "std/io"
import { toString } from "std/string"
val f = (n: @P@) => (if n > 0 then n else 300).toString()
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[]),
    ("two_params", r#"import { print } from "std/io"
val f = (a: @P@, b: @P@) => if a > b then a else 0
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v2, v1))
print(f(v1, v2))
print(f(v0, v0))
"#, &[]),
    ("two_params2", r#"import { print } from "std/io"
val f = (a: @P@, b: @P@) => if a > b then a else b + 300
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v2, v1))
print(f(v1, v2))
print(f(v0, v0))
"#, &[]),
    ("xmod", r#"import { print } from "std/io"
import { h, g, k } from "./xm"
val f = (n: @P@) => [k(n), g(h(n)), h(n) + 1]
val v0: @T@ = @V0@
val v1: @T@ = @V1@
val v2: @T@ = @V2@
print(f(v0))
print(f(v1))
print(f(v2))
"#, &[("xm.lin", r#"export val h = (n: @P@) => if n > 0 then n else 300
export val g = (m: Number) => m * 2
export val k = (n: @P@) =>
  val x = h(n)
  return g(x)
"#)]),
];

/// Programs that are run as written (with `Number` parameters): main-module bindings of a generic
/// result, cross-module calls, a 17-level chain.
const FIXED: &[(&str, &str, &[(&str, &str)])] = &[
    ("cr1", r#"import { print } from "std/io"
val h = (n: Number) => if n > 0 then n else 300
val g = (n: Number): UInt8 => h(n)
val a: UInt8 = 0
print(g(a))
"#, &[]),
    ("cr2", r#"import { print } from "std/io"
val h = (n: Number) => if n > 0 then n else 300
val f = (n: Number) =>
  var acc = h(n)
  acc = acc + 1
  return acc
val a: UInt8 = 0
print(f(a))
"#, &[]),
    ("cr3", r#"import { print } from "std/io"
import { map } from "std/iter"
val h = (n: Number) => if n > 0 then n else 300
val f = (xs: Number[]) => xs.map(x => h(x) + 1)
val a: UInt8[] = [0, 4]
print(f(a))
"#, &[]),
    ("cr4", r#"import { print } from "std/io"
val r = (n: Number) => { "b": if n > 0 then n else 9 }
val w = (n: Number) => r(n)
val a: UInt8 = 0
print(w(a))
val b: UInt8 = 200
print(w(b))
"#, &[]),
    ("cr5", r#"import { print } from "std/io"
val f = (n: Number) => if n > 0 then n else 300
val a: UInt8 = 0
val r: UInt8 = f(a)
print(r)
"#, &[]),
    ("cr6", r#"import { print } from "std/io"
val f = (n: Number, k: Int32) => if n > 0 then n else k
val a: UInt32 = 7
print(f(a, 5))
"#, &[]),
    ("cr7", r#"import { print } from "std/io"
val g = (x: Number = 1) => x + 1
print(g())
val a: UInt8 = 250
print(g(a))
"#, &[]),
    ("cr8", r#"import { print } from "std/io"
val f = (n: Number) => (if n > 0 then (if n > 10 then 2 else n) else n) + 1
val a: UInt32 = 4294967295
print(f(a))
"#, &[]),
    ("cr9", r#"import { print } from "std/io"
val h = (n: Number) => if n > 0 then n else 300
val f = (n: Number) => [h(n), null]
val a: UInt8 = 0
print(f(a))
"#, &[]),
    ("ch3", r#"import { print } from "std/io"
val h0 = (n: Number) => if n > 0 then n else 300
val h1 = (n: Number) => h0(n) + 1
val h2 = (n: Number) => h1(n) + 1
val h3 = (n: Number) => h2(n) + 1
val a: UInt8 = 0
print(h3(a))
"#, &[]),
    ("ch17", r#"import { print } from "std/io"
val h0 = (n: Number) => if n > 0 then n else 300
val h1 = (n: Number) => h0(n) + 1
val h2 = (n: Number) => h1(n) + 1
val h3 = (n: Number) => h2(n) + 1
val h4 = (n: Number) => h3(n) + 1
val h5 = (n: Number) => h4(n) + 1
val h6 = (n: Number) => h5(n) + 1
val h7 = (n: Number) => h6(n) + 1
val h8 = (n: Number) => h7(n) + 1
val h9 = (n: Number) => h8(n) + 1
val h10 = (n: Number) => h9(n) + 1
val h11 = (n: Number) => h10(n) + 1
val h12 = (n: Number) => h11(n) + 1
val h13 = (n: Number) => h12(n) + 1
val h14 = (n: Number) => h13(n) + 1
val h15 = (n: Number) => h14(n) + 1
val h16 = (n: Number) => h15(n) + 1
val h17 = (n: Number) => h16(n) + 1
val a: UInt8 = 0
print(h17(a))
"#, &[]),
    ("ch15", r#"import { print } from "std/io"
val h0 = (n: Number) => if n > 0 then n else 300
val h1 = (n: Number) => h0(n) + 1
val h2 = (n: Number) => h1(n) + 1
val h3 = (n: Number) => h2(n) + 1
val h4 = (n: Number) => h3(n) + 1
val h5 = (n: Number) => h4(n) + 1
val h6 = (n: Number) => h5(n) + 1
val h7 = (n: Number) => h6(n) + 1
val h8 = (n: Number) => h7(n) + 1
val h9 = (n: Number) => h8(n) + 1
val h10 = (n: Number) => h9(n) + 1
val h11 = (n: Number) => h10(n) + 1
val h12 = (n: Number) => h11(n) + 1
val h13 = (n: Number) => h12(n) + 1
val h14 = (n: Number) => h13(n) + 1
val h15 = (n: Number) => h14(n) + 1
val a: UInt8 = 0
print(h15(a))
"#, &[]),
    ("x4", r#"import { print } from "std/io"
import { g } from "./xm"
val x: Int32 = 300
print(g(x))
"#, &[("xm.lin", r#"export val g = (m: Number) => m * 2
"#)]),
];

/// #508 holes: master's specialisation accepted a body that is ill-typed at that instantiation
/// (a `T` flowing into a concretely typed parameter or return) and printed a wrong value; this
/// branch rejects it at the instantiating call.
const HOLES: &[(&str, &str)] = &[
    ("cr1", "-"),
];

/// Tightenings: master's specialisation accepted the row, this branch rejects it, and the
/// equivalent concrete program is rejected too.
const TIGHTENINGS: &[(&str, &str)] = &[
    // An `Int64` instantiation joined with a literal flowing into an `Int32` slot (array element, record field): the
    // value cannot have come from the literal, so it is a real narrowing and the concrete program is rejected too;
    // master stored a truncated value.
    ("arr_arg", "Int64"),
    ("arr_ret", "Int64"),
    ("rec_arg", "Int64"),
    ("rec_ret", "Int64"),
    // A float joined with a literal flowing into an `Int32` slot (array element, record field): the concrete
    // program is rejected too; master stored the float's bits or a truncated value.
    ("arr_arg", "Float32"),
    ("arr_arg", "Float64"),
    ("arr_ret", "Float32"),
    ("arr_ret", "Float64"),
    ("rec_arg", "Float32"),
    ("rec_arg", "Float64"),
    ("rec_ret", "Float32"),
    ("rec_ret", "Float64"),
    // A `var` that starts as a literal sum is an `Int32` slot; at an unsigned 32/64-bit `n` the sum widens to `Int64`
    // and narrowing it back is an error in the concrete program too.
    // Declared `Int32` return over `Number`: the concrete program is rejected ("declared return type is Int32"); here
    // the instantiation fails in codegen instead of with a diagnostic (#861).
    ("if_lit_declI32", "Float32"),
    ("if_lit_declI32", "Float64"),
    ("if_lit_declI32", "Int64"),
    ("loop_lit", "UInt32"),
    ("loop_lit", "UInt64"),
    // `var acc = 0` is an `Int32` slot, and `acc + n` at a wider or float `n` is an implicit
    // narrowing into it: master printed a truncated sum (`410065408` at `Int64`, `-1` at `UInt32`,
    // `2` for `2.5`); the concrete program is rejected with "Expected type Int32".
    ("compound_0", "Float32"),
    ("compound_0", "Float64"),
    ("compound_0", "Int64"),
    ("compound_0", "UInt32"),
    ("compound_0", "UInt64"),
    // `var acc = 0` again, with `acc = if acc > 100 then acc else acc + n` in a `while` body: the
    // sum is a `Float64` / `Int64` into the `Int32` slot. Master printed `6` for `2.5 * 3` and
    // `410065408` at `Int64`; the concrete program is rejected with "Expected type Int32".
    ("loop_lit", "Float32"),
    ("loop_lit", "Float64"),
    ("loop_lit", "Int64"),
];

/// Fixes outside literal typing: master's specialisation printed a wrong value, this branch prints
/// the concrete program's (the int x Float32 arithmetic fix, a concretely declared return).
const FIXED_ROWS: &[(&str, &str)] = &[
    // An `Int32` record field compared with a `UInt32` was compared bit for bit in master's codegen, so
    // `-5 >= n` held; the two now compare by value, as in the concrete program.
    ("rec_closure", "UInt32"),
    ("rec_groupby", "UInt32"),
    ("rec_partition", "UInt32"),
    // An unsigned integer meeting a float literal converted as signed in master's codegen, so
    // `255 + 0.5` at `UInt8` printed `-0.5`; it now converts unsigned, as the concrete program does.
    // Likewise one returned where the other branch is a float.
    ("float_branch", "UInt8"),
    ("float_branch", "UInt32"),
    ("float_op", "UInt8"),
    ("float_op", "UInt32"),
    ("float_op_mul", "UInt8"),
    ("float_op_mul", "UInt32"),
    // An unsuffixed literal beside a `Number` operand takes the instantiated type, as in the concrete
    // program: `n + 1` at `UInt8` 255 wraps to 0, `1 - n` at `UInt8` 4 is 253. An integer literal in an
    // array with a float element is a float.
    ("lit_minus", "UInt32"),
    ("lit_minus", "UInt64"),
    ("lit_minus", "UInt8"),
    ("minmax", "Float32"),
    ("minmax", "Float64"),
    ("mul_lit_chain", "Int16"),
    ("mul_lit_chain", "Int8"),
    ("mul_lit_chain", "UInt32"),
    ("mul_lit_chain", "UInt8"),
    ("plus_lit", "Int16"),
    ("plus_lit", "Int8"),
    ("plus_lit", "UInt32"),
    ("plus_lit", "UInt8"),
    ("neg_op_declP", "Int16"),
    ("neg_op_declP", "Int8"),
];

/// Rows where the generic calls another specialisation of itself (`n - 1` at a `Float32` `n` is a
/// `Float64`), which no concrete program can, so the expected output is written here.
const SELF_SPECIALISATION_ROWS: &[(&str, &str, &str)] = &[("recur_lit", "Float32", "300 | 300 | 300")];

fn shape_template(def: &str, takes_array: bool) -> String {
    let mut src = String::from("import { print } from \"std/io\"\nimport { reduce, map } from \"std/iter\"\nimport { partition, groupBy, length } from \"std/array\"\n");
    // A bare `Number` return is not tied to a `Number` parameter (each `Number` is its own
    // variable, and the return is the body's type, spec §28), so the concrete equivalent of
    // `(n: Number): Number => …` at `UInt8` is `(n: UInt8) => …`, not `(n: UInt8): UInt8 => …`.
    src.push_str(&def.replace("): P =>", ")@RET@ =>").replace('P', "@P@"));
    src.push('\n');
    if takes_array {
        src.push_str("val xs: @T@[] = @ARR@\nprint(f(xs))\n");
    } else {
        for i in 0..3 {
            src.push_str(&format!("val v{i}: @T@ = @V{i}@\nprint(f(v{i}))\n"));
        }
    }
    src
}

fn instantiate(tpl: &str, param: &str, t: &str) -> String {
    let v = scalars(t);
    tpl.replace("@RET@", if param == "Number" { ": Number" } else { "" })
        .replace("@P@", param)
        .replace("@T@", t)
        .replace("@V0@", v[0])
        .replace("@V1@", v[1])
        .replace("@V2@", v[2])
        .replace("@ARR@", array(t))
}

struct Row {
    key: String,
    tpl: String,
    extra: Vec<(&'static str, String)>,
    ty: Option<&'static str>,
}

fn rows() -> Vec<Row> {
    let mut out = Vec::new();
    let mut add_tpl = |name: &str, tpl: String, extra: &[(&'static str, &str)]| {
        for t in TYPES {
            out.push(Row {
                key: format!("{name}/{t}"),
                tpl: tpl.clone(),
                extra: extra.iter().map(|(n, s)| (*n, s.to_string())).collect(),
                ty: Some(t),
            });
        }
    };
    for (name, def, arr) in SHAPES {
        add_tpl(name, shape_template(def, *arr), &[]);
    }
    for (name, tpl, extra) in TEMPLATES {
        add_tpl(name, tpl.to_string(), extra);
    }
    for (name, src, extra) in FIXED {
        out.push(Row {
            key: format!("{name}/-"),
            tpl: src.to_string(),
            extra: extra.iter().map(|(n, s)| (*n, s.to_string())).collect(),
            ty: None,
        });
    }
    out
}

/// Every `SAMPLE_STRIDE`th row. The stride is below the number of types and coprime to it, so the
/// sample has every shape and template and goes round the types.
const SAMPLE_STRIDE: usize = 7;

/// Sampled whole: a shape whose rows have failed where the others passed.
const SAMPLE_SHAPES: &[&str] = &["rec_arg"];

fn expected_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/generic_concrete_gate.expected")
}

fn encode(r: &Result<String, String>) -> String {
    match r {
        Ok(s) => format!("OK {s}"),
        Err(_) => "ERR".to_string(),
    }
}

#[test]
fn generic_number_bodies_match_master() {
    let only: Option<Vec<String>> =
        std::env::var("LIN_GATE_SHAPES").ok().map(|v| v.split(',').map(|s| s.trim().to_string()).collect());
    let record = std::env::var_os("LIN_GATE_RECORD").map(PathBuf::from);
    let sample = std::env::var_os("LIN_GATE_SAMPLE").is_some();
    let all = rows();
    let rows: Vec<&Row> = all
        .iter()
        .enumerate()
        .filter(|(i, r)| {
            let shape = r.key.split('/').next().unwrap_or_default();
            let chosen = only.as_ref().is_none_or(|o| o.iter().any(|x| x == shape));
            chosen && (!sample || i % SAMPLE_STRIDE == 0 || SAMPLE_SHAPES.contains(&shape))
        })
        .map(|(_, r)| r)
        .collect();
    let branch_lin = workspace_root().join("target/debug/lin");
    let expected: HashMap<String, String> = match record {
        Some(_) => HashMap::new(),
        None => fs::read_to_string(expected_path())
            .expect("generic_concrete_gate.expected")
            .lines()
            .filter_map(|l| l.split_once('\t').map(|(k, v)| (k.to_string(), v.to_string())))
            .collect(),
    };
    let verbose = std::env::var_os("LIN_GATE_VERBOSE").is_some();
    let next = AtomicUsize::new(0);
    // (key, generic, concrete)
    let results: Mutex<Vec<(String, Result<String, String>, Option<Result<String, String>>)>> = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).min(8);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(row) = rows.get(i) else { break };
                let ty = row.ty.unwrap_or("UInt8");
                let extra: Vec<(&str, String)> = row.extra.iter().map(|(n, s)| (*n, instantiate(s, "Number", ty))).collect();
                let lin = record.as_deref().unwrap_or(&branch_lin);
                let generic = build_and_run(lin, &instantiate(&row.tpl, "Number", ty), &extra);
                // A row that prints what master printed, or that both reject, passes without
                // the concrete program, so it is not built.
                let agrees = expected.get(&row.key).is_some_and(|m| match &generic {
                    Ok(g) => m.strip_prefix("OK ") == Some(g.as_str()) || (m == "OK" && g.is_empty()),
                    Err(_) => m == "ERR",
                });
                let concrete = match (row.ty, &record) {
                    (Some(t), None) if verbose || !agrees => {
                        let extra: Vec<(&str, String)> = row.extra.iter().map(|(n, s)| (*n, instantiate(s, t, t))).collect();
                        Some(build_and_run(&branch_lin, &instantiate(&row.tpl, t, t), &extra))
                    }
                    _ => None,
                };
                results.lock().unwrap().push((row.key.clone(), generic, concrete));
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by(|a, b| a.0.cmp(&b.0));
    if record.is_some() {
        // Merge into the existing file so a subset can be re-recorded.
        let mut map: std::collections::BTreeMap<String, String> = fs::read_to_string(expected_path())
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('\t').map(|(k, v)| (k.to_string(), v.to_string())))
            .collect();
        for (k, g, _) in &results {
            map.insert(k.clone(), encode(g));
        }
        let text: String = map.iter().map(|(k, v)| format!("{k}\t{v}\n")).collect();
        fs::write(expected_path(), text).unwrap();
        println!("recorded {} rows", results.len());
        return;
    }
    let listed = |tab: &[(&str, &str)], key: &str| {
        let (n, t) = key.split_once('/').unwrap();
        tab.iter().any(|(a, b)| *a == n && *b == t)
    };
    let mut failures = Vec::new();
    let mut passed = 0;
    for (key, generic, concrete) in &results {
        let Some(master) = expected.get(key) else {
            failures.push(format!("{key}: no recorded master output"));
            continue;
        };
        let concrete_ok = |g: &str| concrete.as_ref().is_some_and(|c| c.as_deref() == Ok(g));
        let own = SELF_SPECIALISATION_ROWS.iter().find(|(n, t, _)| key.split_once('/') == Some((*n, *t)));
        let ok = match (master.strip_prefix("OK "), master == "OK", generic) {
            (Some(m), _, Ok(g)) if m == g => true,
            (_, true, Ok(g)) if g.is_empty() => true,
            (Some(_), _, Ok(g)) | (None, true, Ok(g)) => listed(FIXED_ROWS, key) && concrete_ok(g),
            (Some(_), _, Err(_)) | (None, true, Err(_)) => {
                listed(HOLES, key) || (listed(TIGHTENINGS, key) && concrete.as_ref().is_some_and(|c| c.is_err()))
            }
            (None, false, Err(_)) => true,
            (None, false, Ok(g)) => concrete_ok(g),
        };
        // A listed row that now matches master is a stale entry: drop it from the table.
        let matches_master = generic.as_ref().is_ok_and(|g| master.strip_prefix("OK ") == Some(g.as_str()));
        let ok = ok && !(matches_master && (listed(HOLES, key) || listed(TIGHTENINGS, key) || listed(FIXED_ROWS, key)));
        let ok = own.map_or(ok, |(_, _, want)| generic.as_deref() == Ok(*want));
        let line = format!("{key}: branch={generic:?} master={master:?} concrete={concrete:?}");
        if verbose {
            println!("{} {line}", if ok { "ok  " } else { "FAIL" });
        }
        if ok {
            passed += 1;
        } else {
            failures.push(line);
        }
    }
    println!("generic gate: {passed}/{} rows pass", results.len());
    assert!(failures.is_empty(), "{} of {} rows fail:\n{}", failures.len(), results.len(), failures.join("\n"));
}
