use lin_common::{Diagnostic, Span};
use lin_parse::ast::{Expr, Stmt};

use super::Checker;
use super::helpers::{empty_literal_kind, is_legal_ffi_type};
use crate::resolve::resolve_type_spanned;
use crate::typed_ir::*;
use crate::types::Type;

/// Build the unique LLVM symbol for one member of a function overload set (ADR-014):
/// `base$<param-type-tokens>_<slot>`. The trailing slot guarantees uniqueness regardless of the
/// token encoder; the type tokens make IR dumps / coverage readable. `$` is not a legal Lin
/// identifier character, so this never collides with a user-written name.
fn overload_symbol(base: &str, params: &[Type], slot: usize) -> String {
    let sanitize = |s: &str| -> String {
        s.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect()
    };
    let tokens = if params.is_empty() {
        "void".to_string()
    } else {
        params.iter().map(|p| sanitize(&p.to_string())).collect::<Vec<_>>().join("_")
    };
    format!("{}${}_{}", base, tokens, slot)
}

impl Checker {
    /// Build the diagnostic for `import { name } from "path"` where `path` is a resolved module
    /// that does not export `name`. Prefers a cross-module suggestion (another module that DOES
    /// export `name`), falling back to a within-module did-you-mean for a likely typo.
    fn unknown_import_diagnostic(&self, path: &str, name: &str, span: Span) -> Diagnostic {
        let mut help_lines: Vec<String> = Vec::new();

        // CROSS-MODULE: which OTHER modules export this exact name?
        // Source 1: the stdlib export index (covers stdlib modules not necessarily imported here).
        // Source 2: the live import_types map (covers any resolved module, stdlib or local).
        let mut other_modules: Vec<String> = Vec::new();
        if let Some(mods) = self.stdlib_export_index.get(name) {
            for m in mods {
                if m != path {
                    other_modules.push(m.clone());
                }
            }
        }
        for (p, n) in self.import_types.keys() {
            if n == name && p != path && !other_modules.contains(p) {
                other_modules.push(p.clone());
            }
        }
        other_modules.sort();
        other_modules.dedup();
        for m in &other_modules {
            help_lines.push(format!("`{}` is exported by \"{}\"", name, m));
        }

        // WITHIN-MODULE: only if no cross-module match — suggest a near-miss export of `path`.
        // Candidates are both value AND type exports of `path` (a typo'd `import { Vec2 }` should
        // still find the `export type Vec2` it meant).
        if help_lines.is_empty() {
            let mut candidates: Vec<&str> = self
                .import_types
                .keys()
                .chain(self.import_type_decls.keys())
                .filter(|(p, _)| p == path)
                .map(|(_, n)| n.as_str())
                .collect();
            candidates.sort_unstable();
            if let Some(s) = lin_common::closest_match(name, candidates.into_iter(), 3) {
                help_lines.push(format!("did you mean `{}`?", s));
            }
        }

        let diag = Diagnostic::error(
            span,
            format!("module \"{}\" has no export `{}`", path, name),
        );
        if help_lines.is_empty() {
            diag
        } else {
            diag.with_help(help_lines.join("\n"))
        }
    }

    /// `check_stmt`, appending the statement AND any trailing statements it queued (nested
    /// destructuring sub-patterns) to `out`, in order.
    pub(crate) fn check_stmt_into(&mut self, stmt: &Stmt, out: &mut Vec<TypedStmt>) -> Result<(), Diagnostic> {
        let log_mark = self.closure_log.len();
        let checked = self.check_stmt(stmt);
        self.sweep_closure_log(log_mark);
        match checked {
            Ok(ts) => {
                out.push(ts);
                out.append(&mut self.trailing_stmts);
                Ok(())
            }
            Err(d) => {
                self.trailing_stmts.clear();
                Err(d)
            }
        }
    }

    /// The statements of a destructuring: the conversion of its value, when it has one, then the
    /// pattern's reads and the nested patterns'.
    fn after_conversion(&mut self, converted: Option<TypedStmt>, destructure: TypedStmt, mut extra: Vec<TypedStmt>) -> TypedStmt {
        match converted {
            Some(first) => {
                extra.insert(0, destructure);
                self.trailing_stmts = extra;
                first
            }
            None => {
                self.trailing_stmts = extra;
                destructure
            }
        }
    }

