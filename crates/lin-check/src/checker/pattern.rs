use crate::env::TypeEnv;
use indexmap::IndexMap;
use lin_common::{Diagnostic, Span};
use lin_parse::ast::{MatchPattern, Pattern};

use super::Checker;
use super::helpers::{collect_type_subs, occurs_in};
use crate::resolve::resolve_type;
use crate::typed_ir::*;
use crate::types::Type;

impl Checker {
    /// Build the `Error` discriminant pattern `{ "type": "error", "message": _ }` used to
    /// desugar `is Error` (ADR-030). Field presence is checked for both keys; `"type"` carries
    /// the literal value constraint `"error"` so a decoded value (which never has
    /// `"type" == "error"`) does not match.
    fn error_discriminant_pattern(&self, span: lin_common::Span) -> TypedPattern {
        TypedPattern::Object {
            fields: vec![
                TypedPatternField {
                    key: "type".to_string(),
                    binding_slot: None,
                    value_pattern: Some(Box::new(TypedExpr::StringLit("error".to_string(), Type::Str, span))),
                    type_test: None,
                    ty: Type::Str,
                    key_declared: false,
                },
                TypedPatternField {
                    key: "message".to_string(),
                    binding_slot: None,
                    value_pattern: None,
                    // `is` narrows, so the binding's `message` is read as a String (ADR-029); `has`
                    // narrows nothing and tests presence alone.
                    type_test: (!self.in_has_pattern).then(|| Box::new(TypedPattern::TypeCheck(Type::Str, span))),
                    ty: Type::Str,
                    key_declared: false,
                },
            ],
            rest: None,
            span,
        }
    }

    /// Narrow the scrutinee binding to `narrow_to` (the complement of preceding excluded `is`
    /// arms) within the current arm scope. Reuses the original slot via `define_narrowed` (the
    /// runtime value is identical; only the static type tightens). No-op when there is no
    /// narrowing to apply. Must be called after the arm's `push_scope`.
    fn apply_arm_complement_narrowing(&mut self, scrutinee_name: Option<&str>, narrow_to: Option<&Type>) {
        if let (Some(name), Some(ty)) = (scrutinee_name, narrow_to) {
            if let Some(info) = self.env.lookup(name) {
                let slot = info.slot;
                let mutable = info.mutable;
                let declared = info.declared_ty.clone().unwrap_or_else(|| info.ty.clone());
                self.env.define_narrowed(name.to_string(), ty.clone(), slot, mutable, declared);
            }
        }
    }

    /// Check an `is` arm's pattern and narrow the scrutinee binding inside the arm's scope. The narrowed
    /// binding reuses the original slot so `LocalGet` can unbox the tagged value. A structural test on a
    /// value with one matching record member narrows to that member and records facts (`same_record`).
    fn enter_is_arm(
        &mut self,
        pat: &Pattern,
        scrutinee_ty: &Type,
        scrutinee_name: Option<&str>,
        narrow_to: Option<&Type>,
    ) -> Result<(TypedMatchPattern, Option<super::narrow_copy::NarrowCopy>), Diagnostic> {
        let tp = self.check_pattern(pat, scrutinee_ty)?;
        let mut narrowed = self.is_arm_narrowing(pat, &tp, scrutinee_ty, narrow_to);
        let mut plan = None;
        if let (Some(_), TypedPattern::TypeCheck(ty, _) | TypedPattern::TypeCheckDeep(ty, _, _)) = (scrutinee_name, &tp) {
            if narrowed.as_ref() == Some(ty) && !self.declared_as_sum(scrutinee_name) {
                plan = self.same_record_plan(narrow_to.unwrap_or(scrutinee_ty), ty);
                if let Some(p) = &plan {
                    narrowed = Some(p.member.clone());
                }
            }
        }
        let copy = match (scrutinee_name, &narrowed, &tp) {
            (Some(name), Some(to), TypedPattern::TypeCheck(ty, _) | TypedPattern::TypeCheckDeep(ty, _, _)) if to == ty => {
                self.env.lookup(name).and_then(|i| self.narrow_copy(i.slot, i.declared_ty.as_ref().unwrap_or(&i.ty), ty))
            }
            _ => None,
        };
        if let (Some(name), Some(narrowed_ty)) = (scrutinee_name, narrowed) {
            if let Some(orig_info) = self.env.lookup(name) {
                let orig_slot = orig_info.slot;
                let orig_mutable = orig_info.mutable;
                let orig_declared = orig_info.declared_ty.clone().unwrap_or_else(|| orig_info.ty.clone());
                self.env.define_narrowed(name.to_string(), narrowed_ty.clone(), orig_slot, orig_mutable, orig_declared);
            } else {
                self.env.define(name.to_string(), narrowed_ty.clone(), false);
            }
            if let Some(p) = &plan {
                self.enter_same_record(name, p);
            }
        }
        Ok((TypedMatchPattern::Is(tp), copy))
    }

    pub(crate) fn check_match_arm(
        &mut self,
        arm: &lin_parse::ast::MatchArm,
        scrutinee_ty: &Type,
        scrutinee_name: Option<&str>,
        narrow_to: Option<&Type>,
    ) -> Result<TypedMatchArm, Diagnostic> {
        self.env.push_scope();
        let views_base = self.same_record_views.len();

        let mut copy = None;
        let typed_pattern = match &arm.pattern {
            MatchPattern::Is(pat) => {
                let (pattern, narrowed_copy) = self.enter_is_arm(pat, scrutinee_ty, scrutinee_name, narrow_to)?;
                copy = narrowed_copy;
                pattern
            }
            MatchPattern::Has(pat) => {
                self.apply_arm_complement_narrowing(scrutinee_name, narrow_to);
                TypedMatchPattern::Has(self.check_has_pattern(pat, scrutinee_ty)?)
            }
            MatchPattern::Else => {
                // Flow-narrow the scrutinee to the complement of every preceding guard-free `is X`
                // arm (those `X` cases are already handled) in this `else`/later arm. Generalizes
                // the old Null-only rule. See `complement_narrowing`.
                self.apply_arm_complement_narrowing(scrutinee_name, narrow_to);
                TypedMatchPattern::Else
            }
        };

        let typed_guard = if let Some(ref guard) = arm.guard {
            let outer_tail = self.in_tail_position;
            self.in_tail_position = false;
            let g = self.check_expr(guard, &Type::Bool);
            self.in_tail_position = outer_tail;
            self.guard_facts = self.index_narrowings.clone();
            Some(g.map_err(|mut error| {
                Self::add_condition_help(guard, &mut error);
                error
            })?)
        } else {
            None
        };

        let copied = self.narrow_copied.len();
        self.narrow_copied.extend(copy.clone());
        let mut typed_body = self.infer_expr(&arm.body);
        self.narrow_copied.truncate(copied);
        let mut typed_body = typed_body?;
        let mut typed_guard = typed_guard;
        if let Some(copy) = &copy {
            typed_guard = typed_guard.map(|g| self.copy_narrowed(copy, g));
            typed_body = self.copy_narrowed(copy, typed_body);
        }

        self.env.pop_scope();
        self.end_same_record_scope(views_base);

        Ok(TypedMatchArm {
            pattern: typed_pattern,
            guard: typed_guard,
            body: typed_body,
            span: arm.span,
        })
    }

