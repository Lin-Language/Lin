//! Reusing the linked binary of an earlier build when nothing it was made from has changed
//! (COMPILER.md § Build cache). Every doubt is a normal build.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::{cache_dir, CompileOptions, PgoMode};

const MAGIC: &[u8] = b"linbuild1\n";
const SIZE_LIMIT: u64 = 200 << 20;

/// The `LIN_*` variables that only choose what is built, and so are part of the key. Any other
/// may ask for output a reused build would not produce, and turns reuse off.
const KEYED_VARS: &[&str] = &[
    "LIN_ALLOW_INTRINSICS",
    "LIN_CODEGEN_PARTS",
    "LIN_LAYOUT_FLAGS",
    "LIN_LINKER",
    "LIN_NO_AVX512",
    "LIN_NO_OPT",
    "LIN_RUNTIME_LIB",
    "LIN_RUNTIME_LIB_SHARED",
    "LIN_SLP_MAX_BITS",
    "LIN_TOOLCHAIN_DIR",
    "LIN_UNWIND_PADS",
];
/// Variables of the system linker that change what it links.
const LINKER_VARS: &[&str] = &["PATH", "LIBRARY_PATH", "COMPILER_PATH", "GCC_EXEC_PREFIX", "LD_RUN_PATH"];
/// `0` turns reuse off; `trace` says on stderr whether a build was reused.
const SWITCH: &str = "LIN_BUILD_CACHE";

/// A source file as the build found it: the path it was asked for by, the file that led to, and
/// its content.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Source {
    path: PathBuf,
    file: PathBuf,
    hash: [u8; 32],
}

impl Source {
    pub(crate) fn new(path: &Path, content: &str) -> Source {
        Source {
            path: path.to_path_buf(),
            file: fs::canonicalize(path).unwrap_or_default(),
            hash: hash(content.as_bytes()),
        }
    }

    fn unchanged(&self) -> bool {
        fs::canonicalize(&self.path).is_ok_and(|f| f == self.file)
            && fs::read(&self.path).is_ok_and(|bytes| hash(&bytes) == self.hash)
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Header {
    sources: Vec<Source>,
    mode: u32,
    binary_hash: [u8; 32],
}

/// Where this build's binary is kept.
pub(crate) struct Entry {
    dir: PathBuf,
    key: String,
    trace: bool,
}

impl Entry {
    /// `None` when this build must not be reused or kept.
    pub(crate) fn of(opts: &CompileOptions) -> Option<Entry> {
        let switch = std::env::var_os(SWITCH);
        if !opts.reuse
            || switch.as_deref().is_some_and(|v| v == "0")
            || opts.coverage
            || opts.debug
            || opts.emit_ir
            || !matches!(opts.pgo, PgoMode::None)
        {
            return None;
        }
        let mut vars: Vec<(String, std::ffi::OsString)> = std::env::vars_os()
            .filter_map(|(name, value)| Some((name.into_string().ok()?, value)))
            .filter(|(name, _)| name.starts_with("LIN_") && name != SWITCH)
            .collect();
        if vars.iter().any(|(name, _)| !KEYED_VARS.contains(&name.as_str())) {
            return None;
        }
        vars.sort();

        let mut h = Sha256::new();
        let mut field = |bytes: &[u8]| {
            h.update((bytes.len() as u64).to_le_bytes());
            h.update(bytes);
        };
        field(env!("LIN_COMPILER_FINGERPRINT").as_bytes());
        field(file_identity(&std::env::current_exe().ok()?)?.as_bytes());
        field(inkwell::targets::TargetMachine::get_host_cpu_name().to_bytes());
        field(inkwell::targets::TargetMachine::get_host_cpu_features().to_bytes());
        field(std::env::current_dir().ok()?.as_os_str().as_encoded_bytes());
        // The spelling as well as the file: fault messages name the source as it was given.
        field(opts.source_path.as_os_str().as_encoded_bytes());
        field(fs::canonicalize(&opts.source_path).ok()?.as_os_str().as_encoded_bytes());
        field(&[u8::from(opts.optimize), u8::from(opts.split_objects)]);
        for (name, value) in &vars {
            field(name.as_bytes());
            field(value.as_encoded_bytes());
        }
        for name in LINKER_VARS {
            field(std::env::var_os(name).unwrap_or_default().as_encoded_bytes());
        }
        for file in crate::link_inputs()? {
            field(file.as_os_str().as_encoded_bytes());
            field(file_identity(&file).unwrap_or_default().as_bytes());
        }

        let base = match opts.source_path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        Some(Entry {
            dir: base.join(".lin-cache").join("build"),
            key: format!("{:x}", h.finalize()),
            trace: switch.is_some_and(|v| v == "trace"),
        })
    }

    fn path(&self) -> PathBuf {
        self.dir.join(format!("{}.bin", self.key))
    }

    /// Put the kept binary at `output`, if every source it was built from is unchanged.
    pub(crate) fn reuse(&self, output: &Path) -> bool {
        let hit = self.try_reuse(output).is_some();
        if self.trace {
            eprintln!("[lin cache] {}", if hit { "reused" } else { "building" });
        }
        hit
    }

    fn try_reuse(&self, output: &Path) -> Option<()> {
        let bytes = cache_dir::read(&self.path())?;
        let rest = bytes.strip_prefix(MAGIC)?;
        let (len, rest) = rest.split_first_chunk::<8>()?;
        let len = usize::try_from(u64::from_le_bytes(*len)).ok()?;
        if len > rest.len() {
            return None;
        }
        let (header, binary) = rest.split_at(len);
        let header: Header = bincode::deserialize(header).ok()?;
        if hash(binary) != header.binary_hash || !header.sources.iter().all(Source::unchanged) {
            return None;
        }
        // A copy under a new name, then renamed: never a link into the cache, and the output may
        // be a program that is running.
        replace_file(output, &[binary], Some(header.mode)).ok()
    }

    /// Keep the binary just written to `output`.
    pub(crate) fn keep(&self, output: &Path, sources: Vec<Source>) {
        let _ = self.try_keep(output, sources);
    }

    fn try_keep(&self, output: &Path, sources: Vec<Source>) -> Option<()> {
        let binary = fs::read(output).ok()?;
        let header = bincode::serialize(&Header { sources, mode: mode_of(output)?, binary_hash: hash(&binary) }).ok()?;
        if binary.len() as u64 + header.len() as u64 > SIZE_LIMIT {
            return None;
        }
        fs::create_dir_all(&self.dir).ok()?;
        replace_file(&self.path(), &[MAGIC, &(header.len() as u64).to_le_bytes(), &header, &binary], None).ok()?;
        cache_dir::trim(&self.dir, SIZE_LIMIT, SIZE_LIMIT);
        Some(())
    }
}

fn hash(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// What tells one version of a tool or library from another without reading it.
fn file_identity(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(format!("{}:{}", meta.len(), modified.as_nanos()))
}

#[cfg(unix)]
fn mode_of(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(fs::metadata(path).ok()?.permissions().mode())
}

#[cfg(not(unix))]
fn mode_of(_: &Path) -> Option<u32> {
    Some(0)
}

/// Write `parts` to a temporary file beside `path` and rename it over `path`.
fn replace_file(path: &Path, parts: &[&[u8]], mode: Option<u32>) -> std::io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".tmp.{}.{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let tmp = path.with_file_name(name);
    let written = fs::File::create(&tmp).and_then(|mut file| {
        for part in parts {
            file.write_all(part)?;
        }
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    });
    let done = written.and_then(|()| fs::rename(&tmp, path));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}
