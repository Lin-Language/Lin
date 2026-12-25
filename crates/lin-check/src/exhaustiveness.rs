/// Exhaustiveness checking for `match` expressions.
///
/// Implements the core of Maranget's (2008) matrix-decomposition approach for
/// Lin's concrete match patterns:
///
/// - `is Type`  — tag check against a closed union
/// - `is Null`  — null check
/// - `else`     — wildcard / catch-all
/// - Literal    — equality check (always partial unless combined with else)
/// - `has { }` patterns — structural checks (always partial unless combined with else)
///
/// For a `match` on a `Union(variants)`:
///   - The match is exhaustive if every variant type appears in at least one `Is(TypeCheck)` arm,
///     OR if an `else` arm is present.
///   - If the match is non-exhaustive, we report a counterexample: one of the uncovered variants.
///
/// For a `match` on a non-union type with no `else` arm:
///   - If ALL arms are `Is` / `has` / literal patterns (i.e. there is no catch-all),
///     we emit a warning. We cannot prove completeness without an `else`.
use lin_common::{Diagnostic, Span};
use crate::typed_ir::{TypedMatchArm, TypedMatchPattern, TypedPattern};
use crate::types::Type;

/// Check the arms of a `match` expression for exhaustiveness.
///
/// Returns a list of `Diagnostic`s (errors for missing mandatory coverage on closed unions,
/// warnings for potentially-partial matches on open types).
pub fn check_exhaustiveness(
    scrutinee_ty: &Type,
    arms: &[TypedMatchArm],
    span: Span,
) -> Vec<Diagnostic> {
    // A guarded arm (`... when cond`) may not be selected even when its pattern matches, so it
    // never contributes to coverage: a guarded `else` is not a catch-all and a guarded `is X`
    // does not cover X. Coverage is computed over the guard-free arms only.
    let all: Vec<&TypedMatchArm> = arms.iter().collect();
    let unguarded: Vec<&TypedMatchArm> = arms.iter().filter(|a| a.guard.is_none()).collect();
    let has_plain_else = unguarded.iter().any(|a| matches!(a.pattern, TypedMatchPattern::Else));
    if has_plain_else {
        return Vec::new();
    }
    let mut diags = check_unguarded(scrutinee_ty, &unguarded, &all, span);

    // Rule: if the only catch-all is a guarded `else`, the match must be provably covered by its
    // guard-free arms (a closed type, fully covered); otherwise it is an error.
    let guarded_else = arms
        .iter()
        .any(|a| a.guard.is_some() && matches!(a.pattern, TypedMatchPattern::Else));
    if guarded_else {
        let hint = "the `else when ...` arm has a guard, so it is not a catch-all; add a final `else =>`";
        let closed = matches!(scrutinee_ty, Type::Union(_) | Type::Bool | Type::StrLit(_) | Type::IntLit(_));
        if !(closed && diags.is_empty()) {
            if diags.iter().any(|d| matches!(d.severity, lin_common::Severity::Error)) {
                for d in diags.iter_mut() {
                    d.help = Some(match d.help.take() {
                        Some(h) => format!("{h} Note: {hint}."),
                        None => hint.to_string(),
                    });
                }
            } else {
                diags = vec![Diagnostic::error(span, "match is not exhaustive").with_help(hint)];
            }
        }
    }
    diags
}