    /// Type of field `key` bound by an object pattern over a UNION of records. The variants that
    /// can match are those that (a) are objects, (b) carry `key`, and (c) are compatible with every
    /// literal-valued field in the pattern (`"k": "add"` rules out a variant whose `"k"` is the
    /// singleton `"num"`). Returns the union of that field's type over the surviving variants, or
    /// `None` when the scrutinee is not such a union (or nothing survives), so the caller falls
    /// back to its generic handling.
    fn union_object_field_ty(
        scrutinee_ty: &Type,
        key: &str,
        pat_fields: &[lin_parse::ast::ObjectPatternField],
    ) -> Option<Type> {
        let Type::Union(variants) = scrutinee_ty else { return None };
        let mut tys: Vec<Type> = Vec::new();
        for v in variants {
            let Type::Object { fields, .. } = v else { continue };
            let compatible = pat_fields.iter().all(|pf| {
                let (Some(k), Some(lin_parse::ast::Expr::StringLit(lit, _))) = (pf.key.as_ref(), pf.value_pattern.as_ref()) else {
                    return true;
                };
                match fields.get(k) {
                    Some(Type::StrLit(s)) => s == lit,
                    _ => true,
                }
            });
            if !compatible {
                continue;
            }
            if let Some(t) = fields.get(key) {
                if !tys.contains(t) {
                    tys.push(t.clone());
                }
            }
        }
        match tys.len() {
            0 => None,
            1 => tys.pop(),
            _ => Some(Type::flatten_union(tys)),
        }
    }

    /// The type the scrutinee binding narrows to inside an `is`-arm.
    ///   - `is T` (`TypeCheck`/`TypeCheckDeep`, ADR-029) narrows to `T` — except when every member
    ///     of `T` is a literal (`is StopId` with `StopId = "r" | "o"`), and for a literal pattern
    ///     (`is "r"`): those narrow to the literals the scrutinee can hold (ADR-010).
    ///   - `is Error` narrows to the union's `Error` member.
    ///   - Anything else (a binding/destructure, or a literal test that cannot narrow) falls back
    ///     to the complement of preceding excluded arms, if any — this still tightens the
    ///     scrutinee away from cases already handled above.
    fn is_arm_narrowing(&self, pat: &Pattern, tp: &TypedPattern, scrutinee_ty: &Type, narrow_to: Option<&Type>) -> Option<Type> {
        let base = narrow_to.unwrap_or(scrutinee_ty);
        let literal_then =
            |matched: &Type| self.literal_test_narrowing(base, matched).and_then(|(then_ty, _)| then_ty);
        match tp {
            TypedPattern::TypeCheck(ty, _) | TypedPattern::TypeCheckDeep(ty, _, _) => {
                if self.literal_members(ty).is_some() {
                    // No literal member survives (an `Int64`/`UInt8`/`AnyVal` place tested against
                    // an integer literal type): keep the place's type, as the `if` path does. The
                    // written type would retype a raw scalar slot as a boxed union.
                    literal_then(ty).or_else(|| narrow_to.cloned())
                } else {
                    Some(ty.clone())
                }
            }
            TypedPattern::Literal(_) => match pat {
                Pattern::Literal(e) => Self::literal_pattern_type(e)
                    .and_then(|lit| literal_then(&lit))
                    .or_else(|| narrow_to.cloned()),
                _ => narrow_to.cloned(),
            },
            _ if Self::is_error_pattern(pat) => Self::error_member(scrutinee_ty).or_else(|| narrow_to.cloned()),
            _ => narrow_to.cloned(),
        }
    }

    /// The first opaque type inside `ty` (directly, or as a union member) that has no runtime test.
    fn untestable_opaque(ty: &Type) -> Option<String> {
        match ty {
            Type::Opaque(id, _) => match Type::decl_display_name(id) {
                "Worker" | "ThreadPool" | "BigInt" | "Decimal" | "TarEntry" => None,
                other => Some(other.to_string()),
            },
            Type::Union(ms) => ms.iter().find_map(Self::untestable_opaque),
            _ => None,
        }
    }

    fn is_error_pattern(pat: &Pattern) -> bool {
        matches!(pat, Pattern::TypeName(name, _) if name == "Error")
    }

    /// The `Error` member of a union scrutinee, used to narrow the binding inside an `is Error`
    /// arm (the pattern itself lowers to an object discriminant, which carries no positive type).
    fn error_member(scrutinee_ty: &Type) -> Option<Type> {
        let err = crate::resolve::error_type();
        match scrutinee_ty {
            Type::Union(members) if members.contains(&err) => Some(err),
            // A stream source defers its open failure, so a bare `Stream<..>` value can still be
            // an Error object at runtime (ADR-046): `is Error` narrows it to the Error shape.
            Type::Stream(_) => Some(err),
            _ => None,
        }
    }

