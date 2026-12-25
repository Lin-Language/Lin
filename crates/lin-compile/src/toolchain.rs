//! Bundled Linux link toolchain (COMPILER.md § Bundled linker).
//!
//! On Linux, `lin build` can link user programs WITHOUT a system C compiler or linker. Two parts:
//!
//! * **The linker is inside `lin`.** With the `embedded-lld` feature (release builds), LLD's ELF
//!   driver from the same LLVM 22 that `lin` generates code with is linked into the `lin` binary.
//!   `lin` runs it as a child process of itself: `lin __lin-lld <ld.lld args>`.
//! * **A static musl sysroot ships next to `lin`** (`<dir of lin>/toolchain`, or
//!   `$LIN_TOOLCHAIN_DIR`), assembled by `scripts/build-toolchain.sh`:
//!
//! ```text
//! <toolchain>/
//!   STAMP                      `lin __toolchain-stamp` of the lin it was built for
//!   sysroot/crt1.o crti.o crtn.o crtbegin.o crtend.o libc.a libunwind.a
//!   sysroot/liblin_runtime.a   lin-runtime built for <arch>-unknown-linux-musl
//!   sysroot/liblin_runtime_shared.a   the same sources with atomic shared refcounts (thread-spawning programs)
//!   LICENSES/                  licence notices for the bundled components
//! ```
//!
//! Programs are linked as fully static executables (no `PT_INTERP`, no shared libraries).
//! Selection: `$LIN_LINKER=bundled|system|auto` (default `auto`), see [`choose_linker`].

use std::path::{Path, PathBuf};
use std::process::Command;

/// Hidden `lin` subcommand that runs the embedded ELF linker (`lin __lin-lld <ld.lld args>`).
pub const LLD_SUBCOMMAND: &str = "__lin-lld";
/// Hidden `lin` subcommand that prints [`RUNTIME_STAMP`].
pub const STAMP_SUBCOMMAND: &str = "__toolchain-stamp";
/// Lin version + hash of the runtime's sources, computed by build.rs. A bundled toolchain is only
/// used if its `STAMP` file matches exactly: its musl `liblin_runtime.a` must be built from the
/// same sources as this compiler, or the program would link against a mismatched runtime ABI.
pub const RUNTIME_STAMP: &str = env!("LIN_RUNTIME_STAMP");

/// Whether this `lin` binary contains the embedded ELF linker.
pub fn embedded_lld_available() -> bool {
    cfg!(feature = "embedded-lld")
}

#[cfg(feature = "embedded-lld")]
extern "C" {
    fn lin_lld_elf_main(argc: std::os::raw::c_int, argv: *const *const std::os::raw::c_char) -> std::os::raw::c_int;
}

/// Run the embedded ELF linker with `args` (everything after `ld.lld`); returns its exit code.
/// Called by `lin`'s `main` for [`LLD_SUBCOMMAND`].
pub fn run_embedded_lld(args: &[String]) -> i32 {
    #[cfg(feature = "embedded-lld")]
    {
        use std::ffi::CString;
        let mut owned: Vec<CString> = Vec::with_capacity(args.len() + 1);
        owned.push(CString::new("ld.lld").unwrap());
        for a in args {
            match CString::new(a.as_bytes()) {
                Ok(c) => owned.push(c),
                Err(_) => {
                    eprintln!("lin: linker argument contains a NUL byte: {:?}", a);
                    return 1;
                }
            }
        }
        let ptrs: Vec<*const std::os::raw::c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        // SAFETY: `ptrs` holds `ptrs.len()` valid NUL-terminated strings that outlive the call.
        unsafe { lin_lld_elf_main(ptrs.len() as std::os::raw::c_int, ptrs.as_ptr()) }
    }
    #[cfg(not(feature = "embedded-lld"))]
    {
        let _ = args;
        eprintln!("lin: this build of lin does not include the embedded linker (built without the `embedded-lld` feature)");
        127
    }
}

/// Files that must be present in `<toolchain>/sysroot`.
pub(crate) const REQUIRED_SYSROOT_FILES: &[&str] = &[
    "crt1.o",
    "crti.o",
    "crtn.o",
    "crtbegin.o",
    "crtend.o",
    "libc.a",
    "libunwind.a",
    "liblin_runtime.a",
    "liblin_runtime_shared.a",
];

/// A located, complete, version-matched bundled toolchain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BundledToolchain {
    pub root: PathBuf,
    /// The `lin` executable that hosts the embedded linker.
    pub lin_exe: PathBuf,
}

