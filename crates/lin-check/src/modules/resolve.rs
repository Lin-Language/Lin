use std::collections::HashMap;
use std::path::{Path, PathBuf};

use lin_parse::ast::{Module, Stmt};

use super::check::{build_stdlib_export_index, check_module_with_imports, check_module_with_seeded_imports};
use super::graph::{build_import_graph, expr_references_any, tarjan_sccs, ImportGraph, LoadedModule};
use super::{tag_diagnostics, ModuleError, OnError, Session};
use crate::typed_ir::TypedModule;
use crate::types::Type;
use crate::{Checker, ModuleSignature};

/// Compute a module's cache key. Folds in (a) the module's own source bytes, (b) a stable,
/// order-independent fingerprint of every imported module's resolved signature (each import's
/// `ModuleSignature::content_hash()`), and (c) the compiler-version/format salt. Two builds with
/// byte-identical source but a changed import signature produce DIFFERENT keys, so a dependent is
/// never served a `.typed` that was checked against an older version of its imports (the core
/// stale-cache bug). `import_content_hashes` are sorted so the key is independent of import order.
pub(super) fn compute_cache_key(session: &Session, source: &str, tag: &str, import_content_hashes: &[String]) -> String {
    use sha2::{Sha256, Digest};
    let mut sorted: Vec<&String> = import_content_hashes.iter().collect();
    sorted.sort();
    let mut hasher = Sha256::new();
    hasher.update(session.store.salt().as_bytes());
    hasher.update(b"\0tag\0");
    hasher.update(tag.as_bytes());
    hasher.update(b"\0src\0");
    hasher.update(source.as_bytes());
    hasher.update(b"\0imports\0");
    for h in sorted {
        hasher.update(h.as_bytes());
        hasher.update(b"\0");
    }
    format!("{:x}", hasher.finalize())
}

/// The generic type-parameter id ranges of the modules `ids` transitively import (excluding `ids`
/// themselves): the ranges a module (or an import cycle) must avoid. Only these, not every module
/// loaded in this build, so the choice depends on the module's own imports alone, which are part
/// of its cache key (#525 final review).
pub(super) fn transitive_import_bases(
    ids: &[&str],
    graph: &ImportGraph,
    cache: &std::collections::BTreeMap<String, TypedModule>,
) -> std::collections::HashSet<u32> {
    let mut seen: std::collections::HashSet<&str> = ids.iter().copied().collect();
    let mut stack: Vec<&str> = ids.to_vec();
    let mut out = std::collections::HashSet::new();
    while let Some(id) = stack.pop() {
        let Some(m) = graph.modules.get(id) else { continue };
        for d in &m.deps {
            if seen.insert(d.as_str()) {
                if let Some(dm) = graph.modules.get(d.as_str()).and_then(|dm| cache.get(&dm.key)) {
                    out.insert(dm.generic_tv_base);
                }
                stack.push(d.as_str());
            }
        }
    }
    out
}

/// The generic type-parameter id ranges a module of an import cycle must avoid: its transitive
/// imports' (`loaded`), plus its SCC peers' (#525 re-review). Peers are not loaded yet, so their ranges are
/// assigned here deterministically, in tag order, each avoiding the loaded ones and the earlier
/// peers; the walk stops at `tag`, whose own range `set_module_tag_avoiding` then derives the
/// same way.
pub(super) fn scc_taken_generic_bases(
    tag: &str,
    loaded: &std::collections::HashSet<u32>,
    peer_tags: &HashMap<String, String>,
) -> Vec<u32> {
    let mut taken = loaded.clone();
    let mut peers: Vec<&String> = peer_tags.values().collect();
    peers.sort();
    peers.dedup();
    for p in peers {
        if p == tag {
            break;
        }
        let base = Checker::pick_generic_tv_base(p, &taken);
        taken.insert(base);
    }
    taken.into_iter().collect()
}