    /// Like `check_match_arm`, but checks the arm body against an `expected` type (bidirectional
    /// push). Used when a `match` is in a position with a known structured expected type (e.g. a
    /// declared object return type) so each arm refines/accepts against it directly, rather than
    /// inferring arms independently and unioning them. See `check_branch_against` for the
    /// arm-body compatibility rule (including the `AnyVal`-arm allowance).
    pub(crate) fn check_match_arm_against(
        &mut self,
        arm: &lin_parse::ast::MatchArm,
        scrutinee_ty: &Type,
        scrutinee_name: Option<&str>,
        expected: &Type,
        narrow_to: Option<&Type>,
    ) -> Result<TypedMatchArm, Diagnostic> {
        self.env.push_scope();
        let views_base = self.same_record_views.len();

        let mut copy = None;
        let typed_pattern = match &arm.pattern {
            MatchPattern::Is(pat) => {
                let (pattern, narrowed_copy) = self.enter_is_arm(pat, scrutinee_ty, scrutinee_name, narrow_to)?;
                copy = narrowed_copy;
                pattern
            }
            MatchPattern::Has(pat) => {
                self.apply_arm_complement_narrowing(scrutinee_name, narrow_to);
                TypedMatchPattern::Has(self.check_has_pattern(pat, scrutinee_ty)?)
            }
            MatchPattern::Else => {
                self.apply_arm_complement_narrowing(scrutinee_name, narrow_to);
                TypedMatchPattern::Else
            }
        };

        let typed_guard = if let Some(ref guard) = arm.guard {
            let outer_tail = self.in_tail_position;
            self.in_tail_position = false;
            let g = self.check_expr(guard, &Type::Bool);
            self.in_tail_position = outer_tail;
            self.guard_facts = self.index_narrowings.clone();
            Some(g.map_err(|mut error| {
                Self::add_condition_help(guard, &mut error);
                error
            })?)
        } else {
            None
        };

        let copied = self.narrow_copied.len();
        self.narrow_copied.extend(copy.clone());
        let mut typed_body = self.check_branch_against(&arm.body, expected);
        self.narrow_copied.truncate(copied);
        let mut typed_body = typed_body?;
        let mut typed_guard = typed_guard;
        if let Some(copy) = &copy {
            typed_guard = typed_guard.map(|g| self.copy_narrowed(copy, g));
            typed_body = self.copy_narrowed(copy, typed_body);
        }

        self.env.pop_scope();
        self.end_same_record_scope(views_base);

        Ok(TypedMatchArm {
            pattern: typed_pattern,
            guard: typed_guard,
            body: typed_body,
            span: arm.span,
        })
    }

    /// The type an `is <Name>` test checks for. Usually just the named type, but `is Worker`
    /// (ADR-040) names a parameterised opaque handle without its arguments: the runtime test only
    /// checks the handle kind, so the arguments come from the scrutinee's matching union member
    /// (else `AnyVal`, which is only reachable when no member can be that handle, so the arm is
    /// dead). When the scrutinee holds more than one instantiation of that handle
    /// (`Worker<String, String> | Worker<Int32, Int32>`) the runtime test cannot tell them apart,
    /// so narrowing to either would be unsound: that is an error. A type-variable member (`T` in
    /// `<T>(x: T | Worker<Int32, Int32>)`, or an unannotated lambda parameter) is ambiguous the
    /// same way: it may be specialised to a Worker with OTHER arguments, and the monomorphizer
    /// does not re-check the narrowing, so it is also an error. (`AnyVal` is not such a member: a
    /// handle never converts to `AnyVal`, ADR-040.) Shared by the `match` arm, the `if x is ...`
    /// and the match-complement narrowing paths.
    pub(crate) fn resolve_is_type_name(&self, name: &str, span: Span, scrutinee_ty: &Type) -> Result<Type, String> {
        // A bare generic alias whose body is a parameterised opaque handle: `Worker` itself, or an
        // alias such as `type W1<T> = Worker<T, T>`. The argument count is the opaque's, not the
        // alias's.
        let bare_opaque = self.env.lookup_type(name).and_then(|d| match &d.body {
            Type::Opaque(id, args) if !d.params.is_empty() && !args.is_empty() => Some((id.clone(), args.len())),
            _ => None,
        });
        let Some((id, n)) = bare_opaque else {
            return resolve_type(&lin_parse::ast::TypeExpr::Named(name.to_string(), span), &self.env);
        };
        let handle = Type::decl_display_name(&id).to_string();
        let all: Vec<&Type> = match scrutinee_ty {
            Type::Union(ms) => ms.iter().collect(),
            t => vec![t],
        };
        // A type variable (not the `AnyVal` marker) could be instantiated at any Worker.
        if all.iter().any(|m| matches!(m, Type::TypeVar(i) if *i != u32::MAX)) {
            return Err(format!(
                "`is {name}` cannot be checked on a value whose type is (or includes) a type parameter or an uninferred type: it may be a {handle} with different type arguments, which the runtime test cannot tell apart. Give the value a concrete type (e.g. a `{handle}<...>` annotation) before testing it"
            ));
        }
        let members: Vec<&Type> = all.into_iter().filter(|m| matches!(m, Type::Opaque(i, _) if *i == id)).collect();
        match members.as_slice() {
            [] => Ok(Type::Opaque(id, (0..n).map(|_| crate::resolve::any_val_type()).collect())),
            [one] => Ok((*one).clone()),
            many => Err(format!(
                "`is {name}` cannot tell {} apart at runtime: the test only checks that the value is a {}, not its type arguments. Give the value a single {} type, or keep the instantiations in separate bindings",
                many.iter().map(|t| format!("`{t}`")).collect::<Vec<_>>().join(" and "),
                Type::decl_display_name(&id),
                Type::decl_display_name(&id),
            )),
        }
    }

    pub(crate) fn check_has_pattern(&mut self, pattern: &Pattern, scrutinee_ty: &Type) -> Result<TypedPattern, Diagnostic> {
        let outer = std::mem::replace(&mut self.in_has_pattern, true);
        let typed = self.check_pattern(pattern, scrutinee_ty);
        self.in_has_pattern = outer;
        typed
    }