/// Coverage check over the guard-free arms. `all` includes guarded arms and is only used to decide
/// whether an open-type match with no catch-all deserves the "may be non-exhaustive" warning.
fn check_unguarded(
    scrutinee_ty: &Type,
    arms: &[&TypedMatchArm],
    all: &[&TypedMatchArm],
    span: Span,
) -> Vec<Diagnostic> {
    match scrutinee_ty {
        Type::Union(variants) => check_union_exhaustiveness(scrutinee_ty, variants, arms, span),
        Type::Bool => check_bool_exhaustiveness(arms, span),
        // A literal type on its own is a one-variant union.
        Type::StrLit(_) | Type::IntLit(_) => check_union_exhaustiveness(scrutinee_ty, &[scrutinee_ty.clone()], arms, span),
        _ => {
            // For non-union types, only warn if there are pattern arms that could miss.
            // We cannot prove completeness without an else arm or full type coverage.
            let all_patterns_are_is = all.iter().all(|a| {
                matches!(a.pattern,
                    TypedMatchPattern::Is(_) |
                    TypedMatchPattern::Has(_)
                )
            });
            if all_patterns_are_is && !all.is_empty() {
                vec![Diagnostic::warning(
                    span,
                    "match may be non-exhaustive: no `else` arm. Add `else => ...` to handle unmatched cases.",
                )]
            } else {
                Vec::new()
            }
        }
    }
}

