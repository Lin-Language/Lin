//! `lin update` / `lin version [<X.Y.Z>|latest]` — self-update the running lin install.
//!
//! Mirrors `install.sh` (the source of truth for artifact names and the install layout): a
//! release tarball `lin-<os>-<arch>.tar.gz` holds `lin`, `lin-lsp`, `liblin_runtime.a` and (Linux)
//! a `toolchain/` dir, all installed side by side in one lib dir (default `/usr/local/lib/lin`)
//! with `lin` symlinked onto PATH. The update replaces every co-located file of the install the
//! running binary belongs to (`current_exe`, symlinks resolved).
//!
//! HTTP is done by shelling out to `curl` + `tar`, exactly like `install.sh`: both are already
//! prerequisites of installing lin, and it keeps a TLS stack + tar/gzip crates out of the `lin`
//! binary for a command that runs once in a blue moon.
//!
//! "latest" always means the newest *stable* release (GitHub's `releases/latest`, which skips
//! prereleases) — never the rolling bleeding-edge prerelease that is literally tagged `latest`.
//! The resolved tag must look like `vX.Y.Z`, so that tag can never be selected.

use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};

const REPO: &str = "Lin-Language/Lin";
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Everything a release tarball installs into the lib dir (see install.sh / build-binaries.yml).
const INSTALL_ENTRIES: &[&str] = &["lin", "lin-lsp", "liblin_runtime.a", "toolchain"];
/// Entries a tarball must contain to be considered intact (`toolchain` is Linux-only).
const REQUIRED_ENTRIES: &[&str] = &["lin", "lin-lsp", "liblin_runtime.a"];

#[derive(clap::Args)]
pub struct UpdateArgs {}

#[derive(clap::Args)]
pub struct VersionArgs {
    /// Release to switch to: `X.Y.Z`, `vX.Y.Z`, or `latest` (newest stable). Omit to print the
    /// current version.
    pub version: Option<String>,
}

/// What the user asked to install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The newest stable release.
    Latest,
    /// An exact version, without the leading `v` (e.g. `1.3.0`).
    Exact(String),
}

pub fn run_update(_args: &UpdateArgs) {
    exit_on_err(update_to(Target::Latest, "lin update"));
}

pub fn run_version(args: &VersionArgs) {
    match &args.version {
        None => println!("lin {CURRENT_VERSION}"),
        Some(v) => {
            let target = match parse_version_arg(v) {
                Ok(t) => t,
                Err(e) => exit_on_err(Err(e)),
            };
            let invocation = format!("lin version {}", v.trim());
            exit_on_err(update_to(target, &invocation));
        }
    }
}

fn exit_on_err(r: Result<(), String>) -> ! {
    match r {
        Ok(()) => process::exit(0),
        Err(e) => {
            eprintln!("error: {e}");
            process::exit(1);
        }
    }
}

// ---- pure helpers (unit tested) -------------------------------------------------------------

/// `X.Y.Z` (optionally with a `-pre` suffix), no leading `v`.
fn is_version(s: &str) -> bool {
    let core = s.split_once('-').map_or(s, |(c, pre)| {
        if pre.is_empty() || !pre.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
            return "";
        }
        c
    });
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// Parse the argument of `lin version <arg>`: `latest`, `X.Y.Z` or `vX.Y.Z`.
pub fn parse_version_arg(arg: &str) -> Result<Target, String> {
    let arg = arg.trim();
    if arg.eq_ignore_ascii_case("latest") {
        return Ok(Target::Latest);
    }
    let bare = arg.strip_prefix('v').or_else(|| arg.strip_prefix('V')).unwrap_or(arg);
    if is_version(bare) {
        Ok(Target::Exact(bare.to_string()))
    } else {
        Err(format!("'{arg}' is not a version: expected X.Y.Z, vX.Y.Z or `latest` (e.g. `lin version 1.3.0`)"))
    }
}