    pub(crate) fn check_pattern(
        &mut self,
        pattern: &Pattern,
        scrutinee_ty: &Type,
    ) -> Result<TypedPattern, Diagnostic> {
        let declared_scrutinee = crate::compat::declared_object_type(scrutinee_ty);
        let scrutinee_ty = &declared_scrutinee;
        match pattern {
            Pattern::TypeName(..) | Pattern::Type(..) => {
                let (ty, name, span) = match pattern {
                    Pattern::TypeName(name, span) => {
                        let ty = self.resolve_is_type_name(name, *span, scrutinee_ty).map_err(|e| Diagnostic::error(*span, e))?;
                        (ty, name.clone(), span)
                    }
                    Pattern::Type(written, span) => {
                        let ty = resolve_type(written, &self.env).map_err(|e| Diagnostic::error(*span, e))?;
                        (ty, lin_parse::formatter::fmt_type(written), span)
                    }
                    _ => unreachable!("the arm matches type patterns only"),
                };
                // `is Error` / `match | is Error` (ADR-030): `Error` is a structural object
                // alias `{ "type": "error", "message": String }`. A bare tag check would match
                // ANY object (e.g. a successfully-decoded `Person`), so `is Error` could not
                // discriminate a decode failure from a decoded value. Desugar `is Error` into a
                // value-constrained object pattern `{ "type": "error", "message": _ }`, reusing
                // the existing object-pattern lowering which checks field presence AND the
                // `"type" == "error"` discriminant at runtime. The decode-error object always
                // carries `"type": "error"`; a decoded value of any other shape does not.
                if name == "Error" {
                    return Ok(self.error_discriminant_pattern(*span));
                }
                if !self.in_has_pattern {
                    self.require_provable_test(scrutinee_ty, &ty, &name, *span)?;
                }
                // `is <Opaque>` (ADR-040): only the handle kinds the runtime can tell apart (`Worker`,
                // `ThreadPool`) and the boxed numeric/archive kinds have a runtime test. Any other
                // opaque type (e.g. `Regex`, a handle kind no `is` test reads) has no tag, so the test could never
                // succeed; reject it rather than silently evaluating to false.
                if let Some(bad) = Self::untestable_opaque(&ty) {
                    return Err(Diagnostic::error(
                        *span,
                        format!("`is {}` is not supported: a `{}` value has no runtime tag to test", bad, bad),
                    ));
                }
                let mut pattern = TypedPattern::type_test(ty, *span, &self.env);
                if let TypedPattern::TypeCheckDeep(_, named_defs, _) = &mut pattern {
                    // Also the named-type bodies reachable from the SCRUTINEE type (e.g. the
                    // `Ast = Num | BinOp` alias and its variants): IR lowering uses them to recognise a
                    // closed union scrutinee and take the discriminator fast path instead of the
                    // recursive `MatchesSchema`. They never change the descriptor, built from the
                    // target only.
                    let mut seen: std::collections::HashSet<String> = named_defs.iter().map(|(n, _)| n.clone()).collect();
                    crate::checker::call::collect_named_defs(&self.env, scrutinee_ty, &mut seen, named_defs);
                }
                Ok(pattern)
            }
            Pattern::Literal(expr) => {
                let tail = std::mem::replace(&mut self.in_tail_position, false);
                let typed = self.infer_expr(expr);
                self.in_tail_position = tail;
                Ok(TypedPattern::Literal(Box::new(typed?)))
            }
            Pattern::Ident(name, span) => {
                let ty = scrutinee_ty.clone();
                self.check_shadowing(name, *span);
                let slot = self.env.define(name.clone(), ty.clone(), false);
                Ok(TypedPattern::Binding(slot, ty, *span))
            }
            Pattern::Object(fields, rest, span) => {
                self.reject_object_pattern_on_int_map(scrutinee_ty, !fields.is_empty(), *span)?;
                let mut typed_fields = Vec::new();
                for field in fields {
                    let key = field
                        .key
                        .clone()
                        .or_else(|| match &field.pattern {
                            Pattern::Ident(name, _) => Some(name.clone()),
                            _ => None,
                        })
                        .unwrap_or_default();

                    let mut key_declared = false;
                    let field_ty = if let Type::Object { fields: ref obj_fields, .. } = scrutinee_ty {
                        key_declared = obj_fields.contains_key(&key);
                        obj_fields.get(&key).cloned().unwrap_or(Type::Null)
                    } else if let Some(t) = Self::union_object_field_ty(scrutinee_ty, &key, fields) {
                        key_declared = true;
                        // A union of records (e.g. a recursive sum `Num | Add`): type the binding
                        // from the variants that can match this pattern, instead of an unresolved
                        // inference variable (which left a recursive-child binding mis-represented
                        // as a boxed value, #177).
                        t
                    } else if let Some(v) = self.string_map_value_ty(scrutinee_ty) {
                        // Match arm over `{ String: V }`: the key is guaranteed present (#82).
                        v
                    } else {
                        self.env.fresh_type_var()
                    };
                    // PERFORMANCE.md § Nullable records: a recursive record's `Named | Null` field is unrolled one level at the
                    // read, exactly as `n["next"]` is (#538).
                    let field_ty = self.unroll_named_nullable_record(field_ty);

                    // `{ "c": Int32 }` / `{ "c": Person }`: an identifier sub-pattern that names a
                    // type (and is not a value in scope) is a per-field `is T` test, not a
                    // binding. Decided here (not in the parser) so destructuring `val { "K": K }`
                    // and bindings that merely look like type names keep binding.
                    let type_pat = match &field.pattern {
                        Pattern::TypeName(n, sp) => Some(Pattern::TypeName(n.clone(), *sp)),
                        Pattern::Ident(n, sp) if self.ident_names_concrete_type(n, *sp) => {
                            Some(Pattern::TypeName(n.clone(), *sp))
                        }
                        _ => None,
                    };

                    let binding_slot = match &field.pattern {
                        Pattern::Ident(..) if type_pat.is_some() => None,
                        Pattern::Ident(name, name_span) => {
                            self.check_shadowing(name, *name_span);
                            Some(self.env.define(name.clone(), field_ty.clone(), false))
                        }
                        _ => None,
                    };

                    let value_pattern = if let Some(ref vp) = field.value_pattern {
                        let tail = std::mem::replace(&mut self.in_tail_position, false);
                        let typed_vp = self.infer_expr(vp);
                        self.in_tail_position = tail;
                        let typed_vp = typed_vp?;
                        if matches!(scrutinee_ty, Type::Object { fields: f, .. } if f.contains_key(&key)) {
                            self.warn_dead_literal_field(&key, &field_ty, &typed_vp);
                        } else if let Some(mt) = self.string_map_field_ty(scrutinee_ty) {
                            // String map: the key may be absent, so `null` can match (`V | Null`).
                            if !matches!(scrutinee_ty, Type::Object { .. }) {
                                self.warn_dead_literal_field(&key, &mt, &typed_vp);
                            }
                        }
                        Some(Box::new(typed_vp))
                    } else {
                        None
                    };

                    let type_test = match &type_pat {
                        // A key the record type does not declare may still be there, holding anything.
                        Some(tp) if !key_declared && matches!(scrutinee_ty, Type::Object { .. }) => {
                            Some(Box::new(self.check_pattern(tp, &crate::resolve::any_val_type())?))
                        }
                        Some(tp) => Some(Box::new(self.check_pattern(tp, &field_ty)?)),
                        // A nested object/array sub-pattern (`{ "p": [a, b] }`, `{ "o": { "k": v } }`):
                        // recorded in `type_test` too — it is tested against (and binds from) the
                        // fetched field value, exactly like a type-name sub-pattern.
                        None if matches!(&field.pattern, Pattern::Object(..) | Pattern::Array(..)) => {
                            Some(Box::new(self.check_pattern(&field.pattern, &field_ty)?))
                        }
                        None => None,
                    };

                    typed_fields.push(TypedPatternField {
                        key,
                        binding_slot,
                        value_pattern,
                        type_test,
                        ty: field_ty,
                        key_declared,
                    });
                }

                let rest_slot = if let Some(name) = rest {
                    self.check_shadowing(name, *span);
                    Some(self.env.define(name.clone(), Type::object(IndexMap::new()), false))
                } else {
                    None
                };

                Ok(TypedPattern::Object {
                    fields: typed_fields,
                    rest: rest_slot,
                    span: *span,
                })
            }
            Pattern::Array(elements, rest, span) => {
                let mut typed_elements = Vec::new();
                for (i, elem) in elements.iter().enumerate() {
                    let elem_ty = if let Type::Array(ref inner) = scrutinee_ty {
                        *inner.clone()
                    } else if let Type::FixedArray(ref types) = scrutinee_ty {
                        types.get(i).cloned().unwrap_or(Type::Never)
                    } else {
                        self.env.fresh_type_var()
                    };
                    // PERFORMANCE.md § Nullable records: a recursive record's `Named | Null` (#563) or bare `Named` (#569) element is unrolled
                    // one level, as `xs[0]` is.
                    let elem_ty = self.unroll_named_record_elem(self.unroll_named_nullable_record(elem_ty));
                    // An uppercase identifier naming a type (and not a value in scope) is an
                    // `is T` element test, not a binding (same rule as object-field sub-patterns).
                    let elem_pat = match elem {
                        Pattern::Ident(n, sp) if self.ident_names_concrete_type(n, *sp) => {
                            Pattern::TypeName(n.clone(), *sp)
                        }
                        other => other.clone(),
                    };
                    let typed_elem = self.check_pattern(&elem_pat, &elem_ty)?;
                    if let TypedPattern::Literal(lit) = &typed_elem {
                        if matches!(scrutinee_ty, Type::Array(_) | Type::FixedArray(_))
                            && !literal_can_match(lit, &elem_ty)
                        {
                            self.diagnostics.push(Diagnostic::warning(
                                lit.span(),
                                format!(
                                    "this pattern can never match: element {} is `{}`, but the pattern requires `{}`",
                                    i, elem_ty, lit.ty()
                                ),
                            ));
                        }
                    }
                    typed_elements.push(typed_elem);
                }

                let mut rest_ty = Type::Array(Box::new(Type::Never));
                let rest_slot = if let Some(name) = rest {
                    self.check_shadowing(name, *span);
                    let elem_ty = if let Type::Array(ref inner) = scrutinee_ty {
                        Type::Array(inner.clone())
                    } else {
                        Type::Array(Box::new(self.env.fresh_type_var()))
                    };
                    rest_ty = elem_ty.clone();
                    Some(self.env.define(name.clone(), elem_ty, false))
                } else {
                    None
                };

                Ok(TypedPattern::Array {
                    elements: typed_elements,
                    rest: rest_slot,
                    rest_ty,
                    span: *span,
                })
            }
            Pattern::Wildcard(span) => Ok(TypedPattern::Wildcard(*span)),
        }
    }