/// Recursively type-check all imported modules, populating `cache` in dependency order.
/// `import_sources` is populated with (abs_path, source_text) for user-defined (non-stdlib) imports.
///
/// Replaces the old DFS-with-hard-cycle-reject: the import graph is loaded up front, decomposed
/// into strongly-connected components, and each SCC is checked together. A singleton SCC (no
/// self-edge) takes exactly the old per-module path (incl. the `.lin-cache` fast path); a true
/// multi-module cycle is type-checked via `check_scc` so inference flows across the boundary with
/// no userland annotations required (function-reference cycles). Genuine value-init cycles are
/// still rejected with a clean diagnostic.
pub fn pre_resolve_imports_from_ast(
    session: &Session,
    ast_module: &mut Module,
    base_dir: &Path,
    _entry_path: &Path,
    cache: &mut std::collections::BTreeMap<String, TypedModule>,
    order: &mut Vec<String>,
    import_sources: &mut HashMap<String, (String, String)>,
    sources: &mut Vec<(PathBuf, Option<String>)>,
) -> Result<(), ModuleError> {
    let mut graph = ImportGraph { root: base_dir.to_path_buf(), modules: HashMap::new(), order: Vec::new(), spellings: Vec::new() };
    build_import_graph(session, ast_module, base_dir, &_entry_path.display().to_string(), &mut graph)?;
    for (path, identity) in &graph.spellings {
        sources.push((path.clone(), graph.modules.get(identity).map(|m| m.src_text.clone())));
    }
    let sccs = tarjan_sccs(&graph);

    // identity -> content_hash of that module's resolved `ModuleSignature`. Populated as each SCC
    // resolves. Because Tarjan emits SCCs in reverse-topological order (dependencies before
    // dependents), every dependency of a module is already present here by the time we compute that
    // module's cache key — so a dependent's key can fold in its imports' (post-check) content
    // hashes. This is the ordering assumption that makes import-signature-aware keys correct.
    let mut dep_hashes: HashMap<String, String> = HashMap::new();

    for scc in &sccs {
        let is_cycle = scc.len() > 1 || {
            // A singleton is still a cycle if it imports itself.
            let id = &scc[0];
            graph.modules.get(id).map(|m| m.deps.contains(id)).unwrap_or(false)
        };
        let resolved = if is_cycle {
            check_scc(session, scc, &graph, cache, order, import_sources, &mut dep_hashes)
        } else {
            resolve_singleton(session, &scc[0], &graph, cache, order, import_sources, &mut dep_hashes)
        };
        if session.on_error == OnError::Stop {
            resolved?;
        }
    }
    Ok(())
}

/// The cache key for `m`: its own source folded together with the resolved-signature content
/// hashes of every module it imports (looked up from `dep_hashes`, which holds every dependency
/// by the reverse-topological ordering invariant). An import cycle has its own key
/// (`scc_cache_key`).
pub(super) fn module_cache_key(session: &Session, m: &LoadedModule, dep_hashes: &HashMap<String, String>) -> String {
    let import_hashes: Vec<String> = m
        .deps
        .iter()
        .filter_map(|dep| {
            let hash = dep_hashes.get(dep).cloned();
            // Left out: the key says which, so that it is not the key of the check that had it.
            hash.or_else(|| (session.on_error == OnError::Skip).then(|| format!("unresolved {dep}")))
        })
        .collect();
    // `std/process.sourceDir()` bakes the file's directory into the typed module, so a module that
    // uses it must not be served from a cache entry written for another location.
    let src_dir = m.source_dir().filter(|_| m.src_text.contains("sourceDir"));
    let located = src_dir.map(|d| format!("{}\0dir\0{}", m.src_text, d.display()));
    compute_cache_key(session, located.as_deref().unwrap_or(&m.src_text), &m.tag, &import_hashes)
}

