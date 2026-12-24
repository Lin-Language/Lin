//! Building the integration tests' programs: links them against a shared object made from the
//! runtime archive (linking the archive is most of a small program's build), and reuses the binary
//! when one test asks for the same build again.
//!
//! `LIN_TEST_STATIC_RUNTIME=1` links the archive statically everywhere. Without lld the archive is
//! linked statically too.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

/// Modules whose programs stay statically linked: threads, signals, sockets, child processes, clocks.
const STATIC_MODULES: [&str; 7] =
    ["std/async", "std/signal", "std/http", "std/net", "std/process", "std/time", "std/event"];

/// One test in this many is linked statically on CI, a different set for every commit.
const STATIC_ROTATION: u64 = 8;

/// The variables that change what `lin build` produces or checks, as `cmd` will see them.
fn lin_env(cmd: &Command) -> BTreeMap<OsString, OsString> {
    let mut env: BTreeMap<OsString, OsString> = std::env::vars_os()
        .filter(|(k, _)| k.to_string_lossy().starts_with("LIN_"))
        .collect();
    for (k, v) in cmd.get_envs() {
        if !k.to_string_lossy().starts_with("LIN_") {
            continue;
        }
        match v {
            Some(v) => env.insert(k.to_owned(), v.to_owned()),
            None => env.remove(k),
        };
    }
    env
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3))
}

/// Whether `name`'s turn to link statically has come in the CI run of commit `sha`.
fn in_static_rotation(name: &str, sha: &str) -> bool {
    let turn = sha.get(..4).and_then(|s| u64::from_str_radix(s, 16).ok()).unwrap_or(0);
    fnv(name.as_bytes()) % STATIC_ROTATION == turn % STATIC_ROTATION
}

fn needs_static(sources: &[&str]) -> bool {
    sources.iter().any(|s| {
        STATIC_MODULES.iter().any(|m| s.contains(&format!("\"{m}\"")))
            || s.matches("import foreign").count() != s.matches("import foreign \"lin-runtime\"").count()
            || s.contains("/proc/")
    })
}

/// Says once per test how its programs are linked; libtest shows it when the test fails.
fn note(message: &str) {
    thread_local! {
        static SAID: Cell<bool> = const { Cell::new(false) };
    }
    if !SAID.replace(true) {
        eprintln!("note: {message}");
    }
}

/// Whether this program is linked statically, noting how to repeat the choice.
fn wants_static(sources: &[&str]) -> bool {
    if needs_static(sources) || std::env::var_os("LIN_TEST_STATIC_RUNTIME").is_some_and(|v| v == "1") {
        return true;
    }
    let turn = std::env::var("GITHUB_SHA")
        .ok()
        .filter(|sha| in_static_rotation(std::thread::current().name().unwrap_or(""), sha));
    match &turn {
        Some(sha) => note(&format!(
            "the runtime is linked statically, as it is this test's turn for this commit; repeat the \
             same choice with GITHUB_SHA={sha} cargo test -p lin --test integration, or link every \
             test statically with LIN_TEST_STATIC_RUNTIME=1"
        )),
        None => note("the runtime is linked as a shared object; LIN_TEST_STATIC_RUNTIME=1 links it statically"),
    }
    turn.is_some()
}

