use std::sync::Arc;
use indexmap::IndexMap;
use lin_common::Span;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use crate::types::Type;

#[derive(Debug, Clone)]
pub struct TypeEnv {
    /// Shared between an env and its copies; a scope is copied when one of them first writes to it.
    scopes: Vec<Arc<Scope>>,
    pub type_decls: IndexMap<String, TypeDecl>,
    next_slot: usize,
    next_type_var: u32,
    /// Undo log of narrowings widened in place (`widen_slot`): (scope index, name, previous binding).
    widened: Vec<(usize, String, VarInfo)>,
    /// Every variable the region that `end_branch` last closed widened, narrowed outside it or not.
    pub last_branch_touched: Vec<usize>,
    /// Type nodes the expansion now running has unfolded, and whether any has passed `TYPE_SIZE_LIMIT`.
    pub(crate) budget: ExpansionBudget,
}

/// Atomic only so that the language server can share a checked module's environment between threads.
#[derive(Debug, Default)]
pub(crate) struct ExpansionBudget {
    pub(crate) unfolded: AtomicUsize,
    pub(crate) oversized: AtomicBool,
}

impl Clone for ExpansionBudget {
    fn clone(&self) -> Self {
        ExpansionBudget {
            unfolded: AtomicUsize::new(self.unfolded.load(Relaxed)),
            oversized: AtomicBool::new(self.oversized.load(Relaxed)),
        }
    }
}

#[derive(Debug, Clone)]
struct Scope {
    bindings: IndexMap<String, VarInfo>,
}

#[derive(Debug, Clone)]
pub struct VarInfo {
    pub slot: usize,
    pub ty: Type,
    pub mutable: bool,
    pub narrowed_ty: Option<Type>,
    /// For flow-narrowed shadow bindings (created by `define_narrowed`): the original declared
    /// type of the `var`. `None` for normal bindings. Assignment uses this as the expected type
    /// so `var x: T|Null; if x != null then x = newVal` checks `newVal` against `T|Null`.
    pub declared_ty: Option<Type>,
    /// Types an `is` test has shown an `AnyVal` binding to hold. The binding stays `AnyVal`; these
    /// only let it be passed where one of them is wanted. Ends as a narrowing does.
    pub proven: Vec<Type>,
    /// The span of the binding site (the name token in val/var/param).
    pub def_span: Option<Span>,
    /// Additional function overloads sharing this name (ADR-014). Empty for the
    /// overwhelming majority of bindings; non-empty only when several functions in
    /// the same scope share a name. The primary signature lives in `ty`/`slot`; each
    /// alternate carries its own slot + (function) type. Distinguished by parameter
    /// types at the call site (`checker/call.rs`).
    pub overloads: Vec<OverloadAlt>,
    /// A shadow binding made by a structural `is` test that keeps the value as the same record
    /// (`same_record`). Reads and writes through it go to the stored value.
    pub same_record: bool,
}

/// One alternate in a function overload set (ADR-014). Each alternate is a distinct
/// top-level/local function with its own slot (hence its own FuncId/LLVM symbol).
#[derive(Debug, Clone)]
pub struct OverloadAlt {
    pub slot: usize,
    pub ty: Type,
    pub def_span: Option<Span>,
}

#[derive(Debug, Clone)]
pub struct TypeDecl {
    pub params: Vec<String>,
    pub body: Type,
    /// The declaration's module-qualified identity (`Name@<module-tag>`), the payload every
    /// `Type::Named` cycle reference to this declaration carries. `None` for declarations that are
    /// not module-scoped (generic-parameter placeholders, tag-less checkers such as unit tests and
    /// the LSP), whose identity is just their bare name.
    pub id: Option<String>,
    /// The body with every reference to a declaration of its module left `Named`. Set for a declaration that
    /// reaches a group of mutually recursive ones: unfolding starts from this, never from `body`, so nothing
    /// already unfolded is unfolded again (COMPILER.md § Type size limit).
    pub one_level: Option<Type>,
}

impl TypeDecl {
    /// What an unfolding of this declaration starts from.
    pub fn unfolds_from(&self) -> &Type {
        // A declaration still standing as its own placeholder has not been resolved yet, and its
        // name stays `Named` wherever it is met until it is.
        let unresolved = matches!(&self.body, Type::Named(n) if Some(n) == self.id.as_ref());
        match &self.one_level {
            Some(one_level) if !unresolved => one_level,
            _ => &self.body,
        }
    }
}

impl Default for TypeEnv {
    fn default() -> Self {
        Self::new()
    }
}

