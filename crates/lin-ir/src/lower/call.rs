use super::*;

// -------------------------------------------------------------------------
// Call lowering
// -------------------------------------------------------------------------

/// Lower a single call argument, coercing it to the callee's parameter type. When the
/// argument is a closure literal and the parameter declares a callback with a concrete
/// (non-union, non-void) return type, the closure is compiled to return that concrete type
/// (so an AST-compiled higher-order callee receives a raw value), bypassing the uniform
/// boxed-return ABI.
pub(crate) fn mark_call_copy(args: Vec<Temp>, target: &Type, builder: &mut FuncBuilder) {
    let dst = builder.alloc_temp(Type::Null);
    builder.emit(Instruction::CallIntrinsic {
        dst,
        intrinsic: Intrinsic::MarkCallCopy { target: Box::new(target.clone()) },
        args,
        ret_ty: Type::Null,
    });
}

/// Where a function value taking a record is given as one taking a wider record, its wrapper converts
/// each argument by copying. A `source` function known only to read the copy needs no mark, and nor
/// does one that never writes a copy whose fields are only typed differently: whoever it hands that
/// copy to holds a value of its own.
pub(crate) fn note_widened_params(source: &TypedExpr, from: &Type, to: &Type, builder: &mut FuncBuilder, ctx: &LowerCtx) {
    let (Type::Function { params: takes, .. }, Type::Function { params: given, .. }) = (from, to) else { return };
    let mut source = source;
    while let TypedExpr::Coerce { expr, .. } = source {
        source = expr;
    }
    for (i, (take_ty, give)) in takes.iter().zip(given).enumerate() {
        let unwritten = match source {
            TypedExpr::LocalGet { slot, .. } => ctx.unwritten_params.get(&(*slot, i)).copied(),
            _ => None,
        };
        if unwritten == Some(true) || (unwritten.is_some() && !crate::anon_safety::drops_fields(give, take_ty)) {
            continue;
        }
        let Some(take) = crate::anon_safety::param_copy_target(take_ty) else { continue };
        if crate::anon_safety::conversion_copies(give, &take) {
            mark_call_copy(Vec::new(), &take, builder);
        }
    }
}

pub(crate) fn lower_call_arg(a: &TypedExpr, param_ty: Option<&Type>, only_reads: bool, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    if let (TypedExpr::Function { name, params, body, ret_type, captures, thread_bound, .. },
            Some(Type::Function { params: cb_params, ret: cb_ret, .. })) = (a, param_ty)
    {
        // Only force a concrete return when the callback's params are ALSO concrete. If any
        // param is union/AnyVal (TypeVar), the AST closure-call convention
        // (build_closure_call_typed) calls with a boxed (ptr) return and unboxes — so the
        // closure must keep the uniform boxed ABI, not a forced concrete return.
        let concrete_params = cb_params.iter().all(|p| !is_union_ty(p));
        if concrete_params && !is_union_ty(cb_ret) && !matches!(**cb_ret, Type::Null | Type::Never) {
            return lower_callback_arg(cb_ret, name.as_deref(), params, body, ret_type, captures, *thread_bound, builder, ctx);
        }
    }
    // Sum-variant literal → unboxed-sum param (#206): build the packed `SumNode` DIRECTLY, moving
    // a recursive child (`"rest": acc`) into the node. Without this the literal is built as a
    // sealed variant record and then re-materialised into a boxed map (a full copy of the child
    // subtree) and projected to a `SumNode` at the call boundary: O(n) per call, so building a
    // list/tree through a self tail call is O(n^2).
    if let Some(pt) = param_ty {
        if crate::repr::sum_type_eligible(pt) {
            if let Some(t) = try_lower_sum_literal(a, pt, builder, ctx) {
                return t;
            }
        }
    }
    // Sealed record literal → sealed record param: construct the packed struct DIRECTLY (each
    // field stored by offset) without the build-boxed-LinObject-then-project round-trip that the
    // generic `lower_expr` + `lower_coerce_arg` path pays (lin_object_alloc + N sets + N
    // lin_object_get). Fires when the param is a sealed scalar record and the argument is an
    // object literal with no spreads and at least the target fields — the standard
    // `try_lower_sealed_literal` preconditions. The `Named`-param analogue lives in
    // `try_lower_sealed_literal_into_named` (called from `lower_call_arg_tracked` above).
    //
    // GATED to records whose fields are ALL scalar or String: no Array / nested-record fields.
    // `try_lower_sealed_literal` calls plain `lower_expr` for each field, which produces
    // unsealed/boxed representations for array literals and nested object literals. When a sealed
    // struct field is an array (e.g. `stopTimes: StopTime[]`), the field value from `lower_expr`
    // is a boxed `Object[]`, but the sealed slot expects a packed `StopTime[]`. Storing verbatim
    // corrupts the struct (the codegen's `sealed_repr_differs` returns false for Array→Array,
    // so no coerce fires). The Coerce path (lower_expr + lower_coerce_arg) handles this correctly
    // via `sealed_project_from_boxed` / `sealed_array_project_owned` inside codegen. Restrict to
    // scalar+String records where the field representation is already correct from `lower_expr`.
    if let Some(pt) = param_ty {
        if is_sealed_scalar_repr(pt) {
            let all_scalar_or_string = match pt {
                Type::Object { fields, .. } =>
                    fields.values().all(|f| f.is_flat_scalar() || f.is_string_ish() || matches!(f, Type::Bool)),
                _ => false,
            };
            if all_scalar_or_string {
                if let Some(t) = try_lower_sealed_literal(a, pt, builder, ctx) {
                    return t;
                }
            }
        }
    }
    // #163: a `*SumNode` local narrowed to a sub-union (a match `else` arm) passed to a param of
    // the FULL sum (or its `Named` alias, or `S | Null`) is the same node: read it at its stored sum
    // type instead of converting it into the sub-union and back.
    let widened = widen_narrowed_sum_arg(a, param_ty, builder);
    let a = widened.as_ref().unwrap_or(a);
    let t = lower_expr(a, builder, ctx);
    // A callee that keeps or writes what it is given gets a value of its own where the slot's
    // fields are typed differently.
    if let Some(p) = param_ty {
        if super::coerce::needs_own_copy(&a.ty(), p) && !only_reads {
            return super::coerce::copy_map_record(t, &a.ty(), p, builder);
        }
    }
    let coerced = lower_coerce_arg(t, &a.ty(), param_ty, builder);
    coerced
}

/// `Some(a')` — `a` re-typed at its slot's stored sum type (`widen_narrowed_sum_local`) — when
/// `param_ty` takes the stored sum's node layout as is (the same tag layout, its `Named` alias, or
/// `S | Null`).
fn widen_narrowed_sum_arg(a: &TypedExpr, param_ty: Option<&Type>, builder: &FuncBuilder) -> Option<TypedExpr> {
    let param_ty = param_ty?;
    let w = crate::lower::expr::widen_narrowed_sum_local(a, builder)
        .or_else(|| crate::lower::expr::widen_narrowed_variant_local(a, builder))?;
    let stored = w.ty();
    let same_node = match param_ty {
        // The `Named` alias must be THIS sum (its self-name, registered with this layout).
        Type::Named(n) => {
            Type::sum_recursive_self_name(&stored).as_deref() == Some(n.as_str())
                && Type::sum_disc_values(&stored).is_some_and(|t| Type::sum_alias_matches(n, &t, &stored))
        }
        _ => Type::same_sum_tags(&stored, param_ty),
    };
    same_node.then_some(w)
}

/// Lower argument `i` of a call, combining two concerns:
///   1. When `i` is the callback index of a KNOWN synchronous combinator (`cb_idx`), enable
///      the captured-cell safe-context (`safe_callback_depth`, a counter so nested combinator
///      callbacks stay safe) so a closure lowered there keeps its captured cells freeable.
///   2. Capture the RAW (pre-coercion) temp when the argument is a fresh-alloc heap literal
///      boxed into an AnyVal/union parameter — the fresh temp — so `lower_call`
///      can transfer its ownership on escape (see `escape_alias`). Returns `None` otherwise.
/// The two are mutually exclusive in practice (the combinator-callback path lowers a closure,
/// which is never a boxed fresh heap literal), but composing them keeps the call site uniform.
/// A record LITERAL flowing into a `Named` param that the callee reads as a SEALED struct (the
/// self-recursive-call case — `func.ty()` carries the unexpanded `Named` alias while the callee
/// body resolved it to the sealed `Object`). Construct the sealed struct DIRECTLY (each field
/// stored by offset) instead of building a boxed `LinObject` and projecting it back — which would
/// pay a per-call `lin_object_alloc` + N sets + N `lin_object_get` on a hot recursive path. Returns
/// `Some` having lowered the arg as a sealed struct, `None` to fall through to the generic path.
/// (The generic path's `lower_coerce_arg` still PROJECTS correctly for the cases this misses, e.g.
/// a non-literal sealed-compatible value flowing into a `Named` param — this is only the
/// construction fast path.)
pub(crate) fn try_lower_sealed_literal_into_named(
    a: &TypedExpr,
    param_ty: Option<&Type>,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    if !matches!(param_ty, Some(Type::Named(_))) {
        return None;
    }
    let TypedExpr::MakeObject { fields, spreads, .. } = a else { return None };
    if !spreads.is_empty() {
        return None;
    }
    let aty = a.ty();
    let Type::Object { fields: afields, .. } = &aty else { return None };
    if afields.is_empty() || !afields.values().all(is_sealed_field_ty) {
        return None;
    }
    if !afields.keys().all(|k| fields.iter().any(|(fk, _)| fk == k)) {
        return None;
    }
    let sealed_ty = Type::sealed_object(afields.clone().into());
    try_lower_sealed_literal(a, &sealed_ty, builder, ctx)
}