/// The git tag of a release version: `1.3.0` → `v1.3.0`.
pub fn tag_for(version: &str) -> String {
    format!("v{version}")
}

/// Turn a stable-release tag (`vX.Y.Z`) into its version, refusing anything else — in
/// particular the rolling prerelease's literal `latest` tag.
fn version_from_stable_tag(tag: &str) -> Result<String, String> {
    match tag.strip_prefix('v') {
        Some(v) if is_version(v) => Ok(v.to_string()),
        _ => Err(format!("GitHub reported '{tag}' as the newest release, which is not a stable vX.Y.Z tag")),
    }
}

/// Extract the newest stable version from a GitHub `GET /repos/:repo/releases/latest` response.
/// That endpoint already excludes prereleases and drafts; we re-check both defensively.
pub fn parse_latest_release_json(body: &str) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("unexpected response from the GitHub API: {e}"))?;
    if v.get("prerelease").and_then(|p| p.as_bool()) == Some(true) || v.get("draft").and_then(|p| p.as_bool()) == Some(true) {
        return Err("GitHub reported a prerelease as the newest stable release".into());
    }
    let tag = v
        .get("tag_name")
        .and_then(|t| t.as_str())
        .ok_or_else(|| "unexpected response from the GitHub API: no tag_name".to_string())?;
    version_from_stable_tag(tag)
}

/// Extract the newest stable version from the redirect target of
/// `https://github.com/:repo/releases/latest` (`…/releases/tag/vX.Y.Z`).
pub fn parse_latest_redirect(location: &str) -> Result<String, String> {
    let tag = location
        .trim()
        .split_once("/releases/tag/")
        .map(|(_, t)| t.trim_end_matches('/'))
        .ok_or_else(|| format!("unexpected redirect from GitHub: '{}'", location.trim()))?;
    version_from_stable_tag(tag)
}

/// The release artifact name for a platform (`std::env::consts::{OS, ARCH}` values). Must match
/// install.sh and `.github/workflows/build-binaries.yml`.
pub fn artifact_name(os: &str, arch: &str) -> Result<&'static str, String> {
    match (os, arch) {
        ("linux", "x86_64") => Ok("lin-linux-x86_64"),
        ("linux", "aarch64") => Ok("lin-linux-arm64"),
        ("macos", "aarch64") => Ok("lin-macos-arm64"),
        ("linux", _) => Err(format!(
            "unsupported Linux architecture '{arch}' (only x86_64 and arm64 have a prebuilt binary — build from source instead)"
        )),
        ("macos", _) => Err(format!(
            "unsupported macOS architecture '{arch}' (only Apple Silicon has a prebuilt binary — build from source instead)"
        )),
        _ => Err(format!("unsupported OS '{os}' (prebuilt releases exist for Linux x86_64/arm64 and macOS arm64)")),
    }
}

pub fn download_url(tag: &str, artifact: &str) -> String {
    format!("https://github.com/{REPO}/releases/download/{tag}/{artifact}.tar.gz")
}

/// Where the running binary lives, as far as self-update is concerned.
#[derive(Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// A cargo build (`…/target/{debug,release}/lin`): update with git + cargo instead.
    DevBuild,
    /// The copy bundled in the VS Code extension: it is versioned with the extension.
    VsCodeExtension,
    /// A regular install: the dir holding `lin` and its co-located files.
    Install(PathBuf),
}

/// Classify a (symlink-resolved) path of the running `lin` executable.
pub fn classify_install(exe: &Path) -> InstallKind {
    let comps: Vec<String> = exe.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    if comps.iter().any(|c| c.to_ascii_lowercase().starts_with("linusn.lin-lang")) {
        return InstallKind::VsCodeExtension;
    }
    // cargo: target/{debug,release}/lin, target/<triple>/{debug,release}/lin, …/deps/lin-<hash>.
    if let Some(t) = comps.iter().rposition(|c| c == "target") {
        let rest = &comps[t + 1..comps.len().saturating_sub(1)];
        if !rest.is_empty() && rest.len() <= 3 && rest.iter().any(|c| c == "debug" || c == "release") {
            return InstallKind::DevBuild;
        }
    }
    InstallKind::Install(exe.parent().map(Path::to_path_buf).unwrap_or_default())
}

