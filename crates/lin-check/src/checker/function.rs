use lin_common::{Diagnostic, Span};
use lin_parse::ast::{Expr, Param, Pattern};

use super::Checker;
use super::helpers::is_all_scalar_sealed_record;
use crate::resolve::resolve_type;
use crate::typed_ir::*;
use crate::types::Type;
use crate::env::TypeDecl;

/// Whether a lambda body's tail can yield a bare string/int literal that needs an expected
/// literal type to keep it (ADR-010): a literal, an `if`/`match` (a branch may be one), a block
/// ending in one, an array literal holding one, or the fallback of `??`. Anything else infers the
/// same type either way, so the speculative check against the expected return is skipped.
fn literal_tail_candidate(body: &Expr) -> bool {
    match body {
        Expr::StringLit(..) | Expr::IntLit(..) | Expr::If { .. } | Expr::Match { .. } => true,
        Expr::Block(_, tail, _, _) => literal_tail_candidate(tail),
        Expr::Return(Some(v), _) => literal_tail_candidate(v),
        Expr::Coalesce { right, .. } => literal_tail_candidate(right),
        Expr::Array(elems, _, _) => elems.iter().any(|e| match e {
            lin_parse::ast::ArrayElement::Expr(e) => literal_tail_candidate(e),
            lin_parse::ast::ArrayElement::Spread(_) => false,
        }),
        _ => false,
    }
}

/// Records the `type_decls` entries that `bind_type_params` shadowed, so they can be restored
/// (`unbind_type_params`) once a generic function body is checked. Keeps type-param names from
/// leaking past the function and prevents a nested generic's params from clobbering the outer's.
#[derive(Default)]
pub(crate) struct TypeParamGuard {
    saved: Vec<(String, Option<TypeDecl>)>,
    /// The quantified ids bound here — rigid inside the body (see `compat::RigidTypeParams`).
    pub(crate) rigid: Vec<(u32, String)>,
}