pub(crate) fn lower_call_arg_tracked(
    a: &TypedExpr,
    param_ty: Option<&Type>,
    i: usize,
    cb_idx: Option<usize>,
    only_reads: bool,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    // An object literal passed as `AnyVal` is built as any literal written where `AnyVal` is expected.
    let retagged = param_ty
        .filter(|p| p.is_any_val() && matches!(a, TypedExpr::MakeObject { .. }))
        .and_then(|p| super::coerce::retag_for_slot(a, p));
    let a = retagged.as_ref().unwrap_or(a);
    if let Some(p) = param_ty {
        note_widened_params(a, &a.ty(), p, builder, ctx);
    }
    // Sealed record literal → `Named` param: construct the sealed struct directly (see helper).
    // Checked BEFORE the boxed-shell branch below, which would otherwise box the literal as AnyVal.
    if let Some(t) = try_lower_sealed_literal_into_named(a, param_ty, builder, ctx) {
        return t;
    }
    // Fresh-alloc heap literal boxed into an AnyVal/union param. (This path never coincides with a
    // combinator callback.)
    if arg_box_is_caller_owned_shell(&a.ty(), param_ty) && expr_is_fresh_alloc(a) {
        let raw = lower_expr(a, builder, ctx);
        return lower_coerce_arg(raw, &a.ty(), param_ty, builder);
    }
    // Combinator callback position: enable the safe captured-cell context while lowering.
    if cb_idx == Some(i) {
        ctx.safe_callback_depth += 1;
        let t = lower_call_arg(a, param_ty, only_reads, builder, ctx);
        ctx.safe_callback_depth -= 1;
        return t;
    }
    lower_call_arg(a, param_ty, only_reads, builder, ctx)
}

/// A non-tail self-call of a local function `val` (see [`SelfCall`]): a direct call of the function
/// with its declared parameter types, passing its own env parameter on (`Temp(0)` of a closure),
/// then the closure-ABI return (a box, unless it returns exactly `result_type`) converted to the
/// declared result like the indirect-call bridges below.
fn lower_self_call(sc: &SelfCall, args: &[TypedExpr], result_type: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let mut lowered: Vec<Temp> = if sc.is_closure { vec![Temp(0)] } else { Vec::new() };
    for (i, a) in args.iter().enumerate() {
        lowered.push(lower_call_arg_tracked(a, sc.params.get(i), i, None, false, builder, ctx));
    }
    let same = sc.ret == *result_type || matches!(sc.ret, Type::Null | Type::Never) || conv::aliases_source(&sc.ret, result_type);
    let call_ty = if same { result_type.clone() } else { sc.ret.clone() };
    let call_dst = builder.alloc_temp(call_ty.clone());
    builder.emit(Instruction::Call { dst: call_dst, callee: CallTarget::Direct(sc.fid), args: lowered, ret_ty: call_ty.clone() });
    if same {
        return call_dst;
    }
    // The closure-ABI return (a box) converted to the declared result; `rc_insert` owns the RC.
    let out = builder.alloc_temp(result_type.clone());
    builder.emit(Instruction::Coerce { dst: out, src: call_dst, from_ty: call_ty, to_ty: result_type.clone() });
    out
}