/// The cache key of an import cycle. A member's types depend on its peers, so the cycle is one
/// entry: every member's source, identity tag and import path, in the order they are checked, and
/// the signature of every module outside the cycle that any member imports, directly or not.
/// `None` when one of those has no signature to compare, which means the cycle is checked afresh.
pub(super) fn scc_cache_key(
    session: &Session,
    scc: &[String],
    members: &[&LoadedModule],
    graph: &ImportGraph,
    scc_bases: &std::collections::HashSet<u32>,
    dep_hashes: &HashMap<String, String>,
) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut field = |bytes: &[u8]| {
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    field(b"cycle");
    field(session.store.salt().as_bytes());
    for name in ["LIN_ALLOW_INTRINSICS", "LIN_NO_SUM_TAGGED"] {
        field(&[u8::from(std::env::var_os(name).is_some_and(|v| !v.is_empty()))]);
    }
    for m in members {
        field(m.key.as_bytes());
        field(module_cache_key(session, m, &HashMap::new()).as_bytes());
    }
    let mut seen: std::collections::HashSet<&str> = scc.iter().map(String::as_str).collect();
    let mut stack: Vec<&str> = scc.iter().map(String::as_str).collect();
    let mut outside: Vec<(&str, &str)> = Vec::new();
    while let Some(id) = stack.pop() {
        for dep in &graph.modules.get(id)?.deps {
            if seen.insert(dep) {
                stack.push(dep);
                let hash = match dep_hashes.get(dep) {
                    Some(hash) => hash.as_str(),
                    // Left out, as in `module_cache_key`.
                    None if session.on_error == OnError::Skip => "unresolved",
                    None => return None,
                };
                outside.push((&graph.modules.get(dep)?.key, hash));
            }
        }
    }
    outside.sort_unstable();
    for (path, hash) in outside {
        field(path.as_bytes());
        field(hash.as_bytes());
    }
    let mut bases: Vec<u32> = scc_bases.iter().copied().collect();
    bases.sort_unstable();
    for base in bases {
        field(&base.to_le_bytes());
    }
    Some(format!("{:x}", hasher.finalize()))
}

/// Re-register what a fresh check of a cached module would have, and return its signature.
pub(super) fn restore_cached(cached: &TypedModule) -> ModuleSignature {
    // PERFORMANCE.md § Nullable sum children.
    crate::types::Type::restore_sum_aliases(&cached.sum_aliases);
    crate::compat::restore_record_bounds(&cached.record_bounds);
    crate::compat::restore_widened_params(&cached.any_widened);
    let sig = ModuleSignature::from_module(cached);
    // A cached module never re-resolves its `type Name = opaque` declarations (#466).
    sig.register_opaque_ids();
    sig
}

