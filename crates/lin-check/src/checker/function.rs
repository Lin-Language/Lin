use lin_common::{Diagnostic, Span};
use lin_parse::ast::{Expr, Param, Pattern};

use super::Checker;
use super::helpers::is_all_scalar_sealed_record;
use crate::resolve::resolve_type;
use crate::typed_ir::*;
use crate::types::Type;
use crate::env::TypeDecl;

/// Records the `type_decls` entries that `bind_type_params` shadowed, so they can be restored
/// (`unbind_type_params`) once a generic function body is checked. Keeps type-param names from
/// leaking past the function and prevents a nested generic's params from clobbering the outer's.
#[derive(Default)]
pub(crate) struct TypeParamGuard {
    saved: Vec<(String, Option<TypeDecl>)>,
}

impl Checker {
    /// Bind a generic function's type parameters into the type-decl environment so bare `T`
    /// annotations resolve to a quantified TypeVar (≥9000). For a named function we reuse the id
    /// assignment recorded by `forward_declare_functions` (so signature and body agree); for an
    /// anonymous generic lambda we mint fresh ids. No-op when there are no type params, which
    /// keeps non-generic functions on their existing code path.
    ///
    /// NOTE: `type_decls` is not scope-stacked. To keep type-param bindings hygienic, this returns
    /// a `TypeParamGuard` recording every `type_decls` entry it shadowed (the prior value, or
    /// absence). The caller MUST pass it to `unbind_type_params` after checking the body, which
    /// restores the previous bindings — so a generic param `T` cannot leak past the function and a
    /// nested generic's params cannot clobber the outer one's. No-op when there are no type params,
    /// which keeps non-generic functions on their existing code path.
    pub(crate) fn bind_type_params(
        &mut self,
        type_params: &[String],
        fn_name: Option<&str>,
    ) -> TypeParamGuard {
        let mut guard = TypeParamGuard::default();
        if type_params.is_empty() {
            return guard;
        }
        // Prefer the forward-declared assignment for this binding name.
        let recorded = fn_name.and_then(|n| self.generic_fn_params.get(n).cloned());
        match recorded {
            Some(assign) => {
                for (name, id) in assign {
                    guard.saved.push((name.clone(), self.env.type_decls.get(&name).cloned()));
                    self.env.define_type(name, Vec::new(), Type::TypeVar(id));
                }
            }
            None => {
                // Anonymous generic lambda: allocate fresh quantified ids now.
                for tp in type_params {
                    let id = self.next_generic_tv;
                    self.next_generic_tv += 1;
                    guard.saved.push((tp.clone(), self.env.type_decls.get(tp).cloned()));
                    self.env.define_type(tp.clone(), Vec::new(), Type::TypeVar(id));
                }
            }
        }
        guard
    }

    /// Restore the `type_decls` entries shadowed by a prior `bind_type_params`, removing the
    /// generic param bindings (or reinstating an outer alias of the same name).
    pub(crate) fn unbind_type_params(&mut self, guard: TypeParamGuard) {
        for (name, prev) in guard.saved.into_iter().rev() {
            match prev {
                Some(decl) => {
                    self.env.type_decls.insert(name, decl);
                }
                None => {
                    self.env.type_decls.shift_remove(&name);
                }
            }
        }
    }

    /// True when a function body is, or ends in, a direct `lin_array_allocate(n)` call — the one
    /// allocation intrinsic whose representation the compiler fully controls (Phase 4.5). Used to
    /// decide whether to CHECK the body against an `Array(_)` declared return so the fresh
    /// allocation's Json-wildcard element type is refined to the declared element.
    fn body_is_fresh_array_allocate(body: &lin_parse::ast::Expr) -> bool {
        use lin_parse::ast::Expr;
        match body {
            Expr::Call { func, .. } => matches!(func.as_ref(), Expr::Ident(n, _) if n == "lin_array_allocate"),
            Expr::Block(_, final_expr, _, _) => Self::body_is_fresh_array_allocate(final_expr),
            _ => false,
        }
    }

    /// True when the function body's tail expression is an array literal `[...]`. Used to gate the
    /// `FixedArray` (tuple) bidirectional-check path: only array literals need the positional
    /// element check — `if`/`match`/`??` and other non-literal bodies still infer bottom-up.
    fn body_tail_is_array_literal(body: &lin_parse::ast::Expr) -> bool {
        use lin_parse::ast::Expr;
        match body {
            Expr::Array(..) => true,
            Expr::Block(_, final_expr, _, _) => matches!(final_expr.as_ref(), Expr::Array(..)),
            _ => false,
        }
    }

    /// The TAIL expression a function body evaluates to: the body itself, or a `Block`'s final
    /// expression. Used by the body-dispatch to detect a generic-call tail so the expected return
    /// type can drive its inference (ADR-085).
    fn body_tail_expr(body: &lin_parse::ast::Expr) -> Option<&lin_parse::ast::Expr> {
        use lin_parse::ast::Expr;
        match body {
            Expr::Block(_, final_expr, _, _) => Some(final_expr.as_ref()),
            other => Some(other),
        }
    }

    /// Whether a caller-supplied `expected_ret` (for a lambda WITHOUT a written return annotation)
    /// is concrete and structured enough that checking the body against it bidirectionally CHANGES
    /// the body's inferred type — the expected-result-type-driven propagation into a lambda body
    /// (ADR-085). Restricted to a TUPLE (`FixedArray`) shape with NO remaining generic type var:
    /// that is precisely the case the bottom-up path mis-infers (a 2+-element array literal unions
    /// to `(A|B)[]` instead of forming a tuple), and it covers the nested-tuple-into-`fromEntries`
    /// chain (`.map(stop => [stop, v])`). An ARRAY of tuples is included for the same reason, so a
    /// `flatMap(k => [[k, v]])` body forms tuple pairs. Every OTHER expected return (a free generic `U`, a bare
    /// scalar, an array/map/record) keeps plain bottom-up inference, so ordinary callbacks — whose
    /// return is solved FROM the body — are completely unaffected. The Json wildcard is excluded by
    /// the `contains_type_var` guard (it counts `u32::MAX`), keeping a heterogeneous `Json` tuple
    /// hint from forcing a strict shape.
    fn expected_ret_drives_body(expected_ret: &Type) -> bool {
        let tuple_shaped = match expected_ret {
            Type::FixedArray(_) => true,
            Type::Array(elem) => matches!(**elem, Type::FixedArray(_)),
            _ => false,
        };
        tuple_shaped && !expected_ret.contains_type_var()
    }

    /// Phase 4.5b: the binding name of an INTERMEDIATE `lin_array_allocate` builder body — the
    /// common map-shape combinator idiom:
    ///
    /// ```lin
    /// <T, U>(arr: T[], f: (T) => U): U[] =>
    ///   val result = lin_array_allocate(n)   // fresh, compiler-controlled allocation
    ///   ...                                  // write into result[i]
    ///   result                               // returned bare
    /// ```
    ///
    /// Returns `Some("result")` only when the body is a `Block` whose FINAL expression is a bare
    /// `Ident(name)` AND one of the block's statements is `val name = lin_array_allocate(..)`.
    /// Used to PIN that binding's element type to the declared-return element so monomorphization
    /// produces a flat allocation matching the flat reader (see `infer_function`).
    ///
    /// STRICT GATING (Phase 4.5 safety rule): the binding must be a direct `lin_array_allocate`
    /// call — never a slice/concat/parse or any other `Json[]`-returning call whose runtime
    /// representation the compiler does NOT control. A wrongly-pinned non-flat producer would be
    /// read flat by the concrete consumer → garbage. When the pattern doesn't match exactly, this
    /// returns `None` and the binding stays `Array(MAX)` (tagged, correct).
    fn intermediate_array_allocate_binding(body: &lin_parse::ast::Expr) -> Option<String> {
        use lin_parse::ast::{Expr, Pattern, Stmt};
        let Expr::Block(stmts, final_expr, _, _) = body else { return None };
        // The block's value must be a bare identifier.
        let Expr::Ident(returned, _) = final_expr.as_ref() else { return None };
        // That identifier must be bound by a `val <returned> = lin_array_allocate(..)` in the block.
        for stmt in stmts {
            if let Stmt::Val { pattern: Pattern::Ident(name, _), type_ann, value, .. } = stmt {
                if name == returned {
                    // A user-supplied annotation already fixes the element type — don't override it.
                    if type_ann.is_some() {
                        return None;
                    }
                    if let Expr::Call { func, .. } = value {
                        if matches!(func.as_ref(), Expr::Ident(n, _) if n == "lin_array_allocate") {
                            return Some(returned.clone());
                        }
                    }
                    // The name is rebound to something else — bail (stay correct/tagged).
                    return None;
                }
            }
        }
        None
    }