pub(crate) fn lower_call(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    is_tail: bool,
    partial: bool,
    span: lin_common::Span,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    let viewed = (!partial).then(|| crate::lower::slice_view::view_argument(func, args, result_type, is_tail, builder, ctx)).flatten();
    let args = viewed.as_deref().unwrap_or(args);
    // Arity of a non-partial call. The checker enforces it for every callee with a KNOWN function
    // type (#347), but a callee whose type is a type variable at check time (`val call1 = (f) =>
    // f(1)`) is only resolved after monomorphization, so a mismatch can surface here. Report it as
    // a normal user-facing error (BUILD-ONLY: `lin check` and the LSP stop before lowering and
    // never see it; the build aborts on lowering diagnostics) instead of emitting a
    // call that reads garbage arguments. The bare `Function` annotation accepts any arity.
    if let Type::Function { required, opaque: false, .. } = func.ty() {
        if !partial && args.len() < required {
            crate::lower::push_lowering_error(
                lin_common::Diagnostic::error(
                    span,
                    format!("Too few arguments: expected at least {}, got {}", required, args.len()),
                )
                .with_help(
                    "the callee's type was only known after specialisation; pass every argument, or partially apply with a trailing comma: f(x,)"
                        .to_string(),
                ),
            );
            return builder.alloc_temp(result_type.clone());
        }
    }
    if !partial {
        if let Some(flat) = crate::lower::combinator::lower_mapped_flatten(func, args, result_type, builder, ctx) {
            return flat;
        }
        if let Some(rewritten) = crate::lower::from_entries::rewrite_from_entries(func, args, result_type, span, builder, ctx) {
            return lower_expr(&rewritten, builder, ctx);
        }
        if let Some(rewritten) = crate::lower::iter_source::rewrite_iter_source(func, args, result_type, span, builder, ctx) {
            return lower_expr(&rewritten, builder, ctx);
        }
        if let Some(rewritten) = crate::lower::find_position::rewrite_find_position(func, args, result_type, span, builder, ctx) {
            return lower_expr(&rewritten, builder, ctx);
        }
        if let Some(length) = lower_map_list_length(func, args, result_type, builder, ctx) {
            return length;
        }
        if let Some(rewritten) = crate::lower::inline_spec::rewrite_inlined_spec(func, args, result_type, span, builder, ctx) {
            return lower_expr(&rewritten, builder, ctx);
        }
        if let Some(rewritten) = rewrite_zip_chain(func, args, result_type, span, builder, ctx) {
            return lower_expr(&rewritten, builder, ctx);
        }
        if let Some(rewritten) = rewrite_at(func, args, result_type, span, builder, ctx) {
            return lower_expr(&rewritten, builder, ctx);
        }
        if let Some(value) = lower_boxed_at(func, args, result_type, builder, ctx) {
            return value;
        }
        if let Some(map) = lower_map_omit(func, args, result_type, builder, ctx) {
            return map;
        }
        if let Some(map) = lower_map_merge(func, args, result_type, builder, ctx) {
            return map;
        }
        mark_map_walk(func, args, builder, ctx);
        if let Some(search) = mark_reversed_walk(func, args, builder, ctx) {
            return lower_intrinsic_call(search, args, result_type, builder, ctx);
        }
        if let Some(list) = lower_union_map_values(func, args, result_type, builder, ctx) {
            return list;
        }
    }
    if !partial {
        if let Some(out) = lower_applied_lambda(func, args, result_type, builder, ctx) {
            return out;
        }
    } else if matches!(func.ty(), Type::Function { ref params, required, .. } if required < params.len()) {
        // The result keeps the defaults of the parameters it leaves, which the function's value carries.
        return lower_value_call(func, args, result_type, false, builder, ctx);
    }
    // A `val` that only names a function of this module is called as that function.
    if let TypedExpr::LocalGet { slot, ty: ty @ Type::Function { params, .. }, span: at } = func {
        if let Some(&function) = ctx.alias_slots.get(slot).filter(|_| !partial && args.len() == params.len()) {
            let function = TypedExpr::LocalGet { slot: function, ty: ty.clone(), span: *at };
            return lower_call(&function, args, result_type, is_tail, partial, span, builder, ctx);
        }
    }
    // Check if this is an intrinsic call.
    if let TypedExpr::LocalGet { slot, .. } = func {
        if let Some(name) = builder.intrinsic_slots.get(slot).cloned() {
            return lower_intrinsic_call(&name, args, result_type, builder, ctx);
        }
        // WAVE D — LONE `flatMap`: `base.<…>.flatMap(f)` with no downstream combinator stage. Unlike
        // map/filter/reduce/for (intrinsics handled above), `flatMap` is a genuine generic with no
        // intrinsic, so its lone call reaches the generic dispatch below and would run the eager
        // stdlib body. Route it through the CPS fusion engine (loop nest pushing into the result)
        // when the callback is inlinable; bail to the eager call (fall through) otherwise.
        if !partial && !is_tail && callee_is_flatmap(func, ctx) {
            if let Some(out) = lower_flatmap_terminal(args, result_type, builder, ctx) {
                return out;
            }
        }
        // Total declared arity of the callee — used to detect a default-fill call (fewer
        // non-partial args than parameters), which routes to a per-arity adapter symbol.
        let total_arity = match func.ty() {
            Type::Function { params, .. } => params.len(),
            _ => args.len(),
        };
        let is_default_fill = !partial && args.len() < total_arity;
        // If the callee is a KNOWN synchronous combinator (stdlib for/map/filter/…), the index
        // of its callback argument: a closure lowered there is consumed synchronously and does
        // not escape, so captured cells stay freeable. None for any other callee (conservative).
        let cb_idx = ctx.safe_combinator_slots.get(slot).copied();
        // Imported function: call the compiled symbol by its mangled name, boxing
        // concrete args passed to AnyVal/union-typed parameters.
        let imported = ctx.import_fn_slots.get(slot).or_else(|| {
            ctx.alias_syms.get(slot).filter(|(_, params)| !partial && args.len() == params.len())
        });
        if let Some((sym, param_tys)) = imported.cloned() {
            if sym == "lin_tagged_sort_cmp" && !partial {
                if let Some(inline) = inline_key_order(args, span, ctx) {
                    return lower_expr(&inline, builder, ctx);
                }
            }
            // STREAM COMBINATOR DISPATCH (std/iter unification Stage 3/4): when a genuine
            // `std/iter` combinator is called with a DEFINITELY-stream receiver (arg0), redirect to
            // the lazy `lin_stream_*` backend instead of running the eager array body. Keyed on the
            // import symbol (`std_iter_<name>`) so a user-defined same-named function is never
            // affected — the mirror of the checker's `streamish_combinator_ret`. The redirect
            // delegates to `lower_intrinsic_call` so the stream-arg RC + result ownership match the
            // proven std/stream wrapper path exactly.
            if let Some(stream_intr) = stream_combinator_intrinsic_name(&sym, args) {
                return lower_intrinsic_call(stream_intr, args, result_type, builder, ctx);
            }
            // FUSED CHAIN→FOLD: `xs.filter(p).map(f).sum()` folds inside the chain's loop instead of
            // building the list only to add it up.
            if let Some(out) = lower_fused_fold(&sym, args, result_type, builder, ctx) {
                return out;
            }
            // PATH-1 in-place packed-array op: a combinator over a PACKED sealed-scalar array
            // receiver is lowered via the matching intrinsic (`lin_for`/`lin_length`) at the
            // receiver's CONCRETE type — skipping the `AnyVal`-param whole-array `sealed_array_to_tagged`
            // materialize and the boxed `std_*` dispatch (cost #2). See
            // `packed_array_combinator_intrinsic_name`.
            if let Some(intr) = packed_array_combinator_intrinsic_name(&sym, args) {
                return lower_intrinsic_call(intr, args, result_type, builder, ctx);
            }
            // SPIKE 6b: redirect a concrete-typed `std/array` length/push to its intrinsic so the
            // receiver is NOT boxed into the `AnyVal` dynamic ABI on entry to the `std_array_*`
            // wrapper (see `array_op_intrinsic_name`). Fail-safe: a union/AnyVal/TypeVar receiver
            // keeps the Named-call path below unchanged. (Disjoint from the packed redirect above:
            // that matches sealed-scalar arrays, this matches Array/FixedArray/Iterator/Str.)
            if let Some(arr_intr) = array_op_intrinsic_name(&sym, args) {
                return lower_intrinsic_call(arr_intr, args, result_type, builder, ctx);
            }
            if sym == "std_object_isEmpty" && !partial && is_counted_container(args) {
                let count = lower_intrinsic_call("lin_length", args, &Type::Int32, builder, ctx);
                let zero = builder.const_temp(Const::Int(0, Type::Int32));
                let dst = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::Binary { dst, op: BinOp::Eq, lhs: count, rhs: zero, operand_ty: Type::Int32, ty: Type::Bool });
                return dst;
            }
            // FUSED `range(a, b).for(f)` across the module boundary: in the IMPORTING module `for`
            // and `range` are calls to the compiled `std_iter_for` / `std_iter_range` symbols, so the
            // intrinsic-level fusion in `lower_for` never sees them. When `std_iter_for`'s receiver is
            // a direct `range(...)` call, redirect to the `lin_for` intrinsic lowering — which then
            // recognises the range receiver (`range_for_bounds`) and emits the fused counted loop,
            // skipping the materialized range array. Only fires for a literal range receiver; every
            // other `.for` receiver (array / iterator / union / stream) keeps the Named-call path with
            // unchanged semantics. (`for` is the only combinator redirected: it discards its result,
            // so the fused loop is observably identical; map/filter/reduce would need their result
            // arrays and are left alone.)
            if sym == "std_iter_for" && range_for_bounds(&args[0], builder, ctx).is_some() {
                return lower_intrinsic_call("lin_for", args, result_type, builder, ctx);
            }
            // ZERO-ARG WHILE INLINE: `while(() => Boolean)` — the condition-only overload that
            // normally delegates to `whileLoop` (TCO). Intercept here so `lower_zero_arg_while`
            // can splice the body directly into a `while_header → while_exit` loop with no closure
            // alloc and no per-iteration indirect call. The guard is: symbol starts with
            // `std_iter_while` and exactly 1 argument (the `() => Boolean` callback, no iterable).
            // Falls through to the Named-call path when the callback is not inlinable.
            if sym.starts_with("std_iter_while") && args.len() == 1 {
                if let Some(out) = lower_zero_arg_while(&args[0], builder, ctx) {
                    return out;
                }
            }
            // ENTRIES INLINE: `obj.entries(f)` over a typed `{ K: V }` map receiver (Type::Map)
            // with an inlinable capturing lambda (monomorphize keeps this call on the generic symbol,
            // ADR-026). Bypasses the stdlib body (a `lin_keys` loop with a per-key lookup + pair build),
            // replacing it with a direct LinMap
            // slot-walk loop driven by `lin_map_raw_len`/`lin_map_raw_key_at`/`lin_map_raw_value_at`.
            // Falls through to the Named-call path when the receiver is not a Type::Map or the
            // callback is not inlinable — the guard is conservative (sound fallback).
            if sym.starts_with("std_object_entries") && args.len() == 2 {
                if let Some(out) = lower_entries_inline(args, builder, ctx) {
                    return out;
                }
            }
            // SHORT-CIRCUIT COMBINATOR REDIRECT: when `some`/`every`/`find` is called with a
            // CONCRETE (non-union) array receiver, redirect to the `lin_some`/`lin_every`/`lin_find`
            // intrinsic so the lowerer sees the ORIGINAL call-site lambda (not a monomorphized
            // function-param binding). This lets `inlinable_capturing_lambda` fire → the loop body
            // is spliced inline with `Index { result_ty: T }` (direct sealed-struct access, no
            // `lin_array_get_tagged` materialization). Without this redirect, the call goes through
            // the compiled `some<T>` stdlib body where `f` is an opaque parameter — the inline
            // check fails and every element gets materialized.
            if let Some(intr) = concrete_array_shortcircuit_intrinsic_name(&sym, args) {
                return lower_intrinsic_call(intr, args, result_type, builder, ctx);
            }
            if let Some(intr) = range_shortcircuit_intrinsic_name(combinator_base_name(&sym), args, builder, ctx) {
                return lower_intrinsic_call(intr, args, result_type, builder, ctx);
            }
            // FUSED MAP→JOIN (R3-B): `xs.map(f).join(sep)` where `f` is an inlinable literal
            // lambda returning String.  Eliminates the intermediate String[] by building the
            // joined result directly into a growable buffer, one element at a time.
            // Falls through to the split Named-call path when the gate doesn't fire.
            if sym.starts_with("std_string_join") && args.len() == 2 {
                if let Some(out) = lower_map_join(args, builder, ctx) {
                    return out;
                }
            }
            let mut lowered_args: Vec<Temp> = args
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let only_reads = ctx.effects.only_reads(func, i);
                    let arg = lower_call_arg_tracked(a, param_tys.get(i), i, cb_idx, only_reads, builder, ctx);
                    arg
                })
                .collect();
            // A `lin-runtime` decl returning a sealed record gets its descriptors (PERFORMANCE.md § Runtime-built records).
            if let Some(rec) = ctx.runtime_record_ret_slots.get(slot) {
                if partial {
                    runtime_ffi::reject_indirect_use(&sym, "partially applied", span);
                }
                runtime_ffi::push_desc_args(rec, &mut lowered_args, builder);
            }
            // A default-fill call targets the import's `{sym}$default{k}` adapter, which fills
            // the remaining defaults and tail-calls the real export.
            let callee_sym = if is_default_fill {
                format!("{}$default{}", sym, args.len())
            } else {
                sym
            };
            let dst = builder.alloc_temp(result_type.clone());
            builder.emit(Instruction::Call {
                dst,
                callee: CallTarget::Named(callee_sym),
                args: lowered_args,
                ret_ty: result_type.clone(),
            });
            return dst;
        }
        // Check global function slots.
        if let Some(&fid) = ctx.global_fn_slots.get(slot) {
            // SHORT-CIRCUIT: when the callee is a monomorphized spec of `some`/`every`/`find`
            // (tagged in `combinator_spec_slots` during module pre-scan) AND the receiver is a
            // CONCRETE array/iterator, redirect to the `lin_some`/`lin_every`/`lin_find` intrinsic
            // before lowering any arguments. This lets `lower_some/every/find` see the ORIGINAL
            // call-site arguments (concrete array + inline lambda) rather than the compiled
            // `some$T` body's opaque-param view — `inlinable_capturing_lambda` can fire on the
            // inline lambda, emitting an unboxed loop with `Index { result_ty: T }` (direct
            // sealed-struct access, no per-element `lin_array_get_tagged` materialization).
            if let Some(&spec_name) = ctx.combinator_spec_slots.get(slot) {
                if let Some(intr) = concrete_array_shortcircuit_intrinsic_name_for_spec(spec_name, args)
                    .or_else(|| range_shortcircuit_intrinsic_name(Some(spec_name), args, builder, ctx))
                {
                    return lower_intrinsic_call(intr, args, result_type, builder, ctx);
                }
                if !partial {
                    if let Some(out) = crate::lower::arg_by::lower_arg_by(spec_name, args, result_type, builder, ctx) {
                        return out;
                    }
                }
                if let Some(out) = lower_list_join(spec_name, args, result_type, partial, builder, ctx) {
                    return out;
                }
                if spec_name == "indexOf" && !partial {
                    if let Some(out) = lower_index_of(args, fid, builder, ctx) {
                        return out;
                    }
                }
            }
            // Box concrete args to AnyVal/union params, matching the callee's compiled signature
            // (see imported-function path). A Function-typed argument is only borrowed.
            let mut param_tys: Vec<Type> = match func.ty() {
                Type::Function { params, .. } => params,
                _ => vec![],
            };
            // A forward / recursive reference's signature may still name a `Named` alias where the
            // callee body was lowered with the resolved type: convert args against the DECLARED param
            // type, whatever the alias names, so `coerce_arg_to_param` never takes an unresolved alias for
            // a union and boxes the argument (#163, #919). A recursive record's `Tree[]` param, still
            // `Array(Named)` in a self-reference, is a packed array in the body: an `Array(Named)` field
            // read passed to it is converted (#710).
            if let Some(declared) = ctx.global_fn_params.get(slot) {
                for (p, d) in param_tys.iter_mut().zip(declared.iter()) {
                    let named_record_array = matches!(p, Type::Array(e) if matches!(e.as_ref(), Type::Named(_)));
                    if (matches!(p, Type::Named(_)) && !matches!(d, Type::Named(_)))
                        || (named_record_array && is_sealed_scalar_array(d))
                    {
                        *p = d.clone();
                    }
                }
            }
            let lowered_args: Vec<Temp> = args
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let only_reads = ctx.effects.only_reads(func, i);
                    let arg = lower_call_arg_tracked(a, param_tys.get(i), i, cb_idx, only_reads, builder, ctx);
                    // A parameter the callee itself types by a recursive record's name (a generic
                    // specialization) takes a box; a written-out record enters one that shares it.
                    if let Some(named) = ctx.global_fn_params.get(slot).and_then(|d| d.get(i)) {
                        if crate::lower::conv::boxes_into_name(&a.ty(), named) {
                            let boxed = builder.alloc_temp(named.clone());
                            builder.emit(Instruction::Coerce { dst: boxed, src: arg, from_ty: a.ty(), to_ty: named.clone() });
                            return boxed;
                        }
                    }
                    // D3b: cross-module monomorphized spec (e.g. push$Obj_type_String) receiving a
                    // wider unsealed boxed-object arg — project into a fresh narrower copy so the
                    // extra fields are not visible inside the callee or through the stored element.
                    // Guarded by spec_origin_slots so local anon-param functions (D3a sharing)
                    // are unaffected.
                    if ctx.spec_origin_slots.contains(slot) {
                        if let Some(param_ty) = param_tys.get(i) {
                            if anon_object_slot_repr_differs(&a.ty(), param_ty) {
                                let proj = builder.alloc_temp(param_ty.clone());
                                builder.emit(Instruction::Coerce {
                                    dst: proj,
                                    src: arg,
                                    from_ty: a.ty(),
                                    to_ty: param_ty.clone(),
                                });
                                return proj;
                            }
                        }
                    }
                    arg
                })
                .collect();
            // A default-fill call dispatches to the pre-registered adapter for this arity
            // (Direct call). The adapter fills the remaining defaults and tail-calls the real
            // function. Partial application (`f(x,)`) keeps the real fid and is handled by
            // codegen's partial-application path.
            let callee_fid = if is_default_fill {
                ctx.default_adapters.get(&(fid, args.len())).copied().unwrap_or(fid)
            } else {
                fid
            };
            // A default-fill call routes to the adapter, which has a different (smaller) arity
            // than the current function — so it can never use the self-recursive TailCall fast
            // path (which jumps to the current function's entry expecting all parameters). `is_tail`
            // is decided by the callee's name, which an overload or another specialisation of a
            // generic shares, so the jump also needs the callee to be this function.
            if is_tail && !builder.in_inlined_body() && !is_default_fill && callee_fid == builder.id {
                // A tail call has no "after" block in which to free arg-box shells; the box is
                // consumed by the jump and BECOMES the next iteration's param-slot value. `rc_insert`
                // owns the RC on both sides of the back-edge (`box_shell` for a caller-owned shell).
                let fresh = Vec::new();
                free_cells_before_tail_call(builder);
                builder.terminate(Terminator::TailCall { args: lowered_args.clone(), fresh });
                // Dead block to keep IR valid.
                let post = builder.alloc_block("tco_post");
                builder.diverged_blocks.insert(post);
                builder.switch_to(post);
                return builder.alloc_temp(result_type.clone());
            }
            let dst = builder.alloc_temp(result_type.clone());
            builder.emit(Instruction::Call {
                dst,
                callee: CallTarget::Direct(callee_fid),
                args: lowered_args,
                ret_ty: result_type.clone(),
            });
            return dst;
        }
    }

    if let TypedExpr::LocalGet { slot, .. } = func {
        if !partial && !builder.slots.contains_key(slot) {
            if let Some(value) = super::splice::call(*slot, args, result_type, builder, ctx) {
                return value;
            }
        }
    }

    // A call of another member of the mutually recursive group this function belongs to: the members
    // share an env layout, so the call is direct and passes this function's own env on.
    if let TypedExpr::LocalGet { slot, .. } = func {
        if !partial && !builder.slots.contains_key(slot) {
            if let Some(sc) = builder.group_calls.get(slot).cloned() {
                if args.len() == sc.params.len() {
                    return lower_self_call(&sc, args, result_type, builder, ctx);
                }
            }
        }
    }

    // A call of a capture-free local function `val` by name, from this function or a function nested in it, is a
    // direct call: no closure value, boxed wrapper or per-argument boxing.
    if let TypedExpr::LocalGet { slot, .. } = func {
        if !partial {
            if let Some(sc) = builder.local_direct_fns.get(slot).cloned() {
                let own = builder.self_call.as_ref().is_some_and(|own| own.slot == *slot);
                if !own && args.len() == sc.params.len() {
                    return lower_self_call(&sc, args, result_type, builder, ctx);
                }
            }
        }
    }

    // A local function `val` calling itself outside tail position: it is not in its own env, so call
    // it directly (#736). A self TAIL call is the TCO jump below.
    if let TypedExpr::LocalGet { slot, .. } = func {
        if let Some(sc) = builder.self_call.clone() {
            if sc.slot == *slot && !partial && !builder.slots.contains_key(slot) {
                if (!is_tail || builder.in_inlined_body()) && args.len() == sc.params.len() {
                    return lower_self_call(&sc, args, result_type, builder, ctx);
                }
                if let Some(&adapter) = ctx.default_adapters.get(&(sc.fid, args.len())) {
                    let mut call = sc.clone();
                    call.fid = adapter;
                    call.params.truncate(args.len());
                    return lower_self_call(&call, args, result_type, builder, ctx);
                }
            }
        }
    }
    lower_value_call(func, args, result_type, is_tail, builder, ctx)
}