/// Resolve one acyclic module: consult the `.lin-cache`, else type-check it against the already
/// resolved `cache`, then register it under every path string it was imported by. This is the
/// unchanged single-module path, lifted out of the old recursive DFS.
pub(super) fn resolve_singleton(
    session: &Session,
    identity: &str,
    graph: &ImportGraph,
    cache: &mut std::collections::BTreeMap<String, TypedModule>,
    order: &mut Vec<String>,
    import_sources: &mut HashMap<String, (String, String)>,
    dep_hashes: &mut HashMap<String, String>,
) -> Result<(), ModuleError> {
    let m = graph.modules.get(identity).expect("scc member loaded");

    // Cache key folds in this module's source AND the resolved-signature content hashes of its
    // imports, so a changed import signature invalidates this entry even when the source is
    // byte-identical (the stale-cache bug).
    let key = module_cache_key(session, m, dep_hashes);

    let skip = session.on_error == OnError::Skip;
    // Known to fail: not checked again.
    if skip && session.store.load_cycle(&m.base_dir, &key).is_some_and(|c| c.is_empty()) {
        return Ok(());
    }

    // Cache fast path.
    if let Some(cached) = session.store.load(&m.base_dir, &key) {
        // Re-register the sum aliases a fresh check of this module would have (PERFORMANCE.md § Nullable sum children).
        crate::types::Type::restore_sum_aliases(&cached.sum_aliases);
        crate::compat::restore_record_bounds(&cached.record_bounds);
        crate::compat::restore_widened_params(&cached.any_widened);
        let sig = session.store.load_signature(&m.base_dir, &key).unwrap_or_else(|| {
            let sig = ModuleSignature::from_module(&cached);
            session.store.save_signature(&m.base_dir, &key, &sig);
            sig
        });
        // Likewise the opaque-type display registry: a cached module never re-resolves its `type Name = opaque`
        // declarations, so register the ids its signature mentions (#466).
        sig.register_opaque_ids();
        dep_hashes.insert(identity.to_string(), sig.content_hash());
        register_resolved(m, cached, cache, order, import_sources);
        return Ok(());
    }

    let (typed, _warnings) = check_module_with_imports(session, &m.ast, cache, m.is_stdlib, &m.tag, &transitive_import_bases(&[identity], graph, cache), m.source_dir())
        .map_err(|diags| {
            if skip {
                session.store.save_cycle(&m.base_dir, &key, &[]);
            }
            ModuleError::TypeCheck(tag_diagnostics(diags, m.abs_path.as_deref()))
        })?;
    let sig = ModuleSignature::from_module(&typed);
    session.store.save(&m.base_dir, &key, &typed);
    session.store.save_signature(&m.base_dir, &key, &sig);
    dep_hashes.insert(identity.to_string(), sig.content_hash());
    register_resolved(m, typed, cache, order, import_sources);
    Ok(())
}

/// Register a resolved `TypedModule` into `cache`/`order`/`import_sources` under EVERY path string
/// the module was imported by — codegen mangles symbols from the importer's path string, so each
/// distinct spelling needs its own compiled copy (preserving long-standing absolute-vs-relative
/// duplication behaviour).
pub(super) fn register_resolved(
    m: &LoadedModule,
    typed: TypedModule,
    cache: &mut std::collections::BTreeMap<String, TypedModule>,
    order: &mut Vec<String>,
    import_sources: &mut HashMap<String, (String, String)>,
) {
    let path = &m.key;
    if cache.contains_key(path) {
        return;
    }
    if let Some(ap) = &m.abs_path {
        import_sources.entry(path.clone()).or_insert((ap.clone(), m.src_text.clone()));
    }
    order.push(path.clone());
    cache.insert(path.clone(), typed);
}

