//! Binary production pipeline for Lin.
//! Orchestrates: source -> lex -> parse -> type check -> LLVM codegen -> link -> binary.

mod build_cache;
mod cache_dir;

use lin_check::modules::{
    check_module_with_imports, module_identity_of_file, module_key, parse_source, pre_resolve_imports_from_ast,
    tag_of, CheckedModule, ModuleError, ModuleStore, OnError, Session,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::process::Command;

use inkwell::context::Context;
use lin_check::typed_ir::TypedModule;
use lin_check::ModuleSignature;
use lin_codegen::Codegen;
pub use lin_codegen::PgoMode;
use lin_ir::rc_elide;

mod toolchain;
pub use toolchain::{run_embedded_lld, LLD_SUBCOMMAND, RUNTIME_STAMP, STAMP_SUBCOMMAND};

#[derive(Debug)]
pub struct CompileOptions {
    pub source_path: PathBuf,
    pub output_path: PathBuf,
    pub emit_ir: bool,
    pub optimize: bool,
    pub coverage: bool,
    /// `--debug`/`-g`: emit DWARF line tables and a source-mapped binary for stepping in a
    /// debugger (lldb/CodeLLDB). Implies `optimize = false` (O0, so line mapping holds), keeps the
    /// object file's debug sections, and keeps `val` globals at default linkage so the debugger can
    /// resolve them. Default false — normal builds are byte-unaffected.
    pub debug: bool,
    /// Profile-Guided Optimization mode. Defaults to `PgoMode::None` (standard O2, byte-identical
    /// to the previous behaviour). Set by `LIN_PGO_GEN=1` (instrument) or
    /// `LIN_PGO_USE=<profdata>` (use merged profile).
    pub pgo: PgoMode,
    /// Take the binary an earlier build of the same program kept, and keep this one (COMPILER.md § Build cache).
    pub reuse: bool,
    /// Emit a large module as several objects on several threads (COMPILER.md § Parallel object emission).
    /// Off where the caller already builds a program per core.
    pub split_objects: bool,
}

#[derive(Debug)]
pub struct CheckOptions {
    pub source_path: PathBuf,
}

#[derive(Debug)]
pub enum CompileError {
    Io(std::io::Error),
    TypeCheck(Vec<lin_common::Diagnostic>),
    Codegen(String),
    Link(String),
    /// A circular import was detected while resolving the module graph. Carries the
    /// cycle as a human-readable path chain (e.g. `a -> b -> a`).
    ImportCycle(String),
    /// An `import` referred to a module file that does not exist. Carries the import path as
    /// written, the absolute path we tried to read, an optional did-you-mean suggestion, whether
    /// the import looked like a stdlib (`std/...`) import, the span of the import statement, and
    /// the file that contained it (for diagnostic rendering).
    ModuleNotFound {
        import_path: String,
        tried: PathBuf,
        suggestion: Option<String>,
        std_like: bool,
        span: lin_common::Span,
        importing_file: String,
    },
    /// The entry source file passed on the command line does not exist.
    SourceFileNotFound(PathBuf),
    /// An internal compiler error that stops this compilation (and only it): e.g. a value whose ownership
    /// `rc_insert` does not model (`lin_ir::rc_insert::untaken_error`). The text is complete.
    Internal(String),
}

impl From<ModuleError> for CompileError {
    fn from(e: ModuleError) -> Self {
        match e {
            ModuleError::Io(e) => CompileError::Io(e),
            ModuleError::TypeCheck(diags) => CompileError::TypeCheck(diags),
            ModuleError::ImportCycle(cycle) => CompileError::ImportCycle(cycle),
            ModuleError::ModuleNotFound { import_path, tried, suggestion, std_like, span, importing_file } => {
                CompileError::ModuleNotFound { import_path, tried, suggestion, std_like, span, importing_file }
            }
        }
    }
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompileError::Io(e) => write!(f, "I/O error: {}", e),
            CompileError::TypeCheck(diags) => {
                for d in diags {
                    writeln!(f, "type error: {}", d.message)?;
                }
                Ok(())
            }
            CompileError::Codegen(msg) => write!(f, "codegen error: {}", msg),
            CompileError::Internal(msg) => write!(f, "{}", msg),
            CompileError::Link(msg) => write!(f, "build error: {}", msg),
            CompileError::ImportCycle(chain) => {
                write!(f, "circular import detected: {}", chain)
            }
            CompileError::ModuleNotFound {
                import_path,
                tried,
                suggestion,
                std_like,
                ..
            } => {
                write!(
                    f,
                    "module not found: could not resolve import \"{}\"\n  tried to read: {}",
                    import_path,
                    tried.display()
                )?;
                if *std_like {
                    write!(
                        f,
                        "\n  note: \"{}\" is not a built-in stdlib module",
                        import_path
                    )?;
                }
                if let Some(s) = suggestion {
                    write!(f, "\n  help: did you mean \"{}\"?", s)?;
                }
                Ok(())
            }
            CompileError::SourceFileNotFound(path) => {
                write!(f, "source file not found: {}", path.display())
            }
        }
    }
}

impl From<std::io::Error> for CompileError {
    fn from(e: std::io::Error) -> Self {
        CompileError::Io(e)
    }
}

/// The product of the shared front-end prefix: source text through type-checked main module
/// with all imports resolved. `compile()` continues into lowering/codegen; `check()` stops here.
struct CheckedFrontEnd {
    source: String,
    module_name: String,
    typed_module: TypedModule,
    imported_modules: std::collections::BTreeMap<String, TypedModule>,
    import_order: Vec<String>,
    import_sources: HashMap<String, (String, String)>,
    /// The entry module's own canonical key (`./main`): the key a dependency's `import ".../main"`
    /// resolves to when it imports the entry back (#298).
    entry_key: String,
    /// Non-error diagnostics (warnings) produced while checking the main module.
    warnings: Vec<lin_common::Diagnostic>,
    /// `Findings::call_copies` of every module.
    call_copies: Vec<lin_check::types::Type>,
    /// Every source file read.
    sources: Vec<build_cache::Source>,
}

/// What a finished build says about keeping its binary.
struct Built {
    sources: Vec<build_cache::Source>,
    /// `false` when the binary depends on more than the sources, or the build had something to say
    /// that a reused one would not.
    keep: bool,
}

/// Run the shared front end: read source, lex+parse, recursively resolve+type-check imports,
/// then type-check the main module with the resolved import types. Used by both `compile()`
/// (which proceeds to codegen) and `check()` (which stops here), so the two never diverge on
/// how imports are resolved or how the module cache is consulted.
fn check_front_end(source_path: &Path) -> Result<CheckedFrontEnd, CompileError> {
    // A new compilation: forget the previous one's resolved sum aliases (PERFORMANCE.md § Nullable sums / #163).
    lin_check::types::Type::clear_sum_aliases();
    // 1. Read source
    let source = std::fs::read_to_string(source_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CompileError::SourceFileNotFound(source_path.to_path_buf())
        } else {
            CompileError::Io(e)
        }
    })?;
    let module_name = source_path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    // A bare filename (`lin build main.lin`) has an empty parent; use `.` so module keys stay
    // root-relative (and so deterministic) instead of absolute.
    let base_dir = match source_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };

    // 2. Lex + Parse
    let mut ast_module = parse_source(&source).map_err(CompileError::TypeCheck)?;
    MOCKED.with(|m| *m.borrow_mut() = lin_check::replaced_exports(&ast_module));

    // 3a. Pre-resolve imports so we know real export types before checking the main module.
    // `import_order` preserves DFS insertion order so codegen registers dependencies first.
    let mut resolved: std::collections::BTreeMap<String, Arc<CheckedModule>> = Default::default();
    let mut import_order: Vec<String> = Vec::new();
    // import_sources holds (abs_source_path, source_text) for user-defined (non-stdlib) imports only.
    let mut import_sources: HashMap<String, (String, String)> = HashMap::new();
    let mut sources = vec![build_cache::Source::new(source_path, &source)];
    let session = Session {
        store: &DiskStore,
        on_error: OnError::Stop,
        mocked: MOCKED.with(|m| m.borrow().clone()),
        legacy_block_tail: MIGRATING.with(|m| m.get()),
        expr_types: Default::default(),
    };
    let mut spellings = Vec::new();
    pre_resolve_imports_from_ast(&session, &mut ast_module, &base_dir, source_path, &mut resolved, &mut import_order, &mut import_sources, &mut spellings)?;
    sources.extend(spellings.iter().filter_map(|(path, text)| Some(build_cache::Source::new(path, text.as_deref()?))));

    // The entry module's tag: its canonical path relative to its own directory (the project root).
    let main_tag = tag_of(
        &source_path.canonicalize().unwrap_or_else(|_| source_path.to_path_buf()).to_string_lossy(),
        &base_dir,
    );
    let entry_key = {
        let identity = module_identity_of_file(source_path);
        module_key("<entry>", &identity, &base_dir)
    };
    let entry_source_dir = base_dir.canonicalize().unwrap_or_else(|_| base_dir.clone());
    // 3b. Type check main module with pre-resolved import types.
    // `check_warnings` carries non-error diagnostics (e.g. the streams must-use WARNING); the
    // callers (`check()` / `compile()`) render them — `check_front_end` only collects.
    let (mut typed_module, check_warnings) = check_module_with_imports(&session, &ast_module, &resolved, false, &main_tag, &resolved.values().map(|m| m.typed.generic_tv_base).collect(), Some(&entry_source_dir))
        .map_err(CompileError::TypeCheck)?;
    if session.legacy_block_tail {
        LAST_EXPR_TYPES.with(|t| *t.borrow_mut() = session.expr_types.take());
    }

    // Nothing else holds them: the disk cache keeps no module, so none is copied here.
    let mut imported_modules: std::collections::BTreeMap<String, TypedModule> =
        resolved.into_iter().map(|(key, m)| (key, Arc::unwrap_or_clone(m).typed)).collect();

    // ADR-042: a module-level aggregate read from a thread must be one nothing in the program mutates.
    // Judged here, over the main module and every import together, because the writer may be in
    // any of them.
    let mut thread_errors = lin_check::program_check::check_thread_reads(&typed_module, &imported_modules, &entry_key);
    thread_errors.extend(lin_check::program_check::check_frozen_writes(&typed_module, &imported_modules, &entry_key));
    if !thread_errors.is_empty() {
        return Err(CompileError::TypeCheck(
            thread_errors
                .into_iter()
                .map(|(module, d)| match module.and_then(|k| import_sources.get(&k).map(|(path, _)| path.clone())) {
                    Some(path) => d.with_file(path),
                    None => d,
                })
                .collect(),
        ));
    }

    // Which module values another thread reads, for lowering.
    let mut visible = lin_check::program_check::thread_visible_vals(&typed_module, &imported_modules, &entry_key);
    typed_module.thread_visible = visible.remove(&None).unwrap_or_default();
    for (key, module) in imported_modules.iter_mut() {
        module.thread_visible = visible.remove(&Some(key.clone())).unwrap_or_default();
    }

    // A non-fresh array or map passed as a looser view of itself must not be written through. Judged
    // after checking and before the integer-literal erasure, which would hide that `(1 | 2)[]` and
    // `(1 | 2 | 3)[]` differ. The standard library is trusted.
    let lin_ir::container_safety::Findings { diagnostics: mut view_findings, checks, mut call_copies } =
        lin_ir::container_safety::check_module(&typed_module, &imported_modules);
    let mut import_checks = Vec::new();
    for (key, (abs, _)) in &import_sources {
        if let Some(m) = imported_modules.get(key) {
            let found = lin_ir::container_safety::check_module(m, &imported_modules);
            view_findings.extend(found.diagnostics.into_iter().map(|d| d.with_file(abs.clone())));
            import_checks.push((key.clone(), found.checks));
            call_copies.extend(found.call_copies);
        }
    }
    let (view_warnings, view_errors): (Vec<_>, Vec<_>) =
        view_findings.into_iter().partition(|d| d.severity == lin_common::Severity::Warning);
    if !view_errors.is_empty() {
        return Err(CompileError::TypeCheck(view_errors));
    }
    lin_ir::container_safety::insert_checks(&mut typed_module, &imported_modules, &checks);
    for (key, checks) in import_checks {
        if let Some(mut m) = imported_modules.remove(&key) {
            lin_ir::container_safety::insert_checks(&mut m, &imported_modules, &checks);
            imported_modules.insert(key, m);
        }
    }
    let mut check_warnings = check_warnings;
    check_warnings.extend(view_warnings);

    // Path-11 Leg 2, Stage 1 — shadow lambda-set statistics (env-gated; zero cost when off).
    // Aggregates the main module + every (transitively) imported module so the distribution covers
    // user code AND the stdlib combinators it pulls in. Pure measurement — no IR/codegen effect.
    if lin_check::lambda_set_stats::enabled() {
        emit_lambda_set_stats(&module_name, &typed_module, &imported_modules);
    }

    Ok(CheckedFrontEnd {
        source,
        module_name,
        typed_module,
        imported_modules,
        import_order,
        import_sources,
        entry_key,
        warnings: check_warnings,
        call_copies,
        sources,
    })
}