impl BundledToolchain {
    pub fn sysroot_file(&self, name: &str) -> PathBuf {
        self.root.join("sysroot").join(name)
    }

    /// The runtime archive to link: the shared-refcount flavour for a program that spawns threads.
    pub fn runtime_lib(&self, shared: bool) -> PathBuf {
        self.sysroot_file(if shared { "liblin_runtime_shared.a" } else { "liblin_runtime.a" })
    }

    /// Build the invocation that links `obj` into a fully static musl executable.
    pub fn link_command(&self, objs: &[PathBuf], output: &Path, shared_runtime: bool) -> Command {
        let mut cmd = Command::new(&self.lin_exe);
        cmd.arg(LLD_SUBCOMMAND);
        cmd.arg("-static")
            .arg("--no-pie")
            // Rust's unwinder (panics, backtraces) needs the eh_frame lookup table.
            .arg("--eh-frame-hdr")
            .arg("-z")
            .arg("noexecstack")
            .arg("--build-id")
            // See the long comment on `--gc-sections` in `link()`: same rationale.
            .arg("--gc-sections")
            // A program is too little work to share: lld's default of a thread per core costs more
            // CPU than the link and no less time. The output is the same bytes either way.
            .arg("--threads=1")
            .arg("-o")
            .arg(output);
        cmd.arg(self.sysroot_file("crt1.o"))
            .arg(self.sysroot_file("crti.o"))
            .arg(self.sysroot_file("crtbegin.o"));
        cmd.args(objs);
        // One group so the archives can reference each other in any direction (e.g. musl's libc.a
        // needing a compiler-builtins helper that lives in the runtime archive). musl's libc.a
        // also provides libm, so there is no separate -lm.
        cmd.arg("--start-group")
            .arg(self.runtime_lib(shared_runtime))
            .arg(self.sysroot_file("libunwind.a"))
            .arg(self.sysroot_file("libc.a"))
            .arg("--end-group");
        cmd.arg(self.sysroot_file("crtend.o")).arg(self.sysroot_file("crtn.o"));
        cmd
    }
}

/// Result of looking for a bundled toolchain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ToolchainStatus {
    Found(BundledToolchain),
    /// No toolchain installed (the normal state off Linux and in dev builds).
    NotInstalled,
    /// A toolchain is present (or explicitly requested) but cannot be used.
    Unusable { root: PathBuf, reason: String },
}

/// Check a candidate toolchain directory.
fn check_toolchain(root: PathBuf, lin_exe: PathBuf, expected_stamp: &str, has_lld: bool) -> ToolchainStatus {
    if !root.is_dir() {
        return ToolchainStatus::Unusable { root, reason: "the directory does not exist".to_string() };
    }
    let missing: Vec<&str> = REQUIRED_SYSROOT_FILES
        .iter()
        .copied()
        .filter(|f| !root.join("sysroot").join(f).is_file())
        .collect();
    if !missing.is_empty() {
        return ToolchainStatus::Unusable {
            root,
            reason: format!("it is incomplete (missing sysroot/{})", missing.join(", sysroot/")),
        };
    }
    let stamp = std::fs::read_to_string(root.join("STAMP")).unwrap_or_default();
    let stamp = stamp.trim();
    if stamp != expected_stamp {
        return ToolchainStatus::Unusable {
            root,
            reason: format!(
                "it was built for a different version of Lin (toolchain stamp `{}`, this lin is `{}`)",
                if stamp.is_empty() { "<none>" } else { stamp },
                expected_stamp
            ),
        };
    }
    if !has_lld {
        return ToolchainStatus::Unusable {
            root,
            reason: "this lin binary was built without the embedded linker (`embedded-lld` feature)".to_string(),
        };
    }
    ToolchainStatus::Found(BundledToolchain { root, lin_exe })
}

/// Locate the bundled toolchain: `$LIN_TOOLCHAIN_DIR` if set (authoritative: problems are
/// reported, never skipped over), else `<dir of the lin executable>/toolchain`. `current_exe`
/// resolves symlinks on Linux, so a `lin` symlinked onto PATH still finds its toolchain.
pub(crate) fn find_bundled_toolchain() -> ToolchainStatus {
    if !cfg!(target_os = "linux") {
        return ToolchainStatus::NotInstalled;
    }
    let lin_exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return ToolchainStatus::NotInstalled,
    };
    if let Some(dir) = std::env::var_os("LIN_TOOLCHAIN_DIR") {
        if !dir.is_empty() {
            return check_toolchain(PathBuf::from(dir), lin_exe, RUNTIME_STAMP, embedded_lld_available());
        }
    }
    let root = match lin_exe.parent() {
        Some(d) => d.join("toolchain"),
        None => return ToolchainStatus::NotInstalled,
    };
    if !root.exists() {
        return ToolchainStatus::NotInstalled;
    }
    check_toolchain(root, lin_exe, RUNTIME_STAMP, embedded_lld_available())
}