    pub(crate) fn check_stmt(&mut self, stmt: &Stmt) -> Result<TypedStmt, Diagnostic> {
        match stmt {
            Stmt::Val {
                pattern,
                type_ann,
                value,
                span,
                ..
            } => {
                if let (None, Expr::Ident(_, sp)) = (type_ann, value) { self.rec_keep.insert(sp.start); }
                let mix = std::mem::take(&mut self.local_mix);
                let alias_written = std::mem::take(&mut self.alias_written);
                if let (None, Expr::Ident(src, src_span), lin_parse::ast::Pattern::Ident(vname, name_span)) = (type_ann, value, pattern) {
                    if let Some(stmt) = self.boxed_alias(src, *src_span, vname, *name_span, *span, alias_written) {
                        return Ok(stmt);
                    }
                }
                let expected = type_ann
                    .as_ref()
                    .map(|t| resolve_type_spanned(t, &self.env))
                    .transpose()
                    .map_err(|(s, e, help)| {
                        let d = Diagnostic::error(s, e);
                        if let Some(h) = help { d.with_help(h) } else { d }
                    })?;

                // Extract the binding name for function name propagation (TCO, direct calls).
                let binding_name = match pattern {
                    lin_parse::ast::Pattern::Ident(n, _) => Some(n.as_str()),
                    _ => None,
                };

                // Phase 4.5b: an INTERMEDIATE `val result = lin_array_allocate(n)` inside a
                // combinator whose declared return is `Array(elem)`. `infer_function` set
                // `array_alloc_elem_hint = Some((result, elem))` for exactly this binding. Check
                // the fresh allocation against `Array(elem)` so its AnyVal-wildcard element type is
                // refined to the declared element (the generic param `U`). Monomorphization then
                // pins `Array(U)` to a concrete `Array(Int32)` and codegen emits a flat allocation
                // matching the flat reader. Gated to the allocation intrinsic (see the helper).
                // Double-gate on the value here too (the hint name was matched syntactically in
                // `infer_function`, but a nested non-function block could re-bind the same name to
                // a non-alloc value; never retype that). Only a direct `lin_array_allocate(..)`
                // call is refined.
                let value_is_array_allocate = matches!(
                    value,
                    Expr::Call { func, .. } if matches!(func.as_ref(), Expr::Ident(n, _) if n == "lin_array_allocate")
                );
                let alloc_hint_elem = match (binding_name, &self.array_alloc_elem_hint) {
                    (Some(name), Some((hint_name, elem)))
                        if name == hint_name && expected.is_none() && value_is_array_allocate =>
                    {
                        Some(Type::Array(Box::new(elem.clone())))
                    }
                    _ => None,
                };

                // ADR-019: only a TypeVar-free WRITTEN annotation lets the monomorphizer re-widen the
                // value (decided here, once, so a re-substituted body can't re-trigger it).
                let annotated_concrete = expected.as_ref().map_or(false, |t| !t.contains_type_var());
                let mut typed_value = match (value, binding_name) {
                    (Expr::Function { type_params, params, return_type, body, span, .. }, Some(name)) => {
                        // ADR-018: a function literal bound to a function-TYPE annotation is
                        // checked AGAINST it (as `var` is): unannotated params take the annotation's
                        // types, the return is checked against the annotation's, and the emitted
                        // function takes the annotation's signature (the binding's type).
                        let sig = match (&expected, type_ann) {
                            (Some(Type::Function { params: ep, ret: er, .. }), Some(ann))
                                if !super::fn_annotation_is_opaque(ann, ep, er) => Some((ep.clone(), (**er).clone())),
                            _ => None,
                        };
                        if sig.is_some() && !type_params.is_empty() {
                            return Err(Diagnostic::error(
                                *span,
                                "a generic function literal cannot be bound to a concrete function type annotation",
                            ).with_help("drop the annotation (the generic function infers its own type) or make the literal non-generic".to_string()));
                        }
                        let typed = self.infer_function(type_params, params, return_type, body, *span, Some(name), sig.as_ref().map(|(p, r)| (p.as_slice(), r)))?;
                        // A function literal must not widen to `AnyVal` (as a named function must not: `compat`'s
                        // Function -> AnyVal rule): called back through the `AnyVal` its arguments are never checked
                        // against the signature (#468, #473).
                        if expected.as_ref().is_some_and(|t| t.is_any_val()) && matches!(typed.ty(), Type::Function { .. }) {
                            return Err(Diagnostic::error(
                                value.span(),
                                format!("Expected type AnyVal, got {}", typed.ty()),
                            ).with_help("annotate the binding with the function type, or drop the annotation".to_string()));
                        }
                        typed
                    }
                    _ => {
                        if let Some(ref hint_ty) = alloc_hint_elem {
                            self.check_expr(value, hint_ty)?
                        } else if let Some(ref expected_ty) = expected {
                            self.check_declared(value, expected_ty)?
                        } else {
                            // No annotation and no allocation hint: this is the genuinely
                            // evidence-free position. A bare `[]`/`{}` here has no element/value
                            // type to fix, so require an annotation rather than inferring the
                            // degenerate `Array(Never)` / empty-record type (ADR-012).
                            if let Some(kind) = empty_literal_kind(value) {
                                return Err(Diagnostic::error(value.span(), kind.message()));
                            }
                            self.infer_local_initialiser(value, &mix)?.0
                        }
                    }
                };

                // Propagate binding name into the TypedExpr::Function so codegen
                // can forward-declare and recognize it.
                if let (TypedExpr::Function { ref mut name, .. }, Some(pat_name)) =
                    (&mut typed_value, binding_name)
                {
                    if name.is_none() {
                        *name = Some(pat_name.to_string());
                    }
                }

                // `val f: Function = <literal>`: the opaque `Function` annotation carries no
                // signature to honour, so the binding takes the literal's own (more precise)
                // function type — callers then call it with its real parameter types (ADR-018).
                let opaque_fn_literal = matches!(
                    (value, &expected, type_ann),
                    (Expr::Function { .. }, Some(Type::Function { params: ep, ret: er, .. }), Some(ann))
                        if super::fn_annotation_is_opaque(ann, ep, er)
                ) && binding_name.is_some();
                // Only when the literal's type is fully determined (every param annotated and
                // solved): a literal with unannotated params keeps the opaque `Function` binding,
                // as before, so `val id: Function = (x) => x` stays callable at any type.
                let ty = if opaque_fn_literal
                    && matches!(typed_value, TypedExpr::Function { .. })
                    && !typed_value.ty().contains_type_var()
                {
                    typed_value.ty()
                } else {
                    expected.unwrap_or_else(|| typed_value.ty())
                };

                // Object/array destructuring: bind each field/element to its own slot
                // by emitting a Destructure statement that codegen handles properly.
                self.require_destructurable(pattern, &ty, *span)?;
                // A destructuring annotation converts the value exactly as `val w: T = a` does: bind it
                // under the written type first and take the pattern apart from that.
                let mut converted = None;
                if type_ann.is_some()
                    && matches!(pattern, lin_parse::ast::Pattern::Object(..) | lin_parse::ast::Pattern::Array(..))
                    && typed_value.ty() != ty
                {
                    let slot = self.env.define("__destr_src".to_string(), ty.clone(), false);
                    let read = TypedExpr::LocalGet { slot, ty: ty.clone(), span: value.span() };
                    let value = std::mem::replace(&mut typed_value, read);
                    converted = Some(TypedStmt::Val {
                        slot,
                        name: None,
                        value,
                        ty: ty.clone(),
                        annotated: annotated_concrete,
                        span: *span,
                    });
                }
                match pattern {
                    lin_parse::ast::Pattern::Object(fields, obj_rest, _) => {
                        self.reject_object_pattern_on_int_map(&ty, !fields.is_empty(), *span)?;
                for f in fields.iter() {
                    if let Some(vp) = &f.value_pattern {
                        self.diagnostics.push(Diagnostic::error(
                            vp.span(),
                            "literal value patterns are only allowed in `match`/`is` patterns; a destructuring binding must always match".to_string(),
                        ));
                    }
                }
                        // #82: a string-map scrutinee is recorded alias-peeled so lowering sees the Map.
                        let ty = self.string_map_peeled(&ty).map(|(p, _)| p).unwrap_or(ty);
                        // First store the whole object in a temp slot.
                        let obj_slot = self.env.define("__destr_obj".to_string(), ty.clone(), false);
                        let mut typed_fields = Vec::new();
                        let mut nested: Vec<(usize, lin_parse::ast::Pattern, Type)> = Vec::new();
                        for f in fields.iter() {
                            let key = f.key.clone().or_else(|| match &f.pattern {
                                lin_parse::ast::Pattern::Ident(n, _) => Some(n.clone()),
                                _ => None,
                            }).unwrap_or_default();
                            // An inline record parameter is typed by the record it declares, as `o["k"]` reads it.
                            let declared = crate::compat::record_bound_of(&ty);
                            let field_ty = if let Type::Object { fields: ref obj_fields, .. } = declared.as_ref().unwrap_or(&ty) {
                                obj_fields.get(&key).cloned().unwrap_or(Type::Null)
                            } else if let Some(t) = self.string_map_field_ty(&ty) {
                                t
                            } else if let Some(t) = self.nullable_record_field_ty(&ty, &key) {
                                t
                            } else { Type::TypeVar(u32::MAX) };
                            // PERFORMANCE.md § Nullable records: a recursive record's `Named | Null` field is unrolled one level
                            // at the read, exactly as `n["next"]` is (#538).
                            let field_ty = self.unroll_named_nullable_record(field_ty);
                            let slot = match &f.pattern {
                                lin_parse::ast::Pattern::Ident(name, name_span) => {
                                    self.check_shadowing(name, *name_span);
                                    self.env.define_at(name.clone(), field_ty.clone(), false, Some(*name_span))
                                }
                                lin_parse::ast::Pattern::Object(..) | lin_parse::ast::Pattern::Array(..) => {
                                    let s = self.env.define("__destr_field".to_string(), field_ty.clone(), false);
                                    nested.push((s, f.pattern.clone(), field_ty.clone()));
                                    s
                                }
                                _ => self.env.define("_".to_string(), field_ty.clone(), false),
                            };
                            typed_fields.push((key, slot, field_ty));
                        }
                        // Bind the rest slot if present
                        let mut extra = Vec::new();
                        let rest_slot = if let Some(rest_name) = obj_rest {
                            self.check_shadowing(rest_name, *span);
                            let (slot, bind) = self.define_object_rest(rest_name, &ty, &typed_fields, *span);
                            extra.extend(bind);
                            Some(slot)
                        } else {
                            None
                        };
                        let result = TypedStmt::Destructure {
                            obj_slot,
                            value: typed_value,
                            obj_ty: ty.clone(),
                            fields: typed_fields,
                            rest: rest_slot,
                            span: *span,
                        };
                        for (s, pat, nty) in nested {
                            self.bind_destructure_param(&pat, s, &nty, *span, &mut extra)?;
                        }
                        return Ok(self.after_conversion(converted, result, extra));
                    }
                    lin_parse::ast::Pattern::Array(elements, arr_rest, _) => {
                        self.reject_refutable_elements(elements);
                        // Resolve a Named alias one level so `type Connection = [Trip, Int32, Int32]`
                        // exposes the FixedArray structure for per-position element typing.
                        let resolved_ty = match &ty {
                            Type::Named(n) => self.env.lookup_type(n)
                                .filter(|d| d.params.is_empty())
                                .map(|d| d.body.clone())
                                .unwrap_or_else(|| ty.clone()),
                            other => other.clone(),
                        };
                        let arr_slot = self.env.define("__destr_arr".to_string(), ty.clone(), false);
                        let elem_ty_inner = if let Type::Array(inner) = &resolved_ty {
                            *inner.clone()
                        } else {
                            Type::TypeVar(u32::MAX)
                        };
                        let mut typed_elements = Vec::new();
                        let mut nested: Vec<(usize, lin_parse::ast::Pattern, Type)> = Vec::new();
                        for (i, elem) in elements.iter().enumerate() {
                            // For a FixedArray (typed tuple), each position has its own type.
                            let pos_ty = if let Type::FixedArray(ref types) = resolved_ty {
                                types.get(i).cloned().unwrap_or(Type::Never)
                            } else {
                                // A bound element is read like `xs[i]`: a bare `Named` sealed-record
                                // element is unrolled to the record body (#569), the array (and the
                                // rest slice) keep their type.
                                self.unroll_named_record_elem(elem_ty_inner.clone())
                            };
                            // PERFORMANCE.md § Nullable records: a recursive record's `Named | Null` element is unrolled one level, as `xs[0]` is (#563).
                            let pos_ty = self.unroll_named_nullable_record(pos_ty);
                            let slot = match elem {
                                lin_parse::ast::Pattern::Ident(name, name_span) => {
                                    self.check_shadowing(name, *name_span);
                                    self.env.define_at(name.clone(), pos_ty.clone(), false, Some(*name_span))
                                }
                                lin_parse::ast::Pattern::Object(..) | lin_parse::ast::Pattern::Array(..) => {
                                    let s = self.env.define("__destr_elem".to_string(), pos_ty.clone(), false);
                                    nested.push((s, elem.clone(), pos_ty.clone()));
                                    s
                                }
                                _ => self.env.define("_".to_string(), pos_ty.clone(), false),
                            };
                            typed_elements.push((i, slot, pos_ty));
                        }
                        let rest_info = if let Some(rest_name) = arr_rest {
                            self.check_shadowing(rest_name, *span);
                            let rest_ty = Type::Array(Box::new(elem_ty_inner.clone()));
                            let rest_slot = self.env.define(rest_name.clone(), rest_ty.clone(), false);
                            Some((rest_slot, rest_ty))
                        } else {
                            None
                        };
                        let result = TypedStmt::ArrayDestructure {
                            arr_slot,
                            value: typed_value,
                            elem_ty: elem_ty_inner,
                            elements: typed_elements,
                            rest: rest_info,
                            span: *span,
                        };
                        let mut extra = Vec::new();
                        for (s, pat, nty) in nested {
                            self.bind_destructure_param(&pat, s, &nty, *span, &mut extra)?;
                        }
                        return Ok(self.after_conversion(converted, result, extra));
                    }
                    _ => {}
                }

                // Record the binding name span for LSP semantic colouring (function vs variable).
                if let lin_parse::ast::Pattern::Ident(name, name_span) = pattern {
                    self.check_shadowing(name, *name_span);
                    self.binding_def_span_types.push((*name_span, ty.clone()));
                }
                let slot = self.bind_pattern(pattern, &ty, false)?;
                if let (None, lin_parse::ast::Pattern::Ident(n, _)) = (type_ann, pattern) {
                    self.carry_proofs(value, n);
                }
                let stmt_name = match pattern {
                    lin_parse::ast::Pattern::Ident(n, _) => Some(n.clone()),
                    _ => None,
                };

                // ADR-014: give each member of a function overload set a unique LLVM symbol.
                // Calls dispatch via slot→FuncId, so only the emitted *symbol* (the
                // `TypedExpr::Function.name`) must be unique; the `TypedStmt::Val.name` — used for
                // cross-module exports and DWARF — stays the source name.
                if let Some(bn) = binding_name {
                    // An export is known to importers by its source name unless the module
                    // defines several, so an import of the same name must not mangle it.
                    if self.env.has_local_overloads(bn) {
                        if let (TypedExpr::Function { name, .. }, Type::Function { params, .. }) =
                            (&mut typed_value, &ty)
                        {
                            *name = Some(overload_symbol(bn, params, slot));
                        }
                    }
                }

                // A function literal bound to a union-typed binding (`val f: F | Null = (x) => ..`) is a VALUE of that
                // union, not a function definition: lowering treats a `Function` initialiser as a top-level function
                // slot and would store the bare closure, so wrap it in the conversion to the declared type.
                if matches!(typed_value, TypedExpr::Function { .. }) && matches!(ty, Type::Union(_)) {
                    let from = typed_value.ty();
                    let sp = *span;
                    typed_value = TypedExpr::Coerce { expr: Box::new(typed_value), from, to: ty.clone(), span: sp };
                }

                if type_ann.is_none() && matches!(&ty, Type::Array(e) if matches!(**e, Type::Array(_))) {
                    self.list_vals.insert(slot, value.clone());
                }

                let declared = match value {
                    _ if type_ann.is_some() => Some(&ty),
                    Expr::Function { return_type: Some(_), .. } => match &ty {
                        Type::Function { ret, .. } => Some(ret.as_ref()),
                        _ => None,
                    },
                    _ => None,
                };
                self.note_declared_anyval(slot, declared, Some(&typed_value));
                self.note_write_free(slot, &typed_value);

                Ok(TypedStmt::Val {
                    slot,
                    name: stmt_name,
                    value: typed_value,
                    ty,
                    annotated: annotated_concrete,
                    span: *span,
                })
            }
            Stmt::Var {
                name,
                name_span,
                type_ann,
                value,
                span,
                ..
            } => {
                let mut expected = type_ann
                    .as_ref()
                    .map(|t| resolve_type_spanned(t, &self.env))
                    .transpose()
                    .map_err(|(s, e, help)| {
                        let d = Diagnostic::error(s, e);
                        if let Some(h) = help { d.with_help(h) } else { d }
                    })?;

                // ADR-019: only a TypeVar-free WRITTEN annotation lets the monomorphizer re-widen the
                // value (decided here, once, so a re-substituted body can't re-trigger it).
                let annotated_concrete = expected.as_ref().map_or(false, |t| !t.contains_type_var());
                let typed_value = if let Some(ref expected_ty) = expected {
                    self.check_declared(value, expected_ty)?
                } else {
                    // Evidence-free empty `[]`/`{}` with no annotation: require an annotation
                    // rather than inferring the degenerate element/value type (ADR-012).
                    if let Some(kind) = empty_literal_kind(value) {
                        return Err(Diagnostic::error(value.span(), kind.message()));
                    }
                    let mix = std::mem::take(&mut self.local_mix);
                    let (typed, joined) = self.infer_local_initialiser(value, &mix)?;
                    expected = joined;
                    typed
                };

                let ty = expected.unwrap_or_else(|| typed_value.ty());
                // Placement restriction (streams brief §8): a `Stream` may live only in a `val`
                // binding, function arg, or return value — NOT in a mutable `var` (which would
                // let a single resource be aliased through reassignment, defeating the affine
                // single-use guarantee). This is a hard ERROR.
                if super::expr::type_is_streamish(&ty) {
                    return Err(Diagnostic::error(
                        *span,
                        "a Stream cannot be stored in a `var` — bind it with `val` (a Stream is an \
                         affine resource, used at most once; `var` reassignment would alias it)",
                    ));
                }
                self.check_shadowing(name, *name_span);
                let slot = self.env.define_at(name.clone(), ty.clone(), true, Some(*name_span));
                if type_ann.is_none() {
                    self.carry_proofs(value, name);
                }
                // Record the binding name span for LSP semantic colouring (function vs variable).
                self.binding_def_span_types.push((*name_span, ty.clone()));
                // Track mutable globals for the async var-capture check.
                if self.function_scope_depths.is_empty() {
                    self.mutable_global_slots.insert(slot, name.clone());
                }

                self.note_declared_anyval(slot, type_ann.as_ref().map(|_| &ty), Some(&typed_value));

                Ok(TypedStmt::Var {
                    slot,
                    name: Some(name.clone()),
                    value: typed_value,
                    ty,
                    annotated: annotated_concrete,
                    span: *span,
                })
            }
            Stmt::TypeDecl {
                name,
                params,
                body,
                span: _span,
                ..
            } => {
                // The placeholder was registered in forward_declare_types.
                // Now resolve the actual body; self-references stay as Named(name) (cycle guard).
                //
                // For a generic alias (`type Box<T> = ...`), the params (`T`, `E`, ...) are not
                // real types — they must survive resolution as `Type::Named("T")` so that
                // `substitute` (resolve.rs) can replace them at each use-site (`Box<Int32>`).
                // We bind each param into a scratch env as a self-referential type decl (body
                // `Named(param)`); `resolve_named_cycle` then leaves it as `Named(param)` via the
                // same cycle guard used for the alias's own self-references. Without this, a bare
                // `T` in the body resolves as `Unknown type 'T'` and the body is never stored.
                let resolved = self.resolve_type_decl_body(name, params, body)?;
                let id = Type::decl_id(name, &self.module_tag);
                self.env
                    .define_type_with_id(name.clone(), id, params.clone(), resolved);
                // Type declarations produce no runtime code
                Ok(TypedStmt::Expr(TypedExpr::NullLit(Span::dummy())))
            }
            Stmt::Import {
                bindings,
                path,
                span,
            } => {
                let mut import_slots = Vec::new();
                // Only validate names against a module whose FULL signature is known — i.e. one
                // resolved into a complete `TypedModule` (value AND type exports both present). We
                // must NOT validate against a module known only through partial seeding: SCC
                // Phase-2 seeds a cyclic peer's VALUE exports but not its type decls, so a type
                // import across a cycle would be a false "no export". Isolated/standalone checks
                // seed nothing at all. In both cases the fresh-TypeVar fallback is kept.
                let module_known = self.fully_resolved_import_paths.contains(path);
                for binding in bindings {
                    let local_name = binding.alias.as_ref().unwrap_or(&binding.name);
                    // Use pre-resolved type if available, else fall back to TypeVar.
                    let key = (path.clone(), binding.name.clone());
                    // ADR-014 cross-module: an imported name backed by an overload set is registered
                    // as an overload set locally (one slot per member), so the ordinary call-site
                    // resolution selects among them. Each member carries the exporting module's exact
                    // mangled symbol so lowering emits the right `Named` target.
                    if let Some(members) = self.import_overloads.get(&key).cloned() {
                        self.import_origins.insert(
                            local_name.clone(),
                            (path.clone(), binding.name.clone()),
                        );
                        let reads_object = is_object_map_reader(path, &binding.name);
                        for (ty, symbol) in members {
                            let (slot, _dup) =
                                self.env.define_fn_overload(local_name.clone(), ty.clone(), None);
                            if reads_object {
                                self.object_map_reader_slots.insert(slot);
                            }
                            if let Some(arg) = sort_key_fn_arg(path, &binding.name) {
                                self.sort_key_slots.insert(slot, arg);
                            }
                            if path == "std/array" && matches!(binding.name.as_str(), "push" | "insertAt") {
                                self.std_push_slots.insert(slot);
                            }
                            import_slots.push(ImportSlot {
                                name: binding.name.clone(),
                                slot,
                                ty,
                                symbol: Some(symbol),
                                is_value: false,
                                alias: Vec::new(),
                            });
                        }
                        continue;
                    }
                    let has_export = self.import_types.contains_key(&key)
                        || self.import_type_decls.contains_key(&key);
                    if module_known && !has_export {
                        // The module exists and was resolved, but does not export this name.
                        // Reject it here (a clean type-check error) instead of letting it slip
                        // through to a fresh TypeVar and fail later at link time with a mangled
                        // `undefined reference to <module>_<name>__val`.
                        let diag = self.unknown_import_diagnostic(path, &binding.name, *span);
                        self.diagnostics.push(diag);
                        // Still bind the local name (to a fresh TypeVar) so downstream uses don't
                        // panic on an undefined identifier; the pushed error already fails the
                        // module's overall type-check.
                        let ty = self.env.fresh_type_var();
                        let slot = self.env.define(local_name.clone(), ty.clone(), false);
                        self.import_origins.insert(
                            local_name.clone(),
                            (path.clone(), binding.name.clone()),
                        );
                        import_slots.push(ImportSlot {
                            name: binding.name.clone(),
                            slot,
                            ty,
                            symbol: None,
                            is_value: false,
                            alias: Vec::new(),
                        });
                        continue;
                    }
                    let ty = self.import_types
                        .get(&(path.clone(), binding.name.clone()))
                        .cloned()
                        .unwrap_or_else(|| self.env.fresh_type_var());
                    // ADR-014 cross-module merge: if another import already bound this name to a
                    // function in scope, treat this import as an additional overload rather than
                    // shadowing the previous binding. Same-named imports from different modules
                    // form an overload set exactly like same-module overloads do.
                    let slot = if matches!(ty, Type::Function { .. })
                        && self.env.lookup(local_name).is_some_and(|info| {
                            matches!(info.ty, Type::Function { .. })
                        })
                    {
                        let (s, _dup) =
                            self.env.define_fn_overload(local_name.clone(), ty.clone(), None);
                        s
                    } else {
                        self.env.define(local_name.clone(), ty.clone(), false)
                    };
                    if is_object_map_reader(path, &binding.name) {
                        self.object_map_reader_slots.insert(slot);
                    }
                    if let Some(arg) = sort_key_fn_arg(path, &binding.name) {
                        self.sort_key_slots.insert(slot, arg);
                    }
                    if path == "std/array" && matches!(binding.name.as_str(), "push" | "insertAt") {
                        self.std_push_slots.insert(slot);
                    }
                    if path.starts_with("std/") && !matches!(ty, Type::TypeVar(_)) {
                        self.std_import_slots.insert(slot, (path.clone(), binding.name.clone()));
                    }
                    if path == "std/async" {
                        self.std_async_slots.insert(slot, binding.name.clone());
                    }
                    // Record this binding's origin so a later `replace <local_name> = ...`
                    // (ADR-036) can resolve the imported export it targets.
                    self.import_origins.insert(
                        local_name.clone(),
                        (path.clone(), binding.name.clone()),
                    );
                    import_slots.push(ImportSlot {
                        name: binding.name.clone(),
                        slot,
                        ty,
                        symbol: None,
                        is_value: self.import_value_exports.contains(&key),
                        alias: self.import_aliases.get(&key).cloned().unwrap_or_default(),
                    });
                }
                Ok(TypedStmt::Import {
                    path: path.clone(),
                    bindings: import_slots,
                    span: *span,
                })
            }
            Stmt::ForeignImport { path, bindings, span } => {
                let is_runtime = path == "lin-runtime";
                let mut foreign_slots = Vec::new();
                for binding in bindings {
                    let ty = resolve_type_spanned(&binding.type_ann, &self.env)
                        .map_err(|(s, e, help)| {
                            let d = Diagnostic::error(s, e);
                            if let Some(h) = help { d.with_help(h) } else { d }
                        })?;
                    // "lin-runtime" is a reserved internal path — skip FFI type validation
                    // since runtime functions use Array/Object which aren't valid in user FFI.
                    let valid = is_runtime || is_legal_ffi_type(&ty);
                    if !valid {
                        self.diagnostics.push(Diagnostic::error(
                            binding.span,
                            format!("Foreign binding '{}' has illegal FFI type '{}'; only numeric primitives, Boolean, Null (return only), and String (argument only) are allowed (spec §26.3)", binding.name, ty),
                        ));
                    }
                    let slot = self.env.define(binding.name.clone(), ty.clone(), false);
                    foreign_slots.push(ForeignSlot { name: binding.name.clone(), slot, ty, valid });
                }
                Ok(TypedStmt::ForeignImport {
                    path: path.clone(),
                    bindings: foreign_slots,
                    span: *span,
                })
            }
            Stmt::Replace { name, value, span } => {
                // Test-only mock (ADR-036). Resolve which imported export this targets, check the
                // body against the export's real signature, and record it as a symbol override.
                // Produces NO runtime statement itself — lowering reads `TypedModule::replacements`
                // and emits the body under the export's canonical symbol (suppressing the original).
                let Some((module_path, export_name)) = self.import_origins.get(name).cloned() else {
                    // Not an imported binding — either undefined or a local. `replace` only mocks
                    // imports; anything else is a usage error.
                    return Err(Diagnostic::error(
                        *span,
                        format!(
                            "`replace {0}` must target an imported binding; `{0}` is not imported in this file. Add `import {{ {0} }} from \"...\"` first (ADR-036).",
                            name
                        ),
                    ));
                };

                // Intrinsic primitives (print/map/filter/reduce/for/length/toString/async family)
                // are special-cased in codegen, not `Named` calls — they cannot be overridden by a
                // symbol swap. The stdlib WRAPPER (e.g. `std/array.map`) is replaceable, but a
                // direct re-export of the intrinsic name is not. Detect by the export's slot being
                // an intrinsic slot in THIS module's env.
                if let Some(info) = self.env.lookup(name) {
                    if self.intrinsic_slots.contains_key(&info.slot) {
                        return Err(Diagnostic::error(
                            *span,
                            format!(
                                "`replace {}` targets a compiler intrinsic, which cannot be mocked (it is not a linkable symbol). Mock the stdlib wrapper that calls it instead (ADR-036).",
                                name
                            ),
                        ));
                    }
                }

                // Exports the compiler lowers inline (redirected to intrinsics / fused loops keyed on
                // the symbol) never reach a swapped `Named` definition, so a `replace` would be
                // silently ignored (#58). The list is shared with lin-ir's redirect functions. Names that are
                // redirected only for a Stream receiver (`STD_ITER_STREAM_ONLY`) are accepted here; a
                // Stream-receiver call of one is rejected at module end (#89).
                if lin_common::inline_lowered::is_inline_lowered_export(&module_path, &export_name) {
                    return Err(Diagnostic::error(
                        *span,
                        format!(
                            "`{}` from `{}` is lowered inline by the compiler and cannot be mocked with `replace` (ADR-036).",
                            export_name, module_path
                        ),
                    ));
                }

                // An overloaded export (ADR-014) is one symbol per member; the mock is checked against
                // and emitted under EVERY member symbol so a call resolving to any overload reaches it.
                // A plain export is the single target `(declared type, canonical symbol)`.
                let module_key: String = lin_common::mangle_module_key(&module_path);
                let targets: Vec<(Option<Type>, String)> = match self
                    .import_overloads
                    .get(&(module_path.clone(), export_name.clone()))
                {
                    Some(members) if members.len() > 1 => {
                        // The `Stream` overload of a stream-only redirected export is out of a
                        // mock's reach: a Stream call of a mocked one is rejected at module end.
                        let stream_only = module_path == "std/iter"
                            && lin_common::inline_lowered::STD_ITER_STREAM_ONLY.contains(&export_name.as_str());
                        members
                            .iter()
                            .filter(|(t, _)| {
                                !(stream_only
                                    && matches!(t, Type::Function { params, .. } if matches!(params.first(), Some(Type::Stream(_)))))
                            })
                            .map(|(t, sym)| (Some(t.clone()), sym.clone()))
                            .collect()
                    }
                    _ => vec![(
                        self.import_types.get(&(module_path.clone(), export_name.clone())).cloned(),
                        export_name.clone(),
                    )],
                };

                // Check the body against the real signature so drift is a compile error. An
                // overloaded export is mocked in every member the body fits, and it must fit one.
                let fitting = self.fit_replacement(name, &export_name, value, &targets, *span)?;

                for (expected, symbol_name, typed_value) in fitting {
                    let ty = expected.unwrap_or_else(|| typed_value.ty());
                    let is_function = matches!(ty, Type::Function { .. })
                        && !self.import_value_exports.contains(&(module_path.clone(), export_name.clone()));

                    self.replacements.push(crate::typed_ir::Replacement {
                        sym: format!("{}_{}", module_key, symbol_name),
                        export_name: symbol_name,
                        binding_name: export_name.clone(),
                        module_path: module_path.clone(),
                        is_function,
                        value: typed_value,
                        ty,
                        span: *span,
                    });
                }

                // No runtime statement; lowering handles emission.
                Ok(TypedStmt::Expr(TypedExpr::NullLit(*span)))
            }
            Stmt::Expr(expr) => {
                self.statement_call = matches!(expr, Expr::Call { .. } | Expr::DotCall { .. });
                let typed = self.infer_expr(expr)?;
                // Must-use WARNING for a dropped Stream (streams brief §7): a `Stream` is an
                // affine resource — building a pipeline that is discarded as a bare statement (no
                // terminal `drain`/`for`/`collect`/`readText`/`close`) wastes it. Dropping is not
                // an ERROR (the RC finalizer still closes the fd), so this is a warning, not a
                // hard failure. A pipeline ENDED by a terminal has type `Null|Error`/`UInt8[]|…`,
                // not `Stream`, so a properly-consumed stream never triggers this.
                if super::expr::type_is_streamish(&typed.ty()) {
                    self.diagnostics.push(
                        lin_common::Diagnostic::warning(
                            expr.span(),
                            "this Stream value is unused — its pipeline is never driven \
                             (add a terminal like `.drain()`, `.for(...)`, `.collect()`, \
                             `.readText()`, or `.close()`)",
                        )
                        .with_note(expr.span(), "a dropped Stream is closed by its finalizer, but no data is ever read"),
                    );
                }
                Ok(TypedStmt::Expr(typed))
            }
        }
    }

