//! Resolving the imports of an open document, through the same code as `lin check`
//! (`lin_check::modules`). A module that cannot be resolved is left out.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use lin_check::modules::{pre_resolve_imports_from_ast, CheckedModule, ModuleStore, OnError, Session};
use lin_parse::ast::{Module, Stmt};

/// How many checked modules and cycles are kept. The half used longest ago goes when it is full.
const CAPACITY: usize = 1024;

struct Entry {
    used: u64,
    /// One module, or the members of an import cycle.
    modules: Vec<Arc<CheckedModule>>,
}

#[derive(Default)]
struct Entries {
    clock: u64,
    by_key: HashMap<String, Entry>,
}

/// Checked imports kept between analyses. A key covers the module's source and what its imports
/// export, so an edit anywhere is a different key and nothing has to be evicted for it.
static CHECKED: LazyLock<Mutex<Entries>> = LazyLock::new(Default::default);

struct MemoryStore {
    salt: String,
}

impl MemoryStore {
    fn get(&self, key: &str) -> Option<Vec<Arc<CheckedModule>>> {
        let mut entries = CHECKED.lock().unwrap_or_else(|e| e.into_inner());
        entries.clock += 1;
        let used = entries.clock;
        let entry = entries.by_key.get_mut(key)?;
        entry.used = used;
        Some(entry.modules.clone())
    }

    fn put(&self, key: &str, modules: Vec<Arc<CheckedModule>>) {
        let mut entries = CHECKED.lock().unwrap_or_else(|e| e.into_inner());
        if entries.by_key.len() >= CAPACITY {
            let mut used: Vec<u64> = entries.by_key.values().map(|e| e.used).collect();
            used.sort_unstable();
            let oldest_kept = used[used.len() / 2];
            entries.by_key.retain(|_, e| e.used >= oldest_kept);
        }
        entries.clock += 1;
        let used = entries.clock;
        entries.by_key.insert(key.to_string(), Entry { used, modules });
    }
}

// A key covers the module's directory where the check depends on it (`std/process.sourceDir`).
impl ModuleStore for MemoryStore {
    fn salt(&self) -> String {
        self.salt.clone()
    }
    fn load(&self, _dir: &Path, key: &str) -> Option<Arc<CheckedModule>> {
        self.get(key)?.into_iter().next()
    }
    fn save(&self, _dir: &Path, key: &str, module: &Arc<CheckedModule>) {
        self.put(key, vec![Arc::clone(module)]);
    }
    fn load_cycle(&self, _dir: &Path, key: &str) -> Option<Vec<Arc<CheckedModule>>> {
        self.get(key)
    }
    fn save_cycle(&self, _dir: &Path, key: &str, modules: &[Arc<CheckedModule>]) {
        self.put(key, modules.to_vec());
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

/// The modules a set of imports resolved to, by key.
pub type Modules = BTreeMap<String, Arc<CheckedModule>>;

/// What one set of imports resolved to, and the files it was resolved from.
struct Resolution {
    /// The key each `import` of the document was rewritten to.
    keys: Vec<String>,
    /// Every file an import led to, with what it held; `None` if it could not be read.
    files: Vec<(PathBuf, Option<String>)>,
    checked: Arc<Modules>,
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
pub fn resolve_imports(session: &Session, document: &mut Module, base_dir: &Path) -> Arc<Modules> {
    let spellings = import_paths(document).map(|p| p.clone()).collect();
    let request = (base_dir.to_path_buf(), spellings, session.store.salt());
    let last = RESOLVED.lock().unwrap_or_else(|e| e.into_inner()).get(&request).cloned();
    if let Some(last) = last {
        if last.files.iter().all(|(file, held)| std::fs::read_to_string(file).ok() == *held) {
            // Checking these modules registered their types; a module taken from here must too.
            last.checked.values().for_each(|m| m.register());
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
    resolved.insert(request, Arc::new(Resolution { keys, files, checked: Arc::clone(&checked) }));
    checked
}
