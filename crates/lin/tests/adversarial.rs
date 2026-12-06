// Adversarial regression programs (`tests/adversarial/*.lin`). Each program combines the boundary
// patterns that kept producing ownership / aliasing bugs (tail calls swapping owned parameters,
// captured and module-level `var`s mutated by callees and closures, combinators over records,
// `AnyVal` round trips, runtime-key map writes, stale reads after mutation) and has a hand-checked
// expected output in the sibling `.out` file.
//
// Every program is built and run twice: with the default RC placement and with `LIN_RC_INSERT=1`.
// Both must print exactly the `.out` file, so the suite validates the RC-insertion flip as well as
// the default path.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf()
}

fn build_and_run(src: &Path, tag: &str, envs: &[(&str, &str)]) -> Result<String, String> {
    let ws = workspace_root();
    let bin = ws.join("target/adversarial").join(format!(
        "{}-{}-{}",
        src.file_stem().unwrap().to_string_lossy(),
        tag,
        std::process::id()
    ));
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    let mut cmd = Command::new(ws.join("target/debug/lin"));
    cmd.args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws);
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

#[test]
fn adversarial_programs_print_the_expected_output_in_both_rc_modes() {
    let dir = workspace_root().join("crates/lin/tests/adversarial");
    let mut failures = Vec::new();
    let mut count = 0;
    let mut entries: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for path in entries {
        if path.extension().and_then(|e| e.to_str()) != Some("lin") {
            continue;
        }
        count += 1;
        let expected = fs::read_to_string(path.with_extension("out")).unwrap();
        for (tag, envs) in [("default", &[][..]), ("rcinsert", &[("LIN_RC_INSERT", "1")][..])] {
            match build_and_run(&path, tag, envs) {
                Ok(out) if out == expected => {}
                Ok(out) => failures.push(format!("{} [{tag}]: output differs\n--- got ---\n{out}\n--- expected ---\n{expected}", path.display())),
                Err(e) => failures.push(format!("{} [{tag}]: {e}", path.display())),
            }
        }
    }
    assert!(count > 0, "no adversarial programs found in {}", dir.display());
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
