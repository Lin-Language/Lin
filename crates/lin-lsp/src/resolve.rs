//! Resolving the imports of an open document, through the same code as `lin check`
//! (`lin_check::modules`). A module that cannot be resolved is left out.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use lin_check::modules::{pre_resolve_imports_from_ast, ModuleStore, OnError, Session};
use lin_check::typed_ir::TypedModule;
use lin_check::ModuleSignature;
use lin_parse::ast::{Module, Stmt};

/// How many checked modules and cycles are kept. The half used longest ago goes when it is full.
const CAPACITY: usize = 1024;

struct Entry {
    used: u64,
    /// One module, or the members of an import cycle.
    modules: Arc<Vec<TypedModule>>,
}

#[derive(Default)]
struct Entries {
    clock: u64,
    by_key: HashMap<String, Entry>,
    signatures: HashMap<String, ModuleSignature>,
}

/// Checked imports kept between analyses. A key covers the module's source and what its imports
/// export, so an edit anywhere is a different key and nothing has to be evicted for it.
static CHECKED: LazyLock<Mutex<Entries>> = LazyLock::new(Default::default);

struct MemoryStore {
    salt: String,
}

impl MemoryStore {
    fn get(&self, key: &str) -> Option<Arc<Vec<TypedModule>>> {
        let mut entries = CHECKED.lock().unwrap_or_else(|e| e.into_inner());
        entries.clock += 1;
        let used = entries.clock;
        let entry = entries.by_key.get_mut(key)?;
        entry.used = used;
        Some(Arc::clone(&entry.modules))
    }

    fn put(&self, key: &str, modules: Vec<TypedModule>) {
        let mut entries = CHECKED.lock().unwrap_or_else(|e| e.into_inner());
        if entries.by_key.len() >= CAPACITY {
            let mut used: Vec<u64> = entries.by_key.values().map(|e| e.used).collect();
            used.sort_unstable();
            let oldest_kept = used[used.len() / 2];
            entries.by_key.retain(|_, e| e.used >= oldest_kept);
        }
        entries.clock += 1;
        let used = entries.clock;
        entries.by_key.insert(key.to_string(), Entry { used, modules: Arc::new(modules) });
    }
}

impl ModuleStore for MemoryStore {
    fn salt(&self) -> String {
        self.salt.clone()
    }
    // A key covers the module's directory where the check depends on it (`std/process.sourceDir`).
    fn load(&self, _dir: &Path, key: &str) -> Option<TypedModule> {
        self.get(key).and_then(|m| m.first().cloned())
    }
    fn save(&self, _dir: &Path, key: &str, module: &TypedModule) {
        self.put(key, vec![module.clone()]);
    }
    fn load_cycle(&self, _dir: &Path, key: &str) -> Option<Vec<TypedModule>> {
        self.get(key).map(|m| m.to_vec())
    }
    fn save_cycle(&self, _dir: &Path, key: &str, modules: &[&TypedModule]) {
        self.put(key, modules.iter().map(|m| (*m).clone()).collect());
    }
    fn load_signature(&self, _dir: &Path, key: &str) -> Option<ModuleSignature> {
        CHECKED.lock().unwrap_or_else(|e| e.into_inner()).signatures.get(key).cloned()
    }
    fn save_signature(&self, _dir: &Path, key: &str, signature: &ModuleSignature) {
        let mut entries = CHECKED.lock().unwrap_or_else(|e| e.into_inner());
        if entries.signatures.len() >= CAPACITY {
            entries.signatures.clear();
        }
        entries.signatures.insert(key.to_string(), signature.clone());
    }
}

/// Run `f` with the session an analysis of `document` resolves and checks under.
pub fn with_session<T>(document: &Module, f: impl FnOnce(&Session) -> T) -> T {
    let mocked = lin_check::replaced_exports(document);
    let store = MemoryStore { salt: format!("{mocked:?}") };
    f(&Session {
        store: &store,
        on_error: OnError::Skip,
        mocked,
        legacy_block_tail: false,
        expr_types: Default::default(),
    })
}

/// What one set of imports resolved to, and the files it was resolved from.
struct Resolution {
    /// The key each `import` of the document was rewritten to.
    keys: Vec<String>,
    /// Every file an import led to, with what it held; `None` if it could not be read.
    files: Vec<(PathBuf, Option<String>)>,
    checked: Arc<BTreeMap<String, TypedModule>>,
    /// Of each module in `checked`.
    signatures: Vec<ModuleSignature>,
}

/// How many resolutions are kept.
const RESOLUTIONS: usize = 8;

/// The last resolution of each set of imports, keyed by directory, import paths and mocked names.
/// Typing in a document rarely changes its imports, and then only the files have to be read.
static RESOLVED: LazyLock<Mutex<HashMap<(PathBuf, Vec<String>, String), Arc<Resolution>>>> =
    LazyLock::new(Default::default);

fn import_paths(document: &mut Module) -> impl Iterator<Item = &mut String> {
    document.statements.iter_mut().filter_map(|s| match s {
        Stmt::Import { path, .. } => Some(path),
        _ => None,
    })
}

/// Every module `document`, in `base_dir`, imports directly or not, checked. Its import paths are
/// rewritten to the keys the result is under.
pub fn resolve_imports(session: &Session, document: &mut Module, base_dir: &Path) -> Arc<BTreeMap<String, TypedModule>> {
    let spellings = import_paths(document).map(|p| p.clone()).collect();
    let request = (base_dir.to_path_buf(), spellings, session.store.salt());
    let last = RESOLVED.lock().unwrap_or_else(|e| e.into_inner()).get(&request).cloned();
    if let Some(last) = last {
        if last.files.iter().all(|(file, held)| std::fs::read_to_string(file).ok() == *held) {
            // Checking these modules registered their types; a module taken from here must too.
            register_types(&last);
            import_paths(document).zip(&last.keys).for_each(|(path, key)| path.clone_from(key));
            return Arc::clone(&last.checked);
        }
    }
    let mut checked = BTreeMap::new();
    let mut files = Vec::new();
    // Under `OnError::Skip` a module that fails is left out of `checked`.
    let _ = pre_resolve_imports_from_ast(
        session,
        document,
        base_dir,
        base_dir,
        &mut checked,
        &mut Vec::new(),
        &mut HashMap::new(),
        &mut files,
    );
    let checked = Arc::new(checked);
    let keys = import_paths(document).map(|p| p.clone()).collect();
    let mut resolved = RESOLVED.lock().unwrap_or_else(|e| e.into_inner());
    if resolved.len() >= RESOLUTIONS {
        resolved.clear();
    }
    let signatures = checked.values().map(ModuleSignature::from_module).collect();
    resolved.insert(request, Arc::new(Resolution { keys, files, checked: Arc::clone(&checked), signatures }));
    checked
}

/// Register what checking the modules of `resolution` did.
fn register_types(resolution: &Resolution) {
    for module in resolution.checked.values() {
        lin_check::types::Type::restore_sum_aliases(&module.sum_aliases);
        lin_check::compat::restore_record_bounds(&module.record_bounds);
        lin_check::compat::restore_widened_params(&module.any_widened);
    }
    resolution.signatures.iter().for_each(ModuleSignature::register_opaque_ids);
}
