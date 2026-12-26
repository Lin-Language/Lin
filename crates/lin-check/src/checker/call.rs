use lin_common::{Diagnostic, Span};
use lin_parse::ast::{Expr, ObjectField};

use super::Checker;
use super::helpers::{weak_anyval_bind, apply_type_subs, empty_literal_kind, first_mutable_capture, first_non_transferable_capture, integer_range, is_definitely_non_transferable, is_unfreezable_handle};
use crate::resolve::{error_type, any_val_type};
use crate::typed_ir::*;
use crate::types::Type;

fn type_has_rigid_hidden(t: &Type) -> bool {
    crate::compat::hidden_leaf_id(t).is_some_and(crate::compat::is_rigid_type_param)
}

/// Cost assigned to a non-numeric (or unknown) conversion in the overload numeric tie-break
/// (ADR-014). Constant across candidates so non-numeric argument positions never drive the ranking —
/// only numeric widenings (which get smaller, differentiated costs) decide a tie.
const NEUTRAL_CONV_COST: u32 = 50;

/// Classify a numeric type as `(sign-class, width-rank)` for conversion ranking (ADR-014):
/// sign-class 0 = signed int, 1 = unsigned int, 2 = float; width-rank 1..4 by bit width. `None` for
/// non-numeric types.
fn numeric_class(t: &Type) -> Option<(u8, u32)> {
    Some(match t {
        Type::Int8 => (0, 1),
        Type::Int16 => (0, 2),
        Type::Int32 => (0, 3),
        Type::Int64 => (0, 4),
        Type::UInt8 => (1, 1),
        Type::UInt16 => (1, 2),
        Type::UInt32 => (1, 3),
        Type::UInt64 => (1, 4),
        Type::Float32 => (2, 3),
        Type::Float64 => (2, 4),
        _ => return None,
    })
}

/// The cost of converting numeric `arg` into numeric `param` (ADR-014), lower = closer. An exact
/// match is 0; a same-signedness widening is cheapest (1 + width gap); a cross-signedness widening or
/// an int→float conversion costs more. `None` if either type is non-numeric. Used to break overload
/// ties that subtype specificity leaves unresolved (e.g. `UInt64` vs `Int64` params, which are
/// mutually incomparable): an unsigned argument then prefers the unsigned overload, a signed/computed
/// argument the signed one.
fn numeric_conv_cost(arg: &Type, param: &Type) -> Option<u32> {
    let (sa, ra) = numeric_class(arg)?;
    let (sp, rp) = numeric_class(param)?;
    if arg == param {
        return Some(0);
    }
    let gap = rp.saturating_sub(ra);
    let base = if sa == sp {
        1 // same sign-class, pure widening
    } else if sp == 2 {
        20 // int → float
    } else if sa == 2 {
        30 // float → int (rarely implicit)
    } else {
        10 // cross-signedness int → int
    };
    Some(base + gap)
}

/// Render a function type as a readable `(P1, P2) => Ret` signature for overload diagnostics
/// (ADR-014). Non-function types fall back to their plain display.
/// True when `t` mentions a quantified generic parameter (a `TypeVar` numbered from the generic
/// base, not an inference variable or the AnyVal wildcard).
pub(super) fn mentions_quantified_tv(t: &Type) -> bool {
    match t {
        Type::TypeVar(id) => *id >= 9000 && *id != u32::MAX,
        Type::Array(inner) | Type::Iterator(inner) | Type::Stream(inner) | Type::Shared(inner) | Type::Promise(inner) => {
            mentions_quantified_tv(inner)
        }
        Type::FixedArray(elems) | Type::Opaque(_, elems) | Type::Union(elems) => elems.iter().any(mentions_quantified_tv),
        Type::Object { fields, .. } => fields.values().any(mentions_quantified_tv),
        Type::Map { key, value, .. } => mentions_quantified_tv(key) || mentions_quantified_tv(value),
        Type::Function { params, ret, .. } => params.iter().any(mentions_quantified_tv) || mentions_quantified_tv(ret),
        _ => false,
    }
}

fn overload_signature(ty: &Type) -> String {
    match ty {
        Type::Function { params, ret, .. } => {
            let ps = params.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", ");
            format!("({}) => {}", ps, ret)
        }
        other => other.to_string(),
    }
}

/// Whether an argument type may satisfy a `Number` (numeric-bounded) parameter (ADR-008, reversed).
/// Accepts:
///   * a concrete numeric family (the monomorphizable case),
///   * a generic/unsolved type var (the bound flows on to the outer specialization, or is zonked to
///     a concrete family), AND
///   * the `AnyVal` wildcard (`TypeVar(u32::MAX)`) — a dynamic `AnyVal` value (ADR-008 §Json policy).
///     This matches the existing `AnyVal → Int32` scalar coercion (ADR-009): an `AnyVal` argument is
///     ACCEPTED at a `Number` parameter and monomorphizes to the default `Int32` family, unboxing
///     unchecked. Previously a DIRECT `AnyVal` (the bare `u32::MAX` marker) was rejected here while a
///     `AnyVal` PROJECTION (`config["k"]`, a fresh inference var) slipped past — an inconsistency now
///     removed. An `AnyVal` holding a non-number unboxes as garbage, the SAME accepted, documented
///     unsoundness as `AnyVal → Int32` today; `fromJson` is the validated extraction path.
/// REJECTS only genuinely non-numeric concrete types (`String`/`Bool`/`Object`/array).
/// Whether a callback's EXPECTED function type (after `apply_type_subs`) has every PARAMETER type
/// resolved to a FULLY CONCRETE type — no `TypeVar` anywhere, INCLUDING the `AnyVal` wildcard
/// (`u32::MAX`). When so, the generic params that pin those slots have all been bound by an earlier
/// (type-pinning) argument to concrete types (e.g. `(Int32, Int32) => U` for `sort(xs, cmp)` once
/// `T = Int32` from `xs`), so the back-inferred lambda-param hints are EXACT and a body type error
/// against them is GENUINE — propagate it, closing the inference hole.
///
/// Two deliberate exclusions keep this conservative (never reject legitimate code):
///   * The RETURN type is IGNORED — `map`'s `(T, Int32) => U` legitimately leaves `U` unresolved
///     until the body determines it (`U` is solved FROM the lambda return), so a free return must
///     not force a strict check.
///   * A parameter that is (or contains) the `AnyVal` wildcard is a PERMISSIVE/dynamic hint, not an
///     exact concrete type — e.g. `reduce`'s accumulator `U` resolving to `AnyVal | Int32` when the
///     receiver's element is itself an `AnyVal`-tainted inference union. Body ops there (`acc + x`)
///     are intentionally permissive under the dynamic-`AnyVal` policy, so we keep the inference
///     fallback rather than reject. Requiring `!contains_type_var()` (which counts the wildcard)
///     excludes exactly these cases.
///   * A parameter that is (or contains) `Never` is NOT a real pin either: it comes from an EMPTY
///     collection (`[].sort((a, b) => a - b)` binds `T = Never` because there are no elements to
///     constrain it). The callback body is legitimate — there is simply no concrete element type to
///     check it against — so a `Never` param must fall back to inference rather than reject (`a - b`
///     would be "Sub to Never and Never"). `contains_never` mirrors the `contains_type_var` shape.
pub(super) fn expected_fn_params_fully_pinned(expected: &Type) -> bool {
    match expected {
        Type::Function { params, .. } => {
            // A rigid type parameter of the enclosing generic body (#508) is as pinned as a
            // concrete type: the callback's `x` really is that `T`, so a body error is genuine and
            // must not be retried hint-free (which typed `x` as a free var and hid `f(x)`).
            params.iter().all(|p| !contains_unsolved_type_var(p) && !type_contains_never(p))
        }
        _ => false,
    }
}

/// A type variable still to be solved. The `AnyVal` wildcard shares the representation but is a
/// known type: a callback over `AnyVal` elements is checked like one annotated `(x: AnyVal)`.
pub(crate) fn contains_unsolved_type_var(ty: &Type) -> bool {
    let any_as_known = std::collections::HashMap::from([(u32::MAX, Type::Null)]);
    crate::compat::contains_free_type_var(&apply_type_subs(ty, &any_as_known))
}

fn mentions_any_val(ty: &Type) -> bool {
    let any_as_null = std::collections::HashMap::from([(u32::MAX, Type::Null)]);
    apply_type_subs(ty, &any_as_null) != *ty
}

/// Whether `ty` is, or structurally contains, `Never`. Used to exclude degenerate empty-collection
/// element pins (`T = Never`) from strict callback-body checking — see `expected_fn_params_fully_pinned`.
fn type_contains_never(ty: &Type) -> bool {
    match ty {
        Type::Never => true,
        Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Stream(t) => {
            type_contains_never(t)
        }
        Type::Map { value: t, .. } => {
            type_contains_never(t)
        }
        Type::Union(ts) | Type::FixedArray(ts) => ts.iter().any(type_contains_never),
        Type::Function { params, ret, .. } => {
            params.iter().any(type_contains_never) || type_contains_never(ret)
        }
        Type::Object { fields, .. } => fields.values().any(type_contains_never),
        _ => false,
    }
}

fn arg_satisfies_numeric_bound(arg_ty: &Type) -> bool {
    match arg_ty {
        t if t.is_numeric() => true,
        // Any type var, INCLUDING the `AnyVal` wildcard (`u32::MAX`): a generic/unsolved bound flows
        // on; an `AnyVal` value monomorphizes to the default `Int32` family (see doc above).
        Type::TypeVar(_) => true,
        _ => false,
    }
}

use super::expr::type_mentions_generic_tv;

/// The type parameters that only the items of lists and maps fix, each with what those hold: not one
/// a plain argument also has, or a callback returns, both of which may be stored among the items.
/// Lists that disagree fix nothing.
fn list_item_bindings(params: &[Type], typed: &[Option<TypedExpr>]) -> Vec<(u32, Type)> {
    fn item_of(ty: &Type) -> Option<&Type> {
        match ty {
            Type::Array(item) | Type::Iterator(item) | Type::Stream(item) => Some(item),
            Type::Map { value, .. } => Some(value),
            _ => None,
        }
    }
    let mut items: std::collections::HashMap<u32, Option<Type>> = std::collections::HashMap::new();
    for (param, arg) in params.iter().zip(typed) {
        let members = match param {
            Type::Union(members) => members.as_slice(),
            other => std::slice::from_ref(other),
        };
        let Some(Type::TypeVar(id)) = members.iter().find_map(item_of) else { continue };
        let Some(held) = arg.as_ref().map(TypedExpr::ty) else { continue };
        let Some(held) = item_of(&held) else { continue };
        let entry = items.entry(*id).or_insert_with(|| Some(held.clone()));
        if entry.as_ref() != Some(held) {
            *entry = None;
        }
    }
    let written = |id: u32| {
        params.iter().any(|p| match p {
            Type::TypeVar(other) => *other == id,
            Type::Function { ret, .. } => super::helpers::occurs_in(id, ret, &Default::default()),
            _ => false,
        })
    };
    items.into_iter().filter_map(|(id, held)| Some((id, held?))).filter(|(id, _)| !written(*id)).collect()
}

impl Checker {
    /// The record type shared by the values of a map literal whose values are all names of existing
    /// records of one type, so the literal can be typed as a map of that type.
    fn map_literal_of_records(&self, fields: &[lin_parse::ast::ObjectField]) -> Option<Type> {
        let mut shared: Option<Type> = None;
        if fields.is_empty() {
            return None;
        }
        for f in fields {
            let lin_parse::ast::ObjectField::Pair(Expr::StringLit(..), Expr::Ident(n, _)) = f else { return None };
            let ty = self.env.lookup(n)?.ty.clone();
            if shared.get_or_insert_with(|| ty.clone()) != &ty {
                return None;
            }
        }
        shared
    }

    /// An object literal handed to an inline record parameter is built packed when it puts an
    /// existing record in a record field, that field at the record's own type, so the literal holds
    /// the very record (#1108). Works on the checked literal: nothing is inferred again. Returns
    /// whether the literal holds such a record.
    fn keep_record_layouts(&self, typed: &mut TypedExpr, declared: &Type) -> bool {
        let TypedExpr::MakeObject { fields, spreads, computed_fields, ty, .. } = typed else { return false };
        let (Type::Object { fields: wanted, .. }, Type::Object { fields: built, .. }) = (declared, &*ty) else { return false };
        if !spreads.is_empty() || !computed_fields.is_empty() {
            return false;
        }
        let mut out = built.clone();
        let mut holds_record = false;
        for (key, value) in fields.iter_mut() {
            let Some(want) = wanted.get(key) else { continue };
            let want = self.expand_named_aliases(want);
            // A field typed by a type parameter takes whatever record it is given.
            let generic = matches!(want, Type::TypeVar(id) if id != u32::MAX);
            if !generic && !matches!(want, Type::Object { .. }) {
                continue;
            }
            let keeps = if matches!(value, TypedExpr::MakeObject { .. }) {
                !generic && self.keep_record_layouts(value, &want)
            } else {
                let own = self.expand_named_aliases(&value.ty());
                matches!(own, Type::Object { sealed: true, .. }) && (generic || self.arg_compatible(&own, &want))
            };
            if keeps {
                holds_record = true;
                out.insert(key.clone(), value.ty());
            }
        }
        if holds_record {
            *ty = Type::object_sealing(out.into());
        }
        holds_record
    }

    /// Replace every `Type::Named(n)` whose alias resolves to a structural type with that resolved
    /// type, recursing into containers. Repairs a forward-declared function's return type that
    /// still carries an unresolved `Named` placeholder (mutual-recursion forward declaration). A
    /// Named that resolves back to itself (a recursive-cycle point — `resolve_type` applies the
    /// cycle guard) or to a base scalar is left untouched, so recursive types keep their cycle
    /// points and nothing widens. Containers recurse; object FIELDS are left as-is (their member
    /// types were already resolved structurally when the alias was defined, and re-walking a record
    /// risks expanding a deliberate recursive `Named` field — changing the type's identity).
    pub(crate) fn expand_named_aliases(&self, ty: &Type) -> Type {
        match ty {
            Type::Named(n) => match crate::resolve::resolve_type(
                &lin_parse::ast::TypeExpr::Named(n.clone(), Span::dummy()),
                &self.env,
            ) {
                Ok(resolved) if !matches!(&resolved, Type::Named(m) if m == n) => resolved,
                _ => ty.clone(),
            },
            Type::Array(inner) => Type::Array(Box::new(self.expand_named_aliases(inner))),
            Type::Iterator(inner) => Type::Iterator(Box::new(self.expand_named_aliases(inner))),
            Type::Shared(inner) => Type::Shared(Box::new(self.expand_named_aliases(inner))),
            Type::Stream(inner) => Type::Stream(Box::new(self.expand_named_aliases(inner))),
            Type::Union(variants) => {
                Type::flatten_union(variants.iter().map(|t| self.expand_named_aliases(t)).collect())
            }
            _ => ty.clone(),
        }
    }

    /// `fromJson` special form (ADR-028). `T.fromJson(value)` desugars to a DotCall and
    /// `fromJson(T, value)` to a Call; both reach here BEFORE arg0/receiver is inferred as a
    /// value (a type name like `Person` is not a runtime value). Fires only when:
    ///   * the callee/method surface name is `fromJson`, AND
    ///   * arg0/receiver is `Expr::Ident(name)` that resolves in the TYPE namespace, AND
    ///   * `fromJson` is not shadowed by a *local* (non-global) user binding.
    /// Returns `None` to defer to the normal call path (so a user 2-arg `fromJson` value, or a
    /// non-type arg0, behaves normally). Returns `Some(Err(..))` for a genuine misuse.
    fn try_from_json_special_form(
        &mut self,
        type_arg: &Expr,
        value_arg: &Expr,
        span: Span,
    ) -> Option<Result<TypedExpr, Diagnostic>> {
        // User-shadowing guard: if `fromJson` is bound in a non-global scope, the user has
        // their own local binding — defer to the normal call path entirely.
        if let Some((depth, _)) = self.env.lookup_with_depth("fromJson") {
            if depth > 0 {
                return None;
            }
        }
        // arg0 must be a bare identifier naming a type, or a type expression in value position
        // (`StopId[]`, `(A | B)[]` — `Expr::TypeRef`).
        let target = match type_arg {
            // Resolve in the type namespace. If it is not a known type, this is not a fromJson
            // special form — defer (the normal path will report whatever is appropriate). Built-in
            // type names (String, Int32, AnyVal, ...) resolve here even without a user `type` decl.
            Expr::Ident(type_name, _) => match crate::resolve::resolve_type(
                &lin_parse::ast::TypeExpr::Named(type_name.to_string(), span),
                &self.env,
            ) {
                Ok(t) => t,
                Err(_) => return None,
            },
            // A written type expression IS the target: an unknown name in it is an error here.
            // The error points at the offending leaf (`Nope` in `(Nope | Int32)[]`).
            Expr::TypeRef(te, _, _) => match crate::resolve::resolve_type_spanned(te, &self.env) {
                Ok(t) => t,
                Err((sp, e, help)) => {
                    let d = Diagnostic::error(sp, e);
                    return Some(Err(match help {
                        Some(h) => d.with_help(h),
                        None => d,
                    }));
                }
            },
            _ => return None,
        };

        // Infer the value argument as a value; it must be AnyVal-compatible.
        // The value is wrapped by the conversion, so a call inside it is never a tail call.
        let outer_tail = std::mem::replace(&mut self.in_tail_position, false);
        let typed_value = self.check_expr(value_arg, &Type::TypeVar(u32::MAX));
        self.in_tail_position = outer_tail;
        let typed_value = match typed_value {
            Ok(t) => t,
            Err(e) => return Some(Err(e)),
        };
        let value_ty = typed_value.ty();
        if !self.types_compatible(&value_ty, &any_val_type()) {
            return Some(Err(Diagnostic::error(
                value_arg.span(),
                format!(
                    "fromJson expects a Json value, got {}",
                    value_ty
                ),
            )));
        }

        // Collect the resolved bodies of every Named type reachable from `target`, so codegen
        // can build the (possibly recursive) schema descriptor without a type environment.
        let mut named_defs: Vec<(String, Type)> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        collect_named_defs(&self.env, &target, &mut seen, &mut named_defs);

        let result_type = Type::flatten_union(vec![target.clone(), error_type()]);
        Some(Ok(TypedExpr::FromJson {
            check: false,
            tested: false,
            target,
            value: Box::new(typed_value),
            result_type,
            named_defs,
            span,
        }))
    }

    /// Receiver-dependent return typing for the std/iter combinators (unification Stage 2).
    ///
    /// The intrinsic-backed combinators (`map`/`filter`/`reduce`/`while`) accept an
    /// `Array | Iterator | Stream` receiver, but their stdlib wrapper INFERS an array-shaped return
    /// (`U[]` for map, `T[]` for filter, `U` for reduce, `Null` for while) — the eager array
    /// behaviour. When arg0 (the iterable receiver) is actually a `Stream`, the result must instead
    /// be the stream-shaped type from the return-type table:
    ///   map → Stream<U>, filter → Stream<T>, reduce → U | Error, while → Null | Error.
    /// (`for` is handled by its own wrapper, which already declares `Null` / widens to `Null|Error`.)
    ///
    /// This is keyed on the IMPORT ORIGIN `(module_path, export_name)` of the callee — NOT just the
    /// surface name — so a user-defined `map`/`reduce`/etc. is never affected, and only the genuine
    /// `std/iter` exports are re-typed. `array_ret` is the already-computed array-shaped result;
    /// `arg0_ty` is the receiver type. Returns the overridden type, or `array_ret` unchanged when the
    /// callee is not a stream-aware std/iter combinator or the receiver is not DEFINITELY a stream.
    ///
    /// Crucially the receiver must be DEFINITELY a stream (`is_definitely_stream`), NOT merely
    /// streamish (a union that *includes* a Stream). A mixed `Array | Iterator | Stream` union —
    /// e.g. a user GENERIC `<T>(xs: T[] | Iterator<T> | Stream<T>)` param, or the std/iter wrapper's
    /// own param while its body is being checked — has a live array branch, so its eager array
    /// return must be preserved (the per-call-site stream re-typing then happens when the generic is
    /// actually called WITH a concrete stream). Using the looser `type_is_streamish` here would leak
    /// the stream return into the array call sites of any such generic.
    fn streamish_combinator_ret(&self, local_name: &str, array_ret: Type, arg0_ty: &Type) -> Type {
        if !is_definitely_stream(arg0_ty) {
            return array_ret;
        }
        let Some((module_path, export_name)) = self.import_origins.get(local_name) else {
            return array_ret;
        };
        if module_path != "std/iter" {
            return array_ret;
        }
        match export_name.as_str() {
            // Lazy adapters: receiver-dependent element type wrapped in a fresh Stream. The
            // array_ret is `U[]` (map) / `T[]` (filter) / a bare `AnyVal` (the pure-Lin wrappers
            // declare `AnyVal`); unwrap an array element to re-wrap as Stream<…>, else Stream<AnyVal>.
            // These all back onto a lazy `lin_stream_*` adapter (the IR redirects on a stream
            // receiver), so the result is the next Stream node in the pipeline — keeping the chain
            // typed as a Stream so a following `.take`/`.reduce`/… also sees a definite-stream
            // receiver and dispatches lazily.
            "map" | "filter" | "take" | "drop" | "flatMap" | "takeWhile" | "dropWhile"
            | "flatten" | "concat" | "sliding" | "pairwise" | "intersperse" | "dedup"
            | "zipWith" => {
                // Element-preserving adapters (`filter`/`take`/`drop`/`takeWhile`/`dropWhile`/
                // `dedup`; NOT `intersperse`, whose separator may have a different type) keep the receiver's element type exactly. Read it off the
                // receiver rather than the wrapper's inferred return, which can be an unresolved
                // type variable that would make a downstream overload (e.g. `collect`) ambiguous.
                let preserved = match export_name.as_str() {
                    "filter" | "take" | "drop" | "takeWhile" | "dropWhile" | "dedup" => {
                        stream_elem_of(arg0_ty)
                    }
                    _ => None,
                };
                if let Some(elem) = preserved {
                    return Type::Stream(Box::new(elem));
                }
                // Adapters whose wrapper-inferred element type is not a sound reflection of the
                // items (`pairwise` yields an unresolved tuple var; `intersperse` takes its element
                // from the separator): the element is dynamic.
                if export_name == "sliding" {
                    if let Some(elem) = stream_elem_of(arg0_ty) {
                        return Type::Stream(Box::new(Type::Array(Box::new(elem))));
                    }
                }
                if matches!(export_name.as_str(), "pairwise" | "intersperse") {
                    return Type::Stream(Box::new(Type::TypeVar(u32::MAX)));
                }
                let elem = match &array_ret {
                    Type::Array(inner) => (**inner).clone(),
                    Type::Stream(inner) => (**inner).clone(),
                    // KEEP: array_ret is already AnyVal (the pure-Lin std/iter wrappers declare AnyVal);
                    // element type is legitimately dynamic — wrapping it in Stream<AnyVal> is correct.
                    _ => Type::TypeVar(u32::MAX),
                };
                Type::Stream(Box::new(elem))
            }
            // Terminal: the array_ret is the accumulator/result type U; a stream read can fault, so
            // surface `U | Error`.
            "reduce" => Type::flatten_union(vec![array_ret, crate::resolve::error_type()]),
            // Terminal: first matching item or Null if none; a read fault → Error. `T | Null | Error`
            // (the array `find` already returns `T | Null` ≈ AnyVal, so just add the Error arm).
            "find" => Type::flatten_union(vec![array_ret, Type::Null, crate::resolve::error_type()]),
            // Terminals returning a Boolean over the stream: `Boolean | Error`.
            "some" | "every" => Type::flatten_union(vec![Type::Bool, crate::resolve::error_type()]),
            // Terminal-ish: array_ret is Null; stream form is `Null | Error`.
            "while" | "for" => Type::flatten_union(vec![Type::Null, crate::resolve::error_type()]),
            _ => array_ret,
        }
    }

