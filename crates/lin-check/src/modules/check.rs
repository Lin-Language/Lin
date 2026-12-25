use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use lin_parse::ast::Module;

use super::{CheckedModule, Session};
use super::resolve::scc_taken_generic_bases;
use crate::typed_ir::TypedModule;
use crate::types::Type;
use crate::Checker;

/// Files the function aliases `path` exports for its importer, to whom the module's own bindings are
/// bindings of `path`.
pub(super) fn collect_aliases(
    into: &mut HashMap<(String, String), Vec<crate::fn_alias::Hop>>,
    path: &str,
    aliases: std::collections::BTreeMap<String, Vec<crate::fn_alias::Hop>>,
) {
    for (name, mut hops) in aliases {
        for hop in &mut hops {
            hop.module.get_or_insert_with(|| path.to_string());
        }
        into.insert((path.to_string(), name), hops);
    }
}

/// A checker given what `imported_modules` export, ready to check a module that imports them.
pub fn importing_checker(
    session: &Session,
    imported_modules: &std::collections::BTreeMap<String, Arc<CheckedModule>>,
    lenient_json: bool,
    tag: &str,
    taken_bases: &std::collections::HashSet<u32>,
    source_dir: Option<&Path>,
) -> Checker {
    let mut import_type_map: HashMap<(String, String), Type> = HashMap::new();
    let mut import_type_decls: HashMap<(String, String), (Vec<String>, Type)> = HashMap::new();
    let mut import_overloads: HashMap<(String, String), Vec<(Type, String)>> = HashMap::new();
    let mut import_module_tags: HashMap<String, String> = HashMap::new();
    let mut import_value_exports: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    let mut import_aliases = HashMap::new();
    let mut import_shared_state: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    for (path, imp_module) in imported_modules {
        let sig = imp_module.signature.clone();
        for name in &sig.value_exports {
            import_value_exports.insert((path.clone(), name.clone()));
        }
        collect_aliases(&mut import_aliases, path, sig.fn_aliases);
        for name in &imp_module.typed.shared_state_exports {
            import_shared_state.insert((path.clone(), name.clone()));
        }
        import_module_tags.insert(path.clone(), sig.module_tag.clone());
        for (name, ty) in sig.exports {
            import_type_map.insert((path.clone(), name), ty);
        }
        for (name, decl) in sig.type_exports {
            import_type_decls.insert((path.clone(), name), decl);
        }
        for (name, members) in sig.overloads {
            import_overloads.insert(
                (path.clone(), name),
                members.into_iter().map(|o| (o.ty, o.symbol)).collect(),
            );
        }
    }
    let mut checker = Checker::new();
    checker.record_expr_types = session.legacy_block_tail;
    checker.legacy_block_tail = session.legacy_block_tail;
    checker.mocked_exports = session.mocked.iter().cloned().collect();
    checker.source_dir = source_dir.map(|d| d.to_string_lossy().into_owned());
    checker.set_module_tag_avoiding(tag.to_string(), taken_bases.iter().copied());
    checker.import_module_tags = import_module_tags;
    checker.seed_foreign_decls(imported_modules.values().flat_map(|t| t.typed.decls.iter()));
    checker.import_types = import_type_map;
    checker.import_overloads = import_overloads;
    checker.import_value_exports = import_value_exports;
    checker.import_aliases = import_aliases;
    checker.import_shared_state = import_shared_state;
    checker.stdlib_export_index = build_stdlib_export_index();
    checker.import_type_decls = import_type_decls;
    // Every import here is a fully-resolved `TypedModule`, so unknown-export validation is safe.
    checker.fully_resolved_import_paths = imported_modules.keys().cloned().collect();
    // The trusted stdlib forwards AnyVal handles into concrete intrinsic/foreign params by
    // design, so it checks AnyVal->concrete leniently (ADR-009). User code does not.
    checker.lenient_json = lenient_json;
    // `lin_*` intrinsics are accessible only to trusted stdlib modules; the LIN_ALLOW_INTRINSICS
    // env var is a test-only escape hatch for the compiler's own intrinsic-exercising fixtures.
    checker.allow_intrinsics = lenient_json || std::env::var_os("LIN_ALLOW_INTRINSICS").is_some();
    checker.protect_import_typevars();
    checker
}