/// Check that every variant in the union is covered by an `Is(TypeCheck)` arm.
fn check_union_exhaustiveness(
    scrutinee_ty: &Type,
    variants: &[Type],
    arms: &[&TypedMatchArm],
    span: Span,
) -> Vec<Diagnostic> {
    // Collect all types that are explicitly covered by `is T` arms.
    let covered: Vec<&Type> = arms.iter().filter_map(|a| {
        // `TypeCheckDeep` (ADR-029, `is <ObjectType>`) covers its variant exactly like `TypeCheck`.
        match &a.pattern {
            TypedMatchPattern::Is(TypedPattern::TypeCheck(ty, _)) => Some(ty),
            TypedMatchPattern::Is(TypedPattern::TypeCheckDeep(ty, _, _)) => Some(ty),
            _ => None,
        }
    }).collect();
    // An `is <UnionAlias>` arm tests the whole union at runtime, so it covers every member of that
    // union: flatten union-typed arms into their members (#175).
    let covered: Vec<&Type> = {
        fn flat<'a>(t: &'a Type, out: &mut Vec<&'a Type>) {
            match t {
                Type::Union(ms) => ms.iter().for_each(|m| flat(m, out)),
                _ => out.push(t),
            }
        }
        let mut out = Vec::new();
        covered.into_iter().for_each(|t| flat(t, &mut out));
        out
    };

    // `is Error` desugars to a value-constrained object pattern `{ "type": "error", .. }`
    // (ADR-004), so it is NOT a `TypeCheck` arm. Recognise it here so it counts as covering the
    // `Error` object variant of a `T | Error` union; otherwise a `match | is T | is Error`
    // would be reported non-exhaustive.
    let covers_error = arms.iter().any(|a| {
        matches!(&a.pattern, TypedMatchPattern::Is(p) if is_error_pattern(p))
    });

    // A *discriminated* union (`type Ast = Num | BinOp`, each variant a record sharing a `"kind"`
    // field whose value is a distinct `StrLit`) is the sum-type shape (design §1.1, §2). Its
    // variants' recursive fields survive resolution at DIFFERENT expansion depths on the two sides
    // of the coverage comparison — the pattern-resolved `is BinOp` expands `left`/`right` one level
    // (`Union([Num, BinOp{Named("Ast")}])`) while the scrutinee's variant keeps them as
    // `Named("Ast")` — so structural `==` (`types_overlap`) spuriously misses them and the match is
    // wrongly reported non-exhaustive. When the union has such a discriminant key, match an `is V`
    // arm to the variant by its discriminant VALUE instead, which is depth-insensitive and the
    // sound identity for a tagged sum. Only used when every variant carries a DISTINCT StrLit at a
    // shared key (`union_discriminant_key`); otherwise we keep the conservative structural check.
    // A `Null` member (`Expr | Null`, PERFORMANCE.md § Nullable sums) carries no discriminant and is covered by `is Null`
    // structurally, so it does not disqualify the key of the record members.
    let non_null: Vec<Type> = variants.iter().filter(|v| !matches!(v, Type::Null)).cloned().collect();
    let discriminant_key = union_discriminant_key(&non_null);

    // Literal / arity coverage collected across the arms (Boolean, tuples).
    let covers_true = arms.iter().any(|a| is_bool_lit_arm(a, true));
    let covers_false = arms.iter().any(|a| is_bool_lit_arm(a, false));

    // Find union members not covered by any arm.
    let missing: Vec<&Type> = variants.iter().filter(|v| {
        if covers_error && is_error_variant(v) {
            return false;
        }
        if matches!(v, Type::StrLit(_) | Type::IntLit(_)) {
            return !arms.iter().any(|a| is_literal_arm(a, v)) && !covered.iter().any(|c| type_covers_literal(c, v));
        }
        // `is true` + `is false` together cover the `Boolean` member.
        if matches!(v, Type::Bool) && covers_true && covers_false {
            return false;
        }
        // Fixed-arity arrays (tuples): an irrefutable array pattern of matching arity covers it.
        if let Type::FixedArray(ts) = v {
            if arms.iter().any(|a| tuple_arm_covers(&a.pattern, ts.len())) {
                return false;
            }
        }
        // Discriminant-literal object patterns (`is`/`has { "type": "a", .. }`) cover their variant.
        if let Some(ref key) = discriminant_key {
            if let Some(v_disc) = variant_discriminant(v, key) {
                if arms.iter().any(|a| object_arm_covers(&a.pattern, key, &v_disc, v)) {
                    return false;
                }
            }
        }
        if let Some(ref key) = discriminant_key {
            // Discriminant-keyed coverage: covered iff some `is V` arm's resolved type carries the
            // SAME StrLit at the discriminant key. `variant_discriminant` returns None for a
            // covered type that is NOT a single-StrLit record at that key (e.g. an `is Ast`
            // supertype arm, or an `is String`) → such an arm does not count as covering this
            // variant, so a partial/supertype cover still (correctly) requires `else`.
            if let Some(v_disc) = variant_discriminant(v, key) {
                return !arms.iter().any(|a| type_arm_covers(&a.pattern, key, &v_disc, v));
            }
        }
        // Structural `is { "k": T, .. }` arms (no literal discriminant) cover a record variant
        // every value of which satisfies the pattern (#274).
        if matches!(v, Type::Object { .. })
            && arms.iter().any(|a| structural_arm_covers(&a.pattern, v))
        {
            return false;
        }
        !covered.iter().any(|c| types_overlap(c, v)) && !arms.iter().any(|a| equal_record_arm_covers(&a.pattern, v))
    }).collect();

    if missing.is_empty() {
        return Vec::new();
    }

    // Build a witness string: the first uncovered variant.
    let witness = missing.iter()
        .map(|t| format!("{}", t))
        .collect::<Vec<_>>()
        .join(" | ");

    let msg = format!(
        "non-exhaustive match: the following types are not covered: {}. Add an `is {}` arm or an `else` arm.",
        witness, missing[0]
    );
    let help = format!("Add `is {} => ...` or a catch-all `else => ...` arm.", missing[0]);
    // Spec §12.6: structural (`has`) coverage only warns. But a missing member that no `has` arm
    // could possibly match (a primitive, or a discriminated variant no arm names) is a hard error,
    // since the match would certainly fall through at runtime.
    let soft = missing.iter().all(|v| has_arm_may_cover(arms, v, discriminant_key.as_deref()));
    let d = if soft { Diagnostic::warning(span, msg) } else { Diagnostic::error(span, msg) };
    vec![d.with_help(help)]
}

/// True if some `has` arm could structurally match variant `v` (so a gap is only a warning).
fn has_arm_may_cover(arms: &[&TypedMatchArm], v: &Type, key: Option<&str>) -> bool {
    if !matches!(v, Type::Object { .. }) {
        return false;
    }
    let v_disc = key.and_then(|k| variant_discriminant(v, k).map(|d| (k, d)));
    arms.iter().any(|a| match &a.pattern {
        TypedMatchPattern::Has(TypedPattern::Object { fields, .. }) => match &v_disc {
            Some((k, d)) => fields.iter().any(|f| {
                f.key == *k
                    && matches!(f.value_pattern.as_deref(),
                        Some(crate::typed_ir::TypedExpr::StringLit(s, _, _)) if s == d)
            }),
            None => true,
        },
        _ => false,
    })
}