    fn callee_reads_object_as_map(&self, typed_func: &TypedExpr) -> bool {
        // ADR-026: the read-only std/object wrappers that admit a record / `AnyVal` object into
        // their generic `{ K: V }` param. Keyed on the callee's resolved BINDING SLOT — the import
        // binding itself — so a user generic of the same name, a shadowing local, or an alias
        // (`val ks = keys`) is never admitted: only a DIRECT call of the imported wrapper is.
        matches!(typed_func, TypedExpr::LocalGet { slot, .. } if self.object_map_reader_slots.contains(slot))
    }

    /// Can a `sortBy` key of type `ty` be ordered by the runtime key comparison
    /// (`lin_tagged_sort_cmp`, ADR-031)? False only for types that DEFINITELY hold an
    /// unorderable value: objects/maps, functions, iterators, streams, promises and opaque
    /// handles, including as an array element, or a union none of whose members is orderable.
    /// Type variables
    /// (`AnyVal`, an unsolved generic) and unresolvable aliases are accepted.
    fn is_orderable_sort_key(&self, ty: &Type, depth: u32) -> bool {
        if depth > 32 {
            return true;
        }
        match ty {
            Type::Object { .. } | Type::Map { .. } | Type::Function { .. } | Type::Iterator(_)
            | Type::Stream(_) | Type::Promise(_) | Type::Shared(_) | Type::Opaque(..) => false,
            Type::Array(elem) => self.is_orderable_sort_key(elem, depth + 1),
            Type::FixedArray(elems) => elems.iter().all(|e| self.is_orderable_sort_key(e, depth + 1)),
            // A union is rejected only when NO member is orderable: `Int64 | Error` (a parse
            // result) is a legitimate key whose numbers sort, and the error arm compares equal.
            Type::Union(members) => members.iter().any(|m| self.is_orderable_sort_key(m, depth + 1)),
            Type::Named(_) => match self.resolve_named_body(ty) {
                Some(body) => self.is_orderable_sort_key(&body, depth + 1),
                None => true,
            },
            _ => true,
        }
    }

    /// True when `func` is one of the stdlib's pure OBSERVERS of an `AnyVal`: it reads the value (a count, a string
    /// rendering, a tag test) and neither hands it back out nor forwards it to another thread or to code that could
    /// call a function inside it. Only these may take a function-containing value through an `AnyVal` parameter
    /// (compat.rs `contains_function`, #468, #473). Deliberately a NAMED allowlist: `unwrapOr`/`request`/`message`/
    /// `jq`/`fromJson`/... return or forward their argument, so a closure passed through them would be called back
    /// with unchecked arguments (or sent to another thread).
    fn callee_is_stdlib_observer(&self, func: &Expr) -> bool {
        let Expr::Ident(name, _) = func else { return false };
        matches!(self.import_origins.get(name),
            Some((m, e)) if matches!((m.as_str(), e.as_str()),
                ("std/array", "length")
                | ("std/string", "toString")
                | ("std/io", "print" | "printErr")
                | ("std/object", "isEmpty" | "isError" | "isOk" | "isNull")))
    }

    fn callee_shares_stream_with_worker(&self, func: &Expr) -> bool {
        Self::callee_name(func)
            .and_then(|name| self.import_origins.get(name))
            .is_some_and(|(module, name)| module == "std/async" && matches!(name.as_str(), "request" | "message"))
    }

    /// The function, iterator, stream, promise or archive entry that a value of type `ty` holds.
    fn uncopyable_part(&self, ty: &Type, seen: &mut std::collections::HashSet<String>) -> Option<Type> {
        match ty {
            Type::Function { .. } | Type::Iterator(_) | Type::Stream(_) | Type::Promise(_) => Some(ty.clone()),
            Type::Opaque(n, _) if n == "TarEntry" => Some(ty.clone()),
            Type::Array(inner) => self.uncopyable_part(inner, seen),
            Type::Map { value, .. } => self.uncopyable_part(value, seen),
            Type::FixedArray(parts) | Type::Union(parts) => parts.iter().find_map(|t| self.uncopyable_part(t, seen)),
            Type::Object { fields, .. } => fields.values().find_map(|t| self.uncopyable_part(t, seen)),
            Type::Named(n) if seen.insert(n.clone()) => {
                self.resolve_named_body(ty).and_then(|body| self.uncopyable_part(&body, seen))
            }
            _ => None,
        }
    }

    /// The export name the identifier `local` was imported from `std/async` under (`go` for
    /// `import { async as go }` resolves to `async`), or `local` itself when it is not that import
    /// (including a local that shadows one).
    fn std_async_export<'a>(&'a self, local: &'a str) -> &'a str {
        match self.env.lookup(local).and_then(|i| self.std_async_slots.get(&i.slot)) {
            Some(export) => export,
            None => local,
        }
    }

    /// The directory of the module being checked when `func(args)` is a direct call of
    /// `std/process`'s `sourceDir`, which is a compile-time constant of the calling file.
    pub(crate) fn source_dir_literal(&self, func: &Expr, args: &[Expr], partial: bool) -> Option<String> {
        let Expr::Ident(name, _) = func else { return None };
        if partial || !args.is_empty() {
            return None;
        }
        match self.import_origins.get(name) {
            Some((m, e)) if m == "std/process" && e == "sourceDir" => self.source_dir.clone(),
            _ => None,
        }
    }

    /// True when `func` is a direct reference to one of std/number's numeric cast functions.
    fn callee_is_numeric_cast(&self, func: &Expr) -> bool {
        let Expr::Ident(name, _) = func else { return false };
        matches!(self.import_origins.get(name),
            Some((m, e)) if m == "std/number" && matches!(e.as_str(),
                "toInt8" | "toInt16" | "toInt32" | "toInt64"
                | "toUInt8" | "toUInt16" | "toUInt32" | "toUInt64"
                | "toFloat32" | "toFloat64"))
    }

