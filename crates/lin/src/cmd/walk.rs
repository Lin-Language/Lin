//! The folder walk of the commands which take a directory.

use std::collections::{HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};

/// The files under `roots`, each real folder being read once, so links which lead back up end.
/// Folders reached without a link are read first: a file found both ways is given its own path, and
/// one reached only through links is given the path through the first of them by name.
///
/// `enter` is asked about each folder found, and `unreadable` told of each which cannot be read.
pub fn files_under(
    roots: &[PathBuf],
    enter: impl FnMut(&Path) -> bool,
    unreadable: impl FnMut(&Path, std::io::Error),
) -> Vec<PathBuf> {
    let mut walk = Walk { enter, unreadable, read: HashSet::new(), links: VecDeque::new(), files: Vec::new(), file_links: Vec::new() };
    for root in roots {
        if root.is_symlink() {
            walk.links.push_back(root.clone());
        } else {
            walk.folder(root);
        }
    }
    while let Some(link) = walk.links.pop_front() {
        walk.folder(&link);
    }
    let Walk { mut files, file_links, .. } = walk;
    if !file_links.is_empty() {
        let mut listed: HashSet<PathBuf> = files.iter().map(|file| real(file)).collect();
        files.extend(file_links.into_iter().filter(|link| listed.insert(real(link))));
    }
    files
}

/// The `.lin` files under the folders `roots`, without those of `.lin-cache`.
pub fn lin_files(roots: &[PathBuf]) -> Vec<PathBuf> {
    let not_cache = |folder: &Path| folder.file_name().is_none_or(|name| name != ".lin-cache");
    files_under(roots, not_cache, |_, _| {})
        .into_iter()
        .filter(|file| file.extension().is_some_and(|extension| extension == "lin"))
        .map(without_dot)
        .collect()
}

/// `path` without a leading `./`.
pub fn without_dot(path: PathBuf) -> PathBuf {
    match path.components().next() {
        Some(Component::CurDir) => path.components().skip(1).collect(),
        _ => path,
    }
}

fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

struct Walk<E, U> {
    enter: E,
    unreadable: U,
    read: HashSet<PathBuf>,
    links: VecDeque<PathBuf>,
    files: Vec<PathBuf>,
    file_links: Vec<PathBuf>,
}

impl<E: FnMut(&Path) -> bool, U: FnMut(&Path, std::io::Error)> Walk<E, U> {
    fn folder(&mut self, folder: &Path) {
        if !self.read.insert(real(folder)) {
            return;
        }
        let entries = match std::fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(error) => return (self.unreadable)(folder, error),
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let is_link = entry.file_type().is_ok_and(|kind| kind.is_symlink());
            if !path.is_dir() {
                if is_link { &mut self.file_links } else { &mut self.files }.push(path);
            } else if (self.enter)(&path) {
                if is_link {
                    self.links.push_back(path);
                } else {
                    self.folder(&path);
                }
            }
        }
    }
}