    /// The members of an imported export that a `replace` body mocks: each one's declared type and
    /// symbol, with the body checked against it.
    fn fit_replacement(
        &mut self,
        name: &str,
        export_name: &str,
        value: &Expr,
        targets: &[(Option<Type>, String)],
        span: Span,
    ) -> Result<Vec<(Option<Type>, String, TypedExpr)>, Diagnostic> {
        if let [(expected, symbol)] = targets {
            let (typed, _) = self.check_replacement(name, value, expected.as_ref(), span)?;
            return Ok(vec![(expected.clone(), symbol.clone(), typed)]);
        }
        let mut fitting = Vec::new();
        let mut partial = false;
        // The errors of the first body that failed against a member it names the parameters of.
        let mut own_errors: Option<Vec<Diagnostic>> = None;
        for (expected, symbol) in targets {
            if !expected.as_ref().is_some_and(|ty| self.parameters_may_match(value, ty)) {
                partial = true;
                continue;
            }
            let snapshot = self.checker_state_snapshot();
            let reported = self.diagnostics.len();
            let result = self.check_replacement(name, value, expected.as_ref(), span);
            let failed = result.is_err()
                || self.diagnostics[reported..].iter().any(|d| d.severity == lin_common::Severity::Error);
            match result {
                Ok((typed, exact)) if !failed => fitting.push((expected.clone(), symbol.clone(), typed, exact)),
                result => {
                    let mut errors = self.diagnostics.split_off(reported);
                    errors.extend(result.err());
                    self.restore_checker_state(snapshot);
                    partial = true;
                    own_errors.get_or_insert(errors);
                }
            }
        }
        if fitting.is_empty() {
            if let Some(mut errors) = own_errors {
                if let Some(last) = errors.pop() {
                    self.diagnostics.extend(errors);
                    return Err(last);
                }
            }
        }
        // A body that fits only some members belongs to those whose parameters it names, where
        // there are any, rather than to every member that would accept it. A generic member takes
        // it only so: compatibility with a bounded type variable ignores the bound.
        if partial {
            fitting.retain(|(expected, .., exact)| {
                *exact || !expected.as_ref().is_some_and(super::call::mentions_quantified_tv)
            });
            if fitting.iter().any(|(.., exact)| *exact) {
                fitting.retain(|(.., exact)| *exact);
            }
        }
        // A generic member accepts any result type for its own, so a body taken by such members
        // alone, returning a fixed type where each returns a type parameter, mocks nothing.
        let fills_generic_return = |expected: &Option<Type>, typed: &TypedExpr| {
            matches!((expected, typed.ty()), (Some(Type::Function { ret, .. }), Type::Function { ret: actual, .. })
                if matches!(**ret, Type::TypeVar(_)) && super::call::mentions_quantified_tv(ret)
                    && !super::call::mentions_quantified_tv(&actual))
        };
        if fitting.iter().all(|(expected, _, typed, _)| fills_generic_return(expected, typed)) {
            fitting.clear();
        }
        if fitting.is_empty() {
            let signatures: Vec<String> =
                targets.iter().filter_map(|(t, _)| t.as_ref().map(|t| format!("`{}`", t))).collect();
            return Err(Diagnostic::error(
                span,
                format!(
                    "`replace {}` body fits none of the overloads of `{}`: {} (ADR-036).",
                    name,
                    export_name,
                    signatures.join(", ")
                ),
            ));
        }
        Ok(fitting.into_iter().map(|(expected, symbol, typed, _)| (expected, symbol, typed)).collect())
    }