    /// Mark consumed every argument that is definitely a stream: passing a stream moves it
    /// (spec 27.9.5), whatever the callee does with it.
    fn consume_definite_stream_args<'a>(
        &mut self,
        arg_exprs: impl Iterator<Item = (&'a Expr, &'a Type)>,
    ) {
        for (expr, ty) in arg_exprs {
            if is_definitely_stream(ty) {
                self.mark_stream_consumed(expr);
            }
        }
    }

    /// Whether `part` is assignable to `whole` and not the other way.
    fn is_part_of(&self, part: &Type, whole: &Type) -> bool {
        self.arg_compatible(part, whole) && !self.arg_compatible(whole, part)
    }

    /// The type a literal argument fixes its type parameter to where the whole expected union
    /// cannot be used: the one member that can hold it, else the literal's own type.
    fn literal_seed_type(&mut self, literal: &Expr, seed: &Type) -> Option<Type> {
        let Type::Union(members) = self.expand_named_aliases(seed) else { return None };
        let mut holding: Vec<Type> = members.into_iter().filter(|m| self.holds_literal(m, literal)).collect();
        if holding.len() == 1 {
            return holding.pop();
        }
        let snap = self.checker_state_snapshot();
        let own = self.infer_expr(literal).ok().map(|typed| typed.ty());
        self.restore_checker_state(snap);
        own.filter(|ty| !type_contains_never(ty))
    }

    fn holds_literal(&mut self, ty: &Type, literal: &Expr) -> bool {
        let errors = |checker: &Self| {
            checker.diagnostics.iter().filter(|d| d.severity == lin_common::Severity::Error).count()
        };
        let snap = self.checker_state_snapshot();
        let before = errors(self);
        let holds = self.check_expr(literal, ty).is_ok() && errors(self) == before;
        self.restore_checker_state(snap);
        holds
    }

    /// A callback parameter annotated with a part of what the expected result seeded its type
    /// parameter with could not be called with the seed, so the annotation fixes the parameter.
    fn bind_from_annotations(
        &mut self,
        params: &[Type],
        args: &[Expr],
        seeded: &mut std::collections::HashSet<u32>,
        subs: &mut std::collections::HashMap<u32, Type>,
    ) {
        for (param, arg) in params.iter().zip(args) {
            let (Type::Function { params: declared, .. }, Expr::Function { params: written, .. }) = (param, arg) else {
                continue;
            };
            for (declared, written) in declared.iter().zip(written) {
                let (Type::TypeVar(id), Some(annotation)) = (declared, &written.type_ann) else { continue };
                if !seeded.contains(id) {
                    continue;
                }
                let Ok(annotated) = crate::resolve::resolve_type(annotation, &self.env) else { continue };
                if self.is_part_of(&annotated, &subs[id]) {
                    seeded.remove(id);
                    subs.insert(*id, annotated);
                }
            }
        }
    }

    /// Why the function argument `args[i]`, typed as `typed` under `subs`, does not return what
    /// its parameter asks for: the error from checking its body against that, where there is one.
    fn callback_result_error(
        &mut self,
        i: usize,
        args: &[Expr],
        params: &[Type],
        subs: &std::collections::HashMap<u32, Type>,
        typed: &TypedExpr,
    ) -> Diagnostic {
        let snap = self.checker_state_snapshot();
        self.check_callback_body = true;
        let checked = self.type_callback_arg(i, args, params, subs);
        self.check_callback_body = false;
        self.restore_checker_state(snap);
        if let Err(error) = checked {
            return error;
        }
        let span = match &args[i] {
            Expr::Function { body, .. } => body.span(),
            other => other.span(),
        };
        let message = match (typed.ty(), apply_type_subs(&params[i], subs)) {
            (Type::Function { ret: found, .. }, Type::Function { ret: wanted, .. }) => {
                format!("the callback returns {found}, but it must return {wanted}")
            }
            (found, wanted) => format!("the argument has type {found}, expected {wanted}"),
        };
        Diagnostic::error(span, message)
    }

    /// Type the function argument `args[i]` against its parameter under `subs`.
    pub(super) fn type_callback_arg(
        &mut self,
        i: usize,
        args: &[Expr],
        params: &[Type],
        subs: &std::collections::HashMap<u32, Type>,
    ) -> Result<TypedExpr, Diagnostic> {
        match apply_type_subs(&params[i], subs) {
            Type::Function { ret, .. } if matches!(args[i], Expr::Function { .. }) => {
                self.type_shaped_callback(&args[i], &ret, |checker| checker.type_callback_arg_unshaped(i, args, params, subs))
            }
            _ => self.type_callback_arg_unshaped(i, args, params, subs),
        }
    }

    fn type_callback_arg_unshaped(
        &mut self,
        i: usize,
        args: &[Expr],
        params: &[Type],
        subs: &std::collections::HashMap<u32, Type>,
    ) -> Result<TypedExpr, Diagnostic> {
        let arg = &args[i];
        let expected = apply_type_subs(&params[i], &subs);
        Ok(if matches!(expected, Type::Function { .. }) {
            // When every PARAMETER of the callback's signature has been PINNED
            // by an earlier (type-pinning) argument, the param hints are concrete
            // (e.g. `(Int32,Int32)=>R` for `sort(xs, cmp)` once `T=Int32` from
            // `xs`). The back-inferred param hints are then trustworthy, so a
            // body type error (`a["x"]` on an `Int32` param) is GENUINE and must
            // propagate — not be swallowed by a hint-free `infer_expr` retry (the
            // inference hole this closes). The return is ignored on purpose (an
            // unresolved `U` is solved FROM the body). When a param is still an
            // unresolved generic, fall back to plain inference so it stays free
            // for the call site to solve.
            if expected_fn_params_fully_pinned(&expected) {
                // Issue #36: only a BARE lambda consumes this (see
                // `callback_apply_index_check`), so set it only then and always
                // clear it after the check.
                if let (Expr::Function { .. }, Type::Function { params: dp, .. }) = (arg, &params[i]) {
                    let flags: Vec<bool> = dp
                        .iter()
                        .map(|t| match t {
                            // A slot declared as a bare type variable bound ONLY by
                            // suffixless integer literals / empty `[]` (whose Int32
                            // default is merely a default) is not an index slot: the
                            // annotation wins. Skip the index check for it.
                            Type::TypeVar(id) if *id != u32::MAX => {
                                let probe: std::collections::HashMap<u32, Type> =
                                    [(*id, Type::Int8)].into_iter().collect();
                                let literal_only = args.iter().enumerate().all(|(j, a)| {
                                    j == i
                                        || params.get(j).map_or(true, |pj| {
                                            apply_type_subs(pj, &probe) == *pj
                                        })
                                        || matches!(a, Expr::IntLit(_, None, _))
                                        || matches!(a, Expr::Array(es, _, _) if es.is_empty())
                                });
                                !literal_only
                            }
                            _ => true,
                        })
                        .collect();
                    self.callback_declared_concrete = Some(flags);
                }
                let r = self.check_expr(arg, &expected);
                self.callback_declared_concrete = None;
                r?
            } else {
                // SPECULATIVE check: if checking the callback against the
                // (possibly-incomplete) hint fails, we DISCARD it and re-infer
                // hint-free. A failed `infer_function`/`_with_hints` can `?`-out
                // BETWEEN its push of `function_scope_depths`/`capture_stack`
                // (+ env scope) and the matching pops, leaking an unbalanced
                // frame that subsequent functions then pop — mis-attributing the
                // discarded attempt's captures to an UNRELATED enclosing function
                // (it would gain a phantom closure env, breaking its call ABI).
                // Snapshot the transient stack/scope lengths and truncate them
                // back on the discarded path so the retry starts clean.
                let snap = self.checker_state_snapshot();
                match self.check_expr(arg, &expected) {
                    Ok(t) => t,
                    Err(_) => {
                        self.restore_checker_state(snap);
                        self.infer_callback_unhinted(arg, &expected)?
                    }
                }
            }
        } else {
            self.infer_expr(arg)?
        })
    }

    /// Seed `subs` with type-parameter bindings obtained by unifying a call's EXPECTED RESULT type
    /// against the function's DECLARED return type (ADR-017). This is the expected-result-driven
    /// half of generic inference: it pre-binds the type parameters a return-position-only generic
    /// (like `fromEntries<T>(…): { String: T }`) leaves unsolved by the arguments alone, and pins
    /// the result-determined params of an intermediate combinator (`map`'s `U`) so a lambda
    /// argument's expected type becomes concrete.
    ///
    /// Conservative by construction:
    ///   * No-op when there is no expected type (`None`) — the bottom-up path is unchanged.
    ///   * Only entries whose VALUE is fully concrete (no generic type var, no `Never`) are kept,
    ///     so a partially-known expected type never poisons `subs` with another free var. The
    ///     `AnyVal` wildcard (`u32::MAX`) is allowed as a value (it is the dynamic/erased element).
    ///   * `collect_type_subs` already skips the `u32::MAX` PATTERN var, and structurally walks
    ///     arrays / maps / unions / tuples / records, so a `{ String: T }` expected vs declared
    ///     binds `T`, and a `U[]` declared vs `[String, UInt32][]` expected binds `U`.
    /// The argument-driven pass that follows may overwrite these (a concrete argument wins over a
    /// speculative expected-type seed); only genuinely return-only params keep the seeded value.
    fn seed_subs_from_expected_result(
        &self,
        expected: Option<&Type>,
        declared_ret: &Type,
        subs: &mut std::collections::HashMap<u32, Type>,
    ) -> std::collections::HashSet<u32> {
        let mut seeded_ids = std::collections::HashSet::new();
        let Some(expected) = expected else { return seeded_ids };
        // The expected type must itself be concrete enough to constrain a param — a bare generic
        // var carries no information. (A structured expected with SOME concreteness is fine; the
        // per-entry filter below drops any binding that resolves to a free var.)
        if matches!(expected, Type::TypeVar(_)) {
            return seeded_ids;
        }
        // Resolve any `Named` alias in the expected type so its structure (e.g. `M = { String:
        // UInt32 }` → `Map`) unifies positionally against the declared return — `collect_type_subs`
        // matches structurally and has no alias-resolution step of its own.
        let mut expected = self.expand_named_aliases(expected);
        let mut declared_ret = declared_ret;
        // A union return `T | U1 | U2` is matched member-wise: the expected members that the
        // fixed `U`s already cover say nothing about `T`, which gets the rest. With two generic
        // members there is no telling which one an expected member came from.
        if let Type::Union(members) = declared_ret {
            let Type::Union(expected_members) = &expected else { return seeded_ids };
            let (generic, fixed): (Vec<&Type>, Vec<&Type>) =
                members.iter().partition(|m| super::expr::type_mentions_generic_tv(m));
            let [only] = generic[..] else { return seeded_ids };
            let fixed = Type::flatten_union(fixed.into_iter().cloned().collect());
            let rest: Vec<Type> =
                expected_members.iter().filter(|m| !self.arg_compatible(m, &fixed)).cloned().collect();
            if rest.is_empty() {
                return seeded_ids;
            }
            expected = Type::flatten_union(rest);
            declared_ret = only;
        }
        let mut seeded = std::collections::HashMap::new();
        super::helpers::collect_type_subs(declared_ret, &expected, &mut seeded);
        for (id, ty) in seeded {
            // Keep only fully-determined bindings: a generic var or `Never` value would just defer
            // the hole. The `AnyVal` wildcard is concrete enough (the dynamic element representation).
            if crate::compat::contains_free_type_var(&ty)
                && !matches!(ty, Type::TypeVar(n) if n == u32::MAX)
            {
                continue;
            }
            if type_contains_never(&ty) {
                continue;
            }
            // Never seed a sentinel slot: the `AnyVal` wildcard pattern is already skipped by
            // `collect_type_subs`; a numeric-bounded generic is left to the argument-driven path so
            // the call-site numeric-family monomorphization is driven by the actual argument.
            if id == u32::MAX || self.is_numeric_tv(id) {
                continue;
            }
            // Only seed (and record as expected-seeded) when this entry was NOT already bound: a
            // real argument-driven binding must never be overwritten, nor marked re-determinable.
            if let std::collections::hash_map::Entry::Vacant(slot) = subs.entry(id) {
                slot.insert(ty);
                seeded_ids.insert(id);
            }
        }
        seeded_ids
    }

    /// See the call site in `infer_call` ("Last-resort typing for an EMPTY …"). The target is the
    /// resolved param itself when it has the literal's shape (`{ K: V }` map for `{}`, array for
    /// `[]`), or the single such arm of a union — the declared union's arms and, for a type
    /// parameter that resolved to a union (`U = { String: Int32 } | Null`), the resolved union's
    /// arms. When several arms match, the unique one whose DECLARED form mentions a type parameter
    /// wins (`a: T[] | String[]` targets the `T[]` arm). No unique fully-determined target → the
    /// literal is left as is.
    ///
    /// Re-checked: a `[]` whose element type differs from the target's (its degenerate
    /// `Array(Never)`, or a width an earlier pass gave it before a callback rebound the type
    /// parameter); a `{}` only when its empty-record typing does not fit the param.
    fn retype_degenerate_empty_literal_args(
        &mut self,
        args: &[Expr],
        params: &[Type],
        concrete_params: &[Type],
        subs: &std::collections::HashMap<u32, Type>,
        typed_args: &mut [TypedExpr],
    ) {
        use super::helpers::EmptyLiteralKind;
        for i in 0..typed_args.len().min(args.len()).min(params.len()) {
            // A NON-empty record literal bound for a generic param that a LATER argument widened
            // (`twoP({ "v": 1, "next": null }, l)` with `l: L`, so `T = L`) was typed bottom-up at its
            // own narrower shape; passed as-is it would be read at `L`'s layout (#476). Re-check it
            // against the settled param type so it is built at that type, as `val a: L = { .. }` is.
            if matches!(&args[i], Expr::Object(fs, _, _) if !fs.is_empty())
                && super::expr::type_mentions_generic_tv(&params[i])
                && !super::expr::type_mentions_generic_tv(&concrete_params[i])
            {
                let arg_ty = typed_args[i].ty();
                let target = concrete_params[i].clone();
                if arg_ty != target && matches!(&arg_ty, Type::Object { .. }) && self.arg_compatible(&arg_ty, &target) {
                    let before = self.diagnostics.len();
                    let snap = self.checker_state_snapshot();
                    match self.check_expr(&args[i], &target) {
                        Ok(t) => {
                            typed_args[i] = t;
                            // The first (bottom-up) check already reported this literal's own
                            // diagnostics; the re-check reports them again. Drop the earlier copies.
                            // (matched by span + message: an object literal's own span is only its
                            // opening brace, so a containment test would miss nested diagnostics).
                            let fresh: Vec<(lin_common::Span, String)> = self.diagnostics[before.min(self.diagnostics.len())..]
                                .iter()
                                .map(|d| (d.span, d.message.clone()))
                                .collect();
                            let mut idx = 0usize;
                            self.diagnostics.retain(|d| {
                                let i0 = idx;
                                idx += 1;
                                !(i0 < before && fresh.iter().any(|(sp, m)| *sp == d.span && *m == d.message))
                            });
                        }
                        Err(_) => self.restore_checker_state(snap),
                    }
                }
                continue;
            }
            let Some(kind) = empty_literal_kind(&args[i]) else { continue };
            let declared = &params[i];
            let concrete = &concrete_params[i];
            if !super::expr::type_mentions_generic_tv(declared)
                || super::expr::type_mentions_generic_tv(concrete)
            {
                continue;
            }
            let shape_ok = |t: &Type| match kind {
                EmptyLiteralKind::Array => matches!(t, Type::Array(_)),
                EmptyLiteralKind::Object => matches!(t, Type::Map { .. }),
            };
            let declared_arms: Vec<&Type> = match declared {
                Type::Union(arms) => arms.iter().collect(),
                t => vec![t],
            };
            let mut candidates: Vec<(bool, Type)> = Vec::new();
            for arm in declared_arms {
                let generic = super::expr::type_mentions_generic_tv(arm);
                match self.expand_named_aliases(&apply_type_subs(arm, subs)) {
                    Type::Union(resolved_arms) => {
                        candidates.extend(resolved_arms.into_iter().map(|t| (generic, t)))
                    }
                    t => candidates.push((generic, t)),
                }
            }
            candidates.retain(|(_, t)| shape_ok(t) && !super::expr::type_mentions_generic_tv(t));
            let target = match candidates.as_slice() {
                [(_, t)] => Some(t.clone()),
                many => {
                    let generic: Vec<&Type> =
                        many.iter().filter(|(g, _)| *g).map(|(_, t)| t).collect();
                    match generic.as_slice() {
                        [t] => Some((*t).clone()),
                        _ => None,
                    }
                }
            };
            let Some(target) = target else { continue };
            let arg_ty = typed_args[i].ty();
            let needs_retype = match kind {
                EmptyLiteralKind::Array => arg_ty != target,
                EmptyLiteralKind::Object => {
                    matches!(&arg_ty, Type::Object { fields, .. } if fields.is_empty())
                        && !self.arg_compatible(&arg_ty, concrete)
                }
            };
            if !needs_retype {
                continue;
            }
            let snap = self.checker_state_snapshot();
            match self.check_expr(&args[i], &target) {
                Ok(t) => typed_args[i] = t,
                Err(_) => self.restore_checker_state(snap),
            }
        }
    }

    /// Record a binding whose type is declared with an `AnyVal` in it, or that names a part of one.
    pub(crate) fn note_declared_anyval(&mut self, slot: usize, declared: Option<&Type>, value: Option<&TypedExpr>) {
        let declared = declared.is_some_and(|ty| {
            let bound = crate::compat::record_bound_of(ty);
            let ty = bound.as_ref().unwrap_or(ty);
            self.resolve_named_body(ty).as_ref().unwrap_or(ty).mentions_any_val()
        });
        if declared || value.is_some_and(|v| self.is_declared_anyval(v)) {
            self.declared_anyval_slots.insert(slot);
        }
    }

    /// Whether the `AnyVal` that `expr` holds was declared as one. An inferred one may be what a
    /// generic function read from its `T`, which can be a function.
    fn is_declared_anyval(&self, expr: &TypedExpr) -> bool {
        match expr {
            TypedExpr::LocalGet { slot, .. } => self.declared_anyval_slots.contains(slot),
            TypedExpr::Index { object, .. } | TypedExpr::FieldGet { object, .. } => self.is_declared_anyval(object),
            TypedExpr::Coerce { expr, .. } => self.is_declared_anyval(expr),
            TypedExpr::Call { func, .. } => self.is_declared_anyval(func),
            _ => false,
        }
    }

    /// A callback whose parameter is a union lacking the number a list or map holds must not make
    /// the type parameter that union: nothing converts the items where they are. The parameter stays
    /// what the list holds, and the function is converted as it is passed (`adapt_function`).
    fn keep_list_items(&self, items: &[(u32, Type)], subs: &mut std::collections::HashMap<u32, Type>) {
        for (id, item) in items {
            let widened = subs.get(id).is_some_and(|bound| {
                let bound = self.expand_named_aliases(bound);
                crate::compat::number_needs_conversion(&self.expand_named_aliases(item), &bound)
                    && self.arg_compatible(item, &bound)
            });
            if widened {
                subs.insert(*id, item.clone());
            }
        }
    }

    /// Type a call; where it fails and an argument is an `AnyVal` variable an `is` test has proven,
    /// type it again with that variable narrowed, as a `match ... is` arm would hold it.
    pub(crate) fn infer_call(
        &mut self,
        func: &Expr,
        args: &[Expr],
        partial: bool,
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        let expected = self.expected_call_result.clone();
        let typed = match self.infer_call_proven(func, args, partial, span) {
            Ok(typed) => typed,
            Err(mut error) if partial => {
                self.add_receiver_help(func, args, &mut error);
                return Err(error);
            }
            Err(error) => {
                let mut error = self.explain_fold_mismatch(func, args, expected.as_ref(), error);
                self.add_receiver_help(func, args, &mut error);
                self.add_swapped_arguments_help(func, args, span, &mut error);
                return Err(error);
            }
        };
        let sources = std::mem::take(&mut self.split_sources);
        if sources.is_empty() {
            return Ok(typed);
        }
        self.split_call_on_stream(func, args, span, sources)
    }

    fn infer_call_proven(
        &mut self,
        func: &Expr,
        args: &[Expr],
        partial: bool,
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        let proven: Vec<(String, Type, usize, bool, Type)> = args
            .iter()
            .filter_map(|arg| {
                let name = match arg {
                    Expr::Ident(name, _) => name.as_str(),
                    _ => super::expr::field_path(arg)?.0,
                };
                let info = self.env.lookup(name)?;
                let proof = info.proven.last().filter(|_| info.ty.is_any_val() || super::expr::is_type_param(&info.ty))?;
                let declared = info.declared_ty.clone().unwrap_or_else(|| info.ty.clone());
                Some((name.to_string(), proof.clone(), info.slot, info.mutable, declared))
            })
            .collect();
        if proven.is_empty() {
            return self.infer_call_as_typed(func, args, partial, span);
        }
        let snapshot = self.checker_state_snapshot();
        let expected_result = self.expected_call_result.clone();
        let first = self.infer_call_as_typed(func, args, partial, span);
        let Err(error) = first else { return first };
        let mut slots: Vec<usize> = proven.iter().map(|p| p.2).collect();
        if let Some((at, message, narrowed)) = &self.failed_narrowed_retry {
            if *at == error.span && *message == error.message {
                if slots.iter().all(|slot| narrowed.contains(slot)) {
                    return Err(error);
                }
                slots.extend(narrowed);
            }
        }
        self.restore_checker_state(snapshot);
        let snapshot = self.checker_state_snapshot();
        self.env.push_scope();
        for (name, proof, slot, mutable, declared) in proven {
            self.env.define_narrowed(name, proof, slot, mutable, declared);
        }
        self.expected_call_result = expected_result;
        let narrowed = self.infer_call_as_typed(func, args, partial, span);
        self.env.pop_scope();
        narrowed.or_else(|_| {
            self.restore_checker_state(snapshot);
            self.failed_narrowed_retry = Some((error.span, error.message.clone(), slots));
            Err(error)
        })
    }

    /// A type parameter bound by a variable a test narrowed out of a union of records takes the records
    /// together where another of its arguments is a different one of them (#1326).
    fn widen_for_other_variants(
        &mut self,
        args: &[Expr],
        params: &[Type],
        seeds: &std::collections::HashMap<u32, Type>,
        typed: &mut [Option<TypedExpr>],
        subs: &mut std::collections::HashMap<u32, Type>,
    ) -> Result<(), Diagnostic> {
        for (i, (arg, param)) in args.iter().zip(params).enumerate() {
            let (Expr::Ident(name, _), Type::TypeVar(id)) = (arg, param) else { continue };
            // An expected result type says which is wanted.
            if seeds.contains_key(id) {
                continue;
            }
            let Some(narrowed) = self.env.lookup(name).map(|info| info.ty.clone()) else { continue };
            let Some((_, records)) = self.narrowed_out_of_records(name) else { continue };
            let whole = Type::flatten_union(records.clone());
            let Some(bound) = subs.get(id) else { continue };
            if self.arg_compatible(&whole, bound) {
                continue;
            }
            let other = args.iter().zip(params).enumerate().any(|(j, (other, param))| {
                if j == i || !matches!(param, Type::TypeVar(p) if p == id) {
                    return false;
                }
                match other {
                    Expr::Object(fields, _, _) => self.is_tagged_as_another(fields, &narrowed, &records),
                    _ => typed[j].as_ref().map(TypedExpr::ty).is_some_and(|ty| {
                        matches!(ty, Type::Object { .. })
                            && !self.arg_compatible(&ty, &narrowed)
                            && self.arg_compatible(&ty, &whole)
                    }),
                }
            });
            if other {
                for (j, (other, param)) in args.iter().zip(params).enumerate() {
                    if j == i || matches!(other, Expr::Object(..)) && matches!(param, Type::TypeVar(p) if p == id) {
                        typed[j] = Some(self.check_expr(other, &whole)?);
                    }
                }
                subs.insert(*id, whole);
            }
        }
        Ok(())
    }

    /// Whether an object literal writes a tag that is not the `narrowed` record's but another record's.
    fn is_tagged_as_another(&self, literal: &[ObjectField], narrowed: &Type, records: &[Type]) -> bool {
        let tag = |ty: &Type, key: &str| match self.resolve_named_body(ty).unwrap_or_else(|| ty.clone()) {
            Type::Object { fields, .. } => match fields.get(key) {
                Some(Type::StrLit(tag)) => Some(tag.clone()),
                _ => None,
            },
            _ => None,
        };
        literal.iter().any(|field| {
            let ObjectField::Pair(Expr::StringLit(key, _), Expr::StringLit(value, _)) = field else { return false };
            tag(narrowed, key).is_some_and(|held| held != *value)
                && records.iter().any(|record| tag(record, key).as_ref() == Some(value))
        })
    }

    pub(super) fn infer_call_checked(
        &mut self,
        func: &Expr,
        args: &[Expr],
        partial: bool,
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        let is_statement = std::mem::take(&mut self.statement_call);
        let discarded = self.discarded_results.len();
        let typed = self.infer_call_typed(func, args, partial, span)?;
        self.settle_discarded_results(discarded, &typed.ty(), is_statement);
        Ok(typed)
    }

    fn infer_call_typed(
        &mut self,
        func: &Expr,
        args: &[Expr],
        partial: bool,
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        // Expected-result-type-driven generic inference (ADR-017). CONSUME the stashed expected
        // result type immediately, so it applies ONLY to this (outermost) call and never leaks into
        // the nested argument inference below (each arg goes through `infer_expr` → `infer_call`,
        // which would otherwise re-read it). `None` for a non-directed call — the fallback path.
        let expected_result = self.expected_call_result.take();
        let shape_hint = self.call_shapes.get(&(span.start, span.end)).cloned();
        if let Expr::Ident(_, sp) = func {
            self.rec_keep.insert(sp.start);
            self.callee_starts.insert(sp.start);
        }
        for a in args { if let Expr::Ident(_, sp) = a { self.rec_keep.insert(sp.start); } }
        // fromJson special form: `fromJson(T, value)` (ADR-028). Intercept before the callee
        // is inferred, since arg0 is a type name, not a value.
        if let Expr::Ident(name, _) = func {
            if name == "fromJson" && !partial && args.len() == 2 {
                if let Some(result) = self.try_from_json_special_form(&args[0], &args[1], span) {
                    return result;
                }
            }
        }
        // Function expression and arguments are not in tail position.
        let prev_tail = self.in_tail_position;
        self.in_tail_position = false;
        // ADR-014: when the callee names a function overload set, select the overload by argument
        // types here and pin the callee to the chosen overload's slot. The arg-checking block
        // below then runs unchanged against the selected signature.
        // Arguments already typed to give a lambda's parameters their types.
        let mut typed_first: Vec<Option<TypedExpr>> = Vec::new();
        let typed_func = match func {
            Expr::Ident(callee, callee_span) if self.env.is_overloaded(callee) => {
                let (slot, fn_ty) =
                    self.select_overloaded_callee(callee, args, partial, *callee_span)?;
                TypedExpr::LocalGet { slot, ty: fn_ty, span: *callee_span }
            }
            // A lambda applied where it is written: an unannotated parameter has its argument's type,
            // as a `val` bound to the argument would.
            Expr::Function { type_params, params, return_type, body, span, .. }
                if !partial
                    && type_params.is_empty()
                    && args.len() == params.len()
                    && params.iter().any(|p| p.type_ann.is_none())
                    && !args.iter().any(|a| matches!(a, Expr::Function { .. })) =>
            {
                // Each argument is typed once, here or with the others: typing it again would double
                // the work with every level of nesting.
                let mut types = Vec::new();
                for (arg, param) in args.iter().zip(params) {
                    let typed = match param.type_ann {
                        Some(_) => None,
                        None => Some(self.infer_expr(arg)?),
                    };
                    types.push(typed.as_ref().map_or(Type::Never, |t| t.ty()));
                    typed_first.push(typed);
                }
                // No context expects a result: the body's own type is the function's.
                self.infer_function_with_hints(type_params, params, return_type, body, *span, None, &types, &Type::Never)?
            }
            _ => self.infer_expr(func)?,
        };
        let func_ty = typed_func.ty();
        // A direct self-call re-instantiates the callee's own type parameters (polymorphic recursion). They are renamed
        // to fresh variables first: bound to the enclosing function's own `T`, `T := T[]` fails the occurs check and
        // leaves the result as the rigid `T`, so a T-changing self-call was accepted against the declared return (#711).
        let func_ty = match (&func_ty, func) {
            (Type::Function { .. }, Expr::Ident(n, _)) => {
                let own: Vec<u32> = self
                    .env
                    .lookup(n)
                    .and_then(|info| {
                        self.current_fn_self_slots.iter().rev().find(|(sl, _)| *sl == info.slot).map(|(_, ids)| ids.clone())
                    })
                    .unwrap_or_default();
                let renames: std::collections::HashMap<u32, Type> =
                    own.iter().map(|id| (*id, self.env.fresh_type_var())).collect();
                if renames.is_empty() { func_ty } else { apply_type_subs(&func_ty, &renames) }
            }
            _ => func_ty,
        };

        let (mut typed_args, mut result_type) = match &func_ty {
            Type::Function { params, ret, required, .. } => {
                // All-`AnyVal` parameters and an `AnyVal` result: the shape of the bare `Function`
                // annotation and of a written `(a: AnyVal, ...) => AnyVal` signature. Only the bare
                // annotation (`is_opaque_function`) accepts any arity (#347). The result is an
                // `AnyVal`, checked where it is used. The trusted stdlib instead takes it as its own
                // declared type, as its intrinsics of this shape require; no check is lost, because an
                // `AnyVal` is never checked inside the stdlib, only at the user's call.
                let all_anyval = !params.is_empty()
                    && params.iter().all(|p| matches!(p, Type::TypeVar(n) if *n == u32::MAX))
                    && matches!(ret.as_ref(), Type::TypeVar(n) if *n == u32::MAX);
                if all_anyval {
                    if !func_ty.is_opaque_function() {
                        if args.len() > params.len() {
                            return Err(Diagnostic::error(
                                span,
                                format!("Too many arguments: expected {}, got {}", params.len(), args.len()),
                            ));
                        }
                        if !partial && args.len() < *required {
                            return Err(Diagnostic::error(
                                span,
                                format!("Too few arguments: expected at least {}, got {}", required, args.len()),
                            ).with_help(format!(
                                "this function takes {} argument{} — to partially apply, add a trailing comma: f(x,)",
                                params.len(),
                                if params.len() == 1 { "" } else { "s" },
                            )));
                        }
                    }
                    let mut typed_args = Vec::new();
                    for arg in args {
                        let typed = self.infer_expr(arg)?;
                        // A WRITTEN `(AnyVal) => AnyVal` signature still has AnyVal parameters, so each
                        // argument must be assignable to `AnyVal`: a function (or a value containing one)
                        // is not (compat.rs; #468, #473). Only the bare opaque `Function` annotation skips it.
                        if !func_ty.is_opaque_function() && !self.callee_is_stdlib_observer(func) && !self.types_compatible(&typed.ty(), &Type::TypeVar(u32::MAX)) {
                            return Err(Diagnostic::error(
                                arg.span(),
                                format!("Argument has type {}, expected AnyVal", typed.ty()),
                            )
                            .with_help("a function cannot be passed as (or inside) an `AnyVal`; give the parameter its function type".to_string()));
                        }
                        typed_args.push(typed);
                    }
                    self.in_tail_position = prev_tail;
                    let result_type = if partial && func_ty.is_opaque_function() {
                        Type::opaque_function()
                    } else if partial && typed_args.len() < params.len() {
                        Type::Function {
                            params: params[typed_args.len()..].to_vec(),
                            ret: ret.clone(),
                            required: required.saturating_sub(typed_args.len()),
                            lset: crate::types::LambdaSet::Top,
                            opaque: false,
                        }
                    } else if self.lenient_json {
                        self.env.fresh_type_var()
                    } else {
                        ret.as_ref().clone()
                    };
                    return Ok(TypedExpr::Call {
                        func: Box::new(typed_func),
                        args: typed_args,
                        result_type,
                        is_tail: self.is_tail_call(func),
                        partial,
                        span,
                    });
                }

                if args.len() > params.len() {
                    let extra = args.len() - params.len();
                    return Err(Diagnostic::error(
                        span,
                        format!(
                            "Too many arguments: expected {}, got {}",
                            params.len(),
                            args.len()
                        ),
                    ).with_help(format!(
                        "remove the {} extra argument{}{}",
                        extra,
                        if extra == 1 { "" } else { "s" },
                        if !params.is_empty() { format!(" — this function takes {}", params.len()) } else { " — this function takes no arguments".to_string() }
                    )));
                }

                // First pass: infer non-function arguments to collect TypeVar substitutions.
                let mut subs = std::collections::HashMap::new();
                // Expected-result-type-driven seeding (ADR-017). Before inferring any argument,
                // unify the call's expected result type (if any) with the function's DECLARED
                // return to pre-bind type parameters (e.g. `fromEntries`'s `T` from the expected
                // `{ String: UInt32 }`). Those bindings then flow into each parameter's expected
                // type below, so a lambda argument is checked against a CONCRETE expected function
                // type and a nested-tuple literal forms a tuple. Conservative: only generic
                // (non-sentinel) type-param TypeVars are seeded, and the argument-driven pass may
                // still refine/override entries — when nothing seeds, behaviour is unchanged.
                let mut seeded = self.seed_subs_from_expected_result(expected_result.as_ref(), ret, &mut subs);
                self.bind_from_annotations(params, args, &mut seeded, &mut subs);
                let seeds: std::collections::HashMap<u32, Type> =
                    seeded.iter().map(|id| (*id, subs[id].clone())).collect();
                // Seeded type parameters for which an argument is a part of the seed, and the
                // literal arguments of those seeded with a union.
                let mut narrower: std::collections::HashMap<u32, Type> = std::collections::HashMap::new();
                let mut literals: Vec<(u32, usize)> = Vec::new();
                let mut partially_typed: Vec<Option<TypedExpr>> = vec![None; args.len()];
                let mut tested_args: Vec<(usize, Type)> = Vec::new();
                let arg_shapes = match &shape_hint {
                    Some(shape) => {
                        let shaped = Self::shaped_type_params(ret, shape);
                        self.shape_arguments(args, params, &shaped)
                    }
                    None => Vec::new(),
                };
                for (i, (arg, orig_param_ty)) in args.iter().zip(params.iter()).enumerate() {
                    if !matches!(arg, Expr::Function { .. }) {
                        // An argument for an inline record parameter is checked against the declared record,
                        // exactly as it would be against an ordinary record type; the hidden type parameter
                        // is bound from the argument's own type afterwards.
                        let hidden_declared = crate::compat::hidden_view(orig_param_ty)
                            .filter(|_| !type_has_rigid_hidden(orig_param_ty));
                        let param_ty = hidden_declared.as_ref().unwrap_or(orig_param_ty);
                        // An array-literal argument must adopt the parameter's element
                        // representation rather than its own bottom-up inference. Pure
                        // inference of an EMPTY literal `[]` yields `Array(Never)` (no
                        // elements to infer a width from), so codegen allocates a boxed
                        // buffer at the call site while a flat-scalar `T[]` param does
                        // stride-N push/get in the callee → corruption. Route array
                        // literals through expected-type-directed checking when the
                        // parameter is a concrete (TypeVar-free) array type, so the
                        // literal carries the param's element type at codegen.
                        //
                        // Gated to TypeVar-free params so the generic-substitution and
                        // `Number`-param paths (whose params resolve to constrained
                        // TypeVars, and the AnyVal wildcard `TypeVar(MAX)`) still go through
                        // plain inference — there is no concrete expected type to check
                        // against, and `collect_and_save_subs` below still needs the
                        // bottom-up arg type to drive substitution.
                        let array_lit_against_concrete_array = matches!(arg, Expr::Array(..))
                            && matches!(param_ty, Type::Array(_) | Type::FixedArray(_))
                            && !param_ty.contains_type_var();
                        // Same hazard for an object literal against a typed index-signature
                        // map `{ String: T }` (`Type::Map`): an empty `{}` infers bottom-up to
                        // an empty `Object` (no fields to fix a value type), which then fails to
                        // match the concrete `Map(T)` param. Route object literals through
                        // expected-type-directed checking so `{}` (and string-keyed literals)
                        // adopt the param's `Map(T)` representation.
                        //
                        // A `Type::Object` record param needs the same routing: a field-value
                        // literal must be checked against its expected field type, not inferred
                        // bottom-up. Without this, a negative integer literal in a `{ "y": -44 }`
                        // argument defaults to Int32 (spec §21) instead of adopting the field's
                        // declared Int64, and is then zero-extended (not sign-extended) into the
                        // i64 field slot at codegen — `{ "y": -44 }` read back as 2^32-44. (Binding
                        // the literal to a typed `val` first goes through the directed `check_expr`
                        // path and is correct; the direct-argument path was the only gap.)
                        // `check_object_against`'s Object arm self-gates — it directs only when it
                        // changes the outcome (discriminants, sealed records, field widening) and
                        // otherwise returns None to fall back to inference — so this is safe for
                        // plain structural records too. Gated TypeVar-free for the same
                        // substitution reasons as arrays/maps.
                        let object_lit_against_concrete_record = matches!(arg, Expr::Object(..))
                            && matches!(param_ty, Type::Map { .. } | Type::Object { .. })
                            && !param_ty.contains_type_var();
                        // Array-of-TUPLE param (`[String, T][]`, i.e. `Array(FixedArray([...]))`)
                        // where a type parameter is nested inside the tuple. A 2+-element literal
                        // `["a", 1]` infers bottom-up to the unioned `(String | Int32)[]` (a plain
                        // Array), never a tuple, so it can neither bind `T` positionally nor match
                        // the param. Route such a literal through expected-type-directed checking:
                        // each inner literal is checked against the tuple shape `[String, T]`, which
                        // yields a `FixedArray([String, Int32])` actual, and the `FixedArray`
                        // positional arm in `collect_type_subs` then binds `T = Int32`. Needed for
                        // `fromEntries(pairs: [String, T][])` and the keyed-pair builders.
                        let array_lit_against_tuple_array = matches!(arg, Expr::Array(..))
                            && matches!(param_ty, Type::Array(inner)
                                if matches!(**inner, Type::FixedArray(_)));
                        // A CALL / DOT-CALL argument whose (seeded-substituted) parameter type is now
                        // fully determined (no generic type var left) gets that type pushed down via
                        // `check_expr` so its OWN generic inference is expected-result-driven — the
                        // prefix-form mirror of the dot-call receiver push (ADR-017). This is what
                        // makes the nested `fromEntries(map(stops, stop => [stop, 100]))` work: the
                        // expected `{ String: UInt32 }` solves `fromEntries`'s `T`, so `map(...)`'s
                        // param becomes the concrete `[String, UInt32][]`, which then drives `map`.
                        // Gated to a determined param so an ordinary generic-into-generic call (param
                        // still a free `T`) keeps bottom-up inference. Speculative: a directed failure
                        // falls back to plain inference (the result is re-validated structurally).
                        //
                        // An OBJECT LITERAL argument also benefits when the substituted param is a
                        // fully-determined Union or Object — e.g. `push(legs, { "trip": trip, … })`
                        // where `legs: AnyLeg[]` binds `T = AnyLeg = Transfer | TimetableLeg`.
                        // Without directing, the literal is inferred bottom-up and its field types
                        // degrade (TypeVars/AnyVal for fields whose types come from pattern-
                        // destructuring), then fail the compatibility check against `AnyLeg`.
                        // With directing, `check_expr` calls `check_object_against` with the Union
                        // expected type, which tries each variant in turn and picks the matching one —
                        // preserving the real field types from the surrounding scope.
                        let substituted_param = apply_type_subs(param_ty, &subs);
                        let call_arg_against_determined_param =
                            matches!(arg, Expr::Call { .. } | Expr::DotCall { .. })
                                && !super::expr::type_mentions_generic_tv(&substituted_param);
                        // Tuple counterpart: a non-empty ARRAY LITERAL into a param already
                        // determined to a tuple shape — `push(acc, ["x", 5])` with `acc: [String,
                        // Int64][]` (param `T = [String, Int64]`), an array-of-tuples param
                        // (`b: T[]`), or the single tuple-shaped arm of a union (`b: T[] |
                        // Iterator`). Bottom-up the literal infers the unioned `(String | Int32)[]`
                        // and clobbers `T`. LAST RESORT: the bottom-up typing is kept whenever it
                        // already fits the param (so `[1, 2]` into `[Int32, Int32] | Int32[]` stays
                        // an `Int32[]`); only when it fits no arm is the literal checked against the
                        // tuple shape (which also re-types its literals at the tuple's widths).
                        let is_tuple_shaped = |t: &Type| match t {
                            Type::FixedArray(_) => true,
                            Type::Array(inner) => matches!(**inner, Type::FixedArray(_)),
                            _ => false,
                        };
                        let tuple_lit_target: Option<Type> =
                            if super::expr::all_tails_array_literals(arg)
                                && !matches!(arg, Expr::Array(elems, _, _) if elems.is_empty())
                                && !super::expr::type_mentions_generic_tv(&substituted_param)
                            {
                                match &substituted_param {
                                    t if is_tuple_shaped(t) => Some(t.clone()),
                                    Type::Union(arms) => {
                                        let mut m = arms.iter().filter(|t| is_tuple_shaped(t));
                                        match (m.next(), m.next()) {
                                            (Some(t), None) => Some(t.clone()),
                                            _ => None,
                                        }
                                    }
                                    _ => None,
                                }
                            } else {
                                None
                            };
                        // The same for a list literal, or an `if` / `match` / block of them, whose elements
                        // must be built at the parameter's width: `[1]` into `Int64[] | Null`. With several
                        // list members to choose from, the literal keeps its own type when that already
                        // fits (`[1]` into `Float64[] | Int32[]`), as a tuple-shaped target does. Otherwise
                        // it is checked against the parameter at once: inferring it first would check it
                        // twice, doubling the work at every level of nesting.
                        let list_members = match &substituted_param {
                            Type::Union(arms) => arms.iter().filter(|t| matches!(t, Type::Array(_))).count(),
                            Type::Array(_) if !matches!(arg, Expr::Array(..)) => 1,
                            _ => 0,
                        };
                        let list_lit = list_members > 0
                            && super::expr::all_tails_array_literals(arg)
                            && !super::expr::type_mentions_generic_tv(&substituted_param);
                        // An empty literal has no type of its own to keep.
                        let empty_list_lit = matches!(arg, Expr::Array(elems, _, _) if elems.is_empty());
                        let sole_list_lit = list_lit && (list_members == 1 || empty_list_lit) && tuple_lit_target.is_none();
                        let literal_target = tuple_lit_target
                            .or_else(|| (list_lit && !sole_list_lit).then(|| substituted_param.clone()));
                        let object_lit_against_determined_union_or_record =
                            matches!(arg, Expr::Object(..))
                                && matches!(&substituted_param, Type::Union(_) | Type::Object { .. } | Type::Named(_) | Type::Map { .. })
                                && !super::expr::type_mentions_generic_tv(&substituted_param);
                        // An EMPTY ARRAY LITERAL `[]` flowing into a TypeVar param that was seeded
                        // from the expected result (e.g. `reduce(arr, [], f): Int32[]` seeds
                        // `U = Int32[]`) must be directed against the now-known `Int32[]` type so it
                        // carries the correct element representation. Without this it infers bottom-up
                        // as `Array(Never)` and then fails the arg-compatibility check against `Int32[]`.
                        // Gated to a fully-determined substituted Array (no free TypeVar) for the same
                        // soundness reasons as the integer-literal deferral — a still-free param needs
                        // bottom-up inference, not speculative checking.
                        let empty_array_lit_against_determined_array =
                            matches!(arg, Expr::Array(elems, _, _) if elems.is_empty())
                                && matches!(&substituted_param, Type::Array(_))
                                && !super::expr::type_mentions_generic_tv(&substituted_param);
                        // A FRESH literal (a string, a float, a non-empty array) handed to a param that an EARLIER
                        // argument already determined (`plain(tag, "error")` / `plain(bytes, [1, 2])` over
                        // `<T>(a: T, b: T)`) is checked against that type, so it adopts it instead of defaulting
                        // (`String`, `Float64`, `Int32[]`) and rebinding `T` to something the first argument does
                        // not fit. Speculative: a literal that does not fit keeps its bottom-up type and fails the
                        // compatibility check below, so a genuinely incompatible argument is still an error.
                        let literal_against_bound_param = matches!(
                            arg,
                            Expr::StringLit(..) | Expr::FloatLit(..) | Expr::BoolLit(..)
                        ) || matches!(arg, Expr::Array(elems, _, _) if !elems.is_empty());
                        // The first argument too, where the expected result is what determined the param: a list
                        // literal is new, so it can be built at the wider element type.
                        let literal_against_bound_param = literal_against_bound_param
                            && (i > 0
                                || (matches!(arg, Expr::Array(..))
                                    && matches!(orig_param_ty, Type::TypeVar(id) if seeds.contains_key(id))))
                            && param_ty.contains_type_var()
                            && substituted_param != *param_ty
                            && !super::expr::type_mentions_generic_tv(&substituted_param);
                        let existing_records_literal = match (arg, hidden_declared.as_ref()) {
                            (Expr::Array(elems, span, _), Some(Type::Array(declared))) if matches!(**declared, Type::Object { .. }) => elems
                                .iter()
                                .any(|e| !matches!(e, lin_parse::ast::ArrayElement::Expr(Expr::Object(..))))
                                .then_some((elems, *span, (**declared).clone())),
                            _ => None,
                        };
                        let existing_records_map = match (arg, hidden_declared.as_ref()) {
                            (Expr::Object(fields, _, _), Some(Type::Map { key, value, .. })) if matches!(**value, Type::Object { .. }) && matches!(**key, Type::Str) => {
                                self.map_literal_of_records(fields).map(|elem| Type::Map { key: key.clone(), value: Box::new(elem), name: None })
                            }
                            _ => None,
                        };
                        let typed = if let Some(typed) = typed_first.get_mut(i).and_then(Option::take) {
                            typed
                        } else if self.reads_as_it_is(func, i, arg) {
                            self.infer_expr(arg)?
                        } else if let Some(map_ty) = existing_records_map {
                            self.check_expr(arg, &map_ty)?
                        } else if let Some((elems, span, declared)) = existing_records_literal {
                            self.infer_array_with(elems, span, Some(&declared))?
                        } else if array_lit_against_concrete_array
                            || object_lit_against_concrete_record
                            || array_lit_against_tuple_array
                        {
                            // When an expected-result seed (or an earlier argument) already
                            // determines every type parameter of this param, check the literal
                            // against THAT concrete type so a fresh literal adopts it (`val m:
                            // { String: Int64 } = fromEntries([["k", 1]])` -> `[String, Int64][]`)
                            // instead of defaulting to `Int32` and clashing with the seeded `V`.
                            // Speculative: on failure fall back to the generic param.
                            if param_ty.contains_type_var()
                                && !super::expr::type_mentions_generic_tv(&substituted_param)
                                && substituted_param != *param_ty
                            {
                                let snap = self.checker_state_snapshot();
                                match self.check_expr(arg, &substituted_param) {
                                    Ok(t) => t,
                                    Err(_) => {
                                        self.restore_checker_state(snap);
                                        self.check_expr(arg, param_ty)?
                                    }
                                }
                            } else {
                                self.check_expr(arg, param_ty)?
                            }
                        } else if let Some(target) = &literal_target {
                            let snap = self.checker_state_snapshot();
                            // Speculative: a bottom-up failure (e.g. an unannotated lambda element
                            // `["click", (e) => e + 1]`) falls through to the tuple-directed check.
                            let inferred = self.infer_expr(arg).ok();
                            if let Some(inferred) = inferred
                                .filter(|t| self.arg_compatible(&t.ty(), &substituted_param))
                            {
                                inferred
                            } else {
                                self.restore_checker_state(snap);
                                let snap = self.checker_state_snapshot();
                                match self.check_expr(arg, target) {
                                    Ok(t) => t,
                                    Err(_) => {
                                        self.restore_checker_state(snap);
                                        self.infer_expr(arg)?
                                    }
                                }
                            }
                        } else if call_arg_against_determined_param
                            || self.literal_against_number_param(arg, param_ty, &substituted_param)
                            || sole_list_lit
                            || literal_against_bound_param
                            || object_lit_against_determined_union_or_record
                            || empty_array_lit_against_determined_array
                            // A record literal handed to a dynamic (`AnyVal`) parameter is wire-shaped
                            // data: check it AGAINST `AnyVal` so it stays a string-keyed map.
                            || (matches!(arg, Expr::Object(..)) && substituted_param.is_any_val())
                        {
                            let snap = self.checker_state_snapshot();
                            match self.check_expr(arg, &substituted_param) {
                                Ok(t) => t,
                                Err(_) => {
                                    self.restore_checker_state(snap);
                                    self.infer_expr(arg)?
                                }
                            }
                        } else if matches!(arg, Expr::If { .. } | Expr::Match { .. } | Expr::Block(..))
                            && !super::expr::type_mentions_generic_tv(&substituted_param)
                            && super::expr::lambda_for_function(&substituted_param, arg)
                        {
                            // A function literal chosen by the argument takes its parameters' types
                            // from the parameter, as one written there does. Joined first, a branch
                            // that returns what it is given would take its sibling's result type.
                            self.check_expr(arg, &substituted_param)?
                        } else if matches!(arg, Expr::If { .. } | Expr::Match { .. } | Expr::Block(..))
                            && !substituted_param.contains_type_var()
                        {
                            // ADR-009: an `if` / `match` / block argument whose branch is a literal
                            // with `AnyVal` parts (`use(if c then { "x": j["a"] } else { "x": 2 })`)
                            // infers bottom-up as `{ "x": AnyVal }`. LAST RESORT, like the tuple case:
                            // the bottom-up typing is kept whenever it already fits the param; only
                            // when it does not is the argument checked against the param, which pushes
                            // the type into the branches and converts their literal parts (the same
                            // path as `val p: P = if ...`). A branch that does not fit (`else null`
                            // against `P`) still fails there, and the bottom-up typing is then kept so
                            // the argument check below rejects it as before.
                            let snap = self.checker_state_snapshot();
                            let inferred = self.infer_expr(arg).ok();
                            if let Some(inferred) = inferred
                                .filter(|t| self.arg_compatible(&t.ty(), &substituted_param))
                            {
                                inferred
                            } else {
                                self.restore_checker_state(snap);
                                let snap = self.checker_state_snapshot();
                                match self.check_expr(arg, &substituted_param) {
                                    Ok(t) => t,
                                    Err(_) => {
                                        self.restore_checker_state(snap);
                                        self.infer_expr(arg)?
                                    }
                                }
                            }
                        } else if super::pair_shape::yields_calls(arg) {
                            let hint = arg_shapes.get(i).cloned().flatten();
                            self.infer_call_argument(arg, &substituted_param, hint)?
                        } else {
                            self.infer_expr(arg)?
                        };
                        let mut typed = if substituted_param.is_any_val() {
                            Self::loosen_dynamic_literal(typed)
                        } else {
                            typed
                        };
                        let generic_record = matches!(param_ty, Type::Object { sealed: false, .. }) && param_ty.contains_type_var();
                        if let Some(declared) = hidden_declared.as_ref().or(generic_record.then_some(param_ty)) {
                            self.keep_record_layouts(&mut typed, declared);
                        }
                        // DEFER substitution collection for a bare integer-literal argument whose
                        // parameter is a bare TypeVar (`item: T`). A suffixless literal infers as the
                        // Int32 default (spec §21), which would CLOBBER a binding the same TypeVar
                        // already received from a non-literal argument — e.g. `append(b, 221)` where
                        // `arr: T[]` binds `T = UInt8` from `b`, but `221: Int32` then overwrites it
                        // to `Int32`, splitting the result type (`Int32[]`) from the flat `UInt8`
                        // runtime representation. Literals defer to the literal-retyping pass below,
                        // which adopts the resolved param type and re-types the literal at that width.
                        let defer_literal_sub = matches!(arg, Expr::IntLit(_, None, _))
                            && matches!(orig_param_ty, Type::TypeVar(id) if *id != u32::MAX);
                        // Also DEFER an EMPTY array literal `[]` flowing into a generic `T[]` param
                        // (TypeVar element): inferring it bottom-up yields `Array(Never)` and would
                        // bind `T = Never`, then a concrete sibling item (`[].append(1)`) fails as
                        // "expected Never". The deferred pass binds `T` from the sibling, then the
                        // empty literal is RE-CHECKED against the resolved `T[]` so its element type
                        // is concrete at codegen.
                        let defer_empty_array_sub = matches!(arg, Expr::Array(elems, _, _) if elems.is_empty())
                            && matches!(orig_param_ty, Type::Array(e) if matches!(**e, Type::TypeVar(id) if id != u32::MAX));
                        // An EMPTY `{}` literal into a generic `{ K: V }` param carries no key/value
                        // evidence: do not let it seed `K := String, V := AnyVal` (ADR-026) ahead of
                        // the other arguments. It is typed AS the resolved map below.
                        let defer_empty_object_map_sub =
                            matches!(empty_literal_kind(arg), Some(super::helpers::EmptyLiteralKind::Object))
                                && super::helpers::is_generic_keyed_map(orig_param_ty);
                        // An empty `[]` / `{}` into any OTHER generic-mentioning param (a bare `d: T`,
                        // or `Opt<T>`): the same hazard — it would pin `T = Never[]` ahead of a
                        // sibling that determines `T` (issue #113). Deferred; falls back to its
                        // bottom-up type below only if no sibling binds the variable.
                        let defer_empty_generic_sub = matches!(arg, Expr::Array(elems, _, _) if elems.is_empty())
                            && !defer_empty_array_sub
                            && !defer_empty_object_map_sub
                            && super::expr::type_mentions_generic_tv(orig_param_ty);
                        if let Type::TypeVar(id) = orig_param_ty {
                            let seed = seeds.get(id).filter(|seed| subs.get(id) == Some(*seed));
                            if let Some(seed) = seed {
                                if is_unfixed_literal(arg) {
                                    if matches!(self.expand_named_aliases(seed), Type::Union(_)) {
                                        literals.push((*id, i));
                                    }
                                } else if self.is_part_of(&typed.ty(), seed) {
                                    narrower.entry(*id).or_insert_with(|| typed.ty());
                                }
                            }
                        }
                        // A sum variable an `is` test left a variant of, where something besides it can
                        // ask for that variant: bound after the other arguments, which say which is taken.
                        let tested = match (arg, orig_param_ty) {
                            (Expr::Ident(name, _), Type::TypeVar(id))
                                if (seeds.contains_key(id) || asks_by_argument(params, i, *id)) && !binds_by_literal(args, params, i) =>
                            {
                                self.tested_variant(name)
                            }
                            _ => None,
                        };
                        if let Some(variant) = tested {
                            tested_args.push((i, variant));
                        } else if !defer_literal_sub && !defer_empty_array_sub && !defer_empty_object_map_sub && !defer_empty_generic_sub {
                            // First arg establishes the canonical TypeVar binding; later args must not
                            // clobber it with an assignable (narrower) candidate (`push(out, item)`
                            // where `item` widens into `out`'s element type — see no_clobber doc).
                            if i == 0 {
                                self.collect_and_save_subs(orig_param_ty, &typed.ty(), &mut subs);
                            } else {
                                self.collect_and_save_subs_no_clobber(orig_param_ty, &typed.ty(), &mut subs);
                            }
                            // A generic record parameter binds its type parameters from the fields.
                            if let Some(Type::Object { fields, .. }) = crate::compat::record_bound_of(orig_param_ty) {
                                if fields.values().any(super::expr::type_mentions_generic_tv) {
                                    let bound = Type::object(fields.into());
                                    let actual = self.expand_named_aliases(&typed.ty());
                                    self.collect_and_save_subs_no_clobber(&bound, &actual, &mut subs);
                                }
                            }
                        }
                        partially_typed[i] = Some(typed);
                    }
                    // A source that may be a stream is split here, before the rest of the call is
                    // typed: each branch types it for itself.
                    // (`concat` has a second source)
                    if !partial && partially_typed[i].as_ref().is_some_and(|t| self.splits_on_stream(func, i, t)) {
                        self.in_tail_position = prev_tail;
                        self.split_sources = partially_typed.drain(..=i).flatten().collect();
                        return Ok(TypedExpr::NullLit(span));
                    }
                }
                // Second sub-pass: collect substitutions from the deferred integer-literal and empty
                // array-literal args, but ONLY for TypeVars that a non-literal arg did NOT already
                // bind (so a literal's Int32/Never default never clobbers a concrete binding — it
                // only supplies a binding when the TypeVar is otherwise unconstrained, e.g.
                // `push(emptyAcc, 1)` with no width evidence elsewhere).
                for (i, (arg, param_ty)) in args.iter().zip(params.iter()).enumerate() {
                    if matches!(arg, Expr::IntLit(_, None, _)) {
                        if let Type::TypeVar(id) = param_ty {
                            if *id != u32::MAX && !subs.contains_key(id) {
                                if let Some(typed) = &partially_typed[i] {
                                    self.collect_and_save_subs(param_ty, &typed.ty(), &mut subs);
                                }
                            }
                        }
                    }
                }
                for (i, variant) in tested_args {
                    let Some(whole) = partially_typed[i].as_ref().map(TypedExpr::ty) else { continue };
                    let wanted = apply_type_subs(&params[i], &subs);
                    let bound = !type_mentions_generic_tv(&wanted);
                    if bound && self.arg_compatible(&whole, &wanted) {
                        continue;
                    }
                    if bound && self.arg_compatible(&variant, &wanted) {
                        let typed = self.check_proven(&args[i], variant.clone(), &variant)?;
                        self.collect_and_save_subs_no_clobber(&params[i], &typed.ty(), &mut subs);
                        partially_typed[i] = Some(typed);
                    } else {
                        self.collect_and_save_subs_no_clobber(&params[i], &whole, &mut subs);
                    }
                }
                self.widen_for_other_variants(args, params, &seeds, &mut partially_typed, &mut subs)?;
                // Re-check each deferred EMPTY array literal against the now-resolved `T[]` param so
                // its element type is concrete (the codegen-representation fix). If `T` is still
                // unbound (no concrete sibling), leave it as the bottom-up `Array(Never)` and let the
                // later compatibility/empty-literal-annotation gate report it.
                for (i, (arg, param_ty)) in args.iter().zip(params.iter()).enumerate() {
                    let is_empty_array = matches!(arg, Expr::Array(elems, _, _) if elems.is_empty());
                    if is_empty_array {
                        let mut resolved = apply_type_subs(param_ty, &subs);
                        // `T = Int8[] | Null`: the unique array arm is the literal's target.
                        if let Type::Union(arms) = &resolved {
                            let mut m = arms.iter().filter(|t| matches!(t, Type::Array(_)));
                            if let (Some(t), None) = (m.next(), m.next()) {
                                resolved = t.clone();
                            }
                        }
                        if let Type::Array(_) = &resolved {
                            if !resolved.contains_type_var() && !self.reads_as_it_is(func, i, arg) {
                                if let Ok(rechecked) = self.check_expr(arg, &resolved) {
                                    self.collect_and_save_subs(param_ty, &rechecked.ty(), &mut subs);
                                    partially_typed[i] = Some(rechecked);
                                }
                            }
                        }
                    }
                }
                // A genuinely-`AnyVal` (dynamic) argument flowing into a bare-TypeVar param that a
                // CONTAINER arg already pinned to a concrete type (`push(uint8Arr, jsonVal)`,
                // `push(out: Field[], field["bytes"]…)`) must REBIND that TypeVar to `AnyVal` so the
                // call monomorphizes DYNAMICALLY: a `$AnyVal` push routes through `lin_push_dyn`, which
                // converts the boxed element into the array's runtime element slot at RUNTIME (the
                // representation the non-generic `push` used). Keeping the concrete binding instead
                // forces an unbox-coercion the monomorphized scalar-param body can't express → a
                // `box_value` on an AnyVal pointer (`zext ptr`) at codegen. Only a NON-first (item) arg
                // triggers this; the container arg keeps its concrete element type.
                for (i, param_ty) in params.iter().enumerate() {
                    if i == 0 { continue; }
                    if let Type::TypeVar(id) = param_ty {
                        if *id != u32::MAX {
                            if let Some(t) = partially_typed.get(i).and_then(|o| o.as_ref()) {
                                let is_json_item = matches!(t.ty(), Type::TypeVar(_));
                                let bound_concrete = subs.get(id).map(|b| !b.contains_type_var()).unwrap_or(false);
                                if is_json_item && bound_concrete {
                                    subs.insert(*id, Type::TypeVar(u32::MAX));
                                }
                            }
                        }
                    }
                }

                self.join_seed_with_hidden_elements(params, args, &partially_typed, &mut subs);
                let items = list_item_bindings(params, &partially_typed);
                self.keep_list_items(&items, &mut subs);

                // Second pass: infer function arguments with concrete expected types.
                // Re-apply substitutions before each arg so earlier lambda results inform later ones.
                // Type parameters only literals have fixed, so far at the literals' default type.
                let literal_bound = if partial {
                    Vec::new()
                } else {
                    literal_bound_params(args, params, &seeds, &partially_typed)
                };
                let mut widened: Vec<(Type, usize)> = Vec::new();
                // What to report, should the call fail, for a callback neither typing fits.
                let mut callback_error: Option<Diagnostic> = None;
                let mut typed_args = Vec::new();
                for (i, arg) in args.iter().enumerate() {
                    // A callback whose result is such a parameter may return a wider type than
                    // the default, which the literal then takes.
                    let widens: Vec<&LiteralBound> = match &params[i] {
                        Type::Function { ret, .. } if partially_typed[i].is_none() => {
                            literal_bound.iter().filter(|l| **ret == Type::TypeVar(l.id)).collect()
                        }
                        _ => Vec::new(),
                    };
                    if let Some(l) = widens.first() {
                        if let Some(ty) = self.widened_literal_callbacks.get(&(arg.span().start, arg.span().end)).cloned() {
                            if self.holds_literal(&ty, &args[l.at]) {
                                subs.insert(l.id, ty);
                            }
                        }
                    }
                    let before = (!widens.is_empty()).then(|| (subs.clone(), self.checker_state_snapshot()));
                    let mut typed = match partially_typed[i].take() {
                        Some(t) => t,
                        None if (narrower.is_empty() && literals.is_empty()) || self.seed_hint_only => {
                            self.type_callback_arg(i, args, params, &subs)?
                        }
                        // The expected result is only a hint: where a callback cannot be typed
                        // with it, the argument that fixes the type parameter wins.
                        None => {
                            let snap = self.checker_state_snapshot();
                            // Calls inside this attempt do not try twice themselves, or nested
                            // failures would double the work at every level.
                            self.seed_hint_only = true;
                            let seeded_attempt = self.type_callback_arg(i, args, params, &subs);
                            self.seed_hint_only = false;
                            // A callback whose result the hint does not take has not been typed
                            // with it either.
                            let takes = |checker: &Self, t: &TypedExpr, subs: &std::collections::HashMap<u32, Type>| {
                                checker.arg_compatible(&t.ty(), &apply_type_subs(&params[i], subs))
                            };
                            match seeded_attempt {
                                Ok(typed) if takes(self, &typed, &subs) => typed,
                                first => {
                                    self.restore_checker_state(snap);
                                    let mut fixed = subs.clone();
                                    for &(id, at) in &literals {
                                        if let Some(ty) = self.literal_seed_type(&args[at], &seeds[&id]) {
                                            fixed.insert(id, ty);
                                        }
                                    }
                                    fixed.extend(narrower.clone());
                                    let snap = self.checker_state_snapshot();
                                    match self.type_callback_arg(i, args, params, &fixed) {
                                        Ok(typed) if takes(self, &typed, &fixed) => {
                                            subs = fixed;
                                            narrower.clear();
                                            // The literals were typed against the whole union.
                                            for &(id, at) in &literals {
                                                if let Some(ty) = subs.get(&id) {
                                                    typed_args[at] = self.check_expr(&args[at], &ty.clone())?;
                                                }
                                            }
                                            literals.clear();
                                            typed
                                        }
                                        // Neither typing works: report the one that got further,
                                        // which is the later error, or a whole typing over none.
                                        second => {
                                            self.restore_checker_state(snap);
                                            let error = match (second, &first) {
                                                (Err(e), Err(first)) if first.span.start > e.span.start => first.clone(),
                                                (Err(e), _) => e,
                                                (Ok(typed), _) => self.callback_result_error(i, args, params, &fixed, &typed),
                                            };
                                            if first.is_err() {
                                                return Err(error);
                                            }
                                            // The first typing may yet fit, once its result has
                                            // rebound the type parameter.
                                            callback_error = Some(error);
                                            self.type_callback_arg(i, args, params, &subs)?
                                        }
                                    }
                                }
                            }
                        }
                    };
                    // Collect substitutions from function args too (e.g. lambda return types).
                    // A bare integer literal flowing into a TypeVar param must NOT clobber a binding
                    // already established for that TypeVar (its Int32 default would override a
                    // concrete width — the `append(uint8Arr, 221)` literal-width split). Mirror the
                    // first-pass deferral: skip re-collecting a literal's Int32 once the slot is bound.
                    let literal_into_bound_tv = matches!(arg, Expr::IntLit(_, None, _))
                        && matches!(&params[i], Type::TypeVar(id) if *id != u32::MAX && subs.contains_key(id));
                    // An empty `{}` into a generic `{ K: V }` param stays deferred (ADR-026): it
                    // must not seed `K`/`V` here either (see `defer_empty_object_map_sub`).
                    let empty_object_into_generic_map =
                        matches!(empty_literal_kind(arg), Some(super::helpers::EmptyLiteralKind::Object))
                            && super::helpers::is_generic_keyed_map(&params[i]);
                    if !literal_into_bound_tv && !empty_object_into_generic_map {
                        if i == 0 {
                            self.collect_and_save_subs(&params[i], &typed.ty(), &mut subs);
                        } else {
                            self.collect_and_save_subs_no_clobber(&params[i], &typed.ty(), &mut subs);
                        }
                        self.keep_list_items(&items, &mut subs);
                    }
                    if let (Some(l), Some((old_subs, snap))) = (widens.first(), before) {
                        let result = subs[&l.id].clone();
                        if result != l.default
                            && !self.arg_compatible(&typed.ty(), &apply_type_subs(&params[i], &subs))
                            && !result.contains_type_var()
                            && self.holds_literal(&result, &args[l.at])
                        {
                            self.restore_checker_state(snap.clone());
                            let mut wide = old_subs.clone();
                            wide.insert(l.id, result.clone());
                            let retyped = self.type_callback_arg(i, args, params, &wide).ok().filter(|t| {
                                self.arg_compatible(&t.ty(), &apply_type_subs(&params[i], &wide))
                            });
                            match retyped {
                                Some(t) => {
                                    typed = t;
                                    subs = wide;
                                    self.widened_literal_callbacks.insert((arg.span().start, arg.span().end), result);
                                }
                                // Keep the first typing, so its error is the one reported.
                                None => {
                                    self.restore_checker_state(snap);
                                    typed = self.type_callback_arg(i, args, params, &old_subs)?;
                                }
                            }
                        }
                        if subs[&l.id] != l.default {
                            widened.extend(literal_bound.iter().filter(|m| m.id == l.id).map(|m| (subs[&l.id].clone(), m.at)));
                        }
                    }
                    typed_args.push(typed);
                }
                for (ty, at) in widened {
                    if self.holds_literal(&ty, &args[at]) {
                        typed_args[at] = self.check_expr(&args[at], &ty)?;
                    }
                }
                self.in_tail_position = prev_tail;

                // A bare `AnyVal` argument against a generic tuple param binds its still
                // unbound type parameters to `AnyVal`, AFTER every other argument (ADR-017).
                for (p, a) in params.iter().zip(typed_args.iter()) {
                    weak_anyval_bind(p, &a.ty(), &mut subs);
                }
                if matches!(&typed_func, TypedExpr::LocalGet { slot, .. } if self.std_push_slots.contains(slot)) {
                    let arg_tys: Vec<Type> = typed_args.iter().map(|a| a.ty()).collect();
                    super::helpers::dynamic_container_record_item_bind(&params, &arg_tys, &mut subs);
                }

                // Omitted optional argument carrying a type-parameter default (`default: D = null`):
                // an omitted optional arg is filled from its default value, so its type parameter
                // must be bound by that default's type — exactly as if the caller had written it.
                // The supplied-arg loop above never visited the omitted params, so a bare
                // type-parameter `D` would otherwise stay an UNBOUND `TypeVar` in the return type
                // `T | D`, which `apply_type_subs` leaves free and `arg_compatible` then treats
                // permissively — unsoundly letting `arr.at(i)` satisfy a bare `T` context.
                //
                // The defaults declared on generic params in the stdlib are all `null` (`D = null`);
                // a generic param has no other spellable defaulting value (a concrete literal would
                // pin `D` away from the element type and defeat the unified `T | D` shape). We
                // therefore bind any omitted optional param whose declared type is an unbound,
                // non-sentinel type-parameter `TypeVar` to `Null`, modelling the omitted `= null`.
                // This is the missing inference that makes `arr.at(i)` soundly `T | Null` while
                // `arr.at(i, 0)` stays `T | Int32`. Concrete-typed optional params (e.g.
                // `pad: String = " "`) are unaffected — their type is not a bare `TypeVar`.
                if !partial && typed_args.len() < params.len() {
                    for param_ty in &params[typed_args.len()..] {
                        if let Type::TypeVar(id) = param_ty {
                            let is_sentinel = *id == u32::MAX || self.is_numeric_tv(*id);
                            if !is_sentinel && !subs.contains_key(id) {
                                subs.insert(*id, Type::Null);
                            }
                        }
                    }
                }

                if !self.lenient_json {
                    self.fix_type_params_of_anyval_args(func, params, &mut typed_args, &mut subs);
                }

                // Deferred EMPTY `{}` literals into a generic `{ K: V }` param (ADR-026): fall back to
                // `K = String, V = AnyVal` only for a type parameter NO other argument bound, then
                // re-type the literal AS the resolved map, so it is allocated with the right key kind
                // (an `{ Int32: V }` param gets an Int map, not a String one). Runs for a partial
                // application too (`put({},)`), over the supplied prefix.
                for (i, (arg, param_ty)) in args.iter().zip(params.iter()).enumerate() {
                    if i >= typed_args.len() { break; }
                    let is_empty_obj = matches!(
                        empty_literal_kind(arg),
                        Some(super::helpers::EmptyLiteralKind::Object)
                    );
                    if !is_empty_obj || !super::helpers::is_generic_keyed_map(param_ty) {
                        continue;
                    }
                    if let Type::Map { key, value, .. } = param_ty {
                        if let Type::TypeVar(kid) = key.as_ref() {
                            subs.entry(*kid).or_insert(Type::Str);
                        }
                        if let Type::TypeVar(vid) = value.as_ref() {
                            if *vid != u32::MAX {
                                subs.entry(*vid).or_insert(Type::TypeVar(u32::MAX));
                            }
                        }
                    }
                    let resolved = apply_type_subs(param_ty, &subs);
                    // With `{}` no longer pinning `K`, another argument may bind it to a type that
                    // is not a map key (`h({}, 1.5, …)`, `put({}, [1, 2], …)`). Enforce resolve.rs's
                    // index-signature key rule: String (or a string literal) or an integer type.
                    if let Type::Map { key, .. } = &resolved {
                        let key_ok = key.is_string_ish()
                            || key.is_integer()
                            || matches!(key.as_ref(), Type::IntLit(_))
                            || matches!(key.as_ref(), Type::TypeVar(_));
                        if !key_ok {
                            return Err(Diagnostic::error(
                                args[i].span(),
                                format!(
                                    "Argument {} `{{}}` would be a map keyed by {}, but a map key must be String or an integer type",
                                    i + 1,
                                    key
                                ),
                            ));
                        }
                    }
                    if !super::expr::type_mentions_generic_tv(&resolved) && !self.reads_as_it_is(func, i, arg) {
                        let snap = self.checker_state_snapshot();
                        match self.check_expr(arg, &resolved) {
                            Ok(rechecked) => typed_args[i] = rechecked,
                            Err(e) => {
                                self.restore_checker_state(snap);
                                return Err(e);
                            }
                        }
                    }
                }

                // Deferred empty `[]` into a generic param (#113): only now, after siblings AND
                // callbacks had their say, fall back to the literal's bottom-up type for any
                // type variable still unbound.
                for (i, (arg, param_ty)) in args.iter().zip(params.iter()).enumerate() {
                    if matches!(arg, Expr::Array(elems, _, _) if elems.is_empty())
                        && !matches!(param_ty, Type::Array(e) if matches!(**e, Type::TypeVar(id) if id != u32::MAX))
                        && super::expr::type_mentions_generic_tv(&apply_type_subs(param_ty, &subs))
                    {
                        if let Some(t) = typed_args.get(i) {
                            self.collect_and_save_subs_no_clobber(param_ty, &t.ty(), &mut subs);
                        }
                    }
                }

                let poly_rec_own_ids: Option<Vec<u32>> = match func {
                    Expr::Ident(n, _) => self.env.lookup(n).and_then(|info| {
                        self.current_fn_self_slots.iter().rev().find(|(s, _)| *s == info.slot).map(|(_, ids)| ids.clone())
                    }),
                    _ => None,
                };
                // A RIGID type parameter of an enclosing generic body is not the callee's to bind
                // unless the call re-instantiates the callee's own parameters (polymorphic
                // recursion, below): a nested non-generic helper `(y: T, …) => …` takes that
                // body's `T` itself, so `inner(1, …)` must check `1` against the rigid `T`.
                subs.retain(|id, _| {
                    !crate::compat::is_rigid_type_param(*id)
                        || poly_rec_own_ids.as_ref().is_some_and(|own| own.contains(id))
                });

                // a hidden record-bounded parameter binds to the argument's
                // record type only when that type has every declared field at the identical type;
                // otherwise it is instantiated at exactly the declared fields (the argument is then
                // converted like any value flowing into a closed record type).
                for p in params.iter() {
                    if let Some(id) = &crate::compat::hidden_leaf_id(p) {
                        if crate::compat::is_rigid_type_param(*id) && !poly_rec_own_ids.as_ref().is_some_and(|own| own.contains(id)) { continue; }
                        if let Some(Type::Object { fields: mut bf, .. }) = crate::compat::record_bound(*id) {
                            for field in bf.values_mut() {
                                *field = apply_type_subs(field, &subs);
                            }
                            let ok = match subs.get(id) {
                                None => false,
                                Some(t) => {
                                    let cand = self.expand_named_aliases(t);
                                    let r = crate::compat::record_instance(bf.clone().into(), &cand, Some(&self.env), !matches!(p, Type::TypeVar(_)));
                                    !matches!(&r, Type::Object { fields, .. } if *fields == bf) || matches!(cand, Type::Object { ref fields, sealed: true, .. } if *fields == bf)
                                }
                            };
                            if !ok {
                                subs.insert(*id, Type::object_sealing(bf.into()));
                            }
                        }
                    }
                }

                // a function passed BY NAME whose own parameter is a hidden
                // record-bounded type parameter is instantiated at the type the callee calls it with.
                {
                    let mut qmap: std::collections::HashMap<u32, Type> = std::collections::HashMap::new();
                    for (p, a) in params.iter().zip(typed_args.iter()) {
                        if let (Type::Function { params: pp, .. }, Type::Function { params: ap, .. }) = (p, &a.ty()) {
                            for (ppj, apj) in pp.iter().zip(ap.iter()) {
                                if let Type::TypeVar(q) = apj {
                                    if crate::compat::is_rigid_type_param(*q) { continue; }
                                    if let Some(Type::Object { fields: bf, .. }) = crate::compat::record_bound(*q) {
                                        let want = self.expand_named_aliases(&apply_type_subs(ppj, &subs));
                                        let ok = matches!(&want, Type::Object { fields: af, sealed: true, .. } if bf.iter().all(|(k, t)| af.get(k).is_some_and(|u| format!("{:?}", u.erase_lambda_sets()) == format!("{:?}", t.erase_lambda_sets()))));
                                        qmap.entry(*q).or_insert(if ok { apply_type_subs(ppj, &subs) } else { Type::object_sealing(bf.into()) });
                                    }
                                }
                            }
                        }
                    }
                    if !qmap.is_empty() {
                        for (_, t) in subs.iter_mut() {
                            *t = apply_type_subs(t, &qmap);
                        }
                    }
                }

                // Re-apply substitutions (may have new entries from lambda args).
                let concrete_params: Vec<Type> = params.iter()
                    .map(|p| apply_type_subs(p, &subs))
                    .collect();

                // Spec §21: a suffixless integer literal takes its context type. When an
                // argument is a bare integer literal and the parameter has a concrete integer
                // type T, re-type the literal at width T (if it fits) so it satisfies the
                // parameter. This lets e.g. `toUInt8(255)` or `f32FromBits(0x40600000)` pass
                // even when the parameter is a wider/unsigned integer than the Int32 default.
                for (i, param_ty) in concrete_params.iter().enumerate() {
                    if i >= typed_args.len() { break; }
                    if let TypedExpr::IntLit(v, _, lit_span) = &typed_args[i] {
                        if let Some((lo, hi)) = integer_range(param_ty) {
                            let (v, lit_span) = (*v, *lit_span);
                            // For an unsigned target, a literal above i64::MAX is stored as a
                            // negative bit pattern — also accept its unsigned reinterpretation.
                            let signed = v as i128;
                            // (never into a signed type, where those bits are another number).
                            let above_i64 = v < 0 && param_ty.is_signed() && matches!(typed_args[i].ty(), Type::UInt64);
                            let fits = (!above_i64 && signed >= lo && signed <= hi)
                                || (!param_ty.is_signed() && {
                                    let unsigned = (v as u64) as i128;
                                    unsigned >= lo && unsigned <= hi
                                });
                            if fits {
                                typed_args[i] = TypedExpr::IntLit(v, param_ty.clone(), lit_span);
                            }
                        }
                    }
                    // Spec §21, float counterpart: a suffixless float literal infers to `Float64`
                    // by default but takes its context type. When an argument is a bare float
                    // literal and the parameter is `Float32`, re-type the literal at `Float32` so
                    // it satisfies the parameter (mirrors the integer-literal re-typing above).
                    if let TypedExpr::FloatLit(v, ty, lit_span) = &typed_args[i] {
                        if matches!(param_ty, Type::Float32) && matches!(ty, Type::Float64) && (*v as f32).is_finite() {
                            typed_args[i] = TypedExpr::FloatLit(*v, Type::Float32, *lit_span);
                        }
                    }
                    // A literal the parameter does not take at its default type is checked
                    // against it as a declared `val` checks it (`"on"` for `"on" | Int32`).
                    if is_unfixed_literal(&args[i])
                        && !param_ty.contains_type_var()
                        && !self.arg_compatible(&typed_args[i].ty(), param_ty)
                    {
                        if let Ok(literal) = self.check_expr(&args[i], param_ty) {
                            typed_args[i] = literal;
                        }
                    }
                }

                // Enforce the NUMERIC bound (ADR-008, reversed). A `Number` parameter resolved to a
                // numerically-constrained generic TypeVar; at this call site it is being bound to the
                // argument's concrete family. That family must be numeric (an `Int*`/`UInt*`/`Float*`),
                // OR another numeric-constrained / unconstrained generic TypeVar (the bound flows on to
                // the outer specialization). A `String`/`Bool`/`Object`/array/`AnyVal` argument is a
                // compile error — caught HERE rather than via `arg_compatible`, which would otherwise
                // accept any type into a bare TypeVar param.
                for (i, param_ty) in params.iter().enumerate() {
                    if i >= typed_args.len() { break; }
                    if let Type::TypeVar(id) = param_ty {
                        if self.is_numeric_tv(*id) {
                            let arg_ty = typed_args[i].ty();
                            if !arg_satisfies_numeric_bound(&arg_ty) {
                                return Err(Diagnostic::error(
                                    args[i].span(),
                                    format!(
                                        "Argument {} has type {}, expected a numeric type (Number)",
                                        i + 1,
                                        arg_ty
                                    ),
                                ).with_help(
                                    "a `Number` parameter accepts any numeric family (Int8…Float64), \
                                     or a dynamic `Json` value (decoded as Int32, unchecked — use \
                                     `Int32.fromJson(v)` for a validated decode)".to_string()
                                ));
                            }
                        }
                    }
                }

                // Last-resort typing for an EMPTY `{}` / `[]` argument of a GENERIC param (ADR-012
                // amendment). After ALL other inference — siblings, int-literal defaults, the
                // expected-result seed, and every callback (whose annotations bind the shared type
                // parameter, e.g. `reduce({}, (acc: { String: Int32 }, x) => …)` binds `U`) — a
                // literal still carrying its degenerate bottom-up type (`Array(Never)` / an empty
                // record) is re-checked against the param's now-resolved type. It never retargets
                // or overrides a binding: it only adopts the type the call already settled on.
                // `[]` is always re-checked (an `Array(Never)` seed against a concrete `Int64[]`
                // splits the representation); `{}` only when its empty-record typing does not
                // already fit (so a `{}` record accumulator keeps its existing typing).
                self.retype_degenerate_empty_literal_args(args, params, &concrete_params, &subs, &mut typed_args);

                // Contextual integer widening (ADR-019): an arithmetic argument bound for a wider /
                // signed integer param computes in the param's type, not at the operands' width.
                // EXCEPT for arguments to the std/number numeric CAST functions (`toUInt8`..`toUInt64`,
                // `toInt8`..`toInt64`, `toFloat32/64`): a cast asks for the value of its argument at
                // the argument's own width. Identified by resolved import origin, not by width.
                let is_cast = self.callee_is_numeric_cast(func);
                for (i, param_ty) in concrete_params.iter().enumerate() {
                    if param_ty.is_integer() && !is_cast && i < typed_args.len() && typed_args[i].ty().is_integer() {
                        let a = std::mem::replace(&mut typed_args[i], TypedExpr::NullLit(args[i].span()));
                        typed_args[i] = Self::widen_arith_to(a, param_ty);
                    }
                }
                // A cast argument whose type is still a generic `Number` var (generic body) is pinned
                // with an identity coercion so the monomorphizer (which re-applies ADR-019 once types
                // are concrete) recognises it as a cast argument and leaves it narrow.
                if is_cast {
                    for i in 0..typed_args.len() {
                        let numeric_tv = matches!(typed_args[i].ty(), Type::TypeVar(id) if self.is_numeric_tv(id));
                        if numeric_tv && matches!(typed_args[i], TypedExpr::BinaryOp { .. }) {
                            let a = std::mem::replace(&mut typed_args[i], TypedExpr::NullLit(args[i].span()));
                            let ty = a.ty();
                            typed_args[i] = TypedExpr::Coerce { span: a.span(), from: ty.clone(), to: ty, expr: Box::new(a) };
                        }
                    }
                }
                // A suffixless numeric literal argument bound for a UNION param takes the union's
                // numeric member type (spec §21), so the boxed tag matches the static member.
                for (i, param_ty) in concrete_params.iter().enumerate() {
                    if i < typed_args.len() && i < args.len() {
                        if let Some(t) = super::helpers::union_numeric_literal(&args[i], param_ty) {
                            typed_args[i] = t;
                        }
                    }
                }
                if let Some(d) = Self::hidden_param_join_conflict(params, &typed_args, args) {
                    return Err(d);
                }
                // Check argument compatibility against concrete params.
                //
                // ONE carve-out: a STREAMISH ARGUMENT flowing into a STREAM-ACCEPTING param. A
                // stream source intrinsic returns `Stream<T> | Error` (the fault-propagation shape),
                // and the stdlib stream adapters/combinators declare their stream params as either
                // `Stream` (e.g. `gzip = (s: Stream)`, `readText = (s: Stream)`) or the `AnyVal`
                // wildcard (e.g. `concat = (a: AnyVal, b: AnyVal)`). `arg_compatible` does NOT accept a
                // `Stream<T>` (nor `Stream<T> | Error`) against either: a Stream must never widen to
                // `AnyVal` (compat.rs), and the `| Error` arm fails the union all-arms rule against a
                // bare `Stream<U>`. Compatibility/consumption for stream arguments is instead governed
                // by the dedicated streamish logic (`streamish_combinator_ret`,
                // `consume_definite_stream_args`). Stream pipelines are written almost exclusively in
                // dot form (`readStream(f).readText()`); after the Cluster-3 desugar they flow through
                // THIS prefix loop, so the carve-out lives here (one place, applied to both call
                // forms) — see docs/COMPILER_COHERENCE.md. STRUCTURAL gate (no stdlib name list): it
                // covers std/iter, std/stream, std/archive AND std/compress uniformly, including
                // `concat`'s SECOND stream arg. A non-stream argument is NOT streamish, so it is still
                // checked exactly as before; and a stream flowing into a genuinely non-stream-accepting
                // param is still rejected.
                // POLYMORPHIC RECURSION (#525 re-review): a direct self-recursive call
                // re-instantiates the generic's OWN type parameters — `depth(if n > 2 then x else
                // null, n - 1)` inside `<T>(x: T, …)` instantiates `T = T | Null`, and `nest([x],
                // …)` instantiates `T = T[]`. The callee's `T` is a slot to bind, not a concrete
                // target, so the rigid rule (ADR-022) must not fire for it, exactly as it does not
                // for a call of some OTHER generic (whose parameter ids are not rigid here). The
                // suspension covers only the compatibility checks below — the arguments were
                // already typed above, so a rigid misuse INSIDE an argument is still reported.
                // The call is matched on the BINDING (its env slot is one of the enclosing
                // generic functions being checked), not the name: a call from inside a lambda in
                // the body (`[x].map(y => nest([y], n - 1))`) still qualifies, and a parameter or
                // nested function that merely shares the enclosing function's name does not.
                //
                // Only the CALLEE's OWN quantified parameters are suspended, and only for an
                // argument whose parameter mentions one: `t(x, x)` into `(x: T, n: Int32)` still
                // rejects `T` into `Int32`, and a nested non-generic helper whose parameter is the
                // enclosing function's `T` does not re-instantiate it.
                for (i, arg_expr) in args.iter().enumerate().take(concrete_params.len()) {
                    if let (Expr::Ident(name, _), Some(TypedExpr::LocalGet { slot, ty, span })) = (arg_expr, typed_args.get(i)) {
                        if let Some(view) = self.whole_value_view(name, ty, &concrete_params[i]) {
                            typed_args[i] = TypedExpr::LocalGet { slot: *slot, ty: view, span: *span };
                        } else {
                            let (ty, span) = (ty.clone(), *span);
                            self.note_dropped_whole_use(name, span, &ty, &concrete_params[i]);
                        }
                    }
                }
                self.solve_passed_functions(args, &mut typed_args, &concrete_params);
                self.check_passed_open_functions(args, &typed_args, params, &subs)?;
                // Literals accepted only because they are fresh, to be rebuilt at the parameter's type.
                let mut proven_args = Vec::new();
                let mut narrow_literals: Vec<(usize, Type)> = Vec::new();
                for (i, (arg, param_ty)) in
                    typed_args.iter().zip(concrete_params.iter()).enumerate()
                {
                    let _poly_rec = poly_rec_own_ids.as_ref().and_then(|own| {
                        let mut ids = Vec::new();
                        crate::compat::rigid_ids_in(param_ty, &mut ids);
                        ids.retain(|id| own.contains(id));
                        crate::compat::RigidSuspend::many(&ids)
                    });
                    let arg_ty = arg.ty();
                    let declared_param;
                    let param_ty = match params.get(i).filter(|p| matches!(p, Type::TypeVar(_))).and_then(crate::compat::hidden_view) {
                        Some(b) => {
                            declared_param = b;
                            &declared_param
                        }
                        None => param_ty,
                    };
                    if super::expr::type_is_streamish(&arg_ty) && param_accepts_stream(param_ty) {
                        continue;
                    }
                    // A record / `AnyVal` into a generic-keyed `{ K: V }` param (ADR-026). It is
                    // admitted ONLY by std/object's read-only `keys`/`values`/`entries` wrappers,
                    // whose `K`/`V` occur nowhere else in the params, so the value is read through a
                    // `String`-keyed copy (`lin_to_map`) with `K = String, V = AnyVal`. A user generic
                    // could bind `V` from another argument (`<K, V>(m: { K: V }, d: V)`) and read a
                    // record field at the wrong type, so it is rejected — a record is not a map.
                    // A bare empty `{}` literal is an empty map (no fields to misread) and keeps
                    // its pre-ADR-026 acceptance.
                    if super::helpers::is_generic_keyed_map(&params[i])
                        && (matches!(arg_ty, Type::Object { .. }) || arg_ty.is_any_val())
                    {
                        if self.callee_reads_object_as_map(&typed_func)
                            || matches!(empty_literal_kind(&args[i]), Some(_) if matches!(arg_ty, Type::Object { .. }))
                        {
                            // `values` / `entries` hand a record's fields back as `AnyVal`.
                            if !self.callee_is_stdlib_observer(func)
                                && !matches!(func, Expr::Ident(n, _) if self.import_origins.get(n).is_some_and(|(_, e)| e == "keys"))
                                && super::super::compat::contains_function(&arg_ty, Some(&self.env), 0)
                            {
                                self.widen_into_any(&arg_ty, args[i].span());
                            }
                            continue;
                        }
                        return Err(Diagnostic::error(
                            args[i].span(),
                            format!(
                                "Argument {} has type {}, expected a map (an index-signature map value), not a record or AnyVal value",
                                i + 1,
                                arg_ty
                            ),
                        )
                        .with_help(
                            "a record / AnyVal value is not a map; only a direct call of std/object's keys/values/entries accepts one — pass a typed `{ String: T }` map instead".to_string(),
                        ));
                    }
                    if param_ty.is_any_val()
                        && (super::super::compat::contains_function(&arg_ty, Some(&self.env), 0)
                            || !super::super::compat::rigid_params_in(&arg_ty).is_empty())
                        && self.callee_is_stdlib_observer(func)
                    {
                        continue;
                    }
                    if let Some(proven) = self.proven_as(&args[i], param_ty) {
                        proven_args.push((i, proven, param_ty.clone()));
                        continue;
                    }
                    if self.is_converted_read(&args[i], param_ty) {
                        narrow_literals.push((i, param_ty.clone()));
                        continue;
                    }
                    // `push`/`set` only write through their list, so an `AnyVal` holding one needs no
                    // check when the other argument names the element type.
                    if i == 0 && arg_ty.is_any_val() && self.callee_is_std_list_writer(func) {
                        if let Some(stored) = typed_args.last() {
                            let (ty, at) = (stored.ty(), stored.span());
                            self.widen_into_any(&ty, at);
                        }
                        continue;
                    }
                    if !self.fresh_arg_compatible(&args[i], &arg_ty, param_ty) {
                        if let Some(error) = callback_error.take() {
                            return Err(error);
                        }
                        if let Some(error) = self.later_function_mismatch(i, params, args, &typed_args) {
                            return Err(error);
                        }
                        // A literal the parameter's type cannot hold is refused by name.
                        let too_wide = matches!(&args[i], Expr::IntLit(v, Some(lin_common::NumSuffix::U64), _) if *v < 0)
                            && param_ty.is_signed();
                        let too_large = matches!(&args[i], Expr::FloatLit(v, None, _) if (*v as f32).is_infinite())
                            && matches!(param_ty, Type::Float32);
                        if too_wide || too_large {
                            self.check_expr(&args[i], param_ty)?;
                        }
                        let arg_ty = crate::compat::declared_object_type(&arg_ty);
                        // When the argument is a bare empty literal (`{}` / `[]`) that failed to
                        // get a contextual type and collapsed to a degenerate `Object{}` /
                        // `Array(Never)`, the real issue is that the type cannot be inferred —
                        // the ADR-012 empty-literal annotation requirement. Emit the actionable
                        // "add a type annotation" diagnostic at the `{}` / `[]` span rather than
                        // a generic argument-mismatch error pointing at an unrelated enclosing call.
                        if let Some(kind) = empty_literal_kind(&args[i]) {
                            return Err(Diagnostic::error(args[i].span(), kind.message()));
                        }
                        let mut msg = format!(
                            "Argument {} has type {}, expected {}",
                            i + 1,
                            crate::compat::alias_display_type(&arg_ty, &self.env),
                            crate::compat::alias_display_type(param_ty, &self.env)
                        );
                        if let Some(breakdown) = self.explain_mismatch(&arg_ty, param_ty) {
                            msg.push_str(&breakdown);
                        }
                        if let Some(cast) = self.number_cast_mismatch(func, &arg_ty) {
                            msg = cast;
                        }
                        let mut diag = self.with_rigid_type_param_help(Diagnostic::error(args[i].span(), msg), &arg_ty, param_ty);
                        if let Some(help) = self.val_tuple_help(&args[i], param_ty, &arg_ty) {
                            diag = diag.with_help(help);
                        }
                        if arg_ty.is_any_val() && !matches!(param_ty, Type::Function { .. }) {
                            diag = diag.with_help(self.any_val_argument_help(param_ty));
                        }
                        if let (Type::Function { ret: vr, .. }, Type::Function { ret: tr, .. }) = (&arg_ty, param_ty) {
                            if matches!(tr.as_ref(), Type::Array(_))
                                && !matches!(vr.as_ref(), Type::Array(_) | Type::FixedArray(_))
                                && matches!(func, Expr::Ident(n, _) if n == "flatMap")
                            {
                                diag = diag.with_help("flatMap's callback must return an array; use map to return a single value".to_string());
                            }
                        }
                        return Err(diag);
                    }
                    if matches!(args[i], Expr::Array(..))
                        && !self.arg_compatible(&arg_ty, param_ty)
                        && !super::expr::type_mentions_generic_tv(param_ty)
                    {
                        narrow_literals.push((i, param_ty.clone()));
                    }
                }

                for (i, proven, param_ty) in proven_args {
                    typed_args[i] = self.check_proven(&args[i], proven, &param_ty)?;
                }

                for (i, param_ty) in narrow_literals {
                    typed_args[i] = self.check_expr(&args[i], &param_ty)?;
                }

                // Mixed numeric families in ONE call of a `Number`-returning function (e.g.
                // `(a:Number,b:Number)=>a+b` at `add(10, 2.5)`) ARE supported (ADR-008, reversed):
                // monomorphization specializes `add$Int32_Float64` and re-widens the arithmetic
                // result to the same family the concrete `(a:Int32,b:Float64)` equivalent produces
                // (Float64 here). No guard — the previous reject was a workaround for a codegen ABI
                // mismatch (frozen-result-type) now fixed in `lin-ir::monomorphize`.

                // Expand any `Named` type-alias in the resolved return type against the (now
                // fully-resolved) env. A forward-declared function signature can carry an
                // UNRESOLVED `Named("R")` return when `R`'s alias body was still the placeholder at
                // forward-declaration time (mutual recursion: `f`/`g` are forward-declared before
                // either alias body is resolved). Leaving the call result as `Named("R")` while the
                // sibling actually returns a structural SEALED `{…}` makes the `if`-merge box the
                // packed sealed value as an opaque union and later read it back with `lin_unbox_ptr`
                // → packed-pointer-as-box → segfault. Expanding yields the SAME structural shape the
                // sibling's body produces, so every repr decision agrees.
                //
                // SCOPE: skip a DIRECT SELF-recursive call in TAIL position. Such a call is
                // TAIL-call-optimized (CLAUDE.md / PERFORMANCE.md § Tail calls: a direct self tail call becomes a
                // back-edge), so its return value is never read cross-frame — the value flows
                // straight into the next iteration's param slot, never through a record-shaped
                // coercion. Keeping the `Named` result there preserves the Stage-4 escape analysis's
                // stack-allocation of a TCO-loop accumulator record (`test_sealed_stack_tco_loop_*`):
                // the representation boundary at the boxed-union `if`-merge is what lets the
                // per-iteration fresh record stay stack-resident. EVERY other call — a self-call in
                // NON-tail position (its result is read in-frame, e.g. `val p = f(n-1); p["v"]`) or
                // any cross-function call (mutual recursion) — must expand, since the returned record
                // IS read and must agree on the packed representation.
                let is_self_tail_call = prev_tail
                    && matches!(func, Expr::Ident(n, _) if Some(n.as_str()) == self.current_function.as_deref());
                let concrete_ret = if is_self_tail_call {
                    apply_type_subs(ret, &subs)
                } else {
                    self.expand_named_aliases(&apply_type_subs(ret, &subs))
                };
                // A promise of a promise is the promise of the inner value: `async` flattens at runtime, so an `await`
                // of it yields the inner value, not another promise (#865).
                let concrete_ret = if matches!(func, Expr::Ident(n, _) if self.std_async_export(n) == "async" || n == "lin_async") {
                    flatten_nested_promise(concrete_ret)
                } else {
                    concrete_ret
                };
                let required = *required;

                let result_type = if partial {
                    // Explicit partial application (`f(x,)`): return a function awaiting
                    // the remaining parameters, preserving how many of those are still
                    // required. A trailing comma on a fully-supplied arg list is just a
                    // full call.
                    if typed_args.len() < params.len() {
                        let remaining_params = concrete_params[typed_args.len()..].to_vec();
                        let remaining_required = required.saturating_sub(typed_args.len());
                        Type::Function {
                            params: remaining_params,
                            ret: Box::new(concrete_ret),
                            required: remaining_required,
                            lset: crate::types::LambdaSet::Top,
                            opaque: false,
                        }
                    } else {
                        concrete_ret
                    }
                } else {
                    // Default-fill semantics: omitting trailing optional arguments fills
                    // them from their defaults and calls now. Supplying fewer than the
                    // required count is an error (use a trailing comma to curry instead).
                    if typed_args.len() < required {
                        let optional = params.len() - required;
                        let help = if optional == 0 {
                            format!(
                                "this function takes {} argument{} — to partially apply, add a trailing comma: f(x,)",
                                params.len(),
                                if params.len() == 1 { "" } else { "s" },
                            )
                        } else {
                            format!(
                                "this function takes {} required and {} optional argument{} — to partially apply, add a trailing comma: f(x,)",
                                required,
                                optional,
                                if optional == 1 { "" } else { "s" },
                            )
                        };
                        return Err(Diagnostic::error(
                            span,
                            format!(
                                "Too few arguments: expected at least {}, got {}",
                                required,
                                typed_args.len()
                            ),
                        ).with_help(help));
                    }
                    concrete_ret
                };
                // `push` and `set` check each store themselves: the list they write is not converted.
                if !self.lenient_json && self.callee_is_std_list_writer(func) {
                    if let (Some(arg), Some(param)) = (typed_args.last_mut(), params.last()) {
                        let value = std::mem::replace(arg, TypedExpr::NullLit(span));
                        let element = apply_type_subs(param, &subs);
                        let value = self.enter_written_union(value, &element);
                        *arg = Self::taking_whole_numbers(value, &element);
                    }
                } else if !self.lenient_json {
                    for (i, (arg, param)) in typed_args.iter_mut().zip(params).enumerate() {
                        if args.get(i).is_some_and(|source| self.reads_as_it_is(func, i, source)) {
                            if arg.ty().is_any_val() && matches!(param, Type::Map { .. }) {
                                let value = std::mem::replace(arg, TypedExpr::NullLit(span));
                                let (from, to) = (value.ty(), Type::unchecked_any_val());
                                *arg = TypedExpr::Coerce { span: value.span(), expr: Box::new(value), from, to };
                            }
                            continue;
                        }
                        let generic = param.contains_generic_var();
                        let param = crate::zonk::zonk_type(&apply_type_subs(param, &subs), &self.solved_type_vars);
                        let param = crate::compat::with_record_bounds(&param);
                        // The body's own type parameters are settled types here; unsolved ones are not.
                        if !param.contains_generic_var() || !crate::compat::contains_free_type_var(&param) {
                            let mut value = std::mem::replace(arg, TypedExpr::NullLit(span));
                            // A generic callee's parameter is written only once its type parameters
                            // are bound; its literal callbacks were typed against the bound one.
                            if !generic || !matches!(value, TypedExpr::Function { .. }) && !param.contains_type_var() {
                                value = self.enter_written_union(value, &param);
                            }
                            *arg = if generic && !self.callee_compares_by_equality(func) && !self.callee_reads_any_kind(func, i, &param) {
                                self.convert_anyval_argument(value, &param)?
                            } else {
                                self.settle_anyval(value, &param)?
                            };
                        }
                    }
                }
                (typed_args, result_type)
            }
            _ => {
                // Unknown or non-function type — infer all args without type guidance.
                let mut typed_args = Vec::new();
                for arg in args {
                    typed_args.push(self.infer_expr(arg)?);
                }
                self.in_tail_position = prev_tail;
                if let Type::TypeVar(id) = func_ty {
                    if crate::compat::is_rigid_type_param(id) {
                        let name = crate::compat::rigid_type_param_name(id).unwrap_or_default();
                        return Err(Diagnostic::error(
                            span,
                            format!("Cannot call a value of type `{name}`, a type parameter of this generic function that can be any type"),
                        )
                        .with_help(format!("take a function parameter instead, e.g. `f: ({name}) => U`")));
                    }
                }
                // An `AnyVal` cannot hold a function. In a generic body it may be a read of a `T`,
                // which can; a call of anything else it reads is a run-time fault.
                let anyval = func_ty.is_any_val()
                    && !crate::compat::in_generic_fn()
                    && self.is_declared_anyval(&typed_func);
                if matches!(func_ty, Type::TypeVar(_)) && !anyval {
                    let result_type = self.env.fresh_type_var();
                    (typed_args, result_type)
                } else {
                    let mut error = Diagnostic::error(span, format!("Cannot call non-function type {}", func_ty));
                    if anyval || matches!(&func_ty, Type::Union(members) if members.iter().any(Type::is_any_val)) {
                        error.help = Some("an `AnyVal` cannot hold a function".to_string());
                    }
                    return Err(error);
                }
            }
        };

        // `lin_keys` result-element default (ADR-026, revised). The `lin_keys` intrinsic is typed
        // `<K>({ K: V } | {} | AnyVal) => K[]`, where the key var `K` (9170) binds from a
        // concrete-keyed Map argument so `{ UInt8: V }.keys()` yields a `UInt8[]`. When the argument
        // is a RECORD `{}` / `AnyVal` (whose keys are strings) the map arm never matches and `K`
        // stays unbound — pin the result to `String[]` so the record/AnyVal path is byte-identical to
        // the historical behaviour. Detected by the result still mentioning the unsolved 9170 var.
        if let Expr::Ident(name, _) = func {
            if name == "lin_keys" {
                if let Type::Array(elem) = &result_type {
                    if matches!(elem.as_ref(), Type::TypeVar(id) if *id == 9170 || *id >= u32::MAX - 1)
                        || matches!(elem.as_ref(), Type::Never)
                    {
                        result_type = Type::Array(Box::new(Type::Str));
                    }
                }
            }
        }

        // `sortBy` / `searchBy` key orderability (ADR-031). The runtime key comparison orders numbers, strings,
        // booleans and arrays of those; an object (or other non-orderable) key would compare equal
        // to every other key and silently leave the input order unchanged, so reject it here. Keyed
        // on the import binding's slot, so a user function named `sortBy` is unaffected. A dynamic
        // (`AnyVal`) or still-generic key cannot be checked statically and is accepted. Applies to
        // any call with both arguments present, including a trailing-comma full call `sortBy(a, f,)`.
        // Not checked (runtime fallback: objects compare equal): a call through an alias value
        // (`val sb = sortBy`), a namespace import, or a user generic wrapper around `sortBy`.
        if let TypedExpr::LocalGet { slot, .. } = &typed_func {
            if let Some(&key_fn) = self.sort_key_slots.get(slot) {
                if let Some(typed_key_fn) = typed_args.get(key_fn) {
                    let key_fn_ty = crate::zonk::zonk_type(&typed_key_fn.ty(), &self.solved_type_vars);
                    if let Type::Function { ret, .. } = &key_fn_ty {
                        if !self.is_orderable_sort_key(ret, 0) {
                            let arg_span = args.get(key_fn).map(|a| a.span()).unwrap_or(span);
                            let name = if key_fn == 1 { "sortBy" } else { "searchBy" };
                            self.diagnostics.push(
                                Diagnostic::error(
                                    arg_span,
                                    format!(
                                        "{name} key must be a number, string, boolean or array; got {}",
                                        ret
                                    ),
                                )
                                .with_help(
                                    "objects have no ordering — return one of its fields, or a tuple of fields like `p => [p[\"last\"], p[\"first\"]]`, or use `sort` with a comparator".to_string(),
                                ),
                            );
                        }
                    }
                }
            }
        }

        // var-capture check and transferability check for `async(f)` / `async(fs)`.
        // Fires on the raw intrinsic `lin_async` (stdlib-trusted code) AND on the user-facing
        // stdlib wrapper `async` (identified by its Promise<T> return type), so that user code
        // like `async(() => t.header())` where `t: TarEntry` (Opaque) is caught at compile time.
        let is_async_spawn = if let Expr::Ident(name, _) = func {
            name == "lin_async"
                || (self.std_async_export(name) == "async"
                    && matches!(result_type, Type::Promise(_)))
        } else {
            false
        };
        let is_freeze = matches!(func, Expr::Ident(name, _) if name == "lin_freeze" || self.std_async_export(name) == "frozen");
        if is_freeze {
            let globals = self.mutable_global_slots.clone();
            for arg in &typed_args {
                if let Some(var_name) = first_mutable_capture(arg, &globals) {
                    self.diagnostics.push(Diagnostic::error(
                        span,
                        format!(
                            "frozen value holds a closure that captures mutable variable '{}' — a frozen value is shared read-only across threads",
                            var_name
                        ),
                    ).with_help("capture an immutable copy: `val snap = n; frozen(() => snap)`".to_string()));
                }
            }
            for arg in &typed_args {
                if is_unfreezable_handle(&arg.ty()) {
                    self.diagnostics.push(Diagnostic::error(
                        span,
                        format!("cannot freeze a value of type '{}' — iterators and streams are stateful cursors, not shareable data", arg.ty()),
                    ).with_help("collect it into an array first, then freeze the array".to_string()));
                }
            }
        }
        let is_deep_clone = matches!(func, Expr::Ident(name, _)
            if self.import_origins.get(name).is_some_and(|(m, e)| m == "std/object" && e == "deepClone"));
        if is_deep_clone {
            for arg in &typed_args {
                if let Some(held) = self.uncopyable_part(&arg.ty(), &mut Default::default()) {
                    self.diagnostics.push(Diagnostic::error(
                        span,
                        format!("cannot deep clone a value of type '{}' — it holds a '{}', which cannot be copied", arg.ty(), held),
                    ).with_help("clone the data alone, and put functions and streams in the copy afterwards".to_string()));
                }
            }
        }
        if is_async_spawn {
            let globals = self.mutable_global_slots.clone();
            for arg in &typed_args {
                if let Some(var_name) = first_mutable_capture(arg, &globals) {
                    self.diagnostics.push(Diagnostic::error(
                        span,
                        format!(
                            "async thunk captures mutable variable '{}' — sharing mutable state across threads is not allowed",
                            var_name
                        ),
                    ).with_help("capture an immutable copy: `val snap = {}; async(() => snap)`".to_string()));
                }
                // Capture-type check: reject captures of non-transferable opaque handles
                // (Opaque("TarEntry"), Iterator). Stream captures are legal via CAP_MOVE and excluded.
                if let Some((cap_name, cap_ty)) = first_non_transferable_capture(arg) {
                    self.diagnostics.push(Diagnostic::error(
                        span,
                        format!(
                            "async thunk captures non-transferable value '{}' of type '{}' — a {} shares the archive cursor and cannot cross a thread boundary",
                            cap_name, cap_ty, cap_ty
                        ),
                    ).with_help("drain the body on the calling thread before launching the async thunk".to_string()));
                }
                // Transferability: thunk return type must not be Function/Iterator/etc.
                let ret_ty = match arg.ty() {
                    Type::Function { ret, .. } => Some(*ret),
                    _ => None,
                };
                if let Some(ret) = ret_ty {
                    if is_definitely_non_transferable(&ret) {
                        self.diagnostics.push(Diagnostic::error(
                            span,
                            format!(
                                "async thunk returns non-transferable type '{}' — async results must be JSON-compatible values",
                                ret
                            ),
                        ).with_help("return a JSON-serializable value (String, Boolean, Null, numeric, array, or object)".to_string()));
                    }
                }
            }
        }

        let is_tail = self.is_tail_call(func);

        // Receiver-dependent std/iter combinator return (unification Stage 2): re-type the eager
        // array result to its stream-shaped form when the callee is a std/iter combinator and the
        // iterable arg0 is a Stream. Skipped for partial application (no concrete arg0 yet).
        let result_type = if !partial {
            if let (Expr::Ident(callee, _), Some(arg0)) = (func, typed_args.first()) {
                // #89: a stream-receiver call of a mockable-on-arrays combinator takes the lazy
                // intrinsic and would silently ignore a `replace`; record it so the module-end
                // check can reject the combination (the `replace` may follow the call in source).
                if is_definitely_stream(&arg0.ty()) {
                    if let Some((m, e)) = self.import_origins.get(callee.as_str()) {
                        if m == "std/iter" && lin_common::inline_lowered::STD_ITER_STREAM_ONLY.contains(&e.as_str()) {
                            self.stream_only_calls.push((e.clone(), span));
                        }
                    }
                }
                // `concat` is lazy when either of its two sources is a stream.
                let sources = if self.is_std_iter_concat(callee) { 2 } else { 1 };
                let source = typed_args.iter().take(sources).map(|a| a.ty()).find(is_definitely_stream);
                self.streamish_combinator_ret(callee, result_type, &source.unwrap_or_else(|| arg0.ty()))
            } else {
                result_type
            }
        } else {
            result_type
        };

        // The stdlib's observers do not read the stream, and a worker shares the one it is sent.
        if !self.callee_is_stdlib_observer(func) && !self.callee_shares_stream_with_worker(func) {
            let pairs: Vec<(&Expr, Type)> = args.iter().zip(typed_args.iter()).map(|(e, t)| (e, t.ty())).collect();
            self.consume_definite_stream_args(pairs.iter().map(|(e, t)| (*e, t)));
        }

        // `concat` of two lists of one element type is a list of that type (#1073). The function itself
        // returns `AnyVal`, so the call is converted here, as a declared `val` would convert it.
        let concat_of = match func {
            Expr::Ident(callee, _) if !partial && self.is_std_iter_concat(callee) => {
                self.concat_list_type(args, &mut typed_args, expected_result.as_ref())
            }
            _ => None,
        };
        if !self.lenient_json && matches!(func, Expr::Ident(callee, _) if !partial && self.is_std_iter_concat(callee)) {
            Self::check_anyval_sources(&mut typed_args);
        }
        // Otherwise `concat`'s own `AnyVal` result holds the elements.
        if concat_of.is_none() && matches!(func, Expr::Ident(callee, _) if !partial && self.is_std_iter_concat(callee)) {
            for arg in &typed_args {
                let (ty, at) = (arg.ty(), arg.span());
                if crate::compat::contains_function(&ty, Some(&self.env), 0) {
                    self.widen_into_any(&ty, at);
                }
            }
        }

        if let Type::Function { params, .. } = &func_ty {
            let bound: Vec<(Type, Span)> = typed_args.iter().map(|a| (a.ty(), a.span())).collect();
            self.note_bound_arguments(params, &bound);
        }

        let call = TypedExpr::Call {
            func: Box::new(typed_func),
            args: typed_args,
            result_type: result_type.clone(),
            is_tail,
            partial,
            span,
        };
        Ok(match concat_of {
            Some(list) => TypedExpr::Coerce { span, from: result_type, to: list, expr: Box::new(call) },
            None => call,
        })
    }

    /// Infer a callback without hints, except that a parameter known to hold `AnyVal` stays that
    /// type: a fresh variable there would accept any use of it.
    fn infer_callback_unhinted(&mut self, arg: &Expr, expected: &Type) -> Result<TypedExpr, Diagnostic> {
        if let (Expr::Function { .. }, Type::Function { params, .. }) = (arg, expected) {
            let known = params.iter().map(|p| {
                (mentions_any_val(p) && !contains_unsolved_type_var(p) && !type_contains_never(p)).then(|| p.clone())
            });
            self.callback_known_params = Some(known.collect());
        }
        let typed = self.infer_expr(arg);
        self.callback_known_params = None;
        typed
    }

    /// Whether the callee is a library function that only tests its arguments for equality, so a
    /// value of any type may be compared by it.
    fn callee_compares_by_equality(&self, func: &Expr) -> bool {
        Self::callee_name(func).and_then(|name| self.import_origins.get(name)).is_some_and(|(module, name)| {
            matches!((module.as_str(), name.as_str()), ("std/array", "indexOf") | ("std/test", "toBe"))
        })
    }

    /// Whether no other argument typed what the library reads argument `i` as, and it neither writes
    /// nor keeps it, so a value of another kind is read as empty (`values` of a number).
    fn callee_reads_any_kind(&self, func: &Expr, i: usize, param: &Type) -> bool {
        fn untyped(t: &Type) -> bool {
            match t {
                Type::Array(e) | Type::Iterator(e) | Type::Stream(e) | Type::Map { value: e, .. } => untyped(e),
                Type::Union(arms) => arms.iter().all(untyped),
                Type::TypeVar(_) => true,
                t => t.is_any_val(),
            }
        }
        untyped(param)
            && Self::callee_name(func).and_then(|name| self.import_origins.get(name)).is_some_and(|(module, name)| {
                lin_common::stdlib_effects::lookup(module, name)
                    .is_some_and(|(writes, keeps)| !writes.contains(&i) && !keeps.contains(&i))
            })
    }

    /// How to pass an `AnyVal` for a parameter of type `param`, whose unsolved parts take anything.
    fn any_val_argument_help(&self, param: &Type) -> String {
        let ty = crate::compat::alias_display_type(&super::expr::erase_generic_type_vars(param), &self.env).to_string();
        format!("declare `type T = {ty}`, then narrow the value first (`if v is T then ...`) or decode it with `T.fromJson(v)`")
    }

    /// Whether argument `i` is the result of a call that the library only reads, where a value of
    /// another kind reads as empty or unequal: an `AnyVal` is passed there unconverted. Only for a
    /// parameter the library reads by each value's own tag, never one whose elements it reads as a
    /// declared type (`omit`'s `String[]` keys).
    fn reads_as_it_is(&self, func: &Expr, i: usize, arg: &Expr) -> bool {
        matches!(arg, Expr::Call { .. } | Expr::DotCall { .. })
            && Self::callee_name(func).and_then(|name| self.import_origins.get(name)).is_some_and(|(module, name)| {
                matches!(
                    (module.as_str(), name.as_str(), i),
                    ("std/object", "keys" | "values" | "entries", 0) | ("std/array", "indexOf", _)
                )
            })
    }

    /// Choose a type parameter that an `AnyVal` argument is passed for. A comparison takes the
    /// `AnyVal` as it is, so where the other side is not a scalar it is compared as `AnyVal` too.
    /// Otherwise a typed list or map fixes the parameter, and the `AnyVal` must convert to it.
    fn fix_type_params_of_anyval_args(&self, func: &Expr, params: &[Type], args: &mut [TypedExpr], subs: &mut std::collections::HashMap<u32, Type>) {
        let tys: Vec<Type> = args.iter().map(TypedExpr::ty).collect();
        let dynamic: Vec<u32> = params
            .iter()
            .zip(&tys)
            .filter_map(|(p, a)| match p {
                Type::TypeVar(id) if *id != u32::MAX && a.is_any_val() => Some(*id),
                _ => None,
            })
            .collect();
        for id in dynamic {
            let element = |p: &Type, a: &Type| {
                let mut found = std::collections::HashMap::new();
                super::helpers::collect_type_subs(p, a, &mut found);
                found.remove(&id).filter(|t| !self.is_dynamic(t) && !t.contains_type_var() && *t != Type::Never)
            };
            let mentions = |p: &Type| apply_type_subs(p, &std::iter::once((id, Type::Null)).collect()) != *p;
            if self.callee_compares_by_equality(func) {
                let typed = params.iter().zip(&tys).filter(|(p, a)| mentions(p) && !a.is_any_val()).find_map(|(p, a)| element(p, a));
                if typed.is_none_or(|t| Self::kind_check_suffices(&t)) {
                    continue;
                }
                subs.insert(id, Type::TypeVar(u32::MAX));
                for ((arg, p), from) in args.iter_mut().zip(params).zip(&tys) {
                    let to = apply_type_subs(p, subs);
                    if mentions(p) && !from.is_any_val() && *from != to {
                        let span = arg.span();
                        let value = std::mem::replace(arg, TypedExpr::NullLit(span));
                        *arg = TypedExpr::Coerce { expr: Box::new(value), from: from.clone(), to, span };
                    }
                }
                continue;
            }
            if !subs.get(&id).is_some_and(Type::is_any_val) {
                continue;
            }
            let container = |p: &Type| {
                matches!(p, Type::Array(e) | Type::Map { value: e, .. } if **e == Type::TypeVar(id))
            };
            let Some(fixed) = params.iter().zip(&tys).filter(|(p, _)| container(p)).find_map(|(p, a)| element(p, a)) else { continue };
            let with: std::collections::HashMap<u32, Type> = std::iter::once((id, fixed.clone())).collect();
            let agrees = params
                .iter()
                .zip(&tys)
                .all(|(p, a)| !mentions(p) || a.is_any_val() || self.arg_compatible(a, &apply_type_subs(p, &with)));
            if agrees {
                subs.insert(id, fixed);
            }
        }
    }

    /// Where argument `i` fails because a later function argument rebound a type parameter that `i`
    /// had fixed (`hs.push(f)`), the error that names the function and the type `i` gives it.
    fn later_function_mismatch(&self, i: usize, params: &[Type], args: &[Expr], typed: &[TypedExpr]) -> Option<Diagnostic> {
        let mut fixed = std::collections::HashMap::new();
        super::helpers::collect_type_subs(&params[i], &typed[i].ty(), &mut fixed);
        params.iter().enumerate().skip(i + 1).find_map(|(j, param)| {
            let Type::TypeVar(id) = param else { return None };
            let want = fixed.get(id)?;
            let got = typed.get(j)?.ty();
            if !matches!(want, Type::Function { .. }) || !matches!(got, Type::Function { .. }) || self.arg_compatible(&got, want) {
                return None;
            }
            let mut msg = format!(
                "Argument {} has type {}, expected {}",
                j + 1,
                crate::compat::alias_display_type(&got, &self.env),
                crate::compat::alias_display_type(want, &self.env)
            );
            if let Some(breakdown) = self.explain_mismatch(&got, want) {
                msg.push_str(&breakdown);
            }
            Some(Diagnostic::error(args[j].span(), msg))
        })
    }

    /// The casts of `std/number` that take one narrow type: what to do with a value of another
    /// number type, which their parameter does not say.
    fn number_cast_mismatch(&self, func: &Expr, arg_ty: &Type) -> Option<String> {
        let origin = Self::callee_name(func).and_then(|name| self.import_origins.get(name))?;
        if origin.0 != "std/number" {
            return None;
        }
        match (origin.1.as_str(), arg_ty) {
            ("toInt64", Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64) => Some(format!(
                "`toInt64` takes a `UInt64` and reinterprets its bits. No call is needed here: this `{arg_ty}` can be used as an `Int64` as it is"
            )),
            ("toInt64", Type::Float32 | Type::Float64) => Some(format!(
                "`toInt64` takes a `UInt64` and does not convert a `{arg_ty}`. `toInt32` from `std/number` truncates it toward zero (giving the nearest bound outside the `Int32` range), and the result can be used as an `Int64`"
            )),
            ("toFloat64", Type::Int64 | Type::UInt32 | Type::UInt64 | Type::Float32 | Type::Float64) => Some(format!(
                "`toFloat64` takes an `Int32`. No call is needed here: this `{arg_ty}` can be used as a `Float64` as it is"
            )),
            _ => None,
        }
    }

    fn callee_is_std_list_writer(&self, func: &Expr) -> bool {
        Self::callee_name(func)
            .and_then(|name| self.import_origins.get(name))
            .is_some_and(|(module, name)| module == "std/array" && matches!(name.as_str(), "push" | "set" | "insertAt"))
    }

    /// The runtime reads a source of `concat` as a list, or as empty when `null`, without a look at
    /// its kind, so an `AnyVal` source is checked to be one of the two.
    fn check_anyval_sources(args: &mut [TypedExpr]) {
        let any = Type::TypeVar(u32::MAX);
        let readable = Type::Union(vec![Type::Array(Box::new(any.clone())), Type::Null]);
        for arg in args {
            if !arg.ty().is_any_val() {
                continue;
            }
            let span = arg.span();
            let value = std::mem::replace(arg, TypedExpr::NullLit(span));
            let checked = TypedExpr::Coerce { expr: Box::new(value), from: any.clone(), to: readable.clone(), span };
            *arg = TypedExpr::Coerce { expr: Box::new(checked), from: readable.clone(), to: any.clone(), span };
        }
    }

    fn is_std_iter_concat(&self, local_name: &str) -> bool {
        self.import_origins.get(local_name).is_some_and(|(m, e)| m == "std/iter" && e == "concat")
    }

    /// The list type a `concat(a, b)` call has, or `None` to leave it `AnyVal`: when the two are not
    /// lists of one concrete element type, or when a list of another element type is expected, which
    /// takes a converted copy of the `AnyVal`. A list literal argument takes the expected element type.
    fn concat_list_type(&mut self, args: &[Expr], typed_args: &mut [TypedExpr], expected: Option<&Type>) -> Option<Type> {
        if args.len() != 2 || typed_args.len() != 2 {
            return None;
        }
        let expected_list = expected.and_then(|t| match t {
            Type::Array(_) => Some(t.clone()),
            Type::Union(arms) => {
                let mut lists = arms.iter().filter(|a| matches!(a, Type::Array(_)));
                lists.next().filter(|_| lists.next().is_none()).cloned()
            }
            _ => None,
        });
        if let Some(list) = expected_list.as_ref().filter(|t| !t.contains_type_var()) {
            for (arg, typed) in args.iter().zip(typed_args.iter_mut()) {
                if super::expr::all_tails_array_literals(arg) && typed.ty() != *list {
                    let snap = self.checker_state_snapshot();
                    match self.check_expr(arg, list) {
                        Ok(t) => *typed = t,
                        Err(_) => self.restore_checker_state(snap),
                    }
                }
            }
        }
        let is_empty_literal = |e: &Expr| matches!(e, Expr::Array(els, _, _) if els.is_empty());
        // A list of records typed otherwise is converted as a spread of it would be, so that the
        // result holds no record that a write through its own type could change the source's.
        if let Some(Type::Array(want)) = expected_list.as_ref().filter(|t| !t.contains_type_var()) {
            for typed in typed_args.iter_mut() {
                let from = typed.ty();
                let Type::Array(elem) = &from else { continue };
                if elem != want && !elem.contains_type_var() && (same_record_keys(elem, want) || crate::compat::is_compatible_env(elem, want, Some(&self.env), false, &mut 0)) {
                    let span = typed.span();
                    let value = std::mem::replace(typed, TypedExpr::NullLit(span));
                    let to = Type::Array(want.clone());
                    *typed = TypedExpr::Coerce { span, from: from.clone(), to, expr: Box::new(value) };
                }
            }
        }
        let elem_of = |e: &Expr, t: Type| match t {
            Type::Array(elem) if !is_empty_literal(e) => Some(Some(*elem)),
            Type::Array(_) => Some(None),
            _ => None,
        };
        let a = elem_of(&args[0], typed_args[0].ty())?;
        let b = elem_of(&args[1], typed_args[1].ty())?;
        let elem = match (a, b) {
            (Some(a), Some(b)) if self.same_spelled_out(&a, &b) => a,
            (Some(a), None) => a,
            (None, Some(b)) => b,
            _ => return None,
        };
        if elem.contains_type_var() {
            return None;
        }
        let list = Type::Array(Box::new(elem));
        match expected_list {
            Some(want) if !self.same_spelled_out(&want, &list) && matches!(expected, Some(Type::Array(_))) => None,
            _ => Some(list),
        }
    }

    /// ADR-014: select the overload of `name` to call, given the argument expressions. Returns the
    /// chosen overload's `(slot, function_type)`. Argument types are obtained by a SPECULATIVE
    /// inference pass that is rolled back (scopes truncated, stream-consumption restored) so the
    /// real arg-checking in `infer_call` runs exactly once with no double side effects. Lambda
    /// (function-literal) arguments are left untyped and treated as wildcards for selection — they
    /// are checked for real against the chosen signature afterwards.
    fn select_overloaded_callee(
        &mut self,
        name: &str,
        args: &[Expr],
        partial: bool,
        span: Span,
    ) -> Result<(usize, Type), Diagnostic> {
        let candidates = self.env.overload_candidates(name);
        // Speculatively infer argument types (rolled back below).
        let snap = self.checker_state_snapshot();
        let mut arg_inference_failed = false; // stream-consumption error: fall back to primary overload
        let mut arg_diag: Option<Diagnostic> = None; // first other arg failure (reported if selection fails)
        let arg_tys: Vec<Option<Type>> = args
            .iter()
            .map(|a| {
                if matches!(a, Expr::Function { .. }) {
                    None
                } else {
                    match self.infer_expr(a) {
                        Ok(t) => Some(t.ty()),
                        Err(d) => {
                            if d.message.contains("used after it was consumed") {
                                arg_inference_failed = true;
                            } else if arg_diag.is_none() {
                                arg_diag = Some(d);
                            }
                            None
                        }
                    }
                }
            })
            .collect();
        self.restore_checker_state(snap);
        // A non-lambda argument whose inference failed because a stream was used after it was
        // consumed has a genuine error of its own. Selecting on a missing type would mask that error with a
        // misleading "no matching overload"/"ambiguous" diagnostic, so fall back to the primary
        // overload and let the real argument check report the underlying problem.
        if arg_inference_failed {
            if let Some(first) = candidates.first() {
                return Ok(first.clone());
            }
        }
        // An argument that failed inference on its own (e.g. an undefined variable) has a genuine
        // error independent of the overload: if selection can't proceed, report THAT instead of a
        // misleading "no matching overload" (#85).
        // A record-literal argument is exact (ADR-021): `g({})` fits a `{ "a": Int32 | Null }`
        // overload, as it does when the call is not overloaded.
        let arg_exact: Vec<bool> = args.iter().map(Self::is_exact_record_literal).collect();
        let mut selected = self.select_overload(&candidates, &arg_tys, &arg_exact, partial, name, span);
        // Only when no overload takes the arguments at their default types is a literal tried at its
        // literal type, which a parameter such as `"on" | "off"` holds.
        if matches!(&selected, Err(d) if d.message.starts_with(NO_MATCHING_OVERLOAD)) {
            let literal_tys: Vec<Option<Type>> = args
                .iter()
                .zip(&arg_tys)
                .map(|(arg, ty)| ty.as_ref().map(|ty| literal_type(arg).unwrap_or_else(|| ty.clone())))
                .collect();
            if literal_tys != arg_tys {
                match self.select_overload(&candidates, &literal_tys, &arg_exact, partial, name, span) {
                    Err(d) if d.message.starts_with(NO_MATCHING_OVERLOAD) => {}
                    retried => selected = retried,
                }
            }
        }
        match selected {
            Err(_) if arg_diag.is_some() => Err(arg_diag.unwrap()),
            r => r,
        }
    }

    /// Overload applicability of one argument: `arg_compatible`, or for an exact record literal
    /// (`exact`) the literal rule of ADR-021, so an omitted field may fill an optional parameter field.
    fn overload_arg_compatible(&self, at: &Type, param: &Type, exact: bool) -> bool {
        self.arg_compatible(at, param)
            || (exact && crate::compat::is_compatible_record_literal(at, param, Some(&self.env), self.lenient_json))
    }

    /// Pure overload-resolution core (ADR-014): pick the unique most-specific applicable candidate.
    /// A hidden record parameter ranks as the record it declares.
    fn select_overload(
        &self,
        candidates: &[(usize, Type)],
        arg_tys: &[Option<Type>],
        arg_exact: &[bool],
        partial: bool,
        name: &str,
        span: Span,
    ) -> Result<(usize, Type), Diagnostic> {
        let declared: Vec<(usize, Type)> = candidates.iter().map(|(slot, ty)| (*slot, crate::compat::declared_view(ty))).collect();
        let (slot, _) = self.select_overload_declared(&declared, arg_tys, arg_exact, partial, name, span)?;
        let ty = candidates.iter().find(|(s, _)| *s == slot).map(|(_, t)| t.clone()).unwrap_or(Type::Never);
        Ok((slot, ty))
    }

    fn select_overload_declared(
        &self,
        candidates: &[(usize, Type)],
        arg_tys: &[Option<Type>],
        arg_exact: &[bool],
        partial: bool,
        name: &str,
        span: Span,
    ) -> Result<(usize, Type), Diagnostic> {
        // Applicability: every SUPPLIED argument is assignable to its parameter as a whole (a union
        // arg is applicable only if the ENTIRE union is assignable, §14.6); an untyped lambda arg is
        // a wildcard matching any function-typed parameter. Arity: a complete call supplies between
        // `required` and `params` arguments; a partial application (`f(x,)`) supplies a prefix, so
        // only the upper bound applies and selection ranks on that prefix.
        let n = arg_tys.len();
        let mut applicable: Vec<&(usize, Type)> = candidates
            .iter()
            .filter(|(_, ty)| {
                let Type::Function { params, required, .. } = ty else { return false };
                if n > params.len() || (!partial && n < *required) {
                    return false;
                }
                // A generic candidate is applicable when the args fit its params INSTANTIATED from
                // the arg types (ADR-026): a `{ K: V }` param is invariant in its key, so the raw
                // `{ ?K: ?V }` never matches a concrete `{ UInt8: Float64 }` — the instantiated
                // `{ UInt8: Float64 }` does. The raw param is still tried first (unchanged
                // behaviour for every non-generic / already-matching candidate).
                let mut subs = std::collections::HashMap::new();
                for (arg, param) in arg_tys.iter().zip(params.iter()) {
                    if let Some(at) = arg {
                        super::helpers::collect_type_subs(param, at, &mut subs);
                    }
                }
                arg_tys.iter().zip(params.iter()).enumerate().all(|(i, (arg, param))| match arg {
                    Some(at) => {
                        self.overload_arg_compatible(at, param, arg_exact.get(i).copied().unwrap_or(false))
                            || (matches!(param, Type::Map { .. })
                                && self.arg_compatible(at, &apply_type_subs(param, &subs)))
                    }
                    None => matches!(param, Type::Function { .. }),
                })
            })
            .collect();

        // A dynamically-typed (`AnyVal`) argument is accepted by some parameter types (arrays,
        // scalars) and rejected by others (structured records, which need a checked decode), so
        // plain applicability would silently pick whichever overload happens to accept it, not the
        // one matching the value's runtime shape. Judge ambiguity over every candidate that fits
        // the call apart from the `AnyVal` positions: if they disagree on the parameter an `AnyVal`
        // argument feeds and none of them takes a dynamic/generic parameter there, the caller must
        // narrow the value first.
        for (i, arg) in arg_tys.iter().enumerate() {
            if !matches!(arg, Some(t) if t.is_any_val()) {
                continue;
            }
            let mut fits: Vec<&(usize, Type)> = candidates
                .iter()
                .filter(|(_, ty)| {
                    let Type::Function { params, required, .. } = ty else { return false };
                    if n > params.len() || (!partial && n < *required) {
                        return false;
                    }
                    arg_tys.iter().zip(params.iter()).enumerate().all(|(j, (a, param))| match a {
                        Some(at) if at.is_any_val() => true,
                        Some(at) => self.overload_arg_compatible(at, param, arg_exact.get(j).copied().unwrap_or(false)),
                        None => matches!(param, Type::Function { .. }),
                    })
                })
                .collect();
            // Dynamic data is never a live stream: a `Stream` overload beside one that takes data
            // is not a choice an `AnyVal` argument has to make.
            let takes_stream = |t: &Type| matches!(t, Type::Function { params, .. }
                if matches!(params.get(i), Some(Type::Stream(_))));
            if fits.iter().any(|(_, t)| !takes_stream(t)) {
                fits.retain(|(_, t)| !takes_stream(t));
                applicable.retain(|(_, t)| !takes_stream(t));
            }
            let params_at: Vec<&Type> = fits
                .iter()
                .filter_map(|(_, t)| match t {
                    Type::Function { params, .. } => params.get(i),
                    _ => None,
                })
                .collect();
            let dynamic_ok = params_at.iter().any(|p| matches!(p, Type::TypeVar(_)));
            let all_same = params_at.windows(2).all(|w| w[0] == w[1]);
            if fits.len() > 1 && !dynamic_ok && !all_same {
                return Err(self.ambiguous_overload_diag(&fits, arg_tys, name, span, Some(i)));
            }
            if fits.len() > 1 && dynamic_ok {
                applicable.retain(|(_, t)| {
                    matches!(t, Type::Function { params, .. }
                        if params.get(i).is_some_and(|p| matches!(p, Type::TypeVar(_))))
                });
            }
        }

        // A `Stream` argument whose element type is a wildcard/`AnyVal` (an opaque `(s: Stream)`,
        // or an adapter like `pairwise`/`sliding`/`flatMap` typed `Stream<AnyVal>`) is compatible
        // with a concrete-element `Stream<UInt8[]>` parameter only because the wildcard is
        // permissive. It must not select that concrete overload when a generic-element
        // `Stream<T>` candidate also applies: take the generic one.
        for (i, arg) in arg_tys.iter().enumerate() {
            let Some(Type::Stream(elem)) = arg else { continue };
            if !(elem.is_any_val() || elem.contains_type_var()) {
                continue;
            }
            let generic_at = |t: &Type| matches!(t, Type::Function { params, .. }
                if matches!(params.get(i), Some(Type::Stream(e)) if matches!(**e, Type::TypeVar(_))));
            if applicable.iter().any(|(_, t)| generic_at(t)) {
                applicable.retain(|(_, t)| {
                    !matches!(t, Type::Function { params, .. }
                        if matches!(params.get(i), Some(Type::Stream(e)) if !e.contains_type_var()))
                });
            }
        }

        // An argument whose type mentions a quantified generic parameter (`T`, `T[]`, `T | Null`
        // inside `<T>(...)`) stands for every type the body is later specialised at, so it cannot
        // select a concrete parameter (`String`, `String[]`) over a generic one: that member would be bound for specialisations
        // where `T` is not a `String`. Prefer the candidates that accept it generically.
        for (i, arg) in arg_tys.iter().enumerate() {
            if !arg.as_ref().is_some_and(mentions_quantified_tv) {
                continue;
            }
            let generic_at = |t: &Type| matches!(t, Type::Function { params, .. }
                if params.get(i).is_some_and(|p| p.contains_type_var() || p.is_any_val()));
            if applicable.iter().any(|(_, t)| generic_at(t)) {
                applicable.retain(|(_, t)| generic_at(t));
            }
        }

        if applicable.is_empty() {
            return Err(self.no_matching_overload_diag(candidates, arg_tys, name, span));
        }
        if applicable.len() == 1 {
            return Ok(applicable[0].clone());
        }
        // Is parameter `x` at least as specific as `y`? A generic (`TypeVar`) parameter is the
        // least specific (a wildcard): anything is ≤ a wildcard, but a wildcard is not ≤ a concrete
        // type. Two concrete types compare by assignability. This makes a concrete overload strictly
        // dominate a generic one that matched only by instantiation (§14.6).
        let param_le = |x: &Type, y: &Type| -> bool {
            if matches!(y, Type::TypeVar(_)) {
                true
            } else if matches!(x, Type::TypeVar(_)) {
                false
            } else if x.contains_type_var()
                && !y.contains_type_var()
                && self.types_compatible(y, x)
            {
                // A parameter that still mentions a type variable (`Stream<?T>`) is less specific
                // than a fully concrete one (`Stream<UInt8[]>`), even though `types_compatible` is
                // permissive both ways between them.
                false
            } else {
                self.types_compatible(x, y)
            }
        };
        // Rank over the SUPPLIED prefix (length `n`): every applicable candidate has at least `n`
        // parameters, and unsupplied (defaulted/curried) params can't distinguish overloads.
        let dominates = |a: &Type, b: &Type| -> bool {
            let (Type::Function { params: pa, .. }, Type::Function { params: pb, .. }) = (a, b)
            else {
                return false;
            };
            pa.iter().take(n).zip(pb.iter().take(n)).all(|(x, y)| param_le(x, y))
        };
        let winners: Vec<&&(usize, Type)> = applicable
            .iter()
            .filter(|cand| {
                applicable
                    .iter()
                    .all(|other| cand.0 == other.0 || dominates(&cand.1, &other.1))
            })
            .collect();
        if winners.len() == 1 {
            return Ok((**winners[0]).clone());
        }
        // ADR-014: numeric-conversion tie-break. Subtype specificity leaves some numeric overloads
        // unresolved because their parameter types are mutually incomparable (e.g. `UInt64` and
        // `Int64` — a narrower value widens into both). Rank the remaining applicable candidates by
        // how cheaply each argument converts to its parameter: a candidate wins if its conversions
        // are collectively no worse than every rival's and strictly better for at least one argument
        // ("better function member"). Non-numeric/exact positions share a neutral cost, so only
        // genuine numeric widenings break the tie; a true tie stays an ambiguity error.
        let params_of = |t: &Type| -> Vec<Type> {
            match t {
                Type::Function { params, .. } => params.clone(),
                _ => Vec::new(),
            }
        };
        let cost = |arg: Option<&Type>, param: &Type| -> u32 {
            match arg {
                Some(a) if a == param => 0,
                Some(a) => numeric_conv_cost(a, param).unwrap_or(NEUTRAL_CONV_COST),
                None => NEUTRAL_CONV_COST,
            }
        };
        let better = |a: &Type, b: &Type| -> bool {
            let (pa, pb) = (params_of(a), params_of(b));
            let mut strict = false;
            for i in 0..n {
                let ca = cost(arg_tys[i].as_ref(), &pa[i]);
                let cb = cost(arg_tys[i].as_ref(), &pb[i]);
                if ca > cb {
                    return false;
                }
                if ca < cb {
                    strict = true;
                }
            }
            strict
        };
        let best: Vec<&&(usize, Type)> = applicable
            .iter()
            .filter(|cand| {
                applicable.iter().all(|other| cand.0 == other.0 || better(&cand.1, &other.1))
            })
            .collect();
        match best.as_slice() {
            [w] => Ok((***w).clone()),
            _ => Err(self.ambiguous_overload_diag(&applicable, arg_tys, name, span, None)),
        }
    }

    fn no_matching_overload_diag(
        &self,
        candidates: &[(usize, Type)],
        arg_tys: &[Option<Type>],
        name: &str,
        span: Span,
    ) -> Diagnostic {
        let got = arg_tys
            .iter()
            .map(|t| t.as_ref().map(|t| t.to_string()).unwrap_or_else(|| "<function>".to_string()))
            .collect::<Vec<_>>()
            .join(", ");
        let cands = candidates
            .iter()
            .map(|(_, t)| format!("  • {}", overload_signature(t)))
            .collect::<Vec<_>>()
            .join("\n");
        let arities: String = arg_tys
            .iter()
            .enumerate()
            .filter_map(|(i, arg)| {
                let Some(Type::Function { required, .. }) = arg else { return None };
                let accepted = candidates
                    .iter()
                    .map(|(_, t)| match t {
                        Type::Function { params, .. } => match params.get(i) {
                            Some(Type::Function { params, .. }) => Some(params.len()),
                            _ => None,
                        },
                        _ => None,
                    })
                    .try_fold(0, |most, n| n.map(|n: usize| n.max(most)))?;
                (*required > accepted).then(|| {
                    format!("\nargument {} takes {required} parameters; every overload accepts at most {accepted}", i + 1)
                })
            })
            .collect();
        Diagnostic::error(
            span,
            format!("{NO_MATCHING_OVERLOAD} for `{}({})`", name, got),
        )
        .with_help(format!("the candidate overloads are:\n{}{arities}", cands))
    }

    fn ambiguous_overload_diag(
        &self,
        applicable: &[&(usize, Type)],
        arg_tys: &[Option<Type>],
        name: &str,
        span: Span,
        dynamic_arg: Option<usize>,
    ) -> Diagnostic {
        let got = arg_tys
            .iter()
            .map(|t| t.as_ref().map(|t| t.to_string()).unwrap_or_else(|| "<function>".to_string()))
            .collect::<Vec<_>>()
            .join(", ");
        let cands = applicable
            .iter()
            .map(|(_, t)| format!("  • {}", overload_signature(t)))
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(i) = dynamic_arg {
            return Diagnostic::error(
                span,
                format!(
                    "ambiguous call to `{}({})` — argument {} is `AnyVal`, so more than one overload could accept it",
                    name,
                    got,
                    i + 1
                ),
            )
            .with_help(format!(
                "the candidate overloads are:\n{}\nnarrow the argument first (with `is`, `match`, or `fromJson`) or give it a concrete type annotation",
                cands
            ));
        }
        Diagnostic::error(
            span,
            format!("ambiguous call to `{}({})` — more than one overload matches equally well", name, got),
        )
        .with_help(format!("the matching overloads are:\n{}\nthese cannot be ranked by specificity (§14.6)", cands))
    }

    /// Record a capture of `(slot, name, ty)` in every enclosing function whose scope was entered
    /// strictly inside the variable's defining scope (`var_scope_depth < fn_entry_depth`). This is
    /// the single home of the multi-level capture rule, reached by `infer_ident` (the primary
    /// free-variable path). Since dot-calls now desugar to prefix `method(recv, …)` calls whose
    /// callee resolves through `infer_ident` (Cluster 3, docs/COMPILER_COHERENCE.md), the dot-call
    /// method-callee capture flows through this SAME path — there is no separate hand-mirrored copy
    /// to drift out of sync (bug #4, the dot-call-only closure reference that was never captured →
    /// its call silently dropped, is structurally impossible). Callers apply the `depth > 0` and
    /// self-ref guards before calling.
    pub(crate) fn record_capture_in_enclosing_fns(
        &mut self,
        var_scope_depth: usize,
        slot: usize,
        is_mutable: bool,
        name: &str,
        ty: &Type,
    ) {
        for (i, &fn_entry_depth) in self.function_scope_depths.iter().enumerate().rev() {
            if var_scope_depth < fn_entry_depth {
                if let Some(captures) = self.capture_stack.get_mut(i) {
                    captures.entry(slot).or_insert_with(|| Capture {
                        name: name.to_string(),
                        outer_slot: slot,
                        is_mutable,
                        ty: ty.clone(),
                    });
                }
            } else {
                // This function owns or is the variable — no more outer captures needed.
                break;
            }
        }
    }

    pub(crate) fn infer_dot_call(
        &mut self,
        receiver: &Expr,
        method: &str,
        method_span: Span,
        args: &Option<Vec<Expr>>,
        partial: bool,
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        // Expected-result-type-driven generic inference (ADR-017). CONSUME the stashed expected
        // result type immediately so it applies ONLY to this dot-call and never leaks into nested
        // (argument/receiver) inference. Used both to pre-seed type-parameter substitutions and to
        // derive an expected type for the RECEIVER call (propagating through method chains).
        let expected_result = self.expected_call_result.take();
        // A dot access with no argument list (`x.f`) is partial application of the
        // receiver (spec §16.1), never default-fill. An explicit trailing comma
        // (`x.f(y,)`) is also partial.
        let partial = partial || args.is_none();
        // Desugar: receiver.method(args) -> method(receiver, args)
        // Special case: TupleArgs receiver spreads all elements as individual args.
        // e.g. (10, 3).sub -> sub(10, 3), not sub((10, 3))
        if let Expr::TupleArgs(tuple_exprs, _) = receiver {
            if tuple_exprs.len() > 1 {
                let extra_args: Vec<&Expr> = args.as_ref().map(|a| a.as_slice()).unwrap_or(&[]).iter().collect();
                let all_arg_exprs: Vec<&Expr> = tuple_exprs.iter().chain(extra_args).collect();
                // Build a synthetic call: method(tuple_exprs[0], tuple_exprs[1], ..., extra_args)
                // Inferred via `infer_call` directly (not `infer_expr` on a synthesized `Expr::Call`):
                // a synthetic node has no real source extent, so it must not be recorded as an
                // expression in `expr_types`. (`infer_expr`'s Call arm only adds
                // `clear_index_narrowings_after_call`, which our DotCall caller runs anyway.)
                let synthetic_func = Expr::Ident(method.to_string(), span);
                let synthetic_args: Vec<Expr> = all_arg_exprs.into_iter().cloned().collect();
                // Record the method-name span for semantic colouring before desugaring.
                if let Some(ty) = self.env.effective_type(method) {
                    if let Some(info) = self.env.lookup(method) {
                        self.span_type_map.push((method_span, ty.to_string(), info.def_span));
                    }
                }
                return self.infer_call(&synthetic_func, &synthetic_args, partial, span);
            }
        }

        // fromJson special form: `T.fromJson(value)` (ADR-028). Intercept before the receiver
        // is inferred as a value, since `T` is a type name, not a runtime value.
        if method == "fromJson" && !partial {
            if let Some(arg_exprs) = args {
                if arg_exprs.len() == 1 {
                    if let Some(result) =
                        self.try_from_json_special_form(receiver, &arg_exprs[0], span)
                    {
                        return result;
                    }
                }
            }
        }

        // DESUGAR `recv.method(args)` -> `method(recv, args)` and route through the SINGLE
        // callee-resolution path (`infer_call`). Cluster 3 (docs/COMPILER_COHERENCE.md): this
        // collapses the hand-mirrored second copy of the call rule that historically drifted out of
        // sync -- bug #4 (the dot-call capture drop, fixed in 0fc257a3) was one such forgotten rule.
        // Every rule `infer_call` runs (overload selection ADR-014, expected-result seeding +
        // receiver-push ADR-017, literal-representation adoption, numeric-bound enforcement,
        // stream-arg affine consume + combinator retyping, method-name span colouring and capture
        // recording via `infer_ident`) now applies to the dot form FOR FREE, with no second body to
        // maintain.
        //
        // ADR-017 receiver-push preservation: the receiver becomes arg 0 of the synthesized call.
        // `infer_call` seeds type-param substitutions from the expected result against the method's
        // declared return BEFORE inferring any argument; then, for a `Call`/`DotCall` arg whose
        // substituted parameter is fully determined, it pushes that type down via `check_expr` (the
        // `call_arg_against_determined_param` rule). For arg 0 that derives EXACTLY the receiver hint
        // this branch used to compute by hand (`apply_type_subs(params[0], seed)`), so the
        // `stops.map(...).fromEntries()` chain still propagates the solved `T` back to the receiver.
        // The empty/array/object-literal receiver representation adoption is likewise covered by
        // `infer_call`'s arg-0 literal-against-concrete-param rules.
        //
        // The method-name span colouring (`span_type_map`) and the dot-call-only capture recording
        // are produced by `infer_ident` when it resolves the synthesized `Ident(method, method_span)`
        // callee -- the same shared `record_capture_in_enclosing_fns` the free-variable path uses, so
        // the historically-forgotten capture rule (bug #4) cannot drift again.
        let synthetic_args: Vec<Expr> = std::iter::once(receiver.clone())
            .chain(
                args.as_ref()
                    .map(|a| a.iter().cloned().collect::<Vec<_>>())
                    .unwrap_or_default(),
            )
            .collect();
        let synthetic_func = Expr::Ident(method.to_string(), method_span);
        // Re-stash the expected result so `infer_call` consumes it for ADR-017 seeding/push (it was
        // `take`n at the top of this fn to keep it out of the early special-form paths above).
        self.expected_call_result = expected_result;
        let typed = self.infer_call(&synthetic_func, &synthetic_args, partial, span);
        typed.map_err(|mut error| {
            if args.is_none() {
                self.add_field_read_help(receiver, method, &mut error);
            }
            error
        })
    }

    pub(crate) fn is_tail_call(&self, func_expr: &Expr) -> bool {
        if !self.in_tail_position {
            return false;
        }
        if let Some(ref current_fn) = self.current_function {
            if let Expr::Ident(name, _) = func_expr {
                return name == current_fn;
            }
        }
        false
    }
}

