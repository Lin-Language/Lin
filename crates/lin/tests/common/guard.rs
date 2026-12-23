//! Stops a test run that would test the wrong runtime or never end.
//!
//! `cargo test -p lin` does not rebuild `target/debug/liblin_runtime*.a`, so a suite can run against
//! a runtime older than its sources.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

/// Minutes one test binary may run; `LIN_TEST_TIME_LIMIT` overrides it and 0 removes the limit.
const DEFAULT_TIME_LIMIT: u64 = 60;

/// Ends the process if a runtime archive is stale, and starts the time limit on the first call.
pub fn check() {
    static CHECKED: OnceLock<()> = OnceLock::new();
    CHECKED.get_or_init(|| {
        let debug = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug");
        for name in ["liblin_runtime", "liblin_runtime_shared"] {
            if let Some(source) = newer_source(&debug.join(format!("{name}.a")), &debug.join(format!("{name}.d"))) {
                stop(&format!(
                    "target/debug/{name}.a is older than {}; rebuild with `cargo build -p lin -p lin-runtime -p lin-runtime-shared`",
                    source.display()
                ));
            }
        }
        let minutes = std::env::var("LIN_TEST_TIME_LIMIT").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_TIME_LIMIT);
        if minutes > 0 {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(minutes * 60));
                stop(&format!("the test run passed its limit of {minutes} minutes (LIN_TEST_TIME_LIMIT)"));
            });
        }
    });
}

/// A source of the archive, as listed in cargo's dep-info, that is newer than the archive.
fn newer_source(archive: &Path, dep_info: &Path) -> Option<PathBuf> {
    let modified = |p: &Path| -> Option<SystemTime> { p.metadata().ok()?.modified().ok() };
    let built = modified(archive)?;
    let listed = std::fs::read_to_string(dep_info).ok()?;
    listed
        .lines()
        .filter_map(|l| l.split_once(": "))
        .flat_map(|(_, deps)| deps.replace("\\ ", "\0").split(' ').map(|d| PathBuf::from(d.replace('\0', " "))).collect::<Vec<_>>())
        .find(|source| modified(source).is_some_and(|m| m > built))
}

fn stop(message: &str) -> ! {
    // Written to the stream directly: libtest captures `eprintln!`.
    let _ = writeln!(std::io::stderr(), "\nerror: {message}");
    std::process::exit(1);
}