/// A call of a function value.
fn lower_value_call(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    is_tail: bool,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    // As above: only a function's call of itself is a jump.
    let own = matches!(func, TypedExpr::LocalGet { slot, .. }
        if builder.self_call.as_ref().is_some_and(|sc| sc.slot == *slot) && !builder.slots.contains_key(slot));
    // A jump has no callee to evaluate. A call in the tail of a lambda spliced into this function is
    // not in this function's tail.
    let jumps = is_tail && own && !builder.in_inlined_body();
    let fn_temp = (!jumps).then(|| lower_expr(func, builder, ctx));
    // Box concrete args to AnyVal/union params (a Function-typed argument is only borrowed), matching the
    // closure's declared parameter types — exactly as the named/imported call paths above.
    // Without this, e.g. an Array passed to an `AnyVal` closure param reaches the callee as a
    // raw `LinArray*` instead of a boxed `TaggedVal*`, so the callee reads the tag/payload
    // from garbage and mutations through it are lost (silent data corruption).
    let param_tys: Vec<Type> = match func.ty() {
        Type::Function { params, .. } => params,
        _ => vec![],
    };
    let lowered_args: Vec<Temp> = args
        .iter()
        .enumerate()
        .map(|(i, a)| {
            // Indirect call through a closure value: the callee is not a known synchronous
            // combinator, so cb_idx is None (no safe captured-cell context — conservative).
            let only_reads = ctx.effects.only_reads(func, i);
            let arg = lower_call_arg_tracked(a, param_tys.get(i), i, None, only_reads, builder, ctx);
            // A record someone else holds, converted for the call: a write to the copy is lost.
            if let Some(param_ty) = param_tys.get(i).and_then(crate::anon_safety::param_copy_target) {
                let param_ty = &param_ty;
                let mut held = a;
                while let TypedExpr::Coerce { expr, .. } = held {
                    held = expr;
                }
                if matches!(held, TypedExpr::LocalGet { .. } | TypedExpr::Index { .. } | TypedExpr::FieldGet { .. })
                    && crate::anon_safety::conversion_copies(&crate::anon_safety::non_null(&held.ty()), param_ty)
                {
                    if let Some(source) = builder.coerce_source(arg) {
                        mark_call_copy(vec![arg, source], param_ty, builder);
                    }
                }
            }
            // D3b: indirect (stored-closure) call with a WIDER unsealed object arg — project into
            // a fresh narrower copy so extra fields are not visible inside the callee and the
            // caller's mutation can't affect the closure's copy after the call.
            if let Some(param_ty) = param_tys.get(i) {
                if anon_object_slot_repr_differs(&a.ty(), param_ty) {
                    let proj = builder.alloc_temp(param_ty.clone());
                    builder.emit(Instruction::Coerce {
                        dst: proj,
                        src: arg,
                        from_ty: a.ty(),
                        to_ty: param_ty.clone(),
                    });
                    return proj;
                }
            }
            // #218: every closure value is a boxed-ABI wrapper (`__cls_wrapb_*`) that reads each
            // arg as a `TaggedVal*` and projects a sum param out of it. A raw `*SumNode` (or
            // nullable one) arg must therefore be boxed here, like the named-call boundary does.
            let aty = builder.temp_types.get(&arg).cloned();
            if let Some(aty) = aty {
                // #267: a RAW nullable record arg (`Tree | Null` param/local/call result, or a plain
                // record just coerced into the nullable slot) is the same hazard: the wrapper reads a
                // `TaggedVal*`, so the raw `*sealed` pointer was misread (null-deref abort for a
                // non-null arg). Box it (null -> TAG_NULL, else TAG_RECORD over a retained struct).
                // A value that is ALREADY a boxed `R | Null` (a union-index result) is passed through.
                let raw_nr_arg = is_nullable_sealed_record(&aty)
                    && (!is_nullable_sealed_record(&a.ty()) || is_raw_nullable_ptr_expr(a));
                if !is_tail && (crate::repr::sum_type_eligible(&aty) || is_nullable_sum(&aty) || raw_nr_arg) {
                    let json_ty = Type::TypeVar(u32::MAX);
                    let boxed = builder.alloc_temp(json_ty.clone());
                    builder.emit(Instruction::Coerce {
                        dst: boxed,
                        src: arg,
                        from_ty: aty,
                        to_ty: json_ty.clone(),
                    });
                    return boxed;
                }
            }
            arg
        })
        .collect();

    if jumps {
        // `rc_insert` releases the per-iteration temps on the live block before the jump; an
        // owned arg's +1 moves into the param slot.
        let fresh = Vec::new();
        free_cells_before_tail_call(builder);
        builder.terminate(Terminator::TailCall { args: lowered_args.clone(), fresh });
        let post = builder.alloc_block("tco_post");
        builder.diverged_blocks.insert(post);
        builder.switch_to(post);
        return builder.alloc_temp(result_type.clone());
    }

    emit_closure_call(fn_temp.expect("a call that is not a jump"), lowered_args, result_type, builder)
}