/// A type parameter fixed by the literal argument `at` alone, at the literal's `default` type.
struct LiteralBound {
    id: u32,
    at: usize,
    default: Type,
}

/// The type parameters that literals fix and no other argument does (callbacks apart, and those
/// the expected result seeded).
fn literal_bound_params(
    args: &[Expr],
    params: &[Type],
    seeds: &std::collections::HashMap<u32, Type>,
    typed: &[Option<TypedExpr>],
) -> Vec<LiteralBound> {
    let mentions = |ty: &Type, id: u32| {
        let probe: std::collections::HashMap<u32, Type> = [(id, Type::Null)].into_iter().collect();
        apply_type_subs(ty, &probe) != *ty
    };
    let mut bound = Vec::new();
    for (at, (arg, param)) in args.iter().zip(params).enumerate() {
        let Type::TypeVar(id) = *param else { continue };
        if id == u32::MAX || seeds.contains_key(&id) || !is_unfixed_literal(arg) {
            continue;
        }
        let elsewhere = args.iter().zip(params).any(|(a, p)| {
            !matches!(a, Expr::Function { .. }) && !is_unfixed_literal(a) && mentions(p, id)
        });
        if let (false, Some(t)) = (elsewhere, &typed[at]) {
            bound.push(LiteralBound { id, at, default: t.ty() });
        }
    }
    bound
}