/// The user's linker preference, from `LIN_LINKER`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkerPref {
    Auto,
    Bundled,
    System,
}

pub(crate) fn linker_pref_from_env() -> Result<LinkerPref, String> {
    match std::env::var("LIN_LINKER") {
        Err(_) => Ok(LinkerPref::Auto),
        Ok(v) => parse_linker_pref(&v),
    }
}

fn parse_linker_pref(v: &str) -> Result<LinkerPref, String> {
    match v.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Ok(LinkerPref::Auto),
        "bundled" => Ok(LinkerPref::Bundled),
        "system" | "cc" => Ok(LinkerPref::System),
        other => Err(format!(
            "could not build your program: LIN_LINKER is set to `{}`, expected `bundled`, `system` or `auto`",
            other
        )),
    }
}

/// Where lld-22 lives when its package is installed but not on `PATH`.
const LLVM_BIN: &str = "/usr/lib/llvm-22/bin";

/// An installed `ld.lld` for a system `cc` link: the first on `PATH`, else lld-22's own folder.
pub(crate) fn find_system_lld() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain([PathBuf::from(LLVM_BIN)])
        .map(|dir| dir.join("ld.lld"))
        .find(|p| p.is_file())
}

/// `cc` with the arguments of `cmd`, linking with `lld`. The driver finds one on `PATH` by itself.
pub(crate) fn link_with_lld(cmd: &Command, lld: &Path) -> Command {
    let mut with = Command::new(cmd.get_program());
    if let Some(dir) = lld.parent().filter(|d| *d == Path::new(LLVM_BIN)) {
        with.arg(format!("-B{}", dir.display()));
    }
    with.arg("-fuse-ld=lld").args(cmd.get_args());
    with
}

/// Which link path a build takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinkerChoice {
    Bundled(BundledToolchain),
    /// The system `cc`. `bundled_problem` explains why an installed bundled toolchain was not used
    /// (shown as a warning, and in the error if `cc` is missing too).
    System { bundled_problem: Option<String> },
}

fn unusable_message(root: &Path, reason: &str) -> String {
    format!("Lin's bundled build toolchain at {} cannot be used: {}", root.display(), reason)
}

/// Decide between the bundled toolchain and the system `cc`.
///
/// * `system_reason` is `Some(why)` when this build needs the system toolchain (coverage/PGO
///   instrumentation, user `import foreign` libraries, an explicit `LIN_RUNTIME_LIB`).
/// * `Auto` (the default) uses the bundled toolchain when it is installed and usable and the build
///   doesn't need the system one; otherwise the system `cc` (always the case off Linux).
/// * `Bundled` is strict: it errors rather than silently falling back.
pub(crate) fn choose_linker(
    pref: LinkerPref,
    is_linux: bool,
    system_reason: Option<&str>,
    status: ToolchainStatus,
) -> Result<LinkerChoice, String> {
    match pref {
        LinkerPref::System => Ok(LinkerChoice::System { bundled_problem: None }),
        LinkerPref::Bundled => {
            if !is_linux {
                return Err("could not build your program: LIN_LINKER=bundled is only supported on Linux".to_string());
            }
            if let Some(why) = system_reason {
                return Err(format!(
                    "could not build your program: LIN_LINKER=bundled cannot be used because {}; \
unset LIN_LINKER (or set it to `system`) and make sure a system C compiler is installed",
                    why
                ));
            }
            match status {
                ToolchainStatus::Found(tc) => Ok(LinkerChoice::Bundled(tc)),
                ToolchainStatus::NotInstalled => Err(
                    "could not build your program: LIN_LINKER=bundled is set but no bundled toolchain \
was found (looked in $LIN_TOOLCHAIN_DIR and the `toolchain` directory next to the lin executable)"
                        .to_string(),
                ),
                ToolchainStatus::Unusable { root, reason } => Err(format!(
                    "could not build your program: {}. Reinstall Lin (or rebuild it with scripts/build-toolchain.sh)",
                    unusable_message(&root, &reason)
                )),
            }
        }
        LinkerPref::Auto => {
            if !is_linux || system_reason.is_some() {
                return Ok(LinkerChoice::System { bundled_problem: None });
            }
            Ok(match status {
                ToolchainStatus::Found(tc) => LinkerChoice::Bundled(tc),
                ToolchainStatus::NotInstalled => LinkerChoice::System { bundled_problem: None },
                ToolchainStatus::Unusable { root, reason } => {
                    LinkerChoice::System { bundled_problem: Some(unusable_message(&root, &reason)) }
                }
            })
        }
    }
}

