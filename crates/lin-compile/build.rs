//! Build script for lin-compile.
//!
//! 1. Computes `LIN_RUNTIME_STAMP`: the Lin version plus a hash of every source input of the
//!    runtime archive (lin-runtime + lin-common sources, their manifests, Cargo.lock). The bundled
//!    link toolchain records the stamp of the `lin` it was built for (`<toolchain>/STAMP`, written
//!    by `scripts/build-toolchain.sh` from `lin __toolchain-stamp`), and `lin` refuses a toolchain
//!    whose musl runtime was built from different sources (COMPILER.md § Bundled linker).
//! 2. With the `embedded-lld` feature, compiles `src/lld_shim.cpp` against LLVM's lld (ELF driver)
//!    so `lin` can link in-process with the SAME LLVM version it generates code with. Needs the
//!    static lld libraries + headers (`liblld-22-dev` from apt.llvm.org) next to the LLVM that
//!    llvm-sys links.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    runtime_stamp();
    compiler_fingerprint();
    if std::env::var_os("CARGO_FEATURE_EMBEDDED_LLD").is_some() {
        build_lld_shim();
    }
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_files(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// Hashes every input that can change a cached `TypedModule`/`ModuleSignature` (the front-end
/// crates, the stdlib sources, Cargo.lock) into `LIN_COMPILER_FINGERPRINT`, which is folded into
/// the module cache key and stamp so a cache written by a different compiler build is never
/// reused (issue #138).
fn compiler_fingerprint() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let crates = manifest.parent().unwrap().to_path_buf();
    let workspace = crates.parent().unwrap().to_path_buf();
    let mut files = Vec::new();
    for krate in ["lin-common", "lin-lex", "lin-parse", "lin-check", "lin-ir", "lin-compile"] {
        let root = crates.join(krate);
        collect_filtered(&root.join("src"), "rs", &mut files);
        files.push(root.join("Cargo.toml"));
    }
    // Stdlib sources (the `include_str!` targets). Only `*.lin`, never dot-dirs: `lin test
    // stdlib/` writes `stdlib/.lin-cache/`, which must not perturb the fingerprint.
    collect_filtered(&workspace.join("stdlib"), "lin", &mut files);
    files.push(workspace.join("Cargo.toml"));
    files.push(workspace.join("Cargo.lock"));
    files.retain(|f| f.exists());
    for f in &files {
        println!("cargo:rerun-if-changed={}", f.display());
    }
    files.sort();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for f in &files {
        let rel = f.strip_prefix(&workspace).unwrap_or(f);
        let mut bytes = rel.to_string_lossy().replace('\\', "/").into_bytes();
        bytes.push(0);
        bytes.extend(fs::read(f).unwrap_or_default());
        bytes.push(0);
        for b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    println!("cargo:rustc-env=LIN_COMPILER_FINGERPRINT={:016x}", h);
}

/// Collect files with extension `ext` under `dir`, skipping dot-directories and dot-files
/// (editor swap files, `.lin-cache`).
fn collect_filtered(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if p.is_dir() {
            collect_filtered(&p, ext, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some(ext) {
            out.push(p);
        }
    }
}

fn runtime_stamp() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let crates = manifest.parent().unwrap().to_path_buf();
    let workspace = crates.parent().unwrap().to_path_buf();

    let mut files = Vec::new();
    // `lin-runtime-shared` compiles `lin-runtime`'s sources, so only its manifest is its own input;
    // naming a `src` directory it does not have would make cargo rerun this script on every build.
    for (krate, has_src) in [("lin-runtime", true), ("lin-runtime-shared", false), ("lin-common", true)] {
        let root = crates.join(krate);
        if has_src {
            // A directory rerun-if-changed makes cargo rescan the whole tree for modifications.
            println!("cargo:rerun-if-changed={}", root.join("src").display());
            collect_files(&root.join("src"), &mut files);
        }
        println!("cargo:rerun-if-changed={}", root.join("Cargo.toml").display());
        files.push(root.join("Cargo.toml"));
    }
    let lock = workspace.join("Cargo.lock");
    if lock.exists() {
        println!("cargo:rerun-if-changed={}", lock.display());
        files.push(lock);
    }
    files.sort();

    // FNV-1a 64: stable, dependency-free. The stamp is produced and checked by the same `lin`
    // binary, so it only has to be deterministic, not cryptographic.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for b in bytes {
            h ^= *b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for f in &files {
        let rel = f.strip_prefix(&workspace).unwrap_or(f);
        feed(rel.to_string_lossy().replace('\\', "/").as_bytes());
        feed(&[0]);
        feed(&fs::read(f).unwrap_or_default());
        feed(&[0]);
    }
    println!(
        "cargo:rustc-env=LIN_RUNTIME_STAMP={}+{:016x}",
        std::env::var("CARGO_PKG_VERSION").unwrap(),
        h
    );
}

/// Locate `llvm-config` for the LLVM that llvm-sys links (same lookup order as llvm-sys: the
/// `LLVM_SYS_221_PREFIX` env var, then PATH).
fn llvm_config() -> PathBuf {
    println!("cargo:rerun-if-env-changed=LLVM_SYS_221_PREFIX");
    if let Some(prefix) = std::env::var_os("LLVM_SYS_221_PREFIX") {
        let p = PathBuf::from(prefix).join("bin").join("llvm-config");
        if p.exists() {
            return p;
        }
    }
    for candidate in ["llvm-config-22", "llvm-config"] {
        if Command::new(candidate).arg("--version").output().map(|o| o.status.success()).unwrap_or(false) {
            return PathBuf::from(candidate);
        }
    }
    panic!("embedded-lld: llvm-config not found (set LLVM_SYS_221_PREFIX)");
}

fn llvm_config_out(cfg: &Path, arg: &str) -> String {
    let out = Command::new(cfg).arg(arg).output().unwrap_or_else(|e| panic!("embedded-lld: {} {}: {}", cfg.display(), arg, e));
    assert!(out.status.success(), "embedded-lld: {} {} failed", cfg.display(), arg);
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn build_lld_shim() {
    println!("cargo:rerun-if-changed=src/lld_shim.cpp");
    let cfg = llvm_config();
    let includedir = llvm_config_out(&cfg, "--includedir");
    let libdir = llvm_config_out(&cfg, "--libdir");

    let driver_h = Path::new(&includedir).join("lld/Common/Driver.h");
    let elf_lib = Path::new(&libdir).join("liblldELF.a");
    if !driver_h.exists() || !elf_lib.exists() {
        panic!(
            "embedded-lld: lld headers/libraries not found ({} / {}). Install lld's development \
             package for LLVM 22 (Debian/Ubuntu: `apt install liblld-22-dev` from apt.llvm.org), \
             or build without the `embedded-lld` feature.",
            driver_h.display(),
            elf_lib.display()
        );
    }

    let mut build = cc::Build::new();
    build.cpp(true).file("src/lld_shim.cpp").include(&includedir).warnings(false);
    for flag in llvm_config_out(&cfg, "--cxxflags").split_whitespace() {
        if flag.starts_with("-I") {
            continue;
        }
        build.flag_if_supported(flag);
    }
    build.compile("lin_lld_shim");

    // Static, NOT bundled into the rlib: they are linked at the final `lin` link, where rustc
    // places them before llvm-sys's LLVM libraries (lin-compile depends on llvm-sys), so the LLVM
    // symbols lld needs resolve against the LLVM that is already linked into `lin`.
    println!("cargo:rustc-link-search=native={}", libdir);
    println!("cargo:rustc-link-lib=static:-bundle=lldELF");
    println!("cargo:rustc-link-lib=static:-bundle=lldCommon");
}