/// Whether `expr` is a literal whose type its context can choose.
pub(super) fn is_unfixed_literal(expr: &Expr) -> bool {
    use lin_parse::ast::{ArrayElement, UnaryOp};
    match expr {
        Expr::IntLit(_, None, _) | Expr::FloatLit(_, None, _) | Expr::StringLit(..) | Expr::BoolLit(..) => true,
        Expr::UnaryOp { op: UnaryOp::Neg, operand, .. } => is_unfixed_literal(operand),
        Expr::Array(elements, ..) => elements.iter().all(|e| matches!(e, ArrayElement::Expr(e) if is_unfixed_literal(e))),
        Expr::Object(fields, ..) => fields.iter().all(|f| {
            matches!(f, lin_parse::ast::ObjectField::Pair(Expr::StringLit(..), value) if is_unfixed_literal(value))
        }),
        _ => false,
    }
}

const NO_MATCHING_OVERLOAD: &str = "no matching overload";

/// The literal type of a string or unsuffixed integer literal.
fn literal_type(expr: &Expr) -> Option<Type> {
    use lin_parse::ast::UnaryOp;
    match expr {
        Expr::StringLit(s, _) => Some(Type::StrLit(s.clone())),
        Expr::IntLit(v, None, _) => Some(Type::IntLit(*v)),
        Expr::UnaryOp { op: UnaryOp::Neg, operand, .. } => match operand.as_ref() {
            Expr::IntLit(v, None, _) => v.checked_neg().map(Type::IntLit),
            _ => None,
        },
        _ => None,
    }
}