// ---- the update itself ----------------------------------------------------------------------

fn update_to(target: Target, invocation: &str) -> Result<(), String> {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| format!("cannot locate the running lin executable: {e}"))?;
    let install_dir = match classify_install(&exe) {
        InstallKind::DevBuild => {
            return Err(format!(
                "{} is a development build (under a cargo target/ dir); update it with `git pull && cargo build` instead",
                exe.display()
            ))
        }
        InstallKind::VsCodeExtension => {
            return Err(format!(
                "{} is the copy bundled with the Lin VS Code extension; update the extension instead (it ships its own lin, versioned with the extension)",
                exe.display()
            ))
        }
        InstallKind::Install(dir) => dir,
    };
    if !install_dir.join("liblin_runtime.a").is_file() {
        return Err(format!(
            "{} has no liblin_runtime.a beside it, so it doesn't look like an install made by install.sh; \
             reinstall with: curl -fsSL https://raw.githubusercontent.com/{REPO}/master/install.sh | sh",
            install_dir.display()
        ));
    }
    let artifact = artifact_name(std::env::consts::OS, std::env::consts::ARCH)?;
    for tool in ["curl", "tar"] {
        if !tool_available(tool) {
            return Err(format!("{tool} is required but was not found on your $PATH"));
        }
    }

    let version = match target {
        Target::Exact(v) => v,
        Target::Latest => {
            eprintln!("==> checking for the newest stable release");
            resolve_latest_stable()?
        }
    };
    if version == CURRENT_VERSION {
        println!("lin {CURRENT_VERSION} is already installed ({})", install_dir.display());
        return Ok(());
    }

    // Staging dir inside the install dir: same filesystem, so the final swap is plain renames.
    let staging = tempfile::Builder::new().prefix(".lin-update-").tempdir_in(&install_dir).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            format!("no write access to {}; re-run with elevated permissions: sudo {invocation}", install_dir.display())
        } else {
            format!("cannot create a staging dir in {}: {e}", install_dir.display())
        }
    })?;
    let new_dir = staging.path().join("new");
    let old_dir = staging.path().join("old");
    std::fs::create_dir(&new_dir).and_then(|_| std::fs::create_dir(&old_dir)).map_err(|e| e.to_string())?;

    let tag = tag_for(&version);
    let tarball = staging.path().join("lin.tar.gz");
    eprintln!("==> downloading {artifact} ({tag})");
    download(&download_url(&tag, artifact), &tarball, &tag, artifact)?;

    eprintln!("==> extracting");
    let st = Command::new("tar")
        .arg("-xzf")
        .arg(&tarball)
        .arg("-C")
        .arg(&new_dir)
        .status()
        .map_err(|e| format!("failed to run tar: {e}"))?;
    if !st.success() {
        return Err("failed to extract the release archive — it may be corrupt; try again".into());
    }
    for f in REQUIRED_ENTRIES {
        if !new_dir.join(f).exists() {
            return Err(format!("the release archive is missing '{f}' — it may be corrupt; try again"));
        }
    }

    eprintln!("==> verifying");
    let out = Command::new(new_dir.join("lin"))
        .arg("--version")
        .output()
        .map_err(|e| format!("the downloaded lin failed to run: {e}"))?;
    let reported = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || reported != format!("lin {version}") {
        return Err(format!(
            "the downloaded lin reports '{reported}', expected 'lin {version}'; the existing install was left untouched"
        ));
    }

    swap_install(&install_dir, &new_dir, &old_dir).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            format!("no write access to {}; re-run with elevated permissions: sudo {invocation}", install_dir.display())
        } else {
            format!("failed to replace the install in {} ({e}); the previous install was restored", install_dir.display())
        }
    })?;
    // `staging` (now holding the old files) is removed on drop.
    println!("lin {CURRENT_VERSION} → {version} ({})", install_dir.display());
    Ok(())
}

