use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lin_parse::ast::{Module, Stmt};

use super::check::closest_stdlib_module;
use super::{module_identity, module_key, parse_source, tag_diagnostics, tag_of, ModuleError, OnError, Session};

fn parse_module(session: &Session, source: &str) -> Result<Module, Vec<lin_common::Diagnostic>> {
    match session.on_error {
        OnError::Stop => parse_source(source),
        OnError::Skip => {
            let tokens = lin_lex::Lexer::new(source, 0).tokenize();
            Ok(lin_parse::Parser::new(tokens).with_source(source).parse_module())
        }
    }
}

/// How many parsed sources are kept.
const PARSED_SOURCES: usize = 512;

/// [`parse_module`], once per source for what is resolved over and over: the embedded stdlib, and
/// everything an editor's analyses read.
fn parse_once(session: &Session, is_stdlib: bool, source: &str) -> Result<Module, Vec<lin_common::Diagnostic>> {
    if !is_stdlib && session.on_error == OnError::Stop {
        return parse_module(session, source);
    }
    static PARSED: std::sync::LazyLock<Mutex<HashMap<String, Module>>> = std::sync::LazyLock::new(Default::default);
    if let Some(ast) = PARSED.lock().unwrap_or_else(|e| e.into_inner()).get(source) {
        return Ok(ast.clone());
    }
    let ast = parse_module(session, source)?;
    let mut parsed = PARSED.lock().unwrap_or_else(|e| e.into_inner());
    if parsed.len() >= PARSED_SOURCES {
        parsed.clear();
    }
    parsed.insert(source.to_string(), ast.clone());
    Ok(ast)
}

/// A loaded-but-not-yet-checked import module, keyed in `ImportGraph` by its stable identity.
pub(super) struct LoadedModule {
    /// The module's canonical key (`module_key`): what every importer's `Stmt::Import::path` is
    /// rewritten to, so the type/`cache`/`order` tables, codegen symbol names and `replace`
    /// bookkeeping all key on module identity, never on the importer's spelling (#296). One compiled
    /// copy per module regardless of how many spellings reach it.
    pub(super) key: String,
    pub(super) ast: Module,
    pub(super) src_text: String,
    /// Directory imports inside this module resolve relative to.
    pub(super) base_dir: PathBuf,
    /// `Some(abs_path)` for user (non-stdlib) modules; `None` for the embedded stdlib.
    pub(super) abs_path: Option<String>,
    pub(super) is_stdlib: bool,
    /// This module's identity tag (`tag_of`): path relative to the project root, not source text.
    pub(super) tag: String,
    /// Identities of the modules this module imports (graph adjacency).
    pub(super) deps: Vec<String>,
}

/// The full import graph, loaded by parsing every transitively-reachable module exactly once
/// (keyed by stable identity). SCC analysis runs over this graph so genuine cycles can be
/// type-checked together instead of being rejected outright.
pub(super) struct ImportGraph {
    /// The project root module tags are relative to (the entry module's directory).
    pub(super) root: PathBuf,
    /// identity -> loaded module.
    pub(super) modules: HashMap<String, LoadedModule>,
    /// Every path an import of a user module was written as, with the identity it led to. Two can
    /// lead to one module, and either can come to lead elsewhere.
    pub(super) spellings: Vec<(PathBuf, String)>,
    /// Insertion order of identities (first-seen DFS order), used to keep SCC processing and the
    /// resulting `import_order` deterministic.
    pub(super) order: Vec<String>,
}