impl TypeEnv {
    /// A scope-less env holding only type declarations: enough for `lookup_type` / structural
    /// compat queries (the LSP keeps this instead of the checker's full env).
    pub fn from_type_decls(type_decls: IndexMap<String, TypeDecl>) -> Self {
        let mut env = Self::new();
        env.type_decls = type_decls;
        env
    }

    pub fn new() -> Self {
        Self {
            scopes: vec![Arc::new(Scope {
                bindings: IndexMap::new(),
            })],
            type_decls: IndexMap::new(),
            next_slot: 0,
            next_type_var: 0,
            widened: Vec::new(),
            last_branch_touched: Vec::new(),
            budget: Default::default(),
        }
    }

    pub fn push_scope(&mut self) {
        self.scopes.push(Arc::new(Scope {
            bindings: IndexMap::new(),
        }));
    }

    /// Whether the innermost scope binds `name`.
    pub fn binds_in_current_scope(&self, name: &str) -> bool {
        self.scopes.last().is_some_and(|s| s.bindings.contains_key(name))
    }

    pub fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    /// Drop scopes until `self.scopes.len() == len`. Used to roll back the scope stack after a
    /// discarded SPECULATIVE type-check whose nested `infer_function` `?`-ed out mid-body and
    /// left unbalanced pushed scopes (see `Checker::restore_checker_state`). Never grows.
    pub fn truncate_scopes(&mut self, len: usize) {
        if self.scopes.len() > len {
            self.scopes.truncate(len);
        }
    }

    pub fn define(&mut self, name: String, ty: Type, mutable: bool) -> usize {
        self.define_at(name, ty, mutable, None)
    }

    /// A recursive list or map alias written out one level: the value is that container, so a rule
    /// that matches on a type's shape must see it. A record alias stays `Named`, which is how a
    /// recursive record's value is held.
    fn written_out_container(&self, ty: Type) -> Type {
        let Type::Named(ref n) = ty else { return ty };
        match crate::resolve::expand_declaration(&Type::Named(n.clone()), self, &mut Default::default()) {
            Ok(body @ (Type::Map { .. } | Type::Array(_))) => body,
            _ => ty,
        }
    }

    /// Shadow an existing binding with a narrowed type, reusing the same slot.
    /// Scoped: safe to call after push_scope, undone by pop_scope.
    /// Preserves the original binding's `mutable` flag and records `declared_ty` so that
    /// assignment checking can use the original declared type as the RHS expected type.
    pub fn define_narrowed(&mut self, name: String, narrowed_ty: Type, orig_slot: usize, orig_mutable: bool, orig_declared_ty: Type) {
        let narrowed_ty = self.written_out_container(narrowed_ty);
        let info = VarInfo {
            slot: orig_slot,
            ty: narrowed_ty,
            mutable: orig_mutable,
            narrowed_ty: None,
            declared_ty: Some(orig_declared_ty),
            proven: Vec::new(),
            def_span: None,
            overloads: Vec::new(),
            same_record: false,
        };
        self.innermost().bindings.insert(name, info);
    }

    /// Shadow `name` with the same type, recording what an `is` test has proven of its value.
    pub fn define_proven(&mut self, name: &str, types: impl Iterator<Item = Type>) {
        let Some(old) = self.lookup(name) else { return };
        let mut info = old.clone();
        info.declared_ty = Some(info.declared_ty.unwrap_or_else(|| info.ty.clone()));
        info.proven.extend(types);
        self.innermost().bindings.insert(name.to_string(), info);
    }

    /// Mark the binding `name` (the innermost one) as kept as the same record by a structural `is` test.
    pub fn mark_same_record(&mut self, name: &str) {
        if let Some(info) = self.binding_mut(name) {
            info.same_record = true;
        }
    }

    /// Widen every narrowing of the variable in `slot` back to its declared type, in every scope,
    /// recording what changed so `end_branch` can undo it for a sibling branch.
    pub fn widen_slot(&mut self, slot: usize) {
        for (idx, scope) in self.scopes.iter_mut().enumerate() {
            if !scope.bindings.values().any(|i| i.slot == slot && i.declared_ty.is_some()) {
                continue;
            }
            for (name, info) in Arc::make_mut(scope).bindings.iter_mut() {
                if info.slot != slot {
                    continue;
                }
                let Some(declared) = info.declared_ty.clone() else { continue };
                if info.ty == declared && info.proven.is_empty() {
                    continue;
                }
                self.widened.push((idx, name.clone(), info.clone()));
                info.ty = declared;
                info.proven.clear();
            }
        }
    }

