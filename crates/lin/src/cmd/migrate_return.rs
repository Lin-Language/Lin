//! `lin migrate-return`: rewrite pre-`return` Lin code for the `return` statement (ADR-092).
//!
//! Before `return` existed a block body's final expression was its value. Now a block body
//! returns only through `return`, so this inserts `return ` before the final expression of every
//! block-bodied function. A final expression whose type is `Null` is left alone (falling off the
//! end already yields `Null`). Types come from checking the file with the old meaning of block
//! bodies; a final `if` without `else` in an unannotated function is treated as a statement; a file that does not type-check on its own gets the syntactic fallback (every final
//! expression except an assignment or a literal `null` gets a `return`).

use std::io::Read;
use std::path::PathBuf;
use std::process;

use lin_common::Span;
use lin_parse::ast::{Expr, Module};

#[derive(clap::Args)]
pub struct MigrateReturnArgs {
    /// Source files or directories to migrate in place (`**/*.lin`)
    pub files: Vec<PathBuf>,
    /// Report files that would change without writing, exiting 1 if any would
    #[arg(long)]
    pub check: bool,
    /// Read one source from stdin and print the migrated source to stdout
    #[arg(long)]
    pub stdin: bool,
    /// Instead of adding `return`, remove the ones a single-expression body does not need
    /// (`x =>` followed by `return <expr>` inside parentheses, with no indented block)
    #[arg(long)]
    pub strip_redundant: bool,
}

pub fn run(args: &MigrateReturnArgs) {
    if args.stdin {
        let mut source = String::new();
        std::io::stdin().read_to_string(&mut source).expect("read stdin");
        // Snippets share one directory when `LIN_MIGRATE_DIR` is set so the stdlib import cache
        // is reused across the many snippets a test suite embeds.
        let scratch = std::env::var_os("LIN_MIGRATE_DIR").map(PathBuf::from);
        let owned;
        let dir = match &scratch {
            Some(d) => d.as_path(),
            None => {
                owned = tempfile::tempdir().expect("tempdir");
                owned.path()
            }
        };
        let path = dir.join(format!("snippet-{}.lin", process::id()));
        let out = if args.strip_redundant {
            strip_redundant(&source).unwrap_or(source)
        } else {
            migrate_source(&source, Some(&path)).unwrap_or(source)
        };
        let _ = std::fs::remove_file(&path);
        print!("{out}");
        return;
    }
    let mut files = Vec::new();
    for p in &args.files {
        if p.is_dir() {
            let pattern = format!("{}/**/*.lin", p.display());
            if let Ok(paths) = glob::glob(&pattern) {
                files.extend(paths.flatten().filter(|e| !e.components().any(|c| c.as_os_str() == ".lin-cache")));
            }
        } else {
            files.push(p.clone());
        }
    }
    files.sort();
    let mut changed = 0;
    for path in &files {
        let Ok(source) = std::fs::read_to_string(path) else {
            eprintln!("migrate-return: cannot read {}", path.display());
            process::exit(1);
        };
        let result = if args.strip_redundant { strip_redundant(&source) } else { migrate_source(&source, Some(path)) };
        match result {
            Ok(out) if out != source => {
                changed += 1;
                eprintln!("migrated: {}", path.display());
                if !args.check {
                    std::fs::write(path, out).expect("write");
                }
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("migrate-return: {}: {}", path.display(), e);
                process::exit(1);
            }
        }
    }
    eprintln!("{} file(s) {}", changed, if args.check { "would change" } else { "migrated" });
    if args.check && changed > 0 {
        process::exit(1);
    }
}

fn parse(source: &str) -> Result<Module, String> {
    let mut lexer = lin_lex::Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    let mut parser = lin_parse::Parser::new(tokens).with_source(source);
    let module = parser.parse_module();
    if parser.diagnostics.is_empty() {
        Ok(module)
    } else {
        Err(parser.diagnostics.iter().map(|d| d.message.clone()).collect::<Vec<_>>().join("; "))
    }
}

/// The migrated source, or `Err` when it does not parse.
pub fn migrate_source(source: &str, path: Option<&std::path::Path>) -> Result<String, String> {
    let mut module = parse(source)?;
    let types = path.and_then(|p| {
        if p.exists() && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("snippet-")) {
            lin_compile::expr_types_for_migration(p)
        } else {
            let tmp = p.to_path_buf();
            std::fs::write(&tmp, source).ok()?;
            lin_compile::expr_types_for_migration(&tmp)
        }
    });
    let chars: Vec<char> = source.chars().collect();
    let mut inserts: Vec<usize> = Vec::new();
    let mut names: std::collections::HashMap<u32, String> = std::collections::HashMap::new();
    lin_parse::return_check::walk_module_mut(&mut module, &mut |e| {
        if let Expr::Block(stmts, _, _, _) = e {
            for st in stmts.iter() {
                note_name(st, &mut names);
            }
        }
    });
    for st in &module.statements {
        note_name(st, &mut names);
    }
    lin_parse::return_check::walk_module_mut(&mut module, &mut |e| {
        let Expr::Function { body, return_type, span, .. } = e else { return };
        let Expr::Block(_, tail, _, _) = &**body else { return };
        let recursive = names.get(&span.start).is_some_and(|n| tail_calls(tail, n));
        if !recursive && !needs_return(tail, return_type.is_some(), types.as_deref()) {
            if return_type.is_none() && matches!(&**tail, Expr::Assign { .. } | Expr::IndexAssign { .. }) && !tail_is_null(tail, types.as_deref()) {
                let line = source[..(tail.span().start as usize).min(source.len())].matches('\n').count() + 1;
                eprintln!(
                    "migrate-return: {}line {}: the block ends in an assignment, which no longer yields its value; add `return` if the function's result is used",
                    path.map(|p| format!("{}: ", p.display())).unwrap_or_default(),
                    line
                );
            }
            return;
        }
        let mut at = leftmost_start(tail) as usize;
        while at > 0 && (chars[at - 1] == '(' || chars[at - 1] == ' ' && at >= 2 && chars[at - 2] == '(') {
            at -= 1;
        }
        inserts.push(at);
    });
    inserts.sort_unstable();
    inserts.dedup();
    let mut out: Vec<char> = chars;
    for at in inserts.into_iter().rev() {
        for (i, c) in "return ".chars().enumerate() {
            out.insert(at + i, c);
        }
    }
    Ok(out.into_iter().collect())
}

