use super::*;

// `T.fromJson(readJson(path))` parsed in one pass (`json_source_fuse`), string `match` without a
// box, and the compiled-pattern caches of `std/regex` and `std/jq`.

const TYPES: &str = r#"
type P = { "id": Int32, "name": String, "score": Float64, "tags": String[], "nums": Int32[], "at": { "x": Int32, "y": Float64 }, "note": String | Null }
type C = { "host": String, "port": UInt16 }
type O = { "a": Int32 | Null, "b": { "x": Int32, "y": Int32 } | Null }
type U = { "v": Int32 | String, "m": { String: Int32 }, "t": [Int32, String], "j": AnyVal }
type Tree = { "v": Int32, "kids": Tree[] }
"#;

/// `(target type, document)`; `None` is a missing file.
fn documents() -> Vec<(&'static str, Option<String>)> {
    let p = |fields: &str| Some(format!("[{{{fields}}}]"));
    let good = r#""id":1,"name":"a","score":2,"tags":["x"],"nums":[1,2],"at":{"x":1,"y":2.5}"#;
    let nested = format!("{}{}", "[".repeat(200), "]".repeat(200));
    let mut docs: Vec<(&str, Option<String>)> = [
        p(good),
        p(&format!("{good},\"note\":\"n\",\"extra\":{{\"k\":[1,2]}}")),
        p(&format!("{good},\"note\":null")),
        p(&good.replace("\"id\":1", "\"id\":1.0").replace("[1,2]", "[1.0,2]")),
        p(&good.replace("[1,2]", "[1.5]")),
        p(&good.replace("\"id\":1", "\"id\":3000000000")),
        p(&good.replace("\"score\":2", "\"score\":18446744073709551615")),
        p(&good.replace("\"name\":\"a\"", "\"name\":2")),
        p(&good.replace("\"name\":\"a\"", "\"name\":null")),
        p(&good.replace("\"name\":\"a\",", "")),
        p(&good.replace("[\"x\"]", "[1]")),
        p(&good.replace(",\"y\":2.5", "")),
        p(&format!("\"id\":\"z\",{good}")),
        p(&format!("{good},\"id\":\"z\"")),
        p(&format!("{good},\"id\":7,\"name\":\"b\"")),
        p(&format!("{good},\"u\":1e400")),
        p(&format!("{good},\"u\":\"\\ud800\"")),
        p(&format!("{good},\"u\":{nested}")),
        p(&good.replace("\"a\"", "\"\\u00e9\\n\\ud83d\\ude00\"")),
        Some(format!("[{{\"id\":\"z\"}},{{{good}}},]")),
        Some("[{\"id\":\"z\"}] trailing".into()),
        Some("[{\"id\":1".into()),
        Some("[null]".into()),
        Some("null".into()),
        Some("{}".into()),
        Some("[]".into()),
        Some("\u{feff}[]".into()),
        Some(r#"{"type":"error","message":"m"}"#.into()),
        None,
    ]
    .into_iter()
    .map(|d| ("P[]", d))
    .collect();
    for d in [
        r#"{"host":"h","port":80}"#,
        r#"{"host":"h","port":80,"type":"error","message":"m"}"#,
        r#"{"type":"error","message":"m","host":"h","port":1}"#,
        r#"{"host":"h","port":-1}"#,
        r#"{"host":"h"}"#,
        "[]",
        "",
    ] {
        docs.push(("C", Some(d.into())));
    }
    for d in [r#"{}"#, r#"{"a":1,"b":{"x":1,"y":2}}"#, r#"{"a":"no"}"#, r#"{"b":{"x":"no","y":1}}"#] {
        docs.push(("O", Some(d.into())));
    }
    for d in [
        r#"{"v":"s","m":{"a":1},"t":[2,"b"],"j":{"z":[1,{"q":1}]}}"#,
        r#"{"v":1,"m":{},"t":[1,"a"],"j":null}"#,
        r#"{"v":1,"m":{"a":"x"},"t":[1,"a"],"j":1}"#,
        r#"{"v":1,"m":{},"t":[1],"j":1}"#,
    ] {
        docs.push(("U", Some(d.into())));
    }
    for d in [r#"[{"v":1,"kids":[{"v":2,"kids":[]}]}]"#, r#"[{"v":1,"kids":[{"v":"2","kids":[]}]}]"#] {
        docs.push(("Tree[]", Some(d.into())));
    }
    for (t, d) in [
        ("Int32[]", "[1,2,3]"),
        ("Int32[]", "[1.5]"),
        ("Int32[]", "[1,\"2\"]"),
        ("Float64[]", "[1,2.5,-0.0]"),
        ("Int64[]", "[9223372036854775807]"),
        ("Int64[]", "[9223372036854775808]"),
        ("UInt8[]", "[256]"),
        ("String[][]", "[[\"a\"],[]]"),
        ("String[][]", "[[\"a\",1]]"),
    ] {
        docs.push((t, Some(d.into())));
    }
    docs
}

fn decode_program(dir: &Path) -> String {
    let mut src = String::from(
        "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\nimport { readJson } from \"std/fs\"\nimport { fromJson, toJson } from \"std/json\"\n",
    );
    src.push_str(TYPES);
    let mut targets: Vec<&str> = Vec::new();
    let mut calls = String::new();
    for (i, (target, doc)) in documents().into_iter().enumerate() {
        let path = dir.join(format!("{i}.json"));
        if let Some(doc) = doc {
            fs::write(&path, doc).unwrap();
        }
        let f = targets.iter().position(|t| *t == target).unwrap_or_else(|| {
            targets.push(target);
            let f = targets.len() - 1;
            src.push_str(&format!(
                "val f{f} = (path: String): Null =>\n  val r = {target}.fromJson(readJson(path))\n  print(\"${{toString(r)}} ${{toJson(r)}}\")\n\n"
            ));
            f
        });
        calls.push_str(&format!("f{f}(\"{}\")\n", path.display()));
    }
    src + &calls
}

/// Build and run `source` with the given compiler environment.
fn run_built(source: &str, env: &[(&str, &str)]) -> String {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src = ws.join(format!("target/lin_decode_{id}.lin"));
    let bin = ws.join(format!("target/lin_decode_{id}"));
    fs::write(&src, source).unwrap();
    let compile = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .envs(env.iter().copied())
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    let _ = fs::remove_file(&src);
    assert!(compile.status.success(), "compile failed: {}", String::from_utf8_lossy(&compile.stderr));
    let out = Command::new(&bin).output().unwrap();
    let _ = fs::remove_file(&bin);
    assert!(out.status.success(), "run failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn scratch_dir(tag: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = workspace_root().join(format!("target/lin_decode_{tag}_{id}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn test_one_pass_decode_matches_two_step() {
    let dir = scratch_dir("same");
    let src = decode_program(&dir);
    let fused = run_built(&src, &[]);
    let two_step = run_built(&src, &[("LIN_NO_JSON_SOURCE_FUSE", "1")]);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(fused.lines().count(), two_step.lines().count());
    for (i, (a, b)) in fused.lines().zip(two_step.lines()).enumerate() {
        assert_eq!(a, b, "line {i}");
    }
}

#[test]
fn test_one_pass_decode_frees_what_it_builds() {
    let dir = scratch_dir("leak");
    let src = decode_program(&dir);
    let loop_over = |n: u32| {
        let (defs, calls): (Vec<&str>, Vec<&str>) = src.lines().partition(|l| !l.starts_with("f") || !l.contains("(\""));
        let body: String = calls.iter().map(|c| format!("  {c}\n")).collect();
        format!(
            "import {{ range, for }} from \"std/iter\"\n{}\nval all = (): Null =>\n{body}\nrange(0, {n}).for(i => all())\n",
            defs.join("\n")
        )
    };
    assert_no_per_call_leak(loop_over, "one_pass_decode");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_read_then_decode_is_one_pass() {
    let ir = build_ir(
        r#"
import { print } from "std/io"
import { toString } from "std/string"
import { readJson, writeFile } from "std/fs"
import { fromJson } from "std/json"

type C = { "port": Int32 }

val direct = (p: String) => C.fromJson(readJson(p))

val bound = (p: String) =>
  val raw = readJson(p)
  return C.fromJson(raw)

val used = (p: String) =>
  val raw = readJson(p)
  print(toString(raw))
  return C.fromJson(raw)

val between = (p: String) =>
  val raw = readJson(p)
  writeFile(p, "{}")
  return C.fromJson(raw)

print(toString([direct("a"), bound("a"), used("a"), between("a")]))
"#,
    );
    for name in ["direct", "bound"] {
        assert!(ir_function(&ir, name).contains("@lin_read_json_typed("), "{name} should parse once");
    }
    for name in ["used", "between"] {
        assert!(!ir_function(&ir, name).contains("@lin_read_json_typed("), "{name} keeps the tree");
    }
}

#[test]
fn test_mocked_read_json_is_still_called() {
    let fixture = write_test_fixture(
        r#"import { expect, toBe, test, suite, run } from "std/test"
import { readJson } from "std/fs"
import { fromJson } from "std/json"
import { toString } from "std/string"

type C = { "port": Int32 }

replace readJson = (path: String): AnyVal | Error =>
  val value: AnyVal = { "port": 7 }
  return value

val s = suite("mock", [
  test("the mock is read", () => [expect(toString(C.fromJson(readJson("no-such-file")))).toBe("{\"port\": 7}")])
])

run(s)
"#,
    );
    let (ok, lines) = run_test_json(&fixture, &[]);
    let _ = fs::remove_file(&fixture);
    assert!(ok, "{lines:?}");
}

const STRING_MATCH: &str = r#"
import { print } from "std/io"
import { toString, split, trim } from "std/string"
import { range, for } from "std/iter"

val code = (k: String): Int32 =>
  match k
    is "add" => 1
    is "sub" => 2
    is "" => 3
    is "é" => 4
    is s when s == "guarded" => 5
    else => 0

val echo = (k: String): String =>
  match k.trim()
    is "a" => "first"
    is other => other

val reassigned = (n: Int32): String =>
  var k = "value ${n}"
  return match k
    is s when n > 0 =>
      k = "changed ${n}"
      "${s} then ${k}"
    else => k

val words = "add,sub,,é,guarded,other".split(",")
var total = 0
range(0, N).for(i =>
  words.for(w => total = total + code(w) + code("${w}"))
  total = total + (if echo(" a ") == "first" then 1 else 0) + (if echo(" zz${i} ") == "zz${i}" then 1 else 0)
  if reassigned(1) == "value 1 then changed 1" then total = total + 1 else null
)
print(toString(total))
"#;

#[test]
fn test_string_match_on_literals() {
    assert_eq!(run(&STRING_MATCH.replace('N', "10")), vec!["330"]);
    assert_no_per_call_leak(|n| STRING_MATCH.replace('N', &n.to_string()), "string_match");
    let ir = build_ir(&STRING_MATCH.replace('N', "10"));
    assert!(!ir_function(&ir, "code").contains("@lin_box_str("), "a String scrutinee is not boxed");
}

#[test]
fn test_compiled_patterns_are_reused_and_evicted() {
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
import { matches, compile } from "std/regex"
import { jqFirst } from "std/jq"

var hits = 0
var errors = 0
range(0, 3).for(round =>
  range(0, 100).for(i =>
    if matches("^a${i}$", "a${i}") == true then hits = hits + 1
    if jqFirst({ "v": i }, ".v + ${i}") == i + i then hits = hits + 1
  )
  if compile("(") is Error then errors = errors + 1
  if jqFirst(1, "(") is Error then errors = errors + 1
)
print("${toString(hits)} ${toString(errors)}")
"#);
    assert_eq!(out, vec!["600 6"]);
}