/// The std/iter combinator exports that dispatch to a `lin_stream_*` backend when their iterable
/// arg0 is a Stream (the SAME set as `stream_combinator_intrinsic_name` in lin-ir/src/lower.rs and
/// the re-typing set in `streamish_combinator_ret` above). On a definitely-stream arg0 the IR
/// redirects the call to the lazy backend, which MOVES the stream — so these consume it too.
/// `concat` takes TWO streams; BOTH are moved into the ConcatSource (handled by per-argument
/// consumption below, not arity-special-cased here).
pub(super) fn is_std_iter_stream_combinator(export_name: &str) -> bool {
    matches!(
        export_name,
        "map" | "filter" | "take" | "drop" | "flatMap" | "takeWhile" | "dropWhile"
            | "flatten" | "concat" | "reduce" | "find" | "some" | "every" | "while" | "for"
            | "sliding" | "pairwise" | "intersperse" | "dedup" | "zipWith"
    )
}

/// True when `param_ty` can structurally ACCEPT a `Stream` argument: a `Stream<U>` (incl. the
/// bare `Stream` = `Stream<AnyVal>` the stdlib adapters declare), the `AnyVal`/inference wildcard
/// (`TypeVar` — the `AnyVal`-typed combinator params like `concat`'s, or an unsubstituted generic),
/// or a union that has any such member (a streamish iterable union). Used by the dot-call arg
/// compatibility carve-out: a streamish argument flowing into a stream-accepting param is governed
/// by the dedicated streamish typing/consume logic, not the structural `arg_compatible` check.
fn param_accepts_stream(param_ty: &Type) -> bool {
    match param_ty {
        Type::Stream(_) => true,
        Type::TypeVar(_) => true,
        Type::Union(variants) => variants.iter().any(param_accepts_stream),
        _ => false,
    }
}