/// An `is "on"` / `is 3` arm for the literal type `lit`.
fn is_literal_arm(a: &TypedMatchArm, lit: &Type) -> bool {
    let TypedMatchPattern::Is(TypedPattern::Literal(e)) = &a.pattern else { return false };
    match (e.as_ref(), lit) {
        (crate::typed_ir::TypedExpr::StringLit(s, _, _), Type::StrLit(l)) => s == l,
        (crate::typed_ir::TypedExpr::IntLit(n, _, _), Type::IntLit(l)) => n == l,
        _ => false,
    }
}

/// Whether an `is c` arm takes every value of the literal type `lit`. A literal is held at its
/// storage type, so only that integer type does.
fn type_covers_literal(c: &Type, lit: &Type) -> bool {
    c == lit
        || matches!((c, lit), (Type::Str, Type::StrLit(_)))
        || lit.int_lit_storage().is_some_and(|storage| *c == storage)
}

fn is_bool_lit_arm(a: &TypedMatchArm, want: bool) -> bool {
    if let TypedMatchPattern::Is(TypedPattern::Literal(lit)) = &a.pattern {
        matches!(lit.as_ref(), crate::typed_ir::TypedExpr::BoolLit(b, _) if *b == want)
    } else {
        false
    }
}

/// An `is V` arm covers a record member it has the same type as. A recursive type is spelled at
/// different depths in a pattern and in a scrutinee, so the two are compared unfolding names.
fn equal_record_arm_covers(p: &TypedMatchPattern, member: &Type) -> bool {
    let (tested, named_defs): (&Type, &[(String, Type)]) = match p {
        TypedMatchPattern::Is(TypedPattern::TypeCheck(ty, _)) => (ty, &[]),
        TypedMatchPattern::Is(TypedPattern::TypeCheckDeep(ty, named_defs, _)) => (ty, named_defs),
        _ => return false,
    };
    let tested = match tested {
        Type::Union(members) => members.as_slice(),
        single => std::slice::from_ref(single),
    };
    matches!(member, Type::Object { .. }) && tested.iter().any(|t| same_type(t, member, named_defs))
}

/// Whether `a` and `b` are one type however far each has had its names unfolded.
pub(crate) fn same_type(a: &Type, b: &Type, named_defs: &[(String, Type)]) -> bool {
    let equal = |x: &Type, y: &Type| Coverage { named_defs, unsure: false, exact: true, assumed: Vec::new() }.covers(x, y);
    equal(a, b) && equal(b, a)
}

/// An `is V` arm covers the variant `variant` when `V` carries its discriminant and takes
/// everything else the variant may hold.
fn type_arm_covers(p: &TypedMatchPattern, key: &str, disc: &str, variant: &Type) -> bool {
    let (tested, named_defs): (&Type, &[(String, Type)]) = match p {
        TypedMatchPattern::Is(TypedPattern::TypeCheck(ty, _)) => (ty, &[]),
        TypedMatchPattern::Is(TypedPattern::TypeCheckDeep(ty, named_defs, _)) => (ty, named_defs),
        _ => return false,
    };
    let Type::Object { fields: held, .. } = variant else { return false };
    let members = match tested {
        Type::Union(members) => members.as_slice(),
        single => std::slice::from_ref(single),
    };
    members.iter().any(|member| match member {
        Type::Object { fields: wanted, .. } => {
            variant_discriminant(member, key).as_deref() == Some(disc)
                && takes_every_value(wanted, held, named_defs, true)
        }
        _ => false,
    })
}

