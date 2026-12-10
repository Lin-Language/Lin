//! Locating the leak-count runtime for the integration tests and keeping it fresh (issue #700).
//!
//! `scripts/build-leakcount-runtime.sh` stamps its archive with a hash of the `crates/lin-runtime`
//! sources (`--stamp` prints the current one). A missing or mismatched stamp means the archive was
//! built from different runtime sources (it fails with `undefined symbol ...` or `no LEAK_COUNT
//! line`), so the harness rebuilds it once, under a file lock so parallel test threads (and test
//! binaries) do not all rebuild at once.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn script(ws: &Path) -> PathBuf {
    ws.join("scripts/build-leakcount-runtime.sh")
}

fn current_stamp(ws: &Path) -> Option<String> {
    let out = Command::new("sh")
        .arg(script(ws))
        .arg("--stamp")
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn stamp_path(archive: &Path) -> PathBuf {
    let mut s = archive.as_os_str().to_owned();
    s.push(".stamp");
    PathBuf::from(s)
}

/// Does `archive`'s stamp file hold exactly `want`?
pub fn stamp_matches(archive: &Path, want: &str) -> bool {
    fs::read_to_string(stamp_path(archive))
        .map(|s| s.trim() == want)
        .unwrap_or(false)
}

/// The default archive path, rebuilt first if it exists but is stale. `None` when it is not built
/// (callers skip, or fail under `LIN_REQUIRE_LEAKCOUNT_RUNTIME`). Panics with a clear message when a
/// stale archive cannot be rebuilt.
pub fn fresh_default_runtime() -> Option<PathBuf> {
    static RESULT: OnceLock<Option<PathBuf>> = OnceLock::new();
    RESULT.get_or_init(ensure_fresh).clone()
}

fn ensure_fresh() -> Option<PathBuf> {
    let ws = root();
    let archive = ws.join("target/leakcount-runtime/debug/liblin_runtime.a");
    if !archive.exists() {
        return None;
    }
    let Some(want) = current_stamp(&ws) else {
        return Some(archive);
    };
    if stamp_matches(&archive, &want) {
        return Some(archive);
    }
    // Serialise the rebuild across threads and test binaries; re-check after taking the lock.
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(ws.join("target/leakcount-runtime/.rebuild.lock"))
        .expect("open leak-count rebuild lock");
    lock.lock().expect("lock leak-count rebuild");
    if !stamp_matches(&archive, &want) {
        eprintln!("leak-count runtime is stale; rebuilding (scripts/build-leakcount-runtime.sh)");
        let ok = Command::new("sh")
            .arg(script(&ws))
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(
            ok && stamp_matches(&archive, &want),
            "leak-count runtime is stale; run scripts/build-leakcount-runtime.sh"
        );
    }
    Some(archive)
}

#[test]
fn leak_runtime_stamp_mismatch_is_detected() {
    let dir = std::env::temp_dir().join(format!("lin_leakstamp_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let archive = dir.join("liblin_runtime.a");
    assert!(
        !stamp_matches(&archive, "abc"),
        "missing stamp must not match"
    );
    fs::write(stamp_path(&archive), "abc\n").unwrap();
    assert!(stamp_matches(&archive, "abc"));
    assert!(
        !stamp_matches(&archive, "abd"),
        "mismatched stamp must be detected"
    );
    fs::remove_dir_all(&dir).unwrap();
    let s = current_stamp(&root()).expect("build-leakcount-runtime.sh --stamp");
    assert_eq!(s.len(), 64);
}