    /// Resolve a parameter/return type annotation, lowering every `Number` occurrence to a FRESH
    /// numerically-constrained quantified generic TypeVar (ADR-014, reversed). `Number` is sugar for
    /// an implicit `<T: numeric>`: the body type-checks because the bound guarantees a numeric family
    /// (arithmetic on the var is permitted in `infer_binary_op`), and monomorphization specializes the
    /// var per call site to the concrete family — native unboxed ops, zero runtime cost. Each `Number`
    /// (even nested, e.g. `Number[]` or `(Number) => Number`) mints its OWN id, so independent numeric
    /// params don't get tied together. A non-`Number` annotation resolves exactly as before.
    /// True for an annotation that is exactly the bare name `Number`. A `Number` RETURN annotation
    /// is special-cased (ADR-014, reversed): unlike a `Number` PARAMETER (which mints a fresh bound
    /// var the call site pins from the argument), a `Number` return can't be pinned from arguments,
    /// so it would be an un-inferrable free var. Instead the function's actual return is taken from
    /// the BODY's (already numeric, bound-guaranteed) type, and we only check the body is numeric.
    pub(crate) fn is_bare_number(type_ann: &lin_parse::ast::TypeExpr) -> bool {
        matches!(type_ann, lin_parse::ast::TypeExpr::Named(n, _) if n == "Number")
    }

    pub(crate) fn resolve_type_with_number(
        &mut self,
        type_ann: &lin_parse::ast::TypeExpr,
    ) -> Result<Type, String> {
        let env = self.env.clone();
        self.resolve_type_with_number_in(type_ann, &env)
    }

    /// As `resolve_type_with_number`, but resolves non-`Number` names against an explicitly supplied
    /// `env` (used by `forward_declare_functions`, whose scratch env binds the function's `<T>` type
    /// params). The numeric-bound mint still threads through `self` so the constraint table and id
    /// counter stay shared.
    pub(crate) fn resolve_type_with_number_in(
        &mut self,
        type_ann: &lin_parse::ast::TypeExpr,
        env: &crate::env::TypeEnv,
    ) -> Result<Type, String> {
        use lin_parse::ast::TypeExpr;
        match type_ann {
            TypeExpr::Named(name, _) if name == "Number" => {
                let id = self.next_generic_tv;
                self.next_generic_tv += 1;
                self.numeric_tvs.insert(id);
                Ok(Type::TypeVar(id))
            }
            TypeExpr::Array(inner, _) => {
                Ok(Type::Array(Box::new(self.resolve_type_with_number_in(inner, env)?)))
            }
            TypeExpr::FixedArray(types, _) => Ok(Type::FixedArray(
                types.iter().map(|t| self.resolve_type_with_number_in(t, env)).collect::<Result<_, _>>()?,
            )),
            TypeExpr::Union(types, _) | TypeExpr::TaggedUnion(types, _) => {
                let resolved: Result<Vec<Type>, String> =
                    types.iter().map(|t| self.resolve_type_with_number_in(t, env)).collect();
                Ok(Type::flatten_union(resolved?))
            }
            TypeExpr::Function(params, ret, _) => {
                let param_types: Result<Vec<Type>, String> =
                    params.iter().map(|p| self.resolve_type_with_number_in(p, env)).collect();
                let ret_type = self.resolve_type_with_number_in(ret, env)?;
                Ok(Type::func(param_types?, ret_type))
            }
            TypeExpr::Object(fields, _) => {
                let mut resolved = indexmap::IndexMap::new();
                for (key, te) in fields {
                    resolved.insert(key.clone(), self.resolve_type_with_number_in(te, env)?);
                }
                // Inline (anonymous) object annotation → UNSEALED.
                Ok(Type::object(resolved))
            }
            // Generic constructors (`Iterator<Number>`, alias applications, …) and all other leaves
            // resolve through the standard path. A `Number` nested inside a generic type ARGUMENT is
            // not lowered to a constrained var here (a documented first-cut limitation); it would
            // resolve via the standard resolver where `Number` is still unknown.
            _ => resolve_type(type_ann, env),
        }
    }

    /// Bind a destructuring PARAMETER pattern at function entry. `value_slot` is the slot already
    /// holding the incoming parameter value, `value_ty` its type, `span` the function span. The
    /// generated `Destructure`/`ArrayDestructure` statements are appended (in order) to `out` and
    /// become a preamble for the function body (see `infer_function`). This is the SAME code path
    /// the `val { a, b } = …` / `val [a, b] = …` statement forms use (`check_stmt`) — params and
    /// `val` destructuring stay consistent. Supports nested patterns (`[a, [b, c]]`,
    /// `{ p: { x } }`) by recursing through fresh intermediate slots, and a `...rest` element.
    ///
    /// Emits nothing for a `Pattern::Ident`/`Pattern::Wildcard` value (the param slot already
    /// binds the name) — only object/array patterns need a preamble.
    pub(crate) fn bind_destructure_param(
        &mut self,
        pattern: &Pattern,
        value_slot: usize,
        value_ty: &Type,
        span: Span,
        out: &mut Vec<TypedStmt>,
    ) {
        match pattern {
            Pattern::Object(fields, obj_rest, _) => {
                let mut typed_fields = Vec::new();
                // Sub-patterns that are themselves destructuring need their own preamble emitted
                // AFTER this Destructure has bound the field slot. Collected and recursed below.
                let mut nested: Vec<(usize, Pattern, Type)> = Vec::new();
                for f in fields.iter() {
                    let key = f.key.clone().or_else(|| match &f.pattern {
                        Pattern::Ident(n, _) => Some(n.clone()),
                        _ => None,
                    }).unwrap_or_default();
                    let field_ty = if let Type::Object { fields: ref obj_fields, .. } = value_ty {
                        obj_fields.get(&key).cloned().unwrap_or(Type::Null)
                    } else {
                        // KEEP: param type is AnyVal/union/generic — field type is dynamically unknowable;
                        // AnyVal is the correct static type for a field destructured from a dynamic record.
                        Type::TypeVar(u32::MAX)
                    };
                    let fslot = match &f.pattern {
                        Pattern::Ident(fname, name_span) => {
                            self.check_shadowing(fname, *name_span);
                            self.env.define_at(fname.clone(), field_ty.clone(), false, Some(*name_span))
                        }
                        Pattern::Object(..) | Pattern::Array(..) => {
                            let s = self.env.define("__destr_field".to_string(), field_ty.clone(), false);
                            nested.push((s, f.pattern.clone(), field_ty.clone()));
                            s
                        }
                        _ => self.env.define("_".to_string(), field_ty.clone(), false),
                    };
                    typed_fields.push((key, fslot, field_ty));
                }
                let rest_slot = obj_rest.as_ref().map(|rest_name| {
                    self.check_shadowing(rest_name, span);
                    // KEEP: the rest `...x` of an object destructure collects all remaining fields
                    // as an open record whose shape is statically unknown → AnyVal is correct here.
                    self.env.define(rest_name.clone(), Type::TypeVar(u32::MAX), false)
                });
                out.push(TypedStmt::Destructure {
                    obj_slot: value_slot,
                    value: TypedExpr::LocalGet { slot: value_slot, ty: value_ty.clone(), span },
                    obj_ty: value_ty.clone(),
                    fields: typed_fields,
                    rest: rest_slot,
                    span,
                });
                for (s, pat, ty) in nested {
                    self.bind_destructure_param(&pat, s, &ty, span, out);
                }
            }
            Pattern::Array(elements, arr_rest, _) => {
                // Element type: positional from a tuple/FixedArray (`[T0, T1]`), else the array's
                // element (`T[]` → T). Unknown for any other param type → Json wildcard.
                let elem_ty_at = |i: usize| -> Type {
                    match value_ty {
                        Type::FixedArray(types) => types.get(i).cloned().unwrap_or(Type::Null),
                        Type::Array(inner) => (**inner).clone(),
                        // KEEP: param type is AnyVal/union/generic — element type is dynamically
                        // unknowable; AnyVal is the correct static type for the destructured element.
                        _ => Type::TypeVar(u32::MAX),
                    }
                };
                let mut typed_elements = Vec::new();
                let mut nested: Vec<(usize, Pattern, Type)> = Vec::new();
                for (i, elem) in elements.iter().enumerate() {
                    let et = elem_ty_at(i);
                    let slot = match elem {
                        Pattern::Ident(name, name_span) => {
                            self.check_shadowing(name, *name_span);
                            self.env.define_at(name.clone(), et.clone(), false, Some(*name_span))
                        }
                        Pattern::Object(..) | Pattern::Array(..) => {
                            let s = self.env.define("__destr_elem".to_string(), et.clone(), false);
                            nested.push((s, elem.clone(), et.clone()));
                            s
                        }
                        _ => self.env.define("_".to_string(), et.clone(), false),
                    };
                    typed_elements.push((i, slot, et));
                }
                // The rest type mirrors the `val` path: an array of the (single) element type.
                let elem_ty_inner = elem_ty_at(0);
                let rest_info = arr_rest.as_ref().map(|rest_name| {
                    self.check_shadowing(rest_name, span);
                    let rest_ty = Type::Array(Box::new(elem_ty_inner.clone()));
                    let rest_slot = self.env.define(rest_name.clone(), rest_ty.clone(), false);
                    (rest_slot, rest_ty)
                });
                out.push(TypedStmt::ArrayDestructure {
                    arr_slot: value_slot,
                    value: TypedExpr::LocalGet { slot: value_slot, ty: value_ty.clone(), span },
                    elem_ty: elem_ty_inner,
                    elements: typed_elements,
                    rest: rest_info,
                    span,
                });
                for (s, pat, ty) in nested {
                    self.bind_destructure_param(&pat, s, &ty, span, out);
                }
            }
            // Ident/Wildcard params bind their name via the param slot itself — no preamble.
            _ => {}
        }
    }

