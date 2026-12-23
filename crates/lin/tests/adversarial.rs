// Adversarial regression programs (`tests/adversarial/*.lin`). Each program combines the boundary
// patterns that kept producing ownership / aliasing bugs (tail calls swapping owned parameters,
// captured and module-level `var`s mutated by callees and closures, combinators over records,
// `AnyVal` round trips, runtime-key map writes, stale reads after mutation) and has a hand-checked
// expected output in the sibling `.out` file.
//
// Every program is built and run and must print exactly the `.out` file. One test per program, so
// they run in parallel; add a program by
// dropping `name.lin` + `name.out` into the directory and listing it in `adversarial_programs!`
// (a test checks that the list and the directory agree).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

#[path = "common/leak_runtime.rs"]
mod leak_runtime;
#[path = "common/lld.rs"]
mod lld;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf()
}

/// Debug-stripped copy of the runtime archive (cuts per-test link time), the same trick
/// `integration.rs` uses. Best-effort: `None` falls back to the canonical archive. Not used under
/// `LIN_SANITIZE`, where the ASan runtime must be linked.
fn stripped_runtime_lib() -> Option<&'static Path> {
    static STRIPPED: OnceLock<Option<PathBuf>> = OnceLock::new();
    STRIPPED
        .get_or_init(|| {
            let canonical = workspace_root().join("target/debug/liblin_runtime.a");
            if !canonical.exists() {
                return None;
            }
            // Keyed on the canonical archive's size and mtime, so a copy stripped from an older
            // archive (e.g. one restored from a build cache with a newer mtime) is never reused.
            let meta = fs::metadata(&canonical).ok()?;
            let stamp = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
            let stripped = workspace_root().join(format!("target/debug/liblin_runtime.stripped.{}.{}.a", meta.len(), stamp));
            if stripped.exists() {
                return Some(stripped);
            }
            let tmp = workspace_root().join(format!("target/debug/.liblin_runtime.stripped.adv{}.a", std::process::id()));
            fs::copy(&canonical, &tmp).ok()?;
            let flag = if cfg!(target_os = "macos") { "-S" } else { "--strip-debug" };
            let ok = Command::new("strip").arg(flag).arg(&tmp).status().map(|s| s.success()).unwrap_or(false);
            if !ok || fs::rename(&tmp, &stripped).is_err() {
                let _ = fs::remove_file(&tmp);
                return None;
            }
            Some(stripped)
        })
        .as_deref()
}

fn build_and_run(name: &str, tag: &str, envs: &[(&str, &str)]) -> Result<String, String> {
    let ws = workspace_root();
    let src = ws.join("crates/lin/tests/adversarial").join(format!("{name}.lin"));
    let bin = ws.join("target/adversarial").join(format!("{name}-{tag}-{}", std::process::id()));
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    let mut cmd = Command::new(ws.join("target/debug/lin"));
    lld::use_lld(&mut cmd);
    cmd.args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws);
    if std::env::var_os("LIN_SANITIZE").is_some() {
        // Resolves (and if stale rebuilds) the ASan runtime `lin build` will link; panics if it cannot.
        let _ = leak_runtime::fresh_asan_runtime();
    }
    if std::env::var_os("LIN_SANITIZE").is_none() && std::env::var_os("LIN_RUNTIME_LIB").is_none() {
        if let Some(rt) = stripped_runtime_lib() {
            cmd.env("LIN_RUNTIME_LIB", rt);
        }
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let compile = cmd.output().map_err(|e| format!("cannot run lin: {e}"))?;
    if !compile.status.success() {
        return Err(format!("build failed: {}", String::from_utf8_lossy(&compile.stderr)));
    }
    let run = Command::new(&bin).output().map_err(|e| format!("cannot run binary: {e}"))?;
    let _ = fs::remove_file(&bin);
    if !run.status.success() {
        return Err(format!("run failed ({:?}): {}", run.status.code(), String::from_utf8_lossy(&run.stderr)));
    }
    Ok(String::from_utf8_lossy(&run.stdout).to_string())
}

fn check(name: &str, tag: &str, envs: &[(&str, &str)]) {
    let expected = fs::read_to_string(workspace_root().join(format!("crates/lin/tests/adversarial/{name}.out"))).unwrap();
    match build_and_run(name, tag, envs) {
        Ok(out) => assert_eq!(out, expected, "{name} [{tag}]: output differs"),
        Err(e) => panic!("{name} [{tag}]: {e}"),
    }
}

macro_rules! adversarial_programs {
    ($($name:ident),* $(,)?) => {
        const PROGRAMS: &[&str] = &[$(stringify!($name)),*];
        mod programs {
            $(#[test] fn $name() { super::check(stringify!($name), "default", &[]); })*
        }
    };
}

adversarial_programs!(
    closures_cells,
    arm_var_escaping_closures,
    destructuring_match,
    sort_nullable_records,
    errors_ranges_iters,
    generics_defaults_partial,
    module_var_alias_sort,
    numeric_edges,
    stdlib_array_object_ops,
    strings_unicode,
    sum_flatmap_anyval_mapkey,
    tail_swap_globals,
    typed_maps_spread,
);

#[test]
fn every_adversarial_program_is_listed() {
    let dir = workspace_root().join("crates/lin/tests/adversarial");
    let mut on_disk: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("lin"))
        .map(|p| p.file_stem().unwrap().to_string_lossy().to_string())
        .collect();
    on_disk.sort();
    let mut listed: Vec<String> = PROGRAMS.iter().map(|s| s.to_string()).collect();
    listed.sort();
    assert_eq!(on_disk, listed, "adversarial_programs! list and tests/adversarial/*.lin disagree");
}
