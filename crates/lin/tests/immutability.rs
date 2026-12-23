// Whole-program immutability inference (`lin_ir::immut`, PERFORMANCE.md § Immutability inference): the flow rules, checked end to end.
//
// Each program in `tests/immutability/` is built with `LIN_IMMUT_REPORT=1` (which layouts the analysis
// found written, and why) and `LIN_VERIFY_IMMUT=1` (the binary aborts on a field write to a layout the
// analysis called immutable), then run. A case states which layouts must be reported written and which
// must not; the run must finish without a violation. The programs cover every crossing that shares a
// record instead of copying it, and four rules an analysis of this kind must not get wrong:
//
// - a layout key finer than the runtime's alias test for a sum-typed field (`sum_field_spelling`);
// - joining unrelated dynamic values through a box that cannot hold a record
//   (`nullable_field_does_not_join_classes`);
// - treating everything passed to one read-only sink as one value (`shared_sink_is_not_a_write`);
// - missing a store made through one alias of a dynamic value (`store_is_seen_through_aliases`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf()
}

struct Built {
    written: HashSet<String>,
    bin: PathBuf,
}

fn build(name: &str, verify: &str) -> Built {
    let ws = workspace_root();
    let src = ws.join("crates/lin/tests/immutability").join(format!("{name}.lin"));
    let bin = ws.join("target/immutability").join(format!("{name}-{verify}-{}", std::process::id()));
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    let out = Command::new(ws.join("target/debug/lin"))
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(&ws)
        .env("LIN_IMMUT_REPORT", "1")
        .env("LIN_VERIFY_IMMUT", verify)
        .output()
        .expect("run lin build");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{name}: build failed:\n{stderr}");
    let written = stderr
        .lines()
        .filter_map(|l| l.strip_prefix("[immut]   "))
        .filter_map(|l| l.split(" is written: ").next())
        .map(str::to_string)
        .collect();
    Built { written, bin }
}

fn run(bin: &Path) -> (bool, String) {
    let out = Command::new(bin).output().expect("run program");
    let _ = std::fs::remove_file(bin);
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn check(name: &str, written: &[&str], immutable: &[&str]) {
    let built = build(name, "1");
    for w in written {
        assert!(built.written.contains(*w), "{name}: `{w}` must be reported written, got {:?}", built.written);
    }
    for i in immutable {
        assert!(!built.written.contains(*i), "{name}: `{i}` must stay immutable, got {:?}", built.written);
    }
    let (ok, output) = run(&built.bin);
    assert!(ok && !output.contains("IMMUT VIOLATION"), "{name}: the program wrote a layout inferred immutable:\n{output}");
}

macro_rules! cases {
    ($($name:ident: written $written:expr, immutable $immutable:expr;)*) => {
        $(#[test]
        fn $name() {
            check(stringify!($name), &$written, &$immutable);
        })*
    };
}

cases! {
    anyval_write: written ["P"], immutable [];
    anyval_chain_write: written ["P"], immutable [];
    literal_key_and_union_write: written ["P"], immutable [];
    union_holds_wider_record: written ["P", "W"], immutable [];
    structural_param_write: written ["W"], immutable [];
    container_and_closure_writes: written ["P"], immutable ["Q"];
    recursive_reprojection_write: written [r#"{ "v": Int32, "next": Node | Null }"#], immutable [];
    reordered_type_write: written ["P"], immutable [];
    shared_and_fromjson: written ["P"], immutable [];
    dynamic_flows_reach_writes: written ["P", "Q", "R"], immutable [];
    shared_sink_is_not_a_write: written ["Q"], immutable ["P"];
    store_is_seen_through_aliases: written ["Q", "R"], immutable ["P"];
    nullable_field_does_not_join_classes: written ["A"], immutable ["B"];
    sum_field_spelling: written ["Holder"], immutable [];
}

/// The verifier is live: with every layout claimed immutable, a program that writes a field aborts.
#[test]
fn the_verifier_aborts_on_a_write_to_a_layout_claimed_immutable() {
    for name in ["literal_key_and_union_write", "anyval_write"] {
        let built = build(name, "force");
        let (ok, output) = run(&built.bin);
        assert!(!ok && output.contains("IMMUT VIOLATION"), "{name}: expected an abort, got:\n{output}");
    }
}
