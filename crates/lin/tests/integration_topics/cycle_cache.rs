//! The type-check cache of import cycles (COMPILER.md, `scc_cache_key`).

use super::*;
use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const MAIN: &str = "import { print } from \"std/io\"\nimport { ping } from \"./a\"\nprint(ping(3))\n";
const A: &str = "import { pong } from \"./b\"\n\
                 import { tag } from \"./out\"\n\
                 export val ping = (n: Int32): String => if n == 0 then \"a ${tag()}\" else pong(n - 1)\n";
const B: &str = "import { ping } from \"./a\"\nexport val pong = (n: Int32): String => ping(n)\n";
const OUT: &str = "import { Tag } from \"./deep\"\nexport val tag = (): Tag => \"one\"\n";
const DEEP: &str = "export type Tag = String\n";

fn project(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lin_cycle_cache_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in [("main", MAIN), ("a", A), ("b", B), ("out", OUT), ("deep", DEEP)] {
        write(&dir, file, text);
    }
    dir
}

fn write(dir: &Path, module: &str, text: &str) {
    std::fs::write(dir.join(format!("{module}.lin")), text).unwrap();
}

fn lin(dir: &Path, args: &[&str]) -> std::process::Output {
    lin_cmd().current_dir(dir).args(args).env("LIN_BUILD_CACHE", "0").output().expect("run lin")
}

fn ran(dir: &Path) -> String {
    let out = lin(dir, &["run", "main.lin"]);
    assert!(out.status.success(), "lin run failed:\n{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The cached checks, by name and file identity: a module that is checked again replaces its file.
fn entries(dir: &Path) -> BTreeSet<(PathBuf, u64)> {
    let mut found = BTreeSet::new();
    for build in std::fs::read_dir(dir.join(".lin-cache")).unwrap().flatten() {
        for entry in std::fs::read_dir(build.path()).into_iter().flatten().flatten() {
            if entry.path().extension().is_some_and(|e| e == "typed") {
                found.insert((entry.path(), entry.metadata().unwrap().ino()));
            }
        }
    }
    found
}

/// Runs twice: the first run must check something again, the second nothing.
fn checked_once_then_reused(dir: &Path, expected: &str) {
    let before = entries(dir);
    assert_eq!(ran(dir), expected);
    let after = entries(dir);
    assert!(!after.is_subset(&before), "nothing was checked again");
    assert_eq!(ran(dir), expected);
    assert_eq!(entries(dir), after, "an unchanged program was checked again");
}

#[test]
fn test_an_import_cycle_is_checked_again_when_a_member_or_an_outside_signature_changes() {
    let dir = project("edits");
    assert_eq!(ran(&dir), "a one");
    let cold = entries(&dir);
    // The cycle, `out` and `deep`, each once, plus whatever the standard library needs.
    assert_eq!(ran(&dir), "a one");
    assert_eq!(entries(&dir), cold, "an unchanged program was checked again");

    write(&dir, "a", &A.replace("\"a ", "\"A "));
    checked_once_then_reused(&dir, "A one");
    write(&dir, "b", &B.replace("ping(n)\n", "\"b ${ping(n)}\"\n"));
    checked_once_then_reused(&dir, "b b b A one");
    write(&dir, "b", B);
    write(&dir, "a", A);

    // No member changes; only what `out` and `deep` export does.
    write(&dir, "out", &OUT.replace("(): Tag => \"one\"", "(): Int32 => 2"));
    checked_once_then_reused(&dir, "a 2");
    write(&dir, "out", &OUT.replace("\"one\"", "7"));
    write(&dir, "deep", "export type Tag = Int32\n");
    checked_once_then_reused(&dir, "a 7");

    // A change outside that the cycle no longer type-checks against is reported.
    write(&dir, "out", "export val tag = (n: Int32): Int32 => n\n");
    let out = lin(&dir, &["check", "main.lin"]);
    assert!(!out.status.success(), "a cached cycle hid a type error");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_adding_or_removing_a_cycle_member_checks_the_cycle_again() {
    let dir = project("members");
    assert_eq!(ran(&dir), "a one");
    write(&dir, "b", "import { echo } from \"./c\"\nexport val pong = (n: Int32): String => echo(n)\n");
    write(&dir, "c", "import { ping } from \"./a\"\nexport val echo = (n: Int32): String => \"c ${ping(n)}\"\n");
    checked_once_then_reused(&dir, "c c c a one");
    write(&dir, "b", B);
    std::fs::remove_file(dir.join("c.lin")).unwrap();
    assert_eq!(ran(&dir), "a one");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_a_cycle_entry_from_another_compiler_or_damaged_is_checked_again() {
    let dir = project("damaged");
    assert_eq!(ran(&dir), "a one");
    for damage in [|bytes: &mut Vec<u8>| bytes[6] ^= 1, |bytes: &mut Vec<u8>| bytes.truncate(bytes.len() / 2)] {
        for (path, _) in entries(&dir) {
            let mut bytes = std::fs::read(&path).unwrap();
            damage(&mut bytes);
            std::fs::write(&path, bytes).unwrap();
        }
        assert_eq!(ran(&dir), "a one");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_a_cached_cycle_builds_the_same_binary() {
    let dir = project("binary");
    let mut built = |name: &str| {
        let out = lin(&dir, &["build", "main.lin", "-o", name]);
        assert!(out.status.success(), "lin build failed:\n{}", String::from_utf8_lossy(&out.stderr));
        std::fs::read(dir.join(name)).unwrap()
    };
    let cold = built("out_cold");
    assert!(cold == built("out_warm"), "a cached cycle changed the program");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_builds_of_a_cycle_at_once_all_succeed() {
    let dir = project("parallel");
    for round in 0..3 {
        write(&dir, "a", &A.replace("\"a ", &format!("\"{round} ")));
        std::thread::scope(|scope| {
            let runs: Vec<_> = (0..4).map(|_| scope.spawn(|| ran(&dir))).collect();
            for run in runs {
                assert_eq!(run.join().unwrap(), format!("{round} one"));
            }
        });
    }
    let _ = std::fs::remove_dir_all(dir);
}