    /// Whether the parameter types a function literal writes allow it to be `expected`. A body
    /// that is not a literal, or a parameter with no readable annotation, rules nothing out.
    fn parameters_may_match(&mut self, value: &Expr, expected: &Type) -> bool {
        if self.replacement_instance(value, expected).is_some() {
            return true;
        }
        let (Expr::Function { params, .. }, Type::Function { params: wanted, .. }) = (value, expected) else {
            return true;
        };
        params.len() == wanted.len()
            && params.iter().zip(wanted).all(|(param, wanted)| {
                let Some(written) = param.type_ann.as_ref().and_then(|a| self.resolve_type_with_number(a).ok()) else {
                    return true;
                };
                let mut renames = std::collections::HashMap::new();
                super::helpers::collect_type_subs(&written, wanted, &mut renames);
                renames.retain(|_, v| matches!(v, Type::TypeVar(_)));
                super::helpers::apply_type_subs(&written, &renames) == *wanted
            })
    }

    /// The types a generic `replace` body's type parameters take at `expected`, where its parameter
    /// annotations fix every one of them as a concrete type. A generic signature is matched by
    /// renaming instead, and is `None` here.
    fn replacement_instance(&mut self, value: &Expr, expected: &Type) -> Option<Vec<(String, Type)>> {
        let (Expr::Function { type_params, params, span, .. }, Type::Function { params: wanted, .. }) = (value, expected) else {
            return None;
        };
        if type_params.is_empty() || params.len() != wanted.len() {
            return None;
        }
        let guard = self.bind_type_params(type_params, None, *span);
        let written: Vec<Option<Type>> = params
            .iter()
            .map(|p| p.type_ann.as_ref().and_then(|a| self.resolve_type_with_number(a).ok()))
            .collect();
        let ids: Vec<(String, u32)> = guard.rigid.iter().map(|(id, name)| (name.clone(), *id)).collect();
        self.unbind_type_params(guard);
        let mut subs = std::collections::HashMap::new();
        for (written, wanted) in written.iter().zip(wanted) {
            if let Some(written) = written {
                super::helpers::collect_type_subs(written, wanted, &mut subs);
            }
        }
        let fits = written
            .iter()
            .zip(wanted)
            .all(|(written, wanted)| written.as_ref().is_none_or(|w| super::helpers::apply_type_subs(w, &subs) == *wanted));
        let bound = ids
            .into_iter()
            .map(|(name, id)| {
                let ty = subs.get(&id)?;
                (!super::call::mentions_quantified_tv(ty)).then(|| (name, ty.clone()))
            })
            .collect::<Option<Vec<_>>>()?;
        fits.then_some(bound)
    }

