use crate::env::TypeEnv;
use crate::resolve::error_type;
use crate::types::Type;

/// Check if `value_type` is structurally compatible with `target_type`.
/// This implements the `has`-style compatibility used for function arguments and assignments.
/// Named types are not unfolded here; use `is_compatible_env` when an env is available.
pub fn is_compatible(value_type: &Type, target_type: &Type) -> bool {
    is_compatible_env(value_type, target_type, None, false, &mut 0)
}

/// The list a tuple of type `from` becomes when stored in `slot` (spec 5.3): `slot` itself, or the member
/// of a union that takes it. A union with a member for the tuple itself keeps the tuple.
pub fn list_slot_for<'a>(from: &Type, slot: &'a Type) -> Option<&'a Type> {
    if !matches!(from, Type::FixedArray(_)) {
        return None;
    }
    match slot {
        Type::Array(_) => Some(slot),
        Type::Union(members) => {
            let takes = |m: &&Type| is_compatible(from, m);
            if members.iter().filter(|m| matches!(m, Type::FixedArray(_))).any(|m| takes(&m)) {
                return None;
            }
            let lists = || members.iter().filter(|m| matches!(m, Type::Array(_)));
            lists().find(takes).or_else(|| lists().next())
        }
        _ => None,
    }
}

/// Env-aware compatibility check that can unfold Named types one level.
///
/// `lenient_json` controls the `AnyVal` (`TypeVar(u32::MAX)`) → concrete-target direction
/// (ADR-009). When `false` (user modules), an `AnyVal` value is NOT assignable to a fully
/// concrete target — it must be decoded via `fromJson` or narrowed via `is`/`has`. When
/// `true` (the trusted stdlib, whose wrappers forward `AnyVal` handles into concrete
/// intrinsic/foreign params by design), the old fully-permissive behaviour is kept.
pub fn is_compatible_env(
    value_type: &Type,
    target_type: &Type,
    env: Option<&TypeEnv>,
    lenient_json: bool,
    depth: &mut usize,
) -> bool {
    compat_impl(value_type, target_type, env, lenient_json, depth, false)
}

/// [`is_compatible_env`] for a value that is a record LITERAL (no spread) at the point it is
/// checked: the literal is EXACT, so a field it omits is truly absent and may fill a target field
/// whose type includes `Null` (ADR-021). Exactness covers only the literal's own record: it is
/// kept while the TARGET is unfolded (a `Named` alias, a union's members) and dropped for every
/// nested value (fields, map values, ...), which are ordinary, possibly widened values.
pub fn is_compatible_record_literal(value_type: &Type, target_type: &Type, env: Option<&TypeEnv>, lenient_json: bool) -> bool {
    compat_impl(value_type, target_type, env, lenient_json, &mut 0, true)
}

thread_local! {
    /// How far a container may be viewed at a looser element type in the comparison under way
    /// (see [`ViewAllowance`]).
    static VIEW_ALLOWANCE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Where a non-fresh array or map may be accepted at an element type that is not equivalent to its
/// own (`String[]` as `(String | Int32)[]`). The two share storage, so a write through the looser
/// view would put a value of the wrong type into the original. Only a call argument may take such a
/// view, because `lin-ir`'s `container_safety` then proves the callee never writes through it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ViewAllowance {
    /// No looser view anywhere.
    None,
    /// The argument itself may be a looser view; its elements, values and fields may not.
    TopLevel,
    /// The argument is an inline record parameter, whose fields `anon_safety` judges.
    Nested,
}

impl ViewAllowance {
    fn code(self) -> u8 {
        match self {
            ViewAllowance::None => 0,
            ViewAllowance::TopLevel => 1,
            ViewAllowance::Nested => 2,
        }
    }
}

/// Run `f` with looser container views allowed as `allowance` says.
pub fn with_view_allowance<R>(allowance: ViewAllowance, f: impl FnOnce() -> R) -> R {
    let saved = VIEW_ALLOWANCE.with(|v| v.replace(allowance.code()));
    let r = f();
    VIEW_ALLOWANCE.with(|v| v.set(saved));
    r
}

fn shared_view_note(have: &str, want: &str, elem: &str) -> String {
    format!(
        "`{have}` shares its storage with the `{want}` it would be viewed as, so a write of a `{elem}` through that view would put a value the original cannot hold into it; declare the original as `{want}`, or copy it (`[...x]`) into a new `{want}`. A function that only reads it can take it as an argument"
    )
}

/// True when a write of a `to` value through a view typed `from` cannot put a value of the wrong
/// type into the storage: every `to` is already a `from`.
fn view_is_exact(from: &Type, to: &Type, env: Option<&TypeEnv>, lenient_json: bool, depth: &mut usize) -> bool {
    matches!(from, Type::Never)
        || with_view_allowance(ViewAllowance::None, || is_compatible_env(to, from, env, lenient_json, depth))
}

fn compat_impl(
    value_type: &Type,
    target_type: &Type,
    env: Option<&TypeEnv>,
    lenient_json: bool,
    depth: &mut usize,
    exact_literal: bool,
) -> bool {
    let transparent = matches!(value_type, Type::Union(_) | Type::Named(_)) || matches!(target_type, Type::Union(_) | Type::Named(_));
    if transparent {
        return compat_inner(value_type, target_type, env, lenient_json, depth, exact_literal, false);
    }
    let allowance = VIEW_ALLOWANCE.with(|v| v.get());
    if allowance == 0 {
        return compat_inner(value_type, target_type, env, lenient_json, depth, exact_literal, false);
    }
    VIEW_ALLOWANCE.with(|v| v.set(if allowance == 2 { 2 } else { 0 }));
    let r = compat_inner(value_type, target_type, env, lenient_json, depth, exact_literal, true);
    VIEW_ALLOWANCE.with(|v| v.set(allowance));
    r
}