/// Type-check `ast_module` against already-typed imported modules.
/// On success returns the `TypedModule` together with the checker's non-error diagnostics
/// (warnings), which callers may render.
pub fn check_module_with_imports(
    session: &Session,
    ast_module: &Module,
    imported_modules: &std::collections::BTreeMap<String, Arc<CheckedModule>>,
    lenient_json: bool,
    tag: &str,
    taken_bases: &std::collections::HashSet<u32>,
    source_dir: Option<&Path>,
) -> Result<(TypedModule, Vec<lin_common::Diagnostic>), Vec<lin_common::Diagnostic>> {
    let mut checker = importing_checker(session, imported_modules, lenient_json, tag, taken_bases, source_dir);
    let typed = checker.check_module(ast_module)?;
    if checker.record_expr_types {
        *session.expr_types.borrow_mut() = std::mem::take(&mut checker.expr_types);
    }
    // Surface non-error diagnostics (e.g. the streams must-use WARNING) collected during a
    // SUCCESSFUL check — `check_module` only returns `Err` for hard errors, leaving warnings in
    // the checker, which would otherwise be dropped with it. Returned to the caller to render.
    let warnings: Vec<lin_common::Diagnostic> = checker
        .diagnostics()
        .iter()
        .filter(|d| !matches!(d.severity, lin_common::Severity::Error))
        .cloned()
        .collect();
    Ok((typed, warnings))
}

/// Like `check_module_with_imports`, but additionally seeds `seeded` provisional export types
/// (keyed by `(import-path-string, export-name)`) into the checker's `import_types` BEFORE the
/// resolved `imported_modules` signatures. Used by `check_scc` Phase 2 so a cyclic member's
/// cross-module references resolve to a peer's (provisional) inferred type instead of falling back
/// to a fresh TypeVar — the seam that lets unannotated mutual recursion type-check.
pub(super) fn check_module_with_seeded_imports(
    session: &Session,
    ast_module: &Module,
    imported_modules: &std::collections::BTreeMap<String, Arc<CheckedModule>>,
    seeded: &HashMap<(String, String), Type>,
    seeded_types: &HashMap<(String, String), (Vec<String>, Type)>,
    seeded_values: &std::collections::HashSet<(String, String)>,
    seeded_shared: &std::collections::HashSet<(String, String)>,
    peer_tags: &HashMap<String, String>,
    lenient_json: bool,
    tag: &str,
    taken_bases: &std::collections::HashSet<u32>,
    source_dir: Option<&Path>,
) -> Result<(TypedModule, Vec<lin_common::Diagnostic>), Vec<lin_common::Diagnostic>> {
    let mut import_type_map: HashMap<(String, String), Type> = HashMap::new();
    let mut import_type_decls: HashMap<(String, String), (Vec<String>, Type)> = HashMap::new();
    let mut import_overloads: HashMap<(String, String), Vec<(Type, String)>> = HashMap::new();
    let mut import_module_tags: HashMap<String, String> = peer_tags.clone();
    let mut import_value_exports: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    let mut import_aliases = HashMap::new();
    let mut import_shared_state: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    // Already-resolved (acyclic) imports first.
    for (path, imp_module) in imported_modules {
        let sig = imp_module.signature.clone();
        for name in &sig.value_exports {
            import_value_exports.insert((path.clone(), name.clone()));
        }
        collect_aliases(&mut import_aliases, path, sig.fn_aliases);
        for name in &imp_module.typed.shared_state_exports {
            import_shared_state.insert((path.clone(), name.clone()));
        }
        import_module_tags.insert(path.clone(), sig.module_tag.clone());
        for (name, ty) in sig.exports {
            import_type_map.insert((path.clone(), name), ty);
        }
        for (name, decl) in sig.type_exports {
            import_type_decls.insert((path.clone(), name), decl);
        }
        for (name, members) in sig.overloads {
            import_overloads.insert(
                (path.clone(), name),
                members.into_iter().map(|o| (o.ty, o.symbol)).collect(),
            );
        }
    }
    import_value_exports.extend(seeded_values.iter().cloned());
    import_shared_state.extend(seeded_shared.iter().cloned());
    // Provisional peer signatures from within the SCC override/augment the map (a peer is not in
    // `imported_modules` yet, so this is the only source of its type).
    for ((path, name), ty) in seeded {
        import_type_map.insert((path.clone(), name.clone()), ty.clone());
    }
    // Provisional peer TYPE aliases — same role for the type namespace. Without this, a cross-cycle
    // `import { T } from "./peer"` used in type position resolves to "Unknown type 'T'" because the
    // peer module is not in `imported_modules` yet (PERFORMANCE.md § RC follows representation).
    for ((path, name), decl) in seeded_types {
        import_type_decls.insert((path.clone(), name.clone()), decl.clone());
    }
    let mut checker = Checker::new();
    checker.set_module_tag_avoiding(tag.to_string(), scc_taken_generic_bases(tag, taken_bases, peer_tags));
    checker.source_dir = source_dir.map(|d| d.to_string_lossy().into_owned());
    checker.mocked_exports = session.mocked.iter().cloned().collect();
    checker.import_module_tags = import_module_tags;
    checker.seed_foreign_decls(imported_modules.values().flat_map(|t| t.typed.decls.iter()));
    checker.import_types = import_type_map;
    checker.import_overloads = import_overloads;
    checker.import_value_exports = import_value_exports;
    checker.import_aliases = import_aliases;
    checker.import_shared_state = import_shared_state;
    checker.stdlib_export_index = build_stdlib_export_index();
    checker.import_type_decls = import_type_decls;
    // Only the acyclic deps (`imported_modules`) are fully resolved. The seeded SCC peers carry
    // VALUE exports only, so they are deliberately NOT marked fully-resolved — a type import across
    // the cycle must fall back to a TypeVar, not be rejected as "no export".
    checker.fully_resolved_import_paths = imported_modules.keys().cloned().collect();
    checker.lenient_json = lenient_json;
    // `lin_*` intrinsics are accessible only to trusted stdlib modules; the LIN_ALLOW_INTRINSICS
    // env var is a test-only escape hatch for the compiler's own intrinsic-exercising fixtures.
    checker.allow_intrinsics = lenient_json || std::env::var_os("LIN_ALLOW_INTRINSICS").is_some();
    checker.legacy_block_tail = session.legacy_block_tail;
    checker.protect_import_typevars();
    let typed = checker.check_module(ast_module)?;
    let warnings: Vec<lin_common::Diagnostic> = checker
        .diagnostics()
        .iter()
        .filter(|d| !matches!(d.severity, lin_common::Severity::Error))
        .cloned()
        .collect();
    Ok((typed, warnings))
}