    /// Check a `replace` body against one signature of the export it mocks: the typed body, and
    /// whether its parameters are exactly that signature's.
    fn check_replacement(
        &mut self,
        name: &str,
        value: &Expr,
        expected: Option<&Type>,
        span: Span,
    ) -> Result<(TypedExpr, bool), Diagnostic> {
        let Some(ty) = expected else {
            return Ok((self.infer_expr(value)?, false));
        };
        // Expected parameter types are only hints, which an annotation overrides, so compatibility
        // is verified afterwards: a mismatched body would be emitted under a mismatched ABI.
        let typed = match self.replacement_instance(value, ty) {
            Some(bound) => self.check_instantiated(value, &bound, ty)?,
            None => self.check_expr(value, ty)?,
        };
        // A generic mock has its own type parameters (this module's id range), the export its own:
        // compare up to renaming them, by binding the mock's to the export's positionally first.
        let mut renames = std::collections::HashMap::new();
        super::helpers::collect_type_subs(&typed.ty(), ty, &mut renames);
        renames.retain(|_, v| matches!(v, Type::TypeVar(_)));
        let actual = super::helpers::apply_type_subs(&typed.ty(), &renames);
        if !self.types_compatible(&actual, ty) {
            return Err(Diagnostic::error(
                span,
                format!(
                    "`replace {}` body has type `{}`, which does not match the declared type `{}` (ADR-036).",
                    name, actual, ty
                ),
            ));
        }
        let written = !matches!(value, Expr::Function { params, .. } if params.iter().any(|p| p.type_ann.is_none()));
        let exact = written && matches!((&actual, ty), (Type::Function { params: a, .. }, Type::Function { params: b, .. }) if a == b);
        Ok((typed, exact))
    }

