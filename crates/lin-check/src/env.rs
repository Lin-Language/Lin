use indexmap::IndexMap;
use lin_common::Span;
use crate::types::Type;

#[derive(Debug, Clone)]
pub struct TypeEnv {
    scopes: Vec<Scope>,
    pub type_decls: IndexMap<String, TypeDecl>,
    next_slot: usize,
    next_type_var: u32,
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
    /// The span of the binding site (the name token in val/var/param).
    pub def_span: Option<Span>,
    /// Additional function overloads sharing this name (ADR-014). Empty for the
    /// overwhelming majority of bindings; non-empty only when several functions in
    /// the same scope share a name. The primary signature lives in `ty`/`slot`; each
    /// alternate carries its own slot + (function) type. Distinguished by parameter
    /// types at the call site (`checker/call.rs`).
    pub overloads: Vec<OverloadAlt>,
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
            scopes: vec![Scope {
                bindings: IndexMap::new(),
            }],
            type_decls: IndexMap::new(),
            next_slot: 0,
            next_type_var: 0,
        }
    }

    pub fn push_scope(&mut self) {
        self.scopes.push(Scope {
            bindings: IndexMap::new(),
        });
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

    /// Shadow an existing binding with a narrowed type, reusing the same slot.
    /// Scoped: safe to call after push_scope, undone by pop_scope.
    /// Preserves the original binding's `mutable` flag and records `declared_ty` so that
    /// assignment checking can use the original declared type as the RHS expected type.
    pub fn define_narrowed(&mut self, name: String, narrowed_ty: Type, orig_slot: usize, orig_mutable: bool, orig_declared_ty: Type) {
        let info = VarInfo {
            slot: orig_slot,
            ty: narrowed_ty,
            mutable: orig_mutable,
            narrowed_ty: None,
            declared_ty: Some(orig_declared_ty),
            def_span: None,
            overloads: Vec::new(),
        };
        self.scopes.last_mut().unwrap().bindings.insert(name, info);
    }

    /// After assigning to a flow-narrowed `var`, install a counter-shadow in the **current**
    /// (innermost) scope so subsequent lookups in the same block see the declared type rather
    /// than the stale refinement. `slot`, `orig_mutable`, and `declared_ty` come from the
    /// narrowed binding that `infer_assign` just found.
    pub fn push_post_assign_shadow(&mut self, name: String, declared_ty: Type, slot: usize, orig_mutable: bool) {
        let info = VarInfo {
            slot,
            ty: declared_ty,
            mutable: orig_mutable,
            narrowed_ty: None,
            declared_ty: None,
            def_span: None,
            overloads: Vec::new(),
        };
        self.scopes.last_mut().unwrap().bindings.insert(name, info);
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
            def_span,
            overloads: Vec::new(),
        };
        self.scopes.last_mut().unwrap().bindings.insert(name, info);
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
        let scope = self.scopes.last_mut().unwrap();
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
            def_span,
            overloads: Vec::new(),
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
        for scope in self.scopes.iter_mut().rev() {
            for info in scope.bindings.values_mut() {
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

    pub fn lookup(&self, name: &str) -> Option<&VarInfo> {
        for scope in self.scopes.iter().rev() {
            if let Some(info) = scope.bindings.get(name) {
                return Some(info);
            }
        }
        None
    }

    /// After assigning to a flow-narrowed `var`, replace the narrowing shadow of `slot`'s binding in
    /// EVERY enclosing scope that holds one (not just the innermost): the assignment may have
    /// happened in a nested branch whose scope is popped, leaving the outer refinement stale.
    pub fn widen_narrowing_shadows(&mut self, name: &str, declared_ty: &Type, slot: usize) {
        for scope in self.scopes.iter_mut() {
            if let Some(info) = scope.bindings.get_mut(name) {
                if info.slot == slot && info.declared_ty.is_some() {
                    info.ty = declared_ty.clone();
                    info.declared_ty = None;
                    info.narrowed_ty = None;
                }
            }
        }
    }

    /// Drop every narrowing of the bindings in `slots` (mutable captures that some closure assigns):
    /// a call may run such a closure, so a refinement made before the call no longer holds.
    pub fn widen_narrowings_of_slots(&mut self, slots: &std::collections::HashSet<usize>) {
        for scope in self.scopes.iter_mut() {
            for info in scope.bindings.values_mut() {
                if !slots.contains(&info.slot) {
                    continue;
                }
                info.narrowed_ty = None;
                if let Some(declared) = info.declared_ty.take() {
                    info.ty = declared;
                }
            }
        }
    }

    /// Widen the narrowed bindings a closure body must not rely on (variables the closure assigns,
    /// or that some closure assigns), returning the original bindings for `restore_bindings`.
    pub fn widen_for_closure(
        &mut self,
        names: &std::collections::HashSet<String>,
        slots: &std::collections::HashSet<usize>,
    ) -> Vec<(usize, String, VarInfo)> {
        let mut saved = Vec::new();
        for (i, scope) in self.scopes.iter_mut().enumerate() {
            for (name, info) in scope.bindings.iter_mut() {
                if !info.mutable || !(names.contains(name) || slots.contains(&info.slot)) {
                    continue;
                }
                if info.declared_ty.is_none() && info.narrowed_ty.is_none() {
                    continue;
                }
                saved.push((i, name.clone(), info.clone()));
                info.narrowed_ty = None;
                if let Some(declared) = info.declared_ty.take() {
                    info.ty = declared;
                }
            }
        }
        saved
    }

    pub fn restore_bindings(&mut self, saved: Vec<(usize, String, VarInfo)>) {
        for (i, name, info) in saved {
            if let Some(scope) = self.scopes.get_mut(i) {
                if let Some(slot) = scope.bindings.get_mut(&name) {
                    *slot = info;
                }
            }
        }
    }

    /// Update the declared type of an existing binding (used for forward-declared functions).
    pub fn update_type(&mut self, name: &str, ty: Type) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(info) = scope.bindings.get_mut(name) {
                info.ty = ty;
                return;
            }
        }
    }

    pub fn narrow(&mut self, name: &str, narrowed: Type) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(info) = scope.bindings.get_mut(name) {
                info.narrowed_ty = Some(narrowed);
                return;
            }
        }
    }

    pub fn clear_narrowing(&mut self, name: &str) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(info) = scope.bindings.get_mut(name) {
                info.narrowed_ty = None;
                return;
            }
        }
    }

    pub fn effective_type(&self, name: &str) -> Option<Type> {
        self.lookup(name).map(|info| {
            info.narrowed_ty.clone().unwrap_or_else(|| info.ty.clone())
        })
    }

    pub fn define_type(&mut self, name: String, params: Vec<String>, body: Type) {
        self.type_decls.insert(name, TypeDecl { params, body, id: None });
    }

    /// Define a module-scoped declaration: visible under its local name AND under its unique id
    /// (the payload of `Named` references to it). `local_name` may be an import alias
    /// (`import { Node as LNode }`); the id is the declaring module's.
    pub fn define_type_with_id(&mut self, local_name: String, id: String, params: Vec<String>, body: Type) {
        let decl = TypeDecl { params, body, id: Some(id.clone()) };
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
                TypeDecl { params: params.to_vec(), body: body.clone(), id: Some(id.to_string()) },
            );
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

    /// Look up a name and return the scope index where it lives (0 = global).
    pub fn lookup_with_depth(&self, name: &str) -> Option<(usize, &VarInfo)> {
        for (depth, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(info) = scope.bindings.get(name) {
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