/// Emit Path-11 lambda-set call-site statistics to stderr. Reports the main module and the union
/// of all imported modules (stdlib + user imports) separately, then a grand total. Static counts
/// (one per syntactic call site), not weighted by how often each runs.
fn emit_lambda_set_stats(
    module_name: &str,
    main: &lin_check::TypedModule,
    imports: &std::collections::BTreeMap<String, lin_check::TypedModule>,
) {
    use lin_check::lambda_set_stats::{collect_module, Stats};
    let main_stats = collect_module(main);
    let mut import_stats = Stats::default();
    // Sort import keys for deterministic output.
    let mut keys: Vec<&String> = imports.keys().collect();
    keys.sort();
    for k in keys {
        import_stats.add(&collect_module(&imports[k]));
    }
    let mut total = main_stats.clone();
    total.add(&import_stats);

    eprintln!("=== LIN_LAMBDA_STATS: {module_name} ===");
    eprintln!("[main]    callback-args : {}", main_stats.callback_args.summary());
    eprintln!("[main]    indirect-callees: {}", main_stats.indirect_callees.summary());
    eprintln!("[imports] callback-args : {}", import_stats.callback_args.summary());
    eprintln!("[imports] indirect-callees: {}", import_stats.indirect_callees.summary());
    eprintln!("[TOTAL]   callback-args : {}", total.callback_args.summary());
    eprintln!("[TOTAL]   indirect-callees: {}", total.indirect_callees.summary());
    eprintln!("[TOTAL]   ALL closure call sites: {}", total.combined().summary());
}