/// User-facing message for "the system link driver could not be started at all" (typically: no
/// `cc` installed). `system_reason` explains why the system toolchain was required, and
/// `bundled_problem` why the bundled one wasn't used, when either applies.
pub(crate) fn missing_system_toolchain_message(
    driver: &str,
    system_reason: Option<&str>,
    bundled_problem: Option<&str>,
) -> String {
    let install = if cfg!(target_os = "macos") {
        "install the Xcode Command Line Tools (`xcode-select --install`)"
    } else if driver.starts_with("clang") {
        "install clang (e.g. `sudo apt install clang` on Debian/Ubuntu)"
    } else {
        "install gcc or clang (e.g. `sudo apt install build-essential` on Debian/Ubuntu)"
    };
    let mut msg = format!(
        "could not build your program: no C compiler was found (`{}` is not installed or not on your PATH)",
        driver
    );
    match system_reason {
        Some(why) => msg.push_str(&format!(".\nThis program needs one because {}: {}", why, install)),
        None => msg.push_str(&format!(". To fix this, {}", install)),
    }
    if let Some(problem) = bundled_problem {
        msg.push_str(&format!(".\n{}. Reinstalling Lin restores it", problem));
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tc() -> BundledToolchain {
        BundledToolchain { root: PathBuf::from("/opt/lin/toolchain"), lin_exe: PathBuf::from("/opt/lin/lin") }
    }

    fn unusable() -> ToolchainStatus {
        ToolchainStatus::Unusable { root: PathBuf::from("/opt/lin/toolchain"), reason: "it is incomplete (missing sysroot/libc.a)".into() }
    }

    #[test]
    fn parse_pref() {
        assert_eq!(parse_linker_pref("bundled").unwrap(), LinkerPref::Bundled);
        assert_eq!(parse_linker_pref("SYSTEM").unwrap(), LinkerPref::System);
        assert_eq!(parse_linker_pref("cc").unwrap(), LinkerPref::System);
        assert_eq!(parse_linker_pref("").unwrap(), LinkerPref::Auto);
        assert_eq!(parse_linker_pref("auto").unwrap(), LinkerPref::Auto);
        assert!(parse_linker_pref("gold").is_err());
    }

    #[test]
    fn auto_prefers_bundled_on_linux() {
        assert_eq!(
            choose_linker(LinkerPref::Auto, true, None, ToolchainStatus::Found(tc())).unwrap(),
            LinkerChoice::Bundled(tc())
        );
    }

    #[test]
    fn auto_falls_back_to_system() {
        let plain = LinkerChoice::System { bundled_problem: None };
        assert_eq!(choose_linker(LinkerPref::Auto, true, None, ToolchainStatus::NotInstalled).unwrap(), plain);
        assert_eq!(choose_linker(LinkerPref::Auto, false, None, ToolchainStatus::Found(tc())).unwrap(), plain);
        assert_eq!(
            choose_linker(LinkerPref::Auto, true, Some("it links foreign libraries"), ToolchainStatus::Found(tc())).unwrap(),
            plain
        );
    }

    #[test]
    fn auto_reports_unusable_toolchain() {
        match choose_linker(LinkerPref::Auto, true, None, unusable()).unwrap() {
            LinkerChoice::System { bundled_problem: Some(p) } => assert!(p.contains("missing sysroot/libc.a"), "{p}"),
            other => panic!("expected system with a problem note, got {other:?}"),
        }
    }

    #[test]
    fn system_pref_always_system() {
        assert_eq!(
            choose_linker(LinkerPref::System, true, None, ToolchainStatus::Found(tc())).unwrap(),
            LinkerChoice::System { bundled_problem: None }
        );
    }

    #[test]
    fn bundled_pref_is_strict() {
        assert!(choose_linker(LinkerPref::Bundled, true, None, ToolchainStatus::NotInstalled).is_err());
        assert!(choose_linker(LinkerPref::Bundled, false, None, ToolchainStatus::Found(tc())).is_err());
        let err = choose_linker(LinkerPref::Bundled, true, Some("it links foreign libraries"), ToolchainStatus::Found(tc()))
            .unwrap_err();
        assert!(err.contains("foreign libraries"), "{err}");
        let err = choose_linker(LinkerPref::Bundled, true, None, unusable()).unwrap_err();
        assert!(err.contains("missing sysroot/libc.a") && err.contains("Reinstall"), "{err}");
        assert_eq!(
            choose_linker(LinkerPref::Bundled, true, None, ToolchainStatus::Found(tc())).unwrap(),
            LinkerChoice::Bundled(tc())
        );
    }

    #[test]
    fn check_toolchain_reports_problems() {
        let dir = std::env::temp_dir().join(format!("lin_tc_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let exe = PathBuf::from("/opt/lin/lin");
        // Missing directory.
        assert!(matches!(check_toolchain(dir.clone(), exe.clone(), "1+a", true), ToolchainStatus::Unusable { .. }));
        // Incomplete.
        std::fs::create_dir_all(dir.join("sysroot")).unwrap();
        match check_toolchain(dir.clone(), exe.clone(), "1+a", true) {
            ToolchainStatus::Unusable { reason, .. } => assert!(reason.contains("missing sysroot/crt1.o"), "{reason}"),
            other => panic!("{other:?}"),
        }
        for f in REQUIRED_SYSROOT_FILES {
            std::fs::write(dir.join("sysroot").join(f), b"").unwrap();
        }
        // Stale stamp.
        std::fs::write(dir.join("STAMP"), "1+b\n").unwrap();
        match check_toolchain(dir.clone(), exe.clone(), "1+a", true) {
            ToolchainStatus::Unusable { reason, .. } => assert!(reason.contains("different version"), "{reason}"),
            other => panic!("{other:?}"),
        }
        // Matching stamp, but no embedded linker.
        std::fs::write(dir.join("STAMP"), "1+a\n").unwrap();
        assert!(matches!(check_toolchain(dir.clone(), exe.clone(), "1+a", false), ToolchainStatus::Unusable { .. }));
        // All good.
        assert!(matches!(check_toolchain(dir.clone(), exe, "1+a", true), ToolchainStatus::Found(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_toolchain_message_is_actionable() {
        let msg = missing_system_toolchain_message("cc", None, None);
        assert!(msg.contains("no C compiler was found"), "{msg}");
        assert!(!msg.contains("os error"), "{msg}");
        let msg = missing_system_toolchain_message("cc", Some("it links `import foreign` libraries"), None);
        assert!(msg.contains("import foreign"), "{msg}");
        let msg = missing_system_toolchain_message("cc", None, Some("Lin's bundled build toolchain at /x cannot be used: y"));
        assert!(msg.contains("cannot be used: y"), "{msg}");
        if !cfg!(target_os = "macos") {
            let msg = missing_system_toolchain_message("clang", Some("coverage needs clang"), None);
            assert!(msg.contains("install clang") && !msg.contains("gcc"), "{msg}");
        }
    }

    #[test]
    fn link_command_shape() {
        let cmd = tc().link_command(&["/tmp/a.o".into(), "/tmp/a2.o".into()], Path::new("/tmp/a"), false);
        assert_eq!(cmd.get_program(), std::ffi::OsStr::new("/opt/lin/lin"));
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[0], LLD_SUBCOMMAND);
        assert!(args.contains(&"-static".to_string()));
        let pos = |needle: &str| args.iter().position(|a| a.ends_with(needle)).unwrap();
        // crt start objects before the program, end objects last, archives grouped in between.
        assert!(pos("crt1.o") < pos("a.o"));
        assert!(pos("a.o") < pos("a2.o"));
        assert!(pos("a2.o") < pos("--start-group"));
        assert!(pos("--start-group") < pos("liblin_runtime.a"));
        assert!(pos("libc.a") < pos("--end-group"));
        assert!(pos("--end-group") < pos("crtend.o"));
        assert_eq!(args.last().unwrap(), "/opt/lin/toolchain/sysroot/crtn.o");
        assert!(!args.iter().any(|a| a.ends_with("liblin_runtime_shared.a")));
    }

    #[test]
    fn link_command_selects_the_shared_runtime_for_a_threaded_program() {
        let cmd = tc().link_command(&["/tmp/a.o".into()], Path::new("/tmp/a"), true);
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.contains(&"/opt/lin/toolchain/sysroot/liblin_runtime_shared.a".to_string()));
        assert!(!args.contains(&"/opt/lin/toolchain/sysroot/liblin_runtime.a".to_string()));
    }
}