    pub fn widen_slots<'a>(&mut self, slots: impl IntoIterator<Item = &'a usize>) {
        for s in slots {
            self.widen_slot(*s);
        }
    }

    /// Each variable declared `AnyVal` that a test has narrowed or proven, with the types it is taken
    /// to have.
    pub fn anyval_narrowings(&self) -> Vec<(usize, Vec<Type>)> {
        let mut out = Vec::new();
        for scope in &self.scopes {
            for info in scope.bindings.values() {
                if !info.declared_ty.as_ref().is_some_and(Type::is_any_val) {
                    continue;
                }
                let mut types = info.proven.clone();
                if !info.ty.is_any_val() {
                    types.push(info.ty.clone());
                }
                if !types.is_empty() {
                    out.push((info.slot, types));
                }
            }
        }
        out
    }

    /// Position in the undo log; pass to `end_branch` after checking a conditionally-run region.
    pub fn flow_mark(&self) -> usize {
        self.widened.len()
    }

    /// Finish a conditionally-run region (an `if`/`match` arm, the right side of `&&`/`||`/`??`)
    /// entered when the scope stack had `depth` scopes: undo every widening it made so sibling
    /// regions start from the same facts, and return the variables it widened that were narrowed
    /// outside it, for the caller to widen at the join.
    pub fn end_branch(&mut self, mark: usize, depth: usize) -> Vec<usize> {
        let mut killed = Vec::new();
        self.last_branch_touched.clear();
        let entries: Vec<_> = self.widened.drain(mark..).collect();
        for (idx, name, old) in entries.into_iter().rev() {
            self.last_branch_touched.push(old.slot);
            if idx < depth {
                killed.push(old.slot);
                if let Some(scope) = self.scopes.get_mut(idx) {
                    Arc::make_mut(scope).bindings.insert(name, old);
                }
            }
        }
        killed
    }

    /// Undo every widening since `mark` without reporting it.
    pub fn undo_to(&mut self, mark: usize) {
        let depth = self.scopes.len();
        self.end_branch(mark, depth);
    }

    /// The narrowing shadows of mutable variables currently in scope: (name, slot).
    pub fn narrowed_vars(&self) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = Vec::new();
        for scope in &self.scopes {
            for (name, info) in &scope.bindings {
                if info.mutable && info.declared_ty.as_ref().is_some_and(|d| *d != info.ty || !info.proven.is_empty()) && !out.iter().any(|(_, s)| *s == info.slot) {
                    out.push((name.clone(), info.slot));
                }
            }
        }
        out
    }

    /// Scope index of the declaration of the variable in `slot`: the outermost scope that binds it, as a
    /// narrowing shadow sits in that scope or inside it (in it, it takes the declaration's place).
    pub fn decl_depth(&self, slot: usize) -> Option<usize> {
        self.scopes.iter().position(|sc| sc.bindings.values().any(|i| i.slot == slot))
    }

    pub fn define_at(&mut self, name: String, ty: Type, mutable: bool, def_span: Option<Span>) -> usize {
        let slot = self.next_slot;
        self.next_slot += 1;
        let info = VarInfo {
            slot,
            ty,
            mutable,
            narrowed_ty: None,
            declared_ty: None,
            proven: Vec::new(),
            def_span,
            overloads: Vec::new(),
            same_record: false,
        };
        self.innermost().bindings.insert(name, info);
        slot
    }

    /// Register a function overload (ADR-014). If `name` already binds a function in the
    /// CURRENT (innermost) scope, append `ty` as an additional overload sharing that name and
    /// return its fresh slot. Otherwise behave exactly like `define` (first definition →
    /// primary binding). Only ever called from the function pre-scan, so both the existing
    /// binding (if any) and `ty` are function types.
    ///
    /// Returns `(slot, is_duplicate)`. `is_duplicate` is true when an existing overload already
    /// has identical parameter types — the caller turns that into a diagnostic (the return type
    /// can never disambiguate, §14.6).
    pub fn define_fn_overload(&mut self, name: String, ty: Type, def_span: Option<Span>) -> (usize, bool) {
        let slot = self.next_slot;
        self.next_slot += 1;
        let scope = self.innermost();
        if let Some(existing) = scope.bindings.get_mut(&name) {
            // Only extend an existing *function* binding into an overload set. A non-function
            // binding of the same name in this scope is overwritten (ordinary shadowing) below.
            if matches!(existing.ty, Type::Function { .. }) {
                let new_params = fn_param_types(&ty);
                let dup = std::iter::once(&existing.ty)
                    .chain(existing.overloads.iter().map(|o| &o.ty))
                    .any(|t| fn_param_types(t) == new_params);
                existing.overloads.push(OverloadAlt { slot, ty, def_span });
                return (slot, dup);
            }
        }
        let info = VarInfo {
            slot,
            ty,
            mutable: false,
            narrowed_ty: None,
            declared_ty: None,
            proven: Vec::new(),
            def_span,
            overloads: Vec::new(),
            same_record: false,
        };
        scope.bindings.insert(name, info);
        (slot, false)
    }

    /// True when `name` resolves to a function overload set (≥2 signatures).
    pub fn is_overloaded(&self, name: &str) -> bool {
        self.lookup(name).is_some_and(|info| !info.overloads.is_empty())
    }

    /// All function overloads bound to `name` in the nearest scope that defines it, as
    /// `(slot, function_type)` pairs (primary first, then alternates in definition order).
    /// Returns an empty vec when `name` is unbound.
    pub fn overload_candidates(&self, name: &str) -> Vec<(usize, Type)> {
        match self.lookup(name) {
            Some(info) => std::iter::once((info.slot, info.ty.clone()))
                .chain(info.overloads.iter().map(|o| (o.slot, o.ty.clone())))
                .collect(),
            None => Vec::new(),
        }
    }

    /// Update the type of the overload entry (primary or alternate) identified by `slot`.
    pub fn update_overload_type(&mut self, slot: usize, ty: Type) {
        let holds = |i: &VarInfo| i.slot == slot || i.overloads.iter().any(|a| a.slot == slot);
        if let Some(scope) = self.scopes.iter_mut().rev().find(|s| s.bindings.values().any(holds)) {
            for info in Arc::make_mut(scope).bindings.values_mut() {
                if info.slot == slot {
                    info.ty = ty;
                    return;
                }
                for alt in info.overloads.iter_mut() {
                    if alt.slot == slot {
                        alt.ty = ty;
                        return;
                    }
                }
            }
        }
    }

    fn innermost(&mut self) -> &mut Scope {
        Arc::make_mut(self.scopes.last_mut().unwrap())
    }

    /// The innermost binding of `name`, to be written.
    fn binding_mut(&mut self, name: &str) -> Option<&mut VarInfo> {
        let scope = self.scopes.iter_mut().rev().find(|s| s.bindings.contains_key(name))?;
        Arc::make_mut(scope).bindings.get_mut(name)
    }

    pub fn lookup(&self, name: &str) -> Option<&VarInfo> {
        for scope in self.scopes.iter().rev() {
            if let Some(info) = scope.bindings.get(name) {
                return Some(info);
            }
        }
        None
    }

    /// Update the declared type of an existing binding (used for forward-declared functions).
    pub fn update_type(&mut self, name: &str, ty: Type) {
        if let Some(info) = self.binding_mut(name) {
            info.ty = ty;
        }
    }

    pub fn narrow(&mut self, name: &str, narrowed: Type) {
        if let Some(info) = self.binding_mut(name) {
            info.narrowed_ty = Some(narrowed);
        }
    }

    pub fn clear_narrowing(&mut self, name: &str) {
        if let Some(info) = self.binding_mut(name) {
            info.narrowed_ty = None;
        }
    }

    pub fn effective_type(&self, name: &str) -> Option<Type> {
        self.lookup(name).map(|info| {
            info.narrowed_ty.clone().unwrap_or_else(|| info.ty.clone())
        })
    }

    pub fn define_type(&mut self, name: String, params: Vec<String>, body: Type) {
        self.type_decls.insert(name, TypeDecl { params, body, id: None, one_level: None });
    }

    /// Define a module-scoped declaration: visible under its local name AND under its unique id
    /// (the payload of `Named` references to it). `local_name` may be an import alias
    /// (`import { Node as LNode }`); the id is the declaring module's.
    pub fn define_type_with_id(&mut self, local_name: String, id: String, params: Vec<String>, body: Type) {
        let one_level = self.type_decls.get(&id).and_then(|d| d.one_level.clone());
        let decl = TypeDecl { params, body, id: Some(id.clone()), one_level };
        if local_name != id {
            self.type_decls.insert(local_name, decl.clone());
        }
        self.type_decls.insert(id, decl);
    }

    /// Make a declaration made by ANOTHER module reachable by its id only (no local name): a
    /// `Named(id)` reference can reach this module through a re-export or an imported function's
    /// signature without the declaring module being imported by name. Never overwrites a
    /// declaration the module already has under that id.
    pub fn define_foreign_decl(&mut self, id: &str, params: &[String], body: &Type) {
        if !self.type_decls.contains_key(id) {
            self.type_decls.insert(
                id.to_string(),
                TypeDecl { params: params.to_vec(), body: body.clone(), id: Some(id.to_string()), one_level: None },
            );
        }
    }

    /// Every name and id of a declaration that has a one-level body.
    pub fn names_with_one_level_body(&self) -> std::collections::HashSet<String> {
        self.type_decls.iter().filter(|(_, d)| d.one_level.is_some()).map(|(name, _)| name.clone()).collect()
    }

    pub fn set_one_level_body(&mut self, local_name: &str, id: &str, body: &Type) {
        for name in [local_name, id] {
            if let Some(decl) = self.type_decls.get_mut(name) {
                decl.one_level = Some(body.clone());
            }
        }
    }

    pub fn lookup_type(&self, name: &str) -> Option<&TypeDecl> {
        self.type_decls.get(name)
    }

    /// The identity a `Named` reference to `name` must carry: the declaration's id, or the bare
    /// name for declarations without one (generic params, tag-less checkers).
    pub fn canonical_type_key(&self, name: &str) -> String {
        match self.lookup_type(name) {
            Some(TypeDecl { id: Some(id), .. }) => id.clone(),
            _ => name.to_string(),
        }
    }

    pub fn fresh_type_var(&mut self) -> Type {
        let id = self.next_type_var;
        self.next_type_var += 1;
        Type::TypeVar(id)
    }

    pub fn next_slot(&self) -> usize {
        self.next_slot
    }

    /// Returns how many scopes are currently on the stack.
    pub fn scope_depth(&self) -> usize {
        self.scopes.len()
    }

    /// Look up a name and return the scope index where it lives (0 = global). A flow-narrowing
    /// shadow reports the scope of the declaration it narrows, since the variable still lives there.
    pub fn lookup_with_depth(&self, name: &str) -> Option<(usize, &VarInfo)> {
        for (depth, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(info) = scope.bindings.get(name) {
                let depth = if info.declared_ty.is_some() { self.decl_depth(info.slot).unwrap_or(depth) } else { depth };
                return Some((depth, info));
            }
        }
        None
    }

    /// Return all visible binding names across all scopes.
    pub fn all_names(&self) -> Vec<&str> {
        let mut names = Vec::new();
        for scope in &self.scopes {
            for key in scope.bindings.keys() {
                names.push(key.as_str());
            }
        }
        names
    }
}