thread_local! {
    static MIGRATING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The library exports the program being compiled mocks with `replace`, sorted. A checked module
    /// treats a call to one as unknown, so what it was checked as depends on this set.
    static MOCKED: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
    static LAST_EXPR_TYPES: std::cell::RefCell<Vec<(lin_common::Span, lin_common::Span, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Type-check `path` (and its imports) with block bodies read in their pre-`return` meaning and
/// return the type recorded for every expression of that file, as `(span, full_span, type)`.
/// `None` when the file does not type-check. Only `lin migrate-return` calls this.
pub fn expr_types_for_migration(path: &Path) -> Option<Vec<(lin_common::Span, lin_common::Span, String)>> {
    MIGRATING.with(|m| m.set(true));
    LAST_EXPR_TYPES.with(|t| t.borrow_mut().clear());
    let ok = check_front_end(path).is_ok();
    MIGRATING.with(|m| m.set(false));
    if ok { Some(LAST_EXPR_TYPES.with(|t| std::mem::take(&mut *t.borrow_mut()))) } else { None }
}

/// Type-check `opts.source_path` and all of its (transitive) imports, stopping before any
/// lowering or codegen. Returns the non-error diagnostics (warnings) on success; errors are
/// returned via `Err(CompileError::TypeCheck(_))`. This shares the entire import-resolution
/// front end with `compile()`, so `lin check` and `lin build` agree on what they accept.
pub fn check(opts: &CheckOptions) -> Result<Vec<lin_common::Diagnostic>, CompileError> {
    let front = check_front_end(&opts.source_path)?;

    // Mirror `compile()`'s ADR-036 gate: `replace` is only valid in a `*.test.lin` file.
    let is_test_file = opts.source_path.to_string_lossy().ends_with(".test.lin");
    if !is_test_file && !front.typed_module.replacements.is_empty() {
        let span = front.typed_module.replacements[0].span;
        return Err(CompileError::TypeCheck(vec![lin_common::Diagnostic::error(
            span,
            "`replace` is only allowed in a `*.test.lin` file (it mocks an import for tests). \
             Remove it from this program (ADR-036)."
                .to_string(),
        )]));
    }

    Ok(front.warnings)
}

pub fn compile(opts: &CompileOptions) -> Result<(), CompileError> {
    let entry = build_cache::Entry::of(opts);
    if entry.as_ref().is_some_and(|e| e.reuse(&opts.output_path)) {
        return Ok(());
    }
    let built = build(opts)?;
    if let Some(entry) = entry.filter(|_| built.keep) {
        entry.keep(&opts.output_path, built.sources);
    }
    Ok(())
}

fn build(opts: &CompileOptions) -> Result<Built, CompileError> {
    // A destination-passing fact the post-RC IR does not bear out unwinds with `dps::Mismatch`; build again with
    // the pass off rather than fail a valid program.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| compile_once(opts))) {
        Ok(r) => r,
        Err(payload) if payload.is::<lin_ir::dps::Mismatch>() => {
            lin_ir::dps::disable();
            compile_once(opts)
        }
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

fn compile_once(opts: &CompileOptions) -> Result<Built, CompileError> {
    let CheckedFrontEnd {
        source,
        module_name,
        mut typed_module,
        mut imported_modules,
        call_copies,
        import_order,
        import_sources,
        entry_key,
        warnings,
        sources,
    } = check_front_end(&opts.source_path)?;
    let mut keep = warnings.is_empty();

    lin_ir::lit_erase::erase_int_lit_unions(&mut typed_module);
    for m in imported_modules.values_mut() {
        lin_ir::lit_erase::erase_int_lit_unions(m);
    }
    lin_check::types::Type::respell_record_registry(lin_ir::lit_erase::erase_type);

    // Surface any type-check warnings (e.g. exhaustiveness, did-you-mean) rendered against the
    // main module's source.
    for w in &warnings {
        w.render(&opts.source_path.to_string_lossy(), &source);
    }

    // ADR-036: `replace` is a TEST-ONLY mock — valid only in a `*.test.lin`. Gating on the
    // FILENAME (not the subcommand) means it holds for every entry point: `lin run`/`lin build`
    // on a normal program reject it (a shipped binary must never silently swap an import like
    // stdlib `fs`), while `lin test` AND the ASan CI leg (which runs `lin build <f>.test.lin`)
    // both accept it. A `replace` outside a `.test.lin` is a hard error.
    let is_test_file = opts
        .source_path
        .to_string_lossy()
        .ends_with(".test.lin");
    if !is_test_file && !typed_module.replacements.is_empty() {
        let span = typed_module.replacements[0].span;
        return Err(CompileError::TypeCheck(vec![lin_common::Diagnostic::error(
            span,
            "`replace` is only allowed in a `*.test.lin` file (it mocks an import for tests). \
             Remove it from this program (ADR-036)."
                .to_string(),
        )]));
    }

    // 4. LLVM codegen via the LinIR pipeline (the sole compilation backend).
    // When `opts.coverage` is set, the codegen instruments per-block counters and emits the
    // LLVM coverage-mapping globals; only the main module and user (non-stdlib) imports are
    // instrumented (stdlib import sources are not tracked, so they pass `None` below).
    let context = Context::create();
    let mut cg = Codegen::new(&context, &module_name, opts.coverage, opts.debug);
    let mut spawns_threads = false;

    // DWARF (--debug): register the main module's source for line-table emission. Use the canonical
    // absolute path so the debugger can locate the `.lin` file. No-op without `--debug`.
    if opts.debug {
        let abs = std::fs::canonicalize(&opts.source_path)
            .unwrap_or_else(|_| opts.source_path.clone())
            .to_string_lossy()
            .to_string();
        cg.init_debug_info(&abs, &source);
    }

    // Determine, before any function is declared, whether the whole program may spawn an
    // async boundary — it references any concurrency intrinsic (the `lin_async`/`lin_parallel`/
    // `lin_worker`/… family, reachable only via `std/async`). When it does, codegen must NOT
    // mark user functions `nounwind`, because a runtime fault inside a thunk unwinds through
    // Lin frames to the thread boundary (spec §24.2.2, ADR-041). Scan the main module and every
    // import's intrinsic map.
    let async_intrinsics = [
        "lin_async", "lin_await", "lin_parallel", "lin_race", "lin_timeout", "lin_retry",
        "lin_thread_pool", "lin_worker", "lin_request", "lin_message", "lin_close",
        "lin_pool_async", "lin_serve",
    ];
    let mut uses_async = typed_module.intrinsics.values().any(|n| async_intrinsics.contains(&n.as_str()));
    for m in imported_modules.values() {
        if m.intrinsics.values().any(|n| async_intrinsics.contains(&n.as_str())) {
            uses_async = true;
        }
    }
    // `std/test` guards each test body with the foreign `lin_test_guard`, which is also an unwind boundary.
    let imports_test_guard = |m: &lin_check::typed_ir::TypedModule| {
        m.statements.iter().any(|s| matches!(s,
            lin_check::typed_ir::TypedStmt::ForeignImport { bindings, .. }
                if bindings.iter().any(|b| b.name == "lin_test_guard")))
    };
    uses_async |= imports_test_guard(&typed_module) || imported_modules.values().any(|m| imports_test_guard(m));
    // `LIN_UNWIND_PADS=1` emits the unwind cleanup for every program, so the whole test corpus can exercise it.
    let force_pads = std::env::var("LIN_UNWIND_PADS").is_ok_and(|v| v == "1");
    cg.set_uses_async(uses_async || force_pads);

    // Point coverage at the main module's source (canonical absolute path so llvm-cov can
    // locate the file when reporting).
    cg.set_fault_source(&opts.source_path.to_string_lossy(), &source);
    if opts.coverage {
        let abs = std::fs::canonicalize(&opts.source_path)
            .unwrap_or_else(|_| opts.source_path.clone())
            .to_string_lossy()
            .to_string();
        cg.set_main_source(&abs, &source);
    }

    // ADR-036: group the main module's test `replace` overrides by the import path they target,
    // so each imported module is compiled WITHOUT emitting the replaced export's body — the main
    // module supplies the canonical symbol instead.
    let mut replaced_by_path: HashMap<String, std::collections::HashSet<String>> = HashMap::new();
    for r in &typed_module.replacements {
        let names = replaced_by_path.entry(r.module_path.clone()).or_default();
        names.insert(r.export_name.clone());
        names.insert(r.binding_name.clone());
    }
    let empty_replaced: std::collections::HashSet<String> = std::collections::HashSet::new();
    let json_source_fuse = !replaced_by_path.get("std/fs").is_some_and(|names| names.contains("readJson"));
    cg.json_source_fuse = json_source_fuse;
    cg.bignum_fuse = !replaced_by_path.contains_key("std/bignum");

    // Register imported modules with codegen in dependency order so cross-module slot
    // resolution works correctly (dependencies must be registered before dependents). Each
    // imported module is lowered and compiled through the same LinIR pipeline as the main
    // module (compile_import_from_ir).
    // #298: a dependency that imports the ENTRY module back (a supported cycle) resolves it to
    // `entry_key`. The entry is compiled once, as the main module, under the import-style symbols
    // those importers call; compiling it again here as an ordinary import would duplicate its
    // init and give it a second set of globals.
    let entry_imported_back = import_order.contains(&entry_key);
    // Phase 1: lower every import (ownership conventions + representation inference). Whether an indirect call can
    // hand back its union argument depends on every function of the program (a callback is compiled after the stdlib
    // combinator that calls it), so the return-alias facts are computed over all modules before any pass that uses
    // them runs (phase 2).
    let mut staged: Vec<(&String, lin_ir::LinModule)> = Vec::new();
    let mut callbacks = lin_ir::closure_spec::Library::default();
    let mut import_errors = Vec::new();
    let effects = lin_ir::SharedEffects::default();
    for path in &import_order {
        if entry_imported_back && *path == entry_key {
            continue;
        }
        let imp_module = imported_modules.get(path).unwrap();
        let replaced = replaced_by_path.get(path).unwrap_or(&empty_replaced);
        staged.push((path, cg.lower_import_ir(path, imp_module, &imported_modules, replaced, &replaced_by_path, &mut callbacks, &effects)));
        if let Some((abs, _)) = import_sources.get(path) {
            import_errors.extend(lin_ir::take_lowering_errors().into_iter().map(|d| locate_related(d.with_file(abs.clone()), &import_sources)));
        }
    }
    if !import_errors.is_empty() {
        return Err(CompileError::TypeCheck(import_errors));
    }

    // Compile the main module through LinIR.
    {
        // Collect foreign-library link paths from the main module and every imported module
        // (deduplicated). Each path is resolved against the directory of the file that declares it.
        let mut declare = |decl_dir: &Path, stmts: &[lin_check::typed_ir::TypedStmt]| {
            for stmt in stmts {
                if let lin_check::typed_ir::TypedStmt::ForeignImport { path, .. } = stmt {
                    if path == "lin-runtime" {
                        continue;
                    }
                    let resolved = resolve_foreign_path(decl_dir, path);
                    if !cg.foreign_lib_paths.contains(&resolved) {
                        cg.foreign_lib_paths.push(resolved);
                    }
                }
            }
        };
        let entry_dir = opts.source_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        declare(entry_dir, &typed_module.statements);
        for path in &import_order {
            if let (Some(m), Some((abs, _))) = (imported_modules.get(path), import_sources.get(path)) {
                let dir = Path::new(abs).parent().unwrap_or(Path::new("."));
                declare(dir, &m.statements);
            }
        }
        let (mut ir_module, mono_diags) = lin_ir::lower_entry_module_with_imports(
            &typed_module,
            &imported_modules,
            &replaced_by_path,
            if entry_imported_back { Some(entry_key.as_str()) } else { None },
            cg.specialises_functions(),
            &effects,
        );
        // Monomorphization diagnostics: errors (e.g. an uninferrable type parameter) abort the
        // build; warnings (e.g. specialization-budget overflow → boxed fallback) are rendered but
        // do not stop compilation, since the fallback still produces a correct program.
        let (errors, warnings): (Vec<_>, Vec<_>) = mono_diags
            .into_iter()
            .map(|d| locate_related(d, &import_sources))
            .partition(|d| matches!(d.severity, lin_common::Severity::Error));
        keep &= warnings.is_empty();
        for w in &warnings {
            w.render(&opts.source_path.to_string_lossy(), &source);
        }
        // Stage-1 drift gate (docs/COMPILER.md): compare the frozen pre-classify predicates with the
        // live `classify`-based ones over every type in the lowered module. The type registries are
        // thread-local, so this has to run here, in-process, right after lowering.
        if std::env::var_os("LIN_CONV_TRACE").is_some() {
            for line in lin_ir::conv_coerce_report(&ir_module) {
                eprintln!("{line}");
            }
        }
        if !errors.is_empty() {
            return Err(CompileError::TypeCheck(errors));
        }
        // Before every pass below, which then see the specialised functions as ordinary ones.
        if cg.specialises_functions() {
            let copied = lin_ir::closure_spec::run(&mut ir_module, &callbacks, "");
            cg.set_copied_functions(copied);
        }
        for ir in staged.iter_mut().map(|(_, m)| m).chain(std::iter::once(&mut ir_module)) {
            lin_ir::unused_result::run(ir);
            lin_ir::list_take::run(ir);
        }
        // Coverage reports the functions that never ran, so it keeps every one.
        if !opts.coverage {
            let mut imports: Vec<&mut lin_ir::LinModule> = staged.iter_mut().map(|(_, m)| m).collect();
            lin_ir::ir::prune_unreachable(&ir_module, &mut imports);
        }
        let mut staged: Vec<(&String, lin_ir::LinModule)> =
            staged.into_iter().map(|(path, ir)| (path, cg.prepare_import_ir(path, ir))).collect();
        // Representation-inference pass (repr.rs) — runs after monomorphize+lower and before every
        // ownership pass (box-shell resolution, rc_insert, rc_elide), so RC sees representation-stable
        // IR; the flat-nullable decision follows it directly. STAGE 3: stores the per-temp repr
        // table on each `func.repr` for codegen to consume at every packed-vs-boxed DECIDE / ASSUME
        // site; in debug builds also asserts the Stage-2 oracle (new analysis == old type
        // predicates) + the soundness verifier.
        // Ownership conventions: `infer_conventions` annotates each IR function with its per-param /
        // per-return conventions, which `rc_elide` (via `lin_ir::pipeline::run`) reads. When
        // `LIN_OWNERSHIP_SHADOW` is set, the verifier runs over the lowered IR and hard-rejects UnauditedIntrinsic violations (also enforced by codegen verify_module).
        lin_ir::union_roundtrip::run(&mut ir_module);
        lin_ir::dead_union_result::run(&mut ir_module);
        lin_ir::ownership_verify::infer_conventions(&mut ir_module);
        if std::env::var("LIN_OWNERSHIP_SHADOW").is_ok() {
            emit_ownership_shadow_report(&ir_module, &opts.source_path.to_string_lossy());
        }
        lin_ir::repr::run(&mut ir_module);
        // Representation is settled before ownership, by one authority: which `Scalar | Null` temps are held flat
        // is decided here, and every later pass (shell-free resolution, insertion, elision) reads it.
        lin_ir::repr::mark_flat_nullable(&mut ir_module);
        {
            let mut modules: Vec<&mut lin_ir::LinModule> = staged.iter_mut().map(|(_, m)| m).chain(std::iter::once(&mut ir_module)).collect();
            cg.boxed_returns = lin_ir::flat_box::mark_flat_box(&mut modules);
        }
        let modules: Vec<_> = std::iter::once(&ir_module).chain(staged.iter().map(|(_, m)| m)).collect();
        if lin_ir::ir::program_copies_shared_records(&modules) {
            cg.set_marked_record_copies();
        }
        if lin_ir::ir::program_reads_views(&modules) {
            cg.set_checked_map_writes();
        }
        let mut copied = lin_ir::ir::CopiedRecords::of(&modules);
        call_copies.iter().for_each(|t| copied.add_call_copy(t));
        if copied.freezes_maps() {
            cg.set_checked_map_writes();
        }
        let freezes = copied.freezes();
        cg.set_copied_records(copied);
        // A fault is only caught (and so only needs its frames' cleanup) where the program can reach a
        // boundary that catches it, not merely where a library with one is imported. `std/test`'s guard counts
        // only under a sanitiser: a test that faults is rare, its process ends soon after, and the cleanup
        // blocks would slow every test build.
        let test_guards = std::env::var_os("LIN_SANITIZE").is_some();
        cg.set_unwind_pads(force_pads || lin_ir::ir::program_catches_faults(&std::iter::once(&ir_module).chain(staged.iter().map(|(_, m)| m)).collect::<Vec<_>>(), test_guards));
        // Whole-program immutability (`lin_ir::immut`): which record layouts are never written after
        // construction. Every module's passes and codegen read the same facts.
        let immutable = if std::env::var_os("LIN_NO_IMMUT").is_some() {
            None
        } else {
            let mut facts = immutability_facts(&staged, &ir_module, &typed_module, &imported_modules, &import_sources, &opts.source_path, &source);
            let modules: Vec<&lin_ir::LinModule> = staged.iter().map(|(_, m)| m).chain(std::iter::once(&ir_module)).collect();
            facts.elements_kept = !modules.iter().any(|m| module_spawns_threads(m)) || lin_ir::append_borrow::elements_kept(&modules);
            Some(std::sync::Arc::new(facts))
        };
        // `LIN_VERIFY_IMMUT=1`: every field write checks, at run time, that its record's layout is not one of
        // these. `=force` claims every layout immutable (a self-test that the check fires).
        match std::env::var("LIN_VERIFY_IMMUT").as_deref() {
            Ok("force") => cg.verify_immut = immutable.as_ref().map(|f| std::sync::Arc::new(f.all.clone())),
            Ok("1") => cg.verify_immut = immutable.as_ref().map(|f| std::sync::Arc::new(f.immutable.clone())),
            _ => {}
        }
        // Hold immutable all-scalar records and sums by value (`lin_ir::copy`). It runs on every module before
        // the whole-program facts below are computed and before ownership insertion.
        ir_module.immutable = immutable.clone();
        for (_, ir) in staged.iter_mut() {
            ir.immutable = immutable.clone();
        }
        {
            let mut modules: Vec<&mut lin_ir::LinModule> = staged.iter_mut().map(|(_, m)| m).chain(std::iter::once(&mut ir_module)).collect();
            lin_ir::copy::run(&mut modules);
            if freezes {
                lin_ir::frozen_flow::mark_never_frozen(&mut modules);
            }
        }
        // Phase 2: with the whole program lowered, compute the return-alias facts once and finish every module.
        cg.import_ret_alias = {
            let mods: Vec<&lin_ir::LinModule> = staged.iter().map(|(_, m)| m).chain(std::iter::once(&ir_module)).collect();
            lin_ir::box_shell::whole_program_alias_facts(&mods)
        };
        spawns_threads = staged.iter().map(|(_, m)| m).chain(std::iter::once(&ir_module)).any(module_spawns_threads);
        cg.set_seal_globals(spawns_threads);
        for (path, ir) in staged {
            let imp_module = imported_modules.get(path).unwrap();
            let src = import_sources.get(path);
            let replaced = replaced_by_path.get(path).unwrap_or(&empty_replaced);
            cg.finish_import_from_ir(path, ir, imp_module, src, replaced);
        }
        let rc = lin_ir::pipeline::run(&mut ir_module, &cg.import_ret_alias, &cg.import_named_convs, lin_ir::pipeline::PassSet { json_source_fuse, ..lin_ir::pipeline::PassSet::ENTRY });
        let mut untaken = std::mem::take(&mut cg.rc_untaken);
        untaken.extend(rc.untaken);
        if !untaken.is_empty() {
            return Err(CompileError::Internal(lin_ir::rc_insert::untaken_error(&untaken)));
        }
        // Static RC-balance verifier (Cluster 2) — VERIFICATION ONLY, gated on `LIN_VERIFY_RC=1`,
        // OFF by default so it can never affect a normal build. Runs on the FINAL lowered IR (after
        // RC insertion + rc_elide + escape stack-alloc) and reports per-path leak / over-release /
        // use-after-release imbalances to stderr. Never mutates `ir_module`.
        lin_ir::rc_insert::dump_final_if_requested(&ir_module);
        lin_ir::rc_verify::verify_if_enabled(&ir_module, &opts.source_path.to_string_lossy());
        cg.unroll_self_recursion(&mut ir_module);
        cg.set_static_arrays(lin_ir::static_array::analyze(&ir_module));
        cg.compile_module_from_ir(&ir_module);
    }

    // Emit the module-level coverage globals once every module has been compiled.
    if opts.coverage {
        cg.finalize_coverage();
    }

    // DWARF (--debug): finalise all debug metadata before any IR/object emission. No-op otherwise.
    cg.finalize_debug_info();

    // LIN_SANITIZE=address: instrument the generated code for AddressSanitizer (see `link`).
    let sanitize_address = sanitize_address_enabled();
    if sanitize_address {
        cg.mark_sanitize_address();
    }

    // Debug builds are O0: the LLVM optimisation pipeline would mangle/coalesce instructions and
    // break the line-table mapping. `opts.optimize` is already false in `--debug` (set by the CLI),
    // but guard here too so debug info is never run through the optimiser.
    if opts.optimize && !opts.debug {
        // BL.1: bitcode-runtime merge (opt-in via LIN_BC_RUNTIME=1).
        // Loads the runtime bitcode produced by
        //   RUSTFLAGS="--emit=llvm-bc -C codegen-units=1 -C opt-level=2" cargo build -p lin-runtime
        // and merges it into the user module before the O2 pass, so the
        // inliner can see every runtime body and cancel box/unbox/RC pairs.
        // Default build is unchanged; only the flag-on path differs.
        if std::env::var_os("LIN_BC_RUNTIME").is_some() {
            match find_runtime_bc(spawns_threads) {
                Some(bc_path) => {
                    match std::fs::read(&bc_path) {
                        Ok(bc_bytes) => {
                            cg.merge_runtime_bitcode(&bc_bytes)
                                .map_err(|e| CompileError::Codegen(format!("LIN_BC_RUNTIME merge failed: {e}")))?;
                        }
                        Err(e) => {
                            eprintln!("Warning: LIN_BC_RUNTIME set but could not read {:?}: {e}", bc_path);
                        }
                    }
                }
                None => {
                    eprintln!("Warning: LIN_BC_RUNTIME set but no runtime bitcode found.");
                    eprintln!("  Build it first:");
                    eprintln!("  RUSTFLAGS=\"--emit=llvm-bc -C codegen-units=1 -C opt-level=2\" cargo build -p lin-runtime -p lin-runtime-shared");
                }
            }
        }
        // The passes can crash on a broken module, so it is refused before them.
        if let Err(e) = cg.verify() {
            if opts.emit_ir {
                cg.emit_llvm_ir(&beside(&opts.output_path, ".ll")).map_err(CompileError::Codegen)?;
            }
            return Err(CompileError::Codegen(e));
        }
        cg.run_optimization_passes(&opts.pgo).map_err(CompileError::Codegen)?;
    }
    cg.call_preserving_stubs_normally_where_unwound();

    if sanitize_address {
        cg.run_asan_pass().map_err(CompileError::Codegen)?;
    }

    // 5. Emit LLVM IR if requested. Emitted AFTER the optimisation pipeline so it reflects the IR
    // that is actually compiled into the object — with `LIN_NO_OPT=1`/`--debug` (optimize == false)
    // the pipeline is skipped, so this is the raw pre-optimisation IR (what the IR-inspection tests
    // rely on); with optimisation on it is the optimised IR (so e.g. inlined leaf helpers are gone).
    // Still before `verify` so broken IR can be inspected.
    if opts.emit_ir {
        let ir_path = beside(&opts.output_path, ".ll");
        cg.emit_llvm_ir(&ir_path).map_err(CompileError::Codegen)?;
    }

    cg.verify().map_err(CompileError::Codegen)?;

    // 6. Emit object file. Its name is this build's own, so that builds running together never link each
    // other's. A debug build keeps its object, under the output's name.
    let obj_path = if opts.debug {
        beside(&opts.output_path, ".o")
    } else {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        beside(&opts.output_path, &format!(".{}.{}.o", std::process::id(), seq))
    };
    // A large module is emitted as several objects, on several threads. Debug, sanitised and instrumented
    // builds keep one, and so do hosts whose object format this has not been tried on.
    let split = cfg!(target_os = "linux")
        && opts.split_objects
        && !opts.debug
        && !opts.coverage
        && !sanitize_address
        && matches!(opts.pgo, PgoMode::None)
        && std::env::var_os("LIN_BC_RUNTIME").is_none();
    let parts = if split { cg.object_parts(codegen_parts_limit()) } else { 1 };
    let objects: Vec<TempFile> = if parts == 1 {
        vec![TempFile(obj_path)]
    } else {
        (0..parts).map(|i| TempFile(beside(&obj_path, &format!(".{i}.o")))).collect()
    };
    let obj_paths: Vec<PathBuf> = objects.iter().map(|o| o.0.clone()).collect();
    if parts == 1 {
        cg.emit_object_file(&obj_paths[0]).map_err(CompileError::Codegen)?;
    } else {
        cg.emit_split_objects(&obj_paths).map_err(CompileError::Codegen)?;
    }

    // 7. Collect foreign library paths and validate they exist
    let foreign_libs = cg.foreign_lib_paths.clone();
    for lib in &foreign_libs {
        let lib_path = Path::new(lib);
        if !lib_path.exists() {
            return Err(CompileError::Link(format!(
                "could not build your program: a required external library could not be found (missing library: {})",
                lib
            )));
        }
    }

    // 8. Link with runtime and any foreign libraries
    link(&obj_paths, &opts.output_path, &foreign_libs, opts.coverage, &opts.pgo, opts.debug, spawns_threads)?;

    // The .o file is kept for debug builds: on Linux lldb reads DWARF from the linked binary, but on macOS
    // the debug map points lldb at the individual .o, so removing it breaks source-line debugging there.
    if opts.debug {
        std::mem::forget(objects);
    }

    // A foreign library is found and linked by the system toolchain, from files no key here names.
    keep &= foreign_libs.is_empty();
    Ok(Built { sources, keep })
}

/// `LIN_CODEGEN_PARTS=<n>`: the most objects a module is emitted as; `1` emits it whole, on one thread.
fn codegen_parts_limit() -> Option<usize> {
    let value = std::env::var("LIN_CODEGEN_PARTS").ok()?;
    let limit = value.trim().parse().ok();
    if limit.is_none() {
        eprintln!("warning: LIN_CODEGEN_PARTS ignored: expected a number of objects");
    }
    limit
}

/// `output` with `suffix` added to its whole name: `x.a` and `x.b` share no file.
fn beside(output: &Path, suffix: &str) -> PathBuf {
    let mut name = output.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}

/// A file removed when this is dropped, however the build ends.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// -------------------------------------------------------------------------
// Module cache
// -------------------------------------------------------------------------

/// On-disk cache format version. Bump this whenever the layout of the serialized `TypedModule`
/// or any `Type`/`TypedStmt`/`ModuleSignature` it embeds changes, OR when the cache-key derivation
/// below changes. A bump invalidates every existing `.typed`/`.sig` entry: the embedded stamp no
/// longer matches, so a stale entry written by an older binary is rejected (not silently
/// bincode-deserialized into a wrong-but-structurally-valid struct).
// Bumped to 2: Stage 0.5 of sealed-records changed `Type::Object` from a tuple variant
// `Object(IndexMap)` to a struct variant `Object { fields, sealed }`, altering the bincode
// layout of every serialized `Type`. A `.typed`/`.sig` written by a v1 binary must be rejected
// rather than mis-deserialized. See PERFORMANCE.md § Packed records (Type serialization changed → cache version bump).
// v3 (Path-11): `Type::Function` gained an inert `lset: LambdaSet` field and `TypedExpr::Function`
// gained `lambda_id: u32`, changing the bincode layout of every serialized `Type`/`TypedStmt`.
// A `.typed`/`.sig` written by a v2 binary must be rejected (stale layout → mis-decode).
// v4 (feat/tar-entries): `Type::TarEntry` added as a new enum variant (after `Promise`), shifting
// the bincode discriminant of every variant that follows. Stale v3 `.typed`/`.sig` must be rejected.
// v5 (fix/lsp-named-type-display): `Type::Object` gained a `name: Option<String>` field. Old caches
// decode as `None` via `#[serde(default)]`, but the stamp is bumped to be safe.
// v6 (refactor/opaque-type): `Type::TarEntry` (unit variant) replaced by `Type::Opaque(String)`
// (newtype variant). The bincode discriminant shifts for every variant after `Promise`, and the
// payload of what was `TarEntry` changes from unit → string. Stale v5 caches must be rejected.
// v7 (feat/computed-key-int-maps): `TypedExpr::MakeObject` gained `order: Vec<ObjEntry>`
// (source-order object-literal entries, ADR-027); bincode is not self-describing, so bump.
// v8 (fix/object-pattern-type-subpatterns): `TypedPatternField` gained `type_test`
// (per-field `is T` test in object patterns); bincode is not self-describing, so bump.
// v9 (feat/contextual-int-widening, ADR-019): integer arithmetic checked against a wider/signed
// expected type is now computed in that type; cached typed modules carry the old semantics.
// v10 (fix/contextual-widening-annotated): cached typed modules carry the old widening semantics.
// v11 (fix/nested-array-destructure): object/array patterns nest (`TypedPatternField.type_test`
// may hold an Array/Object sub-pattern; nested `val` destructures emit trailing statements), so
// cached typed modules carry the old pattern semantics.
//
// NOTE: `COMPILER_FINGERPRINT` (a build.rs hash of the lex/parse/check/ir/stdlib sources, issue
// #138; covers lin-common/lex/parse/check/ir/compile + stdlib `*.lin`) is folded into both the stamp and the key salt, so ordinary compiler changes invalidate
// the cache automatically. `CACHE_FORMAT_VERSION` is now only a belt-and-braces layout marker.
// v12 (perf/nullable-sum-child-slots, PERFORMANCE.md § Nullable sum children): `TypedModule` gained `sum_aliases`.
// v13: `sum_aliases` holds (name, expanded union) for this module's own aliases only.
// v14 (PERFORMANCE.md § Nullable record fields in sums): `sum_aliases` also holds this module's sealed RECORD aliases (name, record).
// v15 (simplification stage 3): `Type::Named` carries a module-qualified declaration id
// (`Name@<tag>`); `TypedModule`/`ModuleSignature` gained `module_tag`, `TypedModule` gained `decls`.
// v16 (ADR-040): `Type::Opaque` gained type arguments (`Opaque(String, Vec<Type>)`), shifting its
// bincode payload.
// v17: `TypedModule` and `ModuleSignature` gained `record_bounds` (bounds of inline-record hidden type parameters).
const CACHE_FORMAT_VERSION: u32 = 17;

/// Hash of the compiler sources that affect typed output, computed by `build.rs`.
const COMPILER_FINGERPRINT: &str = env!("LIN_COMPILER_FINGERPRINT");

/// Magic prefix written at the head of every `.typed`/`.sig` cache file. Combined with the
/// compiler version and `CACHE_FORMAT_VERSION`, this is the on-disk compatibility stamp checked
/// before any bincode payload is deserialized.
const CACHE_MAGIC: &[u8] = b"LINC";

/// The version stamp that prefixes every cache payload on disk: magic + format version + the
/// compiler package version. Any mismatch (older binary, layout bump, different `lin` build)
/// rejects the cache entry at read time.
fn cache_stamp() -> Vec<u8> {
    cache_stamp_for(COMPILER_FINGERPRINT)
}

fn cache_stamp_for(fingerprint: &str) -> Vec<u8> {
    let mut stamp = Vec::new();
    stamp.extend_from_slice(CACHE_MAGIC);
    stamp.extend_from_slice(&CACHE_FORMAT_VERSION.to_le_bytes());
    let pkg = env!("CARGO_PKG_VERSION").as_bytes();
    stamp.extend_from_slice(&(pkg.len() as u32).to_le_bytes());
    stamp.extend_from_slice(pkg);
    stamp.extend_from_slice(&(fingerprint.len() as u32).to_le_bytes());
    stamp.extend_from_slice(fingerprint.as_bytes());
    stamp
}

/// The cache-key salt folded into every module's cache key alongside its source and import
/// signatures. Distinct from `cache_stamp` (which gates on-disk *deserialization*); this salt
/// changes the *filename* so a key computed by an incompatible binary never even names the same
/// file. Kept in sync with the stamp components.
fn cache_key_salt() -> String {
    let meaning = if MIGRATING.with(|m| m.get()) { "legacy-block-tail" } else { "return" };
    let mocked = MOCKED.with(|m| m.borrow().iter().map(|(p, n)| format!("{p}:{n}")).collect::<Vec<_>>().join(","));
    if mocked.is_empty() {
        format!("linc:v{}:{}:{}:{}", CACHE_FORMAT_VERSION, env!("CARGO_PKG_VERSION"), COMPILER_FINGERPRINT, meaning)
    } else {
        format!("linc:v{}:{}:{}:{}:mocked={}", CACHE_FORMAT_VERSION, env!("CARGO_PKG_VERSION"), COMPILER_FINGERPRINT, meaning, mocked)
    }
}

/// Strip and verify the cache stamp at the head of a cache file, returning the bincode payload
/// slice if (and only if) the stamp matches this binary. A mismatch yields `None` so the caller
/// falls back to a fresh check instead of deserializing incompatible bytes.
fn verify_stamp(bytes: &[u8]) -> Option<&[u8]> {
    let stamp = cache_stamp();
    if bytes.len() < stamp.len() || bytes[..stamp.len()] != stamp[..] {
        return None;
    }
    Some(&bytes[stamp.len()..])
}

/// Prepend the cache stamp to a serialized payload before writing it to disk.
fn with_stamp(payload: &[u8]) -> Vec<u8> {
    let mut out = cache_stamp();
    out.extend_from_slice(payload);
    out
}

/// The directory this compiler build keeps its cache entries in.
fn entry_dir(base_dir: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    let id = format!("{:x}", Sha256::digest(cache_stamp()));
    cache_dir::entry_dir(base_dir, &id[..16])
}

/// Try to load a cached `TypedModule` for cache `key` from `.lin-cache/`.
/// Returns `None` if no cache entry exists, it is unreadable, or its version stamp is incompatible.
fn load_cache(key: &str, base_dir: &Path) -> Option<TypedModule> {
    let cache_path = entry_dir(base_dir).join(format!("{}.typed", key));
    let bytes = cache_dir::read(&cache_path)?;
    let payload = verify_stamp(&bytes)?;
    bincode::deserialize(payload).ok()
}

/// A process-wide monotonic counter used to make cache temp-file names unique PER WRITE — not just
/// per process. `lin test` compiles many files concurrently on rayon threads (all sharing this
/// pid), and files that share an import resolve to the SAME cache `key`; if two threads wrote to
/// `{key}.tmp.{pid}` at once they would clobber each other's in-flight temp before the rename.
/// Pid keeps distinct `lin` processes apart; this counter keeps concurrent writers within one
/// process apart. Each writer renames its OWN temp onto the final path — rename is atomic, so the
/// final cache file is always a complete, consistent image regardless of who wins the last rename
/// (the content is identical: same key == same bytes).
static CACHE_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Build a writer-unique temp path next to `final_path` for the write-to-temp-then-rename dance.
fn unique_tmp_path(cache_dir: &Path, key: &str, ext: &str) -> PathBuf {
    let seq = CACHE_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    cache_dir.join(format!("{}.{}.tmp.{}.{}", key, ext, std::process::id(), seq))
}

/// Save a `TypedModule` to `.lin-cache/` keyed by `key`.
/// Uses write-to-temp-then-rename for atomic, concurrent-safe cache writes.
fn save_cache(key: &str, module: &impl serde::Serialize, base_dir: &Path) {
    let cache_dir = entry_dir(base_dir);
    if !cache_dir::prepare(&cache_dir) {
        return;
    }
    let final_path = cache_dir.join(format!("{}.typed", key));
    let tmp_path = unique_tmp_path(&cache_dir, key, "typed");
    if let Ok(bytes) = bincode::serialize(module) {
        let stamped = with_stamp(&bytes);
        if std::fs::write(&tmp_path, &stamped).is_ok() {
            let _ = std::fs::rename(&tmp_path, &final_path);
        }
    }
    cache_dir::trim_after_write(&cache_dir, key);
}

/// Save the `ModuleSignature` for a module alongside its TypedModule cache.
/// Uses write-to-temp-then-rename for atomic, concurrent-safe cache writes.
fn save_signature(key: &str, sig: &ModuleSignature, base_dir: &Path) {
    let cache_dir = entry_dir(base_dir);
    if !cache_dir::prepare(&cache_dir) {
        return;
    }
    let final_path = cache_dir.join(format!("{}.sig", key));
    let tmp_path = unique_tmp_path(&cache_dir, key, "sig");
    if let Some(bytes) = sig.to_bytes() {
        let stamped = with_stamp(&bytes);
        if std::fs::write(&tmp_path, &stamped).is_ok() {
            let _ = std::fs::rename(&tmp_path, &final_path);
        }
    }
}

/// Load a cached `ModuleSignature` for cache `key`. Returns `None` if not found, unreadable, or
/// its version stamp is incompatible.
fn load_signature(key: &str, base_dir: &Path) -> Option<ModuleSignature> {
    let sig_path = entry_dir(base_dir).join(format!("{}.sig", key));
    let bytes = cache_dir::read(&sig_path)?;
    let payload = verify_stamp(&bytes)?;
    ModuleSignature::from_bytes(payload)
}

/// The members of an import cycle as cached under `key`, in one file so that they always come from
/// the same check.
fn load_scc_cache(key: &str, base_dir: &Path) -> Option<Vec<TypedModule>> {
    let cache_path = entry_dir(base_dir).join(format!("{}.typed", key));
    let bytes = cache_dir::read(&cache_path)?;
    bincode::deserialize(verify_stamp(&bytes)?).ok()
}

/// The module cache in `.lin-cache/`.
struct DiskStore;

impl ModuleStore for DiskStore {
    fn salt(&self) -> String {
        cache_key_salt()
    }
    fn load(&self, dir: &Path, key: &str) -> Option<Arc<CheckedModule>> {
        let typed = load_cache(key, dir)?;
        let signature = load_signature(key, dir);
        let missing = signature.is_none();
        let checked = CheckedModule::cached(typed, signature);
        if missing {
            save_signature(key, &checked.signature, dir);
        }
        Some(Arc::new(checked))
    }
    fn save(&self, dir: &Path, key: &str, module: &Arc<CheckedModule>) {
        save_cache(key, &module.typed, dir);
        save_signature(key, &module.signature, dir);
    }
    fn load_cycle(&self, dir: &Path, key: &str) -> Option<Vec<Arc<CheckedModule>>> {
        let members = load_scc_cache(key, dir)?;
        Some(members.into_iter().map(|typed| Arc::new(CheckedModule::cached(typed, None))).collect())
    }
    fn save_cycle(&self, dir: &Path, key: &str, modules: &[Arc<CheckedModule>]) {
        save_cache(key, &modules.iter().map(|m| &m.typed).collect::<Vec<_>>(), dir)
    }
}

/// Emit the SHADOW-MODE ownership report (Path-10/11 Leg 1) to stderr. Report-only: it never
/// changes compilation. Prints a one-line per-module summary (function/param convention split +
/// violation counts by kind) and the individual violations, so a corpus run can be grepped and
/// classified. Gated by the `LIN_OWNERSHIP_SHADOW` env var at the single call site.
fn emit_ownership_shadow_report(module: &lin_ir::LinModule, source: &str) {
    use lin_ir::ownership_verify::{shadow_summary, ViolationKind};
    let s = shadow_summary(module);
    let mut by_kind: std::collections::BTreeMap<&'static str, usize> = std::collections::BTreeMap::new();
    for v in &s.violations {
        *by_kind.entry(v.kind.label()).or_insert(0) += 1;
    }
    eprintln!(
        "[ownership-shadow] {src}: fns={fns} params={pt} (borrow={b} own={o} inout={io}) violations={nv} {bk:?}",
        src = source,
        fns = s.functions,
        pt = s.params_total,
        b = s.params_borrow,
        o = s.params_own,
        io = s.params_inout,
        nv = s.violations.len(),
        bk = by_kind,
    );
    for v in &s.violations {
        // Suppress the un-audited-intrinsic noise from the per-violation dump unless it is the only
        // kind present — those are a table-completeness checklist, summarized in the count line.
        if v.kind == ViolationKind::UnauditedIntrinsic {
            eprintln!("[ownership-shadow]   GAP unaudited-intrinsic {} (fn {})", v.detail, v.func);
            continue;
        }
        eprintln!(
            "[ownership-shadow]   {kind} fn={fn_} block={blk}: {detail}",
            kind = v.kind.label(),
            fn_ = v.func,
            blk = v.block,
            detail = v.detail,
        );
    }
}

/// Compute a relative path from `from` to `to`, both assumed absolute and normalized
/// (canonicalized) directories. Returns `Some(rel)` where joining `from/rel` reaches `to`, using
/// `..` segments to ascend to a common ancestor. Returns `Some("")` when `from == to`. Returns
/// `None` if no relative path can be expressed (e.g. different roots / mounts) — callers fall back
/// to an absolute path. This is a small pure-Rust helper (no `pathdiff` dependency) covering the
/// common case where the binary and the .so share an ancestor directory.
fn relative_path(from: &Path, to: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let from_comps: Vec<Component> = from.components().collect();
    let to_comps: Vec<Component> = to.components().collect();

    // Find the length of the shared prefix.
    let mut common = 0;
    while common < from_comps.len()
        && common < to_comps.len()
        && from_comps[common] == to_comps[common]
    {
        common += 1;
    }

    // If there is no shared component at all, the paths have no common base (different roots /
    // mounts); a relative path can't be expressed.
    if common == 0 {
        return None;
    }

    let mut rel = PathBuf::new();
    // Ascend out of `from` down to the common ancestor.
    for _ in common..from_comps.len() {
        rel.push("..");
    }
    // Descend into `to` from the common ancestor.
    for comp in &to_comps[common..] {
        rel.push(comp.as_os_str());
    }
    Some(rel)
}

/// Turn raw link-step diagnostics into a clean, jargon-free, user-facing message. The raw text
/// (from `cc`/`ld`/`collect2`) is full of paths and mangled symbols an end user can't act on, so
/// we classify the failure and emit something actionable. We never surface `ld`/`linker`/`collect2`
/// or `exited with status` wording in the top line.
fn classify_link_failure(raw: &str) -> String {
    // An undefined reference to an INTERNAL/mangled symbol (stdlib/runtime/compiler-generated)
    // means a component the compiler should have provided is missing — a compiler/stdlib bug, not
    // a user mistake. With the checker's "module has no export" error (Fix 1) this is now
    // unreachable from a user import typo, but keep the safety net.
    // GNU ld spells it "undefined reference to `sym'"; lld (the bundled toolchain, COMPILER.md § Bundled linker)
    // spells it "error: undefined symbol: sym" (or "undefined hidden/protected symbol: sym" for a
    // symbol with non-default visibility).
    let undefined_marker = [
        "undefined reference to",
        "undefined symbol: ",
        "undefined hidden symbol: ",
        "undefined protected symbol: ",
    ]
    .into_iter()
    .find(|m| raw.contains(m));
    if let Some(marker) = undefined_marker {
        // Pull the first referenced symbol for bug-reportability, if we can.
        let symbol = raw
            .split(marker)
            .nth(1)
            .and_then(|rest| {
                let rest = rest.trim_start();
                // Symbols are usually quoted (`ld` uses backticks/quotes); fall back to the first token.
                let trimmed = rest.trim_start_matches(['`', '\'', '"']);
                let end = trimmed
                    .find(['`', '\'', '"', '\n'])
                    .unwrap_or(trimmed.len());
                let sym = trimmed[..end].trim();
                if sym.is_empty() { None } else { Some(sym.to_string()) }
            });
        let internal = symbol.as_deref().map(|s| {
            s.contains("std_") || s.contains("lin_") || s.ends_with("__val") || s.ends_with("__fn")
        });
        if internal.unwrap_or(true) {
            let mut msg = String::from(
                "could not finish building your program: an internal component was missing. \
This is likely a compiler bug — please report it at https://github.com/linusnorton/Lin/issues",
            );
            if let Some(sym) = symbol {
                msg.push_str(&format!("\n(details: undefined symbol `{}`)", sym));
            }
            return msg;
        }
    }

    // A missing external/foreign library — name it if we can extract it cheaply.
    let missing_lib = raw
        .split("cannot find -l")
        .nth(1)
        .map(|rest| {
            let end = rest
                .find(|c: char| c.is_whitespace())
                .unwrap_or(rest.len());
            rest[..end].to_string()
        })
        .or_else(|| {
            raw.split("library not found for -l").nth(1).map(|rest| {
                let end = rest
                    .find(|c: char| c.is_whitespace())
                    .unwrap_or(rest.len());
                rest[..end].to_string()
            })
        });
    if let Some(lib) = missing_lib {
        if !lib.is_empty() {
            return format!(
                "could not build your program: a required external library could not be found \
(missing library: {})",
                lib
            );
        }
    }

    // Anything else: we could not attribute the failure to a specific cause. Emit a clean,
    // jargon-free top line WITHOUT asserting a cause we don't actually know (e.g. claiming a
    // missing library when the real problem is something else), and keep the raw diagnostic on a
    // quiet `details:` line so a bug report still carries the underlying linker output.
    let mut msg = String::from(
        "could not build your program: the final build step failed for an unrecognised reason",
    );
    let detail = raw.trim();
    if !detail.is_empty() {
        let snippet = select_link_detail_lines(detail);
        if !snippet.is_empty() {
            msg.push_str(&format!("\n(details: {})", snippet.join(" | ")));
        }
    }
    msg
}

/// Pick the most useful non-empty lines from raw linker output for the `(details: …)` suffix.
///
/// The naive "first N non-empty lines" approach is wrong on macOS, where the linker output often
/// opens with a run of benign `ld: warning:` lines (e.g. "object file … was built for newer
/// 'macOS' version") — taking the first few keeps only warnings and truncates away the actual
/// error. So we prioritise lines that look like real errors and demote pure warning lines,
/// falling back to warnings only when there is genuinely nothing else.
fn select_link_detail_lines(detail: &str) -> Vec<&str> {
    // A pure warning line carries no failure cause; demote it.
    fn is_warning(line: &str) -> bool {
        let l = line.trim();
        l.starts_with("ld: warning:") || l.starts_with("warning:")
    }
    // Lines that positively look like the failure we want to surface.
    fn looks_like_error(line: &str) -> bool {
        let lower = line.to_ascii_lowercase();
        lower.contains("error")
            || lower.contains("fatal")
            || lower.contains("undefined")
            || lower.contains("duplicate symbol")
            || lower.contains("cannot find")
            // An `ld:`-prefixed line that isn't a warning is almost always the real diagnostic.
            || (lower.trim_start().starts_with("ld:") && !is_warning(line))
    }

    // An indented line is a CONTINUATION of the diagnostic above it. macOS ld prints the actual
    // missing symbol on indented lines UNDER the "Undefined symbols for architecture …:" header
    // (`  "_lin_foo", referenced from:` / `      _bar in baz.o`), and those lines match none of the
    // `looks_like_error` keywords. Capturing them is the whole point — the header alone doesn't name
    // the symbol. We only treat an indented line as a continuation when it FOLLOWS a kept error line
    // (so stray indented noise elsewhere isn't pulled in).
    fn is_continuation(line: &str) -> bool {
        line.starts_with(' ') || line.starts_with('\t')
    }

    const MAX_LINES: usize = 8;
    let lines = || detail.lines().filter(|l| !l.trim().is_empty());

    // First choice: error lines, each WITH the indented continuation lines beneath it (the symbol
    // names). Walk in order so a header and its symbol list stay together and in sequence.
    let mut errors: Vec<&str> = Vec::new();
    let mut keeping = false;
    for line in lines() {
        if looks_like_error(line) {
            keeping = true;
            errors.push(line);
        } else if keeping && is_continuation(line) {
            errors.push(line);
        } else {
            keeping = false;
        }
        if errors.len() >= MAX_LINES {
            break;
        }
    }
    if !errors.is_empty() {
        return errors;
    }

    // Otherwise: any non-warning lines (still better than warnings).
    let non_warnings: Vec<&str> = lines().filter(|l| !is_warning(l)).take(MAX_LINES).collect();
    if !non_warnings.is_empty() {
        return non_warnings;
    }

    // Last resort: nothing but warnings — surface them so a bug report still carries something.
    lines().take(MAX_LINES).collect()
}

/// `LIN_SANITIZE=address` builds the program with AddressSanitizer instrumenting the GENERATED code
/// (every defined function gets `sanitize_address`, the `asan` pass runs, and the link uses clang
/// with `-fsanitize=address`). Pair with an ASan-instrumented, mimalloc-free runtime archive
/// (`scripts/build-asan-runtime.sh`) so heap use-after-frees are visible to ASan's allocator.
fn sanitize_address_enabled() -> bool {
    matches!(std::env::var("LIN_SANITIZE").as_deref(), Ok("address"))
}

/// Name the source file of each note `d` carries about an imported module; a note about a module
/// without one (the stdlib's) is dropped.
fn locate_related(mut d: lin_common::Diagnostic, sources: &HashMap<String, (String, String)>) -> lin_common::Diagnostic {
    d.related.retain_mut(|note| match sources.get(&note.file) {
        Some((path, source)) => {
            note.file = path.clone();
            note.source = source.clone();
            true
        }
        None => false,
    });
    d
}

/// Resolve an `import foreign` path declared in a file under `decl_dir`. A relative path is taken
/// relative to the declaring file when it exists there; otherwise it is left as written
/// (relative to the working directory) so programs that name libraries from the repo root keep linking.
fn resolve_foreign_path(decl_dir: &Path, path: &str) -> String {
    let p = Path::new(path);
    if p.is_absolute() {
        return path.to_string();
    }
    let beside = decl_dir.join(p);
    if beside.exists() {
        beside.to_string_lossy().into_owned()
    } else {
        path.to_string()
    }
}

fn link(obj_paths: &[PathBuf], output_path: &Path, foreign_libs: &[String], coverage: bool, pgo: &PgoMode, debug: bool, shared_runtime: bool) -> Result<(), CompileError> {
    let pgo_gen = matches!(pgo, PgoMode::Generate);

    // Pick the link path (COMPILER.md § Bundled linker): the embedded lld + bundled static-musl sysroot when installed
    // next to `lin` (Linux only), otherwise the system `cc`. Some builds always need the system
    // toolchain: coverage/PGO instrumentation (clang's profile runtime), user `import foreign`
    // libraries (a fully static musl binary can't link glibc shared libraries / host archives),
    // and an explicit `LIN_RUNTIME_LIB` (it names a host runtime archive for the `cc` path).
    let sanitize = sanitize_address_enabled();
    let system_reason: Option<&str> = if sanitize {
        Some("LIN_SANITIZE=address needs clang's ASan runtime")
    } else if coverage || pgo_gen {
        Some("coverage/profiling instrumentation needs clang")
    } else if !foreign_libs.is_empty() {
        Some("it links `import foreign` libraries")
    } else if std::env::var_os("LIN_RUNTIME_LIB").map_or(false, |v| !v.is_empty()) {
        Some("LIN_RUNTIME_LIB selects a runtime archive for the system linker")
    } else {
        None
    };
    let pref = toolchain::linker_pref_from_env().map_err(CompileError::Link)?;
    let status = if pref == toolchain::LinkerPref::System {
        toolchain::ToolchainStatus::NotInstalled
    } else {
        toolchain::find_bundled_toolchain()
    };
    let choice = toolchain::choose_linker(pref, cfg!(target_os = "linux"), system_reason, status)
        .map_err(CompileError::Link)?;
    let bundled_problem = match choice {
        toolchain::LinkerChoice::Bundled(tc) => return link_bundled(&tc, obj_paths, output_path, shared_runtime),
        toolchain::LinkerChoice::System { bundled_problem } => bundled_problem,
    };
    if let Some(problem) = &bundled_problem {
        eprintln!("warning: {}; linking with the system C compiler instead", problem);
    }

    // Find the lin-runtime static library.
    let runtime_lib = match find_runtime_lib()? {
        Some(plain) if shared_runtime => Some(shared_runtime_lib(&plain)?),
        other => other,
    };

    // The default link driver is the system `cc` (typically gcc). For coverage or PGO-GEN we
    // instead drive the link through clang, because the LLVM profile runtime
    // (`libclang_rt.profile`) and the `-fprofile-instr-generate` flag that pulls it in are
    // clang's — gcc doesn't understand them. clang locates the correct host-arch runtime itself.
    let driver = if coverage || pgo_gen || sanitize { coverage_link_driver() } else { "cc".to_string() };

    let mut cmd = Command::new(&driver);
    cmd.args(obj_paths)
        .arg("-o")
        .arg(output_path);

    if let Some(lib) = &runtime_lib {
        cmd.arg(lib);
    } else {
        eprintln!("Warning: lin-runtime library not found, linking may fail");
    }

    // Add foreign library paths. For shared libraries we also emit an rpath so the produced
    // binary can locate the vendored .so at RUNTIME without it being on the system path
    // (LD_LIBRARY_PATH / ldconfig). rpath dirs are deduped so each distinct rpath string is added
    // once.
    //
    // We prefer a loader-relative rpath so the produced binary + its vendored shared library are
    // RELOCATABLE: copy both together (preserving their relative layout) anywhere and the binary
    // still resolves the library, because the rpath token is expanded by the dynamic loader to the
    // directory the binary lives in at launch.
    //
    // The token is PLATFORM-SPECIFIC:
    //   * Linux/ELF: `$ORIGIN` — the relative-path math below produces e.g. `$ORIGIN/../libs`.
    //   * macOS/Mach-O: `@loader_path` — `$ORIGIN` is meaningless to dyld. (`@executable_path` is
    //     the sibling token; `@loader_path` is correct for the main executable too and is what we
    //     emit.)
    // We pick the token via `cfg!(target_os = "macos")`. This is HOST cfg, which is correct because
    // `lin` compiles for its own host (host == target). A cross-compiling Lin would need target-
    // aware selection; Lin does not cross-compile today. Using the runtime `cfg!(...)` (not
    // `#[cfg]`) keeps BOTH arms type-checked on every host.
    //
    // The token must reach the dynamic loader LITERALLY (the loader, not the linker or shell, does
    // the expansion). The link command runs via std::process::Command — not a shell — so the token
    // in `-Wl,-rpath,<token>/...` is passed as a literal argv element and is NOT shell-expanded.
    // `readelf -d` (Linux) / `otool -l` (macOS) on the output confirms the literal token survives.
    //
    // macOS install_name subtlety (handled by `macos_fixup_dylib_rpaths` after a successful link):
    // an executable's load command for a dylib records the DYLIB'S OWN install_name (LC_ID_DYLIB),
    // NOT the path we linked against. If that install_name is absolute or a bare leaf, dyld uses it
    // and NEVER consults the rpath. For the rpath to matter, the executable's reference must be
    // `@rpath/<leaf>`. A dylib we build ourselves can set `-install_name @rpath/<leaf>`; for a
    // vendored dylib we did not build we post-link rewrite the load command with
    // `install_name_tool -change <recorded> @rpath/<leaf> <exe>` (best-effort).
    let rpath_token = if cfg!(target_os = "macos") { "@loader_path" } else { "$ORIGIN" };
    let mut rpath_specs: Vec<String> = Vec::new();
    let out_dir = output_path.parent().unwrap_or(Path::new("."));
    for lib in foreign_libs {
        let lib_path = Path::new(lib);
        if lib.ends_with(".a") || lib.ends_with(".o") {
            cmd.arg(lib_path);
        } else if lib.ends_with(".so") || lib.ends_with(".dylib") {
            let parent = lib_path.parent().unwrap_or(Path::new("."));
            let stem = lib_path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(lib);
            let lib_name = stem.strip_prefix("lib").unwrap_or(stem);
            cmd.arg(format!("-L{}", parent.display()))
               .arg(format!("-l{}", lib_name));

            // Compute a loader-relative rpath from the output binary's directory to the library's
            // directory. If a clean relative path can't be derived (e.g. the two live on different
            // mounts with no common base, or canonicalization fails), fall back to an ABSOLUTE
            // canonicalized rpath — robust, just not relocatable. dyld accepts a plain absolute
            // rpath too, so the fallback is identical on both OSes.
            let abs_out_dir = out_dir.canonicalize().unwrap_or_else(|_| out_dir.to_path_buf());
            let abs_parent = parent.canonicalize().unwrap_or_else(|_| parent.to_path_buf());
            let rpath = match relative_path(&abs_out_dir, &abs_parent) {
                Some(rel) if rel.as_os_str().is_empty() => rpath_token.to_string(),
                Some(rel) => format!("{}/{}", rpath_token, rel.display()),
                None => abs_parent.display().to_string(),
            };
            if !rpath_specs.contains(&rpath) {
                rpath_specs.push(rpath.clone());
                cmd.arg(format!("-Wl,-rpath,{}", rpath));
            }
        } else {
            cmd.arg(lib_path);
        }
    }

    // Link the LLVM profile runtime when coverage or PGO instrumentation is enabled. Rather than
    // hardcoding the absolute path to `libclang_rt.profile-<arch>.a` (which bakes in the LLVM
    // patch version, host arch, and install prefix), let the `cc` driver locate and link the
    // correct runtime for this host via `-fprofile-instr-generate`. clang resolves the right
    // libclang_rt.profile itself, including its required deps (pthread/dl/rt on Linux). This is
    // portable across LLVM minor versions, architectures, and distros.
    if coverage || pgo_gen {
        cmd.arg("-fprofile-instr-generate");
    }

    if sanitize {
        cmd.arg("-fsanitize=address");
    }

    // Link system libraries needed by lin-runtime (libc via cc, libm for math).
    cmd.arg("-lm");

    // macOS: lin-runtime statically embeds the `sysinfo` crate (std/process `memInfo`/`loadAverage`/
    // `uptime`/…), which on macOS reaches Apple's CoreFoundation (via `objc2-core-foundation`) and
    // IOKit. Those framework link directives live in sysinfo's build script and only fire when cargo
    // links the final artifact — but we link the user's binary ourselves with `cc` against
    // `liblin_runtime.a`, so they're lost and the CF/IOKit symbols come up undefined. The failure was
    // INTERMITTENT only because `-dead_strip` drops the sysinfo objects when the program never reaches
    // them; a program that does (e.g. calls `memInfo`) fails the link. Pass the frameworks explicitly.
    // No-op on every other OS (the cfg is the host linker target — `lin` always links for its host).
    if cfg!(target_os = "macos") {
        cmd.arg("-framework").arg("CoreFoundation");
        cmd.arg("-framework").arg("IOKit");
    }

    // DWARF (--debug): pass `-g` so the link driver preserves the object's debug sections in the
    // output binary (cc/clang default behaviour, but make it explicit). On Linux lldb then reads the
    // `.debug_*` sections straight from the linked binary. `--gc-sections` (below) keeps the debug
    // info of every section that survives, so it does not conflict.
    if debug {
        cmd.arg("-g");
    }

    // Garbage-collect unreferenced sections at link time. `lin-runtime.a` is a single static
    // archive carrying the WHOLE runtime (every intrinsic, every flat-array variant, all the
    // refcount/string/object machinery) plus, in dev builds, ~260MB of DWARF debug info across
    // ~1000 codegen-unit objects. A given Lin program references only a fraction of those symbols,
    // but the linker pulls in and emits every object that satisfies any reference and drags its
    // debug info along — so the cold link of a trivial program is ~5s, dominated entirely by the
    // archive, not the program. `--gc-sections` lets the linker drop sections (functions/data, and
    // their attached debug sections) that are transitively unreachable from the entry point. rustc
    // emits per-function/-data sections by default, so this is effective without recompiling the
    // runtime. Measured: cold link 5.2s -> 1.8s on a minimal program; whole-program reachability is
    // unchanged, so it never removes a symbol the program actually uses. We deliberately do NOT
    // strip debug info (e.g. via a `debug=false` profile): the ASan UAF-hunting workflow relies on
    // runtime symbolization, and `--gc-sections` keeps the debug info for sections that survive.
    // The flag is linker-specific: GNU ld / lld (Linux) take `--gc-sections`; Apple ld64 (macOS)
    // spells the same dead-code elimination `-dead_strip`. Pick via host cfg — `lin` always links
    // for its own host, so host cfg is the target linker.
    let dead_strip = if cfg!(target_os = "macos") { "-Wl,-dead_strip" } else { "-Wl,--gc-sections" };
    cmd.arg(dead_strip);

    // Capture stderr/stdout so a build-step failure can be CLASSIFIED into a clean, jargon-free,
    // user-facing message by `classify_link_failure` (no `ld`/`collect2`/`linker` wording leaks to
    // the user). A successful link normally writes nothing, so capturing doesn't change observable
    // behaviour on success.
    // lld links much faster than GNU ld. When it fails the command is run again as it was, so
    // whatever links without lld still does and a failure is reported by the system linker.
    if pref == toolchain::LinkerPref::Auto && !sanitize {
        if let Some(lld) = toolchain::find_system_lld() {
            let mut with_lld = toolchain::link_with_lld(&cmd, &lld);
            log_link_command(&with_lld);
            if let Ok(output) = with_lld.output() {
                log_link_output(&output);
                if output.status.success() {
                    return Ok(());
                }
            }
        }
    }

    log_link_command(&cmd);
    let output = cmd.output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CompileError::Link(toolchain::missing_system_toolchain_message(
                &driver,
                system_reason,
                bundled_problem.as_deref(),
            ))
        } else {
            CompileError::Link(format!(
                "could not build your program: the build toolchain could not be run ({})",
                e
            ))
        }
    })?;

    log_link_output(&output);
    if !output.status.success() {
        return Err(CompileError::Link(classify_link_failure(&link_failure_text(&output))));
    }

    // macOS-only, best-effort: rewrite the executable's load commands for each vendored dylib to
    // `@rpath/<leaf>` so the `@loader_path` rpath emitted above is actually consulted by dyld.
    // No-op on Linux (the `cfg!` guard inside is a runtime false there, but BOTH arms compile).
    macos_fixup_dylib_rpaths(output_path, foreign_libs);

    Ok(())
}