fn note_name(st: &lin_parse::ast::Stmt, names: &mut std::collections::HashMap<u32, String>) {
    if let lin_parse::ast::Stmt::Val { pattern: lin_parse::ast::Pattern::Ident(n, _), value: Expr::Function { span, .. }, .. } = st {
        names.insert(span.start, n.clone());
    }
}

/// `tail` ends in a call to `name` on some path: keeping `return` there preserves the self tail
/// call (without it the call is a statement and the loop becomes real recursion).
fn tail_calls(tail: &Expr, name: &str) -> bool {
    match tail {
        Expr::Call { func, .. } => matches!(&**func, Expr::Ident(n, _) if n == name),
        Expr::DotCall { method, .. } => method == name,
        Expr::If { then_branch, else_branch, .. } => tail_calls(then_branch, name) || tail_calls(else_branch, name),
        Expr::Match { arms, .. } => arms.iter().any(|a| tail_calls(&a.body, name)),
        Expr::Block(_, t, _, _) => tail_calls(t, name),
        _ => false,
    }
}

/// Remove the `return` of a function whose body is a bare `return <expr>` that is not part of an
/// indented block: such a body is a single expression and returns implicitly.
pub fn strip_redundant(source: &str) -> Result<String, String> {
    let mut module = parse(source)?;
    let chars: Vec<char> = source.chars().collect();
    let mut cuts: Vec<usize> = Vec::new();
    lin_parse::return_check::walk_module_mut(&mut module, &mut |e| {
        let Expr::Function { body, .. } = e else { return };
        let Expr::Return(Some(_), span) = &**body else { return };
        let at = span.start as usize;
        if chars.get(at..at + 6).is_some_and(|w| w.iter().collect::<String>() == "return") {
            cuts.push(at);
        }
    });
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = chars;
    for at in cuts.into_iter().rev() {
        let mut end = at + 6;
        while end < out.len() && (out[end] == ' ' || out[end] == '\t') {
            end += 1;
        }
        out.drain(at..end);
    }
    Ok(out.into_iter().collect())
}

fn tail_is_null(tail: &Expr, types: Option<&[(Span, Span, String)]>) -> bool {
    let (s, f) = (tail.span(), tail.full_span());
    types
        .and_then(|t| t.iter().find(|(a, b, _)| *a == s && *b == f))
        .is_some_and(|(_, _, ty)| ty == "Null" || ty == "Never")
}

fn needs_return(tail: &Expr, annotated: bool, types: Option<&[(Span, Span, String)]>) -> bool {
    match tail {
        Expr::Return(..) | Expr::NullLit(_) => return false,
        // An assignment used to yield the assigned value. A declared non-Null result keeps it.
        Expr::Assign { .. } | Expr::IndexAssign { .. } => {
            return annotated && !tail_is_null(tail, types);
        }
        // Every path already leaves through `return`.
        _ if all_paths_return(tail) => return false,
        // `if c then effect` as the last statement of an unannotated function is a statement,
        // not a `T | Null` result.
        _ if !annotated && is_effect(tail) => return false,
        _ => {}
    }
    if let Some(types) = types {
        let (s, f) = (tail.span(), tail.full_span());
        if let Some((_, _, ty)) = types.iter().find(|(a, b, _)| *a == s && *b == f) {
            return ty != "Null" && ty != "Never";
        }
    }
    true
}

/// An `if`/`match`/block whose every branch ends in `return`.
fn all_paths_return(e: &Expr) -> bool {
    match e {
        Expr::Return(..) => true,
        Expr::If { then_branch, else_branch, .. } => all_paths_return(then_branch) && all_paths_return(else_branch),
        Expr::Match { arms, .. } => !arms.is_empty() && arms.iter().all(|a| all_paths_return(&a.body)),
        Expr::Block(_, t, _, _) => all_paths_return(t),
        _ => false,
    }
}

/// A tail evaluated for its effect: an assignment, or an `if`/`match` whose every branch is one
/// (or is absent). In an unannotated function such a tail is a statement, not a result.
fn is_effect(e: &Expr) -> bool {
    match e {
        Expr::Assign { .. } | Expr::IndexAssign { .. } | Expr::NullLit(_) => true,
        Expr::If { then_branch, else_branch, .. } => is_effect(then_branch) && is_effect(else_branch),
        Expr::Match { arms, .. } => arms.iter().all(|a| is_effect(&a.body)),
        Expr::Block(_, tail, _, _) => is_effect(tail),
        _ => false,
    }
}

fn leftmost_start(e: &Expr) -> u32 {
    match e {
        Expr::BinaryOp { left, .. } | Expr::Coalesce { left, .. } => leftmost_start(left),
        Expr::DotCall { receiver, .. } => leftmost_start(receiver),
        Expr::Call { func, .. } => leftmost_start(func),
        Expr::Index { object, .. } | Expr::IndexAssign { object, .. } => leftmost_start(object),
        Expr::Is { expr, .. } | Expr::Has { expr, .. } => leftmost_start(expr),
        other => other.span().start,
    }
}