/// The parameter types of a function type, or an empty vec for a non-function. Used by the
/// overload machinery (ADR-014).
fn fn_param_types(ty: &Type) -> Vec<Type> {
    match ty {
        Type::Function { params, .. } => params.clone(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod decl_scope_tests {
    use super::*;

    /// #295 review (2): declarations live in the env that defined them (or were seeded into), not in
    /// a process-wide table. A long-lived process (the LSP) therefore frees them with the env, and
    /// one analysis can never see another's.
    #[test]
    fn declarations_are_scoped_to_their_env() {
        let mut a = TypeEnv::new();
        a.define_type_with_id("Node".into(), "Node@abc".into(), Vec::new(), Type::Int32);
        assert!(a.lookup_type("Node").is_some());
        assert!(a.lookup_type("Node@abc").is_some());
        assert_eq!(a.canonical_type_key("Node"), "Node@abc");
        let b = TypeEnv::new();
        assert!(b.lookup_type("Node@abc").is_none());
        assert!(b.lookup_type("Node").is_none());
    }

    #[test]
    fn foreign_decls_are_reachable_by_id_only_and_never_overwrite() {
        let mut env = TypeEnv::new();
        env.define_foreign_decl("T@1", &[], &Type::Int32);
        assert!(env.lookup_type("T@1").is_some());
        assert!(env.lookup_type("T").is_none());
        env.define_foreign_decl("T@1", &[], &Type::Str);
        assert!(matches!(env.lookup_type("T@1").unwrap().body, Type::Int32));
    }
}

#[cfg(test)]
mod copy_tests {
    use super::TypeEnv;
    use crate::types::Type;

    #[test]
    fn a_write_to_a_copy_of_an_env_leaves_the_original() {
        let mut env = TypeEnv::new();
        let slot = env.define("x".to_string(), Type::Int32, false);
        env.push_scope();
        let mut copy = env.clone();
        copy.narrow("x", Type::Str);
        copy.update_type("x", Type::Bool);
        copy.define("y".to_string(), Type::Str, false);
        copy.update_overload_type(slot, Type::Null);
        assert_eq!(env.effective_type("x"), Some(Type::Int32));
        assert_eq!(env.effective_type("y"), None);
        assert_eq!(copy.effective_type("x"), Some(Type::Str));
        env.narrow("x", Type::Float64);
        assert_eq!(copy.effective_type("x"), Some(Type::Str));
    }
}
