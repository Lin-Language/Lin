//! The directory walk of `std/fs` `glob`, matching names with `glob::Pattern`. It gives what
//! `glob::glob` gives, in the same order, except that `**` does not enter a folder which is already
//! one of the folders it came down through: a symbolic link to one would be walked without end.

use std::cell::OnceCell;
use std::ffi::OsString;
use std::path::{is_separator, Component, Path, PathBuf};
use std::rc::Rc;

use glob::{Pattern, PatternError};

use crate::fs::file_id;

struct Part {
    pattern: Pattern,
    /// `**`.
    recursive: bool,
    /// Without wildcards the one entry is looked up, and the folder is not read.
    wildcard: bool,
}

impl Part {
    fn parse(component: &str) -> Result<Part, PatternError> {
        Ok(Part {
            pattern: Pattern::new(component)?,
            recursive: component == "**",
            wildcard: component.contains(['*', '?', '[']),
        })
    }
}

struct Entry {
    path: PathBuf,
    is_dir: bool,
    is_link: bool,
}

impl Entry {
    fn look_up(path: PathBuf) -> Entry {
        let is_dir = std::fs::metadata(&path).is_ok_and(|m| m.is_dir());
        Entry { path, is_dir, is_link: false }
    }

    fn listed(path: PathBuf, entry: &std::fs::DirEntry) -> Entry {
        let kind = entry.file_type().ok();
        let is_link = kind.is_some_and(|kind| kind.is_symlink());
        let is_dir = match kind {
            Some(kind) if !is_link => kind.is_dir(),
            _ => std::fs::metadata(&path).is_ok_and(|m| m.is_dir()),
        };
        Entry { path, is_dir, is_link }
    }
}

/// A folder `**` has read, and those it read to get there.
struct Above {
    path: PathBuf,
    id: OnceCell<Option<(u64, u64)>>,
    /// Whether a link may lie between the first of these folders and this one. Without one the
    /// folders are a plain tree and none can be met twice, so nothing need be asked of the disk.
    linked: bool,
    parent: Option<Rc<Above>>,
}

type Chain = Option<Rc<Above>>;

fn id_of(path: &Path) -> Option<(u64, u64)> {
    std::fs::metadata(path).ok().map(|m| file_id(&m))
}

fn is_above(entry: &Entry, chain: &Chain) -> bool {
    if !entry.is_link && !chain.as_ref().is_some_and(|above| above.linked) {
        return false;
    }
    let Some(id) = id_of(&entry.path) else { return false };
    std::iter::successors(chain.as_deref(), |above| above.parent.as_deref())
        .any(|above| *above.id.get_or_init(|| id_of(&above.path)) == Some(id))
}

struct Walk {
    parts: Vec<Part>,
    /// What is left to look at, the next one last: the part to match it against, or `None` when it
    /// has matched them all.
    todo: Vec<(Entry, Option<usize>, Chain)>,
}

impl Walk {
    /// Queue what `dir` holds that may match part `index`.
    fn queue_contents(&mut self, index: usize, dir: &Entry, chain: &Chain) {
        let part = &self.parts[index];
        let here = dir.path == Path::new(".");
        if !part.wildcard {
            let name = part.pattern.as_str();
            let special = name == "." || name == "..";
            let next = Entry::look_up(if here { PathBuf::from(name) } else { dir.path.join(name) });
            let found = if special {
                dir.is_dir
            } else {
                std::fs::metadata(&next.path).is_ok() || std::fs::symlink_metadata(&next.path).is_ok()
            };
            if found {
                self.queue_match(index, next, chain);
            }
            return;
        }
        if !dir.is_dir {
            return;
        }
        let children = std::fs::read_dir(&dir.path).and_then(|entries| {
            entries
                .map(|entry| {
                    entry.map(|entry| {
                        let name = entry.file_name();
                        let path = if here { PathBuf::from(&name) } else { entry.path() };
                        (name, Entry::listed(path, &entry))
                    })
                })
                .collect::<Result<Vec<(OsString, Entry)>, _>>()
        });
        let Ok(mut children) = children else { return };
        children.sort_by(|a, b| b.0.cmp(&a.0));
        let chain = if part.recursive {
            Some(Rc::new(Above {
                path: dir.path.clone(),
                id: OnceCell::new(),
                linked: dir.is_link || chain.as_ref().is_some_and(|above| above.linked),
                parent: chain.clone(),
            }))
        } else {
            chain.clone()
        };
        let dots: Vec<PathBuf> = [".", ".."]
            .into_iter()
            .filter(|name| part.pattern.as_str().starts_with('.') && part.pattern.matches(name))
            .map(|name| dir.path.join(name))
            .collect();
        self.todo.extend(children.into_iter().map(|(_, child)| (child, Some(index), chain.clone())));
        for path in dots {
            self.queue_match(index, Entry::look_up(path), &chain);
        }
    }

