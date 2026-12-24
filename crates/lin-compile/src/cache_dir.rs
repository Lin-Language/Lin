//! Where module cache entries live and when they are removed (issue #1348).
//!
//! Each compiler build writes to its own `.lin-cache/m-<id>/`. Creating that directory removes
//! those of all but the last few other builds, and a directory over its size limit loses the
//! entries used longest ago. Only files named like cache entries are removed, so a reader that
//! finds its entry gone checks the module again.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const DIR_PREFIX: &str = "m-";
/// Directories of other compiler builds that are kept, e.g. an installed `lin` beside a built one.
const OTHER_BUILDS_KEPT: usize = 2;
const SIZE_LIMIT: u64 = 1 << 30;
const SIZE_AFTER_TRIM: u64 = 768 << 20;
/// A hit refreshes the modification time of an entry older than this.
const TOUCH_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// The entry directory of the compiler build identified by `id` under `base_dir`.
pub(crate) fn entry_dir(base_dir: &Path, id: &str) -> PathBuf {
    base_dir.join(".lin-cache").join(format!("{DIR_PREFIX}{id}"))
}

/// Create the entry directory if it is missing, sweeping other builds' entries when this process is
/// the one that creates it. `false` if there is no directory to write to.
pub(crate) fn prepare(dir: &Path) -> bool {
    if dir.is_dir() {
        return true;
    }
    let Some(root) = dir.parent() else { return false };
    if fs::create_dir_all(root).is_err() {
        return false;
    }
    if fs::create_dir(dir).is_ok() {
        sweep_other_builds(root, dir);
    }
    dir.is_dir()
}

/// Read an entry, marking it as used.
pub(crate) fn read(path: &Path) -> Option<Vec<u8>> {
    let bytes = fs::read(path).ok()?;
    let stale = fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > TOUCH_AFTER));
    if stale {
        if let Ok(file) = fs::File::options().write(true).open(path) {
            let _ = file.set_modified(SystemTime::now());
        }
    }
    Some(bytes)
}

/// Called after writing the entry `key`: keeps the directory under its size limit. Listing it costs
/// time, so only one key in 256 does.
pub(crate) fn trim_after_write(dir: &Path, key: &str) {
    if key.starts_with("00") {
        trim(dir, SIZE_LIMIT, SIZE_AFTER_TRIM);
    }
}

pub(crate) fn trim(dir: &Path, limit: u64, target: u64) {
    let mut entries: Vec<(SystemTime, u64, PathBuf)> = entry_files(dir)
        .filter_map(|path| {
            let meta = fs::metadata(&path).ok()?;
            Some((meta.modified().ok()?, meta.len(), path))
        })
        .collect();
    let mut size: u64 = entries.iter().map(|e| e.1).sum();
    if size <= limit {
        return;
    }
    entries.sort();
    for (_, len, path) in entries {
        if size <= target {
            break;
        }
        let _ = fs::remove_file(path);
        size -= len;
    }
}

fn sweep_other_builds(root: &Path, own: &Path) {
    let Ok(listing) = fs::read_dir(root) else { return };
    let mut others: Vec<(SystemTime, PathBuf)> = listing
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| e.file_name().to_str().and_then(|n| n.strip_prefix(DIR_PREFIX)).is_some_and(is_id))
        .filter(|e| e.path() != own)
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    others.sort_by(|a, b| b.cmp(a));
    for (_, dir) in others.into_iter().skip(OTHER_BUILDS_KEPT) {
        for file in entry_files(&dir) {
            let _ = fs::remove_file(file);
        }
        // Fails, leaving the directory, if it holds anything else.
        let _ = fs::remove_dir(dir);
    }
    // Entries from before each build had a directory.
    for file in entry_files(root) {
        let _ = fs::remove_file(file);
    }
}

fn is_id(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `<64 hex>.typed`, `<64 hex>.sig`, `<64 hex>.bin`, or the temporary file one is written through.
fn is_entry_name(name: &str) -> bool {
    let mut parts = name.split('.');
    let key = parts.next().unwrap_or_default();
    let kind = matches!(parts.next(), Some("typed" | "sig" | "bin"));
    let rest: Vec<&str> = parts.collect();
    let temporary = matches!(rest[..], ["tmp", pid, seq] if pid.parse::<u64>().is_ok() && seq.parse::<u64>().is_ok());
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()) && kind && (rest.is_empty() || temporary)
}