/// Whether `is target` over a value of the tagged union `scrutinee` accepts everything the member
/// with the target's tag can hold.
pub fn member_takes_every_value(scrutinee: &Type, target: &Type, named_defs: &[(String, Type)]) -> bool {
    fn body<'a>(ty: &'a Type, named_defs: &'a [(String, Type)]) -> &'a Type {
        match ty {
            Type::Named(n) => named_defs.iter().find(|(name, _)| name == n).map_or(ty, |(_, b)| b),
            _ => ty,
        }
    }
    let (Type::Union(members), Type::Object { fields: wanted, .. }) = (body(scrutinee, named_defs), body(target, named_defs))
    else {
        return false;
    };
    wanted.iter().any(|(key, ty)| {
        if !matches!(ty, Type::StrLit(_)) {
            return false;
        }
        let mut tagged = members.iter().filter_map(|m| match body(m, named_defs) {
            Type::Object { fields, .. } if fields.get(key) == Some(ty) => Some(fields),
            _ => None,
        });
        matches!((tagged.next(), tagged.next()), (Some(held), None) if takes_every_value(wanted, held, named_defs, false))
    })
}

/// Whether every record with the fields `held` also passes a test for the record with the fields
/// `wanted`. `named_defs` holds the bodies of the aliases they mention; `unsure` is the answer for
/// a type that cannot be compared (an alias without a body, a type variable).
pub fn takes_every_value(
    wanted: &indexmap::IndexMap<String, Type>,
    held: &indexmap::IndexMap<String, Type>,
    named_defs: &[(String, Type)],
    unsure: bool,
) -> bool {
    Coverage { named_defs, unsure, exact: false, assumed: Vec::new() }.fields(wanted, held)
}

struct Coverage<'a> {
    named_defs: &'a [(String, Type)],
    unsure: bool,
    /// Whether only the same type will do: no narrower one, and no record with other fields.
    exact: bool,
    /// Pairs whose bodies are being compared, which a recursive type meets again.
    assumed: Vec<(Type, Type)>,
}

impl Coverage<'_> {
    fn fields(&mut self, wanted: &indexmap::IndexMap<String, Type>, held: &indexmap::IndexMap<String, Type>) -> bool {
        wanted.iter().all(|(key, want)| self.covers(want, held.get(key).unwrap_or(&Type::Null)))
    }

    fn body(&self, ty: &Type) -> Option<Type> {
        let mut ty = ty.clone();
        for _ in 0..64 {
            let Type::Named(name) = &ty else { return Some(ty) };
            let named = self.named_defs.iter().find(|(n, _)| n == name).map(|(_, body)| body.clone());
            ty = named.or_else(|| Type::alias_body(name).filter(|_| self.exact))?;
        }
        None
    }

    /// Whether every value of type `held` is a `want`.
    fn covers(&mut self, want: &Type, held: &Type) -> bool {
        if want == held || (!self.exact && want.is_any_val()) {
            return true;
        }
        if matches!(want, Type::Named(_)) || matches!(held, Type::Named(_)) {
            let pair = (want.clone(), held.clone());
            if self.assumed.contains(&pair) {
                return true;
            }
            let (Some(want), Some(held)) = (self.body(want), self.body(held)) else { return self.unsure };
            self.assumed.push(pair);
            return self.covers(&want, &held);
        }
        match (want, held) {
            (_, Type::Union(members)) => members.iter().all(|m| self.covers(want, m)),
            (Type::Union(members), _) => members.iter().any(|m| {
                let mark = self.assumed.len();
                let found = self.covers(m, held);
                if !found {
                    self.assumed.truncate(mark);
                }
                found
            }),
            (Type::TypeVar(_), _) | (_, Type::TypeVar(_)) => self.unsure,
            (Type::Str, Type::StrLit(_)) | (Type::Int32, Type::IntLit(_)) => !self.exact,
            (Type::Object { fields: want, .. }, Type::Object { fields: held, .. }) => {
                (!self.exact || (want.len() == held.len() && want.keys().all(|k| held.contains_key(k))))
                    && self.fields(want, held)
            }
            (Type::Array(want), Type::Array(held)) => self.covers(want, held),
            (Type::Map { key: wk, value: wv, .. }, Type::Map { key: hk, value: hv, .. }) => {
                wk == hk && self.covers(wv, hv)
            }
            (Type::FixedArray(want), Type::FixedArray(held)) => {
                want.len() == held.len() && want.iter().zip(held).all(|(w, h)| self.covers(w, h))
            }
            (
                Type::Function { params: wp, ret: wr, required: wq, .. },
                Type::Function { params: hp, ret: hr, required: hq, .. },
            ) if self.exact => {
                wq == hq
                    && wp.len() == hp.len()
                    && wp.iter().zip(hp).all(|(w, h)| self.covers(w, h) && self.covers(h, w))
                    && self.covers(wr, hr)
            }
            (Type::Iterator(want), Type::Iterator(held))
            | (Type::Stream(want), Type::Stream(held))
            | (Type::Shared(want), Type::Shared(held))
            | (Type::Promise(want), Type::Promise(held))
                if self.exact =>
            {
                self.covers(want, held)
            }
            _ => false,
        }
    }
}

