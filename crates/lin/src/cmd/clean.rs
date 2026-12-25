use std::path::PathBuf;

use super::walk;

#[derive(clap::Args)]
pub struct CleanArgs {
    /// Root directory to search (default: ".")
    pub path: Option<PathBuf>,
}

pub fn run(args: &CleanArgs) {
    let root = args
        .path
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    clean_dir(&root);
}

fn clean_dir(dir: &std::path::Path) {
    let remove_caches = |folder: &std::path::Path| {
        if folder.file_name().and_then(|n| n.to_str()) != Some(".lin-cache") {
            return true;
        }
        match std::fs::remove_dir_all(folder) {
            Ok(()) => eprintln!("Removed {}", folder.display()),
            Err(e) => eprintln!("Failed to remove {}: {}", folder.display(), e),
        }
        false
    };
    for path in walk::files_under(&[dir.to_path_buf()], remove_caches, |_, _| {}) {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.ends_with(".test-bin") || name.contains("__run_tmp") {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}