pub(crate) fn lower_intrinsic_call(
    name: &str,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    // Control-flow / iteration intrinsics are lowered to explicit LinIR basic blocks
    // (Option B) rather than opaque runtime calls, so liveness/rc_elide can see through
    // them. Each is handled by a dedicated lowering routine.
    if let Some(out) = version_over_packed_source(name, args, result_type, builder, ctx) {
        return out;
    }
    if let Some(out) = version_over_record_source(name, args, result_type, builder, ctx) {
        return out;
    }
    if let Some(out) = version_over_string_reads(name, args, result_type, builder, ctx) {
        return out;
    }
    match name {
        "lin_range" => return lower_range(args, builder, ctx),
        "lin_for" => return lower_for(args, builder, ctx),
        "lin_while" => return lower_while(args, builder, ctx),
        "lin_iter" => return lower_iter(args, result_type, builder, ctx),
        "lin_map" => return lower_map(args, result_type, builder, ctx),
        "lin_filter" => return lower_filter(args, result_type, builder, ctx),
        "lin_reduce" => return lower_reduce(args, result_type, builder, ctx),
        "lin_sort" => return lower_sort(args, result_type, builder, ctx),
        "lin_some" => return lower_some(args, builder, ctx),
        "lin_every" => return lower_every(args, builder, ctx),
        "lin_find" => return lower_find(args, result_type, builder, ctx),
        "lin_map_entry_key" => return lower_map_entry(true, args, result_type, builder, ctx),
        "lin_map_entry_value" => return lower_map_entry(false, args, result_type, builder, ctx),
        "lin_shallow_clone" => {
            if let Some(spread) = args.first().and_then(spread_copy) {
                return lower_expr(&spread, builder, ctx);
            }
        }
        _ => {}
    }

    let intrinsic = match name {
        "lin_print" => Intrinsic::Print,
        "lin_array_is_packed" => {
            let kind = match args[0].ty() {
                Type::Array(elem) => FlatElemKind::from_type(&elem),
                _ => None,
            };
            Intrinsic::FlatArrayIsPacked(kind.expect("only asked of a number list"))
        }
        "lin_array_is_records" => Intrinsic::ArrayIsRecords,
        "lin_array_holds_record_pointers" => Intrinsic::ArrayHoldsRecordPointers,
        "lin_list_copy" => Intrinsic::ListCopy,
        "lin_list_windows" => Intrinsic::ListWindows,
        "lin_list_reversed" => Intrinsic::ListReversed,
        "lin_to_string" => Intrinsic::ToString,
        "lin_length" => Intrinsic::Length,
        "lin_push" => Intrinsic::Push,
        "lin_object_set" => Intrinsic::ObjectSetDyn,
        "lin_array_set" => Intrinsic::ArraySetDyn,
        "lin_list_remove_at" => Intrinsic::ListRemoveAt,
        "lin_list_insert_index" => Intrinsic::ListInsertIndex,
        "lin_list_move_last" => Intrinsic::ListMoveLast,
        "lin_keys" => Intrinsic::Keys,
        "lin_value_key" => Intrinsic::ValueKey,
        "lin_to_json" => Intrinsic::ToJson,
        "lin_array_allocate" => Intrinsic::ArrayAllocate,
        "lin_array_allocate_filled" => Intrinsic::ArrayAllocateFilled,
        "concat" => Intrinsic::Concat,
        "lin_async" => Intrinsic::Async,
        // pool.poolAsync(f) → lin_pool_async(pool, f): same intrinsic as async, but the 2-arg
        // form routes to the bounded thread pool (codegen's Async branch detects the pool arg).
        "lin_pool_async" => Intrinsic::Async,
        "lin_await" => Intrinsic::Await,
        "lin_exit" => Intrinsic::Exit,
        "lin_parallel" => Intrinsic::Parallel,
        "lin_race" => Intrinsic::Race,
        "lin_timeout" => Intrinsic::Timeout,
        "lin_retry" => Intrinsic::Retry,
        "lin_thread_pool" => Intrinsic::ThreadPool,
        "lin_deep_clone" => Intrinsic::DeepClone,
        "lin_shallow_clone" => Intrinsic::ShallowClone,
        "lin_shared" => Intrinsic::SharedNew,
        "lin_shared_get" => Intrinsic::SharedGet,
        "lin_shared_set" => Intrinsic::SharedSet,
        "lin_shared_with_lock" => Intrinsic::SharedWithLock,
        "lin_freeze" => Intrinsic::Freeze,
        "lin_worker" => Intrinsic::Worker,
        "lin_serve" => Intrinsic::Serve,
        "lin_request" => Intrinsic::Request,
        "lin_message" => Intrinsic::Message,
        "lin_close" => Intrinsic::Close,
        "lin_fs_open" => Intrinsic::StreamOpen,
        "lin_stream_read" => Intrinsic::StreamRead,
        "lin_stream_close" => Intrinsic::StreamClose,
        "lin_stream_map" => Intrinsic::StreamMap,
        "lin_stream_filter" => Intrinsic::StreamFilter,
        "lin_stream_take" => Intrinsic::StreamTake,
        "lin_stream_drop" => Intrinsic::StreamDrop,
        "lin_stream_take_while" => Intrinsic::StreamTakeWhile,
        "lin_stream_drop_while" => Intrinsic::StreamDropWhile,
        "lin_stream_flat_map" => Intrinsic::StreamFlatMap,
        "lin_stream_flatten" => Intrinsic::StreamFlatten,
        "lin_stream_concat" => Intrinsic::StreamConcat,
        "lin_stream_sliding" => Intrinsic::StreamSliding,
        "lin_stream_pairwise" => Intrinsic::StreamPairwise,
        "lin_stream_intersperse" => Intrinsic::StreamIntersperse,
        "lin_stream_dedup" => Intrinsic::StreamDedup,
        "lin_stream_zip_with" => Intrinsic::StreamZipWith,
        "lin_stream_count" => Intrinsic::StreamCount,
        "lin_stream_repeat" => Intrinsic::StreamRepeat,
        "lin_stream_cycle" => Intrinsic::StreamCycle,
        "lin_stream_gunzip" => Intrinsic::StreamGunzip,
        "lin_stream_gzip" => Intrinsic::StreamGzip,
        "lin_stream_inflate" => Intrinsic::StreamInflate,
        "lin_stream_deflate" => Intrinsic::StreamDeflate,
        "lin_stream_untar" => Intrinsic::StreamUntar,
        "lin_stream_manifest" => Intrinsic::StreamManifest,
        "lin_stream_files" => Intrinsic::StreamFiles,
        "lin_stream_tar_entries" => Intrinsic::StreamTarEntries,
        "lin_tar_header" => Intrinsic::TarHeader,
        "lin_tar_body" => Intrinsic::TarBody,
        "lin_stream_reduce" => Intrinsic::StreamReduce,
        "lin_stream_find" => Intrinsic::StreamFind,
        "lin_stream_some" => Intrinsic::StreamSome,
        "lin_stream_every" => Intrinsic::StreamEvery,
        "lin_stream_while" => Intrinsic::StreamWhile,
        "lin_stream_lines" => Intrinsic::StreamLines,
        "lin_stream_chunks" => Intrinsic::StreamChunks,
        "lin_stream_write" => Intrinsic::StreamWrite,
        "lin_stream_write_lines" => Intrinsic::StreamWriteLines,
        "lin_stream_drain" => Intrinsic::StreamDrain,
        "lin_stream_collect" => Intrinsic::StreamCollect,
        "lin_stream_read_text" => Intrinsic::StreamReadText,
        "lin_net_tcp_stream" => Intrinsic::StreamTcp,
        "lin_process_stdout_stream" => Intrinsic::StreamStdout,
        "lin_io_stdin_stream" => Intrinsic::StreamStdin,
        "lin_stream_promise" => Intrinsic::StreamPromise,
        _ => {
            // Unknown intrinsic: lower as indirect call fallback.
            let lowered_args: Vec<Temp> = args.iter().map(|a| lower_expr(a, builder, ctx)).collect();
            let dst = builder.alloc_temp(result_type.clone());
            builder.emit(Instruction::Call {
                dst,
                callee: CallTarget::Named(name.to_string()),
                args: lowered_args,
                ret_ty: result_type.clone(),
            });
            return dst;
        }
    };
    let mut lowered_args: Vec<Temp> = args.iter().map(|a| lower_expr(a, builder, ctx)).collect();

    // PERFORMANCE.md § Nullable sums: a `S | Null` element stored into a container (push / set / object_set) is a raw
    // nullable `*SumNode`; containers hold boxed values, so box it first — a fresh +1 materialized
    // map (or the null box) INDEPENDENT of the source, which keeps its own registration. The
    // retaining stores (`Push` / `ObjectSetDyn`) take their own inner reference, so the box is fully
    // released at scope exit; the moving `ArraySetDyn` consumes the inner, so only its shell is freed.
    if matches!(intrinsic, Intrinsic::Push | Intrinsic::ArraySetDyn | Intrinsic::ObjectSetDyn) {
        if let (Some(elem_expr), Some(last)) = (args.last(), lowered_args.last_mut()) {
            let ety = elem_expr.ty();
            if is_nullable_sum(&ety) {
                let json_ty = Type::TypeVar(u32::MAX);
                let boxed = builder.alloc_temp(json_ty.clone());
                builder.emit(Instruction::Coerce { dst: boxed, src: *last, from_ty: ety, to_ty: json_ty.clone() });
                *last = boxed;
            }
        }
    }

    // The stream runtime holds the accumulator as a tagged value, and a sum type is not stored as one.
    if matches!(intrinsic, Intrinsic::StreamReduce) {
        if let (Some(init), Some(lowered)) = (args.get(1), lowered_args.get_mut(1)) {
            let init_ty = init.ty();
            if matches!(init_ty, Type::Union(_)) {
                let json_ty = Type::TypeVar(u32::MAX);
                let boxed = builder.alloc_temp(json_ty.clone());
                builder.emit(Instruction::Coerce { dst: boxed, src: *lowered, from_ty: init_ty, to_ty: json_ty });
                *lowered = boxed;
            }
        }
    }

    // `push(arr, elem)` / `set(arr, idx, elem)` / `object_set(obj, key, val)` all transfer a
    // reference to their LAST argument into the container. For push/set, codegen stores the
    // pointer / copies the boxed value without retaining; for object_set, codegen boxes the
    // value, calls lin_object_set (which retains the inner), then releases the box (undoing
    // that retain) — net effect is also a transfer. So the standard container-insert ownership
    // rule applies to the element in every case.
    let dst = builder.alloc_temp(result_type.clone());
    builder.emit(Instruction::CallIntrinsic {
        dst,
        intrinsic,
        args: lowered_args,
        ret_ty: result_type.clone(),
    });
    match name {
        "lin_await" | "lin_parallel" if args.first().is_some_and(|a| promises_a_union(&a.ty())) => {
            convert_awaited(dst, result_type, builder)
        }
        _ => dst,
    }
}