/// The element type of a definitely-stream receiver (`Stream<T>` or `Stream<T> | Error`), else None.
fn stream_elem_of(ty: &Type) -> Option<Type> {
    match ty {
        Type::Stream(t) => Some((**t).clone()),
        Type::Union(variants) => {
            // `Stream<A> | Stream<B>`: only a single agreed element type is preserved.
            let mut elems = variants.iter().filter_map(|v| match v {
                Type::Stream(t) => Some((**t).clone()),
                _ => None,
            });
            let first = elems.next()?;
            elems.all(|e| e == first).then_some(first)
        }
        _ => None,
    }
}

/// True when `ty` can ONLY be a `Stream` at runtime — a bare `Stream`, or a union whose every
/// non-`Error` member is a Stream (e.g. the `Stream<…> | Error` shape a source intrinsic returns).
/// Distinct from `type_is_streamish`, which is true for ANY union that merely *includes* a Stream
/// (e.g. the `Array | Iterator | Stream` Iterable union). Receiver-dependent combinator re-typing
/// keys on THIS predicate: a mixed Iterable union has a live array branch, so its eager array
/// return must survive; only a definite-stream receiver flips the result to the stream-shaped type.
fn is_definitely_stream(ty: &Type) -> bool {
    match ty {
        Type::Stream(_) => true,
        Type::Union(variants) => {
            let mut saw_stream = false;
            for v in variants {
                match v {
                    Type::Stream(_) => saw_stream = true,
                    // An Error arm is tolerated (a source intrinsic's `Stream | Error`); any other
                    // non-stream member means the receiver could be a non-stream → not definite.
                    other if is_error_shape(other) => {}
                    _ => return false,
                }
            }
            saw_stream
        }
        _ => false,
    }
}