/// The shared object made from `archive`, building it if there is none. It is named after the
/// archive's size and modification time, so an object made from an older archive is never used.
fn shared_object(archive: &Path, asan: bool) -> PathBuf {
    static BUILDING: Mutex<()> = Mutex::new(());
    let meta = fs::metadata(archive).unwrap_or_else(|e| panic!("{}: {e}", archive.display()));
    let modified = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let stem = archive.file_stem().unwrap().to_str().unwrap().split('.').next().unwrap();
    let prefix = if asan { format!("{stem}.asan-so.") } else { format!("{stem}.so.") };
    let object = archive.with_file_name(format!("{prefix}{}.{modified}.so", meta.len()));
    let _guard = BUILDING.lock().unwrap_or_else(|e| e.into_inner());
    if object.exists() {
        return object;
    }
    let tmp = archive.with_file_name(format!(".{prefix}{}.tmp", std::process::id()));
    let mut link = Command::new(if asan { "clang-22" } else { "cc" });
    link.args(["-shared", "-Wl,-Bsymbolic", "-o"]).arg(&tmp);
    if asan {
        // ASan's own symbols come from the program, so `-z defs` would reject them.
        link.arg("-fsanitize=address");
    } else {
        link.arg("-Wl,-z,defs");
    }
    link.arg("-Wl,--whole-archive").arg(archive).args(["-Wl,--no-whole-archive", "-lm", "-lpthread", "-ldl"]);
    super::lld::use_lld(&mut link);
    let out = link.output().expect("failed to link the shared runtime");
    assert!(out.status.success(), "linking {} as a shared object:\n{}", archive.display(), String::from_utf8_lossy(&out.stderr));
    if asan {
        assert_only_sanitizer_undefined(&tmp);
    }
    for old in fs::read_dir(archive.parent().unwrap()).into_iter().flatten().flatten() {
        if old.path() != object && old.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = fs::remove_file(old.path());
        }
    }
    fs::rename(&tmp, &object).unwrap();
    object
}

/// Fails if `object` needs a symbol that neither the C libraries nor the sanitizer provide.
fn assert_only_sanitizer_undefined(object: &Path) {
    let out = Command::new("nm").args(["-D", "--undefined-only"]).arg(object).output().expect("nm");
    assert!(out.status.success(), "nm failed: {}", String::from_utf8_lossy(&out.stderr));
    let missing: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().strip_prefix("U "))
        .filter(|s| {
            !s.contains('@') && !["__asan_", "__lsan_", "__sanitizer_", "__ubsan_"].iter().any(|p| s.starts_with(p))
        })
        .map(str::to_string)
        .collect();
    assert!(missing.is_empty(), "the shared ASan runtime has undefined symbols: {missing:?}");
}

/// Points `cmd` at the shared flavour of the runtime archives it would otherwise link.
fn use_shared_runtime(cmd: &mut Command, sources: &[&str]) {
    if super::lld::lld_for_this_host().is_none() || wants_static(sources) {
        return;
    }
    let env = lin_env(cmd);
    let sanitize = env.get(std::ffi::OsStr::new("LIN_SANITIZE")).is_some_and(|v| v == "address");
    let chosen = env
        .get(std::ffi::OsStr::new("LIN_RUNTIME_LIB"))
        .or_else(|| env.get(std::ffi::OsStr::new("LIN_ASAN_RUNTIME_LIB")).filter(|_| sanitize));
    let archive = match chosen {
        Some(path) => PathBuf::from(path),
        None if sanitize => match super::leak_runtime::fresh_asan_runtime() {
            Some(path) => path,
            None => return,
        },
        None => return,
    };
    let instrumented = archive.components().any(|c| c.as_os_str() == "asan-runtime");
    let threaded = archive.with_file_name("liblin_runtime_shared.a");
    if !archive.exists() || !threaded.exists() {
        return;
    }
    cmd.env("LIN_RUNTIME_LIB", shared_object(&archive, instrumented));
    cmd.env("LIN_RUNTIME_LIB_SHARED", shared_object(&threaded, instrumented));
}

#[derive(PartialEq)]
struct Key {
    source: String,
    lib: Option<String>,
    env: BTreeMap<OsString, OsString>,
}

struct Built {
    key: Key,
    verify: Option<OsString>,
    binary: PathBuf,
}

/// The last few binaries the current test built; they are deleted with its thread.
#[derive(Default)]
struct Memo(Vec<Built>);

const MEMO_SIZE: usize = 8;

impl Drop for Memo {
    fn drop(&mut self) {
        for built in &self.0 {
            let _ = fs::remove_file(&built.binary);
        }
    }
}

thread_local! {
    static MEMO: RefCell<Memo> = RefCell::default();
}