/// An `is [a, b]` arm whose elements are all irrefutable covers every tuple of that arity
/// (or of at least that arity when it has a `...rest`).
fn tuple_arm_covers(p: &TypedMatchPattern, arity: usize) -> bool {
    if let TypedMatchPattern::Is(TypedPattern::Array { elements, rest, .. }) = p {
        let irrefutable = elements
            .iter()
            .all(|e| matches!(e, TypedPattern::Binding(..) | TypedPattern::Wildcard(_)));
        irrefutable && if rest.is_some() { arity >= elements.len() } else { arity == elements.len() }
    } else {
        false
    }
}

/// An object arm (`is`/`has`) pinning `key` to the string literal `disc`, with every other field
/// pattern irrefutable (plain binding), covers the variant whose discriminant is `disc`.
fn object_arm_covers(p: &TypedMatchPattern, key: &str, disc: &str, variant: &Type) -> bool {
    let (pat, is_form) = match p {
        TypedMatchPattern::Is(p) => (p, true),
        TypedMatchPattern::Has(p) => (p, false),
        TypedMatchPattern::Else => return false,
    };
    if let TypedPattern::Object { fields, .. } = pat {
        let mut pinned = false;
        for f in fields {
            if f.key == key {
                match f.value_pattern.as_deref() {
                    Some(crate::typed_ir::TypedExpr::StringLit(s, _, _)) if s == disc => pinned = true,
                    _ => return false,
                }
            } else if f.value_pattern.is_some() {
                return false;
            } else if let Some(test) = f.type_test.as_deref() {
                // Irrefutable only if every value the variant holds there passes the test.
                let Type::Object { fields: vf, .. } = variant else { return false };
                let passes = matches!(test, TypedPattern::TypeCheck(Type::Str, _))
                    && matches!(vf.get(&f.key), Some(Type::Str | Type::StrLit(_)));
                if !passes {
                    return false;
                }
            } else {
                // A plain binding is irrefutable only if the variant has the field, and it is not
                // nullable (an absent nullable key fails the runtime presence test).
                match variant {
                    Type::Object { fields: vf, .. } => match vf.get(&f.key) {
                        // `is` form: a variable sub-pattern on a nullable field is irrefutable —
                        // the lowering does not require the key present then (#235). `has`
                        // keeps the presence test, so it still needs a non-nullable field.
                        Some(t) if !type_admits_null(t) || (is_form && f.key_declared && type_admits_null(&f.ty)) => {}
                        _ => return false,
                    },
                    _ => return false,
                }
            }
        }
        pinned
    } else {
        false
    }
}