/// Link through the bundled lld + static-musl toolchain (COMPILER.md § Bundled linker). Produces a fully static
/// executable; needs no system C compiler. The runtime archive is the toolchain's own musl build
/// (`<toolchain>/sysroot/liblin_runtime.a`) — `LIN_RUNTIME_LIB` / `find_runtime_lib()` locate the
/// HOST (glibc) runtime for the system-`cc` path and are deliberately not consulted here.
fn link_bundled(tc: &toolchain::BundledToolchain, obj_paths: &[PathBuf], output_path: &Path, shared_runtime: bool) -> Result<(), CompileError> {
    let mut cmd = tc.link_command(obj_paths, output_path, shared_runtime);
    log_link_command(&cmd);
    let output = cmd.output().map_err(|e| {
        CompileError::Link(format!(
            "could not build your program: Lin's built-in linker ({}) could not be run ({}). \
Reinstall Lin, or set LIN_LINKER=system to use an installed gcc/clang instead",
            tc.lin_exe.display(),
            e
        ))
    })?;
    log_link_output(&output);
    if !output.status.success() {
        return Err(CompileError::Link(classify_link_failure(&link_failure_text(&output))));
    }
    Ok(())
}

/// `LIN_LINK_VERBOSE=1`: print the exact link command (and, via `log_link_output`, the linker's
/// raw status/stdout/stderr) to stderr. The user-facing failure message is deliberately
/// jargon-free (`classify_link_failure`), so this is the escape hatch for diagnosing link problems.
fn link_verbose() -> bool {
    std::env::var_os("LIN_LINK_VERBOSE").map_or(false, |v| !v.is_empty() && v != "0")
}