fn compat_inner(
    value_type: &Type,
    target_type: &Type,
    env: Option<&TypeEnv>,
    lenient_json: bool,
    depth: &mut usize,
    exact_literal: bool,
    view_ok: bool,
) -> bool {
    // Guard against infinite recursion in deeply nested recursive types.
    if *depth > 32 {
        return true;
    }

    if value_type == target_type {
        return true;
    }

    if !lenient_json && target_type.is_any_val() {
        note_widened(value_type);
    }

    // Unfold Named types one level before comparing.
    if let Type::Named(n) = value_type {
        if let Some(env) = env {
            if let Some(decl) = env.lookup_type(n) {
                if decl.params.is_empty() {
                    return compare_once(value_type, target_type, flags(lenient_json, false), || {
                        *depth += 1;
                        let result = is_compatible_env(&decl.body, target_type, Some(env), lenient_json, depth);
                        *depth -= 1;
                        result
                    });
                }
            }
        }
        // Named without env or with params: treat as compatible (unknown type)
        return true;
    }
    if let Type::Named(n) = target_type {
        if let Some(env) = env {
            if let Some(decl) = env.lookup_type(n) {
                if decl.params.is_empty() {
                    return compare_once(value_type, target_type, flags(lenient_json, exact_literal), || {
                        *depth += 1;
                        let result = compat_impl(value_type, &decl.body, Some(env), lenient_json, depth, exact_literal);
                        *depth -= 1;
                        result
                    });
                }
            }
        }
        return true;
    }

    match (value_type, target_type) {
        // Never is the bottom type: assignable to anything (kept ahead of the Shared arms so
        // `Never -> Shared<T>` stays compatible).
        (Type::Never, _) => true,
        (_, Type::Never) => false,

        // A RIGID type parameter (one of the generic function whose body is being checked, #508,
        // ADR-022) stands for any type, so the body must type-check for EVERY instantiation:
        // `f(x)` with `f: ({ "a": Int32 | Null }) => …` is wrong for `T = String`, `x` returned as
        // `T[]` or as another parameter `U` is wrong for most choices, and so is `1` returned as `T`.
        // A rigid `T` only flows into `T` itself, a union with a member that admits it, `AnyVal`, or
        // a non-rigid type variable (an inference var, or a callee's leftover parameter); and only
        // `T` (or such a variable, or `Never`) flows into it. Kept ahead of the opaque/`Shared`/
        // `Promise` arms so none of them decides first.
        (Type::TypeVar(id), target) if is_rigid_type_param(*id) && record_bound(*id).is_some() && !rigid_admits(target, *id) => {
            let b = record_bound(*id).unwrap();
            compat_impl(&b, target, env, lenient_json, depth, exact_literal)
        }
        (Type::TypeVar(id), target) if is_rigid_type_param(*id) => rigid_admits(target, *id),
        (value, Type::TypeVar(id)) if is_rigid_type_param(*id) => fits_rigid(value, *id, lenient_json),

        // `Shared<T>` is opaque and INVARIANT: it is compatible ONLY with another `Shared<U>`
        // (with compatible inner types). Crucially these arms come BEFORE the TypeVar/`AnyVal`
        // wildcard below, so a `Shared<T>` does NOT silently widen to `AnyVal` (which would let it
        // flow into any `AnyVal` parameter — e.g. `push(s, x)` — and defeat the accessor-only
        // guard). The only ops on a `Shared<T>` are the shared/get/set/withLock accessors, whose
        // intrinsic signatures take `Shared<T>` explicitly (ADR-043). Inner `AnyVal` (TypeVar MAX)
        // still matches via the recursive call, so `shared`'s generic `T` binds normally.
        (Type::Shared(a), Type::Shared(b)) => is_compatible_env(a, b, env, lenient_json, depth),
        (Type::Shared(_), _) => false,
        (_, Type::Shared(_)) => false,

        // `Stream<T>` is covariant in T (a `Stream<U>` flows into a `Stream<T>` when `U` is
        // compatible with `T`) but, like `Shared`, is opaque: it does NOT widen to `AnyVal` nor
        // unify with any other CONCRETE type, so the only legal operations are the stream-API
        // intrinsics whose signatures take `Stream<T>` explicitly. These arms come BEFORE the
        // `AnyVal` wildcard so a stream can never silently flow into an `AnyVal` sink (brief §1).
        //
        // The one exception is an inference/generic TypeVar on the OTHER side: `Stream` IS
        // spellable only via the intrinsic returns, so the stdlib's thin wrappers take it through
        // UNANNOTATED params (`readChunk = (s) => lin_stream_read(s)`) whose fresh inference var
        // must unify with `Stream<T>`. We therefore DON'T reject when the other side is a TypeVar
        // — that case falls through to the bidirectional-permissive TypeVar arm below (which both
        // accepts and lets the arg's inference var bind to the stream type). The `u32::MAX` AnyVal
        // wildcard is NOT a TypeVar exception here: a `Stream` must never widen to `AnyVal`, so the
        // explicit guards below reject it before the permissive arm.
        (Type::Stream(a), Type::Stream(b)) => is_compatible_env(a, b, env, lenient_json, depth),
        (Type::Stream(_), Type::TypeVar(n)) if *n == u32::MAX => false,
        (Type::TypeVar(n), Type::Stream(_)) if *n == u32::MAX => false,
        (Type::Stream(_), Type::TypeVar(_)) | (Type::TypeVar(_), Type::Stream(_)) => true,
        // A `Stream` flowing into / out of a UNION must consult the union (e.g. `Stream<UInt8[]>`
        // into `Array | Iterator | Stream<T>` — the stream-`for`/intrinsic iterable param — must
        // match the `Stream` variant). Defer to the union rules below rather than rejecting here.
        (Type::Stream(_), Type::Union(_)) | (Type::Union(_), Type::Stream(_)) => {
            // fall through to the Union arms (handled after this match block via a re-dispatch).
            return union_compat(value_type, target_type, env, lenient_json, depth);
        }
        (Type::Stream(_), _) => false,
        (_, Type::Stream(_)) => false,

        // `Promise<T>` — opaque, covariant, and (like `Shared`/`Stream`) never widens to `AnyVal`,
        // so a promise can only flow into another `Promise<U>` (compatible inner). The MAX/AnyVal
        // wildcard is rejected explicitly before the permissive non-MAX-TypeVar arm; a Promise into
        // a union defers to the union rules (e.g. `Promise<T>` into `Promise<T> | Error`).
        (Type::Promise(a), Type::Promise(b)) => is_compatible_env(a, b, env, lenient_json, depth),
        (Type::Promise(_), Type::TypeVar(n)) if *n == u32::MAX => false,
        (Type::TypeVar(n), Type::Promise(_)) if *n == u32::MAX => false,
        (Type::Promise(_), Type::TypeVar(_)) | (Type::TypeVar(_), Type::Promise(_)) => true,
        (Type::Promise(_), Type::Union(_)) | (Type::Union(_), Type::Promise(_)) => {
            return union_compat(value_type, target_type, env, lenient_json, depth);
        }
        (Type::Promise(_), _) => false,
        (_, Type::Promise(_)) => false,

        // `Opaque(name)` — nominal opaque handles (TarEntry and future registered names).
        // Only compatible with itself (same name), or a TypeVar wildcard for generic contexts.
        // Never widens to AnyVal. Mismatched names are hard-rejected.
        // Type arguments (`Worker<Msg, Reply>`, ADR-040) are INVARIANT: each pair must be
        // compatible in both directions. A handle is mutable-capability-like (you send `Msg` in and
        // read `Reply` out), so neither direction of widening is sound.
        (Type::Opaque(a, xa), Type::Opaque(b, xb)) if a == b => {
            xa.len() == xb.len()
                && xa.iter().zip(xb.iter()).all(|(x, y)| {
                    // `AnyVal` is compatible both ways with everything, so invariance also demands that
                    // neither side is `AnyVal` where the other is concrete (else `Worker<AnyVal, AnyVal>`
                    // would let any message reach a `Worker<String, String>`).
                    is_compatible_env(x, y, env, lenient_json, depth)
                        && is_compatible_env(y, x, env, lenient_json, depth)
                        && mentions_anyval(x, env, false, 0) == mentions_anyval(y, env, false, 0)
                })
        }
        (Type::Opaque(..), Type::Opaque(..)) => false,
        (Type::Opaque(..), Type::TypeVar(n)) if *n == u32::MAX => false,
        (Type::TypeVar(n), Type::Opaque(..)) if *n == u32::MAX => false,
        (Type::Opaque(..), Type::TypeVar(_)) | (Type::TypeVar(_), Type::Opaque(..)) => true,
        (Type::Opaque(..), Type::Union(_)) | (Type::Union(_), Type::Opaque(..)) => {
            return union_compat(value_type, target_type, env, lenient_json, depth);
        }
        (Type::Opaque(..), _) => false,
        (_, Type::Opaque(..)) => false,

        // `Function` — a callable value. A `Function` must NOT silently widen to `AnyVal`
        // (TypeVar(u32::MAX)). If allowed, stdlib authors could declare params as `AnyVal`
        // when they actually mean a specific function type, and callers would silently pass
        // function arguments with no arity/signature checking. The covariant-sink arm
        // `(_, TypeVar(MAX)) => true` below would otherwise pass functions through unchecked.
        //
        // Only the Function→AnyVal direction is rejected here (value=Function, target=AnyVal).
        // The REVERSE (AnyVal→Function, i.e. TypeVar(MAX) flowing into a function param) remains
        // permissive: this is the stdlib's trusted internal forwarding pattern. The original
        // comment in the lenient-decode arm explicitly lists "functions" as a permissive
        // AnyVal→concrete category. Rejecting that direction would break the stdlib's internal
        // plumbing. The `(TypeVar(MAX), target)` arm below governs that path.
        // The rule covers any source that CONTAINS a function (record field, array element, map value,
        // union member, nested to any depth): the value would be read back dynamically and its
        // functions called with unchecked arguments (#468, #473).
        (v, Type::TypeVar(n)) if *n == u32::MAX && !lenient_json && contains_function(v, env, 0) => false,

        // Anything is assignable INTO AnyVal (covariant sink): concrete T -> AnyVal. (ADR-009)
        // This INCLUDES a typed index-signature map `{ String: T }` -> AnyVal: a `LinMap` widened to
        // `AnyVal` is only ever read back through the tag-aware `lin_*_any` bridges (keys/values/
        // entries), which dispatch on the runtime tag, so the widening is representation-safe. This
        // arm must stay AHEAD of the `AnyVal -> Map` rejection below so `keys(typedMap)` still works.
        (_, Type::TypeVar(n)) if *n == u32::MAX => true,

        // `AnyVal -> { String: T }` (index-signature map, ADR-026): REJECT in BOTH directions of
        // trust. An `AnyVal` value's runtime payload is a `LinObject` (or any tag), NOT a `LinMap`;
        // relabelling it to the map type at the call boundary does not convert the representation,
        // so the callee then reads `LinObject` memory as a `LinMap` and corrupts it. There is
        // intentionally no implicit `AnyVal -> { String: T }` coercion (§5.1.1, §6.3) — the value
        // must be decoded via `fromJson`/narrowing. Crucially this guard sits BEFORE the lenient
        // `AnyVal -> concrete` arm below, so even the trusted stdlib cannot manufacture the coercion
        // (the same memory-safety precedent as the `Shared`/`Stream` arms above: a representational
        // mismatch is unsound regardless of who wrote the code). `Map -> AnyVal` is handled by the
        // covariant-sink arm above and stays sound; `Map -> Map` covariance is below.
        // EXCEPTION (ADR-026 revised): an `AnyVal` value DOES flow into a map parameter whose key is
        // a QUANTIFIED-GENERIC type-parameter (`<K, V>(obj: { K: V })`, key ≥9001) — the `keys`
        // wrapper. This is safe where the plain `AnyVal -> { String: V }` coercion is not, because
        // `keys` reads the value through the tag-aware `lin_tagged_keys` bridge (which inspects the
        // runtime tag: a non-object `AnyVal` yields an empty result, never a `LinObject`-as-`LinMap`
        // misread). The result is `String[]` (the key var stays unbound → defaulted in `infer_call`).
        // Must precede the blanket reject below.
        (Type::TypeVar(s), Type::Map { key, value, .. })
            if *s == u32::MAX
                && matches!(**key, Type::TypeVar(id) if (9001..u32::MAX).contains(&id))
                && matches!(**value, Type::TypeVar(id) if (9001..u32::MAX).contains(&id)) =>
        {
            true
        }
        (Type::TypeVar(s), Type::Map { .. }) if *s == u32::MAX => false,

        // AnyVal -> a type holding a list that would be read at the wrong layout: rejected (#1064, see
        // `holds_unconverted_list`).
        (Type::TypeVar(s), target) if *s == u32::MAX && !lenient_json && holds_unconverted_list(target, env) => false,

        // AnyVal -> a concrete structured Object (one with a required, non-nullable field):
        // this is the silent-unvalidated-decode hazard the cast-hole fix targets — e.g.
        // `val p: Person = readJson(...)`. Reject in user code; the value must be decoded
        // via `fromJson` or narrowed via `is`/`has` (ADR-009). The trusted stdlib
        // (lenient_json) keeps the old permissive behaviour. AnyVal flowing into scalars,
        // arrays, opaque handles (`Int64`/`Int32`), buffers (`UInt8[]`), open objects (`{}`),
        // functions, iterators, or anything still containing a TypeVar stays permissive:
        // those are the language's pervasive handle/buffer/polymorphic-return patterns, not
        // structured decodes (see ADR-009 for why the line is drawn at required-field objects).
        (Type::TypeVar(s), target) if *s == u32::MAX => {
            lenient_json || !requires_structured_decode(target, env, depth)
        }
        // Non-MAX inference / generic / intrinsic TypeVars stay bidirectionally permissive.
        (_, Type::TypeVar(_)) | (Type::TypeVar(_), _) => true,

        // Singleton string-literal types (ADR-010). A `StrLit("x")` is a `String` at runtime;
        // these rules constrain only check-time assignability:
        //  1. two literals are compatible iff equal (unequal => reject; the equal case is also
        //     caught by the `value_type == target_type` fast path above, but the explicit arm
        //     stops an unequal pair falling through to a later, wrong branch).
        //  2. a literal widens to the open `String` type.
        //  3. `String` is NOT assignable to a literal type — load-bearing rejection: an arbitrary
        //     string is not statically known to equal the singleton.
        (Type::StrLit(a), Type::StrLit(b)) => a == b,
        (Type::StrLit(_), Type::Str) => true,
        (Type::Str, Type::StrLit(_)) => false,

        // Singleton integer-literal types. An `IntLit(n)` is an `Int32` at runtime; the rules
        // mirror `StrLit`:
        //  1. two literals are compatible iff equal.
        //  2. a literal widens to any integer family type (Int32 is the canonical default).
        //  3. a bare integer type is NOT assignable to a specific literal — an arbitrary Int32
        //     is not statically known to equal the singleton value.
        (Type::IntLit(a), Type::IntLit(b)) => a == b,
        (Type::IntLit(n), t) if t.is_integer() => int_literal_fits(*n, t),
        (t, Type::IntLit(_)) if t.is_integer() => false,

        // Numeric widening: narrower assignable to wider
        (a, b) if a.is_numeric() && b.is_numeric() => is_numeric_compatible(a, b),

        // Union on the value side: every variant must be compatible with target
        (Type::Union(variants), target) => {
            variants.iter().all(|v| is_compatible_env(v, target, env, lenient_json, depth))
        }

        // Union on the target side: value must be compatible with at least one variant
        (value @ Type::Object { .. }, Type::Union(variants)) => {
            compare_once(value, target_type, flags(lenient_json, exact_literal), || {
                variants.iter().any(|v| compat_impl(value, v, env, lenient_json, depth, exact_literal))
            })
        }
        (value, Type::Union(variants)) => {
            variants.iter().any(|v| compat_impl(value, v, env, lenient_json, depth, exact_literal))
        }

        // Array covariance
        // Containers are NOT converted on assignment, so an `AnyVal` element read back through a
        // concrete element type would be misread (boxed value as flat scalar). Reject
        // `AnyVal[] -> T[]` (ADR-009); decode via `fromJson`/narrowing instead.
        (Type::Array(a), Type::Array(b)) if anyval_into_concrete(a, b, env) => false,
        // Containers are INVARIANT in their element type for a non-fresh value (simplification
        // stage 7, decision 4): a concrete `T[]` is no longer assignable to `AnyVal[]` (the reverse
        // direction is already rejected above), so a typed array is never viewed in place at another
        // element type. The WHOLE array may still be passed where `AnyVal` is expected, and a fresh
        // literal adopts the expected element type before it is compared. Use `<T>` for code that
        // accepts any array.
        (Type::Array(a), Type::Array(b)) if concrete_into_anyval(a, b) => false,
        // Mutable containers are INVARIANT in their numeric element type (ADR-020): a widening
        // `UInt8[] -> Int32[]` would let the receiver write an out-of-range value into the narrow array.
        (Type::Array(a), Type::Array(b)) if numeric_widened(a, b) => false,
        // A number held in a list or map cannot be converted where it is, so neither is read as one of
        // a union that lacks its type.
        (Type::Array(a), Type::Array(b)) if number_needs_conversion(a, b) => false,
        (Type::Array(a), Type::Array(b)) => {
            is_compatible_env(a, b, env, lenient_json, depth) && (view_ok || view_is_exact(a, b, env, lenient_json, depth))
        }

        // Fixed arrays hold their elements the same way: reject AnyVal element -> concrete (ADR-009).
        (Type::FixedArray(elements), Type::Array(elem_ty))
            if elements.iter().any(|e| anyval_into_concrete(e, elem_ty, env)) =>
        {
            false
        }
        (Type::FixedArray(a), Type::FixedArray(b))
            if a.len() == b.len() && a.iter().zip(b.iter()).any(|(x, y)| anyval_into_concrete(x, y, env)) =>
        {
            false
        }

        // Fixed array to unbounded array
        (Type::FixedArray(elements), Type::Array(elem_ty)) => {
            elements.iter().all(|e| is_compatible_env(e, elem_ty, env, lenient_json, depth))
                && (view_ok || elements.iter().all(|e| view_is_exact(e, elem_ty, env, lenient_json, depth)))
        }

        // Fixed array positional compatibility
        (Type::FixedArray(a), Type::FixedArray(b)) => {
            a.len() == b.len()
                && a.iter().zip(b.iter()).all(|(av, bv)| is_compatible_env(av, bv, env, lenient_json, depth))
        }

        // Object structural compatibility: value has all target fields with compatible types.
        // INVARIANT (Stage 0.5): apart from the missing-field rule below, the `sealed` marker is
        // IGNORED here — a sealed named-record type and an unsealed anonymous type with the same
        // fields remain mutually compatible, and a wider AnyVal is still assignable where a named
        // type is expected. See PERFORMANCE.md § Packed records (sealed = representation-only).
        //
        // A missing field is allowed when the target field type includes Null AND the value is
        // EXACT (ADR-021, #492): a packed sealed record (holding exactly its type's fields: a
        // wider value is projected into it, PERFORMANCE.md § Packed records; see `value_is_exact`) or a record literal (see
        // `is_compatible_record_literal`). An open (unsealed) record type may be a WIDENED view of a
        // record that does carry the field, with any type (`val e: {} = { "a": "hello" }` or an
        // `(o: { "b": Int32 })` parameter), so letting it fill `"a": Int32 | Null` would read a
        // String as an Int32.
        (Type::Object { fields: value_fields, sealed: value_sealed, .. }, Type::Object { fields: target_fields, .. }) => {
            // Field values are ordinary values (`is_compatible_env` below): the literal exemption
            // covers only this record.
            let exact = value_is_exact(value_type, *value_sealed, exact_literal);
            target_fields.iter().all(|(key, target_ty)| {
                match value_fields.get(key) {
                    // Record fields are not converted either (ADR-009). A record LITERAL's field is
                    // the exception: the literal is built at the target's layout, so each field is a
                    // fresh conversion, which is a checked unbox out of `AnyVal` (ADR-009).
                    Some(vt) if !exact_literal && anyval_into_concrete(vt, target_ty, env) => false,
                    // Record fields are INVARIANT in their numeric type (ADR-020): a `{ "x": UInt8 }`
                    // aliased as `{ "x": Int32 }` would let the receiver write an out-of-range value.
                    Some(vt) if field_numeric_widened(vt, target_ty) => false,
                    Some(vt) => is_compatible_env(vt, target_ty, env, lenient_json, depth),
                    None => exact && is_compatible_env(&Type::Null, target_ty, env, lenient_json, depth),
                }
            })
        }

        // Function compatibility: contravariant params, covariant return
        (
            Type::Function { params: vp, ret: vr, opaque: vo, .. },
            Type::Function { params: tp, ret: tr, opaque: to, .. },
        ) => {
            // The bare `Function` annotation (the explicit `opaque` marker, NOT the signature
            // shape) accepts / is accepted by any function regardless of arity. A shape test here
            // also matched any all-TypeVar signature, so a 2-param `(AnyVal, AnyVal) => AnyVal` or
            // a generic function passed where `(Int32) => Int32` is expected type-checked and then
            // read garbage arguments.
            if *vo || *to {
                return true;
            }
            // A function whose parameters have no written type is, against each function type it is used
            // as, the function of that type's parameters: `(x) => x` returns what it is given.
            let instantiated = instantiate_params(vp, tp).map(|subs| {
                let params: Vec<Type> = vp.iter().map(|p| crate::zonk::zonk_type(p, &subs)).collect();
                // A function type with a `Null` result discards whatever is returned.
                let ret = if matches!(**tr, Type::Null) { (**vr).clone() } else { crate::zonk::zonk_type(vr, &subs) };
                (params, ret)
            });
            let (vp, vr) = match &instantiated {
                Some((params, ret)) => (params, ret),
                None => (vp, &**vr),
            };
            // Dynamic (AnyVal / generic-variable) signatures: a function whose params and return
            // are all type variables is compatible with any function type of the SAME arity (the
            // variables unify with whatever concrete types the other side has; `AnyVal` is the
            // dynamic top type). The arity MUST match: this used to ignore arity, so a 2-param
            // `(AnyVal, AnyVal) => AnyVal` or a generic 2-param function passed where
            // `(Int32) => Int32` is expected type-checked and then read garbage arguments.
            let dynamic_sig = |ps: &Vec<Type>, r: &Type| {
                ps.iter().all(|p| matches!(p, Type::TypeVar(_))) && matches!(r, Type::TypeVar(_))
            };
            if vp.len() == tp.len() && (dynamic_sig(tp, tr) || dynamic_sig(vp, vr)) {
                // An `AnyVal` return still takes no function.
                if tr.is_any_val() && !lenient_json {
                    note_widened(vr);
                    return !contains_function(vr, env, 0);
                }
                return true;
            }
            // ARITY-WIDTH SUBTYPING (iterator-callback index param). A callback that declares
            // FEWER parameters is assignable where MORE are expected, PROVIDED every EXTRA expected
            // trailing parameter is `Int32`. This is the type-system half of the optional 0-based
            // index parameter on the iterable combinators (`for`/`map`/`filter`/`reduce`/`while`
            // and the derived `find`/`some`/…): the intrinsic / wrapper signatures expect a
            // `(T, Int32) => …` (or reduce's `(U, T, Int32) => U`) callback, but a user's 1-arg
            // (reduce: 2-arg) lambda must still flow through. The leniency is TIGHT: only extra
            // trailing `Int32` params are tolerated, so this does NOT open up arbitrary arity
            // subtyping (a value with EXTRA params, or extra non-`Int32` expected params, still
            // rejects). The common (leading) params and the return type are checked as usual.
            if vp.len() < tp.len() {
                let extra_all_int32 = tp[vp.len()..]
                    .iter()
                    .all(|t| matches!(t, Type::Int32));
                if extra_all_int32 {
                    let params_ok = vp
                        .iter()
                        .zip(tp.iter())
                        .all(|(v, t)| is_compatible_env(t, v, env, lenient_json, depth));
                    let ret_ok = is_compatible_env(vr, tr, env, lenient_json, depth);
                    return params_ok && ret_ok;
                }
                return false;
            }
            if vp.len() != tp.len() {
                return false;
            }
            // Contravariant: target params must be compatible with value params
            let params_ok = vp
                .iter()
                .zip(tp.iter())
                .all(|(v, t)| is_compatible_env(t, v, env, lenient_json, depth));
            // Covariant: value return must be compatible with target return
            let ret_ok = is_compatible_env(vr, tr, env, lenient_json, depth);
            params_ok && ret_ok
        }

        // Iterator covariance
        (Type::Iterator(a), Type::Iterator(b)) => is_compatible_env(a, b, env, lenient_json, depth),

        // The "any-map" sink `{ String: AnyVal }` (target key `String`, target value the AnyVal
        // wildcard `TypeVar(MAX)`) accepts a map with ANY key type — `{ UInt8: V }`,
        // `{ DateNumber: V }`, etc. — not just a String-keyed one. ALL map keys are stringified at
        // runtime regardless of their static key type, and `{ String: AnyVal }` is only ever read
        // back through the tag-aware `lin_*_any` bridges (the basis of `std/object`'s
        // `keys`/`values`/`entries`), so widening any-keyed map -> any-map sink is read-only and
        // representation-safe (ADR-026). The key relaxation is gated TIGHT to the AnyVal-valued sink
        // so it does NOT open up arbitrary `{ Int: V } -> { String: V }` cross-key assignment, which
        // could mask a genuine key-type mismatch in user code; a non-map argument still rejects (it
        // never reaches this Map↔Map arm). This arm must sit ahead of the strict `k1 == k2` covariance.
        (Type::Map { value: v1, .. }, Type::Map { key: k2, value: v2, .. })
            if matches!(**k2, Type::Str) && matches!(**v2, Type::TypeVar(n) if n == u32::MAX)
                && !concrete_into_anyval(v1, v2) =>
        {
            !numeric_widened(v1, v2) && is_compatible_env(v1, v2, env, lenient_json, depth)
        }

        // A fixed `Object` RECORD flowing into a map parameter whose key is a QUANTIFIED-GENERIC
        // type-parameter (`<K, V>(obj: { K: V })`, key TypeVar ≥9001 — only a function's own type
        // param resolves into this range; ADR-026 revised). This is the `std/object.keys` wrapper:
        // `keys({ "x": 1 })` passes a record into `keys = <K, V>(obj: { K: V }): K[]`. A record's
        // keys are strings at runtime, so binding `K = String` is sound, and `keys` only READS the
        // map (no write-back), so no mutation observes the record as a hashed map. Gated TIGHT to a
        // quantified-generic key so it never admits an arbitrary `Object -> { String: V }` (a concrete
        // map target) cross-shape assignment, which would mask a genuine record-vs-map mismatch.
        (Type::Object { .. }, Type::Map { key: k2, value: v2, .. })
            if matches!(**k2, Type::TypeVar(id) if (9001..u32::MAX).contains(&id))
                && matches!(**v2, Type::TypeVar(id) if (9001..u32::MAX).contains(&id)) =>
        {
            true
        }

        // Index-signature map covariance (`{ String: U }` -> `{ String: T }` when U compat T).
        // A `Map` is its OWN thing — NOT structurally compatible with a fixed `Object` record in
        // either direction (a value is one or the other; ADR-026). A non-`Map` value can only
        // flow into a `Map` target via the TypeVar/AnyVal arms above (and `AnyVal -> Map` is gated as a
        // structured decode in user code).
        // `{ K: AnyVal } -> { K: Concrete }` is rejected (ADR-009): no value conversion happens.
        (Type::Map { value: v1, .. }, Type::Map { value: v2, .. }) if anyval_into_concrete(v1, v2, env) => false,
        (Type::Map { value: v1, .. }, Type::Map { value: v2, .. }) if numeric_widened(v1, v2) => false,
        (Type::Map { value: v1, .. }, Type::Map { value: v2, .. }) if number_needs_conversion(v1, v2) => false,
        // Map values are invariant too (stage 7, decision 4): `{ K: T } -> { K: AnyVal }` is rejected.
        (Type::Map { value: v1, .. }, Type::Map { value: v2, .. }) if concrete_into_anyval(v1, v2) => false,
        (Type::Map { key: k1, value: v1, .. }, Type::Map { key: k2, value: v2, .. }) => {
            k1 == k2
                && is_compatible_env(v1, v2, env, lenient_json, depth)
                && (view_ok || view_is_exact(v1, v2, env, lenient_json, depth))
        }

        _ => false,
    }
}