    /// Whether an uppercase identifier sub-pattern names a concrete type (so it is an `is T` test)
    /// rather than a binding. A generic type parameter (`<K>`, defined as a `TypeVar`) is NOT a
    /// type test: such a name keeps binding.
    fn ident_names_concrete_type(&self, n: &str, sp: lin_common::Span) -> bool {
        n.chars().next().is_some_and(|c| c.is_uppercase())
            && self.env.lookup(n).is_none()
            && matches!(
                resolve_type(&lin_parse::ast::TypeExpr::Named(n.to_string(), sp), &self.env),
                Ok(t) if !matches!(t, Type::TypeVar(_))
            )
    }

    /// A literal (or `null`) element in an irrefutable destructuring array pattern is an error:
    /// a destructuring binding must always match (mirrors the object-pattern rule).
    pub(crate) fn reject_refutable_elements(&mut self, elements: &[Pattern]) {
        for e in elements {
            let span = match e {
                Pattern::Literal(x) => Some(x.span()),
                Pattern::TypeName(_, sp) | Pattern::Type(_, sp) => Some(*sp),
                _ => None,
            };
            if let Some(span) = span {
                self.diagnostics.push(Diagnostic::error(
                    span,
                    "literal value patterns are only allowed in `match`/`is` patterns; a destructuring binding must always match".to_string(),
                ));
            }
        }
    }

    /// ADR-014: find the forward-declared overload slot of `name` that this val (with parameter
    /// types `params`) defines. Matches the first STILL-UNBOUND candidate whose parameters are
    /// type-compatible (treating un-annotated `TypeVar` params as wildcards). The unbound gate
    /// resolves order among equally-matching candidates: the Nth source definition binds the Nth
    /// forward-declared slot. Tolerant `types_compatible` matching absorbs named-vs-structural
    /// differences between the pre-scan's and the body check's type resolution.
    fn match_overload_slot(&self, name: &str, params: &[Type]) -> Option<usize> {
        for (slot, ty) in self.env.overload_candidates(name) {
            if !self.forward_declared.contains(&slot) {
                continue;
            }
            if let Type::Function { params: cps, .. } = &ty {
                if cps.len() == params.len()
                    && cps.iter().zip(params.iter()).all(|(a, b)| {
                        matches!(a, Type::TypeVar(_))
                            || matches!(b, Type::TypeVar(_))
                            || (self.types_compatible(a, b) && self.types_compatible(b, a))
                    })
                {
                    return Some(slot);
                }
            }
        }
        None
    }

    /// What is left of `object` without the `named` fields, and whether that holds a function; a
    /// union leaves the union of what its members leave. `None`: not a record or map throughout.
    fn rest_of(&self, object: &Type, named: &[(String, usize, Type)]) -> Option<(Type, bool)> {
        let holds_function = |t: &Type| !self.types_compatible(t, &Type::TypeVar(u32::MAX));
        let declared = crate::compat::record_bound_of(object);
        let object = declared.as_ref().unwrap_or(object);
        let body = self.resolve_named_body(object);
        match body.as_ref().unwrap_or(object) {
            Type::Object { fields, .. } => {
                let left: IndexMap<String, Type> = fields
                    .iter()
                    .filter(|(k, _)| !named.iter().any(|(n, ..)| n == *k))
                    .map(|(k, t)| (k.clone(), t.clone()))
                    .collect();
                let holds = left.values().any(holds_function);
                Some((Type::Object { fields: left.into(), sealed: false, name: None }, holds))
            }
            map @ Type::Map { value, .. } => Some((map.clone(), holds_function(value))),
            Type::Union(members) => {
                let rests = members
                    .iter()
                    .map(|m| self.rest_of(m, named))
                    .collect::<Option<Vec<_>>>()?;
                let holds = rests.iter().any(|(_, holds)| *holds);
                Some((Type::flatten_union(rests.into_iter().map(|(t, _)| t).collect()), holds))
            }
            _ => None,
        }
    }

