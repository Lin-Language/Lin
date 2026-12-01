//! Bundled Linux link toolchain (ADR-089).
//!
//! On Linux, `lin build` can link user programs WITHOUT a system C compiler by using a
//! self-contained toolchain shipped next to the `lin` binary: `ld.lld` (rustup's `rust-lld`) plus
//! a static musl sysroot (crt objects, `libc.a`, `libunwind.a`) and a musl build of
//! `liblin_runtime.a`. The output is a fully static executable (no `PT_INTERP`, no shared-library
//! dependencies), so it also runs on any Linux of the same architecture regardless of its libc.
//!
//! Layout (assembled by `scripts/build-toolchain.sh`):
//!
//! ```text
//! <toolchain>/
//!   bin/ld.lld                 lld multi-call binary (GNU flavour)
//!   lib/                       shared libraries ld.lld itself needs (e.g. libLLVM.so.*); may be empty
//!   sysroot/crt1.o crti.o crtn.o crtbegin.o crtend.o libc.a libunwind.a
//!   sysroot/liblin_runtime.a   lin-runtime built for <arch>-unknown-linux-musl
//!   LICENSES/                  licence notices for the bundled components
//! ```
//!
//! Discovery: `$LIN_TOOLCHAIN_DIR` if set, else `<dir of the lin executable>/toolchain`.
//! Selection: `$LIN_LINKER=bundled|system|auto` (default `auto`), see [`choose_linker`].

use std::path::{Path, PathBuf};
use std::process::Command;

/// Files that must be present in `<toolchain>/sysroot` for the toolchain to be usable.
const REQUIRED_SYSROOT_FILES: &[&str] = &[
    "crt1.o",
    "crti.o",
    "crtn.o",
    "crtbegin.o",
    "crtend.o",
    "libc.a",
    "libunwind.a",
    "liblin_runtime.a",
];

/// A located, complete bundled toolchain directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BundledToolchain {
    pub root: PathBuf,
}

impl BundledToolchain {
    pub fn linker(&self) -> PathBuf {
        self.root.join("bin").join("ld.lld")
    }

    pub fn lib_dir(&self) -> PathBuf {
        self.root.join("lib")
    }

    pub fn sysroot_file(&self, name: &str) -> PathBuf {
        self.root.join("sysroot").join(name)
    }

    pub fn runtime_lib(&self) -> PathBuf {
        self.sysroot_file("liblin_runtime.a")
    }

    /// Whether every file the bundled link needs is present.
    pub fn is_complete(&self) -> bool {
        self.linker().is_file() && REQUIRED_SYSROOT_FILES.iter().all(|f| self.sysroot_file(f).is_file())
    }

    /// Build the `ld.lld` invocation that links `obj` into a fully static musl executable.
    pub fn link_command(&self, obj: &Path, output: &Path) -> Command {
        let mut cmd = Command::new(self.linker());
        // `-flavor gnu` selects lld's ELF driver regardless of the binary's file name (rust-lld is
        // the multi-call `lld` and otherwise picks the flavour from argv[0]). Must come first.
        cmd.arg("-flavor").arg("gnu");
        cmd.arg("-static")
            .arg("--no-pie")
            // Rust's unwinder (panics, backtraces) needs the eh_frame lookup table.
            .arg("--eh-frame-hdr")
            .arg("-z")
            .arg("noexecstack")
            .arg("--build-id")
            // See the long comment on `--gc-sections` in `link()`: same rationale.
            .arg("--gc-sections")
            .arg("-o")
            .arg(output);
        cmd.arg(self.sysroot_file("crt1.o"))
            .arg(self.sysroot_file("crti.o"))
            .arg(self.sysroot_file("crtbegin.o"));
        cmd.arg(obj);
        // One group so the archives can reference each other in any direction (e.g. musl's libc.a
        // needing a compiler-builtins helper that lives in the runtime archive). musl's libc.a
        // also provides libm, so there is no separate -lm.
        cmd.arg("--start-group")
            .arg(self.runtime_lib())
            .arg(self.sysroot_file("libunwind.a"))
            .arg(self.sysroot_file("libc.a"))
            .arg("--end-group");
        cmd.arg(self.sysroot_file("crtend.o")).arg(self.sysroot_file("crtn.o"));

        // ld.lld may be dynamically linked against a bundled libLLVM; let the loader find it.
        let lib_dir = self.lib_dir();
        if lib_dir.is_dir() {
            let mut value = std::ffi::OsString::from(lib_dir.as_os_str());
            if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH") {
                if !existing.is_empty() {
                    value.push(":");
                    value.push(existing);
                }
            }
            cmd.env("LD_LIBRARY_PATH", value);
        }
        cmd
    }
}

/// Locate the bundled toolchain. Returns `None` off Linux, or if no complete toolchain exists.
pub(crate) fn find_bundled_toolchain() -> Option<BundledToolchain> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    // An explicit override is authoritative: if it points somewhere incomplete we do NOT silently
    // fall through to another location.
    if let Some(dir) = std::env::var_os("LIN_TOOLCHAIN_DIR") {
        if !dir.is_empty() {
            let tc = BundledToolchain { root: PathBuf::from(dir) };
            return if tc.is_complete() { Some(tc) } else { None };
        }
    }
    // Next to the running executable. `current_exe` resolves symlinks on Linux, so a `lin`
    // symlinked onto PATH (install.sh, the VS Code "Install on PATH" command) still finds it.
    let exe = std::env::current_exe().ok()?;
    let tc = BundledToolchain { root: exe.parent()?.join("toolchain") };
    if tc.is_complete() {
        Some(tc)
    } else {
        None
    }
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