/// True when `t` is (or is a union / alias with a member that is) `AnyVal` or any other type
/// variable: a slot of that type holds the box itself, so nothing is converted into it.
pub fn mentions_anyval_or_typevar(t: &Type, env: Option<&TypeEnv>) -> bool {
    mentions_anyval(t, env, true, 0)
}

/// True when `t` (unfolding non-generic `Named` aliases and union variants) is or contains the
/// dynamic `AnyVal` wildcard (`TypeVar(MAX)`). With `any_typevar`, ANY `TypeVar` counts (used for
/// the target side, where a generic/inference variable is as permissive as `AnyVal`).
fn mentions_anyval(t: &Type, env: Option<&TypeEnv>, any_typevar: bool, depth: usize) -> bool {
    if depth > 16 {
        return true;
    }
    match t {
        Type::TypeVar(n) => any_typevar || *n == u32::MAX,
        Type::Union(vs) => vs.iter().any(|v| mentions_anyval(v, env, any_typevar, depth + 1)),
        Type::Named(n) => match env.and_then(|e| e.lookup_type(n)) {
            Some(decl) if decl.params.is_empty() => mentions_anyval(&decl.body, env, any_typevar, depth + 1),
            // Unknown / generic alias: be permissive (never reject on what we cannot see).
            _ => any_typevar,
        },
        _ => false,
    }
}

/// True when a container's element/value/field type is (or contains, via union/alias) the dynamic
/// `AnyVal` and the target's contains none. Containers are not converted on assignment, so the
/// contents would be read back in the wrong representation (ADR-009).
/// True when `from` and `to` are distinct numeric types (so `from -> to` would be a numeric
/// widening). Used to make Array/Map element types invariant (ADR-020).
fn numeric_widened(from: &Type, to: &Type) -> bool {
    (from.is_numeric() && to.is_numeric() && from != to) || literal_storage_differs(from, to)
}

/// True when integer literal `n` is representable in the integer type `t`.
fn int_literal_fits(n: i64, t: &Type) -> bool {
    let bits = u32::from(t.bit_width().unwrap_or(64));
    if t.is_signed() {
        bits >= 64 || (-(1i64 << (bits - 1))..(1i64 << (bits - 1))).contains(&n)
    } else {
        n >= 0 && (bits >= 64 || n < (1i64 << bits))
    }
}

/// The integer type holding values of `t`: an integer type itself, or the storage type of the integer
/// literal members of a literal type / union (ignoring `Null`, string literals and other members).
fn int_repr(t: &Type) -> Option<Type> {
    if t.is_numeric() {
        return Some(t.clone());
    }
    let lits: Vec<Type> = match t {
        Type::IntLit(_) => vec![t.clone()],
        Type::Union(ms) => ms.iter().filter(|m| matches!(m, Type::IntLit(_))).cloned().collect(),
        _ => return None,
    };
    if lits.is_empty() {
        return None;
    }
    Type::Union(lits).int_lit_storage()
}

/// A mutable container's element, value or field type changes storage width: an integer-literal type
/// or union read at a different integer width than it was written (`(1|2)[]` as `(1|2|5000000000)[]`).
fn literal_storage_differs(from: &Type, to: &Type) -> bool {
    let has_lit = |t: &Type| match t {
        Type::IntLit(_) => true,
        Type::Union(ms) => ms.iter().any(|m| matches!(m, Type::IntLit(_))),
        _ => false,
    };
    (has_lit(from) || has_lit(to)) && matches!((int_repr(from), int_repr(to)), (Some(a), Some(b)) if a != b)
}

/// Record-field invariance (ADR-020): true when a field of type `from` would be numerically widened
/// to `to`, looking through unions (`UInt8 | Null -> Int32 | Null`).
fn field_numeric_widened(from: &Type, to: &Type) -> bool {
    if literal_storage_differs(from, to) {
        return true;
    }
    match (from, to) {
        (Type::Union(vs), _) => vs.iter().any(|v| field_numeric_widened(v, to)),
        (v, Type::Union(ts)) if v.is_numeric() => {
            !ts.iter().any(|t| t == v) && ts.iter().any(|t| t.is_numeric())
        }
        _ => numeric_widened(from, to),
    }
}

/// Stage 7 / decision 4: a concrete (type-variable-free) element or value type flowing into the dynamic
/// `AnyVal` element or value type of a container. Unresolved inference variables and generic
/// parameters are NOT rejected (`from.contains_type_var()`), so a generic body and an element type
/// still being inferred keep working.
fn concrete_into_anyval(from: &Type, to: &Type) -> bool {
    to.is_any_val() && !from.contains_type_var() && !matches!(from, Type::Never)
}

/// A function value of type `value` offered where a function of type `target` is expected, with an `AnyVal`
/// crossing the signature: the value returns `AnyVal` where the target returns a concrete type, or takes a
/// concrete parameter where the target passes `AnyVal`. A function value is not wrapped, so nothing converts
/// across that boundary and the caller reads the box as the wrong representation (#552).
pub fn function_signature_anyval_crossing(value: &Type, target: &Type, env: Option<&TypeEnv>) -> bool {
    match (value, target) {
        (Type::Function { params: vp, ret: vr, .. }, Type::Function { params: tp, ret: tr, opaque, .. }) => {
            // A bare `Function` target takes any function. Parameters are compared pairwise up to the
            // shorter list (a function may take fewer parameters than the target passes); the return is
            // always checked. An all-`AnyVal` parameter list is the dynamic handler shape, accepted for any
            // parameter types, but its `AnyVal` return still must not reach a concrete one.
            if *opaque {
                return false;
            }
            anyval_into_concrete(vr, tr, env) || vp.iter().zip(tp.iter()).any(|(v, t)| anyval_into_concrete(t, v, env))
        }
        _ => false,
    }
}

/// `function_signature_anyval_crossing` for function values nested in an array / record literal of type
/// `value` offered where `target` is expected: recurses through arrays, records, maps and unions, checking
/// each nested function type against the function type in the same slot. A union target accepts the value
/// when some member does.
pub fn nested_function_anyval_crossing(value: &Type, target: &Type, env: Option<&TypeEnv>, depth: usize) -> bool {
    if depth > 8 {
        return false;
    }
    fn resolve<'a>(t: &'a Type, env: Option<&'a TypeEnv>) -> &'a Type {
        match t {
            Type::Named(n) => match env.and_then(|e| e.lookup_type(n)) {
                Some(decl) if decl.params.is_empty() => &decl.body,
                _ => t,
            },
            _ => t,
        }
    }
    let (value, target) = (resolve(value, env), resolve(target, env));
    match (value, target) {
        (Type::Union(vs), _) => vs.iter().any(|v| nested_function_anyval_crossing(v, target, env, depth + 1)),
        (_, Type::Union(ts)) => {
            ts.iter().any(|t| nested_function_anyval_crossing(value, t, env, depth + 1))
                && !ts.iter().any(|t| {
                    !nested_function_anyval_crossing(value, t, env, depth + 1)
                        && same_container_kind(value, t)
                })
        }
        (Type::Function { .. }, Type::Function { .. }) => function_signature_anyval_crossing(value, target, env),
        (Type::Array(v), Type::Array(t)) => nested_function_anyval_crossing(v, t, env, depth + 1),
        (Type::FixedArray(vs), Type::FixedArray(ts)) => vs
            .iter()
            .zip(ts.iter())
            .any(|(v, t)| nested_function_anyval_crossing(v, t, env, depth + 1)),
        (Type::FixedArray(vs), Type::Array(t)) => vs.iter().any(|v| nested_function_anyval_crossing(v, t, env, depth + 1)),
        (Type::Object { fields: vf, .. }, Type::Object { fields: tf, .. }) => vf
            .iter()
            .any(|(k, v)| tf.get(k).is_some_and(|t| nested_function_anyval_crossing(v, t, env, depth + 1))),
        (Type::Object { fields: vf, .. }, Type::Map { value: t, .. }) => {
            vf.values().any(|v| nested_function_anyval_crossing(v, t, env, depth + 1))
        }
        (Type::Map { value: v, .. }, Type::Map { value: t, .. }) => nested_function_anyval_crossing(v, t, env, depth + 1),
        _ => false,
    }
}

fn same_container_kind(a: &Type, b: &Type) -> bool {
    matches!(
        (a, b),
        (Type::Array(_) | Type::FixedArray(_), Type::Array(_) | Type::FixedArray(_))
            | (Type::Object { .. } | Type::Map { .. }, Type::Object { .. } | Type::Map { .. })
            | (Type::Function { .. }, Type::Function { .. })
    )
}

fn anyval_into_concrete(from: &Type, to: &Type, env: Option<&TypeEnv>) -> bool {
    mentions_anyval(from, env, false, 0) && !mentions_anyval(to, env, true, 0)
}

/// What a comparison of two types depends on besides the types, in order: lenient `AnyVal`, a record
/// literal, and the view allowance.
type Flags = (bool, bool, u8);

fn flags(lenient_json: bool, exact_literal: bool) -> Flags {
    (lenient_json, exact_literal, VIEW_ALLOWANCE.with(|v| v.get()))
}

/// The pairs met in the comparison under way.
#[derive(Default)]
struct Pairs {
    open: u32,
    /// Pairs being compared or found compatible, in the order they were met.
    assumed: Vec<(Type, Type, Flags)>,
    refuted: Vec<(Type, Type, Flags)>,
}

thread_local! {
    static PAIRS: std::cell::RefCell<Pairs> = std::cell::RefCell::default();
}

/// Answer "is `value` compatible with `target`" once per pair within one comparison. A pair met again
/// while it is being compared is assumed compatible, which is what ends the comparison of two
/// recursive types. A pair that fails takes back every success reached since it was assumed; a failure
/// found under assumptions holds without them.
fn compare_once(value: &Type, target: &Type, flags: Flags, check: impl FnOnce() -> bool) -> bool {
    let met = |pairs: &[(Type, Type, Flags)]| pairs.iter().any(|(v, t, f)| *f == flags && v == value && t == target);
    let known = PAIRS.with(|p| {
        let p = p.borrow();
        if met(&p.assumed) {
            Some(true)
        } else if met(&p.refuted) {
            Some(false)
        } else {
            None
        }
    });
    if let Some(known) = known {
        return known;
    }
    let mark = PAIRS.with(|p| {
        let mut p = p.borrow_mut();
        p.open += 1;
        p.assumed.push((value.clone(), target.clone(), flags));
        p.assumed.len() - 1
    });
    let holds = check();
    PAIRS.with(|p| {
        let mut p = p.borrow_mut();
        p.open -= 1;
        if p.open == 0 {
            p.assumed.clear();
            p.refuted.clear();
        } else if !holds {
            p.assumed.truncate(mark);
            p.refuted.push((value.clone(), target.clone(), flags));
        }
    });
    holds
}

/// Apply the union compatibility rules (used by the `Stream`↔`Union` arms, which must defer to
/// the union logic instead of the opaque `Stream` rejection): a union VALUE is compatible when
/// every variant is; a union TARGET is compatible when at least one variant matches.
fn union_compat(
    value_type: &Type,
    target_type: &Type,
    env: Option<&TypeEnv>,
    lenient_json: bool,
    depth: &mut usize,
) -> bool {
    match (value_type, target_type) {
        (Type::Union(variants), target) => {
            variants.iter().all(|v| is_compatible_env(v, target, env, lenient_json, depth))
        }
        (value, Type::Union(variants)) => {
            variants.iter().any(|v| is_compatible_env(value, v, env, lenient_json, depth))
        }
        _ => false,
    }
}


