//! Locating the leak-count and ASan runtimes for the tests and keeping them fresh (issues #700, #763).
//!
//! `scripts/build-leakcount-runtime.sh` and `scripts/build-asan-runtime.sh` stamp their archives with
//! a hash of the `crates/lin-runtime` sources (`--stamp` prints the current one). A missing or
//! mismatched stamp means the archive was built from different runtime sources (it fails with
//! `undefined symbol ...` or `no LEAK_COUNT line`), so the harness rebuilds it once, under a file
//! lock so parallel test threads (and test binaries) do not all rebuild at once.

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

#[derive(Clone, Copy)]
enum Kind {
    Leak,
    Asan,
}

impl Kind {
    fn script(self) -> &'static str {
        match self {
            Kind::Leak => "scripts/build-leakcount-runtime.sh",
            Kind::Asan => "scripts/build-asan-runtime.sh",
        }
    }
    fn archive(self) -> &'static str {
        match self {
            Kind::Leak => "target/leakcount-runtime/debug/liblin_runtime.a",
            Kind::Asan => "target/asan-runtime/x86_64-unknown-linux-gnu/debug/liblin_runtime.a",
        }
    }
    fn lock(self) -> &'static str {
        match self {
            Kind::Leak => "target/leakcount-runtime/.rebuild.lock",
            Kind::Asan => "target/asan-runtime/.rebuild.lock",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Kind::Leak => "leak-count",
            Kind::Asan => "ASan",
        }
    }
}

fn current_stamp(ws: &Path, kind: Kind) -> Option<String> {
    let out = Command::new("sh")
        .arg(ws.join(kind.script()))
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

/// The shared-refcount flavour a script builds next to `archive` (linked into programs that spawn
/// threads); the one stamp covers both archives, so each must carry it.
fn shared_sibling(archive: &Path) -> PathBuf {
    archive.with_file_name("liblin_runtime_shared.a")
}

fn both_fresh(archive: &Path, want: &str) -> bool {
    stamp_matches(archive, want) && stamp_matches(&shared_sibling(archive), want) && shared_sibling(archive).exists()
}

/// The default leak-count archive path, rebuilt first if it exists but is stale. `None` when it is not
/// built (callers skip, or fail under `LIN_REQUIRE_LEAKCOUNT_RUNTIME`). Panics with a clear message when a
/// stale archive cannot be rebuilt; the outcome is cached, so later callers fail fast.
pub fn fresh_default_runtime() -> Option<PathBuf> {
    static RESULT: OnceLock<Result<Option<PathBuf>, String>> = OnceLock::new();
    match RESULT.get_or_init(|| ensure_fresh(Kind::Leak)) {
        Ok(p) => p.clone(),
        Err(msg) => panic!("{msg}"),
    }
}

/// The ASan runtime archive path under the same contract as [`fresh_default_runtime`]: `None` when not
/// built, rebuilt when stale, a panic when it cannot be refreshed.
pub fn fresh_asan_runtime() -> Option<PathBuf> {
    static RESULT: OnceLock<Result<Option<PathBuf>, String>> = OnceLock::new();
    match RESULT.get_or_init(|| ensure_fresh(Kind::Asan)) {
        Ok(p) => p.clone(),
        Err(msg) => panic!("{msg}"),
    }
}

fn ensure_fresh(kind: Kind) -> Result<Option<PathBuf>, String> {
    let ws = root();
    let archive = ws.join(kind.archive());
    if !archive.exists() {
        return Ok(None);
    }
    let Some(want) = current_stamp(&ws, kind) else {
        return Ok(Some(archive));
    };
    if both_fresh(&archive, &want) {
        return Ok(Some(archive));
    }
    // Serialise the rebuild across threads and test binaries; re-check after taking the lock.
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(ws.join(kind.lock()))
        .map_err(|e| format!("open {} rebuild lock: {e}", kind.name()))?;
    lock.lock()
        .map_err(|e| format!("lock {} rebuild: {e}", kind.name()))?;
    let want = current_stamp(&ws, kind).unwrap_or(want);
    if !both_fresh(&archive, &want) {
        eprintln!("{} runtime is stale; rebuilding ({})", kind.name(), kind.script());
        let _ = fs::remove_file(stamp_path(&archive));
        let _ = fs::remove_file(stamp_path(&shared_sibling(&archive)));
        let ok = Command::new("sh")
            .arg(ws.join(kind.script()))
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !(ok && both_fresh(&archive, &want)) {
            return Err(format!(
                "{} runtime is stale and could not be rebuilt; run {}",
                kind.name(),
                kind.script()
            ));
        }
    }
    Ok(Some(archive))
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
    // Needs sha256sum or shasum; skip the script check where neither exists.
    let have_sha = ["sha256sum", "shasum"]
        .iter()
        .any(|c| Command::new(c).arg("--version").output().is_ok());
    if have_sha {
        for kind in [Kind::Leak, Kind::Asan] {
            let s = current_stamp(&root(), kind).expect("--stamp");
            assert_eq!(s.len(), 64, "{} stamp", kind.name());
        }
        assert_ne!(
            current_stamp(&root(), Kind::Leak),
            current_stamp(&root(), Kind::Asan),
            "the two runtimes are built with different flags, so their stamps differ"
        );
    }
}