/// Parse `ast_module`'s imports and, recursively, the whole reachable module graph, loading each
/// module once keyed by identity. Records adjacency (and every path string each module is reached
/// by) without type-checking anything yet.
pub(super) fn build_import_graph(
    session: &Session,
    ast_module: &mut Module,
    base_dir: &Path,
    current_file: &str,
    graph: &mut ImportGraph,
) -> Result<Vec<String>, ModuleError> {
    let mut deps = Vec::new();
    for stmt in &mut ast_module.statements {
        let Stmt::Import { path, span, .. } = stmt else { continue };
        let identity = module_identity(path, base_dir);
        // Rewrite the importer's spelling to the module's canonical key (#296): from here on the
        // path string IS the module identity, so `./leaf` reached from two directories can never
        // be conflated by the checker, the cache or codegen.
        let key = module_key(path, &identity, &graph.root);
        let spelling = std::mem::replace(path, key.clone());
        let path = &spelling;
        let span = &*span;
        if crate::stdlib::source(path).is_none() {
            graph.spellings.push((base_dir.join(format!("{}.lin", path)), identity.clone()));
        }

        if graph.modules.contains_key(&identity) {
            deps.push(identity);
            continue;
        }

        let (mut ast, src_text, imported_base, abs_path, is_stdlib) =
            if let Some(src) = crate::stdlib::source(path.as_str()) {
                // Stdlib sources are embedded strings (not on disk), so we leave parse-error
                // diagnostics untagged (file: None). The renderer will fall back to the entry
                // file, which is harmless: stdlib parse errors don't occur in practice because
                // CI type-checks stdlib on every push.
                let ast = parse_once(session, true, src).map_err(ModuleError::TypeCheck)?;
                (ast, src.to_string(), base_dir.to_path_buf(), None, true)
            } else {
                let file_path = base_dir.join(format!("{}.lin", path));
                let read = std::fs::read_to_string(&file_path);
                if read.is_err() && session.on_error == OnError::Skip {
                    continue;
                }
                let src = read.map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        let std_like = path.starts_with("std/");
                        // `std/std/stream` -> `std/stream` is edit distance 4; allow a little
                        // headroom (6) without letting nonsense matches through.
                        let suggestion = if std_like {
                            closest_stdlib_module(path, 6)
                        } else {
                            None
                        };
                        ModuleError::ModuleNotFound {
                            import_path: path.clone(),
                            tried: file_path.clone(),
                            suggestion,
                            std_like,
                            span: *span,
                            importing_file: current_file.to_string(),
                        }
                    } else {
                        ModuleError::Io(e)
                    }
                })?;
                // Tag parse-error diagnostics with the imported file's absolute path so the
                // renderer points at the right file and offset (not the entry file).
                let ast = parse_once(session, false, &src).map_err(|diags| {
                    let abs = file_path.canonicalize().unwrap_or_else(|_| file_path.clone());
                    ModuleError::TypeCheck(tag_diagnostics(diags, Some(&abs.to_string_lossy())))
                })?;
                // Resolve the module's own imports from where the file REALLY lives, so a module
                // reached through a symlink sees its real neighbours, whichever path found it first.
                let abs = file_path.canonicalize().unwrap_or(file_path);
                let imported_base = abs.parent().unwrap_or(base_dir).to_path_buf();
                (ast, src, imported_base, Some(abs.to_string_lossy().to_string()), false)
            };

        // Insert a placeholder before recursing so a cycle back to this identity finds it
        // (and does not reload it). `deps` is filled in after the recursive load returns.
        graph.modules.insert(identity.clone(), LoadedModule {
            key: key.clone(),
            ast: Module { statements: Vec::new(), span: ast.span, warnings: Vec::new() },
            src_text,
            base_dir: imported_base.clone(),
            abs_path: abs_path.clone(),
            is_stdlib,
            tag: tag_of(&identity, &graph.root),
            deps: Vec::new(),
        });
        graph.order.push(identity.clone());
        deps.push(identity.clone());

        let child_file = abs_path.as_deref().unwrap_or("<stdlib>");
        let child_deps = build_import_graph(session, &mut ast, &imported_base, child_file, graph)?;
        if let Some(m) = graph.modules.get_mut(&identity) {
            m.deps = child_deps;
            m.ast = ast;
        }
    }
    Ok(deps)
}

/// Tarjan's strongly-connected-components over the import graph, restricted to identities reachable
/// from `graph.order`. Returns the SCCs in reverse-topological order (dependencies before
/// dependents) — exactly the order codegen needs imports registered in. Each SCC is a list of
/// member identities; a singleton with no self-edge is an ordinary acyclic module.
pub(super) fn tarjan_sccs(graph: &ImportGraph) -> Vec<Vec<String>> {
    struct State<'a> {
        graph: &'a ImportGraph,
        index: u32,
        indices: HashMap<String, u32>,
        lowlink: HashMap<String, u32>,
        on_stack: std::collections::HashSet<String>,
        stack: Vec<String>,
        sccs: Vec<Vec<String>>,
    }
    fn strongconnect(s: &mut State, v: &str) {
        s.indices.insert(v.to_string(), s.index);
        s.lowlink.insert(v.to_string(), s.index);
        s.index += 1;
        s.stack.push(v.to_string());
        s.on_stack.insert(v.to_string());

        let deps = s.graph.modules.get(v).map(|m| m.deps.clone()).unwrap_or_default();
        for w in &deps {
            if !s.indices.contains_key(w) {
                strongconnect(s, w);
                let lw = s.lowlink[w];
                let lv = s.lowlink[v];
                s.lowlink.insert(v.to_string(), lv.min(lw));
            } else if s.on_stack.contains(w) {
                let iw = s.indices[w];
                let lv = s.lowlink[v];
                s.lowlink.insert(v.to_string(), lv.min(iw));
            }
        }

        if s.lowlink[v] == s.indices[v] {
            let mut scc = Vec::new();
            loop {
                let w = s.stack.pop().unwrap();
                s.on_stack.remove(&w);
                let done = w == v;
                scc.push(w);
                if done { break; }
            }
            s.sccs.push(scc);
        }
    }

    let mut s = State {
        graph,
        index: 0,
        indices: HashMap::new(),
        lowlink: HashMap::new(),
        on_stack: std::collections::HashSet::new(),
        stack: Vec::new(),
        sccs: Vec::new(),
    };
    for id in &graph.order {
        if !s.indices.contains_key(id) {
            strongconnect(&mut s, id);
        }
    }
    // Tarjan already emits SCCs in reverse-topological order (a dependency's SCC is finished and
    // popped before its dependents'), which is the order we want.
    s.sccs
}