fn log_link_command(cmd: &Command) {
    if !link_verbose() {
        return;
    }
    let envs: Vec<String> = cmd
        .get_envs()
        .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.map(|v| v.to_string_lossy().into_owned()).unwrap_or_default()))
        .collect();
    let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    eprintln!(
        "[lin link] {}{} {}",
        if envs.is_empty() { String::new() } else { format!("{} ", envs.join(" ")) },
        cmd.get_program().to_string_lossy(),
        args.join(" ")
    );
}

fn log_link_output(output: &std::process::Output) {
    if !link_verbose() {
        return;
    }
    eprintln!("[lin link] status: {}", output.status);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stdout.trim().is_empty() {
        eprintln!("[lin link] stdout:\n{}", stdout.trim_end());
    }
    if !stderr.trim().is_empty() {
        eprintln!("[lin link] stderr:\n{}", stderr.trim_end());
    }
}

/// The text `classify_link_failure` sees: the linker's stderr + stdout, or — when it printed
/// nothing (e.g. it was killed by a signal) — its exit status, so the `(details: …)` line is never
/// empty.
fn link_failure_text(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let combined = format!("{}\n{}", stderr, stdout);
    if combined.trim().is_empty() {
        format!("linker exited without output ({})", output.status)
    } else {
        combined
    }
}