/// An `is { "k": T, "j": x, .. }` arm covers record variant `variant` when EVERY value of that
/// variant satisfies the pattern: each pattern field is declared by the variant, carries no
/// literal constraint, and is either a plain binding (irrefutable unless the field is nullable and
/// the variant does not declare it) or a type test whose type equals the variant's field type.
/// `has` arms are excluded (they stay soft, spec §12.6). Conservative: any doubt means "not covered".
fn structural_arm_covers(p: &TypedMatchPattern, variant: &Type) -> bool {
    let TypedMatchPattern::Is(TypedPattern::Object { fields, .. }) = p else { return false };
    let Type::Object { fields: vf, .. } = variant else { return false };
    if fields.iter().any(|f| {
        f.key == "type"
            && matches!(f.value_pattern.as_deref(),
                Some(crate::typed_ir::TypedExpr::StringLit(s, _, _)) if s == "error")
    }) {
        return false;
    }
    fields.iter().all(|f| {
        if f.value_pattern.is_some() {
            return false;
        }
        let Some(vt) = vf.get(&f.key) else { return false };
        match f.type_test.as_deref() {
            // A test whose type admits Null is not irrefutable: lowering still requires the key.
            Some(TypedPattern::TypeCheck(t, _)) | Some(TypedPattern::TypeCheckDeep(t, _, _)) => {
                t == vt && !type_admits_null(t) && !matches!(vt, Type::TypeVar(_))
            }
            Some(_) => false,
            // A binding on an `AnyVal`/TypeVar field is not irrefutable: the field may be absent.
            None => {
                !matches!(vt, Type::TypeVar(_))
                    && (!type_admits_null(vt) || (f.key_declared && type_admits_null(&f.ty)))
            }
        }
    })
}

/// Check that both `true` and `false` are covered in a Boolean match.
fn check_bool_exhaustiveness(arms: &[&TypedMatchArm], span: Span) -> Vec<Diagnostic> {
    let covers_true = arms.iter().any(|a| {
        if let TypedMatchPattern::Is(TypedPattern::Literal(lit)) = &a.pattern {
            matches!(lit.as_ref(), crate::typed_ir::TypedExpr::BoolLit(true, _))
        } else {
            false
        }
    });
    let covers_false = arms.iter().any(|a| {
        if let TypedMatchPattern::Is(TypedPattern::Literal(lit)) = &a.pattern {
            matches!(lit.as_ref(), crate::typed_ir::TypedExpr::BoolLit(false, _))
        } else {
            false
        }
    });

    match (covers_true, covers_false) {
        (true, true) => Vec::new(),
        (false, true) => vec![Diagnostic::error(span, "non-exhaustive Boolean match: `true` is not covered.")
            .with_help("Add `is true => ...` or an `else` arm.")],
        (true, false) => vec![Diagnostic::error(span, "non-exhaustive Boolean match: `false` is not covered.")
            .with_help("Add `is false => ...` or an `else` arm.")],
        (false, false) => vec![Diagnostic::warning(span, "match may be non-exhaustive: no `else` arm.")],
    }
}