/// Whether `ty` is a promise of a union, or a list or union holding one.
fn promises_a_union(ty: &Type) -> bool {
    match ty {
        Type::Promise(value) => matches!(**value, Type::Union(_)),
        Type::Array(item) => promises_a_union(item),
        Type::Union(members) => members.iter().any(promises_a_union),
        _ => false,
    }
}

/// A promise of one number type may be awaited as a promise of a union that lacks it, so what a
/// thread hands back is converted here, where its type is wanted.
fn convert_awaited(value: Temp, wanted: &Type, builder: &mut FuncBuilder) -> Temp {
    let numbers = Type::Union(vec![
        Type::Int8, Type::Int16, Type::Int32, Type::Int64, Type::UInt8, Type::UInt16, Type::UInt32,
        Type::UInt64, Type::Float32, Type::Float64,
    ]);
    let intrinsic = match wanted {
        Type::Array(item) => Some(lin_check::compat::list_retags(&numbers, item)).filter(|r| *r != 0).map(Intrinsic::RetagList),
        _ => Some(lin_check::compat::number_retags(&numbers, wanted)).filter(|r| *r != 0).map(Intrinsic::Retag),
    };
    let Some(intrinsic) = intrinsic else { return value };
    let dst = builder.alloc_temp(wanted.clone());
    builder.emit(Instruction::CallIntrinsic { dst, intrinsic, args: vec![value], ret_ty: wanted.clone() });
    dst
}

// -------------------------------------------------------------------------
// Control-flow / iteration lowering (Option B: explicit IR blocks)
// -------------------------------------------------------------------------

/// The element type produced by iterating a value of `iterable_ty`.
pub(crate) fn iter_elem_type(iterable_ty: &Type) -> Type {
    match iterable_ty {
        Type::Array(t) | Type::Iterator(t) => (**t).clone(),
        Type::FixedArray(ts) => ts.first().cloned().unwrap_or(Type::Null),
        // Union of iterable types (e.g. T[] | Iterator<T> | Stream<T> from a generic combinator
        // signature): if ALL arms agree on the same concrete element type, use that type. This
        // lets sealed-record array elements skip materialization in for/map/filter/some/every/find
        // even when the iterable is typed as a union (e.g. inside a monomorphized stdlib wrapper).
        Type::Union(arms) => {
            let mut agreed: Option<Type> = None;
            for arm in arms {
                let arm_elem = match arm {
                    Type::Array(t) | Type::Iterator(t) | Type::Stream(t) => Some((**t).clone()),
                    _ => None,
                };
                match (arm_elem, &agreed) {
                    // KEEP: a non-iterable arm (e.g. Null in T[]|Null) means element type is unknowable.
                    (None, _) => return Type::TypeVar(u32::MAX), // non-iterable arm → can't agree
                    (Some(e), None) => agreed = Some(e),
                    (Some(e), Some(prev)) if e == *prev => {} // arms agree
                    // KEEP: union arms have different element types → dynamic dispatch needed at runtime.
                    _ => return Type::TypeVar(u32::MAX), // arms disagree
                }
            }
            // KEEP: empty union (degenerate) → no element type to agree on; AnyVal is safe fallback.
            agreed.unwrap_or(Type::TypeVar(u32::MAX))
        }
        // KEEP: AnyVal/String/Object/Map iterables yield dynamically-typed boxed elements at runtime.
        _ => Type::TypeVar(u32::MAX),
    }
}

/// If `name` is a KNOWN synchronous, non-retaining higher-order combinator, return the
/// argument index of its callback parameter. These stdlib functions (and the matching `lin_*`
/// intrinsics) invoke the callback synchronously during the call and never retain, store, or
/// return it — so a closure passed as that argument does NOT escape, and heap cells it captures
/// are safe to free at the creating function's scope exit. CONSERVATIVE: only these exact names
/// are trusted; every other callee leaves the captured cell escaping (leaking, but sound).
/// `reduce` takes (arr, init, f) — its callback is arg index 2; the rest take (arr, f) — index 1.
/// STREAM COMBINATOR DISPATCH (std/iter unification Stage 3/4). Given an imported function's
/// mangled symbol and the call's args, return the `lin_stream_*` intrinsic NAME to redirect to
/// when the callee is a genuine `std/iter` combinator AND its receiver (arg0) is DEFINITELY a
/// Stream. Returns None otherwise (the call proceeds as a normal Named import call / eager body).
///
/// Keyed on the `std_iter_` symbol prefix so only the real std/iter exports are redirected — a
/// user-defined `map`/`for`/… is mangled under a different module key and never matches. This is
/// the IR-side mirror of the checker's `streamish_combinator_ret` (which re-typed the result):
/// here we re-route the runtime dispatch to the lazy backend so the typed-stream result is backed
/// by an actual lazy pipeline. The eager pure-Lin / `lin_map` bodies are bypassed entirely for a
/// stream receiver.
pub(crate) fn stream_combinator_intrinsic_name(sym: &str, args: &[TypedExpr]) -> Option<&'static str> {
    // An overloaded export (`while`) carries its overload suffix after `$`.
    let export = sym.strip_prefix("std_iter_")?.split('$').next()?;
    // The receiver must be DEFINITELY a stream — not a mixed `Array | Iterator | Stream` union
    // (which would mean the eager array body must still run). A bare `Stream(_)` is the only shape
    // that reaches a concrete call site here (the checker resolves the receiver before lowering).
    // (`concat` is lazy when either of its two sources is a stream)
    let sources = if export == "concat" { 2 } else { 1 };
    if !args.iter().take(sources).any(|a| matches!(a.ty(), Type::Stream(_))) {
        return None;
    }
    lin_common::inline_lowered::std_iter_stream_intrinsic(export)
}

