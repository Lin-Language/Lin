//! Links the test programs with lld, as CI does: GNU ld is several times slower against the
//! runtime archive, and linking is most of the suite's run time on a machine that uses it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Makes the C driver behind `cmd` (`cc` or `clang`) link with lld. Without lld the system linker is
/// used and one line says so.
pub fn use_lld(cmd: &mut Command) {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    if let Some(dir) = DIR.get_or_init(ld_dir) {
        cmd.env("COMPILER_PATH", dir);
    }
}

/// A directory whose `ld` is lld, for `COMPILER_PATH`.
fn ld_dir() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let Some(lld) = find_lld() else {
        // Written to the stream directly: libtest captures `eprintln!` in a passing test.
        let _ = writeln!(
            std::io::stderr(),
            "note: ld.lld not found, test programs link with the system linker (slower; apt install lld-22)"
        );
        return None;
    };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/lin-test-ld");
    std::fs::create_dir_all(&dir).ok()?;
    let tmp = dir.join(format!("ld.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&lld, &tmp).ok()?;
    std::fs::rename(&tmp, dir.join("ld")).ok()?;
    dir.canonicalize().ok()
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