/// Which link path a build takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinkerChoice {
    Bundled(BundledToolchain),
    System,
}

/// Decide between the bundled toolchain and the system `cc`.
///
/// * `system_reason` is `Some(why)` when this particular build needs the system toolchain
///   (coverage/PGO instrumentation, or user `import foreign` libraries — a static musl binary
///   cannot link glibc shared libraries or arbitrary host archives).
/// * `Auto` (the default) uses the bundled toolchain when one is installed and the build doesn't
///   need the system one; otherwise the system `cc` (the historical behaviour, and always the
///   behaviour off Linux).
/// * `Bundled` is strict: it errors rather than silently falling back.
pub(crate) fn choose_linker(
    pref: LinkerPref,
    is_linux: bool,
    system_reason: Option<&str>,
    bundled: Option<BundledToolchain>,
) -> Result<LinkerChoice, String> {
    match pref {
        LinkerPref::System => Ok(LinkerChoice::System),
        LinkerPref::Bundled => {
            if !is_linux {
                return Err("could not build your program: LIN_LINKER=bundled is only supported on Linux".to_string());
            }
            if let Some(why) = system_reason {
                return Err(format!(
                    "could not build your program: LIN_LINKER=bundled cannot be used because {}; \
unset LIN_LINKER (or set it to `system`) and make sure gcc or clang is installed",
                    why
                ));
            }
            match bundled {
                Some(tc) => Ok(LinkerChoice::Bundled(tc)),
                None => Err(
                    "could not build your program: LIN_LINKER=bundled is set but no bundled toolchain \
was found (looked in $LIN_TOOLCHAIN_DIR and the `toolchain` directory next to the lin executable)"
                        .to_string(),
                ),
            }
        }
        LinkerPref::Auto => {
            if !is_linux || system_reason.is_some() {
                return Ok(LinkerChoice::System);
            }
            Ok(bundled.map(LinkerChoice::Bundled).unwrap_or(LinkerChoice::System))
        }
    }
}

/// User-facing message for "the system link driver could not be started at all" (typically: no
/// `cc` installed). `system_reason` explains why the system toolchain was needed, if it was forced.
pub(crate) fn missing_system_toolchain_message(driver: &str, system_reason: Option<&str>) -> String {
    let install = if cfg!(target_os = "macos") {
        "install the Xcode Command Line Tools (`xcode-select --install`)"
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
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tc() -> BundledToolchain {
        BundledToolchain { root: PathBuf::from("/opt/lin/toolchain") }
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
            choose_linker(LinkerPref::Auto, true, None, Some(tc())).unwrap(),
            LinkerChoice::Bundled(tc())
        );
    }

    #[test]
    fn auto_falls_back_to_system() {
        // No toolchain installed.
        assert_eq!(choose_linker(LinkerPref::Auto, true, None, None).unwrap(), LinkerChoice::System);
        // Not Linux.
        assert_eq!(choose_linker(LinkerPref::Auto, false, None, Some(tc())).unwrap(), LinkerChoice::System);
        // Build needs the system toolchain (foreign libs / coverage).
        assert_eq!(
            choose_linker(LinkerPref::Auto, true, Some("it links foreign libraries"), Some(tc())).unwrap(),
            LinkerChoice::System
        );
    }

    #[test]
    fn system_pref_always_system() {
        assert_eq!(choose_linker(LinkerPref::System, true, None, Some(tc())).unwrap(), LinkerChoice::System);
    }

    #[test]
    fn bundled_pref_is_strict() {
        assert!(choose_linker(LinkerPref::Bundled, true, None, None).is_err());
        assert!(choose_linker(LinkerPref::Bundled, false, None, Some(tc())).is_err());
        let err = choose_linker(LinkerPref::Bundled, true, Some("it links foreign libraries"), Some(tc())).unwrap_err();
        assert!(err.contains("foreign libraries"), "{err}");
        assert_eq!(
            choose_linker(LinkerPref::Bundled, true, None, Some(tc())).unwrap(),
            LinkerChoice::Bundled(tc())
        );
    }

    #[test]
    fn missing_toolchain_message_is_actionable() {
        let msg = missing_system_toolchain_message("cc", None);
        assert!(msg.contains("no C compiler was found"), "{msg}");
        assert!(!msg.contains("os error"), "{msg}");
        let msg = missing_system_toolchain_message("cc", Some("it links `import foreign` libraries"));
        assert!(msg.contains("import foreign"), "{msg}");
    }

    #[test]
    fn link_command_shape() {
        let cmd = tc().link_command(Path::new("/tmp/a.o"), Path::new("/tmp/a"));
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(&args[..2], &["-flavor".to_string(), "gnu".to_string()]);
        assert!(args.contains(&"-static".to_string()));
        let pos = |needle: &str| args.iter().position(|a| a.ends_with(needle)).unwrap();
        // crt start objects before the program, end objects last, archives grouped in between.
        assert!(pos("crt1.o") < pos("a.o"));
        assert!(pos("a.o") < pos("--start-group"));
        assert!(pos("--start-group") < pos("liblin_runtime.a"));
        assert!(pos("libc.a") < pos("--end-group"));
        assert!(pos("--end-group") < pos("crtend.o"));
        assert_eq!(args.last().unwrap(), "/opt/lin/toolchain/sysroot/crtn.o");
    }
}