/// macOS post-link fixup (best-effort, no-op on every other OS).
///
/// dyld resolves a dependent dylib by the path RECORDED in the executable's load command — which is
/// the dylib's own install_name (LC_ID_DYLIB), not the path we linked against. If that recorded
/// path is absolute or a bare leaf, the `@loader_path` rpath we baked in is never consulted. For a
/// dylib WE built we can set `-install_name @rpath/<leaf>` at build time; for a VENDORED dylib we
/// did not build, we rewrite the executable's reference to `@rpath/<leaf>` here, so the rpath is
/// used.
///
/// Mechanism: parse `otool -L <exe>` (each dependency line is whitespace-indented
/// `<path> (compatibility version ..., current version ...)`), find the recorded path whose leaf
/// filename matches the vendored dylib's leaf (allowing a soname-versioned variant such as
/// `libfoo.1.dylib`), and if it is not already `@rpath/<leaf>` run
/// `install_name_tool -change <recorded> @rpath/<leaf> <exe>`.
///
/// This is BEST-EFFORT: if `otool` / `install_name_tool` are missing or fail (e.g. a self-built
/// dylib that already records `@rpath/...`, so there is nothing to change), we warn and continue —
/// the link itself is NOT failed. The whole body is guarded by `cfg!(target_os = "macos")` so it
/// compiles on Linux (both arms are type-checked) but does nothing at runtime there.
fn macos_fixup_dylib_rpaths(output_path: &Path, foreign_libs: &[String]) {
    if !cfg!(target_os = "macos") {
        return;
    }

    // Collect the leaf filenames of the vendored dylibs we linked.
    let dylib_leaves: Vec<String> = foreign_libs
        .iter()
        .filter(|lib| lib.ends_with(".dylib"))
        .filter_map(|lib| {
            Path::new(lib)
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
        })
        .collect();
    if dylib_leaves.is_empty() {
        return;
    }

    // Read the executable's recorded dependency paths via `otool -L`.
    let otool_out = match Command::new("otool")
        .args(["-L", &output_path.display().to_string()])
        .output()
    {
        Ok(o) if o.status.success() => o,
        Ok(_) | Err(_) => {
            eprintln!(
                "Warning: macOS rpath fixup skipped — `otool -L` unavailable or failed; the \
                 vendored dylib may not be found at runtime unless it records an @rpath \
                 install_name"
            );
            return;
        }
    };
    let stdout = String::from_utf8_lossy(&otool_out.stdout);

    // Each dependency line looks like:
    //   \t/abs/or/relative/path/libfoo.1.dylib (compatibility version 1.0.0, current version 1.0.0)
    // The first whitespace-indented token up to " (" is the recorded path.
    for line in stdout.lines() {
        if !line.starts_with(char::is_whitespace) {
            // The first line is the binary's own name (not indented); skip non-dependency lines.
            continue;
        }
        let trimmed = line.trim();
        // Strip the trailing " (compatibility ...)" annotation to isolate the path.
        let recorded = match trimmed.split(" (").next() {
            Some(p) if !p.is_empty() => p,
            _ => continue,
        };
        let recorded_leaf = Path::new(recorded)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");

        // Match this recorded entry to one of our vendored dylibs by leaf filename. Accept an
        // exact match (libfoo.dylib) or a soname-versioned variant (libfoo.1.dylib) for the same
        // base stem (the part before the first '.').
        let matched_leaf = dylib_leaves.iter().find(|leaf| {
            recorded_leaf == leaf.as_str() || dylib_leaf_matches(recorded_leaf, leaf)
        });
        let leaf = match matched_leaf {
            Some(l) => l,
            None => continue,
        };

        let desired = format!("@rpath/{}", leaf);
        if recorded == desired {
            continue; // Already @rpath/<leaf> (e.g. a self-built dylib) — nothing to do.
        }

        let status = Command::new("install_name_tool")
            .args(["-change", recorded, &desired, &output_path.display().to_string()])
            .status();
        match status {
            Ok(s) if s.success() => {}
            _ => {
                eprintln!(
                    "Warning: macOS rpath fixup — `install_name_tool -change {} {}` failed; the \
                     vendored dylib may not be found via the @loader_path rpath at runtime",
                    recorded, desired
                );
            }
        }
    }
}