    /// The slot an object destructure fills with the fields it does not name, and the statement that
    /// then binds `name`. The rest of a record or map is an `AnyVal`, except where what is left holds
    /// functions, which no `AnyVal` can: there it keeps the type of those fields.
    pub(crate) fn define_object_rest(
        &mut self,
        name: &str,
        object: &Type,
        named: &[(String, usize, Type)],
        span: Span,
    ) -> (usize, Option<TypedStmt>) {
        let any = Type::TypeVar(u32::MAX);
        let precise = self
            .rest_of(object, named)
            .filter(|(_, holds_function)| *holds_function)
            .map(|(rest, _)| rest);
        let Some(ty) = precise else {
            return (self.env.define(name.to_string(), any, false), None);
        };
        let raw = self.env.define("__destr_rest".to_string(), any.clone(), false);
        let slot = self.env.define_at(name.to_string(), ty.clone(), false, Some(span));
        let value = TypedExpr::Coerce {
            expr: Box::new(TypedExpr::LocalGet { slot: raw, ty: any.clone(), span }),
            from: any,
            to: ty.clone(),
            span,
        };
        let bind = TypedStmt::Val { slot, name: Some(name.to_string()), value, ty, annotated: false, span };
        (raw, Some(bind))
    }

    pub(crate) fn bind_pattern(
        &mut self,
        pattern: &Pattern,
        ty: &Type,
        mutable: bool,
    ) -> Result<usize, Diagnostic> {
        let declared_ty;
        let ty = if matches!(pattern, Pattern::Ident(..)) {
            ty
        } else {
            declared_ty = crate::compat::declared_object_type(ty);
            &declared_ty
        };
        if let Pattern::Object(_, _, span) | Pattern::Array(_, _, span) = pattern {
            self.require_destructurable(pattern, ty, *span)?;
        }
        match pattern {
            Pattern::Ident(name, span) => {
                // ADR-014: when `name` is a function overload set, this val re-binds its OWN
                // forward-declared slot — matched by parameter types, not the primary's slot —
                // so each overload keeps its distinct slot (hence FuncId/symbol).
                if self.env.is_overloaded(name) {
                    if let Type::Function { params, .. } = ty {
                        if let Some(slot) = self.match_overload_slot(name, params) {
                            self.env.update_overload_type(slot, ty.clone());
                            self.forward_declared.remove(&slot);
                            return Ok(slot);
                        }
                    }
                }
                // If this name was forward-declared (pre-scan for mutual recursion),
                // reuse the existing slot and update its type.
                if let Some(existing) = self.env.lookup(name) {
                    if self.forward_declared.contains(&existing.slot) {
                        let slot = existing.slot;
                        // When the forward-declared return type was a fresh TypeVar (minted by
                        // forward_declare_functions_in because no annotation was present), and the
                        // now-checked body gives a concrete return, solve that TypeVar so the
                        // zonking pass can replace every call-site result_type that still carries
                        // it. Without this, a call to a forward-declared void/Null-returning
                        // function that appears textually BEFORE the function definition emits
                        // Instruction::Call { ret_ty: TypeVar(N) } into the IR, TypeVar(N) never
                        // reaches solved_type_vars, zonking leaves it unresolved, and codegen
                        // treats the call as returning a non-void value — unwrap_basic() panics.
                        if let (
                            Type::Function { ret: old_ret, .. },
                            Type::Function { ret: new_ret, .. },
                        ) = (&existing.ty, ty)
                        {
                            if let Type::TypeVar(id) = old_ret.as_ref() {
                                let id = *id;
                                if id < 9000
                                    && !self.protected_type_vars.contains(&id)
                                    && !occurs_in(id, new_ret, &self.solved_type_vars)
                                {
                                    self.record_solved(id, (**new_ret).clone());
                                }
                            }
                        }
                        self.env.update_type(name, ty.clone());
                        self.forward_declared.remove(&slot);
                        return Ok(slot);
                    }
                }
                self.check_shadowing(name, *span);
                Ok(self.env.define_at(name.clone(), ty.clone(), mutable, Some(*span)))
            }
            Pattern::Wildcard(_) => Ok(self.env.define("_".to_string(), ty.clone(), false)),
            Pattern::Object(fields, rest, span) => {
                self.reject_object_pattern_on_int_map(ty, !fields.is_empty(), *span)?;
            for f in fields.iter() {
                    if let Some(vp) = &f.value_pattern {
                        self.diagnostics.push(Diagnostic::error(
                            vp.span(),
                            "literal value patterns are only allowed in `match`/`is` patterns; a destructuring binding must always match".to_string(),
                        ));
                    }
                }
                for field in fields {
                    let key = field
                        .key
                        .clone()
                        .or_else(|| match &field.pattern {
                            Pattern::Ident(name, _) => Some(name.clone()),
                            _ => None,
                        })
                        .unwrap_or_default();

                    let field_ty = if let Type::Object { fields: ref obj_fields, .. } = ty {
                        obj_fields.get(&key).cloned().unwrap_or(Type::Null)
                    } else if let Some(t) = self.string_map_field_ty(ty) {
                        t
                    } else if ty.is_any_val() {
                        crate::resolve::any_val_type()
                    } else {
                        return Err(Diagnostic::error(
                            *span,
                            format!("Cannot destructure non-object type {}", ty),
                        ));
                    };
                    let field_ty = self.unroll_named_nullable_record(field_ty);

                    self.bind_pattern(&field.pattern, &field_ty, mutable)?;
                }
                if let Some(rest_name) = rest {
                    self.check_shadowing(rest_name, *span);
                    // rest collects remaining fields as an AnyVal object
                    self.env.define(rest_name.clone(), crate::resolve::any_val_type(), mutable);
                }
                Ok(self.env.next_slot() - 1)
            }
            Pattern::Array(elements, rest, span) => {
                self.reject_refutable_elements(elements);
                for (i, elem) in elements.iter().enumerate() {
                    let elem_ty = if let Type::Array(ref inner) = ty {
                        *inner.clone()
                    } else if let Type::FixedArray(ref types) = ty {
                        types.get(i).cloned().unwrap_or(Type::Never)
                    } else if ty.is_any_val() {
                        // Dynamic JSON value — treat element type as AnyVal
                        crate::resolve::any_val_type()
                    } else {
                        return Err(Diagnostic::error(
                            *span,
                            format!("Cannot destructure non-array type {}", ty),
                        ));
                    };
                    // PERFORMANCE.md § Nullable records: a recursive record's `Named | Null` (#563) or bare `Named` (#569) element is unrolled
                    // one level, as `xs[0]` is.
                    let elem_ty = self.unroll_named_record_elem(self.unroll_named_nullable_record(elem_ty));
                    self.bind_pattern(elem, &elem_ty, mutable)?;
                }
                if let Some(rest_name) = rest {
                    self.check_shadowing(rest_name, *span);
                    let rest_ty = if let Type::Array(inner) = ty {
                        Type::Array(inner.clone())
                    } else {
                        Type::Array(Box::new(crate::resolve::any_val_type()))
                    };
                    self.env.define(rest_name.clone(), rest_ty, mutable);
                }
                Ok(self.env.next_slot() - 1)
            }
            _ => Ok(0),
        }
    }