fn tool_available(tool: &str) -> bool {
    Command::new(tool).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
}

/// Newest stable release: the GitHub API's `releases/latest` (excludes prereleases), falling
/// back to the `github.com/…/releases/latest` redirect (what install.sh relies on) if the API is
/// unavailable, e.g. rate-limited.
fn resolve_latest_stable() -> Result<String, String> {
    let api = Command::new("curl")
        .args(["-fsSL", "--max-time", "30", "-H", "Accept: application/vnd.github+json"])
        .arg(format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if api.status.success() {
        if let Ok(v) = parse_latest_release_json(&String::from_utf8_lossy(&api.stdout)) {
            return Ok(v);
        }
    }
    let redirect = Command::new("curl")
        .args(["-fsS", "--max-time", "30", "-o", "/dev/null", "-w", "%{redirect_url}"])
        .arg(format!("https://github.com/{REPO}/releases/latest"))
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if !redirect.status.success() {
        return Err(curl_failure("could not look up the newest release", redirect.status.code(), None));
    }
    parse_latest_redirect(&String::from_utf8_lossy(&redirect.stdout))
}

fn download(url: &str, dest: &Path, tag: &str, artifact: &str) -> Result<(), String> {
    use std::io::IsTerminal;
    let progress = if std::io::stderr().is_terminal() { "--progress-bar" } else { "-sS" };
    let st = Command::new("curl")
        .args(["-fSL", progress, "--connect-timeout", "30", "-o"])
        .arg(dest)
        .arg(url)
        .status()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if st.success() {
        return Ok(());
    }
    Err(curl_failure(&format!("download failed: {url}"), st.code(), Some((tag, artifact))))
}

/// A friendly message for a failed curl, keyed on its exit code.
fn curl_failure(what: &str, code: Option<i32>, release: Option<(&str, &str)>) -> String {
    match (code, release) {
        // 22: HTTP error (-f), i.e. 404 for an unknown tag / missing platform artifact.
        (Some(22), Some((tag, artifact))) => format!(
            "{what}\n       release {tag} was not found or has no {artifact} build — see https://github.com/{REPO}/releases for available versions"
        ),
        // 5/6: couldn't resolve proxy/host, 7: couldn't connect, 28: timeout, 35/60: TLS.
        (Some(5 | 6 | 7 | 28 | 35 | 60), _) => format!("{what}\n       could not reach github.com — check your network connection"),
        _ => what.to_string(),
    }
}

/// Swap the entries of `new_dir` into `install_dir`, moving the replaced (or now-absent, e.g. a
/// stale `toolchain/`) entries into `old_dir`. All three dirs are on one filesystem, so each step
/// is a rename; on failure every step taken so far is undone.
pub fn swap_install(install_dir: &Path, new_dir: &Path, old_dir: &Path) -> std::io::Result<()> {
    enum Step {
        MovedOld(&'static str),
        PlacedNew(&'static str),
    }
    let mut done: Vec<Step> = Vec::new();
    let result = (|| -> std::io::Result<()> {
        for &name in INSTALL_ENTRIES {
            let cur = install_dir.join(name);
            if cur.symlink_metadata().is_ok() {
                std::fs::rename(&cur, old_dir.join(name))?;
                done.push(Step::MovedOld(name));
            }
            let new = new_dir.join(name);
            if new.symlink_metadata().is_ok() {
                std::fs::rename(&new, &cur)?;
                done.push(Step::PlacedNew(name));
            }
        }
        Ok(())
    })();
    if result.is_err() {
        for step in done.into_iter().rev() {
            let _ = match step {
                Step::PlacedNew(n) => std::fs::rename(install_dir.join(n), new_dir.join(n)),
                Step::MovedOld(n) => std::fs::rename(old_dir.join(n), install_dir.join(n)),
            };
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_args_normalise() {
        assert_eq!(parse_version_arg("1.3.0"), Ok(Target::Exact("1.3.0".into())));
        assert_eq!(parse_version_arg("v1.3.0"), Ok(Target::Exact("1.3.0".into())));
        assert_eq!(parse_version_arg(" V10.20.30 "), Ok(Target::Exact("10.20.30".into())));
        assert_eq!(parse_version_arg("v2.0.0-rc.1"), Ok(Target::Exact("2.0.0-rc.1".into())));
        assert_eq!(parse_version_arg("latest"), Ok(Target::Latest));
        assert_eq!(parse_version_arg("LATEST"), Ok(Target::Latest));
        assert_eq!(tag_for("1.3.0"), "v1.3.0");
        for bad in ["", "v", "1.3", "1.3.0.1", "vlatest", "1.x.0", "v1.3.0-", "nightly", "1.3.0/../x"] {
            assert!(parse_version_arg(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn latest_resolves_to_newest_stable_not_the_rolling_prerelease() {
        let stable = r#"{"tag_name":"v1.3.0","prerelease":false,"draft":false}"#;
        assert_eq!(parse_latest_release_json(stable), Ok("1.3.0".into()));
        // The rolling bleeding-edge prerelease is literally tagged `latest`: never accept it.
        let rolling = r#"{"tag_name":"latest","prerelease":true,"draft":false}"#;
        assert!(parse_latest_release_json(rolling).is_err());
        let rolling_unflagged = r#"{"tag_name":"latest","prerelease":false}"#;
        assert!(parse_latest_release_json(rolling_unflagged).is_err());
        assert!(parse_latest_release_json(r#"{"tag_name":"v1.4.0","prerelease":true}"#).is_err());
        assert!(parse_latest_release_json(r#"{"message":"API rate limit exceeded"}"#).is_err());
        assert!(parse_latest_release_json("not json").is_err());

        assert_eq!(parse_latest_redirect("https://github.com/Lin-Language/Lin/releases/tag/v1.3.0\n"), Ok("1.3.0".into()));
        assert!(parse_latest_redirect("https://github.com/Lin-Language/Lin/releases/tag/latest").is_err());
        assert!(parse_latest_redirect("").is_err());
        assert!(parse_latest_redirect("https://github.com/Lin-Language/Lin/releases").is_err());
    }

    #[test]
    fn explicit_version_never_targets_the_latest_tag() {
        // `lin version latest` is the stable alias, so no version arg can yield the `latest` tag.
        assert_eq!(parse_version_arg("latest"), Ok(Target::Latest));
        assert!(parse_version_arg("vlatest").is_err());
    }

    #[test]
    fn artifact_names_match_install_sh() {
        assert_eq!(artifact_name("linux", "x86_64"), Ok("lin-linux-x86_64"));
        assert_eq!(artifact_name("linux", "aarch64"), Ok("lin-linux-arm64"));
        assert_eq!(artifact_name("macos", "aarch64"), Ok("lin-macos-arm64"));
        assert!(artifact_name("macos", "x86_64").unwrap_err().contains("Apple Silicon"));
        assert!(artifact_name("linux", "riscv64").unwrap_err().contains("riscv64"));
        assert!(artifact_name("windows", "x86_64").unwrap_err().contains("unsupported OS"));
        assert_eq!(
            download_url("v1.3.0", "lin-linux-x86_64"),
            "https://github.com/Lin-Language/Lin/releases/download/v1.3.0/lin-linux-x86_64.tar.gz"
        );
    }

    #[test]
    fn install_kind_detection() {
        use InstallKind::*;
        assert_eq!(classify_install(Path::new("/usr/local/lib/lin/lin")), Install(PathBuf::from("/usr/local/lib/lin")));
        assert_eq!(
            classify_install(Path::new("/home/u/.local/lib/lin/lin")),
            Install(PathBuf::from("/home/u/.local/lib/lin"))
        );
        assert_eq!(classify_install(Path::new("/home/u/Lin/target/debug/lin")), DevBuild);
        assert_eq!(classify_install(Path::new("/home/u/Lin/target/release/lin")), DevBuild);
        assert_eq!(classify_install(Path::new("/w/target/x86_64-unknown-linux-gnu/release/lin")), DevBuild);
        assert_eq!(classify_install(Path::new("/w/target/debug/deps/lin-0123abcd")), DevBuild);
        // A dir merely named `target` is not a cargo build.
        assert_eq!(classify_install(Path::new("/opt/target/lin/lin")), Install(PathBuf::from("/opt/target/lin")));
        assert_eq!(
            classify_install(Path::new("/home/u/.vscode-server/extensions/linusn.lin-lang-1.3.0-linux-x64/bin/linux-x64/lin")),
            VsCodeExtension
        );
        assert_eq!(
            classify_install(Path::new("/Users/u/.vscode/extensions/LinusN.lin-lang-1.3.0-darwin-arm64/bin/darwin-arm64/lin")),
            VsCodeExtension
        );
    }

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    #[test]
    fn swap_replaces_all_co_located_files() {
        let root = tempfile::tempdir().unwrap();
        let (install, new, old) = (root.path().join("lib"), root.path().join("new"), root.path().join("old"));
        std::fs::create_dir_all(&old).unwrap();
        for f in ["lin", "lin-lsp", "liblin_runtime.a", "toolchain/STAMP"] {
            write(&install.join(f), "old");
            write(&new.join(f), "new");
        }
        write(&install.join("unrelated"), "keep");
        swap_install(&install, &new, &old).unwrap();
        for f in ["lin", "lin-lsp", "liblin_runtime.a", "toolchain/STAMP"] {
            assert_eq!(std::fs::read_to_string(install.join(f)).unwrap(), "new", "{f}");
            assert_eq!(std::fs::read_to_string(old.join(f)).unwrap(), "old", "{f}");
        }
        assert_eq!(std::fs::read_to_string(install.join("unrelated")).unwrap(), "keep");
    }

    #[test]
    fn swap_drops_a_toolchain_the_new_release_lacks_and_rolls_back_on_failure() {
        let root = tempfile::tempdir().unwrap();
        let (install, new, old) = (root.path().join("lib"), root.path().join("new"), root.path().join("old"));
        std::fs::create_dir_all(&old).unwrap();
        for f in ["lin", "lin-lsp", "liblin_runtime.a", "toolchain/STAMP"] {
            write(&install.join(f), "old");
        }
        for f in ["lin", "lin-lsp", "liblin_runtime.a"] {
            write(&new.join(f), "new");
        }
        swap_install(&install, &new, &old).unwrap();
        assert!(!install.join("toolchain").exists());
        assert!(old.join("toolchain/STAMP").exists());

        // Failure part-way: `lin` is swapped, then moving the old `lin-lsp` aside fails (a
        // non-empty dir is in the way) — the `lin` swap must be undone.
        let (install2, new2, old2) = (root.path().join("lib2"), root.path().join("new2"), root.path().join("old2"));
        for f in ["lin", "lin-lsp", "liblin_runtime.a"] {
            write(&install2.join(f), "old");
            write(&new2.join(f), "new");
        }
        write(&old2.join("lin-lsp/blocker"), "x");
        assert!(swap_install(&install2, &new2, &old2).is_err());
        assert!(!old2.join("lin").exists());
        for f in ["lin", "lin-lsp", "liblin_runtime.a"] {
            assert_eq!(std::fs::read_to_string(install2.join(f)).unwrap(), "old", "{f}");
            assert_eq!(std::fs::read_to_string(new2.join(f)).unwrap(), "new", "{f}");
        }
    }

    #[test]
    #[ignore = "network: queries the GitHub API"]
    fn resolves_latest_stable_from_github() {
        let v = resolve_latest_stable().unwrap();
        assert!(is_version(&v), "{v}");
    }
}
