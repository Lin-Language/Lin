//! The build cache (COMPILER.md § Build cache).

use super::*;
use std::path::Path;

/// `lin <args>` in `dir` with the build cache on, and what it wrote to stderr.
fn cached(dir: &Path, args: &[&str], vars: &[(&str, &str)]) -> (String, String) {
    let mut cmd = lin_cmd();
    // An unrecognised `LIN_*` variable turns reuse off, and a suite run sets several of its own.
    let set: Vec<_> = cmd.get_envs().map(|(name, _)| name.to_os_string()).collect();
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("LIN_") && !set.contains(&name) {
            cmd.env_remove(name);
        }
    }
    cmd.current_dir(dir).args(args).env("LIN_BUILD_CACHE", "trace").env_remove("LIN_ALLOW_INTRINSICS");
    // `lld::use_lld` sets a variable of its own, for the linker wrapper it points the C driver at.
    cmd.env_remove("LIN_TEST_LLD").env_remove("COMPILER_PATH");
    cmd.envs(vars.iter().copied());
    let out = cmd.output().expect("run lin");
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "lin {args:?} failed:\n{err}");
    (String::from_utf8_lossy(&out.stdout).into_owned(), err)
}

fn project(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lin_build_cache_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (path, text) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    dir
}

const MAIN: &str = "import { print } from \"std/io\"\nimport { mid } from \"./mid\"\nprint(mid())\n";
const MID: &str = "import { leaf } from \"./deep/leaf\"\nexport val mid = (): String => leaf\n";

fn two_levels(name: &str) -> std::path::PathBuf {
    project(name, &[("main.lin", MAIN), ("mid.lin", MID), ("deep/leaf.lin", "export val leaf = \"one\"\n")])
}

fn ran(dir: &Path, vars: &[(&str, &str)]) -> (String, bool) {
    let (out, err) = cached(dir, &["run", "main.lin"], vars);
    (out.trim().to_string(), err.contains("[lin cache] reused"))
}

#[test]
fn test_an_unchanged_program_is_not_built_again_and_a_changed_import_two_levels_down_is() {
    let dir = two_levels("import");
    assert_eq!(ran(&dir, &[]), ("one".into(), false));
    assert_eq!(ran(&dir, &[]), ("one".into(), true));
    std::fs::write(dir.join("deep/leaf.lin"), "export val leaf = \"two\"\n").unwrap();
    assert_eq!(ran(&dir, &[]), ("two".into(), false));
    assert_eq!(ran(&dir, &[]), ("two".into(), true));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_a_changed_variable_builds_again_and_one_that_asks_for_output_is_never_reused() {
    let dir = two_levels("variable");
    assert!(!ran(&dir, &[]).1);
    assert!(!ran(&dir, &[("LIN_NO_OPT", "1")]).1);
    assert!(ran(&dir, &[("LIN_NO_OPT", "1")]).1);
    for _ in 0..2 {
        let (_, err) = cached(&dir, &["run", "main.lin"], &[("LIN_COPY_REPORT", "1")]);
        assert!(!err.contains("reused"), "{err}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn test_an_import_that_is_a_link_is_read_again_when_it_points_elsewhere() {
    let dir = project(
        "link",
        &[
            ("main.lin", "import { print } from \"std/io\"\nimport { leaf } from \"./leaf\"\nprint(leaf)\n"),
            ("a.lin", "export val leaf = \"a\"\n"),
            ("b.lin", "export val leaf = \"b\"\n"),
        ],
    );
    std::os::unix::fs::symlink("a.lin", dir.join("leaf.lin")).unwrap();
    assert_eq!(ran(&dir, &[]), ("a".into(), false));
    std::fs::remove_file(dir.join("leaf.lin")).unwrap();
    std::os::unix::fs::symlink("b.lin", dir.join("leaf.lin")).unwrap();
    assert_eq!(ran(&dir, &[]), ("b".into(), false));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_a_warning_is_shown_on_every_build() {
    let dir = project(
        "warning",
        &[("main.lin", "import { print } from \"std/io\"\nval f = (n: Int32) =>\n  val m = n\n  m + 1\nprint(f(1))\n")],
    );
    let (_, first) = cached(&dir, &["run", "main.lin"], &[]);
    assert!(first.contains("is discarded"), "{first}");
    let (_, second) = cached(&dir, &["run", "main.lin"], &[]);
    assert_eq!(first, second);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_two_builds_of_one_program_at_once_both_get_a_whole_binary() {
    let dir = two_levels("parallel");
    for round in 0..3 {
        std::fs::write(dir.join("deep/leaf.lin"), format!("export val leaf = \"{round}\"\n")).unwrap();
        std::thread::scope(|scope| {
            let runs: Vec<_> = (0..4).map(|_| scope.spawn(|| ran(&dir, &[]))).collect();
            for run in runs {
                assert_eq!(run.join().unwrap().0, round.to_string());
            }
        });
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_a_damaged_entry_is_a_normal_build() {
    let dir = two_levels("damaged");
    assert!(!ran(&dir, &[]).1);
    for entry in std::fs::read_dir(dir.join(".lin-cache/build")).unwrap() {
        let path = entry.unwrap().path();
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::fs::write(path, bytes).unwrap();
    }
    assert_eq!(ran(&dir, &[]), ("one".into(), false));
    assert!(ran(&dir, &[]).1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_lin_build_and_lin_test_reuse_their_binaries() {
    let dir = two_levels("commands");
    for reused in [false, true] {
        let (_, err) = cached(&dir, &["build", "main.lin", "-o", "out"], &[]);
        assert_eq!(err.contains("reused"), reused, "{err}");
        let out = Command::new(dir.join("out")).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "one");
    }
    std::fs::write(
        dir.join("leaf.test.lin"),
        "import { expect, toBe, test, suite, run } from \"std/test\"\nimport { leaf } from \"./deep/leaf\"\nrun(suite(\"leaf\", [test(\"one\", () => [expect(leaf).toBe(\"one\")])]))\n",
    )
    .unwrap();
    for reused in [false, true] {
        let (_, err) = cached(&dir, &["test", "leaf.test.lin"], &[]);
        assert_eq!(err.contains("reused"), reused, "{err}");
    }
    let _ = std::fs::remove_dir_all(dir);
}
