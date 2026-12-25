//! Resolving and checking a module's imports, import cycles included. `lin check`, `lin build` and
//! the language server all come through here.

mod check;
mod graph;
mod resolve;

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use lin_lex::Lexer;
use lin_parse::ast::Module;
use lin_parse::Parser;

use crate::typed_ir::TypedModule;
use crate::types::Type;
use crate::ModuleSignature;

pub use check::{check_module_with_imports, importing_checker};
pub use resolve::pre_resolve_imports_from_ast;

/// What a resolution does with a module it cannot resolve.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OnError {
    /// Report the first failure.
    Stop,
    /// Leave that module out and carry on, as an editor needs while a program is being written.
    Skip,
}

/// What a resolution is run with, besides the sources.
pub struct Session<'a> {
    pub store: &'a dyn ModuleStore,
    pub on_error: OnError,
    /// The library exports the program mocks with `replace`, sorted. A checked module treats a call
    /// to one as unknown.
    pub mocked: Vec<(String, String)>,
    /// Read block bodies in their pre-`return` meaning (`lin migrate-return`), recording expression
    /// types.
    pub legacy_block_tail: bool,
    /// The expression types of the module checked last, when they are recorded.
    pub expr_types: RefCell<Vec<(lin_common::Span, lin_common::Span, String)>>,
}

/// Where checked modules are kept between resolutions. `dir` is the directory of the module, `key`
/// covers everything its check depends on.
pub trait ModuleStore {
    /// Folded into every key: what besides the sources decides a check's result.
    fn salt(&self) -> String;
    fn load(&self, dir: &Path, key: &str) -> Option<TypedModule>;
    fn save(&self, dir: &Path, key: &str, module: &TypedModule);
    /// The members of an import cycle, kept together. Under [`OnError::Skip`] those that check are
    /// kept, and an empty list stands for a module or cycle of which none does.
    fn load_cycle(&self, dir: &Path, key: &str) -> Option<Vec<TypedModule>>;
    fn save_cycle(&self, dir: &Path, key: &str, modules: &[&TypedModule]);
    fn load_signature(&self, dir: &Path, key: &str) -> Option<ModuleSignature>;
    fn save_signature(&self, dir: &Path, key: &str, signature: &ModuleSignature);
}

#[derive(Debug)]
pub enum ModuleError {
    Io(std::io::Error),
    TypeCheck(Vec<lin_common::Diagnostic>),
    ImportCycle(String),
    ModuleNotFound {
        import_path: String,
        tried: PathBuf,
        suggestion: Option<String>,
        std_like: bool,
        span: lin_common::Span,
        importing_file: String,
    },
}

/// Stamp every diagnostic in `diags` with a source file path, so renderers can load the right
/// source text. Called when type errors originate in an imported module rather than the entry file.
pub fn tag_diagnostics(diags: Vec<lin_common::Diagnostic>, file: Option<&str>) -> Vec<lin_common::Diagnostic> {
    if let Some(f) = file {
        diags.into_iter().map(|d| d.with_file(f)).collect()
    } else {
        diags
    }
}

/// Lex and parse a Lin source string into an AST module.
/// Returns Err with parse diagnostics if any parse errors occurred.
pub fn parse_source(source: &str) -> Result<Module, Vec<lin_common::Diagnostic>> {
    let tokens = Lexer::new(source, 0).tokenize();
    let mut parser = Parser::new(tokens).with_source(source);
    let module = parser.parse_module();
    if !parser.diagnostics.is_empty() {
        return Err(parser.diagnostics);
    }
    Ok(module)
}

/// The identity tag of a module: a hash of its RESOLVED IDENTITY, i.e. its path relative to the
/// project root (the entry module's directory; `std/...` for the embedded stdlib), see
/// `Type::module_tag_for`. Every `type` declaration the module makes gets the id `Name@<tag>`
/// (`Type::decl_id`), so same-named types from different modules can never be confused
/// (simplification stage 3). Deliberately NOT a hash of the source text: two modules with identical
/// text but different resolved imports live at different paths, and a comment edit must not move
/// every declaration id (and so every dependent's cache key). The tag is also folded into the
/// module's cache key, so a cached typed module is only reused under the tag it was checked with.
pub fn tag_of(identity: &str, root: &Path) -> String {
    Type::module_tag_for(&Type::rel_module_path(identity, root))
}

/// The identity of a module given its own file path (the entry module).
pub fn module_identity_of_file(file: &Path) -> String {
    file.canonicalize().unwrap_or_else(|_| file.to_path_buf()).to_string_lossy().to_string()
}

/// A module's stable identity for cycle detection. Stdlib paths (`std/...`) are already
/// canonical; user modules are keyed by their canonicalised absolute file path so that two
/// different spellings of the same file (`../a` vs `a`) map to one identity.
pub fn module_identity(path: &str, base_dir: &Path) -> String {
    if crate::stdlib::source(path).is_some() {
        return path.to_string();
    }
    let file_path = base_dir.join(format!("{}.lin", path));
    file_path
        .canonicalize()
        .unwrap_or(file_path)
        .to_string_lossy()
        .to_string()
}

/// The canonical, importer-independent key of a module: `std/...` as is; a user module as its path
/// relative to the project root (the entry module's directory), `.lin` stripped and `./`-prefixed
/// (`./a/leaf`, `../shared/x`). Deterministic across checkouts, unique per file.
pub fn module_key(path: &str, identity: &str, root: &Path) -> String {
    if crate::stdlib::source(path).is_some() {
        return path.to_string();
    }
    let rel = Type::rel_module_path(identity, root);
    let rel = rel.strip_suffix(".lin").unwrap_or(&rel);
    if rel.starts_with("..") { rel.to_string() } else { format!("./{}", rel) }
}
