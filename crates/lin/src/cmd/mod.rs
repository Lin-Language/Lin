pub mod build;
pub mod check;
pub mod clean;
pub mod fmt;
pub mod migrate_return;
pub mod run;
pub mod test;
pub mod update;
pub mod walk;
pub mod watch;

/// The signal that ended a child process, if one did.
#[cfg(unix)]
fn killing_signal(status: &std::process::ExitStatus) -> Option<i32> {
    std::os::unix::process::ExitStatusExt::signal(status)
}

#[cfg(not(unix))]
fn killing_signal(_status: &std::process::ExitStatus) -> Option<i32> {
    None
}

/// Name a signal, e.g. `segmentation fault (signal 11)`.
fn describe_signal(sig: i32) -> String {
    let name = match sig {
        4 => "illegal instruction",
        6 => "aborted",
        7 => "bus error",
        8 => "arithmetic exception",
        9 => "killed",
        11 => "segmentation fault",
        13 => "broken pipe",
        15 => "terminated",
        _ => "terminated by signal",
    };
    format!("{} (signal {})", name, sig)
}