fn reads_slot(expr: &TypedExpr, slot: usize) -> bool {
    if matches!(expr, TypedExpr::LocalGet { slot: s, .. } if *s == slot) {
        return true;
    }
    let mut found = false;
    super::thread_globals::for_each_child(expr, &mut |child| found = found || reads_slot(child, slot));
    found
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
        fn_span: Span,
    ) -> TypeParamGuard {
        let mut guard = TypeParamGuard::default();
        if type_params.is_empty() {
            return guard;
        }
        // Prefer the forward-declared assignment for this binding name — the one recorded for THIS
        // function literal (by span), so each member of a generic overload set keeps its own ids.
        // No entry for this span means the literal was not forward-declared: mint fresh ids rather
        // than borrow another same-named function's (which would cross-wire their type params).
        let recorded = fn_name.and_then(|n| {
            self.generic_fn_params
                .get(n)?
                .iter()
                .find(|(sp, _)| *sp == fn_span)
                .map(|(_, assign)| assign.clone())
        });
        match recorded {
            Some(assign) => {
                for (name, id) in assign {
                    guard.saved.push((name.clone(), self.env.type_decls.get(&name).cloned()));
                    guard.rigid.push((id, name.clone()));
                    self.env.define_type(name, Vec::new(), Type::TypeVar(id));
                }
            }
            None => {
                // Anonymous generic lambda: allocate fresh quantified ids now.
                for tp in type_params {
                    let id = self.fresh_generic_tv();
                    guard.saved.push((tp.clone(), self.env.type_decls.get(tp).cloned()));
                    self.env.define_type(tp.clone(), Vec::new(), Type::TypeVar(id));
                    guard.rigid.push((id, tp.clone()));
                }
            }
        }
        guard
    }

    /// A parameter typed by a bare type parameter that no OTHER parameter mentions
    /// (`default: D = null` in `at`) is bound by its default when the argument is omitted, so the
    /// default is not checked as a value of the rigid parameter (#508). Returns that parameter's id.
    fn default_pins_type_param(ty: &Type, params: &[Param], idx: usize) -> Option<u32> {
        let Type::TypeVar(id) = ty else { return None };
        let name = crate::compat::rigid_type_param_name(*id)?;
        let needle = format!("Named({name:?},");
        let elsewhere = params.iter().enumerate().any(|(j, p)| {
            j != idx && p.type_ann.as_ref().is_some_and(|t| format!("{t:?}").contains(&needle))
        });
        if elsewhere { None } else { Some(*id) }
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
    /// allocation's AnyVal-wildcard element type is refined to the declared element.
    fn body_is_fresh_array_allocate(body: &lin_parse::ast::Expr) -> bool {
        use lin_parse::ast::Expr;
        match body {
            Expr::Call { func, .. } => matches!(func.as_ref(), Expr::Ident(n, _) if n == "lin_array_allocate"),
            Expr::Block(_, final_expr, _, _) | Expr::Return(Some(final_expr), _) => Self::body_is_fresh_array_allocate(final_expr),
            _ => false,
        }
    }

    /// True when the function body's tail expression is an array literal `[...]`. Used to gate the
    /// `FixedArray` (tuple) bidirectional-check path: only array literals need the positional
    /// element check — `if`/`match`/`??` and other non-literal bodies still infer bottom-up.
    fn mentions_is_test(expr: &lin_parse::ast::Expr) -> bool {
        if matches!(expr, lin_parse::ast::Expr::Is { .. }) {
            return true;
        }
        let mut found = false;
        lin_parse::return_check::for_each_child(expr, &mut |c| found = found || Self::mentions_is_test(c));
        found
    }

    fn body_tail_is_array_literal(body: &lin_parse::ast::Expr) -> bool {
        use lin_parse::ast::Expr;
        match body {
            Expr::Array(..) => true,
            Expr::Block(_, final_expr, _, _) => match final_expr.as_ref() {
                Expr::Return(Some(v), _) => matches!(v.as_ref(), Expr::Array(..)),
                other => matches!(other, Expr::Array(..)),
            },
            _ => false,
        }
    }

    /// The TAIL expression a function body evaluates to: the body itself, or a `Block`'s final
    /// expression. Used by the body-dispatch to detect a generic-call tail so the expected return
    /// type can drive its inference (ADR-017).
    pub(crate) fn body_tail_expr(body: &lin_parse::ast::Expr) -> Option<&lin_parse::ast::Expr> {
        use lin_parse::ast::Expr;
        match body {
            Expr::Block(_, final_expr, _, _) => match final_expr.as_ref() {
                Expr::Return(Some(v), _) => Some(v.as_ref()),
                other => Some(other),
            },
            other => Some(other),
        }
    }

    /// Whether a caller-supplied `expected_ret` (for a lambda WITHOUT a written return annotation)
    /// is concrete and structured enough that checking the body against it bidirectionally CHANGES
    /// the body's inferred type — the expected-result-type-driven propagation into a lambda body
    /// (ADR-017). Restricted to a TUPLE (`FixedArray`) shape with NO remaining generic type var:
    /// that is precisely the case the bottom-up path mis-infers (a 2+-element array literal unions
    /// to `(A|B)[]` instead of forming a tuple), and it covers the nested-tuple-into-`fromEntries`
    /// chain (`.map(stop => [stop, v])`). An ARRAY of tuples is included for the same reason, so a
    /// `flatMap(k => [[k, v]])` body forms tuple pairs. Every OTHER expected return (a free generic `U`, a bare
    /// scalar, an array/map/record) keeps plain bottom-up inference, so ordinary callbacks — whose
    /// return is solved FROM the body — are completely unaffected. The AnyVal wildcard is excluded by
    /// the `contains_type_var` guard (it counts `u32::MAX`), keeping a heterogeneous `AnyVal` tuple
    /// hint from forcing a strict shape.
    fn expected_ret_drives_body(expected_ret: &Type) -> bool {
        let tuple_shaped = match expected_ret {
            Type::FixedArray(_) => true,
            Type::Array(elem) => matches!(**elem, Type::FixedArray(_)),
            _ => false,
        };
        tuple_shaped && !super::expr::type_mentions_generic_tv(expected_ret)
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
    /// call — never a slice/concat/parse or any other `AnyVal[]`-returning call whose runtime
    /// representation the compiler does NOT control. A wrongly-pinned non-flat producer would be
    /// read flat by the concrete consumer → garbage. When the pattern doesn't match exactly, this
    /// returns `None` and the binding stays `Array(MAX)` (tagged, correct).
    fn intermediate_array_allocate_binding(body: &lin_parse::ast::Expr) -> Option<String> {
        use lin_parse::ast::{Expr, Pattern, Stmt};
        let Expr::Block(stmts, final_expr, _, _) = body else { return None };
        // The block's value must be a bare identifier.
        let returned_expr = match final_expr.as_ref() {
            Expr::Return(Some(v), _) => v.as_ref(),
            other => other,
        };
        let Expr::Ident(returned, _) = returned_expr else { return None };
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
    /// numerically-constrained quantified generic TypeVar (ADR-008, reversed). `Number` is sugar for
    /// an implicit `<T: numeric>`: the body type-checks because the bound guarantees a numeric family
    /// (arithmetic on the var is permitted in `infer_binary_op`), and monomorphization specializes the
    /// var per call site to the concrete family — native unboxed ops, zero runtime cost. Each `Number`
    /// (even nested, e.g. `Number[]` or `(Number) => Number`) mints its OWN id, so independent numeric
    /// params don't get tied together. A non-`Number` annotation resolves exactly as before.
    /// True for an annotation that is exactly the bare name `Number`. A `Number` RETURN annotation
    /// is special-cased (ADR-008, reversed): unlike a `Number` PARAMETER (which mints a fresh bound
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
        // Moved out for the duration: resolving reads it and mints type variables on `self`.
        let env = std::mem::take(&mut self.env);
        let resolved = self.resolve_type_with_number_in(type_ann, &env);
        self.env = env;
        resolved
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
                let id = self.fresh_generic_tv();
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
                    params.iter().map(|p| self.resolve_type_with_number_in(p, env).map(|t| t)).collect();
                let ret_type = self.resolve_type_with_number_in(ret, env)?;
                Ok(Type::func(param_types?, ret_type))
            }
            TypeExpr::Object(fields, _) => {
                let mut resolved = indexmap::IndexMap::new();
                for (key, te) in fields {
                    resolved.insert(key.clone(), self.resolve_type_with_number_in(te, env)?);
                }
                // Inline (anonymous) object annotation → packed (stage 7 / D2, decision 2).
                Ok(Type::object_sealing(resolved))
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
    ) -> Result<(), Diagnostic> {
        self.require_destructurable(pattern, value_ty, span)?;
        match pattern {
            Pattern::Object(fields, obj_rest, _) => {
                self.reject_object_pattern_on_int_map(value_ty, !fields.is_empty(), span)?;
            for f in fields.iter() {
                    if let Some(vp) = &f.value_pattern {
                        self.diagnostics.push(Diagnostic::error(
                            vp.span(),
                            "literal value patterns are only allowed in `match`/`is` patterns; a destructuring binding must always match".to_string(),
                        ));
                    }
                }
                let mut typed_fields = Vec::new();
                // Sub-patterns that are themselves destructuring need their own preamble emitted
                // AFTER this Destructure has bound the field slot. Collected and recursed below.
                let mut nested: Vec<(usize, Pattern, Type)> = Vec::new();
                for f in fields.iter() {
                    let key = f.key.clone().or_else(|| match &f.pattern {
                        Pattern::Ident(n, _) => Some(n.clone()),
                        _ => None,
                    }).unwrap_or_default();
                    // An inline record parameter is typed by the record it declares, as `o["k"]` reads it.
                    let declared = crate::compat::record_bound_of(value_ty);
                    let field_ty = if let Type::Object { fields: ref obj_fields, .. } = declared.as_ref().unwrap_or(value_ty) {
                        obj_fields.get(&key).cloned().unwrap_or(Type::Null)
                    } else if let Some(t) = self.string_map_field_ty(value_ty) {
                        t
                    } else if let Some(t) = self.nullable_record_field_ty(value_ty, &key) {
                        t
                    } else {
                        // KEEP: param type is AnyVal/union/generic — field type is dynamically unknowable;
                        // AnyVal is the correct static type for a field destructured from a dynamic record.
                        Type::TypeVar(u32::MAX)
                    };
                    // PERFORMANCE.md § Nullable records: a recursive record's `Named | Null` field is unrolled one level at the
                    // read, exactly as `n["next"]` is (#538).
                    let field_ty = self.unroll_named_nullable_record(field_ty);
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
                let mut rest_bind = None;
                let rest_slot = obj_rest.as_ref().map(|rest_name| {
                    self.check_shadowing(rest_name, span);
                    let (slot, bind) = self.define_object_rest(rest_name, value_ty, &typed_fields, span);
                    rest_bind = bind;
                    slot
                });
                out.push(TypedStmt::Destructure {
                    obj_slot: value_slot,
                    value: TypedExpr::LocalGet { slot: value_slot, ty: value_ty.clone(), span },
                    obj_ty: self.string_map_peeled(value_ty).map(|(p, _)| p).unwrap_or_else(|| value_ty.clone()),
                    fields: typed_fields,
                    rest: rest_slot,
                    span,
                });
                out.extend(rest_bind);
                for (s, pat, ty) in nested {
                    self.bind_destructure_param(&pat, s, &ty, span, out)?;
                }
            }
            Pattern::Array(elements, arr_rest, _) => {
                self.reject_refutable_elements(elements);
                // Element type: positional from a tuple/FixedArray (`[T0, T1]`), else the array's
                // element (`T[]` → T). Unknown for any other param type → AnyVal wildcard.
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
                    // Read like `xs[i]`: a recursive record's element is unrolled one level (PERFORMANCE.md § Nullable records), a
                    // `Named | Null` one (#563) and a bare `Named` one (#569); the rest slice below keeps
                    // the array's element type.
                    let et = self.unroll_named_record_elem(self.unroll_named_nullable_record(elem_ty_at(i)));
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
                    self.bind_destructure_param(&pat, s, &ty, span, out)?;
                }
            }
            // Ident/Wildcard params bind their name via the param slot itself — no preamble.
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn infer_function(
        &mut self,
        type_params: &[String],
        params: &[Param],
        return_type: &Option<lin_parse::ast::TypeExpr>,
        body: &Expr,
        span: Span,
        fn_name: Option<&str>,
        // ADR-018: the signature (param types, return type) of the function-TYPE annotation of the
        // `val` this literal is bound to. When present the literal is checked AGAINST it: the
        // emitted function takes exactly this signature (the binding's type, which every caller
        // uses), and any difference in the literal's own annotated types is bridged at the function
        // boundary — an ABI parameter of the annotated type plus an entry `val` coercing it to the
        // literal's declared param type, and a return coercion to the annotated return.
        expected_sig: Option<(&[Type], &Type)>,
    ) -> Result<TypedExpr, Diagnostic> {
        let sig_params: &[Type] = expected_sig.map(|(p, _)| p).unwrap_or(&[]);
        let sig_ret: Option<&Type> = expected_sig.map(|(_, r)| r);
        if expected_sig.is_some() && params.len() > sig_params.len() {
            return Err(Diagnostic::error(
                span,
                format!(
                    "function literal takes {} parameter(s) but its type annotation has {}",
                    params.len(),
                    sig_params.len()
                ),
            ).with_help("callers use the annotated type, so the literal cannot require more parameters than it declares (a literal may take FEWER)".to_string()));
        }
        // Record scope depth before pushing function scope, so LocalGet can detect captures.
        let entry_scope_depth = self.env.scope_depth();
        self.function_scope_depths.push(entry_scope_depth);
        self.capture_stack.push(std::collections::HashMap::new());
        self.fn_starts.push(span.start);
        self.frame_assigned.push(std::collections::HashSet::new());
        let closure_flow_mark = self.enter_closure(span.start);
        let outer_narrowings = self.enter_function_narrowings(span);

        self.env.push_scope();

        // Bind generic type parameters to their quantified TypeVar ids so that bare `T`
        // annotations resolve. Reuse the assignment chosen at forward-declaration time (keyed by
        // the binding name) so the signature and body agree; for an anonymous generic lambda,
        // mint fresh ids on the fly. These TypeVars live in the ≥9000 range and so are never
        // globally solved — each call site instantiates them locally (Phase 0 monomorphization).
        // The guard is restored after the body so the param names don't leak (hygiene).
        let rec_tps: Vec<(usize, String)> = match fn_name.and_then(|n| self.generic_fn_params.get(n)).and_then(|d| d.iter().find(|(sp, _)| *sp == span)) {
            Some((_, assigned)) if expected_sig.is_none() => assigned
                .iter()
                .filter_map(|(n, _)| Some((n.strip_prefix("$rec")?.parse().ok()?, n.clone())))
                .collect(),
            _ => Vec::new(),
        };
        let type_params_ext: Vec<String> = type_params.iter().cloned().chain(rec_tps.iter().map(|(_, n)| n.clone())).collect();
        let type_params: &[String] = &type_params_ext;
        let known_params = self.callback_known_params.take();
        let type_param_guard = self.bind_type_params(type_params, fn_name, span);
        // Held to the end of the function so the body AND the declared-return check see the
        // type params as rigid (#508); dropped on every exit path.
        let _rigid = crate::compat::RigidTypeParams::enter(&type_param_guard.rigid);

        let mut typed_params = Vec::new();
        // Destructuring stmts for params with non-Ident patterns (e.g. `{ name, age }: AnyVal`).
        let mut param_destr_stmts: Vec<TypedStmt> = Vec::new();
        // Tracks whether a preceding parameter carried a default — once one does, every
        // following parameter must too (optional params must be last).
        let mut seen_default = false;

        for (i, param) in params.iter().enumerate() {
            let sig_param: Option<&Type> = sig_params.get(i);
            // ADR-018: the ABI type of this parameter when it must differ from the literal's own
            // declared type (set below; `None` = the parameter IS the ABI slot).
            let mut abi_ty: Option<Type> = None;
            let ty = if let Some(ref type_ann) = param.type_ann {
                let lit_ty = match sig_param {
                    _ if rec_tps.iter().any(|(pi, _)| *pi == i) => {
                        let tpn = &rec_tps.iter().find(|(pi, _)| *pi == i).unwrap().1;
                        let tv = self.env.type_decls.get(tpn).map(|d| d.body.clone()).unwrap();
                        match (&tv, type_ann) {
                            (Type::TypeVar(id), lin_parse::ast::TypeExpr::Array(..) | lin_parse::ast::TypeExpr::IndexSig(..)) => {
                                let resolved = self.resolve_type_with_number(type_ann).map_err(|e| Diagnostic::error(span, e))?;
                                crate::compat::rewrap_hidden(&resolved, *id)
                            }
                            _ => tv,
                        }
                    }
                    // A bare `Number` param under a numeric annotated param simply takes it.
                    Some(p) if Self::is_bare_number(type_ann) && p.is_numeric() => p.clone(),
                    _ => self.resolve_type_with_number(type_ann).map_err(|e| Diagnostic::error(span, e))?.open_param(),
                };
                if let Some(p) = sig_param {
                    if &lit_ty != p {
                        let pspan = match &param.pattern { Pattern::Ident(_, s) => *s, _ => span };
                        // Nothing adapts one function value to another signature, so a
                        // function-typed boundary param must match the annotation exactly.
                        let mentions_fn = |t: &Type| format!("{:?}", t).contains("Function {");
                        let semantically_equal = self.types_compatible(p, &lit_ty) && self.types_compatible(&lit_ty, p);
                        if (mentions_fn(p) || mentions_fn(&lit_ty)) && !semantically_equal {
                            return Err(Diagnostic::error(
                                pspan,
                                format!(
                                    "parameter type {} must equal the annotated parameter type {} (function-typed parameters are not adapted)",
                                    lit_ty, p
                                ),
                            ));
                        }
                        if !self.types_compatible(p, &lit_ty) {
                            return Err(Diagnostic::error(
                                pspan,
                                format!(
                                    "parameter type {} does not accept the annotated parameter type {}",
                                    lit_ty, p
                                ),
                            ).with_help("the binding's function type annotation fixes what callers pass; the literal's parameter must be the same or wider".to_string()));
                        }
                        if param.default.is_some() {
                            return Err(Diagnostic::error(
                                pspan,
                                format!(
                                    "a parameter with a default value must have exactly the annotated type {} (found {})",
                                    p, lit_ty
                                ),
                            ));
                        }
                        abi_ty = Some(p.clone());
                    }
                }
                lit_ty
            } else if let Some(p) = sig_param {
                p.clone()
            } else if let Some(Some(known)) = known_params.as_ref().and_then(|k| k.get(i)) {
                known.clone()
            } else {
                self.inferred_param_type(&param.pattern)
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
                    let _pin = Self::default_pins_type_param(&ty, params, i).map(crate::compat::RigidSuspend::new);
                    let declared = crate::compat::hidden_view(&ty).unwrap_or_else(|| ty.clone());
                    let typed = self.check_expr(default_expr, &declared)?;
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
            self.note_inferred_slot(slot, name_span);
            self.note_poisoned_param(slot, param.type_ann.as_ref());
            self.note_declared_anyval(slot, param.type_ann.as_ref().map(|_| &ty), None);
            // Record a definition-site type entry for this parameter (LSP inlay hints). The `ty`
            // may still be an unsolved TypeVar here; it is zonked to its final solution when
            // appended to `span_type_map` at the end of `check_module`. Done for every parameter
            // with a name span (annotated or not) — the LSP decides which to hint. Metadata-only.
            if let Some(ns) = name_span {
                self.param_def_span_types.push((ns, ty.clone()));
            }
            if let Some(abi) = abi_ty {
                // ADR-018 entry coercion: the emitted function's parameter has the ANNOTATED type
                // (so callers and the function agree); a leading `val` binds the literal's own
                // (wider) parameter from it through the ordinary slot-store coercion.
                let abi_slot = self.env.define(format!("__abi{}", i), abi.clone(), false);
                typed_params.push(TypedParam { slot: abi_slot, name: format!("__abi{}", i), ty: abi.clone(), default: None });
                let value = TypedExpr::LocalGet { slot: abi_slot, ty: abi, span };
                param_destr_stmts.push(TypedStmt::Val {
                    slot,
                    name: None,
                    value: self.enter_written_union(value, &ty),
                    ty: ty.clone(),
                    annotated: false,
                    span,
                });
            } else {
                typed_params.push(TypedParam {
                    slot,
                    name,
                    ty: ty.clone(),
                    default: typed_default,
                });
            }

            // For destructuring patterns, emit synthetic Destructure/ArrayDestructure stmts into
            // the body preamble. Shares the `val`-destructuring code path (bind_destructure_param),
            // which also runs the inner-scope shadowing check (ADR-016) on each bound name.
            let param_slot = slot;
            self.bind_destructure_param(&param.pattern, param_slot, &ty, span, &mut param_destr_stmts)?;
        }

        // ADR-018: a literal with FEWER parameters than its annotation (arity-width subtyping, as
        // for `var`): callers still pass every annotated argument, so the emitted function gains
        // trailing unused parameters of the annotated types.
        if expected_sig.is_some() && params.len() < sig_params.len() {
            if params.iter().any(|p| p.default.is_some()) {
                return Err(Diagnostic::error(
                    span,
                    "a function literal with default parameters must declare every parameter of its type annotation".to_string(),
                ));
            }
            for (k, extra) in sig_params[params.len()..].iter().enumerate() {
                let name = format!("__idx{}", k);
                let slot = self.env.define(name.clone(), extra.clone(), false);
                typed_params.push(TypedParam { slot, name, ty: extra.clone(), default: None });
            }
        }

        let prev_fn = self.current_function.take();
        let prev_tail = self.in_tail_position;
        self.current_function = fn_name.map(|s| s.to_string());
        let block_body = self.is_block_body(body);
        let prev_discard = std::mem::replace(&mut self.discard_tail, block_body);
        // Function body is always in tail position of itself.
        self.in_tail_position = self.current_function.is_some() || block_body;
        // A forward-declared function's own slot, for its recursive references.
        let self_slot: Option<usize> = fn_name
            .and_then(|n| self.env.lookup(n).map(|info| info.slot))
            .filter(|&s| self.forward_declared.contains(&s));
        if let Some(s) = self_slot {
            self.current_fn_self_slots.push((s, type_param_guard.rigid.iter().map(|(id, _)| *id).collect()));
        }

        // Resolve the declared return type up front so the body can be CHECKED against it
        // (bidirectional), pushing the expected type into the body. Needed for singleton
        // string-literal refinement (ADR-010) — see infer_function_with_hints for the rationale.
        // A bare `Number` RETURN is treated as un-annotated (the body's numeric type flows through);
        // we record `number_return` so the post-check can require the body to be numeric.
        let number_return = return_type.as_ref().is_some_and(|rt| Self::is_bare_number(rt));
        let declared_ret = match return_type {
            Some(rt) if !Self::is_bare_number(rt) => {
                let ret = self.resolve_type_with_number(rt).map_err(|e| Diagnostic::error(span, e))?;
                let ptys: Vec<Type> = typed_params.iter().map(|p| p.ty.clone()).collect();
                let bound = self.bound_returns.get(&span.start).cloned();
                let handed = crate::compat::hidden_return(ret, &ptys, bound.as_ref());
                // The record types a body hands back were named before the block's aliases were resolved.
                Some(if bound.is_some_and(|b| !b.shared.is_empty()) { self.expand_named_aliases(&handed) } else { handed })
            }
            // ADR-018: no written return type, but the binding's annotation fixes a concrete one —
            // check the body against it (so literals adopt its width, string-literal singletons
            // refine, etc.) exactly as if it had been written on the literal.
            _ => match sig_ret {
                Some(r) if !number_return && !r.contains_type_var() => Some(r.clone()),
                _ => None,
            },
        };
        self.push_ret_frame(declared_ret.clone(), None, block_body, Self::body_end_span(body), false);
        // CHECK the body bidirectionally against the declared return type when that type is
        // structured (an object/named/union, or one mentioning a `StrLit` singleton). This pushes
        // the expected type into `if`/`match` arms (see `check_branch_against`), which:
        //   - refines object/string literals against the declared shape (ADR-010), and
        //   - lets one arm yield an `AnyVal` value while another yields a concrete object literal,
        //     each checked against the declared return — fixing the match-arm-union-vs-declared-
        //     object bug (previously the arms were inferred independently, unioned into
        //     `AnyVal | {concrete}`, and that union rejected against `R`).
        // `checked_against_declared` records that `check_expr` already enforced compatibility, so
        // the post-pass `types_compatible(body_ty, declared)` re-check (which would reject the
        // surviving `AnyVal | {R}` union type) is skipped.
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
                                opaque: false,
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
                    if let Type::Function { params, ret, required, lset, opaque } = binding.ty.clone() {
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
                            opaque,
                        });
                    }
                }
            }
        }
        let body_in_fn_ctx = self.function_typed_context || declared_ret.as_ref().is_some_and(super::expr::type_mentions_function);
        let prev_fn_ctx = std::mem::replace(&mut self.function_typed_context, body_in_fn_ctx);
        let outer_guess = self.guessed_expectation;
        self.guessed_expectation &= declared_ret.is_none();
        let typed_body_raw = match &declared_ret {
            Some(declared)
                if super::expr::expected_pushes_into_branches(declared)
                    || super::expr::array_literal_tails(declared, body) =>
            {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            Some(declared) if super::expr::lambda_for_function(declared, body) => self.check_declared(body, declared)?,
            // A declared `AnyVal[]` return with an array-literal body: the literal is FRESH, so it adopts the
            // `AnyVal` element type instead of being inferred (`Int32[]`) and compared (containers are
            // invariant in their element type, simplification stage 7 / decision 4).
            Some(declared @ Type::Array(elem)) if elem.is_any_val() && Self::body_tail_is_array_literal(body) => {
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
            // generic inference (ADR-017) — e.g. `(stops): M => stops.map(...).fromEntries()`, where
            // the expected `M = { String: UInt32 }` solves `fromEntries`'s `T` and flows back up the
            // chain. `check_expr` falls through to `infer_expr` + the SAME post-pass compatibility
            // check for any other map-returning body, so non-call bodies are unaffected. (`Map` is also
            // in `expected_pushes_into_branches`, so the first arm usually fires first; this arm is the fallback.)
            Some(declared @ Type::Map { .. })
                if matches!(Self::body_tail_expr(body), Some(Expr::Call { .. } | Expr::DotCall { .. } | Expr::Object(..) | Expr::If { .. } | Expr::Match { .. })) =>
            {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            // A nested list returned after an `is` test: the body must be checked where the proof
            // holds, not inferred and compared afterwards.
            Some(declared @ Type::Array(_))
                if crate::compat::holds_unconverted_list(declared, Some(&self.env)) && Self::mentions_is_test(body) =>
            {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            // Phase 4.5: a generic combinator whose body is `=> arrayAllocate(n)` and whose
            // declared return is an `Array(_)` must be CHECKED against that return so the fresh
            // allocation's AnyVal-wildcard element type is refined to the declared element (the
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
            _ => self.infer_body(body, declared_ret.as_ref())?,
        };
        let typed_body_raw = match &declared_ret {
            Some(declared) if declared.is_any_val() => Self::loosen_dynamic_literal(typed_body_raw),
            _ => typed_body_raw,
        };
        self.guessed_expectation = outer_guess;
        self.function_typed_context = prev_fn_ctx;
        self.discard_tail = prev_discard;
        let ret_frame = self.pop_ret_frame();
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
        let mut typed_body = match &declared_ret {
            Some(d) => self.widen_to_expected(typed_body, d),
            _ => typed_body,
        };
        if let Some(declared) = &declared_ret {
            typed_body = self.settle_anyval(typed_body, declared)?;
            self.tuple_tails_as_list(&mut typed_body, declared);
        }
        let mut ret_frame = ret_frame;
        let early_returns = ret_frame.as_ref().is_some_and(|f| !f.returned.is_empty());
        if let Some(f) = ret_frame.as_mut().filter(|f| early_returns && declared_ret.is_none()) {
            self.leave_unfit_results(&mut typed_body, &mut f.returned, f.declared.as_ref().or(f.hint.as_ref()));
        }
        let body_ty = match &ret_frame {
            Some(f) if early_returns => self.join_returned(typed_body.ty(), &f.returned, span)?,
            _ => typed_body.ty(),
        };
        let mut typed_body = typed_body;
        if early_returns {
            let result = declared_ret.clone().unwrap_or_else(|| body_ty.clone());
            self.adopt_result_values(&mut typed_body, &result)?;
        }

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
        let mut captures_map = self.capture_stack.pop().unwrap_or_default();
        // The env is built before the closure it belongs to exists, so it cannot hold it.
        if let Some(s) = self_slot {
            captures_map.remove(&s);
        }
        self.fn_starts.pop();
        let frame_assigned = self.frame_assigned.pop().unwrap_or_default();
        self.leave_closure(closure_flow_mark, frame_assigned);
        self.index_narrowings = outer_narrowings;
        let mut captures: Vec<Capture> = captures_map.into_values().collect();
        // Stable ordering by outer_slot for deterministic codegen.
        captures.sort_by_key(|c| c.outer_slot);

        let ret_type = if let Some(declared) = declared_ret {
            self.note_generic_tails(body, &declared);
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
                return Err(self.with_rigid_type_param_help(Diagnostic::error(span, msg), &body_ty, &declared));
            }
            // When the declared return is an unsealed object but the body inferred a structurally
            // identical SEALED object, prefer the sealed type: the sealed repr is strictly better
            // (no TAG_MAP allocs), and the two types are compat-equal (sealed flag is invisible to
            // `types_compatible`). This lets a function declared as `: Cursor` that actually
            // returns a sealed struct propagate the sealed repr through recursive calls and if
            // merges instead of degrading every phi to a boxed TAG_MAP.
            // Not where the forward-declared signature has a reader, which holds the declared type.
            let promote_to_sealed = !self.read_early.contains(&span.start) && matches!((&declared, &body_ty),
                (Type::Object { fields: df, sealed: false, .. }, Type::Object { fields: bf, sealed: true, .. })
                if df == bf);
            if promote_to_sealed { body_ty } else { declared }
        } else {
            // A bare `Number` return (ADR-008, reversed): require the body to be numeric (or itself
            // a numeric-bounded var that monomorphizes to a numeric family), then return the body's
            // type so the call site can pin it. A non-numeric body is rejected here.
            if number_return
                && !body_ty.is_numeric()
                && !matches!(body_ty, Type::TypeVar(id) if self.is_numeric_tv(id))
            {
                return Err(Diagnostic::error(
                    span,
                    format!("Function body has type {}, declared return type is Number (a numeric type)", body_ty),
                ).with_help("a `Number` return requires the body to evaluate to a numeric family".to_string()));
            }
            body_ty
        };

        // ADR-018: the emitted function returns the ANNOTATED type (what every caller expects).
        // A literal whose own return type differs (a narrower numeric, a concrete type under a
        // union/AnyVal annotation) is widened by the function's return coercion; one that cannot
        // flow into the annotation is a clean type error.
        let mut typed_body = typed_body;
        // The literal declares a result type of its own, so its numbers are converted to the
        // annotation's where they are returned.
        if let Some(r) = sig_ret {
            if crate::compat::number_needs_conversion(&ret_type, &self.expand_named_aliases(r)) {
                self.enter_returns(&mut typed_body, r);
                let span = typed_body.span();
                let body = std::mem::replace(&mut typed_body, TypedExpr::NullLit(span));
                typed_body = self.enter_written_union(body, r);
            }
        }
        let ret_type = match sig_ret {
            Some(r) if &ret_type != r => {
                if !self.types_compatible(&ret_type, r) {
                    return Err(Diagnostic::error(
                        span,
                        format!("Function returns {}, but its type annotation declares return type {}", ret_type, r),
                    ));
                }
                r.clone()
            }
            _ => ret_type,
        };

        let lambda_id = self.next_lambda_id();
        let mut typed_body = typed_body;
        {
            let env = &mut self.env;
            super::join_narrow::narrow_read_only_joins(&mut typed_body, &mut |n, ty| env.define(n.to_string(), ty, false));
        }
        if early_returns {
            Self::set_body_ty(&mut typed_body, &ret_type);
        }
        Ok(TypedExpr::Function {
            name: None,
            params: typed_params,
            body: Box::new(typed_body),
            ret_type,
            captures,
            span,
            lambda_id,
            thread_bound: false,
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
        let declared_concrete = self.callback_declared_concrete.take();
        let result_shape = self.callback_shapes.get(&(span.start, span.end)).cloned();
        let entry_scope_depth = self.env.scope_depth();
        self.function_scope_depths.push(entry_scope_depth);
        self.capture_stack.push(std::collections::HashMap::new());
        self.fn_starts.push(span.start);
        self.frame_assigned.push(std::collections::HashSet::new());
        let closure_flow_mark = self.enter_closure(span.start);
        let outer_narrowings = self.enter_function_narrowings(span);

        self.env.push_scope();

        // Bind generic type params (see `infer_function` for rationale).
        let type_param_guard = self.bind_type_params(type_params, fn_name, span);
        // Held to the end of the function so the body AND the declared-return check see the
        // type params as rigid (#508); dropped on every exit path.
        let _rigid = crate::compat::RigidTypeParams::enter(&type_param_guard.rigid);

        let mut typed_params = Vec::new();
        let mut param_destr_stmts: Vec<TypedStmt> = Vec::new();
        let mut seen_default = false;
        for (i, param) in params.iter().enumerate() {
            // Use the declared annotation if present; otherwise use the hint from expected_params.
            let ty = if let Some(ref type_ann) = param.type_ann {
                // NESTED-`Number` UNIFICATION (ADR-008, reversed): a bare `Number` lambda parameter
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
                    && matches!(&expected_params[i], Type::TypeVar(id) if self.is_numeric_tv(*id))
                {
                    expected_params[i].clone()
                } else {
                    let declared = self.resolve_type_with_number(type_ann).map_err(|e| Diagnostic::error(span, e))?;
                    // an inline record annotation on a lambda whose context
                    // fixes the parameter type takes that type when it has every declared field at the
                    // identical type; otherwise the parameter is exactly the declared record.
                    let ctx = if matches!(type_ann, lin_parse::ast::TypeExpr::Object(f, _) if !f.is_empty()) {
                        match (&declared, expected_params.get(i).map(|t| self.expand_named_aliases(t))) {
                            (Type::Object { fields: bf, .. }, Some(Type::Object { fields: af, sealed: true, .. }))
                                if bf.iter().all(|(k, t)| af.get(k).is_some_and(|u| format!("{:?}", u.erase_lambda_sets()) == format!("{:?}", t.erase_lambda_sets()))) => Some(expected_params[i].clone()),
                            _ => None,
                        }
                    } else { None };
                    match ctx {
                        Some(t) => t,
                        None => declared.open_param(),
                    }
                }
            } else if i < expected_params.len()
                // A `Never` element (an empty literal) types nothing: left as `Never` it would
                // reach lowering as a value with no representation.
                && (!matches!(expected_params[i], Type::TypeVar(_) | Type::Never)
                    || matches!(expected_params[i], Type::TypeVar(n) if crate::compat::is_rigid_type_param(n)))
            {
                // A rigid type parameter of the enclosing generic body (#508) is a known type too:
                // the untyped `x` of `xs.map(x => f(x))` over `xs: T[]` IS a `T`.
                expected_params[i].clone()
            } else if i < expected_params.len()
                && matches!(expected_params[i], Type::TypeVar(n) if n == u32::MAX)
            {
                // The expected param is the `AnyVal` wildcard (`TypeVar(MAX)`) — e.g. the element
                // param of the `for` wrapper's `(AnyVal, Int32) => AnyVal` callback. Bind the param
                // DIRECTLY to `AnyVal` rather than minting a fresh inference var: a fresh var here
                // would be left unsolved for an ambiguous element (a `[]`+push array) and default
                // to the wrong scalar (the regression that surfaced as an `i8` element). This
                // matches the opaque `Function` behaviour, where an AnyVal-wildcard param binds to
                // AnyVal directly. (A non-MAX generic `T`, e.g. map/filter's element, still mints a
                // fresh var below so the receiver can pin it.)
                Type::TypeVar(u32::MAX)
            } else {
                self.inferred_param_type(&param.pattern)
            };

            let (name, name_span) = match &param.pattern {
                Pattern::Ident(name, span) => (name.clone(), Some(*span)),
                _ => (format!("__param_{}", i), None),
            };

            // Type-check the default before defining this param's slot (earlier params
            // are in scope; self-reference is not). Enforce optional-last.
            let typed_default = match &param.default {
                Some(default_expr) => {
                    let _pin = Self::default_pins_type_param(&ty, params, i).map(crate::compat::RigidSuspend::new);
                    let declared = crate::compat::hidden_view(&ty).unwrap_or_else(|| ty.clone());
                    let typed = self.check_expr(default_expr, &declared)?;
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
            self.note_inferred_slot(slot, name_span);
            self.note_poisoned_param(slot, param.type_ann.as_ref());
            self.note_declared_anyval(slot, param.type_ann.as_ref().map(|_| &ty), None);
            // Record a definition-site type entry for this parameter (LSP inlay hints). Here `ty`
            // is usually already the resolved hint from the call context (e.g. a `for` callback's
            // element type); any residual TypeVar is zonked when appended to `span_type_map` at
            // the end of `check_module`. Metadata-only. See `infer_function` for the rationale.
            if let Some(ns) = name_span {
                self.param_def_span_types.push((ns, ty.clone()));
            }
            typed_params.push(TypedParam { slot, name, ty: ty.clone(), default: typed_default });

            // Destructuring param → preamble stmts, via the shared val-destructuring code path
            // (also runs the inner-scope shadowing check, ADR-016, on each bound name).
            let param_slot = typed_params.last().unwrap().slot;
            self.bind_destructure_param(&param.pattern, param_slot, &ty, span, &mut param_destr_stmts)?;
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
        // path (PERFORMANCE.md § Combinator inlining and fusion) is preserved (no captures added, no thunk). A non-`Int32` extra expected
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
                && declared_concrete.as_ref().map_or(true, |d| d.get(i).copied().unwrap_or(true))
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
        let block_body = self.is_block_body(body);
        let prev_discard = std::mem::replace(&mut self.discard_tail, block_body);
        self.in_tail_position = self.current_function.is_some() || block_body;
        // Push the self-slot (same rationale as infer_function).
        let self_slot: Option<usize> = fn_name
            .and_then(|n| self.env.lookup(n).map(|info| info.slot))
            .filter(|&s| self.forward_declared.contains(&s));
        if let Some(s) = self_slot {
            self.current_fn_self_slots.push((s, type_param_guard.rigid.iter().map(|(id, _)| *id).collect()));
        }

        // Resolve the declared return type up front so the body can be CHECKED against it
        // (bidirectional). This pushes the expected type into the body — needed for singleton
        // string-literal refinement (ADR-010): a `{ "type": "success", .. }` literal in the
        // body narrows its discriminant to the expected `StrLit` variant. Falls back to plain
        // inference when there is no annotation. A bare `Number` return is treated as un-annotated
        // (see `infer_function`); the body's numeric type flows through.
        let number_return = return_type.as_ref().is_some_and(|rt| Self::is_bare_number(rt));
        let declared_ret = match return_type {
            Some(rt) if !Self::is_bare_number(rt) => {
                let ret = self.resolve_type_with_number(rt).map_err(|e| Diagnostic::error(span, e))?;
                let ptys: Vec<Type> = typed_params.iter().map(|p| p.ty.clone()).collect();
                let bound = self.bound_returns.get(&span.start).cloned();
                let handed = crate::compat::hidden_return(ret, &ptys, bound.as_ref());
                // The record types a body hands back were named before the block's aliases were resolved.
                Some(if bound.is_some_and(|b| !b.shared.is_empty()) { self.expand_named_aliases(&handed) } else { handed })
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
                // Expected type for a body with NO written return annotation (issue #78):
        //  * the call already pinned a concrete map return (typed init / outer annotation): use it;
        //  * otherwise, if the return slot is still FREE (a real generic var — never the AnyVal
        //    sentinel `TypeVar(u32::MAX)` — or the empty `{}` the reduce init solved it to) and
        //    shares that slot with a parameter the user annotated with a map type (`reduce`'s
        //    `(acc: U, x) => U`), the annotation fixes the slot: use the annotated map type.
        let acc_ret_hint: Option<Type> = if return_type.is_none() {
            if matches!(expected_ret, Type::Map { .. }) && !expected_ret.contains_type_var() {
                Some(expected_ret.clone())
            } else {
                let free_slot = match expected_ret {
                    Type::TypeVar(id) => *id != u32::MAX,
                    Type::Object { fields, .. } => fields.is_empty(),
                    _ => false,
                };
                if free_slot {
                    params.iter().enumerate().find_map(|(i, p)| {
                        let ty = &typed_params.get(i)?.ty;
                        (p.type_ann.is_some()
                            && matches!(ty, Type::Map { .. })
                            && expected_params.get(i) == Some(expected_ret))
                        .then(|| ty.clone())
                    })
                } else {
                    None
                }
            }
        } else {
            None
        };
        let ret_hint = if declared_ret.is_none() {
            acc_ret_hint.clone().or_else(|| {
                let concrete = !expected_ret.contains_type_var() && !matches!(expected_ret, Type::Never);
                let hinted = self.check_callback_body
                    || Self::expected_ret_drives_body(expected_ret)
                    || expected_ret.is_integer()
                    || (concrete
                        && (matches!(expected_ret, Type::Array(_))
                            || super::expr::type_mentions_literal(expected_ret)
                            || matches!(expected_ret, Type::Union(vs) if vs.iter().any(|v| matches!(v, Type::Object { .. })))));
                hinted.then(|| expected_ret.clone())
            })
        } else {
            None
        };
        let ret_hint = ret_hint.or_else(|| result_shape.clone());
        self.push_ret_frame(declared_ret.clone(), ret_hint, block_body, Self::body_end_span(body), true);
        if declared_ret.is_none() {
            let literals = self.literal_tails(body, expected_ret);
            if let Some(frame) = self.ret_frames.last_mut() {
                frame.literals = literals;
            }
        }
        let body_in_fn_ctx = self.function_typed_context || declared_ret.as_ref().is_some_and(super::expr::type_mentions_function);
        let prev_fn_ctx = std::mem::replace(&mut self.function_typed_context, body_in_fn_ctx);
        let outer_guess = self.guessed_expectation;
        self.guessed_expectation &= declared_ret.is_none();
        let result_numbers = (declared_ret.is_none() && !crate::compat::contains_free_type_var(expected_ret) && !expected_ret.contains_type_var())
            .then(|| expected_ret.clone());
        if let Some(frame) = self.ret_frames.last_mut() {
            frame.result_numbers = result_numbers.clone();
        }
        let typed_body_raw = match &declared_ret {
            Some(declared)
                if super::expr::expected_pushes_into_branches(declared)
                    || super::expr::array_literal_tails(declared, body) =>
            {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            Some(declared) if super::expr::lambda_for_function(declared, body) => self.check_declared(body, declared)?,
            // Tuple (FixedArray) declared return with an array-literal body: same as the first
            // `infer_function` copy above — see there for the full rationale.
            Some(declared @ Type::FixedArray(_)) if Self::body_tail_is_array_literal(body) => {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            // A typed index-signature MAP declared return (`{ String: T }`) whose body is a generic
            // CALL / DOT-CALL: route through `check_expr` so the expected map type drives the call's
            // generic inference (ADR-017) — e.g. `(stops): M => stops.map(...).fromEntries()`, where
            // the expected `M = { String: UInt32 }` solves `fromEntries`'s `T` and flows back up the
            // chain. `check_expr` falls through to `infer_expr` + the SAME post-pass compatibility
            // check for any other map-returning body, so non-call bodies are unaffected. (`Map` is also
            // in `expected_pushes_into_branches`, so the first arm usually fires first; this arm is the fallback.)
            Some(declared @ Type::Map { .. })
                if matches!(Self::body_tail_expr(body), Some(Expr::Call { .. } | Expr::DotCall { .. } | Expr::Object(..) | Expr::If { .. } | Expr::Match { .. })) =>
            {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            // A nested list returned after an `is` test: the body must be checked where the proof
            // holds, not inferred and compared afterwards.
            Some(declared @ Type::Array(_))
                if crate::compat::holds_unconverted_list(declared, Some(&self.env)) && Self::mentions_is_test(body) =>
            {
                checked_against_declared = true;
                self.check_expr(body, declared)?
            }
            // Phase 4.5: a generic combinator whose body is `=> arrayAllocate(n)` and whose
            // declared return is an `Array(_)` must be CHECKED against that return so the fresh
            // allocation's AnyVal-wildcard element type is refined to the declared element (the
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
            // CONCRETE expected return type (ADR-017). Check the body against it bidirectionally so
            // a structured expected return (especially a TUPLE / record / map) flows into the body
            // — e.g. `.map(stop => [stop, 100])` where the callback's expected return is the solved
            // `[String, UInt32]`: the body's array literal is then checked against that tuple shape
            // and forms a tuple, instead of inferring the unioned `(String|Int32)[]`. Gated to a
            // fully-concrete (no generic type var) STRUCTURED expected return so an ordinary
            // callback whose return is still a free generic `U` (the common case) keeps plain
            // inference and stays free for the call site to solve from the body. The post-pass
            // `ret_type` reconciliation below still records the body's resulting type.
            None if !self.guessed_expectation
                && !crate::compat::contains_free_type_var(expected_ret)
                && super::expr::lambda_for_function(expected_ret, body) =>
            {
                self.check_expr(body, expected_ret)?
            }
            None if self.check_callback_body || Self::expected_ret_drives_body(expected_ret) => {
                self.check_expr(body, expected_ret)?
            }
            // A concrete expected array return and a body made only of array literals: each literal
            // adopts the expected element type (`call(() => [])` against `() => Int32[]`).
            None if !expected_ret.contains_type_var()
                && super::expr::array_literal_tails(expected_ret, body) =>
            {
                self.check_expr(body, expected_ret)?
            }
            // No written return, but the callback's return type is the SAME generic slot as one of
            // its parameters (`reduce`: `(acc: U, x) => U`) and the user ANNOTATED that parameter
            // with a map type. The annotation fixes that slot, so the body's expected return is the
            // annotated map type — it reaches the map literal's entries (`{ ...acc, [k]: 1 }` makes
            // `1` a `UInt8`, issue #78) instead of the call's earlier guess (e.g. the `{}` init).
            // A lambda whose body is a record literal and whose expected return is a concrete
            // UNION of records (`Promise<T>`/`T[]` seeding a generic thunk's `X = T`): check the
            // literal against it so the discriminant adopts its singleton type rather than
            // widening to `String` (#239).
            None if matches!(Self::body_tail_expr(body), Some(Expr::Object(..)))
                && matches!(expected_ret, Type::Union(vs) if vs.iter().any(|v| matches!(v, Type::Object { .. })))
                && !expected_ret.contains_type_var() =>
            {
                // Speculative: on failure discard the attempt and infer the body bottom-up.
                let snap = self.checker_state_snapshot();
                match self.check_expr(body, expected_ret) {
                    Ok(t) => t,
                    Err(_) => {
                        self.restore_checker_state(snap);
                        self.infer_expr(body)?
                    }
                }
            }
            None if acc_ret_hint.is_some() => {
                let hint = acc_ret_hint.as_ref().unwrap();
                self.check_expr(body, hint)?
            }
            // A concrete expected return that mentions a LITERAL type (`StopId | Null` seeded
            // from `val xs: (StopId | Null)[] = arr.map(c => …)`, ADR-010): check the body against
            // it so a bare literal in a branch keeps its literal type instead of widening to
            // `String`. Speculative, like the record case above, and only tried when the body's
            // tail can produce a bare literal (`literal_tail_candidate`), so a nest of lambdas
            // whose check fails is not re-checked once per level (2^depth).
            None if !expected_ret.contains_type_var()
                && super::expr::type_mentions_literal(expected_ret)
                && literal_tail_candidate(body) =>
            {
                let snap = self.checker_state_snapshot();
                match self.check_expr(body, expected_ret) {
                    Ok(t) => t,
                    Err(_) => {
                        self.restore_checker_state(snap);
                        self.infer_expr(body)?
                    }
                }
            }
            None if result_shape.is_some() => {
                let snap = self.checker_state_snapshot();
                match self.check_expr(body, result_shape.as_ref().unwrap()) {
                    Ok(t) => t,
                    Err(_) => {
                        self.restore_checker_state(snap);
                        self.infer_expr(body)?
                    }
                }
            }
            None if result_numbers.as_ref().is_some_and(|t| self.holds_numbers(t))
                && matches!(body, Expr::Call { .. } | Expr::DotCall { .. }) =>
            {
                match self.try_result_type(span, expected_ret, |checker| {
                    checker.expected_call_result = Some(expected_ret.clone());
                    let typed = checker.infer_expr(body);
                    checker.expected_call_result = None;
                    typed
                }) {
                    Some(typed) => typed,
                    None => self.infer_expr(body)?,
                }
            }
            _ => self.infer_body(body, declared_ret.as_ref())?,
        };
        let typed_body_raw = match &declared_ret {
            Some(declared) if declared.is_any_val() => Self::loosen_dynamic_literal(typed_body_raw),
            _ => typed_body_raw,
        };
        let typed_body_raw = match &result_numbers {
            Some(expected) => {
                let typed = self.widen_to_expected(typed_body_raw, expected);
                self.check_result_of_other_literals(typed, body, expected, span)
            }
            None => typed_body_raw,
        };
        self.guessed_expectation = outer_guess;
        self.function_typed_context = prev_fn_ctx;
        self.discard_tail = prev_discard;
        let ret_frame = self.pop_ret_frame();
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
        let mut typed_body = match &declared_ret {
            Some(d) => self.widen_to_expected(typed_body, d),
            None if expected_ret.is_integer() => Self::widen_arith_to(typed_body, expected_ret),
            _ => typed_body,
        };
        // A lambda whose context fixes a concrete return type but whose body is still an unresolved `AnyVal`
        // (an operator over a generic `Number` operand, resolved at monomorphisation) returns that type: the body
        // is converted to it here, rather than leaving a deferred `AnyVal` return (#552).
        if declared_ret.is_none()
            && !self.lenient_json
            && typed_body.ty().is_any_val()
            && matches!(typed_body, TypedExpr::BinaryOp { .. } | TypedExpr::UnaryOp { .. })
            && !expected_ret.is_any_val()
            && !expected_ret.contains_type_var()
            && !matches!(expected_ret, Type::Never)
        {
            let from = typed_body.ty();
            typed_body = TypedExpr::Coerce { span, from, to: expected_ret.clone(), expr: Box::new(typed_body) };
        }
        if let Some(declared) = &declared_ret {
            typed_body = self.settle_anyval(typed_body, declared)?;
            self.tuple_tails_as_list(&mut typed_body, declared);
        }
        let mut ret_frame = ret_frame;
        let early_returns = ret_frame.as_ref().is_some_and(|f| !f.returned.is_empty());
        if let Some(f) = ret_frame.as_mut().filter(|f| early_returns && declared_ret.is_none()) {
            self.leave_unfit_results(&mut typed_body, &mut f.returned, f.declared.as_ref().or(f.hint.as_ref()));
        }
        let body_ty = match &ret_frame {
            Some(f) if early_returns => self.join_returned(typed_body.ty(), &f.returned, span)?,
            _ => typed_body.ty(),
        };
        let mut typed_body = typed_body;
        if early_returns {
            let result = declared_ret.clone().unwrap_or_else(|| body_ty.clone());
            self.adopt_result_values(&mut typed_body, &result)?;
        }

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
        let mut captures_map = self.capture_stack.pop().unwrap_or_default();
        // The env is built before the closure it belongs to exists, so it cannot hold it.
        if let Some(s) = self_slot {
            captures_map.remove(&s);
        }
        self.fn_starts.pop();
        let frame_assigned = self.frame_assigned.pop().unwrap_or_default();
        self.leave_closure(closure_flow_mark, frame_assigned);
        self.index_narrowings = outer_narrowings;
        let mut captures: Vec<Capture> = captures_map.into_values().collect();
        captures.sort_by_key(|c| c.outer_slot);

        // A bare `Number` return (ADR-008, reversed): require the body to be numeric (or a
        // numeric-bounded var), then surface the body's type so the call site can pin it.
        if number_return {
            if !body_ty.is_numeric()
                && !matches!(body_ty, Type::TypeVar(id) if self.is_numeric_tv(id))
            {
                return Err(Diagnostic::error(
                    span,
                    format!("Function body has type {}, declared return type is Number (a numeric type)", body_ty),
                ).with_help("a `Number` return requires the body to evaluate to a numeric family".to_string()));
            }
            let lambda_id = self.next_lambda_id();
            let mut typed_body = typed_body;
            if early_returns {
                Self::set_body_ty(&mut typed_body, &body_ty);
            }
            return Ok(TypedExpr::Function {
                name: None,
                params: typed_params,
                body: Box::new(typed_body),
                ret_type: body_ty,
                captures,
                span,
                lambda_id,
                thread_bound: false,
            });
        }

        let ret_type = if let Some(declared) = declared_ret {
            self.note_generic_tails(body, &declared);
            if !matches!(declared, Type::Null) && !checked_against_declared && !self.types_compatible(&body_ty, &declared) {
                let mut msg = format!(
                    "Function body has type {}, declared return type is {}",
                    body_ty, declared
                );
                if let Some(breakdown) = self.explain_mismatch(&body_ty, &declared) {
                    msg.push_str(&breakdown);
                }
                return Err(self.with_rigid_type_param_help(Diagnostic::error(span, msg), &body_ty, &declared));
            }
            declared
        } else if matches!(expected_ret, Type::TypeVar(id)
            if *id >= 9001 && *id != u32::MAX)
            && (!matches!(body_ty, Type::TypeVar(_))
                // Not an `AnyVal` that only stands for an operation on a parameter still to be
                // solved (`n => n + 1`): that must leave the generic uninferred.
                || (body_ty.is_any_val() && !self.lenient_json
                    && !typed_params.iter().any(|p| {
                        super::call::contains_unsolved_type_var(&p.ty) && reads_slot(&typed_body, p.slot)
                    }))
                || matches!(body_ty, Type::TypeVar(id) if self.is_numeric_tv(id) || (!self.lenient_json && crate::compat::is_rigid_type_param(id))))
        {
            // (The enclosing generic's own rigid type parameter counts as a concrete body type in user code, so
            // `<T>(xs: T[]): String[] => xs.map(x => x)` binds the combinator's `U` to `T` and is rejected; the
            // trusted stdlib keeps the boxed polymorphic-slot return its intrinsics expect (#541).)
            // Expected return is a QUANTIFIED GENERIC type parameter (`<U>`, id ≥ 9001) and the
            // body has a concrete type: surface the concrete `body_ty` as the lambda's return.
            // This is what lets a higher-order generic call (`mymap(arr, x => x*2)` where
            // `mymap`'s `f: (T) => U`) bind `U` from the lambda body — the call site's
            // `collect_and_save_subs` reads the lambda's concrete return and the result type
            // `U[]` becomes `Int32[]`, so monomorphization can specialize. Forcing the bare
            // generic TypeVar here (as the polymorphic-slot case below does) would leave `U`
            // uninferrable and the call would fall back to a boxed copy.
            // A body that is a numeric-bounded `Number` var (ADR-008, reversed) is ALSO surfaced
            // here (not a free polymorphic slot): it pins the combinator's `U` to that var so a
            // nested `(xs: Number[]) => xs.map((v: Number) => v*2)` propagates the element family
            // (`v` reuses `xs`'s element var) into the return — otherwise `U` stays an independent
            // free var and the outer call can't infer it (the bug-#4 nested-callback case).
            body_ty
        } else if matches!(expected_ret, Type::TypeVar(_)) {
            // Expected return is a TypeVar (e.g. worker reply, promise result, or an AnyVal/`Function`
            // polymorphic slot). Use TypeVar so codegen boxes the concrete result — ensures a
            // consistent tagged calling convention when the closure is called through a
            // polymorphic slot.
            if expected_ret.is_any_val() {
                self.widen_into_any(&body_ty, span);
            }
            expected_ret.clone()
        } else if expected_ret.is_numeric()
            && body_ty.is_numeric()
            && body_ty != *expected_ret
            && self.types_compatible(&body_ty, expected_ret)
        {
            // Implicit numeric WIDENING at the lambda's return (spec §21, ADR-019): the expected
            // function type declares a wider numeric return (a `([Int32, UInt8], …) => Int32` sort
            // comparator whose body is a `UInt8` subtraction). Record the EXPECTED type as the
            // lambda's return so its signature matches the slot it flows into; lowering then
            // materialises the zext/sext/fpext on the return path (`lower_function_expr_with_id`'s
            // return coercion). Recording the narrower body type left the closure returning an
            // `i8` where the caller reads an `i32` (`lin_box_int32(i8)` — invalid LLVM).
            expected_ret.clone()
        } else if Type::sum_type_eligible(expected_ret)
            && !expected_ret.contains_type_var()
            && !body_ty.contains_type_var()
            && !body_ty.is_any_val()
            && (body_ty == *expected_ret || matches!(body_ty, Type::Object { .. }))
            && self.types_compatible(&body_ty, expected_ret)
        {
            // The context fixes the return to a concrete sum type (`reduce`'s accumulator) and the body
            // is one of its variant records or the sum itself: the lambda returns the sum, so the packed
            // node is built directly.
            expected_ret.clone()
        } else {
            body_ty
        };

        let lambda_id = self.next_lambda_id();
        {
            let env = &mut self.env;
            super::join_narrow::narrow_read_only_joins(&mut typed_body, &mut |n, ty| env.define(n.to_string(), ty, false));
        }
        if early_returns {
            Self::set_body_ty(&mut typed_body, &ret_type);
        }
        Ok(TypedExpr::Function {
            name: None,
            params: typed_params,
            body: Box::new(typed_body),
            ret_type,
            captures,
            span,
            lambda_id,
            thread_bound: false,
        })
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
