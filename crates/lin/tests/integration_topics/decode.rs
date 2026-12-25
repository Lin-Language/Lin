use super::*;

// `T.fromJson(readJson(path))` parsed in one pass (`json_source_fuse`), string `match` without a
// box, and the compiled-pattern caches of `std/regex` and `std/jq`.

const TYPES: &str = r#"
type P = { "id": Int32, "name": String, "score": Float64, "tags": String[], "nums": Int32[], "at": { "x": Int32, "y": Float64 }, "note": String | Null }
type C = { "host": String, "port": UInt16 }
type O = { "a": Int32 | Null, "b": { "x": Int32, "y": Int32 } | Null }
type U = { "v": Int32 | String, "m": { String: Int32 }, "t": [Int32, String], "j": AnyVal }
type Tree = { "v": Int32, "kids": Tree[] }
type Int8s = { "one": Int8, "all": Int8[], "by": { String: Int8 } }
type UInt8s = { "one": UInt8, "all": UInt8[], "by": { String: UInt8 } }
type Int16s = { "one": Int16, "all": Int16[], "by": { String: Int16 } }
type UInt16s = { "one": UInt16, "all": UInt16[], "by": { String: UInt16 } }
type Int32s = { "one": Int32, "all": Int32[], "by": { String: Int32 } }
type UInt32s = { "one": UInt32, "all": UInt32[], "by": { String: UInt32 } }
type Int64s = { "one": Int64, "all": Int64[], "by": { String: Int64 } }
type UInt64s = { "one": UInt64, "all": UInt64[], "by": { String: UInt64 } }
type Float32s = { "one": Float32, "all": Float32[], "by": { String: Float32 } }
type Float64s = { "one": Float64, "all": Float64[], "by": { String: Float64 } }
type Booleans = { "one": Boolean, "all": Boolean[], "by": { String: Boolean } }
type E = { "type": String, "host": String | Null }
type V = { "ver": 1, "tag": "a" | "b", "kind": "k" }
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
    // Each scalar target at the ends of its range, and past them.
    for (t, fits, past) in [
        ("Int8", "[-128,127,0,-0]", vec!["128", "-129", "1.0", "1e1"]),
        ("UInt8", "[0,255]", vec!["256", "-1", "-0.0"]),
        ("Int16", "[-32768,32767]", vec!["32768", "-32769"]),
        ("UInt16", "[65535]", vec!["65536", "-1"]),
        ("Int32", "[-2147483648,2147483647]", vec!["2147483648", "-2147483649", "1e3", "true", "null"]),
        ("UInt32", "[4294967295]", vec!["4294967296", "-1"]),
        ("Int64", "[-9223372036854775808,9223372036854775807]", vec!["9223372036854775808", "1e19", "-9223372036854775809"]),
        ("UInt64", "[0,9223372036854775807,9223372036854775808,18446744073709549568]", vec!["18446744073709551616", "-1"]),
        ("Float32", "[1,-0,-0.0,0.1,1e39,1e-50,16777217]", vec!["\"1\"", "null"]),
        ("Float64", "[1,-0,-0.0,0.1,1e308,9007199254740993,18446744073709551615]", vec!["true", "[]"]),
        ("Boolean", "[true,false]", vec!["0"]),
    ] {
        let (list, record) = match t {
            "Int8" => ("Int8[]", "Int8s"),
            "UInt8" => ("UInt8[]", "UInt8s"),
            "Int16" => ("Int16[]", "Int16s"),
            "UInt16" => ("UInt16[]", "UInt16s"),
            "Int32" => ("Int32[]", "Int32s"),
            "UInt32" => ("UInt32[]", "UInt32s"),
            "Int64" => ("Int64[]", "Int64s"),
            "UInt64" => ("UInt64[]", "UInt64s"),
            "Float32" => ("Float32[]", "Float32s"),
            "Float64" => ("Float64[]", "Float64s"),
            _ => ("Boolean[]", "Booleans"),
        };
        let values: Vec<&str> = fits.trim_matches(['[', ']']).split(',').collect();
        docs.push((list, Some(fits.into())));
        for v in &values {
            docs.push((record, Some(format!("{{\"one\":{v},\"all\":[{v}],\"by\":{{\"k\":{v}}}}}"))));
        }
        let many = values[0].to_string() + &format!(",{}", values[0]).repeat(300);
        docs.push((list, Some(format!("[{many}]"))));
        for v in past {
            docs.push((list, Some(format!("[{many},{v}]"))));
            docs.push((record, Some(format!("{{\"one\":{v},\"all\":[],\"by\":{{}}}}"))));
            docs.push((record, Some(format!("{{\"one\":{},\"all\":[],\"by\":{{\"k\":{v}}}}}", values[0]))));
        }
    }
    for d in [r#"{"type":"error","message":"m"}"#, r#"{"type":"x","host":"h"}"#, r#"{"type":"error","message":1}"#, "{\"type\":"] {
        docs.push(("E", Some(d.into())));
    }
    docs.push(("E", None));
    for d in [r#"{"ver":1,"tag":"a","kind":"k"}"#, r#"{"ver":2,"tag":"a","kind":"k"}"#, r#"{"ver":1.0,"tag":"a","kind":"k"}"#, r#"{"ver":1,"tag":"c","kind":"k"}"#] {
        docs.push(("V[]", Some(format!("[{d}]"))));
        docs.push(("V", Some(d.into())));
    }
    let sh = r#"{"kind":"t","body":"b","at":{"x":1,"y":2}}"#;
    let m = |sh: &str, last: &str| {
        format!(
            r#"{{"sh":{sh},"shs":[{sh},{{"w":1,"h":2,"kind":"r"}}],"counts":{{"b":1,"a":2,"b":3}},"fs":{{"z":1}},"recs":{{"q":{{"x":1,"y":2}}}},"nest":{{"o":{{"n":null}}}},"rs":"s","al":[1],"lm":{{"k":1}},"oe":{{"type":"t","message":"m"}},"two":{{"x":"s"}}{last}}}"#
        )
    };
    for d in [
        m(sh, ""),
        m(sh, r#","byKey":{"k":{"kind":"c","r":1}},"osh":null"#),
        m(sh, r#","byKey":{"k":{"kind":"c","r":"no"}}"#),
        m(sh, r#","al":{"x":1,"y":"no"}"#),
        m(&sh.replace("\"y\":2", "\"y\":\"no\""), ""),
        m(&sh.replace("\"t\"", "\"z\""), ""),
    ] {
        docs.push(("M", Some(d)));
    }
    for (t, d) in [
        ("Sh[]", r#"[{"kind":"c","r":1},{"r":2,"kind":"c","extra":[{}]}]"#),
        ("Sh", r#"{"kind":"r","w":1,"h":"x"}"#),
        ("Counts", r#"{"b":1,"a":2}"#),
        ("Counts", r#"{"b":1,"a":"x"}"#),
        ("Counts", r#"{"type":"error","message":"m"}"#),
        ("ByName", r#"{"n":{"kind":"c","r":1}}"#),
        ("Either", "[1,2]"),
        ("Either", r#"{"x":1,"y":2}"#),
        ("Either", "\"s\""),
        ("Loaded", r#"{"type":"error","message":"m"}"#),
    ] {
        docs.push((t, Some(d.into())));
    }
    docs
}

/// A shape to generate documents for.
enum Shape {
    Int,
    Float,
    Bool,
    Str,
    Lit(&'static [&'static str]),
    Nullable(&'static Shape),
    List(&'static Shape),
    Map(&'static Shape),
    Record(&'static [(&'static str, Shape)]),
    Either(&'static Shape, &'static Shape),
    Pair(&'static Shape, &'static Shape),
    Any,
    /// One of several shapes, as a sum type or a union holds them.
    OneOf(&'static [Shape]),
    /// A map whose keys come unsorted and sometimes repeated.
    Keyed(&'static Shape),
}

const AT: Shape = Shape::Record(&[("x", Shape::Int), ("y", Shape::Float)]);
const P: Shape = Shape::Record(&[
    ("id", Shape::Int),
    ("name", Shape::Str),
    ("score", Shape::Float),
    ("tags", Shape::List(&Shape::Str)),
    ("nums", Shape::List(&Shape::Int)),
    ("at", AT),
    ("note", Shape::Nullable(&Shape::Str)),
]);
const U: Shape = Shape::Record(&[
    ("v", Shape::Either(&Shape::Int, &Shape::Str)),
    ("m", Shape::Map(&Shape::Int)),
    ("t", Shape::Pair(&Shape::Int, &Shape::Str)),
    ("j", Shape::Any),
]);
const SH: Shape = Shape::OneOf(&[
    Shape::Record(&[("kind", Shape::Lit(&["\"c\""])), ("r", Shape::Float)]),
    Shape::Record(&[("kind", Shape::Lit(&["\"r\""])), ("w", Shape::Int), ("h", Shape::Int)]),
    Shape::Record(&[("kind", Shape::Lit(&["\"t\""])), ("body", Shape::Str), ("at", Shape::Nullable(&AT))]),
]);
const M: Shape = Shape::Record(&[
    ("sh", SH),
    ("shs", Shape::List(&SH)),
    ("osh", Shape::Nullable(&SH)),
    ("counts", Shape::Keyed(&Shape::Int)),
    ("fs", Shape::Keyed(&Shape::Float)),
    ("recs", Shape::Keyed(&AT)),
    ("nest", Shape::Keyed(&Shape::Keyed(&Shape::Nullable(&Shape::Int)))),
    ("byKey", Shape::Nullable(&Shape::Keyed(&SH))),
    ("rs", Shape::OneOf(&[AT, Shape::Str])),
    ("al", Shape::OneOf(&[AT, Shape::List(&Shape::Int)])),
    ("lm", Shape::OneOf(&[Shape::List(&AT), Shape::Keyed(&Shape::Float)])),
    ("oe", Shape::OneOf(&[AT, Shape::Record(&[("type", Shape::Str), ("message", Shape::Str)])])),
    ("two", Shape::OneOf(&[AT, Shape::Record(&[("x", Shape::Str)])])),
]);
const M_TYPE: &str = r#"
type Sh = { "kind": "c", "r": Float64 } | { "kind": "r", "w": Int32, "h": Int32 } | { "kind": "t", "body": String, "at": At | Null }
type M = { "sh": Sh, "shs": Sh[], "osh": Sh | Null, "counts": { String: Int32 }, "fs": { String: Float64 }, "recs": { String: At }, "nest": { String: { String: Int32 | Null } }, "byKey": { String: Sh } | Null, "rs": At | String, "al": At | Int32[], "lm": At[] | { String: Float64 }, "oe": At | Error, "two": At | { "x": String } }
type Counts = { String: Int32 }
type ByName = { String: Sh }
type Either = At | Int32[]
type Loaded = At | Error
"#;

const WIDE: Shape = Shape::Record(&[
    ("b", Shape::Bool),
    ("f", Shape::List(&Shape::Float)),
    ("os", Shape::Nullable(&AT)),
    ("ls", Shape::List(&Shape::List(&AT))),
    ("opt", Shape::List(&Shape::Nullable(&AT))),
    ("kind", Shape::Lit(&["\"a\"", "\"b\""])),
    ("ver", Shape::Lit(&["1"])),
    ("type", Shape::Nullable(&Shape::Str)),
]);
const WIDE_TYPE: &str = r#"
type At = { "x": Int32, "y": Float64 }
type W = { "b": Boolean, "f": Float64[], "os": At | Null, "ls": At[][], "opt": (At | Null)[], "kind": "a" | "b", "ver": 1, "type": String | Null }
"#;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.below(of.len() as u64) as usize]
    }

    /// A value of the wrong or an awkward kind.
    fn junk(&mut self) -> &'static str {
        self.pick(&[
            "null", "true", "0", "-1", "1.0", "1.5", "2", "3000000000", "9223372036854775808", "1e400", "\"\"",
            "\"a\"", "\"error\"", "[]", "[1]", "{}", "{\"x\":1,\"y\":2}", "\"\\ud800\"",
        ])
    }

    /// A document of `shape`; `damage` in a thousand of its parts are replaced, lost or repeated.
    fn document(&mut self, shape: &Shape, damage: u64) -> String {
        if self.below(1000) < damage {
            return self.junk().to_string();
        }
        match shape {
            Shape::Int => self.pick(&["0", "7", "-3", "2147483647", "4.0"]).to_string(),
            Shape::Float => self.pick(&["0", "2.5", "-0.0", "1e9", "18446744073709551615"]).to_string(),
            Shape::Bool => self.pick(&["true", "false"]).to_string(),
            Shape::Str => self.pick(&["\"s\"", "\"\"", "\"\\u00e9\\n\"", "\"error\""]).to_string(),
            Shape::Lit(of) => self.pick(of).to_string(),
            Shape::Nullable(of) if self.below(3) > 0 => self.document(of, damage),
            Shape::Nullable(_) => "null".to_string(),
            Shape::List(of) => {
                let parts: Vec<String> = (0..self.below(4)).map(|_| self.document(of, damage)).collect();
                format!("[{}]", parts.join(","))
            }
            Shape::Map(of) => {
                let parts: Vec<String> =
                    (0..self.below(3)).map(|i| format!("\"k{i}\":{}", self.document(of, damage))).collect();
                format!("{{{}}}", parts.join(","))
            }
            Shape::Record(fields) => {
                let mut parts = Vec::new();
                for (name, field) in fields.iter() {
                    let lost = self.below(1000) < damage;
                    let value = self.document(field, damage);
                    if !lost {
                        parts.push(format!("\"{name}\":{value}"));
                    }
                    if self.below(1000) < damage {
                        let again = self.document(field, damage);
                        parts.push(format!("\"{name}\":{again}"));
                    }
                }
                if self.below(8) == 0 {
                    let extra = self.pick(&["extra", "type", "message"]);
                    let value = self.junk();
                    let at = self.below(parts.len() as u64 + 1) as usize;
                    parts.insert(at, format!("\"{extra}\":{value}"));
                }
                if !parts.is_empty() && self.below(4) == 0 {
                    let at = self.below(parts.len() as u64) as usize;
                    parts.rotate_left(at);
                }
                format!("{{{}}}", parts.join(","))
            }
            Shape::Either(a, b) => {
                let of = if self.below(2) == 0 { a } else { b };
                self.document(of, damage)
            }
            Shape::Pair(a, b) => format!("[{},{}]", self.document(a, damage), self.document(b, damage)),
            Shape::Any => self.junk().to_string(),
            Shape::OneOf(of) => {
                let at = self.below(of.len() as u64) as usize;
                self.document(&of[at], damage)
            }
            Shape::Keyed(of) => {
                let parts: Vec<String> = (0..self.below(4))
                    .map(|_| {
                        let key = self.pick(&["b", "a", "k10", "k2", "\\u00e9", "type", "message"]);
                        format!("\"{key}\":{}", self.document(of, damage))
                    })
                    .collect();
                format!("{{{}}}", parts.join(","))
            }
        }
    }

    /// Break the text itself, now and then.
    fn mangle(&mut self, text: String) -> String {
        if self.below(10) > 0 {
            return text;
        }
        let mut at = self.below(text.len() as u64 + 1) as usize;
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        match self.below(3) {
            0 => text[..at].to_string(),
            1 => format!("{}{}{}", &text[..at], self.pick(&[",", "]", "}", "\"", "x", " "]), &text[at..]),
            _ => format!("{text} {}", self.junk()),
        }
    }
}

#[test]
fn test_one_pass_decode_matches_two_step_on_generated_documents() {
    const PER_TARGET: usize = 500;
    let dir = scratch_dir("generated");
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let targets: [(&str, &Shape); 12] = [
        ("P[]", &P),
        ("U", &U),
        ("W", &WIDE),
        ("W[]", &WIDE),
        ("M", &M),
        ("M[]", &M),
        ("Sh", &SH),
        ("Sh[]", &SH),
        ("Counts", &Shape::Keyed(&Shape::Int)),
        ("ByName", &Shape::Keyed(&SH)),
        ("Either", &Shape::OneOf(&[AT, Shape::List(&Shape::Int)])),
        ("Loaded", &Shape::OneOf(&[AT, Shape::Record(&[("type", Shape::Str), ("message", Shape::Str)])])),
    ];
    let mut src = String::from(
        "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\nimport { range, for } from \"std/iter\"\nimport { readJson } from \"std/fs\"\nimport { fromJson, toJson } from \"std/json\"\n",
    );
    src.push_str(TYPES);
    src.push_str(WIDE_TYPE);
    src.push_str(M_TYPE);
    for (t, (target, shape)) in targets.iter().enumerate() {
        for i in 0..PER_TARGET {
            let damage = [0, 5, 30, 100][i % 4];
            let document = if target.ends_with("[]") {
                let parts: Vec<String> = (0..rng.below(3) + 1).map(|_| rng.document(shape, damage)).collect();
                format!("[{}]", parts.join(","))
            } else {
                rng.document(shape, damage)
            };
            fs::write(dir.join(format!("{t}_{i}.json")), rng.mangle(document)).unwrap();
        }
        src.push_str(&format!(
            "range(0, {PER_TARGET}).for(i =>\n  val r = {target}.fromJson(readJson(\"{}/{t}_${{i}}.json\"))\n  print(\"${{toString(r)}} ${{toJson(r)}}\")\n)\n",
            dir.display()
        ));
    }
    let fused = run_built(&src, &[]);
    let two_step = run_built(&src, &[("LIN_NO_JSON_SOURCE_FUSE", "1")]);
    for (i, (a, b)) in fused.lines().zip(two_step.lines()).enumerate() {
        assert_eq!(a, b, "{}/{}_{}.json", dir.display(), i / PER_TARGET, i % PER_TARGET);
    }
    assert_eq!(fused, two_step);
    let decoded = fused.lines().filter(|l| !l.contains("\"type\":\"error\"")).count();
    assert!(decoded > 300 && fused.lines().count() - decoded > 300, "{decoded} documents decoded");
    let _ = fs::remove_dir_all(&dir);
}

fn decode_program(dir: &Path) -> String {
    let mut src = String::from(
        "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\nimport { readJson } from \"std/fs\"\nimport { fromJson, toJson } from \"std/json\"\n",
    );
    src.push_str(TYPES);
    src.push_str(WIDE_TYPE);
    src.push_str(M_TYPE);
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

#[test]
fn test_an_invalid_pattern_fails_the_same_way_every_time() {
    let program = |n: u32| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ range, for }} from "std/iter"
import {{ matches }} from "std/regex"
import {{ jqFirst }} from "std/jq"

val first = "${{toString(matches("(", "a"))}} ${{toString(jqFirst(1, "("))}}"
var same = 0
range(0, {n}).for(i =>
  if "${{toString(matches("(", "a"))}} ${{toString(jqFirst(1, "("))}}" == first then same = same + 1
  if matches("^${{i}}$", "${{i}}") == true then same = same + 1
)
print(toString(same))
"#
        )
    };
    assert_eq!(run(&program(100)), vec!["200"]);
    assert_no_per_call_leak(program, "pattern_cache");
}

/// Each thread has its own cache, dropped with it (the leak check runs under `LIN_SANITIZE=address`).
const PATTERNS_ON_THREADS: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, for, filter, reduce, map } from "std/iter"
import { length } from "std/array"
import { async, await, parallel } from "std/async"
import { matches } from "std/regex"
import { jqFirst } from "std/jq"

val work = (): Int32 =>
  var hits = 0
  range(0, 40).for(i =>
    if matches("^a${i}$", "a${i}") == true then hits = hits + 1
    if jqFirst({ "v": i }, ".v + ${i}") == i + i then hits = hits + 1
    if matches("^a${i}$", "b") == false then hits = hits + 1
  )
  return hits

var total = 0
range(0, 8).for(round =>
  parallel([work, work, work, work]).for(r =>
    total = total + (if r is Int32 then r else 0)
  )
)
print(toString(total))
"#;

#[test]
fn test_compiled_patterns_on_worker_threads() {
    assert_eq!(run(PATTERNS_ON_THREADS), vec!["3840"]);
}

/// Record keys are written as they stand unless they hold a quote, a backslash or a control byte,
/// wherever the record is held.
#[test]
fn test_to_json_of_record_keys_that_need_escaping() {
    let source = r#"
import { print } from "std/io"
import { toJson, fromJson } from "std/json"

type K = { "plain": Int32, "a\"b": Int32, "c\\d": Int32, "e\nf": Int32, "é€": String, "": Boolean, "note": String | Null }

val k: K = { "plain": 1, "a\"b": 2, "c\\d": 3, "e\nf": 4, "é€": "a text of more than sixteen bytes, \"quoted\"\n", "": true, "note": null }
val list: K[] = [k]
print(toJson(k))
print(toJson(list))
print(toJson({ "outer\t": k }))
val back = K.fromJson(k)
if back is K then print(toJson(back))
"#;
    let one = r#"{"plain":1,"a\"b":2,"c\\d":3,"e\nf":4,"é€":"a text of more than sixteen bytes, \"quoted\"\n","":true,"note":null}"#;
    assert_eq!(run(source), vec![one.to_string(), format!("[{one}]"), format!("{{\"outer\\t\":{one}}}"), one.to_string()]);
}

/// `T.fromJson(parseBody(req))` parses the body straight into `T`, with the values and the errors the
/// two steps give.
#[test]
fn test_from_json_of_a_parsed_body() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { parseBody } from "std/http"
import { fromJson } from "std/json"
import { for } from "std/iter"

type User = { "id": Int32, "tags": String[] }
type Either = { "v": Int32 | String }

val user = (req: { "body": String, "method": String }): Null =>
  val u = User.fromJson(parseBody(req))
  print(toString(u))

val either = (req: { "body": String }): Null =>
  val parsed = parseBody(req)
  val e = Either.fromJson(parsed)
  print(toString(e))

val bodies = [
  "{\"id\": 1, \"tags\": [\"a\"], \"extra\": true}",
  "{\"id\": 1, \"id\": 2, \"tags\": []}",
  "{\"id\": \"one\", \"tags\": []}",
  "{\"tags\": []}",
  "{\"id\": 1, \"tags\": [1]}",
  "{\"id\": 1, \"tags\": []} x",
  "{\"id\": ",
  "{\"type\": \"error\", \"message\": \"m\"}",
  "null",
  ""
]
bodies.for(b => user({ "body": b, "method": "POST" }))
either({ "body": "{\"v\": 1}" })
either({ "body": "{\"v\": \"1\"}" })
either({ "body": "{\"v\": 1.5}" })
either({ "body": "[" })
"#);
    let expected = [
        r#"{"id": 1, "tags": ["a"]}"#,
        r#"{"id": 2, "tags": []}"#,
        r#"{"type": "error", "message": "expected an integer at $.id", "path": "$.id"}"#,
        r#"{"type": "error", "message": "missing required field "id" at $", "path": "$"}"#,
        r#"{"type": "error", "message": "expected String at $.tags[0]", "path": "$.tags[0]"}"#,
        r#"{"type": "error", "message": "trailing characters at line 1 column 23"}"#,
        r#"{"type": "error", "message": "EOF while parsing a value at line 1 column 7"}"#,
        r#"{"type": "error", "message": "m"}"#,
        r#"{"type": "error", "message": "expected an object at $", "path": "$"}"#,
        r#"{"type": "error", "message": "EOF while parsing a value at line 1 column 0"}"#,
        r#"{"v": 1}"#,
        r#"{"v": "1"}"#,
        r#"{"type": "error", "message": "value at $.v matched none of the expected variants", "path": "$.v"}"#,
        r#"{"type": "error", "message": "EOF while parsing a list at line 1 column 1"}"#,
    ];
    assert_eq!(output, expected);
}

/// A body parsed straight into a type (`lin_parse_json_typed`) lists a map's keys in the order of the text, a record's in its type's.
#[test]
fn test_one_pass_parse_of_a_body_keeps_document_order() {
    let src = r##"import { print } from "std/io"
import { fromJson, toJson } from "std/json"
import { parseBody } from "std/http"
type Counts = { String: Int32 }
type Row = { "b": Int32, "a": Int32 }
val counts = (text: String) =>
  val c = Counts.fromJson(parseBody({ "body": text }))
  if c is Error then return print("error")
  print(toJson(c))
val rows = (text: String) =>
  val r = Row[].fromJson(parseBody({ "body": text }))
  if r is Error then return print("error")
  print(toJson(r))
counts("{\"zoe\":1,\"10\":2,\"adam\":3,\"2\":4,\"zoe\":9}")
rows("[{\"a\":1,\"b\":2},{\"b\":3,\"a\":4}]")
"##;
    let fused = run_built(src, &[]);
    assert_eq!(fused, "{\"zoe\":9,\"10\":2,\"adam\":3,\"2\":4}\n[{\"b\":2,\"a\":1},{\"b\":3,\"a\":4}]\n");
    assert_eq!(fused, run_built(src, &[("LIN_NO_JSON_SOURCE_FUSE", "1")]));
}

/// Functions that test a parsed value before decoding it, and hold its text for that.
const HELD_FORMS: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { readJson, writeFile } from "std/fs"
import { fromJson, toJson } from "std/json"
import { parseBody } from "std/http"

type C = { "port": Int32 }
type Named = { "type": String, "message": Int32 }

val early = (p: String): String =>
  val data = readJson(p)
  if data is Error then return "bad ${data["message"]} ${toJson(data)}"
  return toString(C.fromJson(data))

val body = (s: String): String =>
  val data = parseBody({ "body": s })
  if data is Error then return toString(data)
  return toString(C[].fromJson(data))

val matched = (s: String): String =>
  val data = parseBody({ "body": s })
  return match data
    is Error => "bad ${data["message"]} ${toJson(data)}"
    else => toString(C.fromJson(data))

val scalars = (s: String): String =>
  val data = parseBody({ "body": s })
  if data is String then return "string ${data}"
  if data is Null then return "null"
  if data is Int32 then return "int ${data}"
  if data is Float64 then return "float ${data}"
  if data is Boolean then return "bool ${data}"
  return toString(Named.fromJson(data))

val read = (s: String): String =>
  val data = parseBody({ "body": s })
  if data is { "type": "error", "message": "no" } then return "refused ${data["message"]} ${toJson(data)}"
  return toString(C.fromJson(data))

val changed = (p: String): String =>
  val data = readJson(p)
  if data is Error then return "bad"
  writeFile(p, "{ \"port\": 2 }")
  return toString(C.fromJson(data))

val mended = (s: String): String =>
  val data = parseBody({ "body": s })
  if data is Error then
    val loose: AnyVal = data
    loose["port"] = 9
    print(toJson(data))
  return toString(C.fromJson(data))
"#;

fn held_documents() -> Vec<String> {
    let mut documents: Vec<String> = [
        r#"{"port":1}"#,
        r#"{"port":1,"extra":[{"a":null}]}"#,
        r#"{"port":"x"}"#,
        r#"{"port":1,"port":7}"#,
        r#"[{"port":1},{"port":2}]"#,
        r#"[1,2]"#,
        r#"[]"#,
        r#"{}"#,
        r#"{"type":"error","message":"no","port":3}"#,
        r#"{"type":"error","message":{"deep":[1,2.5,"s"]}}"#,
        r#"{"type":"error","message":4,"port":3}"#,
        r#"{"type":"error","port":3}"#,
        r#"{"type":"error","message":null,"port":3}"#,
        r#"{"type":"ok","type":"error","message":"last wins"}"#,
        r#"{"type":"error","type":"ok","message":"last wins","port":1}"#,
        r#"{"typ\u0065":"err\u006fr","message":"escaped"}"#,
        r#"{"\u0000json text":"{}","port":5}"#,
        r#""a string""#,
        r#"12"#,
        r#"12.5"#,
        r#"1e999"#,
        r#"true"#,
        r#"null"#,
        r#"{"port":1"#,
        r#"{"port":1} x"#,
        r#"{"port":1,"s":"\ud800"}"#,
        r#"{"port":1,"n":1e999}"#,
        r#"{"port":18446744073709551616}"#,
        "",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    documents.push(format!("{{\"port\":1,\"deep\":{}{}}}", "[".repeat(200), "]".repeat(200)));
    documents
}

#[test]
fn test_tested_then_decoded_parse_matches_two_step() {
    let dir = scratch_dir("held");
    let mut src = HELD_FORMS.to_string();
    let lin_string = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$");
    for (i, document) in held_documents().iter().enumerate() {
        let path = dir.join(format!("{i}.json"));
        fs::write(&path, document).unwrap();
        let text = lin_string(document);
        for f in ["body", "matched", "scalars", "mended", "read"] {
            src.push_str(&format!("print({f}(\"{text}\"))\n"));
        }
        src.push_str(&format!("print(early(\"{0}\"))\nprint(changed(\"{0}\"))\n", path.display()));
    }
    fs::write(dir.join("utf8.json"), [b'"', 0xff, b'"']).unwrap();
    for missing in ["utf8.json", "absent.json"] {
        src.push_str(&format!("print(early(\"{}\"))\n", dir.join(missing).display()));
    }
    let held = run_built(&src, &[]);
    // `changed` rewrites the files, so the second run starts from them again.
    for (i, document) in held_documents().iter().enumerate() {
        fs::write(dir.join(format!("{i}.json")), document).unwrap();
    }
    let two_step = run_built(&src, &[("LIN_NO_JSON_SOURCE_FUSE", "1")]);
    let _ = fs::remove_dir_all(&dir);
    for (i, (a, b)) in held.lines().zip(two_step.lines()).enumerate() {
        assert_eq!(a, b, "line {i}");
    }
    assert_eq!(held, two_step);
}

#[test]
fn test_tested_then_decoded_parse_holds_the_text() {
    let ir = build_ir(&format!(
        r#"{HELD_FORMS}
import {{ map, range, for }} from "std/iter"
import {{ push }} from "std/array"

val lines = (s: String[]) =>
  return s.map(line =>
  val data = parseBody({{ "body": line }})
  return if data is Error then "" else toString(C.fromJson(data)))

val printed = (p: String) =>
  val data = readJson(p)
  if data is Error then return "bad"
  print(toString(data))
  return toString(C.fromJson(data))

val untested = (p: String) =>
  val data = readJson(p)
  print("between")
  return toString(C.fromJson(data))

val kept = (p: String, all: AnyVal[]) =>
  val data = readJson(p)
  if data is Error then return "bad"
  all.push(data)
  return toString(C.fromJson(data))

val captured = (p: String) =>
  val data = readJson(p)
  if data is Error then return "bad"
  val later = () => toString(data)
  return "${{toString(C.fromJson(data))}} ${{later()}}"

val twice = (p: String) =>
  val data = readJson(p)
  if data is Error then return "bad"
  return "${{toString(C.fromJson(data))}} ${{toString(Named.fromJson(data))}}"

val deeply = (p: String) =>
  val data = readJson(p)
  if data is String[] then return "bad"
  return toString(C.fromJson(data))

val repeatedly = (p: String) =>
  val data = readJson(p)
  if data is Error then return "bad"
  var out = ""
  range(0, 3).for(i =>
    out = toString(C.fromJson(data)))
  return out

val whole = readJson("a")
print(if whole is Error then "bad" else toString(C.fromJson(whole)))
print(toString([printed("a"), untested("a"), kept("a", []), captured("a"), twice("a"), deeply("a"), repeatedly("a"), early("a"), body("a"), matched("a"), scalars("a"), changed("a"), mended("a"), read("a")]))
print(toString(lines(["a"])))
"#
    ));
    for name in ["early", "body", "matched", "scalars", "changed", "mended", "read"] {
        let f = ir_function(&ir, name);
        assert!(f.contains("@lin_json_hold_") && f.contains("@lin_json_held_decode("), "{name} should hold the text");
    }
    assert!(ir.contains("@lin_json_hold_text("), "a parse in a lambda should be held");
    for name in ["printed", "untested", "kept", "captured", "twice", "deeply", "repeatedly"] {
        assert!(!ir_function(&ir, name).contains("@lin_json_hold_"), "{name} keeps the tree");
    }
}

#[test]
fn test_tested_then_decoded_parse_faults_where_it_did() {
    let src = format!(
        "import {{ charCode }} from \"std/string\"\n{HELD_FORMS}\nval after = (s: String): String =>\n  val data = parseBody({{ \"body\": s }})\n  if data is Error then return \"bad\"\n  val c = C.fromJson(data)\n  val list = [1]\n  return \"${{toString(c)}} ${{list[s.charCode(0)]}}\"\nprint(after(\"{{}}\"))\n"
    );
    let dir = scratch_dir("fault");
    let run = |name: &str, off: bool| {
        let file = dir.join("main.lin");
        fs::write(&file, &src).unwrap();
        let bin = dir.join(name);
        let mut build = lin_cmd();
        build.args(["build", file.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(workspace_root());
        if off {
            build.env("LIN_NO_JSON_SOURCE_FUSE", "1");
        }
        let built = build.output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let out = Command::new(&bin).output().unwrap();
        let _ = fs::remove_file(&bin);
        assert!(!out.status.success());
        // The fault's own line; a sanitised build reports after it.
        String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or_default().to_string()
    };
    let (held, two_step) = (run("held", false), run("tree", true));
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(held, two_step);
    assert!(held.contains("main.lin:"), "{held}");
}

#[test]
fn test_tested_then_decoded_parse_frees_what_it_holds() {
    let loop_over = |n: u32| {
        let mut calls = String::new();
        for document in [r#"{\"port\":1}"#, r#"{\"type\":\"error\",\"message\":\"m\"}"#, r#"{\"port\":\"x\"}"#, "[1]", "{"] {
            for f in ["body", "matched", "scalars", "mended", "read"] {
                calls.push_str(&format!("  val {f}_{} = {f}(\"{document}\")\n", calls.len()));
            }
        }
        format!("{HELD_FORMS}\nimport {{ range, for }} from \"std/iter\"\nval all = (): Null =>\n{calls}\nrange(0, {n}).for(i => all())\n")
    };
    assert_no_per_call_leak(loop_over, "held_decode");
}