    /// Collect TypeVar substitutions from a (pattern, actual) pair and save them
    /// to the global solved_type_vars map so the zonking pass can apply them later.
    pub(crate) fn collect_and_save_subs(&mut self, pattern: &Type, actual: &Type, local: &mut std::collections::HashMap<u32, Type>) {
        collect_type_subs(pattern, actual, local);
        let mut subs: Vec<_> = local.iter().collect();
        subs.sort_unstable_by_key(|(id, _)| **id);
        for (id, ty) in subs {
            // Intrinsic TypeVars (≥ 9000) are generic slots — don't solve them globally.
            // Protected TypeVars come from imported module signatures — never solve them either.
            // The occurs check is re-run against the GLOBAL map: `local` was checked against
            // itself, but a binding that is acyclic there can still close a cycle once merged
            // with solutions collected earlier in the module (`a := b` globally, `b := a` locally).
            if *id < 9000
                && !self.protected_type_vars.contains(id)
                && !occurs_in(*id, ty, &self.solved_type_vars)
                && !self.is_own_dynamic_argument(*id, ty)
            {
                self.record_solved(*id, ty.clone());
            }
        }
    }

    /// Like `collect_and_save_subs`, but does NOT clobber an existing local binding for a TypeVar
    /// when the freshly-collected candidate is `arg_compatible` (assignable) to the established
    /// binding. This makes the FIRST canonical binding win across multiple arguments that share one
    /// TypeVar: e.g. `push(out: Field[], { … }: {tag:UInt8,…})` binds `T = Field` from the container
    /// arg, and the structurally-narrower item (whose `UInt8` fields WIDEN into `Field`'s `Int32`
    /// fields) must not overwrite it to the narrower object type — which would then reject the
    /// container arg as "expected {tag:UInt8,…}[]".
    ///
    /// TYPE-SOUNDNESS GUARD (record field omission): the established binding is ALSO kept when the
    /// fresh candidate is a record that OMITS a required (non-nullable) field the established record
    /// binding has — clobbering to it would widen `T` to a structurally DEFICIENT object. This is the
    /// omission hole: `push(toks, {kind})` where `toks: Token[]` binds `T = Token = {kind:String,
    /// text:String}`, and the omitting item `{kind}` is NOT `arg_compatible` with `Token` (missing
    /// `text`). Last-wins-clobber would silently rebind `T` to `{kind}`, after which the arg-compat
    /// gate (`call.rs`) compares `{kind}` vs `{kind}` and trivially passes — letting a value missing a
    /// required field flow into `Token[]` and segfault on read of the missing (NULL) field. Keeping
    /// the canonical `T = Token` lets the arg-compat gate reject the omitting item with a clear
    /// diagnostic ("expected { kind: String, text: String }").
    ///
    /// The guard is TIGHT — it fires ONLY for the record-omission shape — so the legitimate
    /// last-wins-clobber cases are untouched: a narrower NUMERIC item widening into `T` (e.g.
    /// `push(uint8Buf, int32Val)`, where the runtime coerces the Int32 down to a byte) still
    /// clobbers `T` to the wider numeric type, and unrelated-type conflicts still last-wins.
    pub(crate) fn collect_and_save_subs_no_clobber(&mut self, pattern: &Type, actual: &Type, local: &mut std::collections::HashMap<u32, Type>) {
        let mut fresh = std::collections::HashMap::new();
        collect_type_subs(pattern, actual, &mut fresh);
        for (id, ty) in fresh {
            match local.get(&id) {
                // Keep the established binding when the new candidate is assignable to it
                // (the narrower-item-widens-into-T case, e.g. UInt8 fields into an Int32 record)
                // or omits a required field of it (the soundness guard above). The rule is shared
                // with lin-ir's `merge_arg_subs` (compat::keep_established_binding).
                Some(existing) if crate::compat::keep_established_binding(existing, &ty, Some(&self.env), self.lenient_json) => {}
                _ => {
                    local.insert(id, ty.clone());
                    if id < 9000
                        && !self.protected_type_vars.contains(&id)
                        && !occurs_in(id, &ty, &self.solved_type_vars)
                    {
                        self.record_solved(id, ty);
                    }
                }
            }
        }
    }
}

impl Checker {
    /// For a string-keyed map scrutinee `{ String: V }` or `{ String: V } | Null` (aliases peeled via
    /// `resolve_named_body`), returns `(peeled, V)` where `peeled` is the alias-free scrutinee type
    /// (the Map, or `Map | Null`). Object patterns over such a scrutinee read entries by key (#82).
    pub(crate) fn string_map_peeled(&self, ty: &Type) -> Option<(Type, Type)> {
        let resolved = self.resolve_named_body(ty)?;
        let (map, nullable) = match &resolved {
            Type::Union(vs) => {
                let non_null: Vec<&Type> = vs.iter().filter(|v| **v != Type::Null).collect();
                if non_null.len() != 1 || non_null.len() == vs.len() {
                    return None;
                }
                (self.resolve_named_body(non_null[0])?, true)
            }
            other => (other.clone(), false),
        };
        match map {
            Type::Map { key, value, name } if !key.is_integer() => {
                let v = (*value).clone();
                let m = Type::Map { key, value, name };
                let peeled = if nullable { Type::flatten_union(vec![m, Type::Null]) } else { m };
                Some((peeled, v))
            }
            _ => None,
        }
    }

    pub(crate) fn string_map_value_ty(&self, ty: &Type) -> Option<Type> {
        self.string_map_peeled(ty).map(|(_, v)| v)
    }

    /// Type of a destructured `{ "k": x }` field over a string map: `V | Null` (key may be absent).
    pub(crate) fn string_map_field_ty(&self, ty: &Type) -> Option<Type> {
        self.string_map_value_ty(ty).map(|v| Type::flatten_union(vec![v, Type::Null]))
    }