/// Build an `export-name -> [module paths]` index across the embedded stdlib, so the checker can
/// suggest the RIGHT module when an `import { x } from "m"` names an `x` that some OTHER stdlib
/// module exports (e.g. `gunzip` lives in `std/compress`, not `std/stream`).
///
/// A simple per-line textual scan: stdlib is canonically formatted, so every export is a line of
/// the form `export val NAME = ...` or `export type NAME ...` (modulo leading whitespace). We take
/// the identifier immediately after `export val `/`export type `.
pub(super) fn build_stdlib_export_index() -> HashMap<String, Vec<String>> {
    static INDEX: std::sync::LazyLock<HashMap<String, Vec<String>>> = std::sync::LazyLock::new(index_stdlib_exports);
    INDEX.clone()
}

fn index_stdlib_exports() -> HashMap<String, Vec<String>> {
    fn ident_after<'a>(rest: &'a str) -> Option<&'a str> {
        let rest = rest.trim_start();
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        if end == 0 {
            None
        } else {
            Some(&rest[..end])
        }
    }

    let mut index: HashMap<String, Vec<String>> = HashMap::new();
    for (module_name, source) in crate::stdlib::MODULES.iter() {
        let module_name: &str = module_name;
        for line in source.lines() {
            let line = line.trim_start();
            let ident = if let Some(rest) = line.strip_prefix("export val ") {
                ident_after(rest)
            } else if let Some(rest) = line.strip_prefix("export type ") {
                ident_after(rest)
            } else {
                None
            };
            if let Some(ident) = ident {
                let entry = index.entry(ident.to_string()).or_default();
                if !entry.iter().any(|m| m.as_str() == module_name) {
                    entry.push(module_name.to_string());
                }
            }
        }
    }
    index
}

/// Closest stdlib module name to `import_path` within `max_dist`, for did-you-mean diagnostics.
pub(super) fn closest_stdlib_module(import_path: &str, max_dist: usize) -> Option<String> {
    lin_common::closest_match(
        import_path,
        crate::stdlib::MODULES.iter().map(|(name, _)| *name),
        max_dist,
    )
    .map(|s| s.to_string())
}