/// PATH-1 in-place packed-array op dispatch (mechanism (a), representation-dispatched lowering).
///
/// When a `std/iter` or `std/array` combinator is called with a PACKED sealed-scalar array receiver
/// (`arg0` is `is_sealed_scalar_array`), the receiver would otherwise be coerced to the `AnyVal`
/// parameter — materializing the WHOLE packed buffer into a boxed `Object[]` via
/// `lin_sealed_array_to_tagged` (cost #2, the dominant cost) — and then dispatched through the
/// compiled `std_*` symbol that reads each element through the dynamic ABI. Redirecting to the
/// matching INTRINSIC lowering (`lin_for`/`lin_length`/...) makes the op see the receiver at its
/// CONCRETE `Pt[]` type, so `lower_for` etc. emit an in-place index loop over the `0xFE` buffer and
/// `length` loads the u64 size at offset 8 — no whole-array materialize, no `std_*` boxed call.
///
/// Keyed on the exact import symbol so a user function with the same name is never affected (mirrors
/// `stream_combinator_intrinsic_name`). Only the ops whose intrinsic lowering ALREADY handles a
/// packed/concrete `Array(elem)` receiver in place are redirected. `map`/`filter`/`reduce` already
/// reach their inline `lower_*` path (they are generic `<T>`, not `AnyVal`), so they are left alone —
/// the redirect targets the `AnyVal`-typed ops (`for`, `length`) that force the whole-array box.
pub(crate) fn packed_array_combinator_intrinsic_name(sym: &str, args: &[TypedExpr]) -> Option<&'static str> {
    // The receiver must be a PACKED sealed-scalar array; only then is the redirect a win (and sound:
    // the intrinsic lowering reads the packed buffer directly via the same `is_sealed_scalar_array`
    // gate the codegen `Index`/`Length` paths honour).
    if !args.first().map(|a| is_sealed_scalar_array(&a.ty())).unwrap_or(false) {
        return None;
    }
    match sym {
        "std_iter_for" => Some("lin_for"),
        "std_array_length" | "std_iter_length" => Some("lin_length"),
        _ => None,
    }
}

/// `lin_tagged_sort_cmp(a, b)` on two integers, Booleans or Strings, compared in place: for these
/// kinds `sortBy`'s key order is the operators' order (with `false` before `true`), so neither key
/// needs boxing. Floats (NaN sorts last) and keys of unknown kind go to the runtime.
fn inline_key_order(args: &[TypedExpr], span: lin_common::Span, ctx: &mut LowerCtx) -> Option<TypedExpr> {
    let unboxed = |e: &TypedExpr| match e {
        TypedExpr::Coerce { expr, to, .. } if to.is_any_val() => (**expr).clone(),
        other => other.clone(),
    };
    let [a, b] = args else { return None };
    let (a, b) = (unboxed(a), unboxed(b));
    let ty = a.ty();
    let comparable = ty.is_integer() || matches!(ty, Type::Bool | Type::Str | Type::StrLit(_));
    if !comparable || b.ty() != ty {
        return None;
    }
    let slots = [ctx.fresh_slot(), ctx.fresh_slot()];
    let key = |k: usize| Box::new(TypedExpr::LocalGet { slot: slots[k], ty: ty.clone(), span });
    let test = |left: usize, op: lin_parse::ast::BinOp, right: usize| {
        Box::new(TypedExpr::BinaryOp { left: key(left), op, right: key(right), result_type: Type::Bool, span })
    };
    let int = |n: i64| Box::new(TypedExpr::IntLit(n, Type::Int32, span));
    let pick = |cond, then_br, else_br| {
        Box::new(TypedExpr::If { cond, then_br, else_br, result_type: Type::Int32, span })
    };
    let order = if ty == Type::Bool {
        use lin_parse::ast::BinOp::Eq;
        pick(test(0, Eq, 1), int(0), pick(key(0), int(1), int(-1)))
    } else {
        use lin_parse::ast::BinOp::{Gt, Lt};
        pick(test(0, Lt, 1), int(-1), pick(test(0, Gt, 1), int(1), int(0)))
    };
    let stmts = [a, b]
        .into_iter()
        .zip(slots)
        .map(|(value, slot)| TypedStmt::Val { slot, name: None, ty: ty.clone(), value, annotated: false, span })
        .collect();
    Some(TypedExpr::Block { stmts, expr: order, ty: Type::Int32, span })
}

/// SHORT-CIRCUIT COMBINATOR REDIRECT (import-slot path): redirect `std_iter_some/every/find` to
/// their IR intrinsics when the receiver is a CONCRETE sealed-record array or iterator.
/// This path fires when calling an imported (non-generic) stdlib export directly — rare in practice
/// since `some/every/find` are generic and go through monomorphization. Kept for completeness.
///
/// Gate: receiver must be `Array(T)` or `Iterator(T)` with a SEALED RECORD element type.
/// Other receivers are left on the Named-call path unchanged (no regression).
pub(crate) fn concrete_array_shortcircuit_intrinsic_name(sym: &str, args: &[TypedExpr]) -> Option<&'static str> {
    let recv_ty = args.first().map(|a| a.ty())?;
    let elem_ty = match &recv_ty {
        Type::Array(t) | Type::Iterator(t) => t.as_ref(),
        _ => return None,
    };
    if !is_sealed_scalar_repr(elem_ty) {
        return None;
    }
    match sym {
        "std_iter_for" => Some("lin_for"),
        "std_iter_some" => Some("lin_some"),
        "std_iter_every" => Some("lin_every"),
        "std_iter_find" => Some("lin_find"),
        _ => None,
    }
}

/// SHORT-CIRCUIT COMBINATOR REDIRECT (global-fn-slot / monomorphized-spec path): redirect a
/// monomorphized `some$T`/`every$T`/`find$T` call to the matching `lin_some/every/find` intrinsic
/// so the ORIGINAL call-site lambda is passed directly to the intrinsic lowerer, bypassing the
/// compiled spec body where the lambda appears as an opaque function parameter.
///
/// The `spec_name` is the base combinator name ("some"/"every"/"find") from `combinator_spec_slots`.
///
/// Gate: receiver arg must be a concrete Array/Iterator whose element type is a SEALED RECORD
/// (`is_sealed_scalar_repr`). This is the only case where the inline direct-struct-access path
/// (`Index { result_ty: T }`) actually fires — bypassing `lin_array_get_tagged` materialization.
/// Scalar arrays, function arrays (`FilterCriteria[]`), union-element arrays, and TypeVar elements
/// all fall through to the compiled spec body unchanged (no regression).
pub(crate) fn concrete_array_shortcircuit_intrinsic_name_for_spec(
    spec_name: &str,
    args: &[TypedExpr],
) -> Option<&'static str> {
    let recv_ty = args.first().map(|a| a.ty())?;
    let elem_ty = match &recv_ty {
        Type::Array(t) | Type::Iterator(t) => t.as_ref(),
        _ => return None,
    };
    // Only redirect when the element type is a sealed record (packed struct). This is the case
    // where `lower_some/every/find`'s inline path uses `Index { result_ty: elem_ty }` directly,
    // avoiding the `lin_array_get_tagged` materialization. Any other element type (TypeVar, union,
    // Function, Named that resolves to a function, scalar) must stay on the compiled-spec path.
    if !is_sealed_scalar_repr(elem_ty) {
        return None;
    }
    match spec_name {
        "some" => Some("lin_some"),
        "every" => Some("lin_every"),
        "find" => Some("lin_find"),
        _ => None,
    }
}

/// `range(a, b).some/every/find(f)`: lowered inline so the range is counted, not materialised.
fn range_shortcircuit_intrinsic_name(
    name: Option<&str>,
    args: &[TypedExpr],
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> Option<&'static str> {
    let intrinsic = match name? {
        "some" => "lin_some",
        "every" => "lin_every",
        "find" => "lin_find",
        _ => return None,
    };
    let (_, _, step) = range_for_bounds(args.first()?, builder, ctx)?;
    step.is_none().then_some(intrinsic)
}

/// SPIKE (6b monomorphic/specialized dispatch): redirect a concrete-typed `std/array` op
/// (`length`, `push`) to its intrinsic lowering so the receiver is NOT boxed into the `AnyVal`
/// dynamic ABI on entry to the compiled `std_array_*` wrapper. The intrinsic codegen dispatches
/// on the receiver's STATIC type (`Array`→`lin_array_length`/`tagged_array_push`,
/// `Str`→`lin_string_length`, …) and falls back to the dynamic `lin_*_dyn` path only for a
/// genuinely-`AnyVal`/union/TypeVar receiver — which is ALREADY a boxed `TaggedVal` at runtime, so
/// passing it raw is correct. The win: a concrete `Trip[]`/`Token[]` receiver skips the per-call
/// `lin_box_array` + `lin_tagged_free_box` shell churn AND the intrinsic takes the direct typed
/// path instead of `lin_length_dyn`.
///
/// Fail-safe: only fires for a receiver whose static type the intrinsic handles WITHOUT the
/// dynamic fallback (`is_counted_container`, or an iterator). An `AnyVal`/union/TypeVar receiver
/// keeps the Named-call path, and so does a record, whose `lin_length` is not its key count. `push`
/// additionally requires a concrete `Array` receiver (the intrinsic's element-coercion is keyed on
/// the array's element type).
pub(crate) fn array_op_intrinsic_name(sym: &str, args: &[TypedExpr]) -> Option<&'static str> {
    let export = sym.strip_prefix("std_array_")?;
    let recv_ty = args.first().map(|a| a.ty())?;
    match export {
        // `length(x)` — non-generic `(x: AnyVal)` wrapper; the concrete receiver is otherwise boxed.
        "length" if matches!(recv_ty, Type::Iterator(_)) || is_counted_container(args) => Some("lin_length"),
        // `push(arr, item)` — generic `<T>(arr: T[], item: T)`; redirect only for a concrete array
        // receiver (the Push intrinsic dispatches the element store on the array's element type).
        "push" if matches!(&recv_ty, Type::Array(_)) => Some("lin_push"),
        _ => None,
    }
}