    /// An object pattern that names fields can never match an integer-keyed map `{ Int: V }` (its
    /// keys are not strings), and would otherwise bind untyped Nulls. Reject it (issue #32). Aliases
    /// are peeled via `resolve_named_body` (chains), and `| Null` is ignored: the pattern is rejected
    /// only when EVERY non-Null variant of the scrutinee type is an int-keyed map, so a union that also
    /// has a record/AnyVal variant (which the pattern may legitimately target) is left alone. A
    /// rest-only pattern (`{ ...r }`) names no keys and is not rejected here.
    pub(crate) fn reject_object_pattern_on_int_map(&self, ty: &Type, names_fields: bool, span: lin_common::Span) -> Result<(), Diagnostic> {
        if !names_fields {
            return Ok(());
        }
        let variants: Vec<Type> = match self.resolve_named_body(ty) {
            Some(Type::Union(vs)) => vs,
            Some(other) => vec![other],
            None => return Ok(()),
        };
        let mut saw_map = false;
        for v in &variants {
            match self.resolve_named_body(v) {
                Some(Type::Null) => {}
                Some(Type::Map { key, .. }) if key.is_integer() => saw_map = true,
                _ => return Ok(()),
            }
        }
        if saw_map {
            return Err(Diagnostic::error(
                span,
                format!(
                    "cannot destructure an integer-keyed map `{}` with an object pattern: its keys are not strings (use `m[k]` to read an entry)",
                    ty
                ),
            ));
        }
        Ok(())
    }
}

/// Can a literal value of this kind ever equal a value of type `field`? Conservative: unknown
/// or dynamic field types (AnyVal, type variables, named/opaque types) answer `true`.
fn literal_can_match(lit: &TypedExpr, field: &Type) -> bool {
    match field {
        Type::Union(ms) => return ms.iter().any(|m| literal_can_match(lit, m)),
        Type::TypeVar(_) | Type::Named(_) | Type::Opaque(..) | Type::Never => return true,
        _ => {}
    }
    let is_num = matches!(
        field,
        Type::Int8
            | Type::Int16
            | Type::Int32
            | Type::Int64
            | Type::UInt8
            | Type::UInt16
            | Type::UInt32
            | Type::UInt64
            | Type::Float32
            | Type::Float64
    );
    match lit {
        TypedExpr::NullLit(_) => matches!(field, Type::Null),
        TypedExpr::BoolLit(..) => matches!(field, Type::Bool),
        TypedExpr::StringLit(s, ..) => match field {
            Type::Str => true,
            Type::StrLit(v) => v == s,
            _ => false,
        },
        TypedExpr::IntLit(..) | TypedExpr::FloatLit(..) => is_num || matches!(field, Type::IntLit(_)),
        _ => true,
    }
}

impl Checker {
    /// Warn when an object-pattern literal constraint can never equal the field's type (#84).
    fn warn_dead_literal_field(&mut self, key: &str, field_ty: &Type, lit: &TypedExpr) {
        let is_lit = matches!(
            lit,
            TypedExpr::NullLit(_)
                | TypedExpr::BoolLit(..)
                | TypedExpr::StringLit(..)
                | TypedExpr::IntLit(..)
                | TypedExpr::FloatLit(..)
        );
        if !is_lit || literal_can_match(lit, field_ty) {
            return;
        }
        let required = match lit {
            TypedExpr::NullLit(_) => "null".to_string(),
            TypedExpr::BoolLit(b, _) => b.to_string(),
            TypedExpr::StringLit(s, ..) => format!("\"{}\"", s),
            _ => lit.ty().to_string(),
        };
        self.diagnostics.push(lin_common::Diagnostic::warning(
            lit.span(),
            format!(
                "this pattern can never match: field `{}` is `{}`, but the pattern requires `{}`",
                key, field_ty, required
            ),
        ));
    }
}

impl TypedPattern {
    /// The test `is T` makes for the type `T`: the tag alone, or a walk of the value against `T`.
    ///
    /// `is <Name>` resolving to a non-empty object type (ADR-029) validates field types recursively
    /// (`{ "name": 1, "age": "x" }` is not a `Person`), as `is <MapAlias>` validates every value (#148)
    /// unless the value type is `AnyVal`; an integer-keyed map always validates its keys (#257). A union
    /// with a record, map or checkable list member walks too: a bare tag check matches any record.
    /// An empty object type keeps the tag check.
    pub fn type_test(ty: Type, span: Span, env: &TypeEnv) -> TypedPattern {
        let needs_deep = match &ty {
            Type::Object { ref fields, .. } => !fields.is_empty(),
            // `is <MapAlias>` over `{ String: T }` (#148): validate every value against
            // `T` like `is <Record>` validates its fields. An `AnyVal` value type has
            // nothing to check, so it keeps the cheap structural test (O(1)).
            Type::Map { ref key, ref value, .. } => {
                // An integer-keyed map ALWAYS needs the deep check (#257): the key kind
                // / allowed key set must be validated even when the values are AnyVal.
                key.is_integer() || !matches!(**value, Type::TypeVar(_))
            }
            // `is <UnionAlias>` where the alias resolves to a union whose members include
            // at least one non-empty record: a bare tag check matches ANY record for ANY
            // record member, so `square is (Circle | Int32)` returns true. Route through
            // `MatchesSchema` (the structural deep-check) whenever any union member is a
            // non-empty object — `DescEncoder` encodes `KIND_UNION` correctly for the
            // runtime validator, so the existing path handles scalar members too.
            Type::Union(ref members) => members.iter().any(|m| {
                matches!(m, Type::Object { fields, .. } if !fields.is_empty())
                    || matches!(m, Type::Map { key, value, .. }
                        if key.is_integer() || !matches!(**value, Type::TypeVar(_)))
                    || is_checkable_list(m)
            }),
            Type::Array(_) | Type::FixedArray(_) => is_checkable_list(&ty),
            _ => false,
        };
        if !needs_deep {
            return TypedPattern::TypeCheck(ty, span);
        }
        let mut named_defs = Vec::new();
        crate::checker::call::collect_named_defs(env, &ty, &mut std::collections::HashSet::new(), &mut named_defs);
        TypedPattern::TypeCheckDeep(ty, named_defs, span)
    }
}

/// An array or tuple type whose elements `is` can test at run time (§11.1). `AnyVal[]` has
/// nothing to check.
fn is_checkable_list(ty: &Type) -> bool {
    fn is_data(ty: &Type) -> bool {
        match ty {
            Type::Union(members) => members.iter().all(is_data),
            Type::Array(elem) => matches!(**elem, Type::TypeVar(u32::MAX)) || is_data(elem),
            Type::FixedArray(elems) => elems.iter().all(is_data),
            Type::Object { .. } | Type::Map { .. } | Type::Named(_) => true,
            Type::Null | Type::Bool | Type::Str | Type::StrLit(_) | Type::IntLit(_) => true,
            other => other.is_numeric(),
        }
    }
    match ty {
        Type::Array(elem) => is_data(elem),
        Type::FixedArray(elems) => elems.iter().all(|e| matches!(e, Type::TypeVar(u32::MAX)) || is_data(e)),
        _ => false,
    }
}