/// True if `ty` is the canonical fallible-stdlib Error object shape (`{type, message}`), the arm a
/// source intrinsic unions onto a `Stream`. Compared structurally against `resolve::error_type()`.
fn is_error_shape(ty: &Type) -> bool {
    ty == &crate::resolve::error_type()
}

/// `Promise<Promise<T>>` is `Promise<T>` (runtime flattening, spec §32.2.3), at any depth.
fn flatten_nested_promise(ty: Type) -> Type {
    match ty {
        Type::Promise(inner) => match *inner {
            Type::Promise(_) => flatten_nested_promise(*inner),
            other => Type::Promise(Box::new(other)),
        },
        other => other,
    }
}

/// Walk `ty` collecting, for each `Type::Named(n)` reachable, the resolved body of `n` (from
/// the type environment) into `out` (deduplicated). Recurses into each collected body so
/// mutually-recursive named types are all captured. Recursion is bounded by `seen`.
pub(crate) fn collect_named_defs(
    env: &crate::env::TypeEnv,
    ty: &Type,
    seen: &mut std::collections::HashSet<String>,
    out: &mut Vec<(String, Type)>,
) {
    match ty {
        Type::Named(n) => {
            if seen.insert(n.clone()) {
                if let Some(decl) = env.lookup_type(n) {
                    if decl.params.is_empty() {
                        let body = decl.body.clone();
                        out.push((n.clone(), body.clone()));
                        collect_named_defs(env, &body, seen, out);
                    }
                }
            }
        }
        Type::Array(inner) | Type::Iterator(inner) | Type::Stream(inner) | Type::Shared(inner) => collect_named_defs(env, inner, seen, out),
        Type::Map { value, .. } => collect_named_defs(env, value, seen, out),
        Type::FixedArray(elems) => {
            for e in elems {
                collect_named_defs(env, e, seen, out);
            }
        }
        Type::Union(vs) => {
            for v in vs {
                collect_named_defs(env, v, seen, out);
            }
        }
        Type::Object { fields, .. } => {
            for v in fields.values() {
                collect_named_defs(env, v, seen, out);
            }
        }
        Type::Function { params, ret, .. } => {
            for p in params {
                collect_named_defs(env, p, seen, out);
            }
            collect_named_defs(env, ret, seen, out);
        }
        _ => {}
    }
}

/// Whether a parameter other than the `i`th holds `id` inside a container or record, where an argument
/// fixes it: a bare `T` widens to take a wider argument, and a function parameter takes what it is given.
fn asks_by_argument(params: &[Type], i: usize, id: u32) -> bool {
    params.iter().enumerate().any(|(j, param)| {
        if j == i || matches!(param, Type::TypeVar(_) | Type::Function { .. }) {
            return false;
        }
        let mut ids = Vec::new();
        super::collect_type_var_ids(param, &mut ids);
        ids.contains(&id)
    })
}

/// Whether an argument other than the `i`th is a literal that helps bind a type parameter.
fn binds_by_literal(args: &[Expr], params: &[Type], i: usize) -> bool {
    args.iter().zip(params).enumerate().any(|(j, (arg, param))| {
        let literal = match arg {
            Expr::Object(..) => true,
            Expr::Array(elems, _, _) => !elems.is_empty(),
            _ => false,
        };
        j != i && literal && type_mentions_generic_tv(param)
    })
}

/// Whether every record `from` can be has the keys of a record `to` can be, so that a list of the
/// one can be copied into a list of the other.
fn same_record_keys(from: &Type, to: &Type) -> bool {
    fn records(t: &Type) -> Option<Vec<Vec<&String>>> {
        let members = match t {
            Type::Union(members) => members.iter().collect(),
            other => vec![other],
        };
        members
            .into_iter()
            .map(|m| match m {
                Type::Object { fields, .. } if !fields.is_empty() => {
                    let mut keys: Vec<&String> = fields.keys().collect();
                    keys.sort();
                    Some(keys)
                }
                _ => None,
            })
            .collect()
    }
    records(from).zip(records(to)).is_some_and(|(from, to)| from.iter().all(|f| to.contains(f)))
}