/// True when assigning an `AnyVal` value into `target` would silently skip validation of a
/// *structured object shape* — i.e. `target` is (or unfolds to) an `Object` with at least one
/// required (non-nullable) field. This is the cast-hole hazard the ADR-009 fix targets:
/// `val p: Person = readJson(...)` where `Person = {name:String, age:Int32}`. An open object
/// `{}` (the stdlib "any object" sink) and a fully-optional object impose no obligation, so
/// they are NOT structured decodes. We deliberately do NOT treat scalar/array targets as
/// structured decodes: AnyVal flowing into `Int64`/`Int32`/`UInt8[]`/etc. is the language's
/// pervasive opaque-handle / buffer / polymorphic-return pattern, which has no `fromJson`
/// remedy and predates this change.
///
/// A *total* scope (rejecting ANY `AnyVal -> concrete T`, scalars/arrays included) was tried and
/// empirically rejected: it broke the stdlib's pervasive polymorphic-return idiom where
/// `slice`/`concat`/`accept`/`wait`/etc. return `AnyVal` and the result is assigned to a concrete
/// `val` (`val sub: UInt8[] = slice(bytes, 1, 4)`, `val code: Int64 = wait(pid)`), and it broke
/// `is`-narrowing into a concrete branch (`if j is String then j else ""`, whose narrowed value
/// is still statically `AnyVal`). Those have no `fromJson` remedy and forcing one is hostile, so
/// the gate is scoped to the genuine hazard — unchecked *structured object* decodes. See
/// ADR-030 for the full empirical break list.
fn requires_structured_decode(target: &Type, env: Option<&TypeEnv>, depth: &mut usize) -> bool {
    if *depth > 32 {
        return false;
    }
    match target {
        // A required field needs a decode. So does an optional field of a concrete type
        // (ADR-021): an `AnyVal` record (a decoded value, a destructuring `...rest`) may carry that
        // field with any type, and nothing checks it on the way in. Only a field that is itself
        // dynamic (`AnyVal`, `AnyVal | Null`) or just `Null` can take an unchecked value.
        Type::Object { fields, .. } => fields.values().any(|t| !includes_null(t) || !accepts_unchecked(t)),
        // A typed index-signature map (`{ String: T }`, ADR-026) is a structured decode target:
        // a raw `AnyVal` must be decoded via `fromJson`/narrowing, never silently assigned (parity
        // with the §6.3 AnyVal-conversion rule). NOTE: `AnyVal -> Map` is now rejected unconditionally
        // by the dedicated `(TypeVar(MAX), Map) => false` arm in `is_compatible_env` (which fires
        // BEFORE this lenient-gated path, so it also closes the trusted-stdlib hole). This branch is
        // retained as defensive intent — it keeps the user-code rejection self-evident here too.
        Type::Map { .. } => true,
        // A discriminated sum is checked against its tag when it is converted, and no other union
        // of records is: a member that needs a decode makes the union need one. An `Error` beside
        // the others is told apart at run time.
        Type::Union(members) => {
            let error = error_type();
            !members.iter().any(Type::is_any_val)
                && !is_checked_sum(target, env)
                && members.iter().filter(|m| **m != error).any(|m| {
                    // A map is checked entry by entry as it is read, for what the reads check: the
                    // fields of a record in it are not.
                    let mut member = unfold_alias(m, env);
                    let mut nested = 0;
                    while let Type::Map { value, .. } = member {
                        member = unfold_alias(&value, env);
                        nested += 1;
                        if nested > 32 {
                            return false;
                        }
                    }
                    requires_structured_decode(&member, env, depth)
                })
        }
        Type::Named(n) => {
            if let Some(env) = env {
                if let Some(decl) = env.lookup_type(n) {
                    if decl.params.is_empty() {
                        *depth += 1;
                        let r = requires_structured_decode(&decl.body.clone(), Some(env), depth);
                        *depth -= 1;
                        return r;
                    }
                }
            }
            false
        }
        _ => false,
    }
}

/// Whether `t` is the result of loading JSON: `AnyVal` with an `Error` beside it.
fn is_any_val_or_error(t: &Type) -> bool {
    let error = error_type();
    matches!(t, Type::Union(members)
        if members.iter().any(Type::is_any_val) && members.iter().all(|m| m.is_any_val() || *m == error))
}

/// How a type is written before `.fromJson`, or `None` if it takes a name to say it.
fn spelled_type(t: &Type, env: Option<&TypeEnv>) -> Option<String> {
    match t {
        Type::Named(n) => Some(Type::decl_display_name(n).to_string()),
        Type::Object { name: Some(n), .. } | Type::Map { name: Some(n), .. } => Some(Type::decl_display_name(n).to_string()),
        Type::Array(elem) => {
            match &**elem {
                Type::Union(members) => {
                    let parts: Vec<String> = members.iter().map(|m| spelled_type(m, env)).collect::<Option<_>>()?;
                    Some(format!("({})[]", parts.join(" | ")))
                }
                elem => Some(format!("{}[]", spelled_type(elem, env)?)),
            }
        }
        // `Error` is part of every `fromJson` result, so it is not written in the target. A union
        // itself can only be written inside an array type.
        Type::Union(members) => {
            let error = error_type();
            let mut others = members.iter().filter(|m| **m != error);
            let only = others.next()?;
            others.next().is_none().then(|| spelled_type(only, env))?
        }
        Type::Null | Type::Bool | Type::Str => Some(t.to_string()),
        t if t.is_numeric() => Some(t.to_string()),
        // A declared type reached through another's field no longer carries its name.
        Type::Object { .. } | Type::Map { .. } => {
            let names: std::collections::HashSet<&str> = env?
                .type_decls
                .iter()
                .filter(|(_, d)| d.params.is_empty() && d.body == *t)
                .map(|(name, _)| Type::decl_display_name(name))
                .collect();
            names.iter().next().filter(|_| names.len() == 1).map(|n| n.to_string())
        }
        _ => None,
    }
}

/// The member of a union beside `Null` and `Error`, if there is just one.
fn sole_data_member(t: &Type) -> Option<&Type> {
    let Type::Union(members) = t else { return None };
    let error = error_type();
    let mut data = members.iter().filter(|m| **m != error && !matches!(m, Type::Null));
    let first = data.next()?;
    data.next().is_none().then_some(first)
}

/// How to decode into `target` with `fromJson`, or `None` if data cannot be decoded into it.
fn decode_call(target: &Type, env: Option<&TypeEnv>) -> Option<String> {
    if !is_decodable(target, env, &mut std::collections::HashSet::new()) {
        return None;
    }
    Some(match (spelled_type(target, env), target) {
        (Some(n), _) => format!("decode it with `{n}.fromJson(v)`"),
        (None, Type::Union(members)) => {
            let written: Vec<String> = members.iter().map(|m| spelled_type(m, env).unwrap_or_else(|| m.to_string())).collect();
            format!(
                "a union cannot be written before `.fromJson`, so declare an alias (`type T = {}`) and decode with `T.fromJson(v)`",
                written.join(" | ")
            )
        }
        (None, _) => "declare a named type for it (`type T = ...`) and decode with `T.fromJson(v)`".to_string(),
    })
}

/// Whether JSON data can hold every part of `t`.
fn is_decodable(t: &Type, env: Option<&TypeEnv>, seen: &mut std::collections::HashSet<String>) -> bool {
    match t {
        Type::Named(n) => !seen.insert(n.clone()) || match unfold_alias(t, env) {
            Type::Named(_) => false,
            body => is_decodable(&body, env, seen),
        },
        Type::Function { .. }
        | Type::Iterator(_)
        | Type::Shared(_)
        | Type::Stream(_)
        | Type::Promise(_)
        | Type::Opaque(..)
        | Type::Never => false,
        Type::TypeVar(s) => *s == u32::MAX,
        Type::Array(elem) => is_decodable(elem, env, seen),
        Type::FixedArray(members) | Type::Union(members) => members.iter().all(|m| is_decodable(m, env, seen)),
        Type::Object { fields, .. } => fields.values().all(|f| is_decodable(f, env, seen)),
        Type::Map { value, .. } => is_decodable(value, env, seen),
        _ => true,
    }
}

/// Whether converting an `AnyVal` into the union `t` checks the value against its variants.
fn is_checked_sum(t: &Type, env: Option<&TypeEnv>) -> bool {
    let Type::Union(members) = t else { return false };
    let mut flat = Vec::new();
    for member in members {
        match unfold_alias(member, env) {
            Type::Union(inner) => flat.extend(inner),
            other => flat.push(other),
        }
    }
    let flat = Type::Union(flat);
    Type::sum_type_eligible(&flat) || Type::nullable_sum(&flat).is_some()
}

/// True when an `AnyVal` value taken as `target` without a check could hold a list that is then misread.
///
/// A list of numbers or of records is read as a packed buffer, while the same list behind `AnyVal` may
/// hold tagged slots (or numbers of another width). Passing `AnyVal` to a plain `T[]` converts a copy of
/// that one list, and nothing converts the lists inside it, or a list that is one member of a union, a
/// tuple element or a record field.
pub(crate) fn holds_unconverted_list(target: &Type, env: Option<&TypeEnv>) -> bool {
    let mut seen = std::collections::HashSet::new();
    let target = unfold_alias(target, env);
    match &target {
        Type::Array(elem) => matches!(unfold_alias(elem, env), Type::Map { .. }) || holds_list_inside(elem, env, &mut seen),
        // As a member of a union, a list is not converted. Records in one are projected as they are read.
        Type::Union(members) => members.iter().any(|m| match unfold_alias(m, env) {
            Type::Array(elem) => unfold_alias(&elem, env).is_numeric() || holds_list_inside(&elem, env, &mut seen),
            other => holds_list_inside(&other, env, &mut seen),
        }),
        other => holds_list_inside(other, env, &mut seen),
    }
}

/// Whether a value of type `t`, taken as it is, has a number or record list somewhere in it.
fn holds_list_inside(t: &Type, env: Option<&TypeEnv>, seen: &mut std::collections::HashSet<String>) -> bool {
    match t {
        Type::Named(n) => seen.insert(n.clone()) && holds_list_inside(&unfold_alias(t, env), env, seen),
        Type::Array(elem) => {
            let unfolded = unfold_alias(elem, env);
            unfolded.is_numeric()
                || matches!(unfolded, Type::Map { .. })
                || Type::sealed_fields(&unfolded).is_some()
                || holds_list_inside(elem, env, seen)
        }
        Type::FixedArray(members) | Type::Union(members) => members.iter().any(|m| holds_list_inside(m, env, seen)),
        Type::Object { fields, .. } => fields.values().any(|f| holds_list_inside(f, env, seen)),
        Type::Map { value, .. } => holds_list_inside(value, env, seen),
        _ => false,
    }
}

fn unfold_alias(t: &Type, env: Option<&TypeEnv>) -> Type {
    match t {
        Type::Named(n) => match env.and_then(|e| e.lookup_type(n)) {
            Some(decl) if decl.params.is_empty() => decl.body.clone(),
            _ => t.clone(),
        },
        _ => t.clone(),
    }
}

/// True if any runtime value of an `AnyVal` record field is a valid `t`: `t` is `Null`, `AnyVal`,
/// or a union of those (ADR-021).
fn accepts_unchecked(t: &Type) -> bool {
    match t {
        Type::Null => true,
        Type::TypeVar(n) => *n == u32::MAX,
        Type::Union(vs) => vs.iter().all(accepts_unchecked) || vs.iter().any(|v| matches!(v, Type::TypeVar(n) if *n == u32::MAX)),
        _ => false,
    }
}

/// True if `t` is `Null`, or a union that includes `Null` (an optional field type).
fn includes_null(t: &Type) -> bool {
    match t {
        Type::Null => true,
        Type::Union(variants) => variants.iter().any(includes_null),
        _ => false,
    }
}

/// Produce a top-down chain of human reasons explaining why `value` is not assignable to
/// `target`. `reasons[0]` is the outermost cause; deeper entries are nested causes (TypeScript-
/// style "...because..."). Returns an EMPTY vec when no structural sub-part can be named beyond
/// what the caller already prints (pure scalar-vs-scalar, or a leaf vs a union-of-leaves) — the
/// caller then appends nothing, keeping such messages byte-identical to today.
/// Is a record value EXACT (ADR-021): does it hold no fields beyond its type's? A record literal
/// is, and so is a value that is physically PACKED, because a wider value is projected into a
/// packed struct (PERFORMANCE.md § Packed records). `sealed` alone is not enough: an empty named record (`type E = {}`)
/// resolves sealed but is never packed (`Type::sealed_fields`, the predicate codegen packs by,
/// requires a field), so it stays a boxed object that may carry any extra fields.
fn value_is_exact(value: &Type, sealed: bool, exact_literal: bool) -> bool {
    exact_literal || (sealed && Type::sealed_fields(value).is_some())
}

/// The record literal the open-record hint suggests copying the value into: `{ "f": v["f"], ... }`
/// over the given fields, or `{ ... }` when the value has none of the target's fields.
fn record_copy_example<'a>(fields: impl Iterator<Item = &'a String>) -> String {
    let parts: Vec<String> = fields.take(3).map(|f| format!("\"{f}\": v[\"{f}\"]")).collect();
    if parts.is_empty() {
        "{ ... }".to_string()
    } else {
        format!("{{ {} }}", parts.join(", "))
    }
}

pub fn explain_incompatibility(
    value: &Type,
    target: &Type,
    env: Option<&TypeEnv>,
    lenient_json: bool,
    exact_literal: bool,
) -> Vec<String> {
    let mut reasons = Vec::new();
    explain_walk(value, target, env, lenient_json, 0, &mut reasons, exact_literal);
    reasons
}

/// The record member of a union sharing the most field names with `value`, with its definition.
fn closest_record_member<'a>(value: &Type, members: &'a [Type], env: Option<&TypeEnv>) -> Option<(&'a Type, Type)> {
    let Type::Object { fields, .. } = value else { return None };
    let mut closest = None;
    let mut most = 0;
    for member in members {
        let record = match member {
            Type::Named(n) => env
                .and_then(|env| env.lookup_type(n))
                .filter(|d| d.params.is_empty())
                .map(|d| d.body.clone())
                .unwrap_or_else(|| member.clone()),
            other => other.clone(),
        };
        let Type::Object { fields: declared, .. } = &record else { continue };
        let shared = declared.keys().filter(|k| fields.contains_key(*k)).count();
        if shared > most {
            most = shared;
            closest = Some((member, record));
        }
    }
    closest
}