/// The entry files directly in `dir`. Links are not followed: not to a directory, nor to a file.
fn entry_files(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::symlink_metadata(dir)
        .ok()
        .filter(fs::Metadata::is_dir)
        .and_then(|_| fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| e.file_name().to_str().is_some_and(is_entry_name))
        .map(|e| e.path())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lin_cache_dir_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(dir: &Path, n: u8, ext: &str, len: usize, age_days: u64) -> PathBuf {
        let path = dir.join(format!("{}.{ext}", format!("{n:02x}").repeat(32)));
        fs::write(&path, vec![0; len]).unwrap();
        let when = SystemTime::now() - Duration::from_secs(age_days * 24 * 60 * 60);
        fs::File::options().write(true).open(&path).unwrap().set_modified(when).unwrap();
        path
    }

    #[test]
    fn a_kept_binary_counts_towards_the_limit_like_any_entry() {
        let dir = scratch("trim_bin");
        let old = entry(&dir, 1, "bin", 40, 2);
        let new = entry(&dir, 2, "bin", 40, 1);
        trim(&dir, 60, 60);
        assert!(!old.exists() && new.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_new_build_keeps_the_latest_others_and_every_file_that_is_not_an_entry() {
        let base = scratch("sweep");
        let root = base.join(".lin-cache");
        fs::create_dir_all(root.join("test-bins")).unwrap();
        fs::create_dir_all(root.join("m-mine")).unwrap();
        fs::write(root.join("run-tmp-1"), "x").unwrap();
        fs::write(root.join("notes.typed"), "x").unwrap();
        let old = entry(&root, 1, "typed", 1, 0);
        let mut dirs = Vec::new();
        for i in 0..4 {
            let dir = entry_dir(&base, &format!("{i:016x}"));
            fs::create_dir_all(&dir).unwrap();
            entry(&dir, 2, "sig", 1, 0);
            if i == 0 {
                fs::write(dir.join("keep.txt"), "x").unwrap();
            }
            dirs.push(dir);
            std::thread::sleep(Duration::from_millis(20));
        }

        assert!(prepare(&entry_dir(&base, "ffffffffffffffff")));

        assert!(!old.exists() && !dirs[1].exists());
        assert!(dirs[2].exists() && dirs[3].exists());
        assert_eq!(entry_files(&dirs[0]).count(), 0);
        assert!(dirs[0].join("keep.txt").exists());
        for kept in ["test-bins", "m-mine", "run-tmp-1", "notes.typed"] {
            assert!(root.join(kept).exists(), "{kept}");
        }
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn a_trim_removes_the_entries_used_longest_ago() {
        let dir = scratch("trim");
        let oldest = entry(&dir, 1, "typed", 100, 9);
        let read_again = entry(&dir, 2, "typed", 100, 8);
        let newer = entry(&dir, 3, "typed", 100, 3);
        let newest = entry(&dir, 4, "sig", 100, 0);
        fs::write(dir.join("other"), vec![0; 1000]).unwrap();

        trim(&dir, 400, 200);
        assert!(oldest.exists(), "within the limit nothing is removed");
        assert!(read(&read_again).is_some());

        trim(&dir, 399, 200);
        assert!(!oldest.exists() && !newer.exists());
        assert!(read_again.exists() && newest.exists() && dir.join("other").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    #[cfg(unix)]
    fn a_sweep_does_not_follow_links() {
        let base = scratch("links");
        let outside = base.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let precious = entry(&outside, 1, "typed", 1000, 9);
        let root = base.join(".lin-cache");
        let build = entry_dir(&base, "0000000000000001");
        fs::create_dir_all(&build).unwrap();
        std::os::unix::fs::symlink(&outside, entry_dir(&base, "0000000000000002")).unwrap();
        std::os::unix::fs::symlink(&precious, root.join(precious.file_name().unwrap())).unwrap();
        std::os::unix::fs::symlink(&precious, build.join(precious.file_name().unwrap())).unwrap();

        trim(&entry_dir(&base, "0000000000000002"), 0, 0);
        trim(&build, 0, 0);
        sweep_other_builds(&root, &entry_dir(&base, "ffffffffffffffff"));

        assert!(precious.exists());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn a_missing_entry_is_a_miss() {
        assert!(read(&scratch("missing").join(format!("{}.typed", "a".repeat(64)))).is_none());
    }

    #[test]
    fn only_cache_names_are_entries() {
        let key = "a".repeat(64);
        for name in [format!("{key}.typed"), format!("{key}.sig"), format!("{key}.sig.tmp.12.0")] {
            assert!(is_entry_name(&name), "{name}");
        }
        for name in [key.clone(), format!("{key}.txt"), format!("{key}.sig.bak"), format!("{}.sig", &key[1..]), "lock".into()] {
            assert!(!is_entry_name(&name), "{name}");
        }
    }
}