/// Whether the argument is statically a list, String or map, whose count is read from its header. A
/// record is not: it may hold more fields than its type names.
fn is_counted_container(args: &[TypedExpr]) -> bool {
    args.first().is_some_and(|a| {
        matches!(a.ty(), Type::Array(_) | Type::FixedArray(_) | Type::Str | Type::StrLit(_) | Type::Map { .. })
    })
}

pub(crate) fn safe_combinator_callback_index(name: &str) -> Option<usize> {
    match name {
        "for" | "while" | "map" | "filter" | "find" | "some" | "every"
        | "lin_some" | "lin_every" | "lin_find" => Some(1),
        "reduce" => Some(2),
        _ => None,
    }
}

/// Lower a callback ARGUMENT to a known synchronous, invoke-and-discard combinator
/// (for/while/map/filter/reduce) with the captured-cell escape analysis enabled. While
/// `safe_callback_depth > 0`, a closure literal lowered here does NOT escape (the combinator
/// runs it synchronously and never retains/stores/returns it), so any heap cell it captures
/// stays a scope-exit FreeCell candidate. SOUNDNESS: these five combinators are the only
/// callers that mark the context safe; every other use of a closure (binding, return, store,
/// async/worker, unknown callee, or even another arg position) leaves the depth at 0, so the
/// captured cell is conservatively marked escaping and never freed.
pub(crate) fn lower_callback_in_safe_ctx(expr: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    ctx.safe_callback_depth += 1;
    let t = lower_expr(expr, builder, ctx);
    ctx.safe_callback_depth -= 1;
    t
}

/// The declared parameter types and return type of a callback expression, if it has a
/// statically-known `Function` type. Used to match the closure's compiled ABI when calling it.
pub(crate) fn callback_signature(expr: &TypedExpr) -> (Vec<Type>, Type) {
    match expr.ty() {
        Type::Function { params, ret, .. } => (params, *ret),
        _ => (vec![], Type::TypeVar(u32::MAX)),
    }
}

/// `append(list, item)`, `prepend(list, item)` and `concat(a, b)` over lists as intrinsics, so that
/// codegen may extend the first list when the call consumes it.
fn lower_list_join(
    name: &str,
    args: &[TypedExpr],
    result_type: &Type,
    partial: bool,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let [list, other] = args else { return None };
    let Type::Array(elem) = list.ty() else { return None };
    let intrinsic = match name {
        "append" | "prepend"
            if *result_type == list.ty()
                && other.ty() == *elem
                && (elem.is_flat_scalar() || elem.is_string_ish() || elem.is_any_val() || is_sealed_scalar_repr(&elem)) =>
        {
            if name == "append" { Intrinsic::ArrayAppend } else { Intrinsic::ArrayPrepend }
        }
        "concat" if is_union_ty(result_type) && matches!(other.ty(), Type::Array(_)) => Intrinsic::ArrayConcat,
        _ => return None,
    };
    if partial {
        return None;
    }
    let lowered = vec![lower_expr(list, builder, ctx), lower_expr(other, builder, ctx)];
    let dst = builder.alloc_temp(result_type.clone());
    builder.emit(Instruction::CallIntrinsic { dst, intrinsic, args: lowered, ret_ty: result_type.clone() });
    Some(dst)
}

/// `[...value]` or `{ ...value }`, when the type of `value` says which.
fn spread_copy(value: &TypedExpr) -> Option<TypedExpr> {
    let (ty, span) = (value.ty(), value.span());
    match ty {
        Type::Array(_) => Some(TypedExpr::MakeArray { elements: Vec::new(), spreads: vec![(0, value.clone())], ty, span }),
        Type::Object { .. } | Type::Map { .. } => Some(TypedExpr::MakeObject {
            fields: Vec::new(),
            spreads: vec![value.clone()],
            computed_fields: Vec::new(),
            order: Vec::new(),
            spread_shadows: Vec::new(),
            ty,
            span,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod inline_lowered_tests {
    use lin_common::inline_lowered::is_inline_lowered_export;

    // Every export a redirect function above can fire on must be in the shared list, so
    // `replace` of it is rejected by lin-check instead of being silently ignored (#58).
    #[test]
    fn redirects_are_listed() {
        for n in ["for", "some", "every", "find", "while", "range", "length"] {
            assert!(is_inline_lowered_export("std/iter", n), "std/iter {n}");
        }
        for n in ["length", "push", "minBy", "maxBy"] {
            assert!(is_inline_lowered_export("std/array", n), "std/array {n}");
        }
        // Stream-only redirects stay mockable on arrays (#89); fused/array-inlined ones do not.
        for n in lin_common::inline_lowered::STD_ITER_STREAM_ONLY {
            assert!(!is_inline_lowered_export("std/iter", n), "std/iter {n} must stay mockable");
        }
        for n in ["map", "filter", "reduce", "flatMap", "concat"] {
            assert!(is_inline_lowered_export("std/iter", n), "std/iter {n}");
        }
        for n in ["repeat", "count", "cycle", "iter", "iterOf"] {
            assert!(!is_inline_lowered_export("std/iter", n), "std/iter {n}");
        }
    }
}

/// A tail call of the function around a lambda is not one once the lambda's body is part of it.
pub(crate) fn not_tail(e: &mut TypedExpr) {
    if let TypedExpr::Call { is_tail, .. } = e {
        *is_tail = false;
    }
    if !matches!(e, TypedExpr::Function { .. }) {
        lin_check::typed_ir::for_each_child_mut(e, &mut not_tail);
    }
}

/// `((x) => body)(arg)` as `body` with `x` bound to `arg`: no function value is made or called.
fn lower_applied_lambda(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let (params, body) = inlinable_capturing_lambda(func, builder, ctx)?;
    if params.len() != args.len() {
        return None;
    }
    let mut body = body.clone();
    not_tail(&mut body);
    let args: Vec<(Temp, Type)> = args
        .iter()
        .map(|arg| {
            let value = lower_expr(arg, builder, ctx);
            let ty = builder.temp_types.get(&value).cloned().unwrap_or_else(|| arg.ty());
            (value, ty)
        })
        .collect();
    let (value, ty) = inline_lambda_body(params, &body, &args, builder, ctx);
    Some(coerce_arg_to_param_repr(value, &ty, result_type, builder))
}

/// `merge(a, b)` as `{ ...a, ...b }`, which extends `a` itself when the call drops the last
/// reference to it.
fn lower_map_merge(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let TypedExpr::LocalGet { slot, .. } = func else { return None };
    let is_merge = ctx.merge_spec_slots.contains(slot)
        || ctx.import_fn_slots.get(slot).is_some_and(|(sym, _)| {
            sym.split('$').next() == Some("std_object_merge") && !ctx.replaced_syms.contains(sym)
        });
    let [first, second] = args else { return None };
    let string_map = matches!(result_type, Type::Map { key, .. } if **key == Type::Str);
    if !is_merge || !string_map || first.ty() != *result_type || second.ty() != *result_type {
        return None;
    }
    let spreads = vec![lower_expr(first, builder, ctx), lower_expr(second, builder, ctx)];
    let dst = builder.alloc_temp(result_type.clone());
    builder.emit(Instruction::MakeObject {
        dst,
        fields: Vec::new(),
        spreads,
        computed_fields: Vec::new(),
        order: vec![ObjEntry::Spread(0), ObjEntry::Spread(1)],
        ty: result_type.clone(),
        stack: false,
    });
    Some(dst)
}

/// `omit(map, keys)`, which removes the keys from the map itself when the call drops the last
/// reference to it.
fn lower_map_omit(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let TypedExpr::LocalGet { slot, .. } = func else { return None };
    let is_omit = ctx.omit_spec_slots.contains(slot)
        || ctx.import_fn_slots.get(slot).is_some_and(|(sym, _)| {
            sym.split('$').next() == Some("std_object_omit") && !ctx.replaced_syms.contains(sym)
        });
    let [map, keys] = args else { return None };
    let string_map = |t: &Type| matches!(t, Type::Map { key, .. } if **key == Type::Str);
    if !is_omit || map.ty() != *result_type || !string_map(result_type) || keys.ty() != Type::Array(Box::new(Type::Str)) {
        return None;
    }
    let map = lower_expr(map, builder, ctx);
    // A list written out with one key is not built: the key itself is passed.
    let keys = match keys {
        TypedExpr::MakeArray { elements, spreads, .. } if spreads.is_empty() && matches!(elements.as_slice(), [key] if key.ty() == Type::Str) => {
            &elements[0]
        }
        _ => keys,
    };
    let keys = lower_expr(keys, builder, ctx);
    let dst = builder.alloc_temp(result_type.clone());
    let args = vec![map, keys];
    builder.emit(Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::MapOmit, args, ret_ty: result_type.clone() });
    Some(dst)
}