fn explain_walk(
    value: &Type,
    target: &Type,
    env: Option<&TypeEnv>,
    lenient_json: bool,
    depth: usize,
    out: &mut Vec<String>,
    exact_literal: bool,
) {
    if depth > 32 {
        return;
    }

    // Unfold Named types one level on BOTH sides first, exactly like is_compatible_env.
    if let Type::Named(n) = value {
        if let Some(env) = env {
            if let Some(decl) = env.lookup_type(n) {
                if decl.params.is_empty() {
                    explain_walk(&decl.body.clone(), target, Some(env), lenient_json, depth + 1, out, false);
                    return;
                }
            }
        }
        // Named without env or with params: no useful sub-explanation.
        return;
    }
    // `readJson` and friends give `AnyVal | Error`, which `fromJson` takes whole.
    if !lenient_json
        && is_any_val_or_error(value)
        && (!is_compatible_env(&error_type(), target, env, false, &mut 0)
            || !is_compatible_env(&Type::TypeVar(u32::MAX), target, env, false, &mut 0))
    {
        if let Some(decode) = decode_call(target, env) {
            out.push(format!(
                "an `AnyVal | Error` value is not converted to `{target}` implicitly; {decode} (an `Error` on a mismatch or a failed load)"
            ));
            return;
        }
    }
    if matches!(value, Type::TypeVar(s) if *s == u32::MAX) && !lenient_json && holds_unconverted_list(target, env) {
        if let Some(decode) = decode_call(target, env) {
            out.push(format!(
                "an `AnyVal` value is not converted to `{target}` implicitly, as the lists in it are unchecked and would be misread; {decode} (an `Error` on a mismatch), or test the value first (`if v is T then ...`, `v` being a variable)"
            ));
            return;
        }
    }
    // An `AnyVal` into a record that needs a structured decode (a required field, or an optional
    // field of a checked type, ADR-030/ADR-021): point at the two ways to get there.
    if matches!(value, Type::TypeVar(s) if *s == u32::MAX)
        && !lenient_json
        && requires_structured_decode(target, env, &mut 0)
    {
        let hint = match decode_call(target, env) {
            Some(decode) => {
                let narrow = match spelled_type(sole_data_member(target).unwrap_or(target), env) {
                    Some(n) => format!("`match v is {n} => ...`"),
                    None => "`match v is T => ...`".to_string(),
                };
                format!(
                    "an `AnyVal` value is not converted to `{target}` implicitly, as its fields are unchecked; {decode} (an `Error` on a mismatch) or narrow it with {narrow}"
                )
            }
            None => format!(
                "an `AnyVal` value is not converted to `{target}` implicitly, as its fields are unchecked"
            ),
        };
        out.push(hint);
        return;
    }
    if let Type::Named(n) = target {
        if let Some(env) = env {
            if let Some(decl) = env.lookup_type(n) {
                if decl.params.is_empty() {
                    explain_walk(value, &decl.body.clone(), Some(env), lenient_json, depth + 1, out, exact_literal);
                    return;
                }
            }
        }
        return;
    }

    // An `Error` is tagged by the literal `"type": "error"` (that tag is what `is Error` tests at
    // runtime, #736): say so when an error-shaped record carries any other (or a widened) tag.
    if let Type::Object { fields: vf, .. } = value {
        let err = crate::resolve::error_type();
        let wants_error = *target == err || matches!(target, Type::Union(ts) if ts.contains(&err));
        if wants_error && vf.contains_key("message") && vf.get("type").is_some_and(|t| *t != Type::StrLit("error".to_string())) {
            out.push(
                "an `Error` value's \"type\" field must be the literal \"error\" (the tag `is Error` tests); write `\"type\": \"error\"`, and annotate a record bound to a `val` first (`val e: Error = ...`) so the tag is not widened to `String`"
                    .to_string(),
            );
        }
    }

    if let (Type::Function { params: vp, ret: vr, .. }, Type::Function { params: tp, ret: tr, .. }) = (value, target) {
        if let Some(subs) = instantiate_params(vp, tp) {
            let returns = crate::zonk::zonk_type(vr, &subs);
            if !matches!(**tr, Type::Null) && !is_compatible_env(&returns, tr, env, lenient_json, &mut 0) {
                out.push(format!("given those parameters the function returns `{returns}`, not `{tr}`"));
                return;
            }
        }
    }

    match (value, target) {
        // Value is a union: find the first variant that is NOT compatible with the target.
        (Type::Union(vs), target) => {
            let bad_variant = vs
                .iter()
                .find(|b| !is_compatible_env(b, target, env, lenient_json, &mut 0));
            if let Some(b) = bad_variant {
                if matches!(b, Type::Null) {
                    let mut line = format!("this can be `Null`, but `Null` is not assignable to `{target}`");
                    let rest_fits = vs.iter().all(|v| {
                        matches!(v, Type::Null) || is_compatible_env(v, target, env, lenient_json, &mut 0)
                    });
                    if rest_fits {
                        line.push_str("; check it with `!= null` first");
                        if let Some(default) = obvious_default(target) {
                            line.push_str(&format!(", or give a default with `?? {default}`"));
                        }
                    }
                    out.push(line);
                } else {
                    out.push(format!("the `{b}` case is not assignable to `{target}`"));
                    // Recurse only for structural types to avoid restating the obvious.
                    let is_structural = matches!(
                        b,
                        Type::Object { .. }
                            | Type::Map { .. }
                            | Type::Array(_)
                            | Type::FixedArray(_)
                            | Type::Function { .. }
                            | Type::Iterator(_)
                    );
                    if is_structural {
                        explain_walk(b, target, env, lenient_json, depth + 1, out, false);
                    }
                }
            }
        }

        // Target is a union (value is not): value must be assignable to at least one variant.
        (value, Type::Union(ts)) => {
            let target_list = ts
                .iter()
                .map(|t| format!("`{t}`"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push(format!("`{value}` is not assignable to any of: {target_list}"));
            if let Some((member, record)) = closest_record_member(value, ts, env) {
                out.push(format!("the closest is `{member}`"));
                explain_walk(value, &record, env, lenient_json, depth + 1, out, exact_literal);
            }
        }

        // Both Object: find the first target field that doesn't match.
        (
            Type::Object { fields: value_fields, sealed: value_sealed, .. },
            Type::Object { fields: target_fields, .. },
        ) => {
            let exact = value_is_exact(value, *value_sealed, exact_literal);
            for (k, tf) in target_fields {
                let value_field_ty = value_fields.get(k).cloned().unwrap_or(Type::Null);
                if field_numeric_widened(&value_field_ty, tf) {
                    out.push(format!("field \"{k}\" is `{value_field_ty}` but `{tf}` is expected: record fields are mutable (the receiver could write a `{tf}` value the `{value_field_ty}` field cannot hold), so numeric field types are invariant; convert explicitly (e.g. `toUInt8`/`toInt32`, building a new record) or change the declared type"));
                    return;
                }
                if !value_fields.contains_key(k) && is_compatible_env(&Type::Null, tf, env, lenient_json, &mut 0) {
                    if exact {
                        continue;
                    }
                    // An open (unsealed, non-literal) value: ADR-021.
                    let copy = record_copy_example(target_fields.keys().filter(|f| value_fields.contains_key(*f)));
                    out.push(format!(
                        "the optional field \"{k}\" (type `{tf}`) is not in `{value}`, but `{value}` is an open record type: the value may be a wider record that does have a \"{k}\" of another type. Copy it into a record literal listing the fields you need (e.g. `{copy}` for a value `v`), pass a named-type value, or add \"{k}\" to the source's type"
                    ));
                    return;
                }
                if !exact_literal && value_fields.contains_key(k) && anyval_into_concrete(&value_field_ty, tf, env) {
                    // ADR-009: only a record literal written where the type is expected
                    // converts its `AnyVal` fields (a checked unbox); one built with a spread,
                    // or returned from an unannotated lambda, keeps the `AnyVal` field type.
                    out.push(format!(
                        "field \"{k}\" is `{value_field_ty}` but `{tf}` is expected: an `AnyVal` field is converted (checked at run time) only in a record literal written directly where the record type is expected, not one built with a `...spread` or returned from a lambda without a return type; bind the value to a typed `val` first (e.g. `val {k}: {tf} = v`) or annotate the lambda's return type"
                    ));
                    return;
                }
                if !is_compatible_env(&value_field_ty, tf, env, lenient_json, &mut 0) {
                    if !value_fields.contains_key(k) {
                        out.push(format!(
                            "the field \"{k}\" (type `{tf}`) is required but missing"
                        ));
                        let misspelt = value_fields.iter().find(|(other, ty)| {
                            !target_fields.contains_key(*other)
                                && crate::checker::is_typo(other, k)
                                && is_compatible_env(ty, tf, env, lenient_json, &mut 0)
                        });
                        if let Some((other, _)) = misspelt.filter(|_| exact_literal) {
                            out.push(format!("unknown field `{other}`, did you mean `{k}`?"));
                        }
                    } else {
                        out.push(format!("field \"{k}\" doesn't match:"));
                        explain_walk(&value_field_ty, tf, env, lenient_json, depth + 1, out, false);
                    }
                    return;
                }
            }
        }

        // Both Map: check key, then value.
        (
            Type::Map { key: k1, value: v1, .. },
            Type::Map { key: k2, value: v2, .. },
        ) => {
            if k1 != k2 {
                out.push(format!("the key type `{k1}` doesn't match `{k2}`"));
            } else {
                if numeric_widened(v1, v2) {
                    out.push(format!("`{{ {k1}: {v1} }}` is not assignable to `{{ {k2}: {v2} }}` because maps are mutable (the receiver could write a `{v2}` value the `{v1}` map cannot hold); copy with `.map(...)`/`fromEntries` or change the declared type"));
                }
                if anyval_into_concrete(v1, v2, env) {
                    let decode = decode_call(target, env).map(|d| format!("{d} or ")).unwrap_or_default();
                    out.push(format!("a map of `AnyVal` values is not converted to `{v2}` values; {decode}narrow each value (no implicit AnyVal -> concrete container coercion)"));
                }
                if number_needs_conversion(v1, v2) {
                    out.push(format!("a number in a `{{ {k1}: {v1} }}` is not converted where it is, so the map cannot be read as `{{ {k2}: {v2} }}`; make one of the wanted type with `fromEntries(m.entries().map(([k, v]): [{k2}, {v2}] => [k, v]))`, with `entries` and `fromEntries` from \"std/object\""));
                } else if is_compatible_env(v1, v2, env, lenient_json, &mut 0) && !view_is_exact(v1, v2, env, lenient_json, &mut 0) {
                    out.push(shared_view_note(&format!("{{ {k1}: {v1} }}"), &format!("{{ {k2}: {v2} }}"), &v2.to_string()));
                    return;
                }
                out.push("the map value type doesn't match:".to_string());
                explain_walk(v1, v2, env, lenient_json, depth + 1, out, false);
            }
        }

        // Array / Array
        (Type::Array(a), Type::Array(b)) => {
            if numeric_widened(a, b) {
                out.push(format!("`{a}[]` is not assignable to `{b}[]` because arrays are mutable (the receiver could write a `{b}` value the `{a}` array cannot hold); copy with `.map(...)` or change the declared type"));
            }
            if anyval_into_concrete(a, b, env) {
                let decode = decode_call(target, env).map(|d| format!("{d} or ")).unwrap_or_default();
                out.push(format!("an `AnyVal` array is not converted to `{b}` elements; {decode}narrow each element (no implicit AnyVal -> concrete container coercion)"));
            }
            if number_needs_conversion(a, b) {
                out.push(format!("a number in a `{a}[]` is not converted where it is, so the list cannot be read as `({b})[]`; make one of the wanted type with `xs.map((x): {b} => x)`, where `xs` is this list"));
            } else if is_compatible_env(a, b, env, lenient_json, &mut 0) && !view_is_exact(a, b, env, lenient_json, &mut 0) {
                out.push(shared_view_note(&Type::Array(a.clone()).to_string(), &Type::Array(b.clone()).to_string(), &b.to_string()));
                return;
            }
            out.push("the element type doesn't match:".to_string());
            explain_walk(a, b, env, lenient_json, depth + 1, out, false);
        }

        // FixedArray → Array: find the first element that doesn't match
        (Type::FixedArray(elements), Type::Array(elem_ty)) => {
            if let Some(e) = elements
                .iter()
                .find(|e| !is_compatible_env(e, elem_ty, env, lenient_json, &mut 0))
            {
                out.push("the element type doesn't match:".to_string());
                explain_walk(e, elem_ty, env, lenient_json, depth + 1, out, false);
            }
        }

        // Both FixedArray
        (Type::FixedArray(a), Type::FixedArray(b)) => {
            if a.len() != b.len() {
                out.push(format!(
                    "expected a {}-element tuple but found {}",
                    b.len(),
                    a.len()
                ));
            } else {
                for (i, (av, bv)) in a.iter().zip(b.iter()).enumerate() {
                    if !is_compatible_env(av, bv, env, lenient_json, &mut 0) {
                        out.push(format!("element {i} doesn't match:"));
                        explain_walk(av, bv, env, lenient_json, depth + 1, out, false);
                        return;
                    }
                }
            }
        }

        // Iterator / Iterator
        (Type::Iterator(a), Type::Iterator(b)) => {
            out.push("the element type doesn't match:".to_string());
            explain_walk(a, b, env, lenient_json, depth + 1, out, false);
        }

        // Iterator value vs Array target
        (Type::Iterator(v_elem), Type::Array(t_elem)) => {
            if is_compatible_env(v_elem, t_elem, env, lenient_json, &mut 0) {
                out.push(format!("an `Iterator<{v_elem}>` is not an array, though its elements fit; `.map(x => x)` makes the `{t_elem}[]`"));
                return;
            }
            out.push("the element type doesn't match:".to_string());
            explain_walk(v_elem, t_elem, env, lenient_json, depth + 1, out, false);
        }

        // Both Function
        (
            Type::Function { params: vp, ret: vr, .. },
            Type::Function { params: tp, ret: tr, .. },
        ) => {
            // A function may leave off the trailing `Int32` indexes it is given, and nothing else.
            let fewest = tp.len() - tp.iter().rev().take_while(|t| **t == Type::Int32).count();
            if vp.len() > tp.len() || vp.len() < fewest {
                let accepted = match tp.len() - fewest {
                    0 => tp.len().to_string(),
                    1 => format!("{fewest} or {}", tp.len()),
                    _ => format!("{fewest} to {}", tp.len()),
                };
                out.push(format!(
                    "expected a function with {accepted} parameter{} but found {}",
                    if tp.len() == 1 { "" } else { "s" },
                    vp.len()
                ));
            } else {
                // Check params (contravariant: target param vs value param)
                for (i, (vpi, tpi)) in vp.iter().zip(tp.iter()).enumerate() {
                    if !is_compatible_env(tpi, vpi, env, lenient_json, &mut 0) {
                        out.push(format!("parameter {} doesn't match:", i + 1));
                        explain_walk(tpi, vpi, env, lenient_json, depth + 1, out, false);
                        return;
                    }
                }
                // Check return (covariant)
                if !is_compatible_env(vr, tr, env, lenient_json, &mut 0) {
                    out.push("the return type doesn't match:".to_string());
                    explain_walk(vr, tr, env, lenient_json, depth + 1, out, false);
                }
            }
        }

        // A leaf mismatch under a header such as "the return type doesn't match:" would leave the
        // header dangling; at the top level the caller already shows both types.
        _ => {
            if out.last().is_some_and(|l| l.ends_with(':')) {
                let want = match target {
                    Type::Array(_) => format!("an array (`{target}`)"),
                    Type::FixedArray(_) => format!("a tuple (`{target}`)"),
                    Type::Object { .. } => format!("a record (`{target}`)"),
                    Type::Map { .. } => format!("a map (`{target}`)"),
                    Type::Function { .. } => format!("a function (`{target}`)"),
                    _ => format!("`{target}`"),
                };
                out.push(format!("expected {want}, found `{value}`"));
            }
        }
    }
}

/// Replace every array / tuple subtree that is structurally a non-generic type alias in scope
/// with a reference to that alias, so diagnostics print `P` rather than its expansion. Display
/// only: the result is never used for compatibility checks.
pub fn alias_display_type(ty: &Type, env: &TypeEnv) -> Type {
    let alias = |t: &Type| {
        env.type_decls
            .iter()
            .find(|(k, d)| !k.contains('@') && d.params.is_empty() && d.body == *t)
            .map(|(k, _)| Type::Named(k.clone()))
    };
    fn go(t: &Type, alias: &dyn Fn(&Type) -> Option<Type>) -> Type {
        if matches!(t, Type::Array(_) | Type::FixedArray(_)) {
            if let Some(n) = alias(t) {
                return n;
            }
        }
        match t {
            Type::Array(e) => Type::Array(Box::new(go(e, alias))),
            Type::FixedArray(es) => Type::FixedArray(es.iter().map(|e| go(e, alias)).collect()),
            Type::Union(ms) => Type::Union(ms.iter().map(|e| go(e, alias)).collect()),
            Type::Function { params, ret, required, lset, opaque } => Type::Function {
                params: params.iter().map(|e| go(e, alias)).collect(),
                ret: Box::new(go(ret, alias)),
                required: *required,
                lset: lset.clone(),
                opaque: *opaque,
            },
            other => other.clone(),
        }
    }
    go(ty, &alias)
}

/// Whether converting an `AnyVal` to `target` needs more than a look at the value's kind: it
/// is, or may be, a list, a tuple, a literal or a sum of records. `decl` gives the body of a named type.
pub fn needs_shape_check(target: &Type, decl: &dyn Fn(&str) -> Option<Type>, depth: usize) -> bool {
    match target {
        Type::Array(element) => !element.is_any_val(),
        Type::FixedArray(_) | Type::StrLit(_) | Type::IntLit(_) => true,
        Type::Union(ms) => {
            ms.iter().filter(|m| matches!(m, Type::Object { .. } | Type::Named(_))).count() > 1
                || ms.iter().any(|m| needs_shape_check(m, decl, depth + 1))
        }
        Type::Named(n) if depth < 4 => decl(n).is_some_and(|body| needs_shape_check(&body, decl, depth + 1)),
        _ => false,
    }
}

pub fn mentions_function_value(t: &Type, named: &[(String, Type)], seen: &mut Vec<String>) -> bool {
    match t {
        Type::Function { .. } => true,
        Type::Array(e) => mentions_function_value(e, named, seen),
        Type::FixedArray(es) | Type::Union(es) => es.iter().any(|e| mentions_function_value(e, named, seen)),
        Type::Object { fields, .. } => fields.values().any(|f| mentions_function_value(f, named, seen)),
        Type::Map { value, .. } => mentions_function_value(value, named, seen),
        Type::Named(n) if !seen.contains(n) => {
            seen.push(n.clone());
            named.iter().any(|(m, body)| m == n && mentions_function_value(body, named, seen))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Type;

    fn object(fields: Vec<(&str, Type)>) -> Type {
        let map: indexmap::IndexMap<String, Type> = fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        Type::Object { fields: map.into(), sealed: false, name: None }
    }

    fn map_type(key: Type, value: Type) -> Type {
        Type::Map { key: Box::new(key), value: Box::new(value), name: None }
    }

    fn union(vs: Vec<Type>) -> Type {
        Type::flatten_union(vs)
    }

    fn arr(t: Type) -> Type {
        Type::Array(Box::new(t))
    }

    #[test]
    fn looser_array_view_needs_the_call_argument_allowance() {
        let strict = arr(Type::Str);
        let loose = arr(union(vec![Type::Int32, Type::Str]));
        assert!(!is_compatible(&strict, &loose));
        assert!(is_compatible(&strict, &strict));
        assert!(arg_compatible_env(&strict, &loose, None, false));
        assert!(!is_compatible(&arr(Type::Int32), &arr(union(vec![Type::Int32, Type::Null]))));
    }

    #[test]
    fn looser_map_view_needs_the_call_argument_allowance() {
        let strict = map_type(Type::Str, Type::Str);
        let loose = map_type(Type::Str, union(vec![Type::Int32, Type::Str]));
        assert!(!is_compatible(&strict, &loose));
        assert!(arg_compatible_env(&strict, &loose, None, false));
    }

    #[test]
    fn call_argument_allowance_covers_only_the_argument_itself() {
        let nested_strict = arr(arr(Type::Str));
        let nested_loose = arr(arr(union(vec![Type::Int32, Type::Str])));
        assert!(!arg_compatible_env(&nested_strict, &nested_loose, None, false));
        let rec_strict = object(vec![("xs", arr(Type::Str))]);
        let rec_loose = object(vec![("xs", arr(union(vec![Type::Int32, Type::Str])))]);
        assert!(!arg_compatible_env(&Type::Union(vec![rec_strict.clone(), Type::Null]), &Type::Union(vec![rec_loose.clone(), Type::Null]), None, false));
        assert!(arg_compatible_env(&rec_strict, &rec_loose, None, false));
    }

    #[test]
    fn an_empty_literal_array_is_exact() {
        assert!(is_compatible(&arr(Type::Never), &arr(Type::Str)));
    }

    #[test]
    fn test_explain_union_with_null_into_map_union() {
        // { String: AnyVal } | Null into { String: AnyVal } | {} (a concrete `{ String: UInt32 }`
        // member would itself be rejected now: map values are invariant, stage 7).
        let value = union(vec![
            map_type(Type::Str, Type::TypeVar(u32::MAX)),
            Type::Null,
        ]);
        let target = union(vec![
            map_type(Type::Str, Type::TypeVar(u32::MAX)),
            Type::Object { fields: indexmap::IndexMap::new().into(), sealed: false, name: None },
        ]);
        let reasons = explain_incompatibility(&value, &target, None, false, false);
        assert!(!reasons.is_empty(), "expected a reason for union-with-Null mismatch");
        assert!(
            reasons.iter().any(|r| r.contains("Null")),
            "expected Null mentioned, got: {:?}",
            reasons
        );
    }

    #[test]
    fn test_explain_object_field_scalar_mismatch() {
        // { "x": Int32 } into { "x": String }
        let value = object(vec![("x", Type::Int32)]);
        let target = object(vec![("x", Type::Str)]);
        let reasons = explain_incompatibility(&value, &target, None, false, false);
        assert!(!reasons.is_empty(), "expected reason for field mismatch");
        assert!(
            reasons[0].contains('"') && reasons[0].contains('x'),
            "expected field name in reason, got: {:?}",
            reasons
        );
    }

    #[test]
    fn test_explain_missing_required_field() {
        // {} into { "name": String }
        let value = object(vec![]);
        let target = object(vec![("name", Type::Str)]);
        let reasons = explain_incompatibility(&value, &target, None, false, false);
        assert!(!reasons.is_empty());
        assert!(
            reasons[0].contains("required but missing"),
            "got: {:?}",
            reasons
        );
    }

    #[test]
    fn test_explain_map_value_mismatch() {
        // { String: Int32 } into { String: String }
        let value = map_type(Type::Str, Type::Int32);
        let target = map_type(Type::Str, Type::Str);
        let reasons = explain_incompatibility(&value, &target, None, false, false);
        assert!(!reasons.is_empty());
        assert!(
            reasons[0].contains("map value"),
            "got: {:?}",
            reasons
        );
    }

    #[test]
    fn test_explain_array_element_mismatch() {
        // Int32[] into String[]
        let value = Type::Array(Box::new(Type::Int32));
        let target = Type::Array(Box::new(Type::Str));
        let reasons = explain_incompatibility(&value, &target, None, false, false);
        assert!(!reasons.is_empty());
        assert!(
            reasons[0].contains("element type"),
            "got: {:?}",
            reasons
        );
    }

    #[test]
    fn test_explain_fixed_array_length_mismatch() {
        // [Int32, Int32] into [String, String, String]
        let value = Type::FixedArray(vec![Type::Int32, Type::Int32]);
        let target = Type::FixedArray(vec![Type::Str, Type::Str, Type::Str]);
        let reasons = explain_incompatibility(&value, &target, None, false, false);
        assert!(!reasons.is_empty());
        assert!(
            reasons[0].contains("tuple"),
            "got: {:?}",
            reasons
        );
    }

    #[test]
    fn test_explain_scalar_vs_scalar_empty() {
        // Int32 into String: no structural sub-reason
        let reasons = explain_incompatibility(&Type::Int32, &Type::Str, None, false, false);
        assert!(
            reasons.is_empty(),
            "expected empty reasons for scalar-vs-scalar, got: {:?}",
            reasons
        );
    }
}

/// The implicit numeric conversions of spec §21: lossless widenings only (also used by the
/// post-monomorphization verifier, ADR-022).
pub fn is_numeric_compatible(value: &Type, target: &Type) -> bool {
    let vw = value.bit_width().unwrap_or(0);
    let tw = target.bit_width().unwrap_or(0);

    match (value.is_float(), target.is_float()) {
        // Float to float: wider target is fine
        (true, true) => tw >= vw,
        // Int to float: always ok if float can represent the integer range
        (false, true) => true,
        // Float to int: not implicitly compatible
        (true, false) => false,
        // Int to int
        (false, false) => {
            if value.is_signed() == target.is_signed() {
                tw >= vw
            } else if target.is_signed() {
                // Unsigned to signed: need more bits
                tw > vw
            } else {
                // Signed to unsigned: not implicitly compatible
                false
            }
        }
    }
}

/// The member of a union that a number of type `from` is converted to on entering it: `None` where
/// the union has `from` itself, holds `AnyVal`, or has no number it widens to without loss (spec §21). As for a literal,
/// the narrowest integer member wins, a signed one before an unsigned, then `Float64`.
pub fn number_member<'a>(from: &Type, members: &'a [Type]) -> Option<&'a Type> {
    let held = |m: &Type| m == from || (matches!(m, Type::IntLit(_)) && matches!(from, Type::Int32));
    if !from.is_numeric() || members.iter().any(|m| m.is_any_val() || held(m)) {
        return None;
    }
    members
        .iter()
        .filter(|m| m.is_numeric() && is_numeric_compatible(from, m))
        .min_by_key(|m| (m.is_float(), if m.is_float() { u8::from(**m != Type::Float64) } else { m.bit_width().unwrap_or(64) }, !m.is_signed()))
}

/// Whether a number held by a `from` has to be converted to be one of the members of the union `to`.
pub fn number_needs_conversion(from: &Type, to: &Type) -> bool {
    let Type::Union(to) = to else { return false };
    match from {
        Type::Union(from) => from.iter().any(|m| number_member(m, to).is_some()),
        other => number_member(other, to).is_some(),
    }
}

/// [`number_retags`] for the items of a list of `from` read as `to`. A list packing numbers narrower
/// than 32 bits hands each out under the `Int32` tag, whatever a box of its type carries.
pub fn list_retags(from: &Type, to: &Type) -> u64 {
    use lin_common::tags::*;
    let Type::Union(to) = to else { return 0 };
    let from = match from {
        Type::Union(members) => members.as_slice(),
        other => std::slice::from_ref(other),
    };
    let (mut retags, mut kept) = (0u64, 0u64);
    for held in from {
        let Some(boxed) = boxed_number_tag(held) else { continue };
        let listed = match held {
            Type::UInt8 | Type::UInt16 => TAG_INT32,
            _ => boxed,
        };
        for tag in [boxed, listed] {
            match number_member(held, to).and_then(boxed_number_tag) {
                Some(wanted) if wanted != tag => retags |= u64::from(wanted) << (4 * u32::from(tag)),
                _ => kept |= 0xF << (4 * u32::from(tag)),
            }
        }
    }
    retags & !kept
}

/// The tag a boxed number of type `ty` carries.
fn boxed_number_tag(ty: &Type) -> Option<u8> {
    use lin_common::tags::*;
    Some(match ty {
        Type::Int8 | Type::Int16 | Type::Int32 => TAG_INT32,
        Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::Int64 => TAG_INT64,
        Type::UInt64 => TAG_UINT64,
        Type::Float32 => TAG_FLOAT32,
        Type::Float64 => TAG_FLOAT64,
        _ => return None,
    })
}

/// The numbers a boxed value of the union `from` has to convert on entering the union `to`, as the
/// tag to convert to in the four bits at `4 * tag held`; zero where nothing converts. A tag that a
/// member of `from` which `to` takes as it is may carry is left alone: the box does not tell them apart.
pub fn number_retags(from: &Type, to: &Type) -> u64 {
    let (Type::Union(from), Type::Union(to)) = (from, to) else { return 0 };
    let (mut retags, mut kept) = (0u64, 0u64);
    for held in from {
        let Some(tag) = boxed_number_tag(held) else { continue };
        let nibble = 0xF << (4 * u32::from(tag));
        match number_member(held, to).and_then(boxed_number_tag) {
            Some(wanted) if wanted != tag => retags |= u64::from(wanted) << (4 * u32::from(tag)),
            _ => kept |= nibble,
        }
    }
    retags & !kept
}

// ── Generic-binding rules shared by the checker and the monomorphizer (ADR-017) ────────────────
// Both passes bind a generic `T` from the call's arguments and MUST agree on the result, or the
// monomorphizer specialises at one type while the typed arguments carry another (silent
// miscompile). The rules live here, once; the checker's `collect_type_subs` /
// `collect_and_save_subs_no_clobber` and lin-ir's `collect_subs` / `merge_arg_subs` all call them.

/// True when `wide` is exactly `narrow | Null` (the one union widening both passes recognise).
pub fn is_nullable_widening(wide: &Type, narrow: &Type) -> bool {
    matches!(wide, Type::Union(ms) if ms.len() == 2
        && ms.iter().any(|m| matches!(m, Type::Null))
        && ms.iter().any(|m| m == narrow))
}

/// The binding of one TypeVar after seeing a further candidate `t` within one unification: the
/// later candidate wins, except that `T | Null` is never narrowed back to `T`.
pub fn rebind_type_var(prev: Option<&Type>, t: &Type) -> Type {
    match prev {
        Some(prev) if is_nullable_widening(prev, t) => prev.clone(),
        _ => t.clone(),
    }
}

/// Argument compatibility used when merging bindings across arguments: assignability, plus an
/// `Iterator<T>` argument for an `Array<U>` parameter (spec 17.6). Same rule as the checker's call
/// check (`Checker::arg_compatible`).
pub fn arg_compatible_env(value: &Type, target: &Type, env: Option<&TypeEnv>, lenient_json: bool) -> bool {
    let allowance = if matches!(target, Type::Object { .. }) { ViewAllowance::Nested } else { ViewAllowance::TopLevel };
    with_view_allowance(allowance, || arg_compatible_inner(value, target, env, lenient_json))
}

fn arg_compatible_inner(value: &Type, target: &Type, env: Option<&TypeEnv>, lenient_json: bool) -> bool {
    if let (Type::Iterator(v_elem), Type::Array(t_elem)) = (value, target) {
        if is_compatible_env(v_elem, t_elem, env, lenient_json, &mut 0) {
            return true;
        }
    }
    is_compatible_env(value, target, env, lenient_json, &mut 0)
}

/// True when `candidate` is an object that omits a required (non-nullable) field of `existing`
/// (the unsound width-omission case): extras are fine, a missing required field is not.
pub fn omits_required_field(candidate: &Type, existing: &Type) -> bool {
    fn includes_null(t: &Type) -> bool {
        match t {
            Type::Null => true,
            Type::Union(vs) => vs.iter().any(includes_null),
            _ => false,
        }
    }
    if let (Type::Object { fields: cf, .. }, Type::Object { fields: ef, .. }) = (candidate, existing) {
        ef.iter().any(|(k, t)| !cf.contains_key(k) && !includes_null(t))
    } else {
        false
    }
}

/// Across arguments sharing one TypeVar: does the established binding `existing` survive a later
/// argument's candidate `fresh`? It does when `fresh` is assignable to it, or omits a required
/// field of it; otherwise the later candidate replaces it (last wins).
pub fn keep_established_binding(existing: &Type, fresh: &Type, env: Option<&TypeEnv>, lenient_json: bool) -> bool {
    arg_compatible_env(fresh, existing, env, lenient_json) || omits_required_field(fresh, existing)
}

thread_local! {
    /// Type parameters whose values a generic body converts to `AnyVal`, of this module and its imports.
    /// A function may not be passed for one.
    static ANY_WIDENED: std::cell::RefCell<std::collections::BTreeSet<u32>> =
        const { std::cell::RefCell::new(std::collections::BTreeSet::new()) };
}

/// The type parameters of the functions being checked that `ty` mentions.
pub(crate) fn rigid_params_in(ty: &Type) -> Vec<u32> {
    fn walk(ty: &Type, out: &mut Vec<u32>, depth: usize) {
        if depth > 16 {
            return;
        }
        let d = depth + 1;
        match ty {
            Type::TypeVar(id) if *id != u32::MAX && is_rigid_type_param(*id) => out.push(*id),
            Type::Array(e) | Type::Iterator(e) => walk(e, out, d),
            Type::FixedArray(es) | Type::Union(es) => es.iter().for_each(|e| walk(e, out, d)),
            Type::Object { fields, .. } => fields.values().for_each(|e| walk(e, out, d)),
            Type::Map { value, .. } => walk(value, out, d),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(ty, &mut out, 0);
    out
}

/// Record that a value of type `ty` is converted to `AnyVal`.
pub(crate) fn note_widened(ty: &Type) {
    if RIGID_TYPE_PARAMS.with(|r| r.borrow().is_empty()) {
        return;
    }
    let ids = rigid_params_in(ty);
    ANY_WIDENED.with(|w| w.borrow_mut().extend(ids));
}

pub(crate) fn mark_widened(id: u32) -> bool {
    ANY_WIDENED.with(|w| w.borrow_mut().insert(id))
}

pub(crate) fn is_widened(id: u32) -> bool {
    ANY_WIDENED.with(|w| w.borrow().contains(&id))
}

pub(crate) fn widened_params() -> std::collections::BTreeSet<u32> {
    ANY_WIDENED.with(|w| w.borrow().clone())
}

/// What checking a module adds to this thread's registries of type parameters.
pub(crate) struct ParamRegistries {
    widened: std::collections::BTreeSet<u32>,
    record_bounds: std::collections::HashMap<u32, indexmap::IndexMap<String, Type>>,
}

impl ParamRegistries {
    pub(crate) fn current() -> Self {
        Self { widened: widened_params(), record_bounds: RECORD_BOUNDS.with(|b| b.borrow().clone()) }
    }

    pub(crate) fn restore(&self) {
        ANY_WIDENED.with(|w| *w.borrow_mut() = self.widened.clone());
        RECORD_BOUNDS.with(|b| *b.borrow_mut() = self.record_bounds.clone());
    }
}

/// Re-register the widened parameters a cached module recorded (`TypedModule.any_widened`).
pub fn restore_widened_params(ids: &[u32]) {
    ANY_WIDENED.with(|w| w.borrow_mut().extend(ids.iter().copied()));
}

thread_local! {
    static INSTANTIATED: std::cell::RefCell<std::collections::BTreeSet<u32>> = const { std::cell::RefCell::new(std::collections::BTreeSet::new()) };
}

/// The type variables `instantiate_params` has bound since the last call.
pub(crate) fn take_instantiated_params() -> std::collections::BTreeSet<u32> {
    INSTANTIATED.with(|i| std::mem::take(&mut *i.borrow_mut()))
}

/// What each type variable in a function value's parameters stands for when the value is used with the
/// parameters `target`. A type parameter of the enclosing function, and `AnyVal`, stand for
/// themselves; a parameter type that is still open says nothing.
fn instantiate_params(value: &[Type], target: &[Type]) -> Option<std::collections::HashMap<u32, Type>> {
    fn bind(value: &Type, target: &Type, out: &mut std::collections::HashMap<u32, Type>) {
        match (value, target) {
            (Type::TypeVar(id), _) if *id != u32::MAX && !is_rigid_type_param(*id) => {
                out.entry(*id).or_insert_with(|| target.clone());
            }
            (Type::Array(v), Type::Array(t))
            | (Type::Iterator(v), Type::Iterator(t))
            | (Type::Map { value: v, .. }, Type::Map { value: t, .. }) => bind(v, t, out),
            (Type::FixedArray(v), Type::FixedArray(t)) => v.iter().zip(t).for_each(|(v, t)| bind(v, t, out)),
            (Type::Object { fields: v, .. }, Type::Object { fields: t, .. }) => {
                v.iter().for_each(|(k, v)| if let Some(t) = t.get(k) { bind(v, t, out) })
            }
            (Type::Function { params: v, ret: vr, .. }, Type::Function { params: t, ret: tr, .. }) => {
                v.iter().zip(t).for_each(|(v, t)| bind(v, t, out));
                bind(vr, tr, out);
            }
            _ => {}
        }
    }
    let mut out = std::collections::HashMap::new();
    value.iter().zip(target).filter(|(_, t)| !t.contains_generic_var()).for_each(|(v, t)| bind(v, t, &mut out));
    INSTANTIATED.with(|i| i.borrow_mut().extend(out.keys().copied()));
    (!out.is_empty()).then_some(out)
}

/// True when `ty` is, or structurally contains, a function type (through records, arrays, maps,
/// unions and named aliases). Such a value must not widen to `AnyVal`.
pub(crate) fn contains_function(ty: &Type, env: Option<&TypeEnv>, depth: usize) -> bool {
    if depth > 16 {
        return false;
    }
    let d = depth + 1;
    match ty {
        Type::Function { .. } => true,
        Type::Array(e) => contains_function(e, env, d),
        Type::FixedArray(es) | Type::Union(es) => es.iter().any(|e| contains_function(e, env, d)),
        Type::Object { fields, .. } => fields.values().any(|e| contains_function(e, env, d)),
        Type::Map { value, .. } => contains_function(value, env, d),
        Type::Named(n) => match env.and_then(|e| e.lookup_type(n)) {
            Some(decl) if decl.params.is_empty() => contains_function(&decl.body, env, d),
            _ => false,
        },
        _ => false,
    }
}

thread_local! {
    /// The quantified ids of every generic function whose body is being checked (innermost last).
    static RIGID_TYPE_PARAMS: std::cell::RefCell<Vec<(u32, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

thread_local! {
    /// Rigid ids temporarily treated as free (`RigidSuspend`).
    static RIGID_SUSPENDED: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// RAII scope in which rigid type parameters are treated as free: while checking the default of
/// a parameter that the default itself binds (`default: D = null`), and while checking the
/// arguments of a call that re-instantiates the enclosing generic's own parameters (polymorphic
/// recursion, #525 re-review).
pub(crate) struct RigidSuspend {
    count: usize,
}

impl RigidSuspend {
    pub(crate) fn new(id: u32) -> Self {
        RIGID_SUSPENDED.with(|r| r.borrow_mut().push(id));
        RigidSuspend { count: 1 }
    }

    /// Suspend several ids at once. `None` when `ids` is empty, so a caller can hold the guard in
    /// an `Option` and suspend nothing when there is nothing to suspend.
    pub(crate) fn many(ids: &[u32]) -> Option<Self> {
        if ids.is_empty() {
            return None;
        }
        RIGID_SUSPENDED.with(|r| r.borrow_mut().extend_from_slice(ids));
        Some(RigidSuspend { count: ids.len() })
    }
}

impl Drop for RigidSuspend {
    fn drop(&mut self) {
        RIGID_SUSPENDED.with(|r| {
            let mut r = r.borrow_mut();
            let keep = r.len().saturating_sub(self.count);
            r.truncate(keep);
        });
    }
}

/// Every rigid type parameter mentioned in `t` (#525 re-review: the ids a polymorphically
/// recursive call re-instantiates).
pub(crate) fn rigid_ids_in(t: &Type, out: &mut Vec<u32>) {
    match t {
        Type::TypeVar(id) => {
            if is_rigid_type_param(*id) && !out.contains(id) {
                out.push(*id);
            }
        }
        Type::Array(e) | Type::Iterator(e) | Type::Shared(e) | Type::Stream(e) | Type::Promise(e) => rigid_ids_in(e, out),
        Type::FixedArray(es) | Type::Union(es) | Type::Opaque(_, es) => es.iter().for_each(|e| rigid_ids_in(e, out)),
        Type::Map { key, value, .. } => {
            rigid_ids_in(key, out);
            rigid_ids_in(value, out);
        }
        Type::Object { fields, .. } => fields.values().for_each(|f| rigid_ids_in(f, out)),
        Type::Function { params, ret, .. } => {
            params.iter().for_each(|pp| rigid_ids_in(pp, out));
            rigid_ids_in(ret, out);
        }
        _ => {}
    }
}

/// RAII scope marking a generic function's own type parameters as rigid while its body (and
/// declared return) is checked. Restores the stack to its entry length on drop, so an early
/// error return inside the body cannot leak rigid ids.
pub(crate) struct RigidTypeParams {
    mark: usize,
}

impl RigidTypeParams {
    pub(crate) fn enter(ids: &[(u32, String)]) -> Self {
        TYPE_PARAM_NAMES.with(|n| {
            let mut n = n.borrow_mut();
            for (id, name) in ids {
                let shown = record_bound(*id).map(|b| b.to_string()).unwrap_or_else(|| name.clone());
                n.insert(*id, shown);
            }
        });
        let mark = RIGID_TYPE_PARAMS.with(|r| {
            let mut r = r.borrow_mut();
            let mark = r.len();
            r.extend(ids.iter().map(|(id, name)| (*id, record_bound(*id).map(|b| b.to_string()).unwrap_or_else(|| name.clone()))));
            mark
        });
        RigidTypeParams { mark }
    }
}

impl Drop for RigidTypeParams {
    fn drop(&mut self) {
        RIGID_TYPE_PARAMS.with(|r| r.borrow_mut().truncate(self.mark));
    }
}

thread_local! {
    static RECORD_BOUNDS: std::cell::RefCell<std::collections::HashMap<u32, indexmap::IndexMap<String, Type>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

pub(crate) fn clear_record_bound(id: u32) {
    RECORD_BOUNDS.with(|b| { b.borrow_mut().remove(&id); });
}

/// Forget every registered bound (a fresh analysis starts from none).
pub fn clear_record_bounds() {
    RECORD_BOUNDS.with(|b| b.borrow_mut().clear());
    ANY_WIDENED.with(|w| w.borrow_mut().clear());
}

/// Re-register the bounds a cached module recorded (`TypedModule.record_bounds`).
pub fn restore_record_bounds(entries: &[(u32, indexmap::IndexMap<String, Type>)]) {
    RECORD_BOUNDS.with(|b| {
        let mut b = b.borrow_mut();
        for (id, f) in entries { b.insert(*id, f.clone()); }
    });
}

pub(crate) fn set_record_bound(id: u32, fields: indexmap::IndexMap<String, Type>) {
    RECORD_BOUNDS.with(|b| { b.borrow_mut().insert(id, fields); });
}

thread_local! {
    static DISPLAY_RECORD_BOUNDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// While set on this thread, a hidden record-bounded type parameter prints as its declared record
/// instead of `?T<id>`, so editor output never names a parameter the user did not write.
pub fn set_display_record_bounds(on: bool) {
    DISPLAY_RECORD_BOUNDS.with(|c| c.set(on));
}

/// The declared record to print for `id` while [`set_display_record_bounds`] is on.
pub fn display_bound(id: u32) -> Option<Type> {
    if DISPLAY_RECORD_BOUNDS.with(|c| c.get()) { record_bound(id) } else { None }
}

/// The declared fields of a hidden record-bounded type parameter, as an open record type.
pub fn record_bound(id: u32) -> Option<Type> {
    RECORD_BOUNDS.with(|b| b.borrow().get(&id).map(|f| Type::Object { fields: f.clone().into(), sealed: false, name: None }))
}

/// `ty` with each hidden record-bounded parameter in a list, tuple or union replaced by its bound.
pub(crate) fn with_record_bounds(ty: &Type) -> Type {
    match ty {
        Type::TypeVar(id) => record_bound(*id).unwrap_or_else(|| ty.clone()),
        Type::Array(e) => Type::Array(Box::new(with_record_bounds(e))),
        Type::FixedArray(es) => Type::FixedArray(es.iter().map(with_record_bounds).collect()),
        Type::Union(ms) => Type::Union(ms.iter().map(with_record_bounds).collect()),
        _ => ty.clone(),
    }
}

/// the type a hidden record-bounded parameter `id` takes for an argument of type `cand`:
/// `cand` itself when it is a packed record with every declared field at the identical type (or
/// another such parameter), otherwise exactly the declared fields. `None` when `id` has no bound.
/// `exact_fields` demands identical field types, as for a parameter that is the element of an array or map.
pub fn record_param_instance(id: u32, cand: &Type, env: Option<&TypeEnv>, exact_fields: bool) -> Option<Type> {
    let Some(Type::Object { fields: bf, .. }) = record_bound(id) else { return None };
    Some(record_instance(bf.into(), cand, env, exact_fields))
}

/// `record_param_instance` for the declared fields `bf`, which for a generic record parameter are
/// its bound with the type parameters filled in.
pub fn record_instance(bf: indexmap::IndexMap<String, Type>, cand: &Type, env: Option<&TypeEnv>, exact_fields: bool) -> Type {
    let expanded = match (cand, env) {
        (Type::Named(n), Some(env)) => env.lookup_type(n).filter(|d| d.params.is_empty()).map(|d| d.body.clone()).unwrap_or_else(|| cand.clone()),
        _ => cand.clone(),
    };
    let same = |a: &Type, b: &Type| format!("{:?}", a.erase_lambda_sets()) == format!("{:?}", b.erase_lambda_sets());
    let fits = |u: &Type, t: &Type| same(u, t) || (!exact_fields && with_view_allowance(ViewAllowance::Nested, || is_compatible_env(u, t, env, false, &mut 0)));
    let ok = match &expanded {
        Type::Object { fields: af, sealed: true, .. } => bf.iter().all(|(k, t)| af.get(k).is_some_and(|u| fits(u, t))),
        Type::Union(ms) => ms.iter().all(|m| matches!(m, Type::Object { fields: af, .. } if bf.iter().all(|(k, t)| af.get(k).is_some_and(|u| fits(u, t))))),
        Type::TypeVar(v) => match record_bound(*v) {
            Some(Type::Object { fields: af, .. }) => bf.iter().all(|(k, t)| af.get(k).is_some_and(|u| same(u, t))),
            _ => false,
        },
        _ => false,
    };
    if ok { cand.clone() } else { Type::object_sealing(bf) }
}

/// `ty` with every hidden record parameter of a function type replaced by the record it declares:
/// the type the function has to a reader of the source (diagnostics, overload ranking, hover).
pub fn declared_view(ty: &Type) -> Type {
    match ty {
        Type::Function { params, ret, required, lset, opaque } if params.iter().any(|p| hidden_view(p).is_some()) => Type::Function {
            params: params.iter().map(|p| hidden_view(p).unwrap_or_else(|| p.clone())).collect(),
            ret: ret.clone(),
            required: *required,
            lset: lset.clone(),
            opaque: *opaque,
        },
        _ => ty.clone(),
    }
}

/// `ty` with every hidden record parameter at its top level, or among the members of a top-level
/// union, replaced by the record it declares: what an index, field read or write sees.
pub fn declared_object_type(ty: &Type) -> Type {
    match ty {
        Type::TypeVar(id) => record_bound(*id).unwrap_or_else(|| ty.clone()),
        Type::Union(ms) if ms.iter().any(|m| record_bound_of(m).is_some()) => {
            Type::Union(ms.iter().map(|m| record_bound_of(m).unwrap_or_else(|| m.clone())).collect())
        }
        _ => ty.clone(),
    }
}

/// True when `ty` holds a hidden record parameter joined with another record, at any depth of a
/// container: a value of such a type would be a copy of the caller's record, not the record itself.
pub fn mentions_hidden_join(ty: &Type) -> bool {
    match ty {
        Type::Union(ms) => {
            let non_null = ms.iter().filter(|m| !matches!(m, Type::Null)).count();
            (non_null >= 2 && ms.iter().any(|m| record_bound_of(m).is_some())) || ms.iter().any(mentions_hidden_join)
        }
        Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Promise(t) => mentions_hidden_join(t),
        Type::FixedArray(ts) => ts.iter().any(mentions_hidden_join),
        Type::Map { value, .. } => mentions_hidden_join(value),
        Type::Object { fields, .. } => fields.values().any(mentions_hidden_join),
        _ => false,
    }
}

/// Rewrite the fields of every hidden record parameter's bound.
pub fn map_record_bounds(f: impl Fn(&Type) -> Type) {
    let mut bounds = RECORD_BOUNDS.with(|b| b.borrow().clone());
    for fields in bounds.values_mut() {
        for ty in fields.values_mut() {
            *ty = f(ty);
        }
    }
    RECORD_BOUNDS.with(|b| *b.borrow_mut() = bounds);
}

pub fn record_bound_of(ty: &Type) -> Option<Type> {
    match ty { Type::TypeVar(id) => record_bound(*id), _ => None }
}

/// The hidden record parameter at the leaf of `t` (alone, or as the element of arrays and maps).
pub fn hidden_leaf_id(t: &Type) -> Option<u32> {
    match t {
        Type::TypeVar(id) if record_bound(*id).is_some() => Some(*id),
        Type::Array(e) => hidden_leaf_id(e),
        Type::Map { value, .. } => hidden_leaf_id(value),
        _ => None,
    }
}

/// The record a resolved inline parameter type declares at its leaf: the type itself, or the value
/// type of the arrays and maps around it.
pub fn hidden_leaf_fields(ty: &Type) -> Option<indexmap::IndexMap<String, Type>> {
    match ty {
        Type::Object { fields, .. } => Some(fields.clone().into()),
        Type::Array(e) => hidden_leaf_fields(e),
        Type::Map { value, .. } => hidden_leaf_fields(value),
        _ => None,
    }
}

/// `ty` with the record at its leaf replaced by the hidden parameter `id`.
pub fn rewrap_hidden(ty: &Type, id: u32) -> Type {
    match ty {
        Type::Array(e) => Type::Array(Box::new(rewrap_hidden(e, id))),
        Type::Map { key, value, name } => Type::Map { key: key.clone(), value: Box::new(rewrap_hidden(value, id)), name: name.clone() },
        _ => Type::TypeVar(id),
    }
}

/// The type a parameter has to a reader of the source: a hidden record parameter replaced by the
/// record it declares, packed when it is the element of an array or map. `None` when it has none.
pub fn hidden_view(ty: &Type) -> Option<Type> {
    fn elem(ty: &Type) -> Option<Type> {
        match ty {
            Type::TypeVar(id) => match record_bound(*id) {
                Some(Type::Object { fields, .. }) => Some(Type::object_sealing(fields.into())),
                _ => None,
            },
            Type::Array(e) => elem(e).map(|v| Type::Array(Box::new(v))),
            Type::Map { key, value, name } => elem(value).map(|v| Type::Map { key: key.clone(), value: Box::new(v), name: name.clone() }),
            _ => None,
        }
    }
    match ty {
        Type::TypeVar(id) => record_bound(*id),
        _ => elem(ty),
    }
}

fn same_fields(a: &Type, b: &Type) -> bool {
    matches!((a, b), (Type::Object { fields: x, .. }, Type::Object { fields: y, .. }) if x == y)
}

/// The inline record parameters a function with a declared record return type may hand back, by index,
/// and whether it also returns records it builds itself.
#[derive(Clone, Debug, Default)]
pub struct BoundReturn {
    pub params: Vec<usize>,
    /// Array and map parameters, by index, whose elements the body may hand back (`xs[0]`, `xs.at(0)`).
    pub elems: Vec<usize>,
    pub fresh: bool,
    /// The types of the records the body hands back that are not its parameters (a module value, the
    /// result of a function), each a wider record than the declared one.
    pub shared: Vec<Type>,
}

/// Whether `wide` is a record that has every field of `narrow` at the same type, and more.
pub fn is_wider_record(wide: &Type, narrow: &Type) -> bool {
    matches!((wide, narrow), (Type::Object { fields: w, .. }, Type::Object { fields: n, .. }) if w.len() > n.len() && n.iter().all(|(k, t)| w.get(k) == Some(t)))
}

/// A declared return type that is exactly the record a hidden parameter is bounded by (`(a: {..}): {..} => a`),
/// or an array or map of it (`(xs: {..}[]): {..}[] => xs`), is that parameter's type, so the result keeps the
/// caller's type. `bound` holds the indexes of the bare record parameters the body may return (or an array of
/// one), which is what lets record parameters bind a record return or an array of records return; several
/// parameters give the union of their types.
pub fn hidden_return(ret: Type, params: &[Type], bound: Option<&BoundReturn>) -> Type {
    let fresh = bound.is_some_and(|b| b.fresh);
    let elems: &[usize] = bound.map_or(&[], |b| b.elems.as_slice());
    let shared: &[Type] = bound.map_or(&[], |b| b.shared.as_slice());
    let bound: &[usize] = bound.map_or(&[], |b| b.params.as_slice());
    match &ret {
        Type::Array(e) => {
            for p in params {
                if matches!(p, Type::Array(_) | Type::Map { .. }) && hidden_leaf_id(p).is_some() && hidden_view(p).as_ref() == Some(&ret) {
                    return p.clone();
                }
            }
            if let (Some(p @ Type::TypeVar(_)), Type::Object { .. }) = (bound.first().and_then(|i| params.get(*i)), &**e) {
                if hidden_view(p).as_ref().is_some_and(|v| same_fields(v, e)) {
                    return Type::Array(Box::new(p.clone()));
                }
            }
        }
        Type::Map { .. } => {
            for p in params {
                if matches!(p, Type::Array(_) | Type::Map { .. }) && hidden_leaf_id(p).is_some() && hidden_view(p).as_ref() == Some(&ret) {
                    return p.clone();
                }
            }
        }
        Type::Object { .. } => {
            let bound_params: Vec<Type> = bound
                .iter()
                .filter_map(|i| params.get(*i))
                .filter(|p| matches!(p, Type::TypeVar(_)) && hidden_view(p).as_ref().is_some_and(|v| same_fields(v, &ret)))
                .cloned()
                .collect();
            let elem_members: Vec<Type> = elems
                .iter()
                .filter_map(|i| params.get(*i))
                .filter(|p| matches!(p, Type::Array(_) | Type::Map { .. }))
                .filter_map(|p| hidden_leaf_id(p).map(Type::TypeVar))
                .filter(|m| hidden_view(m).as_ref().is_some_and(|v| same_fields(v, &ret)))
                .collect();
            if !bound_params.is_empty() || !elem_members.is_empty() || !shared.is_empty() {
                let mut members = bound_params;
                for m in elem_members.into_iter().chain(shared.iter().cloned()) {
                    if !members.contains(&m) {
                        members.push(m);
                    }
                }
                if fresh {
                    members.push(ret.clone());
                }
                return Type::flatten_union(members);
            }
        }
        _ => {}
    }
    ret
}

/// True while the body of a function that declares a type parameter is being checked.
pub(crate) fn in_generic_fn() -> bool {
    RIGID_TYPE_PARAMS.with(|r| r.borrow().iter().any(|(i, _)| record_bound(*i).is_none()))
}

/// True while the body of a function with a hidden record parameter is being checked.
pub(crate) fn in_hidden_record_fn() -> bool {
    RIGID_TYPE_PARAMS.with(|r| r.borrow().iter().any(|(i, _)| record_bound(*i).is_some()))
}

/// True when `id` is a type parameter of a generic function whose body is being checked.
pub(crate) fn is_rigid_type_param(id: u32) -> bool {
    if RIGID_SUSPENDED.with(|r| r.borrow().contains(&id)) {
        return false;
    }
    RIGID_TYPE_PARAMS.with(|r| r.borrow().iter().any(|(i, _)| *i == id))
}

/// The source name of rigid type parameter `id` (`T`), if it is one.
pub(crate) fn rigid_type_param_name(id: u32) -> Option<String> {
    RIGID_TYPE_PARAMS.with(|r| r.borrow().iter().rev().find(|(i, _)| *i == id).map(|(_, n)| n.clone()))
}

/// Whether a value of rigid type parameter `id` may flow into `target` (see the compat arm).
fn rigid_admits(target: &Type, id: u32) -> bool {
    match target {
        Type::TypeVar(x) => *x == id || !is_rigid_type_param(*x),
        Type::Union(ms) => ms.iter().any(|m| rigid_admits(m, id)),
        _ => false,
    }
}

/// Whether `value` may flow into rigid type parameter `id`: only `id` itself, a non-rigid type
/// variable (`AnyVal`, an inference var), `Never`, or a union of those. The trusted stdlib
/// (`lenient`) may also pass a `Null` member: its map walks read `obj[k]` (`V | Null`) for a key
/// it just took from `keys(obj)`.
fn fits_rigid(value: &Type, id: u32, lenient: bool) -> bool {
    match value {
        Type::TypeVar(x) => *x == id || !is_rigid_type_param(*x),
        Type::Never => true,
        Type::Null => lenient,
        Type::Union(ms) => ms.iter().all(|m| fits_rigid(m, id, lenient)),
        _ => false,
    }
}

/// `msg` with each rigid type parameter's display form (`?T9001`) replaced by its source name.
pub(crate) fn name_rigid_type_params(msg: &str) -> String {
    RIGID_TYPE_PARAMS.with(|r| {
        let mut out = msg.to_string();
        for (id, name) in r.borrow().iter().rev() {
            let pat = format!("?T{id}");
            let mut res = String::with_capacity(out.len());
            let mut rest = out.as_str();
            while let Some(i) = rest.find(&pat) {
                let after = &rest[i + pat.len()..];
                res.push_str(&rest[..i]);
                if after.starts_with(|c: char| c.is_ascii_digit()) {
                    res.push_str(&pat);
                } else {
                    res.push_str(name);
                }
                rest = after;
            }
            res.push_str(rest);
            out = res;
        }
        out
    })
}

thread_local! {
    /// The source name of every type parameter whose generic body has been checked on this thread
    /// (ids are module-unique, see `Checker::set_module_tag`), kept after the body so a diagnostic
    /// rendered later can still name them (`render_type_vars`).
    static TYPE_PARAM_NAMES: std::cell::RefCell<std::collections::HashMap<u32, String>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Forget the names registered by earlier checks on this thread, so a module's diagnostics name
/// only its own type parameters. An imported module's leftover variable then renders as `_`
/// whether that module was just checked or came from the cache (#525 re-review).
pub(crate) fn reset_type_param_names() {
    TYPE_PARAM_NAMES.with(|n| n.borrow_mut().clear());
}

/// Show `id`, a parameter with neither an annotation nor a type yet, as the dynamic type it is.
pub(crate) fn name_dynamic_type_var(id: u32) {
    TYPE_PARAM_NAMES.with(|n| n.borrow_mut().insert(id, "AnyVal".to_string()));
}

/// `msg` with every type-variable display form (`?T9001`) replaced: a type parameter by its
/// declared name (`T`), any other variable (an inference variable not yet solved) by `_`. Internal
/// ids are meaningless to a user (#525 review).
pub fn render_type_vars(msg: &str) -> String {
    if !msg.contains("?T") {
        return msg.to_string();
    }
    let msg = name_rigid_type_params(msg);
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg.as_str();
    while let Some(i) = rest.find("?T") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let digits = after.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            out.push_str("?T");
            rest = after;
            continue;
        }
        let id: Option<u32> = after[..digits].parse().ok();
        let name = id.and_then(|id| TYPE_PARAM_NAMES.with(|n| n.borrow().get(&id).cloned()));
        out.push_str(name.as_deref().unwrap_or("_"));
        rest = &after[digits..];
    }
    out.push_str(rest);
    out
}

/// `render_type_vars` over a diagnostic's message, notes and help.
/// The default a `??` would obviously give a value of type `ty`.
fn obvious_default(ty: &Type) -> Option<&'static str> {
    Some(match ty {
        Type::Str => "\"\"",
        Type::Bool => "false",
        Type::Float32 | Type::Float64 => "0.0",
        Type::Array(_) => "[]",
        Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8 | Type::UInt16
        | Type::UInt32 | Type::UInt64 => "0",
        _ => return None,
    })
}

/// An iterable parameter's union, in words.
fn name_iterables(text: &str) -> String {
    ["_[] | Iterator<AnyVal> | Stream<AnyVal>", "`_[]`, `Iterator<AnyVal>`, `Stream<AnyVal>`"]
        .iter()
        .fold(text.to_string(), |text, union| text.replace(union, "a list, iterator or stream"))
}

pub fn render_diagnostic_type_vars(d: &mut lin_common::Diagnostic) {
    d.message = name_iterables(&render_type_vars(&d.message));
    for (_, n) in d.notes.iter_mut() {
        *n = render_type_vars(n);
    }
    if let Some(h) = d.help.as_mut() {
        *h = render_type_vars(h);
    }
}

/// True when `t` mentions a type variable that is not a rigid type parameter of the generic body
/// being checked (an inference var, a callee's unbound parameter, or `AnyVal`).
pub(crate) fn contains_free_type_var(t: &Type) -> bool {
    match t {
        Type::TypeVar(id) => !is_rigid_type_param(*id),
        Type::Array(e) | Type::Iterator(e) | Type::Shared(e) | Type::Stream(e) | Type::Promise(e) => contains_free_type_var(e),
        Type::FixedArray(es) | Type::Union(es) => es.iter().any(contains_free_type_var),
        Type::Map { key, value, .. } => contains_free_type_var(key) || contains_free_type_var(value),
        Type::Object { fields, .. } => fields.values().any(contains_free_type_var),
        Type::Function { params, ret, .. } => params.iter().any(contains_free_type_var) || contains_free_type_var(ret),
        _ => false,
    }
}