    /// `entry` has matched part `index`.
    fn queue_match(&mut self, index: usize, mut entry: Entry, chain: &Chain) {
        // After a `**`, a folder named by the pattern may have been reached through a link.
        entry.is_link |= chain.is_some();
        if index + 1 == self.parts.len() {
            self.todo.push((entry, None, None));
        } else {
            self.queue_contents(index + 1, &entry, chain);
        }
    }
}

/// Every path matching `pattern`, in the order of `glob::glob`, and those with a name which is not
/// UTF-8. A folder which cannot be read gives nothing.
pub(crate) fn glob_paths(pattern: &str) -> Result<Vec<PathBuf>, PatternError> {
    Pattern::new(pattern)?;
    let rest: PathBuf = Path::new(pattern)
        .components()
        .skip_while(|component| matches!(component, Component::Prefix(_) | Component::RootDir))
        .map(|component| component.as_os_str())
        .collect();
    let normalised: PathBuf = Path::new(pattern).iter().collect();
    let root_len = normalised.as_os_str().len() - rest.as_os_str().len();
    let mut parts = pattern[root_len.min(pattern.len())..]
        .split_terminator(is_separator)
        .map(Part::parse)
        .collect::<Result<Vec<_>, _>>()?;
    if root_len == pattern.len() {
        parts.push(Part::parse("")?);
    }
    let mut found = Vec::new();
    if parts.is_empty() {
        return Ok(found);
    }
    let require_dir = pattern.ends_with(is_separator);
    let start = Entry::look_up(PathBuf::from(if root_len > 0 { &pattern[..root_len] } else { "." }));
    let mut walk = Walk { parts, todo: Vec::new() };
    walk.queue_contents(0, &start, &None);

    while let Some((entry, index, chain)) = walk.todo.pop() {
        let Some(mut index) = index else {
            if !require_dir || entry.is_dir {
                found.push(entry.path);
            }
            continue;
        };
        if walk.parts[index].recursive {
            let mut last = index;
            while walk.parts.get(last + 1).is_some_and(|part| part.recursive) {
                last += 1;
            }
            let ends = last + 1 == walk.parts.len();
            if entry.is_dir {
                // What comes after `**` is still matched against a folder which is not entered.
                if !is_above(&entry, &chain) {
                    walk.queue_contents(last, &entry, &chain);
                }
                if ends {
                    found.push(entry.path);
                    continue;
                }
            } else if ends {
                continue;
            }
            index = last + 1;
        }
        let Some(name) = entry.path.file_name() else { continue };
        // A name which is not UTF-8 matches as it is shown, for the caller to report.
        if walk.parts[index].pattern.matches(&name.to_string_lossy()) {
            walk.queue_match(index, entry, &chain);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::glob_paths;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::{Path, PathBuf};

    /// What the `glob` crate gives.
    fn reference(pattern: &str) -> Option<Vec<PathBuf>> {
        glob::glob(pattern).ok().map(|paths| paths.filter_map(Result::ok).collect())
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }
    }

    const NAMES: [&str; 8] = ["a", "b", "c.lin", "d.txt", ".h", ".e.lin", "sub", "[x]"];

    /// A random tree under `dir`; `dirs` collects its folders.
    fn grow(random: &mut Random, dir: &Path, depth: u32, dirs: &mut Vec<PathBuf>) {
        dirs.push(dir.to_path_buf());
        for name in NAMES {
            let path = dir.join(name);
            match random.below(7) {
                0 | 1 if depth < 3 => {
                    fs::create_dir(&path).unwrap();
                    grow(random, &path, depth + 1, dirs);
                }
                2 => fs::write(&path, "").unwrap(),
                3 if random.below(4) == 0 => symlink("nowhere", &path).unwrap(),
                _ => {}
            }
        }
    }

    const PATTERNS: [&str; 34] = [
        "", "*", "**", "**/", "**/*", "**/**", "**/**/*.lin", "**/*.lin", "a", "a/", "a/*", "a/**", "a//b",
        "*/", "*/*", "*/b", "**/b", "**/b/", "**/sub/*", "**/sub/**/*.lin", "*/**/a", ".*", "**/.*",
        ".", "..", "../*", "a/..", "a/../*", "**/..", "**/a/b", "?", "[ab]*", "**/[[]x]", "c.lin",
    ];

    fn compare(root: &str) {
        for pattern in PATTERNS {
            let full = format!("{root}/{pattern}");
            assert_eq!(glob_paths(&full).ok(), reference(&full), "{full}");
        }
        for malformed in ["[", "a**", "***", "**a/b"] {
            let full = format!("{root}/{malformed}");
            assert_eq!(glob_paths(&full).map_err(|e| e.to_string()).err(), glob::glob(&full).map_err(|e| e.to_string()).err());
        }
    }

    #[test]
    fn a_tree_without_links_gives_what_the_crate_gives() {
        for seed in 0..60 {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("t");
            fs::create_dir(&root).unwrap();
            let mut dirs = Vec::new();
            grow(&mut Random(seed), &root, 0, &mut dirs);
            let locked = dirs.get(1).filter(|_| seed % 5 == 0);
            if let Some(locked) = locked {
                fs::set_permissions(locked, fs::Permissions::from_mode(0)).unwrap();
            }
            compare(root.to_str().unwrap());
            if let Some(locked) = locked {
                fs::set_permissions(locked, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
    }

    /// Links which lead into another tree, so that no walk can come round.
    #[test]
    fn a_tree_with_links_which_do_not_loop_gives_what_the_crate_gives() {
        for seed in 100..160 {
            let temp = tempfile::tempdir().unwrap();
            let (root, other) = (temp.path().join("t"), temp.path().join("other"));
            fs::create_dir(&root).unwrap();
            fs::create_dir(&other).unwrap();
            let mut random = Random(seed);
            let (mut dirs, mut targets) = (Vec::new(), Vec::new());
            grow(&mut random, &root, 0, &mut dirs);
            grow(&mut random, &other, 1, &mut targets);
            fs::write(other.join("file"), "").unwrap();
            for (at, dir) in dirs.iter().enumerate() {
                if at % 2 == 0 {
                    let target = &targets[random.below(targets.len() as u64) as usize];
                    symlink(target, dir.join("to_dir")).unwrap();
                    symlink(other.join("file"), dir.join("to_file")).unwrap();
                }
            }
            compare(root.to_str().unwrap());
            // A start which is itself a link.
            let alias = temp.path().join("alias");
            symlink(&root, &alias).unwrap();
            compare(alias.to_str().unwrap());
        }
    }

    fn names(pattern: String, root: &str) -> Vec<String> {
        glob_paths(&pattern)
            .unwrap()
            .iter()
            .map(|path| path.to_str().unwrap().strip_prefix(root).unwrap().to_string())
            .collect()
    }

    #[test]
    fn two_links_to_their_own_folder_give_each_file_once() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_str().unwrap();
        fs::create_dir(temp.path().join("d")).unwrap();
        fs::write(temp.path().join("d/x.lin"), "").unwrap();
        symlink(".", temp.path().join("d/l1")).unwrap();
        symlink(".", temp.path().join("d/l2")).unwrap();
        assert_eq!(names(format!("{root}/d/**/*.lin"), root), ["/d/x.lin"]);
        assert_eq!(names(format!("{root}/d/l1/**/*.lin"), root), ["/d/l1/x.lin"]);
        assert_eq!(names(format!("{root}/d/l1/*.lin"), root), ["/d/l1/x.lin"]);
        assert_eq!(names(format!("{root}/d/*/*.lin"), root), ["/d/l1/x.lin", "/d/l2/x.lin"]);
        assert_eq!(names(format!("{root}/d/**"), root), ["/d/l1", "/d/l2"]);
    }

    #[test]
    fn a_link_back_up_the_path_is_not_entered() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_str().unwrap();
        fs::create_dir_all(temp.path().join("d/sub")).unwrap();
        fs::write(temp.path().join("d/sub/x.lin"), "").unwrap();
        // To the start itself, and to the folder above it, which leads back down to the start.
        symlink("..", temp.path().join("d/sub/up")).unwrap();
        symlink("../..", temp.path().join("d/sub/top")).unwrap();
        assert_eq!(names(format!("{root}/d/**/*.lin"), root), ["/d/sub/x.lin"]);
        // Two folders which link to each other.
        fs::create_dir_all(temp.path().join("e/one")).unwrap();
        fs::create_dir(temp.path().join("e/two")).unwrap();
        fs::write(temp.path().join("e/two/y.lin"), "").unwrap();
        symlink("../two", temp.path().join("e/one/two")).unwrap();
        symlink("../one", temp.path().join("e/two/one")).unwrap();
        assert_eq!(names(format!("{root}/e/**/*.lin"), root), ["/e/one/two/y.lin", "/e/two/y.lin"]);
    }
}