/// True if `recorded_leaf` is a soname-versioned variant of vendored dylib leaf `leaf` — i.e. they
/// share the same base stem (the substring before the first `.`) and both end in `.dylib`. This
/// matches e.g. recorded `libfoo.1.dylib` against vendored `libfoo.dylib`. The exact-equality case
/// is handled by the caller; this only covers the versioned variant.
fn dylib_leaf_matches(recorded_leaf: &str, leaf: &str) -> bool {
    if !recorded_leaf.ends_with(".dylib") || !leaf.ends_with(".dylib") {
        return false;
    }
    let base = |s: &str| s.split('.').next().unwrap_or(s).to_string();
    base(recorded_leaf) == base(leaf)
}

/// Pick the clang driver to use for coverage links. Prefers the LLVM-22-matched `clang-22`
/// (matching the codegen toolchain), falling back to the unversioned `clang`, then bare `clang`
/// even if not yet probed (the link step surfaces a clear error if it's truly absent). Using
/// clang lets `-fprofile-instr-generate` resolve the host-correct `libclang_rt.profile` with no
/// hardcoded path.
fn coverage_link_driver() -> String {
    for candidate in ["clang-22", "clang"] {
        if Command::new(candidate)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            return candidate.to_string();
        }
    }
    // Last resort: let the link attempt produce a clear "clang not found" error.
    "clang".to_string()
}

/// Relative location of the ASan-instrumented runtime built by `scripts/build-asan-runtime.sh`.
const ASAN_RUNTIME_REL: &str =
    "target/asan-runtime/x86_64-unknown-linux-gnu/debug/liblin_runtime.a";

/// Locate the ASan runtime for `LIN_SANITIZE=address`, or fail naming every path tried. Never falls
/// back to the uninstrumented archive: that would silently link mimalloc and hide use-after-frees.
fn find_asan_runtime_lib() -> Result<PathBuf, CompileError> {
    let mut tried: Vec<PathBuf> = Vec::new();
    // Explicit override. If set it must exist (a typo must not silently pick another archive).
    if let Ok(p) = std::env::var("LIN_ASAN_RUNTIME_LIB") {
        let path = PathBuf::from(&p);
        if path.exists() {
            return Ok(path);
        }
        return Err(CompileError::Link(format!(
            "LIN_SANITIZE=address: LIN_ASAN_RUNTIME_LIB={} does not exist. Build the ASan runtime with scripts/build-asan-runtime.sh",
            p
        )));
    }
    let mut bases = vec![PathBuf::from(".")];
    // Relative to the running executable: <repo>/target/<profile>/lin -> <repo>.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(root) = exe
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
        {
            bases.push(root.to_path_buf());
        }
    }
    if let Ok(m) = std::env::var("CARGO_MANIFEST_DIR") {
        let m = PathBuf::from(m);
        bases.push(m.clone());
        if let Some(p) = m.parent() {
            bases.push(p.to_path_buf());
        }
        if let Some(p) = m.parent().and_then(|p| p.parent()) {
            bases.push(p.to_path_buf());
        }
    }
    for b in bases {
        let p = b.join(ASAN_RUNTIME_REL);
        if p.exists() {
            return Ok(p);
        }
        tried.push(p);
    }
    let list = tried
        .iter()
        .map(|p| format!("  {}", p.display()))
        .collect::<Vec<_>>()
        .join("\n");
    Err(CompileError::Link(format!(
        "LIN_SANITIZE=address needs the ASan-instrumented runtime, but it was not found. Tried:\n{}\n\
Run scripts/build-asan-runtime.sh from the Lin repo (or set LIN_ASAN_RUNTIME_LIB to its liblin_runtime.a)",
        list
    )))
}

/// The runtime flavour with atomic shared refcounts (`lin-runtime-shared`), for a program that spawns
/// threads: `LIN_RUNTIME_LIB_SHARED` if set (it must exist), else `liblin_runtime_shared.a` next to the
/// plain archive that was selected. Never falls back to the plain archive: its refcounts are not
/// atomic, so a threaded program linked against it can corrupt a value shared through a module global.
fn shared_runtime_lib(plain: &Path) -> Result<PathBuf, CompileError> {
    if let Ok(p) = std::env::var("LIN_RUNTIME_LIB_SHARED") {
        let path = PathBuf::from(&p);
        if path.exists() {
            return Ok(path);
        }
        return Err(CompileError::Link(format!("LIN_RUNTIME_LIB_SHARED={} does not exist", p)));
    }
    let sibling = plain.with_file_name("liblin_runtime_shared.a");
    if sibling.exists() {
        // The two archives come from one build (`cargo build -p lin-runtime -p lin-runtime-shared`). A
        // shared archive much older than the plain one beside it was not rebuilt with it.
        let canonical = plain.with_file_name("liblin_runtime.a");
        let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        if let (Some(p), Some(s)) = (mtime(&canonical), mtime(&sibling)) {
            if shared_archive_is_stale(p, s) {
                return Err(CompileError::Link(format!(
                    "{} is older than {}: the shared-refcount runtime was not rebuilt with it. \
Run `cargo build -p lin-runtime -p lin-runtime-shared`",
                    sibling.display(),
                    canonical.display()
                )));
            }
        }
        return Ok(sibling);
    }
    Err(CompileError::Link(format!(
        "this program runs code on other threads and needs the shared-refcount runtime, but {} was not found. \
Build it with `cargo build -p lin-runtime-shared` (or set LIN_RUNTIME_LIB_SHARED)",
        sibling.display()
    )))
}

/// How much older than the plain archive the shared one may be before it counts as stale: both are
/// written by one cargo invocation, whose two crates finish at different times.
const SHARED_ARCHIVE_SLACK: std::time::Duration = std::time::Duration::from_secs(600);

fn shared_archive_is_stale(plain: std::time::SystemTime, shared: std::time::SystemTime) -> bool {
    plain.duration_since(shared).map_or(false, |lag| lag > SHARED_ARCHIVE_SLACK)
}

/// Every file outside the sources and `lin` itself that a link may read, for the build cache's key.
fn link_inputs() -> Option<Vec<PathBuf>> {
    let mut files = Vec::new();
    if let Some(plain) = find_runtime_lib().ok()? {
        files.push(plain.with_file_name("liblin_runtime_shared.a"));
        files.push(plain);
    }
    files.extend(std::env::var_os("LIN_RUNTIME_LIB_SHARED").map(PathBuf::from));
    if let toolchain::ToolchainStatus::Found(tc) = toolchain::find_bundled_toolchain() {
        files.push(tc.root.join("STAMP"));
        files.extend(toolchain::REQUIRED_SYSROOT_FILES.iter().map(|name| tc.sysroot_file(name)));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for tool in ["cc", "clang", "ld", "ld.lld"] {
        files.extend(std::env::split_paths(&path).map(|dir| dir.join(tool)).find(|p| p.is_file()));
    }
    files.extend(toolchain::find_system_lld());
    Some(files)
}

fn find_runtime_lib() -> Result<Option<PathBuf>, CompileError> {
    // 0a. LIN_SANITIZE=address: an explicit LIN_RUNTIME_LIB still wins (deliberate choice, e.g. the
    //     leak-count runtime); if it is set but missing that is an error. Otherwise the ASan runtime
    //     is required: its absence is an error, never a silent fall-through to the uninstrumented
    //     archive.
    if sanitize_address_enabled() {
        if let Ok(p) = std::env::var("LIN_RUNTIME_LIB") {
            let path = PathBuf::from(&p);
            if path.exists() {
                return Ok(Some(path));
            }
            return Err(CompileError::Link(format!(
                "LIN_SANITIZE=address: LIN_RUNTIME_LIB={} does not exist",
                p
            )));
        }
        return find_asan_runtime_lib().map(Some);
    }
    Ok(find_runtime_lib_default())
}

fn find_runtime_lib_default() -> Option<PathBuf> {
    // 0. Explicit override via LIN_RUNTIME_LIB. The integration-test harness sets this to a
    //    debug-stripped COPY of liblin_runtime.a: the suite links hundreds of tiny programs and
    //    each link is dominated by pulling the ~250MB DWARF-laden archive through the linker, so a
    //    stripped (~95MB) copy roughly halves total suite wall-clock. The canonical archive is left
    //    untouched, so local ASan/UAF-hunting (which relies on runtime symbolization) is unaffected.
    if let Ok(p) = std::env::var("LIN_RUNTIME_LIB") {
        let path = PathBuf::from(p);
        if path.exists() {
            return Some(path);
        }
    }

    // 1. Next to the running executable (installed / bundled binary).
    if let Ok(exe) = std::env::current_exe() {
        let dir = exe.parent()?;
        let p = dir.join("liblin_runtime.a");
        if p.exists() {
            return Some(p);
        }
    }

    // 2. Standard cargo target directories (dev / workspace build).
    let candidates = [
        "target/debug/liblin_runtime.a",
        "target/release/liblin_runtime.a",
        "../target/debug/liblin_runtime.a",
        "../target/release/liblin_runtime.a",
    ];

    for candidate in &candidates {
        let path = Path::new(candidate);
        if path.exists() {
            return Some(path.to_path_buf());
        }
    }

    // 3. CARGO_MANIFEST_DIR-relative paths (works in tests).
    if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
        let base = Path::new(&manifest);
        for candidate in &candidates {
            let path = base.join(candidate);
            if path.exists() {
                return Some(path);
            }
            if let Some(parent) = base.parent() {
                let path = parent.join(candidate);
                if path.exists() {
                    return Some(path);
                }
            }
        }
    }

    None
}