/// If `variants` form a *discriminated* union — every variant is a record (`Type::Object`) and
/// there is a field key present on ALL of them whose value is a `StrLit`, with the StrLit values
/// PAIRWISE DISTINCT across variants — return that discriminant key. Otherwise `None`.
///
/// This is the StrLit-discriminant shape the sum-type design (§1.1) and the shipped
/// union-discrimination work key on. Distinctness is required so the discriminant uniquely
/// identifies the variant (it is the runtime switch key); a key shared with equal/overlapping
/// StrLit values, or absent on some variant, does not qualify and we fall back to structural
/// coverage. Conservative by construction: if no clean discriminant exists, returns `None` and
/// the caller uses the exact-structural check.
fn union_discriminant_key(variants: &[Type]) -> Option<String> {
    // All variants must be records; collect their field maps.
    let records: Vec<&indexmap::IndexMap<String, Type>> = variants
        .iter()
        .map(|v| match v {
            Type::Object { fields, .. } => Some(&**fields),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if records.len() < 2 {
        return None;
    }
    // Candidate keys: those present on the first variant with a StrLit value.
    let first = records[0];
    'keys: for (key, ty) in first {
        if !matches!(ty, Type::StrLit(_)) {
            continue;
        }
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for rec in &records {
            match rec.get(key) {
                Some(Type::StrLit(s)) => {
                    // Distinct StrLit per variant.
                    if !seen.insert(s.clone()) {
                        continue 'keys;
                    }
                }
                // Missing on some variant, or not a StrLit there → not a clean discriminant.
                _ => continue 'keys,
            }
        }
        return Some(key.clone());
    }
    None
}

/// The discriminant StrLit value of a record type `ty` at field `key`, if `ty` is a record whose
/// `key` field is a single `StrLit`. Returns `None` for non-records, records missing the key, or a
/// non-StrLit (e.g. a widened `String`, meaning the value was not pinned to one variant — an
/// `is Ast` supertype arm has a `String`-typed `kind`, so it does not count as covering any single
/// variant, preserving the soundness guard).
fn variant_discriminant(ty: &Type, key: &str) -> Option<String> {
    if let Type::Object { fields, .. } = ty {
        if let Some(Type::StrLit(s)) = fields.get(key) {
            return Some(s.clone());
        }
    }
    None
}

/// True if `p` is the desugared `is Error` pattern: an object pattern that constrains the
/// `"type"` field to the literal `"error"` (ADR-004).
fn is_error_pattern(p: &TypedPattern) -> bool {
    if let TypedPattern::Object { fields, .. } = p {
        fields.iter().any(|f| {
            f.key == "type"
                && matches!(
                    f.value_pattern.as_deref(),
                    Some(crate::typed_ir::TypedExpr::StringLit(s, _, _)) if s == "error"
                )
        })
    } else {
        false
    }
}

/// True if `v` is (structurally) the `Error` object variant `{ "type": String, "message": .. }`.
fn is_error_variant(v: &Type) -> bool {
    if let Type::Object { fields, .. } = v {
        fields.contains_key("type") && fields.contains_key("message")
    } else {
        false
    }
}

/// Returns true if two types overlap (for coverage purposes).
/// For Lin's flat union check, we just use structural equality.
fn types_overlap(a: &Type, b: &Type) -> bool {
    // Declarations carry module-qualified ids (`Named("Node@<tag>")`, `Object { name: Some("Node@<tag>") }`),
    // so two same-named types from different modules never compare equal here (#211, #268).
    // Exact match always overlaps.
    if a == b {
        return true;
    }
    // A self-referential alias reference `Named("Node")` (a recursive field's type) and the
    // resolved record it names (`Object { name: Some("Node"), .. }`, what an `is Node` arm
    // carries) are the same type — their bodies differ only in expansion depth (#180).
    match (a, b) {
        // Both sides carry the declaration's module-qualified id, so equal ids mean the same
        // declaration. Still require the record to actually self-reference `n` (a recursive alias):
        // a non-recursive record has no `Named` cycle point to compare with.
        (Type::Named(n), Type::Object { name: Some(m), fields, .. })
        | (Type::Object { name: Some(m), fields, .. }, Type::Named(n)) => {
            return n == m && fields.values().any(|f| mentions_named(f, n));
        }
        _ => {}
    }
    // Int8/Int16/Int32/UInt8/UInt16/UInt32 all have tag 2 — an `is Int32` arm covers Int32 only.
    // We match exactly here: coverage is per-type, not per-tag.
    false
}

/// True if `t` is `Null` or a union with a `Null` member.
fn type_admits_null(t: &Type) -> bool {
    match t {
        Type::Null => true,
        Type::Union(vs) => vs.iter().any(type_admits_null),
        _ => false,
    }
}

/// True if `t` mentions `Named(n)` anywhere (directly, or inside a union / array member).
fn mentions_named(t: &Type, n: &str) -> bool {
    match t {
        Type::Named(m) => m == n,
        Type::Union(ms) | Type::FixedArray(ms) => ms.iter().any(|m| mentions_named(m, n)),
        Type::Array(e) => mentions_named(e, n),
        _ => false,
    }
}