    pub(crate) fn infer_function(
        &mut self,
        type_params: &[String],
        params: &[Param],
        return_type: &Option<lin_parse::ast::TypeExpr>,
        body: &Expr,
        span: Span,
        fn_name: Option<&str>,
    ) -> Result<TypedExpr, Diagnostic> {
        // Record scope depth before pushing function scope, so LocalGet can detect captures.
        let entry_scope_depth = self.env.scope_depth();
        self.function_scope_depths.push(entry_scope_depth);
        self.capture_stack.push(std::collections::HashMap::new());

        self.env.push_scope();

        // Bind generic type parameters to their quantified TypeVar ids so that bare `T`
        // annotations resolve. Reuse the assignment chosen at forward-declaration time (keyed by
        // the binding name) so the signature and body agree; for an anonymous generic lambda,
        // mint fresh ids on the fly. These TypeVars live in the ≥9000 range and so are never
        // globally solved — each call site instantiates them locally (Phase 0 monomorphization).
        // The guard is restored after the body so the param names don't leak (hygiene).
        let type_param_guard = self.bind_type_params(type_params, fn_name);

        let mut typed_params = Vec::new();
        // Destructuring stmts for params with non-Ident patterns (e.g. `{ name, age }: Json`).
        let mut param_destr_stmts: Vec<TypedStmt> = Vec::new();
        // Tracks whether a preceding parameter carried a default — once one does, every
        // following parameter must too (optional params must be last).
        let mut seen_default = false;

        for (i, param) in params.iter().enumerate() {
            let ty = if let Some(ref type_ann) = param.type_ann {
                self.resolve_type_with_number(type_ann).map_err(|e| Diagnostic::error(span, e))?
            } else {
                self.env.fresh_type_var()
            };

            let (name, name_span) = match &param.pattern {
                Pattern::Ident(name, span) => (name.clone(), Some(*span)),
                _ => (format!("__param_{}", i), None),
            };

            // Type-check the default value (if any) before defining this parameter's
            // slot, so it may reference earlier parameters but not itself. Enforce the
            // optional-last rule: a required parameter may not follow an optional one.
            let typed_default = match &param.default {
                Some(default_expr) => {
                    let typed = self.check_expr(default_expr, &ty)?;
                    seen_default = true;
                    Some(Box::new(typed))
                }
                None => {
                    if seen_default {
                        let dspan = name_span.unwrap_or(span);
                        return Err(Diagnostic::error(
                            dspan,
                            format!(
                                "required parameter '{}' cannot follow a parameter with a default value",
                                name
                            ),
                        ).with_help("give this parameter a default too, or move it before the optional parameters".to_string()));
                    }
                    None
                }
            };

            // Check for shadowing before defining the parameter slot.
            if let Some(ns) = name_span {
                self.check_shadowing(&name, ns);
            }
            let slot = self.env.define_at(name.clone(), ty.clone(), false, name_span);
            // Record a definition-site type entry for this parameter (LSP inlay hints). The `ty`
            // may still be an unsolved TypeVar here; it is zonked to its final solution when
            // appended to `span_type_map` at the end of `check_module`. Done for every parameter
            // with a name span (annotated or not) — the LSP decides which to hint. Metadata-only.
            if let Some(ns) = name_span {
                self.param_def_span_types.push((ns, ty.clone()));
            }
            typed_params.push(TypedParam {
                slot,
                name,
                ty: ty.clone(),
                default: typed_default,
            });

            // For destructuring patterns, emit synthetic Destructure/ArrayDestructure stmts into
            // the body preamble. Shares the `val`-destructuring code path (bind_destructure_param),
            // which also runs the inner-scope shadowing check (ADR-078) on each bound name.
            let param_slot = typed_params.last().unwrap().slot;
            self.bind_destructure_param(&param.pattern, param_slot, &ty, span, &mut param_destr_stmts);
        }

        let prev_fn = self.current_function.take();
        let prev_tail = self.in_tail_position;
        self.current_function = fn_name.map(|s| s.to_string());
        // Function body is always in tail position of itself.
        self.in_tail_position = self.current_function.is_some();
        // Push the self-slot for this function so infer_ident can suppress self-capture.
        // A forward-declared inner function (e.g. a local TCO recursive `val f = (...) => f(...)`)
        // references itself in its own body, but the closure env is built BEFORE the closure value
        // exists — a self-reference would require the env to contain a pointer to itself (circular).
        // The self-call resolves via the LLVM symbol directly, not through the env.
        let self_slot: Option<usize> = fn_name
            .and_then(|n| self.env.lookup(n).map(|info| info.slot))
            .filter(|&s| self.forward_declared.contains(&s));
        if let Some(s) = self_slot {
            self.current_fn_self_slots.push(s);
        }

        // Resolve the declared return type up front so the body can be CHECKED against it
        // (bidirectional), pushing the expected type into the body. Needed for singleton
        // string-literal refinement (ADR-034) — see infer_function_with_hints for the rationale.
        // A bare `Number` RETURN is treated as un-annotated (the body's numeric type flows through);
        // we record `number_return` so the post-check can require the body to be numeric.
        let number_return = return_type.as_ref().is_some_and(|rt| Self::is_bare_number(rt));
        let declared_ret = match return_type {
            Some(rt) if !Self::is_bare_number(rt) => {
                Some(self.resolve_type_with_number(rt).map_err(|e| Diagnostic::error(span, e))?)
            }
            _ => None,
        };
        // CHECK the body bidirectionally against the declared return type when that type is
        // structured (an object/named/union, or one mentioning a `StrLit` singleton). This pushes
        // the expected type into `if`/`match` arms (see `check_branch_against`), which:
        //   - refines object/string literals against the declared shape (ADR-034), and
        //   - lets one arm yield a `Json` value while another yields a concrete object literal,
        //     each checked against the declared return — fixing the match-arm-union-vs-declared-
        //     object bug (previously the arms were inferred independently, unioned into
        //     `Json | {concrete}`, and that union rejected against `R`).
        // `checked_against_declared` records that `check_expr` already enforced compatibility, so
        // the post-pass `types_compatible(body_ty, declared)` re-check (which would reject the
        // surviving `Json | {R}` union type) is skipped.
        let mut checked_against_declared = false;
        // Phase 4.5b: pin an INTERMEDIATE `val result = lin_array_allocate(n)` binding's element
        // type to the declared-return element. Save/restore the hint so nested functions and
        // siblings are unaffected (hygiene). See `intermediate_array_allocate_binding` + ADR.
        let prev_alloc_hint = self.array_alloc_elem_hint.take();
        if let Some(Type::Array(elem)) = &declared_ret {
            let elem_is_wildcard = matches!(elem.as_ref(), Type::TypeVar(n) if *n == u32::MAX);
            if !elem_is_wildcard {
                if let Some(binding) = Self::intermediate_array_allocate_binding(body) {
                    self.array_alloc_elem_hint = Some((binding, (**elem).clone()));
                }
            }
        }
        // Promote the forward-declared return type to the RESOLVED declared_ret BEFORE checking
        // the body. Forward-declare runs with placeholder type bodies (e.g. `Named("Cursor")`)
        // because type aliases are resolved during check_stmt, which runs AFTER both forward-
        // declare passes. Without this, a recursive self-call inside the body sees the unresolved
        // `Named("Cursor")` return type rather than the sealed expanded type, so the call's result
        // type is `Named("Cursor")` (non-sealed). That propagates into if/match phi joins and
        // prevents the outer object literal from auto-sealing (its "node" field appears unsealed).
        // By patching the env slot here — before the body check — recursive calls inside the body
        // already see the correct sealed_Cursor type, so all branches produce sealed_Cursor and
        // the phi stays sealed.
        //
        // EXCEPTION: do NOT patch when the promoted return is a pure all-scalar sealed record.
        // For those, the `Named(...)` placeholder left in the env is what makes `unify_types`
        // produce a Union intermediate for if-branches (sealed ≠ Named → Union). That Union causes
        // a boxing Coerce to be emitted in `coerce_if_branch`, which prevents the function param
        // from flowing directly into the Phi. Without that alias break the param joins the
        // TailCall arg's carry class and is marked escaping, suppressing Stage-4 stack allocation
        // for the TCO construction. Records with pointer/sum-type fields are not all-scalar, so
        // they still get the patch and retain the sealed-field-read optimization.
        if let (Some(name), Some(ref promoted_ret)) = (fn_name, &declared_ret) {
            if !is_all_scalar_sealed_record(promoted_ret) {
                if let Some(binding) = self.env.lookup(name) {
                    if self.forward_declared.contains(&binding.slot) {
                        if let Type::Function { params, required, lset, .. } = binding.ty.clone() {
                            // Promote Named(...) param types to the freshly-resolved types.
                            // forward_declare_functions_in resolves param annotations while type
                            // aliases are still Named(...) placeholders, so the env's param types
                            // may be Named("Foo") rather than the expanded sealed Object. A caller
                            // that reads this function type later sees Named("Foo") as the param
                            // type → is_union_ty = true → boxing coerce → TaggedVal* passed as
                            // LinMap* → heap-buffer-overflow. Only promote Named(...) params —
                            // leave TypeVars in place so unannotated-param inference is not disrupted.
                            //
                            // Also promote Union([Named("T"), Null]) — a nullable union whose record
                            // type was still a placeholder at forward_declare time. The resolver
                            // leaves these as Named-alias unions; by the time the body runs the real
                            // type is available in `tp.ty`. Leaving them unreplaced causes downstream
                            // IR lowering to produce Coerce instructions with `to_ty = Union([Named, Null])`,
                            // which `repr::is_named_nullable_union` then treats as NullableRecord
                            // regardless of whether the Named type is actually a sealed record.
                            let promoted_params: Vec<Type> = params.iter()
                                .zip(typed_params.iter())
                                .map(|(old, tp)| {
                                    if matches!(old, Type::Named(_)) || is_named_nullable_union_ty(old) {
                                        tp.ty.clone()
                                    } else {
                                        old.clone()
                                    }
                                })
                                .collect();
                            self.env.update_type(name, Type::Function {
                                params: promoted_params,
                                ret: Box::new(promoted_ret.clone()),
                                required,
                                lset,
                            });
                        }
                    }
                }
            }
        }
        // Promote Named(...) param types for forward-declared functions that have NO declared
        // return annotation. The block above only fires when declared_ret.is_some(), so functions
        // without a return annotation would still expose Named(...) placeholder param types to
        // callers, causing the same boxing coerce bug.
        if let (Some(name), None) = (fn_name, &declared_ret) {
            if let Some(binding) = self.env.lookup(name) {
                if self.forward_declared.contains(&binding.slot) {
                    if let Type::Function { params, ret, required, lset } = binding.ty.clone() {
                        let promoted_params: Vec<Type> = params.iter()
                            .zip(typed_params.iter())
                            .map(|(old, tp)| {
                                if matches!(old, Type::Named(_)) || is_named_nullable_union_ty(old) {
                                    tp.ty.clone()
                                } else {
                                    old.clone()
                                }
                            })
                            .collect();
                        self.env.update_type(name, Type::Function {
                            params: promoted_params,
                            ret,
                            required,
                            lset,
                        });
                    }
                }
            }
        }
        let typed_body_raw = match &declared_ret {
            Some(declared) if super::expr::expected_pushes_into_branches(declared) => {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            // Tuple (FixedArray) declared return with an array-literal body: check bidirectionally
            // so the positional element types are validated against the declared tuple. Only fires
            // when the body (or block's final expression) is itself an array literal — `if`/`match`/
            // `??`/call bodies with a tuple return still infer bottom-up, preserving existing
            // behaviour for all non-literal bodies. The `check_expr(body, FixedArray)` path in
            // `expr.rs` handles both bare array literals (direct `(Expr::Array, Type::FixedArray)`
            // match) and block-ending-in-array-literal (the `block_push` special case for FixedArray
            // + array-literal tail in `check_expr`'s Block handling).
            Some(declared @ Type::FixedArray(_)) if Self::body_tail_is_array_literal(body) => {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            // A typed index-signature MAP declared return (`{ String: T }`) whose body is a generic
            // CALL / DOT-CALL: route through `check_expr` so the expected map type drives the call's
            // generic inference (ADR-085) — e.g. `(stops): M => stops.map(...).fromEntries()`, where
            // the expected `M = { String: UInt32 }` solves `fromEntries`'s `T` and flows back up the
            // chain. `check_expr` falls through to `infer_expr` + the SAME post-pass compatibility
            // check for any other map-returning body, so non-call bodies are unaffected. (`Map` is
            // not in `expected_pushes_into_branches`, so the first arm does not cover this.)
            Some(declared @ Type::Map { .. })
                if matches!(Self::body_tail_expr(body), Some(Expr::Call { .. } | Expr::DotCall { .. })) =>
            {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            // Phase 4.5: a generic combinator whose body is `=> arrayAllocate(n)` and whose
            // declared return is an `Array(_)` must be CHECKED against that return so the fresh
            // allocation's Json-wildcard element type is refined to the declared element (the
            // generic param `T`). Monomorphization then turns `Array(T)` into a concrete
            // `Array(Int32)`, letting codegen emit a flat allocation that matches the flat reader.
            // Inferring the body (the default) would leave it `Array(MAX)` (tagged) → mismatch.
            // Gated to the allocation intrinsic so no other array-returning body changes behaviour.
            Some(declared @ Type::Array(_)) if Self::body_is_fresh_array_allocate(body) => {
                self.check_expr(body, declared)?
            }
            // A `Float32` declared return: route the body through `check_expr` so a bare float
            // literal body (`(): Float32 => 0.25`) adopts `Float32` instead of inferring `Float64`
            // and failing the post-pass compatibility check (spec §21, float counterpart of the
            // integer-literal context rule). For any non-float-literal body `check_expr` falls
            // through to `infer_expr` + the same compatibility check, so behaviour is unchanged.
            // (Non-default sized integers and `Float32` are now also handled by the first arm via
            // `expected_pushes_scalar_width` inside `expected_pushes_into_branches`; this arm
            // remains as a precise fallback for the bare-literal/compatibility-message path.)
            Some(declared @ Type::Float32) => {
                checked_against_declared = true;
                let typed = self.check_expr(body, declared)?;
                if !self.types_compatible(&typed.ty(), declared) {
                    let body_ty = typed.ty();
                    let mut msg = format!(
                        "Function body has type {}, declared return type is {}",
                        body_ty, declared
                    );
                    if let Some(breakdown) = self.explain_mismatch(&body_ty, declared) {
                        msg.push_str(&breakdown);
                    }
                    return Err(Diagnostic::error(span, msg));
                }
                typed
            }
            _ => self.infer_expr(body)?,
        };
        self.array_alloc_elem_hint = prev_alloc_hint;
        // Wrap body in a Block with destructuring preamble if needed.
        let typed_body = if param_destr_stmts.is_empty() {
            typed_body_raw
        } else {
            let body_ty = typed_body_raw.ty();
            TypedExpr::Block {
                stmts: param_destr_stmts,
                expr: Box::new(typed_body_raw),
                ty: body_ty,
                span,
            }
        };
        let body_ty = typed_body.ty();

        self.current_function = prev_fn;
        self.in_tail_position = prev_tail;
        // Pop the self-slot we pushed on entry (if any).
        if self_slot.is_some() {
            self.current_fn_self_slots.pop();
        }
        self.env.pop_scope();
        // Restore any type aliases shadowed by this function's generic params (hygiene).
        self.unbind_type_params(type_param_guard);

        self.function_scope_depths.pop();
        let captures_map = self.capture_stack.pop().unwrap_or_default();
        let mut captures: Vec<Capture> = captures_map.into_values().collect();
        // Stable ordering by outer_slot for deterministic codegen.
        captures.sort_by_key(|c| c.outer_slot);

        let ret_type = if let Some(declared) = declared_ret {
            // A `: Null` declared return is the unit/void position: the body's value is DISCARDED
            // (codegen gives such a function a void LLVM signature and `Return(None)`). Accept ANY
            // body type there — this is what lets a void-returning function END in an assignment
            // expression (now value-typed per spec §8: `m[k] = v` evaluates to `v`) or any other
            // value statement without an artificial `; null` tail. The body value is released at
            // scope exit (see `lower_function_expr`'s void return-keep handling).
            let null_discards = matches!(declared, Type::Null);
            if !null_discards
                && !checked_against_declared
                && !self.types_compatible(&body_ty, &declared)
            {
                let mut msg = format!(
                    "Function body has type {}, declared return type is {}",
                    body_ty, declared
                );
                if let Some(breakdown) = self.explain_mismatch(&body_ty, &declared) {
                    msg.push_str(&breakdown);
                }
                return Err(Diagnostic::error(span, msg));
            }
            // When the declared return is an unsealed object but the body inferred a structurally
            // identical SEALED object, prefer the sealed type: the sealed repr is strictly better
            // (no TAG_MAP allocs), and the two types are compat-equal (sealed flag is invisible to
            // `types_compatible`). This lets a function declared as `: Cursor` that actually
            // returns a sealed struct propagate the sealed repr through recursive calls and if
            // merges instead of degrading every phi to a boxed TAG_MAP.
            let promote_to_sealed = matches!((&declared, &body_ty),
                (Type::Object { fields: df, sealed: false, .. }, Type::Object { fields: bf, sealed: true, .. })
                if df == bf);
            if promote_to_sealed { body_ty } else { declared }
        } else {
            // A bare `Number` return (ADR-014, reversed): require the body to be numeric (or itself
            // a numeric-bounded var that monomorphizes to a numeric family), then return the body's
            // type so the call site can pin it. A non-numeric body is rejected here.
            if number_return
                && !body_ty.is_numeric()
                && !matches!(body_ty, Type::TypeVar(id) if self.numeric_tvs.contains(&id))
            {
                return Err(Diagnostic::error(
                    span,
                    format!("Function body has type {}, declared return type is Number (a numeric type)", body_ty),
                ).with_help("a `Number` return requires the body to evaluate to a numeric family".to_string()));
            }
            body_ty
        };

        let lambda_id = self.next_lambda_id();
        Ok(TypedExpr::Function {
            name: None,
            params: typed_params,
            body: Box::new(typed_body),
            ret_type,
            captures,
            span,
            lambda_id,
        })
    }

    /// Like infer_function, but substitutes TypeVar parameter types with hints from expected_params.
    /// `expected_ret` is the expected return type from the calling context (e.g. TypeVar for f: Function).
    pub(crate) fn infer_function_with_hints(
        &mut self,
        type_params: &[String],
        params: &[Param],
        return_type: &Option<lin_parse::ast::TypeExpr>,
        body: &Expr,
        span: Span,
        fn_name: Option<&str>,
        expected_params: &[Type],
        expected_ret: &Type,
    ) -> Result<TypedExpr, Diagnostic> {
        let entry_scope_depth = self.env.scope_depth();
        self.function_scope_depths.push(entry_scope_depth);
        self.capture_stack.push(std::collections::HashMap::new());

        self.env.push_scope();

        // Bind generic type params (see `infer_function` for rationale).
        let type_param_guard = self.bind_type_params(type_params, fn_name);

        let mut typed_params = Vec::new();
        let mut param_destr_stmts: Vec<TypedStmt> = Vec::new();
        let mut seen_default = false;
        for (i, param) in params.iter().enumerate() {
            // Use the declared annotation if present; otherwise use the hint from expected_params.
            let ty = if let Some(ref type_ann) = param.type_ann {
                // NESTED-`Number` UNIFICATION (ADR-014, reversed): a bare `Number` lambda parameter
                // whose EXPECTED type (from the enclosing combinator — e.g. `.map`'s callback param,
                // which is the receiver's element type) is ALSO a numeric-bounded var should REUSE
                // that var rather than mint a fresh independent one. This ties the inner callback's
                // numeric family to the array element it consumes, so a function like
                // `(xs: Number[]) => xs.map((v: Number) => v*2)` has its return pinned by `xs`'s
                // element family at the call site instead of leaving an un-inferrable free body var.
                // Both bounds are `numeric`, so reusing the outer var is sound (same constraint). A
                // non-`Number` annotation, or a hint that isn't a numeric-bounded var, resolves
                // normally (each `Number` otherwise mints its own var — the independent-param design).
                if Self::is_bare_number(type_ann)
                    && i < expected_params.len()
                    && matches!(&expected_params[i], Type::TypeVar(id) if self.numeric_tvs.contains(id))
                {
                    expected_params[i].clone()
                } else {
                    self.resolve_type_with_number(type_ann).map_err(|e| Diagnostic::error(span, e))?
                }
            } else if i < expected_params.len() && !matches!(expected_params[i], Type::TypeVar(_)) {
                expected_params[i].clone()
            } else if i < expected_params.len()
                && matches!(expected_params[i], Type::TypeVar(n) if n == u32::MAX)
            {
                // The expected param is the `Json` wildcard (`TypeVar(MAX)`) — e.g. the element
                // param of the `for` wrapper's `(Json, Int32) => Json` callback. Bind the param
                // DIRECTLY to `Json` rather than minting a fresh inference var: a fresh var here
                // would be left unsolved for an ambiguous element (a `[]`+push array) and default
                // to the wrong scalar (the regression that surfaced as an `i8` element). This
                // matches the opaque `Function` behaviour, where a Json-wildcard param binds to
                // Json directly. (A non-MAX generic `T`, e.g. map/filter's element, still mints a
                // fresh var below so the receiver can pin it.)
                Type::TypeVar(u32::MAX)
            } else {
                self.env.fresh_type_var()
            };

            let (name, name_span) = match &param.pattern {
                Pattern::Ident(name, span) => (name.clone(), Some(*span)),
                _ => (format!("__param_{}", i), None),
            };

            // Type-check the default before defining this param's slot (earlier params
            // are in scope; self-reference is not). Enforce optional-last.
            let typed_default = match &param.default {
                Some(default_expr) => {
                    let typed = self.check_expr(default_expr, &ty)?;
                    seen_default = true;
                    Some(Box::new(typed))
                }
                None => {
                    if seen_default {
                        return Err(Diagnostic::error(
                            span,
                            format!(
                                "required parameter '{}' cannot follow a parameter with a default value",
                                name
                            ),
                        ).with_help("give this parameter a default too, or move it before the optional parameters".to_string()));
                    }
                    None
                }
            };

            if let Some(ns) = name_span {
                self.check_shadowing(&name, ns);
            }
            let slot = self.env.define(name.clone(), ty.clone(), false);
            // Record a definition-site type entry for this parameter (LSP inlay hints). Here `ty`
            // is usually already the resolved hint from the call context (e.g. a `for` callback's
            // element type); any residual TypeVar is zonked when appended to `span_type_map` at
            // the end of `check_module`. Metadata-only. See `infer_function` for the rationale.
            if let Some(ns) = name_span {
                self.param_def_span_types.push((ns, ty.clone()));
            }
            typed_params.push(TypedParam { slot, name, ty: ty.clone(), default: typed_default });

            // Destructuring param → preamble stmts, via the shared val-destructuring code path
            // (also runs the inner-scope shadowing check, ADR-078, on each bound name).
            let param_slot = typed_params.last().unwrap().slot;
            self.bind_destructure_param(&param.pattern, param_slot, &ty, span, &mut param_destr_stmts);
        }

        // OPTIONAL ITERATOR-CALLBACK INDEX PARAM (arity-width subtyping, in-place adapter).
        // The iterable combinators expect a callback whose trailing parameter(s) are the 0-based
        // `Int32` SOURCE index (`for`/`map`/`filter`/`while`: `(item, i)`; `reduce`: `(acc, item, i)`).
        // A user may write a SHORTER callback (`item => …`) — compat.rs's arity-width subtyping makes
        // that assignable. But the COMPILED closure must still have the full arity the caller invokes
        // it with: the intrinsic loop passes the index unconditionally, and a Tier-B wrapper calls
        // `f(item, idx)`. So when the EXPECTED type declares MORE params than the lambda, and each
        // extra trailing expected param is `Int32`, PAD the typed function with synthetic, unused
        // `Int32` parameters (`__idx{n}`). This is the in-place "adapter": the runtime closure gains
        // the trailing index slot(s) the caller supplies, the body ignores them, and the inline fast
        // path (ADR-044) is preserved (no captures added, no thunk). A non-`Int32` extra expected
        // param is NOT padded (it would be a genuine arity mismatch, rejected at the call site).
        if params.len() < expected_params.len() {
            for (k, extra) in expected_params[params.len()..].iter().enumerate() {
                if matches!(extra, Type::Int32) {
                    let name = format!("__idx{}", k);
                    let slot = self.env.define(name.clone(), Type::Int32, false);
                    typed_params.push(TypedParam {
                        slot,
                        name,
                        ty: Type::Int32,
                        default: None,
                    });
                }
            }
        }
        // INDEX-PARAM ANNOTATION VALIDATION: if the user explicitly annotated the parameter that
        // lines up with the EXPECTED TRAILING `Int32` index slot, it must be annotated `Int32` (an
        // unannotated param already infers `Int32` via the `expected_params[i]` hint above). Any other
        // annotation (e.g. `(x, i: String) => …`) is a clear, dedicated error rather than the generic
        // "Argument has type …" mismatch surfaced later at the call site.
        //
        // Restricted to the LAST expected slot (`i == expected_params.len() - 1`): the index is
        // always the final callback parameter (`map`/`filter`'s `(item, idx)`, `reduce`'s
        // `(acc, item, idx)`). Without this guard a NON-index leading param whose substituted
        // generic happens to resolve to `Int32` (e.g. `map`'s element `T = Int32` for an `Int32[]`)
        // would be misreported as "the index parameter must be Int32" when annotated with a wrong
        // type — masking the precise "expected Int32, got String" arg-mismatch the call site emits.
        for (i, param) in params.iter().enumerate() {
            if !expected_params.is_empty()
                && i == expected_params.len() - 1
                && matches!(expected_params[i], Type::Int32)
                && param.type_ann.is_some()
                && !matches!(typed_params[i].ty, Type::Int32)
            {
                let pspan = match &param.pattern {
                    Pattern::Ident(_, s) => *s,
                    _ => span,
                };
                return Err(Diagnostic::error(
                    pspan,
                    "the index parameter of an iterator callback must be Int32".to_string(),
                )
                .with_help(
                    "the optional trailing parameter of for/map/filter/reduce/while (and find/some/\
                     every/…) is the 0-based source index; annotate it `Int32` or leave it \
                     unannotated".to_string(),
                ));
            }
        }

        let prev_fn = self.current_function.take();
        let prev_tail = self.in_tail_position;
        self.current_function = fn_name.map(|s| s.to_string());
        self.in_tail_position = self.current_function.is_some();
        // Push the self-slot (same rationale as infer_function).
        let self_slot: Option<usize> = fn_name
            .and_then(|n| self.env.lookup(n).map(|info| info.slot))
            .filter(|&s| self.forward_declared.contains(&s));
        if let Some(s) = self_slot {
            self.current_fn_self_slots.push(s);
        }

        // Resolve the declared return type up front so the body can be CHECKED against it
        // (bidirectional). This pushes the expected type into the body — needed for singleton
        // string-literal refinement (ADR-034): a `{ "type": "success", .. }` literal in the
        // body narrows its discriminant to the expected `StrLit` variant. Falls back to plain
        // inference when there is no annotation. A bare `Number` return is treated as un-annotated
        // (see `infer_function`); the body's numeric type flows through.
        let number_return = return_type.as_ref().is_some_and(|rt| Self::is_bare_number(rt));
        let declared_ret = match return_type {
            Some(rt) if !Self::is_bare_number(rt) => {
                Some(self.resolve_type_with_number(rt).map_err(|e| Diagnostic::error(span, e))?)
            }
            _ => None,
        };
        // See `infer_function` for the rationale: push a structured declared return type into the
        // body's `if`/`match` arms (fixes the match-arm-union-vs-declared-object bug).
        let mut checked_against_declared = false;
        // Phase 4.5b: pin an INTERMEDIATE alloc binding (see `infer_function`).
        let prev_alloc_hint = self.array_alloc_elem_hint.take();
        if let Some(Type::Array(elem)) = &declared_ret {
            let elem_is_wildcard = matches!(elem.as_ref(), Type::TypeVar(n) if *n == u32::MAX);
            if !elem_is_wildcard {
                if let Some(binding) = Self::intermediate_array_allocate_binding(body) {
                    self.array_alloc_elem_hint = Some((binding, (**elem).clone()));
                }
            }
        }
        let typed_body_raw = match &declared_ret {
            Some(declared) if super::expr::expected_pushes_into_branches(declared) => {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            // Tuple (FixedArray) declared return with an array-literal body: same as the first
            // `infer_function` copy above — see there for the full rationale.
            Some(declared @ Type::FixedArray(_)) if Self::body_tail_is_array_literal(body) => {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            // A typed index-signature MAP declared return (`{ String: T }`) whose body is a generic
            // CALL / DOT-CALL: route through `check_expr` so the expected map type drives the call's
            // generic inference (ADR-085) — e.g. `(stops): M => stops.map(...).fromEntries()`, where
            // the expected `M = { String: UInt32 }` solves `fromEntries`'s `T` and flows back up the
            // chain. `check_expr` falls through to `infer_expr` + the SAME post-pass compatibility
            // check for any other map-returning body, so non-call bodies are unaffected. (`Map` is
            // not in `expected_pushes_into_branches`, so the first arm does not cover this.)
            Some(declared @ Type::Map { .. })
                if matches!(Self::body_tail_expr(body), Some(Expr::Call { .. } | Expr::DotCall { .. })) =>
            {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            // Phase 4.5: a generic combinator whose body is `=> arrayAllocate(n)` and whose
            // declared return is an `Array(_)` must be CHECKED against that return so the fresh
            // allocation's Json-wildcard element type is refined to the declared element (the
            // generic param `T`). Monomorphization then turns `Array(T)` into a concrete
            // `Array(Int32)`, letting codegen emit a flat allocation that matches the flat reader.
            // Inferring the body (the default) would leave it `Array(MAX)` (tagged) → mismatch.
            // Gated to the allocation intrinsic so no other array-returning body changes behaviour.
            Some(declared @ Type::Array(_)) if Self::body_is_fresh_array_allocate(body) => {
                self.check_expr(body, declared)?
            }
            // A `Float32` declared return: route the body through `check_expr` so a bare float
            // literal body (`(): Float32 => 0.25`) adopts `Float32` instead of inferring `Float64`
            // and failing the post-pass compatibility check (spec §21, float counterpart of the
            // integer-literal context rule). For any non-float-literal body `check_expr` falls
            // through to `infer_expr` + the same compatibility check, so behaviour is unchanged.
            // (Non-default sized integers and `Float32` are now also handled by the first arm via
            // `expected_pushes_scalar_width` inside `expected_pushes_into_branches`; this arm
            // remains as a precise fallback for the bare-literal/compatibility-message path.)
            Some(declared @ Type::Float32) => {
                checked_against_declared = true;
                let typed = self.check_expr(body, declared)?;
                if !self.types_compatible(&typed.ty(), declared) {
                    let body_ty = typed.ty();
                    let mut msg = format!(
                        "Function body has type {}, declared return type is {}",
                        body_ty, declared
                    );
                    if let Some(breakdown) = self.explain_mismatch(&body_ty, declared) {
                        msg.push_str(&breakdown);
                    }
                    return Err(Diagnostic::error(span, msg));
                }
                typed
            }
            // No DECLARED (written) return on this lambda, but the calling context supplied a
            // CONCRETE expected return type (ADR-085). Check the body against it bidirectionally so
            // a structured expected return (especially a TUPLE / record / map) flows into the body
            // — e.g. `.map(stop => [stop, 100])` where the callback's expected return is the solved
            // `[String, UInt32]`: the body's array literal is then checked against that tuple shape
            // and forms a tuple, instead of inferring the unioned `(String|Int32)[]`. Gated to a
            // fully-concrete (no generic type var) STRUCTURED expected return so an ordinary
            // callback whose return is still a free generic `U` (the common case) keeps plain
            // inference and stays free for the call site to solve from the body. The post-pass
            // `ret_type` reconciliation below still records the body's resulting type.
            None if Self::expected_ret_drives_body(expected_ret) => {
                self.check_expr(body, expected_ret)?
            }
            _ => self.infer_expr(body)?,
        };
        self.array_alloc_elem_hint = prev_alloc_hint;
        let typed_body = if param_destr_stmts.is_empty() {
            typed_body_raw
        } else {
            let body_ty = typed_body_raw.ty();
            TypedExpr::Block {
                stmts: param_destr_stmts,
                expr: Box::new(typed_body_raw),
                ty: body_ty,
                span,
            }
        };
        let body_ty = typed_body.ty();

        self.current_function = prev_fn;
        self.in_tail_position = prev_tail;
        // Pop the self-slot we pushed on entry (if any).
        if self_slot.is_some() {
            self.current_fn_self_slots.pop();
        }
        self.env.pop_scope();
        // Restore any type aliases shadowed by this function's generic params (hygiene).
        self.unbind_type_params(type_param_guard);

        self.function_scope_depths.pop();
        let captures_map = self.capture_stack.pop().unwrap_or_default();
        let mut captures: Vec<Capture> = captures_map.into_values().collect();
        captures.sort_by_key(|c| c.outer_slot);

        // A bare `Number` return (ADR-014, reversed): require the body to be numeric (or a
        // numeric-bounded var), then surface the body's type so the call site can pin it.
        if number_return {
            if !body_ty.is_numeric()
                && !matches!(body_ty, Type::TypeVar(id) if self.numeric_tvs.contains(&id))
            {
                return Err(Diagnostic::error(
                    span,
                    format!("Function body has type {}, declared return type is Number (a numeric type)", body_ty),
                ).with_help("a `Number` return requires the body to evaluate to a numeric family".to_string()));
            }
            let lambda_id = self.next_lambda_id();
            return Ok(TypedExpr::Function {
                name: None,
                params: typed_params,
                body: Box::new(typed_body),
                ret_type: body_ty,
                captures,
                span,
                lambda_id,
            });
        }

        let ret_type = if let Some(declared) = declared_ret {
            if !checked_against_declared && !self.types_compatible(&body_ty, &declared) {
                let mut msg = format!(
                    "Function body has type {}, declared return type is {}",
                    body_ty, declared
                );
                if let Some(breakdown) = self.explain_mismatch(&body_ty, &declared) {
                    msg.push_str(&breakdown);
                }
                return Err(Diagnostic::error(span, msg));
            }
            declared
        } else if matches!(expected_ret, Type::TypeVar(id)
            if *id >= 9001 && *id != u32::MAX)
            && (!matches!(body_ty, Type::TypeVar(_))
                || matches!(body_ty, Type::TypeVar(id) if self.numeric_tvs.contains(&id)))
        {
            // Expected return is a QUANTIFIED GENERIC type parameter (`<U>`, id ≥ 9001) and the
            // body has a concrete type: surface the concrete `body_ty` as the lambda's return.
            // This is what lets a higher-order generic call (`mymap(arr, x => x*2)` where
            // `mymap`'s `f: (T) => U`) bind `U` from the lambda body — the call site's
            // `collect_and_save_subs` reads the lambda's concrete return and the result type
            // `U[]` becomes `Int32[]`, so monomorphization can specialize. Forcing the bare
            // generic TypeVar here (as the polymorphic-slot case below does) would leave `U`
            // uninferrable and the call would fall back to a boxed copy.
            // A body that is a numeric-bounded `Number` var (ADR-014, reversed) is ALSO surfaced
            // here (not a free polymorphic slot): it pins the combinator's `U` to that var so a
            // nested `(xs: Number[]) => xs.map((v: Number) => v*2)` propagates the element family
            // (`v` reuses `xs`'s element var) into the return — otherwise `U` stays an independent
            // free var and the outer call can't infer it (the bug-#4 nested-callback case).
            body_ty
        } else if matches!(expected_ret, Type::TypeVar(_)) {
            // Expected return is a TypeVar (e.g. worker reply, promise result, or a Json/`Function`
            // polymorphic slot). Use TypeVar so codegen boxes the concrete result — ensures a
            // consistent tagged calling convention when the closure is called through a
            // polymorphic slot.
            expected_ret.clone()
        } else if expected_ret.is_numeric()
            && body_ty.is_numeric()
            && body_ty != *expected_ret
            && self.types_compatible(&body_ty, expected_ret)
        {
            // Implicit numeric WIDENING at the lambda's return (spec §21.4): the expected function
            // type declares a wider numeric return (`([Int32, UInt8], …) => Int32` comparator whose
            // body is a `UInt8` subtraction, `val f: (UInt8) => Int32 = (x) => x`). Record the
            // EXPECTED type as the lambda's return so its signature matches the slot it flows
            // into; lowering then materialises the zext/sext/fpext on the return path
            // (`lower_function_expr_with_id`'s return coercion). Recording the narrower body type
            // left the closure returning e.g. an `i8` where every caller reads an `i32`.
            expected_ret.clone()
        } else if fn_name.is_some()
            && !expected_ret.contains_type_var()
            && !matches!(expected_ret, Type::Null | Type::Never)
            && !body_ty.contains_type_var()
        {
            // ANNOTATED BINDING (`val f: (A) => R = (x) => …`, the only caller passing `fn_name`):
            // the binding is typed by the annotation, so the emitted function must return exactly
            // `R`. A body that cannot flow into `R` (`val h: (Int32) => Int8 = (x) => x`) is an
            // error — recording `body_ty` produced a closure whose return disagreed with every
            // caller (an `Int8` returning 1000, or a codegen panic for a `String` body). A
            // compatible body records `R` and lowering coerces it on the return path. (A
            // `Null`/`Never` expected return is a side-effect function: any body is accepted.)
            if !self.types_compatible(&body_ty, expected_ret) {
                let mut msg = format!(
                    "Function body has type {}, but the annotation expects return type {}",
                    body_ty, expected_ret
                );
                if let Some(breakdown) = self.explain_mismatch(&body_ty, expected_ret) {
                    msg.push_str(&breakdown);
                }
                return Err(Diagnostic::error(body.span(), msg));
            }
            expected_ret.clone()
        } else {
            body_ty
        };

        let lambda_id = self.next_lambda_id();
        Ok(TypedExpr::Function {
            name: None,
            params: typed_params,
            body: Box::new(typed_body),
            ret_type,
            captures,
            span,
            lambda_id,
        })
    }

    /// The function-type annotation that governs a non-generic function literal bound by `val`
    /// / `var` (ADR-091): the annotation expanded through named aliases, as `(params, ret)`, or
    /// `None` when the literal is generic, the annotation is not a function type, or it mentions
    /// a type variable (the opaque `Function` = `(AnyVal) => AnyVal`, or a generic signature) —
    /// those keep the ordinary unguided inference and compatibility rules.
    pub(crate) fn fn_literal_annotation(&self, value: &Expr, expected: &Type) -> Option<(Vec<Type>, Type)> {
        let Expr::Function { type_params, .. } = value else { return None };
        if !type_params.is_empty() {
            return None;
        }
        let expanded = match expected {
            Type::Named(_) => self.resolve_named_body(expected)?,
            other => other.clone(),
        };
        match expanded {
            Type::Function { ref params, ref ret, .. } if !expanded.contains_type_var() => {
                Some((params.clone(), (**ret).clone()))
            }
            _ => None,
        }
    }

    /// Check a non-generic function literal bound under a CONCRETE function-type annotation
    /// (`val`/`var`; see `fn_literal_annotation`). The binding is typed by the ANNOTATION, so the
    /// emitted function must have exactly the annotation's signature (ADR-091):
    ///
    /// - Arity: `required <= annotated params <= literal params` — trailing literal params beyond
    ///   the annotation must have defaults (filled in here, since callers never pass them).
    /// - When the literal's own param annotations / declared return match the annotation (or are
    ///   omitted), it is checked directly against it (`infer_function_with_hints`).
    /// - Otherwise it is DESUGARED into an adapter whose params take the annotation's types and
    ///   whose body rebinds each original param (`val x: L = __adapt_0` — an implicit widening, or
    ///   a narrowing error), binds defaulted extras, and checks the original body at the literal's
    ///   declared return (`val __adapt_ret: Lr = body`) before the result widens to the annotated
    ///   return (or is discarded for a `Null` annotation). Callers keep the annotation's
    ///   signature; the literal's narrower/wider types are coerced at this one boundary.
    pub(crate) fn check_fn_literal_against_annotation(
        &mut self,
        value: &Expr,
        ann_params: &[Type],
        ann_ret: &Type,
        fn_name: Option<&str>,
    ) -> Result<TypedExpr, Diagnostic> {
        let Expr::Function { type_params, params, return_type, body, span, full_span } = value else {
            unreachable!("check_fn_literal_against_annotation: not a function literal")
        };
        let ann_ty = Type::Function {
            params: ann_params.to_vec(),
            ret: Box::new(ann_ret.clone()),
            required: ann_params.len(),
            lset: crate::types::LambdaSet::Top,
        };
        let required = params.iter().filter(|p| p.default.is_none()).count();
        if !(required <= ann_params.len() && ann_params.len() <= params.len()) {
            return Err(Diagnostic::error(
                *span,
                format!(
                    "function literal takes {} parameter(s){}, but the annotation {} declares {}",
                    params.len(),
                    if required != params.len() { format!(" ({} required)", required) } else { String::new() },
                    ann_ty,
                    ann_params.len()
                ),
            ));
        }
        let resolves_to = |c: &Checker, t: &lin_parse::ast::TypeExpr, want: &Type| -> bool {
            matches!(crate::resolve::resolve_type_spanned(t, &c.env), Ok(ref r) if r == want)
        };
        let params_differ = params
            .iter()
            .zip(ann_params)
            .any(|(p, a)| p.type_ann.as_ref().is_some_and(|t| !resolves_to(self, t, a)));
        let ret_differs = return_type.as_ref().is_some_and(|t| !resolves_to(self, t, ann_ret));
        if !params_differ && !ret_differs && params.len() == ann_params.len() {
            let typed = self.infer_function_with_hints(type_params, params, return_type, body, *span, fn_name, ann_params, ann_ret)?;
            return self.pin_annotated_return(typed, body, ann_ret);
        }

        // Build the adapter literal (see the doc comment).
        let sp = *span;
        let mut stmts: Vec<lin_parse::ast::Stmt> = Vec::new();
        let mut adapter_params: Vec<Param> = Vec::new();
        for (i, p) in params.iter().enumerate() {
            let value = if i < ann_params.len() {
                let name = format!("__adapt_{}", i);
                adapter_params.push(Param { pattern: Pattern::Ident(name.clone(), sp), type_ann: None, default: None });
                Expr::Ident(name, sp)
            } else {
                // `required <= ann` guarantees every extra param has a default.
                (**p.default.as_ref().expect("extra param has a default")).clone()
            };
            stmts.push(lin_parse::ast::Stmt::Val {
                pattern: p.pattern.clone(),
                type_ann: p.type_ann.clone(),
                value,
                exported: false,
                span: sp,
            });
        }
        let discard = matches!(ann_ret, Type::Null | Type::Never);
        let tail = if ret_differs || (discard && return_type.is_some()) {
            stmts.push(lin_parse::ast::Stmt::Val {
                pattern: Pattern::Ident("__adapt_ret".to_string(), sp),
                type_ann: return_type.clone(),
                value: (**body).clone(),
                exported: false,
                span: sp,
            });
            if discard { Expr::NullLit(sp) } else { Expr::Ident("__adapt_ret".to_string(), sp) }
        } else {
            (**body).clone()
        };
        let adapter_body = Expr::Block(stmts, Box::new(tail), sp, *full_span);
        let typed = self.infer_function_with_hints(&[], &adapter_params, &None, &adapter_body, sp, fn_name, ann_params, ann_ret)?;
        self.pin_annotated_return(typed, body, ann_ret)
    }

    /// Make an annotation-checked literal return EXACTLY the annotation's (concrete, non-`Null`)
    /// return: a compatible narrower return is recorded as the annotation's (lowering coerces it);
    /// an incompatible one is an error at the body. `infer_function_with_hints` does this itself
    /// for a `val` (it knows the binding name); a `var` binding relies on this pass.
    fn pin_annotated_return(&self, typed: TypedExpr, body: &Expr, ann_ret: &Type) -> Result<TypedExpr, Diagnostic> {
        let TypedExpr::Function { name, params, body: tbody, ret_type, captures, span, lambda_id } = typed else {
            return Ok(typed);
        };
        let ret_type = if ret_type == *ann_ret
            || matches!(ann_ret, Type::Null | Type::Never)
            || ret_type.contains_type_var()
        {
            ret_type
        } else if self.types_compatible(&ret_type, ann_ret) {
            ann_ret.clone()
        } else {
            return Err(Diagnostic::error(
                body.span(),
                format!("Function body has type {}, but the annotation expects return type {}", ret_type, ann_ret),
            ));
        };
        Ok(TypedExpr::Function { name, params, body: tbody, ret_type, captures, span, lambda_id })
    }
}

/// True iff `ty` is `Union([Named("T"), Null])` — a nullable-alias union whose record type
/// was still a Named placeholder at forward_declare time. Used to gate the env-promotion
/// step that replaces such stale placeholders with the actual resolved param types.
fn is_named_nullable_union_ty(ty: &Type) -> bool {
    let Type::Union(members) = ty else { return false };
    let mut has_named = false;
    for m in members {
        match m {
            Type::Null => {}
            Type::Named(_) => { has_named = true; }
            _ => return false,
        }
    }
    has_named
}