    /// Check a generic function literal as the instance `bound` gives, with its type parameters
    /// standing for those types.
    fn check_instantiated(&mut self, value: &Expr, bound: &[(String, Type)], expected: &Type) -> Result<TypedExpr, Diagnostic> {
        let mut instance = value.clone();
        if let Expr::Function { type_params, .. } = &mut instance {
            type_params.clear();
        }
        let shadowed: Vec<_> = bound
            .iter()
            .map(|(name, ty)| {
                let previous = self.env.type_decls.get(name).cloned();
                self.env.define_type(name.clone(), Vec::new(), ty.clone());
                (name, previous)
            })
            .collect();
        let typed = self.check_expr(&instance, expected);
        for (name, previous) in shadowed {
            match previous {
                Some(decl) => {
                    self.env.type_decls.insert(name.clone(), decl);
                }
                None => {
                    self.env.type_decls.shift_remove(name);
                }
            }
        }
        typed
    }
}

/// The position of the key function of std/array's keyed sort and search, whose return type must be
/// orderable (ADR-031).
fn sort_key_fn_arg(path: &str, export: &str) -> Option<usize> {
    match (path, export) {
        ("std/array", "sortBy") => Some(1),
        ("std/array", "searchBy") => Some(2),
        _ => None,
    }
}

/// std/object's read-only introspection wrappers, which alone accept a record / `AnyVal` object
/// into their generic `{ K: V }` param (ADR-026).
fn is_object_map_reader(path: &str, export: &str) -> bool {
    path == "std/object" && matches!(export, "keys" | "values" | "entries")
}