/// Find the runtime bitcode file produced by building lin-runtime with
/// `RUSTFLAGS="--emit=llvm-bc -C codegen-units=1"`. The `.bc` file lands in
/// `target/{profile}/deps/lin_runtime-<hash>.bc`. We glob for any file whose
/// name starts with `lin_runtime` and ends with `.bc` in the standard deps dirs.
/// Whether `file` is rustc bitcode of the runtime flavour wanted: `lin_runtime-<hash>…` for the plain
/// runtime, `lin_runtime_shared-<hash>…` for the shared-refcount one (a bare `lin_runtime` prefix would
/// also match the other crate).
fn runtime_bc_matches(file: &str, shared: bool) -> bool {
    let stem = if shared { "lin_runtime_shared-" } else { "lin_runtime-" };
    file.starts_with(stem) && file.ends_with(".bc")
}

fn find_runtime_bc(shared: bool) -> Option<PathBuf> {
    // Explicit override takes priority.
    if let Ok(p) = std::env::var("LIN_RUNTIME_BC") {
        let path = PathBuf::from(p);
        if path.exists() {
            return Some(path);
        }
    }

    let deps_dirs = [
        "target/debug/deps",
        "target/release/deps",
        "../target/debug/deps",
        "../target/release/deps",
    ];

    let search_dirs: Vec<PathBuf> = {
        let mut dirs: Vec<PathBuf> = deps_dirs.iter().map(PathBuf::from).collect();
        if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
            let base = Path::new(&manifest);
            for d in &deps_dirs {
                dirs.push(base.join(d));
                if let Some(parent) = base.parent() {
                    dirs.push(parent.join(d));
                }
            }
        }
        dirs
    };

    for dir in &search_dirs {
        if let Ok(entries) = std::fs::read_dir(dir) {
            let mut bc_file: Option<PathBuf> = None;
            let mut bc_mtime = std::time::SystemTime::UNIX_EPOCH;
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if runtime_bc_matches(&name_str, shared) {
                    // Pick the most-recently-modified .bc if multiple exist (stale CGU artefacts).
                    if let Ok(meta) = entry.metadata() {
                        if let Ok(mt) = meta.modified() {
                            if mt >= bc_mtime {
                                bc_mtime = mt;
                                bc_file = Some(entry.path());
                            }
                        }
                    }
                }
            }
            if let Some(p) = bc_file {
                return Some(p);
            }
        }
    }

    None
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn cache_entry_from_different_compiler_fingerprint_is_ignored() {
        let payload = b"payload";
        let mine = with_stamp(payload);
        assert_eq!(verify_stamp(&mine), Some(&payload[..]));
        let mut foreign = cache_stamp_for("0000000000000000");
        foreign.extend_from_slice(payload);
        assert!(verify_stamp(&foreign).is_none(), "foreign-fingerprint cache must be a miss");
    }
}

#[cfg(test)]
mod link_error_tests {

    use super::*;

    #[test]
    fn details_prefer_real_error_over_leading_warnings() {
        // macOS-shaped output: a run of benign warnings, then the real failure last.
        let raw = "\
ld: warning: object file (.../liblin_runtime.a[173](curve25519.o)) was built for newer 'macOS' version (15.5) than being linked (15.0)
ld: warning: object file (.../liblin_runtime.a[174](sha512.o)) was built for newer 'macOS' version (15.5) than being linked (15.0)
ld: warning: object file (.../liblin_runtime.a[175](aes.o)) was built for newer 'macOS' version (15.5) than being linked (15.0)
ld: warning: object file (.../liblin_runtime.a[176](poly1305.o)) was built for newer 'macOS' version (15.5) than being linked (15.0)
Undefined symbols for architecture arm64:
  \"_lin_process_spawn\", referenced from: ...
ld: symbol(s) not found for architecture arm64";

        let msg = classify_link_failure(raw);
        assert!(
            msg.contains("could not build your program: the final build step failed for an unrecognised reason"),
            "top line changed: {msg}"
        );
        // The real error must survive.
        assert!(msg.contains("Undefined symbols for architecture arm64"), "lost the real error: {msg}");
        assert!(msg.contains("symbol(s) not found"), "lost the trailing ld error: {msg}");
        // …AND the indented continuation that actually NAMES the symbol — the header alone is
        // useless for root-causing. This is the line the first cut of this matcher dropped.
        assert!(msg.contains("_lin_process_spawn"), "lost the symbol name continuation: {msg}");
        // The benign warnings must be deprioritised out of the details.
        assert!(!msg.contains("built for newer 'macOS' version"), "warnings leaked into details: {msg}");
    }

    #[test]
    fn details_keep_indented_symbol_names_under_undefined_header() {
        // The exact ld64 shape: a header, then several indented "_sym", referenced from: blocks,
        // each followed by a further-indented "_x in y.o" location line. All of it is the diagnostic.
        let raw = "\
Undefined symbols for architecture arm64:
  \"_lin_process_spawn\", referenced from:
      _main in process.test.bin.o
  \"_lin_process_wait\", referenced from:
      _main in process.test.bin.o
ld: symbol(s) not found for architecture arm64
clang: error: linker command failed with exit code 1 (use -v to see invocation)";
        let lines = select_link_detail_lines(raw);
        // Both missing symbol names must appear — they're what a bug report needs.
        assert!(lines.iter().any(|l| l.contains("_lin_process_spawn")), "missing first symbol: {lines:?}");
        assert!(lines.iter().any(|l| l.contains("_lin_process_wait")), "missing second symbol: {lines:?}");
        assert!(lines.iter().any(|l| l.contains("symbol(s) not found")), "missing trailing error: {lines:?}");
    }

    #[test]
    fn details_drop_indented_lines_not_under_an_error() {
        // An indented line that does NOT follow a kept error line is not pulled in as a continuation.
        let raw = "\
  some indented preamble line with no diagnostic keyword
clang: error: linker command failed with exit code 1";
        let lines = select_link_detail_lines(raw);
        assert!(lines.iter().any(|l| l.contains("error: linker command failed")));
        assert!(!lines.iter().any(|l| l.contains("indented preamble")), "stray indent leaked: {lines:?}");
    }

    #[test]
    fn details_fall_back_to_warnings_when_nothing_else() {
        let raw = "\
ld: warning: a
ld: warning: b";
        let msg = classify_link_failure(raw);
        // With nothing better, warnings are still surfaced rather than empty details.
        assert!(msg.contains("ld: warning: a"), "expected warning fallback: {msg}");
    }

    #[test]
    fn lld_undefined_symbol_is_classified_as_internal() {
        // The bundled toolchain's lld wording (COMPILER.md § Bundled linker).
        let raw = "\
ld.lld: error: undefined symbol: lin_process_spawn
>>> referenced by main.o:(main)";
        let msg = classify_link_failure(raw);
        assert!(msg.contains("an internal component was missing"), "{msg}");
        assert!(msg.contains("`lin_process_spawn`"), "{msg}");

        let raw = "ld.lld: error: undefined hidden symbol: lin_string_concat\n>>> referenced by x.o";
        let msg = classify_link_failure(raw);
        assert!(msg.contains("`lin_string_concat`"), "{msg}");
    }

    #[test]
    fn select_lines_prefers_errors() {
        let raw = "\
ld: warning: w1
ld: warning: w2
clang: error: linker command failed with exit code 1
some trailing note";
        let lines = select_link_detail_lines(raw);
        assert!(lines.iter().any(|l| l.contains("error: linker command failed")));
        assert!(!lines.iter().any(|l| l.contains("warning")));
    }
}

/// True when the module calls a thread-spawning concurrency intrinsic.
fn module_spawns_threads(m: &lin_ir::LinModule) -> bool {
    use lin_ir::ir::Instruction;
    m.functions.iter().flat_map(|f| f.blocks.iter()).flat_map(|b| b.instructions.iter()).any(|i| {
        matches!(i, Instruction::CallIntrinsic { intrinsic, .. } if intrinsic.spawns_threads())
    })
}

#[cfg(test)]
mod shared_archive_tests {
    use super::shared_archive_is_stale;
    use std::time::{Duration, SystemTime};

    #[test]
    fn a_shared_archive_far_older_than_the_plain_one_is_stale() {
        let now = SystemTime::now();
        assert!(!shared_archive_is_stale(now, now));
        assert!(!shared_archive_is_stale(now, now + Duration::from_secs(5)));
        assert!(!shared_archive_is_stale(now, now - Duration::from_secs(60)));
        assert!(shared_archive_is_stale(now, now - Duration::from_secs(3600)));
    }
}

#[cfg(test)]
mod runtime_bc_tests {
    use super::runtime_bc_matches;

    #[test]
    fn each_runtime_flavour_matches_only_its_own_bitcode() {
        assert!(runtime_bc_matches("lin_runtime-0123abcd.bc", false));
        assert!(!runtime_bc_matches("lin_runtime_shared-0123abcd.bc", false));
        assert!(runtime_bc_matches("lin_runtime_shared-0123abcd.bc", true));
        assert!(!runtime_bc_matches("lin_runtime-0123abcd.bc", true));
        assert!(!runtime_bc_matches("lin_runtime-0123abcd.o", false));
    }
}

/// Run the whole-program immutability analysis (`lin_ir::immut`) over every lowered module and
/// return its facts. `LIN_IMMUT_REPORT=1` prints each layout that is NOT immutable with the first
/// write that reaches it (reason, module, line, function) to stderr.
fn immutability_facts(
    staged: &[(&String, lin_ir::LinModule)],
    entry: &lin_ir::LinModule,
    typed_module: &TypedModule,
    imported_modules: &std::collections::BTreeMap<String, TypedModule>,
    import_sources: &HashMap<String, (String, String)>,
    source_path: &Path,
    source: &str,
) -> lin_ir::immut::Facts {
    use lin_ir::immut::{analyze, Kind, ModuleInput, Options};
    let entry_path = source_path.to_string_lossy().to_string();
    let mut mods: Vec<ModuleInput> = staged.iter().map(|(p, m)| ModuleInput { path: p.as_str(), module: m }).collect();
    mods.push(ModuleInput { path: &entry_path, module: entry });
    let mut user_foreign = std::collections::HashSet::new();
    for tm in imported_modules.values().chain(std::iter::once(typed_module)) {
        for stmt in &tm.statements {
            if let lin_check::typed_ir::TypedStmt::ForeignImport { path, bindings, .. } = stmt {
                if path != "lin-runtime" {
                    user_foreign.extend(bindings.iter().map(|b| b.name.clone()));
                }
            }
        }
    }
    let record_key: lin_ir::immut::RecordKey = lin_codegen::record_layout_key;
    let analysis = analyze(&mods, &Options { record_key, user_foreign, debug: std::env::var_os("LIN_IMMUT_DEBUG").is_some() });
    if std::env::var_os("LIN_IMMUT_REPORT").is_some() {
        let line_of = |module: usize, span: Option<lin_common::Span>| -> u32 {
            let path = mods[module].path;
            let text: Option<&str> = if module + 1 == mods.len() {
                Some(source)
            } else if let Some((_, text)) = import_sources.get(path) {
                Some(text.as_str())
            } else {
                lin_check::stdlib::MODULES.iter().find(|(n, _)| *n == path).map(|(_, t)| *t)
            };
            match (span, text) {
                (Some(sp), Some(text)) => text.as_bytes()[..(sp.start as usize).min(text.len())].iter().filter(|b| **b == b'\n').count() as u32 + 1,
                _ => 0,
            }
        };
        let packed: Vec<&lin_ir::immut::Layout> = analysis.layouts.iter().filter(|l| l.kind != Kind::MapObject).collect();
        let tainted: Vec<&&lin_ir::immut::Layout> = packed.iter().filter(|l| l.taint.is_some()).collect();
        eprintln!("[immut] {}: {} record layouts, {} immutable, {} not", entry_path, packed.len(), packed.len() - tainted.len(), tainted.len());
        for l in tainted {
            let t = l.taint.as_ref().unwrap();
            let via = if t.via.is_empty() { String::new() } else { format!(" ({})", t.via) };
            eprintln!("[immut]   {} is written: {}{} at {}:{} in {}", l.display, t.reason.label(), via, mods[t.site.module].path, line_of(t.site.module, t.site.span), t.site.func);
        }
        for l in packed.iter().filter(|l| l.taint.is_none() && l.all_scalar && l.made) {
            eprintln!("[immut]   {} is all-scalar ({} fields)", l.display, l.field_count);
        }
    }
    analysis.facts(record_key)
}