/// Type-check the members of a true import cycle (a multi-module SCC, or a self-importing module)
/// together, so inference flows across the import boundary without requiring userland annotations.
///
/// Strategy (seed-and-recheck fixed point, Route A.a):
///   1. Phase 1 — check every member with whatever peer signatures are available so far (peers not
///      yet checked fall back to fresh TypeVars at the existing import-binding seam). Extract each
///      member's provisional `ModuleSignature` (this also tells us which peer exports are functions
///      vs. eager values).
///   2. Reject genuine VALUE-init cycles: a top-level non-function `val`/`var` whose initializer
///      reads a peer export that is ITSELF a non-function value is infinite module-init recursion
///      (spec §7.3) and stays a hard error. Binding a peer FUNCTION as a value, or calling one, is
///      fine — function symbols are resolved by name, not recomputed at init.
///   3. Phase 2 — re-check every member with ALL provisional peer signatures seeded into
///      `import_types`. Cross-module calls now resolve to concrete (provisional) types, so an
///      unannotated mutually-recursive function infers correctly.
/// The Phase 2 `TypedModule`s are the ones registered, and cached together (`scc_cache_key`).
pub(super) fn check_scc(
    session: &Session,
    scc: &[String],
    graph: &ImportGraph,
    cache: &mut std::collections::BTreeMap<String, TypedModule>,
    order: &mut Vec<String>,
    import_sources: &mut HashMap<String, (String, String)>,
    dep_hashes: &mut HashMap<String, String>,
) -> Result<(), ModuleError> {
    let members: Vec<&LoadedModule> = scc
        .iter()
        .map(|id| graph.modules.get(id).expect("scc member loaded"))
        .collect();
    // The ranges the cycle's modules must avoid: those of everything the cycle imports.
    let scc_ids: Vec<&str> = scc.iter().map(|s| s.as_str()).collect();
    let scc_bases = transitive_import_bases(&scc_ids, graph, cache);

    let key = scc_cache_key(session, scc, &members, graph, &scc_bases, dep_hashes);
    if let Some(cached) = key.as_deref().and_then(|key| session.store.load_cycle(&members[0].base_dir, key)) {
        if cached.len() == members.len() || session.on_error == OnError::Skip {
            for typed in cached {
                let Some((identity, m)) = scc.iter().zip(&members).find(|(_, m)| m.tag == typed.module_tag) else { continue };
                dep_hashes.insert(identity.clone(), restore_cached(&typed).content_hash());
                register_resolved(m, typed, cache, order, import_sources);
            }
            return Ok(());
        }
    }

    // (1a) Phase 1, sweep A: extract every member's exported TYPE aliases. Functions/values flow
    // through `provisional` (import_types) below; exported `type T = ...` aliases must flow
    // separately into `import_type_decls`, or a cross-cycle `import { T } from "./peer"` used in
    // type position resolves to "Unknown type 'T'" (PERFORMANCE.md § RC follows representation).
    //
    // This is a FIXPOINT, and it harvests type aliases WITHOUT requiring the member's value/function
    // BODIES to type-check (`collect_exported_type_decls`). The body-tolerance matters: a member
    // whose parameter is annotated with a PEER alias used as a MAP (e.g. `(src: ST)` where
    // `type ST = { String: UInt32 }` lives in the peer) cannot type-check its body until that alias
    // is seeded — `ST` would resolve to a placeholder TypeVar, so `src[k] ?? d` reports "left operand
    // is never null". A full `check_module` would surface that body error and abort the SCC before
    // the (perfectly resolvable) alias was ever harvested. The fixpoint also lets an alias that
    // references a PEER's alias resolve: each pass seeds the previous pass's harvest back in, so a
    // dependency chain of length k settles within `members.len()` passes.
    //
    // The harvest must also see each member's ACYCLIC (non-cycle) imported type aliases. A member
    // can annotate its own alias body with a peer-OUTSIDE-the-SCC type — most commonly an
    // index-signature key alias: `type M = { Sid: UInt32 }` where `Sid = String` is imported from a
    // module that is NOT in the cycle (already fully resolved, sitting in `cache`). Those decls are
    // not in `provisional_types` (that map only carries SCC peers), so without seeding them the key
    // `Sid` resolves to a placeholder TypeVar and the index-signature arm cannot prove it is
    // String-keyed — `{ Sid: UInt32 }` then falls back to a fixed-shape RECORD with a field literally
    // named "Sid", and dynamic `m[k]` is rejected. Pre-collect every cached (acyclic) module's
    // exported type decls, keyed by the same import-path-string the cache uses, and layer the
    // provisional SCC peers on top each pass.
    let mut acyclic_type_decls: HashMap<(String, String), (Vec<String>, Type)> = HashMap::new();
    for (path, imp_module) in cache.iter() {
        let sig = ModuleSignature::from_module(imp_module);
        for (name, decl) in sig.type_exports {
            acyclic_type_decls.insert((path.clone(), name), decl);
        }
    }
    // path-string -> module tag for every SCC peer (and each acyclic import), so a peer's imported
    // type keeps the declaring module's identity.
    let mut peer_tags: HashMap<String, String> = HashMap::new();
    for m in &members {
        peer_tags.insert(m.key.clone(), m.tag.clone());
    }
    let mut acyclic_tags: HashMap<String, String> = HashMap::new();
    for (path, imp_module) in cache.iter() {
        acyclic_tags.insert(path.clone(), imp_module.module_tag.clone());
    }
    let mut provisional_types: HashMap<(String, String), (Vec<String>, Type)> = HashMap::new();
    for _pass in 0..members.len().max(1) {
        let before = provisional_types.clone();
        for m in &members {
            let mut checker = Checker::new();
            checker.set_module_tag_avoiding(m.tag.clone(), scc_taken_generic_bases(&m.tag, &scc_bases, &peer_tags));
            checker.seed_foreign_decls(cache.values().flat_map(|t| t.decls.iter()));
            checker.import_module_tags = acyclic_tags.clone();
            checker.import_module_tags.extend(peer_tags.clone());
            // Acyclic imported type aliases first; provisional SCC-peer aliases override them.
            checker.import_type_decls = acyclic_type_decls.clone();
            checker.import_type_decls.extend(provisional_types.clone());
            checker.stdlib_export_index = build_stdlib_export_index();
            checker.allow_intrinsics =
                m.is_stdlib || std::env::var_os("LIN_ALLOW_INTRINSICS").is_some();
            for (name, decl) in checker.collect_exported_type_decls(&m.ast) {
                provisional_types.insert((m.key.clone(), name.clone()), decl.clone());
            }
        }
        // Settle once a pass neither adds a binding nor refines an existing one (an alias that
        // referenced a peer's still-placeholder alias resolves to a more-concrete body on the next
        // pass — that is a content change with no key change, so compare the whole map).
        if provisional_types == before {
            break;
        }
    }

    // (1b) Phase 1, sweep B: re-check each member with the peer TYPE aliases seeded so cross-cycle
    // type annotations (e.g. a param `(t: T)` where `T` is a peer alias) resolve to their REAL
    // structural type rather than the placeholder TypeVar. Only now are the provisional VALUE
    // signatures accurate — a function whose parameter is a peer record must advertise that record
    // (its concrete representation) so callers box/seal the argument consistently with the callee.
    let mut provisional: HashMap<(String, String), Type> = HashMap::new();
    let mut provisional_values: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    let no_values: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    let mut provisional_shared: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    // A member whose body needs a peer's type to check (a `UInt8` constant is not the default
    // `Int32`) is checked again with what the others have published, while that makes progress.
    let mut pending: Vec<&LoadedModule> = members.clone();
    let mut seeded = false;
    loop {
        let (none, mut failed, mut error) = (HashMap::new(), Vec::new(), None);
        for &m in &pending {
            let (seed, values) = if seeded { (&provisional, &provisional_values) } else { (&none, &no_values) };
            let checked = check_module_with_seeded_imports(session, &m.ast, cache, seed, &provisional_types, values, &provisional_shared, &peer_tags, m.is_stdlib, &m.tag, &scc_bases, m.source_dir());
            let typed = match checked {
                Ok((typed, _warnings)) => typed,
                Err(diags) => {
                    error.get_or_insert_with(|| ModuleError::TypeCheck(tag_diagnostics(diags, m.abs_path.as_deref())));
                    failed.push(m);
                    continue;
                }
            };
            let sig = ModuleSignature::from_module(&typed);
            for name in &sig.value_exports {
                provisional_values.insert((m.key.clone(), name.clone()));
            }
            for name in &sig.shared_state_exports {
                provisional_shared.insert((m.key.clone(), name.clone()));
            }
            for (name, ty) in sig.exports {
                // Seed under every path string this member is reached by, so a peer importing it by
                // any spelling finds the provisional type.
                provisional.insert((m.key.clone(), name), ty);
            }
        }
        match error {
            Some(error) if seeded && failed.len() == pending.len() => match session.on_error {
                OnError::Stop => return Err(error),
                OnError::Skip => break,
            },
            None => break,
            Some(_) => {}
        }
        pending = failed;
        seeded = true;
    }
    // A peer's shared-state names reach the members that import it, and through them their own
    // importers: re-check with the names found so far until no member adds one (a chain through the
    // cycle is at most `members.len()` long). Nothing to propagate when no member has any.
    for _ in 0..members.len() {
        if provisional_shared.is_empty() {
            break;
        }
        let before = provisional_shared.len();
        for m in &members {
            let checked = check_module_with_seeded_imports(session, &m.ast, cache, &HashMap::new(), &provisional_types, &no_values, &provisional_shared, &peer_tags, m.is_stdlib, &m.tag, &scc_bases, m.source_dir());
            let typed = match checked {
                Ok((typed, _warnings)) => typed,
                Err(_) if session.on_error == OnError::Skip => continue,
                Err(diags) => return Err(ModuleError::TypeCheck(tag_diagnostics(diags, m.abs_path.as_deref()))),
            };
            for name in &typed.shared_state_exports {
                provisional_shared.insert((m.key.clone(), name.clone()));
            }
        }
        if provisional_shared.len() == before {
            break;
        }
    }

    // (2) Reject value-init cycles, using the Phase 1 signatures to tell function exports (safe to
    // reference — resolved by symbol) from eager value exports (an init-time read that recurses).
    for m in &members {
        // Names imported by THIS module that resolve into the SCC AND name a peer NON-function
        // export — reading one of these at init time is the unbreakable cycle.
        let mut peer_value_imports: std::collections::HashSet<String> = std::collections::HashSet::new();
        for stmt in &m.ast.statements {
            if let Stmt::Import { bindings, path, .. } = stmt {
                // `path` is the canonical key; an SCC peer is a member carrying that key.
                if !members.iter().any(|mm| &mm.key == path) {
                    continue;
                }
                for b in bindings {
                    let key = (path.clone(), b.name.clone());
                    let is_value = provisional_values.contains(&key)
                        || matches!(provisional.get(&key), Some(t) if !matches!(t, Type::Function { .. }));
                    if is_value {
                        peer_value_imports.insert(b.alias.clone().unwrap_or_else(|| b.name.clone()));
                    }
                }
            }
        }
        if peer_value_imports.is_empty() || session.on_error == OnError::Skip {
            continue;
        }
        for stmt in &m.ast.statements {
            let value = match stmt {
                Stmt::Val { value, .. } | Stmt::Var { value, .. } => value,
                _ => continue,
            };
            // A function-literal initializer is lazy — referencing a peer in its BODY is the
            // legitimate mutual-recursion case. Only eager (non-function) initializers can recurse.
            if matches!(value, lin_parse::ast::Expr::Function { .. }) {
                continue;
            }
            if expr_references_any(value, &peer_value_imports) {
                return Err(ModuleError::ImportCycle(format!(
                    "{} (a top-level value initializer reads an imported VALUE from a module that \
                     imports it back — module initialization would recurse forever; break the cycle \
                     by moving the value behind a function, spec §7.3)",
                    scc.join(" <-> ")
                )));
            }
        }
    }

    // (3) Phase 2: re-check each member with the provisional peer signatures merged into the
    // import-type map, so cross-module references resolve to concrete types.
    for (identity, m) in scc.iter().zip(members.iter()) {
        let checked = check_module_with_seeded_imports(session, &m.ast, cache, &provisional, &provisional_types, &provisional_values, &provisional_shared, &peer_tags, m.is_stdlib, &m.tag, &scc_bases, m.source_dir());
        let typed = match checked {
            Ok((typed, _warnings)) => typed,
            Err(_) if session.on_error == OnError::Skip => continue,
            Err(diags) => return Err(ModuleError::TypeCheck(tag_diagnostics(diags, m.abs_path.as_deref()))),
        };
        dep_hashes.insert(identity.clone(), ModuleSignature::from_module(&typed).content_hash());
        register_resolved(m, typed, cache, order, import_sources);
    }
    if let Some(key) = key {
        let checked: Vec<&TypedModule> = members.iter().filter_map(|m| cache.get(&m.key)).collect();
        session.store.save_cycle(&members[0].base_dir, &key, &checked);
    }
    Ok(())
}