/// Whether a second build of `source` reads nothing that could differ from the first: a module on
/// disk may change between the two, and a test of the module cache needs the second build. The `{LIB}`
/// module is part of the memo's key.
fn imports_only_stdlib_or_lib(source: &str, has_lib: bool) -> bool {
    let imports = source.matches("from \"").count();
    let known = source.matches("from \"std/").count() + if has_lib { source.matches("from \"./{LIB}\"").count() } else { 0 };
    imports == known && source.matches("import foreign").count() == source.matches("import foreign \"lin-runtime\"").count()
}

/// Builds `source` with `cmd` (a `lin` command carrying the environment the build needs) into
/// `binary`, or returns the binary of an earlier identical build of this test. `source` is written to
/// `src_path`; `lib` is an imported module and the path to write it to, `{LIB}` in `source` naming it.
///
/// A build made under a verifier stands in for one that asks for none, not for another verifier.
/// The returned binary stays owned by the memo: the caller runs it and leaves it in place.
pub fn build(
    mut cmd: Command,
    ws: &Path,
    source: &str,
    src_path: &Path,
    lib: Option<(&str, &Path)>,
    binary: PathBuf,
) -> Result<PathBuf, Output> {
    let sources: Vec<&str> = std::iter::once(source).chain(lib.map(|(text, _)| text)).collect();
    use_shared_runtime(&mut cmd, &sources);
    let mut env = lin_env(&cmd);
    let verify = env.remove(std::ffi::OsStr::new("LIN_VERIFY_RC"));
    let reusable = imports_only_stdlib_or_lib(source, lib.is_some());
    let key = Key { source: source.to_string(), lib: lib.map(|(text, _)| text.to_string()), env };
    if reusable {
        let found = MEMO.with_borrow(|memo| {
            memo.0.iter().find(|b| b.key == key && (verify.is_none() || b.verify == verify)).map(|b| b.binary.clone())
        });
        if let Some(found) = found {
            return Ok(found);
        }
    }
    let lib_name = lib.map(|(_, path)| path.file_stem().unwrap().to_str().unwrap().to_string());
    if let Some((text, path)) = lib {
        fs::write(path, text).unwrap();
    }
    match &lib_name {
        Some(name) => fs::write(src_path, source.replace("{LIB}", name)).unwrap(),
        None => fs::write(src_path, source).unwrap(),
    }
    let out = cmd
        .args([std::ffi::OsStr::new("build"), src_path.as_os_str(), std::ffi::OsStr::new("-o"), binary.as_os_str()])
        .current_dir(ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(src_path);
    if let Some((_, path)) = lib {
        let _ = fs::remove_file(path);
    }
    if !out.status.success() {
        let _ = fs::remove_file(&binary);
        return Err(out);
    }
    MEMO.with_borrow_mut(|memo| {
        if memo.0.len() == MEMO_SIZE {
            let _ = fs::remove_file(memo.0.remove(0).binary);
        }
        memo.0.push(Built { key, verify, binary: binary.clone() });
    });
    Ok(binary)
}

#[test]
fn static_rotation_covers_every_test_and_changes_with_the_commit() {
    let names: Vec<String> = (0..400).map(|i| format!("topic::test_{i}")).collect();
    let turns: Vec<usize> = (0..STATIC_ROTATION)
        .map(|turn| names.iter().filter(|n| in_static_rotation(n, &format!("{turn:04x}ffff"))).count())
        .collect();
    assert_eq!(turns.iter().sum::<usize>(), names.len());
    assert!(turns.iter().all(|n| *n > 0), "{turns:?}");
}

#[test]
fn a_program_reading_another_module_is_built_every_time() {
    assert!(imports_only_stdlib_or_lib("import { print } from \"std/io\"", false));
    assert!(imports_only_stdlib_or_lib("import { f } from \"./{LIB}\"", true));
    assert!(!imports_only_stdlib_or_lib("import { f } from \"/tmp/lib\"", false));
    assert!(!imports_only_stdlib_or_lib("import foreign \"./lib.a\"", false));
}

#[test]
fn programs_about_threads_foreign_code_or_processes_link_statically() {
    assert!(wants_static(&["import { async } from \"std/async\""]));
    assert!(wants_static(&["import foreign \"./lib.a\"\n  val f: () => Null"]));
    assert!(wants_static(&["print(\"x\")", "import { exec } from \"std/process\""]));
}
