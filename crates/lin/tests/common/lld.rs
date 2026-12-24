//! Links the test programs with lld, as CI does: GNU ld is several times slower against the
//! runtime archive, and linking is most of the suite's run time on a machine that uses it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

#[path = "guard.rs"]
mod guard;

/// Makes the C driver behind `cmd` (`cc` or `clang`) link with lld, through the `linker/ld` wrapper.
/// A `COMPILER_PATH` that is already set is kept. Without lld the system linker is used and one line
/// says so. Every test harness calls this before it runs `lin`, so the run is guarded here too.
pub fn use_lld(cmd: &mut Command) {
    guard::check();
    static LLD: OnceLock<Option<PathBuf>> = OnceLock::new();
    if std::env::var_os("COMPILER_PATH").is_some() {
        return;
    }
    if let Some(lld) = LLD.get_or_init(lld_for_this_host) {
        cmd.env("COMPILER_PATH", Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/common/linker"));
        cmd.env("LIN_TEST_LLD", lld);
    }
}

pub fn lld_for_this_host() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let lld = find_lld();
    if lld.is_none() {
        // Written to the stream directly: libtest captures `eprintln!` in a passing test.
        let _ = writeln!(
            std::io::stderr(),
            "note: ld.lld not found, test programs link with the system linker (slower; apt install lld-22)"
        );
    }
    lld
}

fn find_lld() -> Option<PathBuf> {
    let llvm = std::env::var_os("LLVM_SYS_221_PREFIX")
        .map(|p| PathBuf::from(p).join("bin"))
        .into_iter()
        .chain([PathBuf::from("/usr/lib/llvm-22/bin")]);
    let path = std::env::var_os("PATH").unwrap_or_default();
    llvm.chain(std::env::split_paths(&path))
        .flat_map(|d| [d.join("ld.lld"), d.join("ld.lld-22")])
        .find(|p| p.is_file())
}