/// True if `expr` references any name in `names` (a free identifier). Conservative — it descends
/// the whole expression tree, so a nested function body counts too; callers pass non-function
/// initializers only, where that is exactly the init-order dependency we must catch.
pub(super) fn expr_references_any(expr: &lin_parse::ast::Expr, names: &std::collections::HashSet<String>) -> bool {
    use lin_parse::ast::Expr;
    let mut found = false;
    walk_expr(expr, &mut |e| {
        if let Expr::Ident(n, _) = e {
            if names.contains(n) {
                found = true;
            }
        }
    });
    found
}

/// Visit every sub-expression of `expr`, applying `f` to each node (pre-order).
pub(super) fn walk_expr(expr: &lin_parse::ast::Expr, f: &mut impl FnMut(&lin_parse::ast::Expr)) {
    use lin_parse::ast::{Expr, ObjectField, StringPart};
    f(expr);
    macro_rules! go { ($e:expr) => { walk_expr($e, f) }; }
    match expr {
        Expr::BinaryOp { left, right, .. } => { go!(left); go!(right); }
        Expr::Coalesce { left, right, .. } => { go!(left); go!(right); }
        Expr::UnaryOp { operand, .. } => go!(operand),
        Expr::Call { func, args, .. } => { go!(func); for a in args { go!(a); } }
        Expr::DotCall { receiver, args, .. } => {
            go!(receiver);
            if let Some(args) = args { for a in args { go!(a); } }
        }
        Expr::Index { object, key, .. } => { go!(object); go!(key); }
        Expr::If { condition, then_branch, else_branch, .. } => {
            go!(condition); go!(then_branch); go!(else_branch);
        }
        Expr::Match { scrutinee, arms, .. } => {
            go!(scrutinee);
            for arm in arms {
                if let Some(g) = &arm.guard { go!(g); }
                go!(&arm.body);
            }
        }
        Expr::Block(stmts, tail, _, _) => {
            for s in stmts { walk_stmt_exprs(s, f); }
            go!(tail);
        }
        Expr::Function { body, .. } => go!(body),
        Expr::Array(elems, _, _) => for e in elems { go!(e.inner_expr()); },
        Expr::Object(fields, _, _) => for field in fields {
            match field {
                ObjectField::Pair(k, v) => { go!(k); go!(v); }
                ObjectField::Spread(e) => go!(e),
            }
        },
        Expr::Assign { value, .. } => go!(value),
        Expr::Return(Some(value), _) => go!(value),
        Expr::IndexAssign { object, key, value, .. } => { go!(object); go!(key); go!(value); }
        Expr::Is { expr, .. } | Expr::Has { expr, .. } => go!(expr),
        Expr::StringInterp(parts, _) => {
            for p in parts {
                if let StringPart::Expr(e) = p { go!(e); }
            }
        }
        Expr::TupleArgs(elems, _) => for e in elems { go!(e); },
        _ => {}
    }
}

pub(super) fn walk_stmt_exprs(stmt: &Stmt, f: &mut impl FnMut(&lin_parse::ast::Expr)) {
    match stmt {
        Stmt::Val { value, .. } | Stmt::Var { value, .. } => walk_expr(value, f),
        Stmt::Expr(e) | Stmt::Replace { value: e, .. } => walk_expr(e, f),
        _ => {}
    }
}

impl LoadedModule {
    /// The directory of a user module's source file (`None` for the embedded stdlib).
    pub(super) fn source_dir(&self) -> Option<&Path> {
        (!self.is_stdlib).then_some(self.base_dir.as_path())
    }
}
