use super::*;

/// True for a concrete fixed-width scalar (Int*/UInt*/Float*/Bool) — a type carried UNBOXED with no
/// refcount. Used to decide whether a combinator's element read can use the FLAT scalar getter
/// (`combinator_read_elem_ty`): a scalar element has no refcount and a flat representation, so a
/// flat read on a provably-flat source is sound.
pub(crate) fn is_inline_scalar(ty: &Type) -> bool {
    matches!(ty,
        Type::Int8 | Type::UInt8 | Type::Int16 | Type::UInt16 |
        Type::Int32 | Type::UInt32 | Type::Int64 | Type::UInt64 |
        Type::Float32 | Type::Float64 | Type::Bool
    )
}

/// The element type to READ from `iterable` in a combinator loop, accounting for the fact that a
/// flat-scalar `T[]` static type does NOT guarantee a flat RUNTIME representation.
///
/// A `[]`+push builder (`val r = []; …push(r,x)…; r`) allocates a TAGGED array even when the binding
/// is later used as `Int32[]` (the empty literal is `Array(Never)`), so a flat read on it misreads
/// garbage. The static type can't distinguish a genuinely-flat producer (`range`/`map`/`filter`,
/// flat literals) from a `[]`+push builder. So:
///   - for a PROVABLY-FLAT source, return the concrete scalar element type → fast flat read;
///   - otherwise return the `AnyVal` wildcard (`TypeVar(MAX)`) → the representation-agnostic TAGGED
///     read (`lin_array_get_tagged`, which dispatches on the array's runtime `elem_tag` and works
///     for BOTH flat and tagged arrays), keeping a `[]`+push array correct.
///
/// PROVABLY FLAT = the result of a flat-producing builtin/combinator (their lowering allocates a
/// flat buffer for a flat-scalar element), recognised by an `Iterator<scalar>` static result —
/// `range` (3-arg)/`iterOf` return `Iterator<…>`, and `map`/`filter` return arrays only via
/// these intrinsics whose declared result is `Array<scalar>` from a flat producer chain — or a
/// non-empty scalar array literal (`[1,2,3]`). A `[]`+push builder returns a plain `Array`, never an
/// `Iterator`, and a bare param/projection is also not trusted.
pub(crate) fn combinator_read_elem_ty(iterable: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Type {
    if let Some(list) = reversed_list(iterable, ctx).filter(|_| ctx.reversed_walks.contains(&iterable.span())) {
        return combinator_read_elem_ty(list, builder, ctx);
    }
    let static_elem = iter_elem_type(&iterable.ty());
    if !is_inline_scalar(&static_elem) {
        // Heap/union element: already read tagged; nothing to gate.
        return static_elem;
    }
    // A read of a `Boolean[]` tests the list's form itself.
    if static_elem == Type::Bool && matches!(iterable.ty(), Type::Array(_)) {
        return static_elem;
    }
    // A walked map is read by position, at its own key and value types.
    if let Some((_, keys)) = map_walk_source(iterable, ctx).filter(|_| ctx.map_walks.contains(&iterable.span())) {
        if entry_read(keys, &static_elem).is_some() {
            return static_elem;
        }
    }
    // A window is read out of its source, whose reads test the tag where they have to.
    let checked = matches!(iterable, TypedExpr::LocalGet { slot, .. }
        if ctx.checked_source_slots.contains(slot) || builder.windows.contains_key(slot));
    if checked || is_provably_flat_producer(iterable, builder, ctx) { static_elem } else { Type::TypeVar(u32::MAX) }
}

/// The type to read a number list's elements at when `read_ty` says its storage is not proven: the
/// element type itself, with each read of `list` testing the buffer's tag.
pub(crate) fn checked_elem_ty(list: Temp, list_ty: &Type, read_ty: Type, builder: &mut FuncBuilder) -> Type {
    let elem = iter_elem_type(list_ty);
    let flags = elem == Type::Bool;
    if read_ty == elem || !matches!(list_ty, Type::Array(_)) || FlatElemKind::from_type(&elem).is_none() && !flags {
        return read_ty;
    }
    builder.checked_read_temps.insert(list);
    elem
}

/// Emit the LOOP-BOUND length for a combinator (`for`/`while`/`map`/`filter`/`reduce`) over
/// `iterable` (already lowered to `iterable_temp`, typed `iterable_ty`).
///
/// For a statically-concrete `Array`/`Iterator`/`FixedArray` the value is known to be an array, so
/// the plain `Length` intrinsic (→ `lin_array_length`) is used. For a UNION/AnyVal iterable the
/// runtime value may NOT be an array (e.g. an `ls()` error Object that slipped past a guard) — and
/// the element read below blindly unboxes the pointer and reads it as a `LinArray`. Using
/// `lin_length_dyn` there reports an Object's key count / String's length, so the loop would run and
/// misread the non-array payload as array memory (UB — the docs-builder crash). Routing the bound
/// through `lin_iterable_length` (array length, else 0) makes a non-array iterable a no-op loop,
/// keeping the combinator sound for any AnyVal value. Concrete scalar-array pipelines (the PERFORMANCE.md § Combinator inlining and fusion
/// fast path) are unaffected — they take the `Intrinsic::Length` branch.
pub(crate) fn emit_iterable_len(iterable_temp: Temp, iterable_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    let len = builder.alloc_temp(Type::Int64);
    if is_union_ty(iterable_ty) {
        builder.emit(Instruction::Call {
            dst: len,
            callee: CallTarget::Named("lin_iterable_length".to_string()),
            args: vec![iterable_temp],
            ret_ty: Type::Int64,
        });
    } else {
        builder.emit(Instruction::CallIntrinsic {
            dst: len,
            intrinsic: Intrinsic::Length,
            args: vec![iterable_temp],
            ret_ty: Type::Int64,
        });
    }
    len
}

/// True when `expr` provably produces a FLAT-buffer array for its (flat-scalar) element type.
pub(crate) fn is_provably_flat_producer(expr: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    match expr {
        // A non-empty scalar array literal lowers to a flat MakeArray.
        TypedExpr::MakeArray { elements, .. } => !elements.is_empty(),
        // A call to a flat-producing builtin/combinator: range/iterOf (Iterator builtins),
        // map/filter (their lowering allocates a flat output for a flat-scalar element), and the
        // flat array allocators. Recognised by the callee slot resolving to one of those intrinsics
        // OR a stdlib export of that name (the importer's `import_fn_slots`).
        TypedExpr::LocalGet { slot, .. } => builder.flat_val_slots.contains(slot),
        TypedExpr::Call { func, .. } => {
            // `keys` of an integer-keyed map is built flat (`lin_keys_flat`).
            if let Some((map, true)) = map_walk_source(expr, ctx) {
                if matches!(map.ty(), Type::Map { key, .. } if key.is_integer()) {
                    return true;
                }
            }
            if let TypedExpr::LocalGet { slot, .. } = func.as_ref() {
                if ctx.runtime_flat_ret_slots.contains(slot) {
                    return true;
                }
                if let Some(intr) = builder.intrinsic_slots.get(slot) {
                    return is_flat_producer_name(intr);
                }
                if let Some((sym, _)) = ctx.import_fn_slots.get(slot) {
                    // Imported export symbol is `{module_key}_{name}`, possibly with an ADR-014
                    // overload / monomorph suffix (`std_iter_range$Int32_Int32_84`). Strip the `$…`
                    // before matching the trailing export name — else an overloaded producer
                    // (`range`, the 3-arg rangeStep) is missed and its result reads tagged, not flat.
                    let base = sym.split('$').next().unwrap_or(sym);
                    return base.rsplit('_').next().map(is_flat_producer_export).unwrap_or(false);
                }
                if ctx.flat_producer_spec_slots.contains(slot) {
                    // A monomorphized flat-producer (e.g. `arrayAllocateFilled$Int32`) rehomed as a
                    // local spec resolves via `global_fn_slots`; tagged at module pre-scan (gated on
                    // a trusted std/iter|std/array origin + a flat-producer base name).
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

/// True when `expr` is a direct call of an audited `lin-runtime` function that returns a flat scalar array.
pub(crate) fn is_runtime_flat_call(expr: &TypedExpr, ctx: &LowerCtx) -> bool {
    matches!(expr, TypedExpr::Call { func, .. }
        if matches!(func.as_ref(), TypedExpr::LocalGet { slot, .. } if ctx.runtime_flat_ret_slots.contains(slot)))
}

/// Is `sym` an import of `std/iter`'s `range`? A symbol is `{module_key}_{export}` with an ADR-014
/// overload suffix (`$Int32_Int32_84`) after the export name; a user module's own `range` has a
/// different module key and must keep its own semantics.
fn is_std_iter_range_symbol(sym: &str) -> bool {
    sym.split('$').next() == Some("std_iter_range")
}

/// When `iterable` is a direct `range(...)` call, return its bounds and optional step.
/// Used to FUSE `range(a, b[, step]).for(f)` into a counted i32 loop that drives the callback
/// directly, skipping the materialized range array entirely (no array alloc, no N pushes, no N
/// index reads). Returns `(start, end, step)` where `step` is `None` for the 2-arg (step=1) form.
///
/// Recognised callee forms:
/// - Intrinsic slot resolving to `lin_range` (2-arg, step=1).
/// - Import slot whose symbol's trailing name is `range` (2-arg import or step-overload import).
/// - `global_fn_slots` spec tagged in `range2_spec_slots` (monomorphized 2-arg spec, step=1).
/// - `global_fn_slots` spec tagged in `range3_spec_slots` (monomorphized 3-arg step spec).
///
/// `range` is always eager + array-shaped, so the fused loop preserves `for` semantics exactly
/// (the only observable effect of a `for` body is its side effects, executed once per element in
/// order — identical here).
pub(crate) fn range_for_bounds<'a>(
    iterable: &'a TypedExpr,
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> Option<(&'a TypedExpr, &'a TypedExpr, Option<&'a TypedExpr>)> {
    if let TypedExpr::Call { func, args, .. } = iterable {
        if let TypedExpr::LocalGet { slot, .. } = func.as_ref() {
            // 2-arg `range` via intrinsic slot (lin_range) or 2-arg import.
            let is_2arg_range = args.len() == 2
                && (builder
                    .intrinsic_slots
                    .get(slot)
                    .map(|intr| intr == "lin_range")
                    .unwrap_or(false)
                    || ctx
                        .import_fn_slots
                        .get(slot)
                        .map(|(sym, _)| is_std_iter_range_symbol(sym))
                        .unwrap_or(false)
                    // 2-arg `range` spec rehomed to global_fn_slots after monomorphization.
                    || ctx.range2_spec_slots.contains(slot));
            if is_2arg_range {
                return Some((&args[0], &args[1], None));
            }
            // 3-arg `range(start, end, step)` via import slot or global_fn_slots spec.
            if args.len() == 3 {
                let is_3arg_range = ctx
                    .import_fn_slots
                    .get(slot)
                    .map(|(sym, _)| is_std_iter_range_symbol(sym))
                    .unwrap_or(false)
                    || ctx.range3_spec_slots.contains(slot);
                if is_3arg_range {
                    return Some((&args[0], &args[1], Some(&args[2])));
                }
            }
        }
    }
    None
}

/// Intrinsic names whose IR lowering allocates a FLAT scalar buffer (so a flat read on the result
/// is sound). `lin_map`/`lin_filter` allocate flat output for a flat-scalar element type.
pub(crate) fn is_flat_producer_name(name: &str) -> bool {
    matches!(name,
        "lin_range" | "lin_map" | "lin_filter"
            | "lin_array_allocate" | "lin_array_allocate_filled")
}

/// Stdlib export names that thinly wrap a flat producer (`range`→`lin_range`, `map`/`filter`, the
/// flat array allocators). Used when a combinator result reaches another combinator via the
/// importer's Named call (`import_fn_slots`) rather than an inlined intrinsic.
pub(crate) fn is_flat_producer_export(name: &str) -> bool {
    matches!(name,
        "range" | "map" | "filter" | "arrayAllocate" | "arrayAllocateFilled")
}

/// True when a (possibly overload/monomorph-mangled) function NAME demangles to a flat-producer
/// export. Strips the `$…` (ADR-014 overload / monomorph) suffix and the leading `module_` prefix
/// before matching. Used to recognise a flat-producer specialization that resolves through
/// `global_fn_slots` — e.g. a monomorphized `arrayAllocateFilled$Int32` rehomed as a local spec,
/// which neither `intrinsic_slots` nor `import_fn_slots` holds.
pub(crate) fn is_flat_producer_spec_name(name: &str) -> bool {
    let base = name.split('$').next().unwrap_or(name);
    let base = base.rsplit('_').next().unwrap_or(base);
    is_flat_producer_export(base)
}

/// True when a spec name (possibly overload/monomorph-mangled) demangles to `range`.
/// Used to tag range-spec slots for `range_for_bounds` fusion detection.
pub(crate) fn is_range_spec_name(name: &str) -> bool {
    let base = name.split('$').next().unwrap_or(name);
    let base = base.rsplit('_').next().unwrap_or(base);
    base == "range"
}

/// A literal lambda at a combinator call site that is inlinable EVEN IF it captures. Returns its
/// params + body. The captured outer slots are NOT rebound by the inliner — when the body is spliced
/// into the enclosing function, its `LocalGet`/`CellGet`/`CellSet`/`GlobalValGet`/`GlobalValSet` on a
/// captured slot resolve THROUGH the enclosing builder's `slots`/`cell_slots`/`global_var_slots` to
/// the very binding the closure captured by reference. This preserves ADR-024 shared-`var`-cell
/// semantics AUTOMATICALLY: a captured local `var` is a `MakeCell` heap cell in the enclosing builder
/// (`cell_slots`), and a captured top-level `var` is a module global (`global_var_slots`); an inlined
/// `CellSet`/`GlobalValSet` hits the same cell/global the boxed closure would have.
///
/// GUARD (productionizing the spike, which "trusted it blindly"): every capture's `outer_slot` must be
/// provably resolvable in the enclosing builder, with a representation that matches the binding there;
/// otherwise bail to the boxed closure path (a sound fallback). A capture is resolvable when its slot
/// is a module global (`global_var_slots`), a heap cell (`cell_slots`), or a plain local value temp
/// (`slots`). A mutable capture MUST resolve to a cell or global (its writes go through one); if it is
/// only a plain local temp here (no cell), inlining a `CellSet` would have no cell to hit — bail. A
/// representation mismatch between `cap.ty` and the binding's stored type would mean the inlined body
/// reads/writes the wrong physical shape — bail.
pub(crate) fn inlinable_capturing_lambda<'a>(
    expr: &'a TypedExpr,
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> Option<(&'a [TypedParam], &'a TypedExpr)> {
    let TypedExpr::Function { params, body, captures, .. } = expr else { return None };
    for cap in captures {
        if !capture_resolvable(cap, builder, ctx) {
            return None;
        }
    }
    Some((params, body))
}

/// CL.4 LSS: resolve a callback expr to an inlinable lambda body, returning OWNED clones of
/// params and body. Handles both literal lambdas and stored capturing lambdas (a `LocalGet{slot}`
/// where `builder.local_fn_exprs[slot]` is a capturing Function literal).
///
/// This extends `inlinable_capturing_lambda` to cover the stored-capturing-lambda case: when a
/// lambda is bound via `val cb = (x) => x + local` and passed to a combinator as `arr.map(cb)`,
/// `inlinable_capturing_lambda` sees a `LocalGet` (not a `Function`) and bails to the boxed-closure
/// indirect call. With this, the combinator inline path fires on `cb` too. Returns owned clones
/// because the `builder` borrow (needed to look up `local_fn_exprs`) must not outlive the check —
/// the calling site immediately mutates `builder` to emit IR.
pub(crate) fn inlinable_local_fn(
    expr: &TypedExpr,
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> Option<(Vec<TypedParam>, TypedExpr)> {
    // First try the direct inline path (inline literal lambda).
    if let Some((params, body)) = inlinable_capturing_lambda(expr, builder, ctx) {
        return Some((params.to_vec(), body.clone()));
    }
    // A converting adapter over a stored lambda: the loop converts each item as it binds it to the
    // lambda's parameter, so the lambda itself is spliced. A closure call converts nothing, so where
    // the lambda is not spliced the adapter is what is called.
    if let Some(function @ TypedExpr::LocalGet { .. }) = expr.adapted_function() {
        let TypedExpr::Block { expr: adapter, .. } = expr else { return None };
        let TypedExpr::Function { body, .. } = &**adapter else { return None };
        return match **body {
            TypedExpr::Call { .. } => inlinable_local_fn(function, builder, ctx),
            _ => None,
        };
    }
    // CL.4: for a LocalGet, look up the stored lambda expression.
    if let TypedExpr::LocalGet { slot, .. } = expr {
        if let Some(fn_expr) = builder.local_fn_exprs.get(slot) {
            if let Some((params, body)) = inlinable_capturing_lambda(fn_expr, builder, ctx) {
                return Some((params.to_vec(), body.clone()));
            }
        }
    }
    None
}

/// Is a single capture's `outer_slot` resolvable in the enclosing builder with a matching
/// representation? See `inlinable_capturing_lambda` for the rationale.
pub(crate) fn capture_resolvable(cap: &Capture, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    let slot = cap.outer_slot;
    if builder.spliced.contains_key(&slot) {
        return true;
    }
    // Module-level `var` (global). A captured `var` write becomes a `GlobalValSet` to this slot.
    if ctx.global_var_slots.contains(&slot) {
        // The binding's stored representation (from global_val_slots, else the capture's own ty).
        let gty = ctx.global_val_slots.get(&slot).unwrap_or(&cap.ty);
        return !type_repr_differs(&cap.ty, gty);
    }
    // Mutably-captured `var` materialized as a heap cell in the enclosing builder.
    if let Some(cell_ty) = builder.cell_slots.get(&slot) {
        // A cell read/write goes through this cell; require a matching representation. The inner cell
        // type promotes a Null cell to AnyVal (see the closure-env path), so treat a union cell as a
        // match for a Null/union capture.
        if is_union_ty(cell_ty) {
            return true;
        }
        return !type_repr_differs(&cap.ty, cell_ty);
    }
    // A mutable capture with NO cell/global binding here cannot be inlined: its `CellSet` would have
    // no cell to hit. (A mutable capture is ALWAYS backed by a cell or global in a correct program; a
    // missing one means an analysis gap — bail to the sound boxed path.)
    if cap.is_mutable {
        return false;
    }
    // The name of the function being lowered, or of a mutually recursive sibling, is not one of its
    // values: a body spliced into it calls or rebuilds it the way the function itself does.
    if !builder.slots.contains_key(&slot)
        && (builder.self_call.as_ref().is_some_and(|sc| sc.slot == slot) || builder.group_calls.contains_key(&slot))
    {
        return true;
    }
    // Immutable capture: the value lives directly in a plain local slot temp. Require it to be present
    // and to share the capture's representation.
    if let Some(&t) = builder.slots.get(&slot) {
        let stored = builder.temp_types.get(&t).unwrap_or(&cap.ty);
        return !type_repr_differs(&cap.ty, stored);
    }
    // A packed-array-element VIEW (`val r = arr[i]`) is virtual — no materialized slot — so the
    // checks above miss it. It is still resolvable for the INLINE path: inlining splices the body
    // into THIS function, where the view's recorded (array,index) temps are live, so a re-emitted
    // `r["field"]` resolves via the same SealedArrayFieldGet path. (A real closure captures the view
    // across a function boundary and is handled separately by materialization in func.rs.)
    if ctx.packed_elem_slots.contains_key(&slot) {
        return true;
    }
    false
}

/// Inline a capture-less lambda's body into the current block: bind each param slot to the
/// corresponding argument temp (coerced to the param's declared representation), then lower the body
/// inline. Returns the body's result temp (typed as the body's lowered type). Used by the combinator
/// inliner to splice `x => x*2` etc. directly into the loop with no boxing/closure call.
///
/// The param bindings are made in a fresh scope so the body's own `val`/locals don't leak; arguments
/// are bound BEFORE the scope is pushed-over (they are the loop's element/accumulator temps, owned by
/// the loop, not by this body scope — so the scope-exit release must not free them). We bind the raw
/// temps directly without registering them owned in the body scope.
pub(crate) fn inline_lambda_body(
    params: &[TypedParam],
    body: &TypedExpr,
    arg_temps: &[(Temp, Type)],
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> (Temp, Type) {
    // Snapshot: remember which cells already existed before this inline body runs, and which block
    // we start in. Cells created DURING the body (indices >= snapshot) that were created in the
    // current (pre-body) block are freed here at the body scope exit — they are scoped to this
    // iteration and will not be used again. This fixes the per-iteration `var`-cell leak when an
    // inline-inlined outer loop body declares a `var` (e.g. `var arr = []`) that it never passes
    // to an escaping closure: the cell is non-entry-block so the function-exit FreeCell skips it,
    // but it must die at the END of each iteration, not accumulate across the loop.
    // SOUNDNESS: we only free cells created in the START block — a cell created in a sub-branch
    // (conditional/nested if) does NOT dominate the post-body merge point, so we leave it leaking
    // (the existing conservative behaviour). Non-escaping and not the body result are the same
    // guards as the function-exit FreeCell; `raw` is never a cell pointer so the raw-keep is
    // purely defensive.
    let cells_before = builder.created_cells.len();
    let body_start_block = builder.current_block;
    bind_inline_params(params, arg_temps, builder);
    let rewritten = rewrite_window_reads(body, builder, ctx);
    let body = rewritten.as_ref().unwrap_or(body);
    begin_ret_exit(builder, body.ty());
    let raw = lower_expr(body, builder, ctx);
    let raw_ty = builder.temp_types.get(&raw).cloned().unwrap_or_else(|| body.ty());
    let (raw, body_ty) = finish_ret_exit(builder, raw, raw_ty);
    // Free `var`-cells created during this inline body, scoped to the pre-body start block.
    // Only if the current block is not already terminated (a diverged/early-exit body skips this,
    // just like the function-exit FreeCell guard). Mirrors the function-exit FreeCell logic.
    if !builder.is_current_block_terminated() {
        let to_free: Vec<(Temp, Type)> = builder.created_cells[cells_before..]
            .iter()
            .filter(|(c, _, blk)| {
                // Only free cells created in the block we started the inline in — dominance.
                *blk == body_start_block
                    && *c != raw
            })
            .map(|(c, ty, _)| (*c, ty.clone()))
            .collect();
        for (cell, ty) in to_free {
            builder.created_cells.retain(|(c, _, _)| *c != cell);
            builder.emit(Instruction::FreeCell { cell, ty, stack: false });
        }
    }
    (raw, body_ty)
}

fn bind_inline_params(params: &[TypedParam], arg_temps: &[(Temp, Type)], builder: &mut FuncBuilder) {
    for (param, (t, arg_ty)) in params.iter().zip(arg_temps) {
        // Coerce the argument to the param's declared representation (e.g. unbox an AnyVal element
        // into a concrete scalar param, or box a scalar into an AnyVal param).
        let bound = coerce_arg_to_param_repr(*t, arg_ty, &param.ty, builder);
        builder.slots.insert(param.slot, bound);
    }
}

/// The elements of a callback body that is a list literal of plain values, so a `flatMap` can push
/// them straight into its result instead of building the list.
fn literal_list_elements(body: &TypedExpr) -> Option<&[TypedExpr]> {
    fn returns(e: &mut TypedExpr) -> bool {
        let mut found = matches!(e, TypedExpr::Return { .. });
        lin_check::typed_ir::for_each_child_mut(e, &mut |c| found = found || returns(c));
        found
    }
    let TypedExpr::MakeArray { elements, spreads, ty: Type::Array(elem), .. } = body else { return None };
    let plain = |e: &TypedExpr| {
        let ty = e.ty();
        ty == **elem
            || (ty.is_numeric() && elem.is_numeric())
            || (is_union_ty(elem) && (ty.is_numeric() || matches!(ty, Type::Str | Type::Bool | Type::Null)))
    };
    (spreads.is_empty() && elements.iter().all(|e| plain(e) && !returns(&mut e.clone()))).then_some(elements.as_slice())
}

/// The body of a `flatMap` callback under any change of list representation.
pub(super) fn peel_list_coerce(body: &TypedExpr) -> &TypedExpr {
    match body {
        TypedExpr::Coerce { expr, from: Type::Array(_), to: Type::Array(_), .. } => peel_list_coerce(expr),
        _ => body,
    }
}

pub(super) fn has_return(e: &TypedExpr) -> bool {
    fn returns(e: &mut TypedExpr) -> bool {
        let mut found = matches!(e, TypedExpr::Return { .. });
        lin_check::typed_ir::for_each_child_mut(e, &mut |c| found = found || returns(c));
        found
    }
    returns(&mut e.clone())
}

/// How many elements a `flatMap` callback body writes out, when it is a list literal, or an `if`
/// between such bodies, or a block ending in one, so that they can be fed to the next step without
/// building a list.
fn spliced_len(body: &TypedExpr) -> Option<usize> {
    fn binds(e: &mut TypedExpr) -> bool {
        let mut found = matches!(e, TypedExpr::Block { .. } | TypedExpr::Function { .. });
        lin_check::typed_ir::for_each_child_mut(e, &mut |c| found = found || binds(c));
        found
    }
    match peel_list_coerce(body) {
        TypedExpr::If { then_br, else_br, .. } => Some(spliced_len(then_br)? + spliced_len(else_br)?),
        // A `return` left in a block is an early one: the last statement's is already its value.
        block @ TypedExpr::Block { expr, .. } if !has_return(block) => spliced_len(expr),
        list => {
            let elements = literal_list_elements(list)?;
            elements.iter().all(|e| !binds(&mut e.clone())).then_some(elements.len())
        }
    }
}

/// The most copies of the later steps one chain may hold, a copy for each written element.
const MAX_SPLICED_COPIES: usize = 8;

/// Whether the first stage of `stages`, a `flatMap`, is spliced rather than built as a list.
fn splices_first(stages: &[FuseStage]) -> bool {
    let len = |stage: &FuseStage| match stage {
        FuseStage::FlatMap { body, .. } => spliced_len(body),
        _ => None,
    };
    let copies = |total: usize, stage: &FuseStage| total.saturating_mul(len(stage).unwrap_or(1).max(1));
    stages.first().and_then(len).is_some() && stages.iter().fold(1, copies) <= MAX_SPLICED_COPIES
}

/// Whether no `flatMap` in `stages` builds its inner list.
pub(crate) fn splices_every_flatmap(stages: &[FuseStage]) -> bool {
    (0..stages.len()).all(|i| !matches!(stages[i], FuseStage::FlatMap { .. }) || splices_first(&stages[i..]))
}

/// Run the steps after a spliced `flatMap` once for each element `body` writes. All of a list's
/// elements are evaluated before the first is passed on, as when the list is built.
#[allow(clippy::too_many_arguments)]
fn fm_splice(
    body: &TypedExpr,
    inner_ty: &Type,
    rest: &[FuseStage],
    counters: &[Option<Temp>],
    inner_pos: usize,
    terminal: &mut dyn FnMut(Temp, Type, Temp, &mut FuncBuilder, &mut LowerCtx),
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) {
    let body = peel_list_coerce(body);
    if let TypedExpr::Block { stmts, expr, .. } = body {
        super::expr::lower_block_around(stmts, expr, builder, ctx, |builder, ctx| {
            fm_splice(expr, inner_ty, rest, counters, inner_pos, terminal, builder, ctx);
            None
        });
        return;
    }
    if let TypedExpr::If { cond, then_br, else_br, .. } = body {
        let raw = lower_expr(cond, builder, ctx);
        let raw_ty = builder.temp_types.get(&raw).cloned().unwrap_or_else(|| cond.ty());
        let holds = if matches!(raw_ty, Type::Bool) {
            raw
        } else {
            let d = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Coerce { dst: d, src: raw, from_ty: raw_ty, to_ty: Type::Bool });
            d
        };
        let then_block = builder.alloc_block("fm_then");
        let else_block = builder.alloc_block("fm_else");
        builder.terminate(Terminator::CondJump { cond: holds, then_block, else_block });
        let mut ends = Vec::new();
        for (block, branch) in [(then_block, then_br), (else_block, else_br)] {
            builder.switch_to(block);
            fm_splice(branch, inner_ty, rest, counters, inner_pos, terminal, builder, ctx);
            ends.push(builder.current_block);
        }
        let join = builder.alloc_block("fm_join");
        for end in ends {
            builder.switch_to(end);
            if !builder.is_current_block_terminated() {
                builder.terminate(Terminator::Jump(join));
            }
        }
        builder.switch_to(join);
        return;
    }
    let elements: Vec<Temp> = literal_list_elements(body)
        .expect("a spliced flatMap body")
        .iter()
        .map(|element| {
            let value = lower_expr(element, builder, ctx);
            let ty = builder.temp_types.get(&value).cloned().unwrap_or_else(|| element.ty());
            coerce_arg_to_param_repr(value, &ty, inner_ty, builder)
        })
        .collect();
    for element in elements {
        let cont = builder.alloc_block("fm_spliced_cont");
        let inner_idx = fm_next_index(counters, inner_pos, builder);
        fm_process(rest, element, inner_ty.clone(), inner_idx, counters, inner_pos, cont, terminal, builder, ctx);
        if !builder.is_current_block_terminated() {
            builder.terminate(Terminator::Jump(cont));
        }
        builder.switch_to(cont);
    }
}

/// Drive `source` through `stages`, calling `terminal` for each element that reaches the end.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_chain_loop(
    source: LoopSource,
    iterable_ty: &Type,
    read_elem_ty: &Type,
    stages: &[FuseStage],
    counters: &[Option<Temp>],
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    terminal: &mut dyn FnMut(Temp, Type, Temp, &mut FuncBuilder, &mut LowerCtx),
) {
    emit_index_loop(source, iterable_ty, read_elem_ty, builder, ctx, |i, elem, b, c| {
        let cont = b.alloc_block("chain_cont");
        let idx = narrow_loop_index(i, b);
        fm_process(stages, elem, read_elem_ty.clone(), idx, counters, 0, cont, terminal, b, c);
        if !b.is_current_block_terminated() {
            b.terminate(Terminator::Jump(cont));
        }
        b.switch_to(cont);
    });
}

/// PATH-1 in-place packed iteration eligibility: true iff EVERY use of the element param `slot` in
/// `body` is as the immediate `object` of a field read (`param.field` or `param["literalKey"]`).
///
/// The in-place packed-element VIEW services SCALAR and HEAP (String/Array/nested-record) field
/// reads — `try_lower_packed_elem_field` handles all `is_sealed_heap_field()` types with a
/// const-offset load + Retain. Any OTHER use of the element (passing it whole to a call, storing
/// it, indexing with a non-literal key, comparing it, returning it, spreading it) needs the
/// materialized struct — and materializing-on-demand an `AnyVal`-typed element to feed e.g.
/// `push(out, p)` would defeat the no-materialize goal. So when the body uses the element as
/// anything but a field read, this returns false and the caller falls back to the generic
/// materialize path (identical to today's boxed behaviour — no regression). Bare-key reads (`p[i]`)
/// and whole-value uses are conservatively rejected.
pub(crate) fn elem_used_only_for_scalar_fields(slot: usize, body: &TypedExpr) -> bool {
    // `ok`: this position is NOT a bare element use (it is a field-read object, handled by the caller).
    // Returns false the moment a bare/whole-value use of `slot` is found.
    fn walk(slot: usize, e: &TypedExpr) -> bool {
        match e {
            // A field read whose object is exactly the element param is FINE — and we must NOT
            // descend into the object as a bare use. (A field read on a NESTED expression that
            // merely CONTAINS the param elsewhere is handled by descending into that subexpr.)
            TypedExpr::FieldGet { object, .. } => {
                if matches!(object.as_ref(), TypedExpr::LocalGet { slot: s, .. } if *s == slot) {
                    return true;
                }
                walk(slot, object)
            }
            TypedExpr::Index { object, key, .. } => {
                let obj_is_elem = matches!(object.as_ref(), TypedExpr::LocalGet { slot: s, .. } if *s == slot);
                let key_is_lit = matches!(key.as_ref(), TypedExpr::StringLit(..));
                if obj_is_elem {
                    // `param["literal"]` ok; `param[dynamicKey]` is a whole-value-ish use → reject.
                    return key_is_lit && walk(slot, key);
                }
                walk(slot, object) && walk(slot, key)
            }
            // A bare element-param reference anywhere else is a whole-value use → reject.
            TypedExpr::LocalGet { slot: s, .. } => *s != slot,
            // Structural recursion over every other node.
            TypedExpr::LocalSet { value, .. } => walk(slot, value),
            TypedExpr::BinaryOp { left, right, .. } => walk(slot, left) && walk(slot, right),
            TypedExpr::UnaryOp { operand, .. } => walk(slot, operand),
            TypedExpr::Coerce { expr, .. } | TypedExpr::Retag { expr, .. } => walk(slot, expr),
            TypedExpr::Call { func, args, .. } => walk(slot, func) && args.iter().all(|a| walk(slot, a)),
            TypedExpr::If { cond, then_br, else_br, .. } =>
                walk(slot, cond) && walk(slot, then_br) && walk(slot, else_br),
            TypedExpr::FromJson { value, .. } => walk(slot, value),
            TypedExpr::Match { scrutinee, arms, .. } =>
                walk(slot, scrutinee) && arms.iter().all(|a| walk(slot, &a.body)),
            TypedExpr::Block { stmts, expr, .. } =>
                stmts.iter().all(|s| stmt_ok(slot, s)) && walk(slot, expr),
            // A nested function literal that captures the element would need the whole value — its
            // captures reference outer slots, so conservatively reject if the param slot is named.
            TypedExpr::Function { body, .. } => walk(slot, body),
            TypedExpr::MakeObject { fields, spreads, computed_fields, .. } =>
                fields.iter().all(|(_, v)| walk(slot, v))
                    && spreads.iter().all(|s| walk(slot, s))
                    && computed_fields.iter().all(|(k, v)| walk(slot, k) && walk(slot, v)),
            TypedExpr::MakeArray { elements, .. } => elements.iter().all(|x| walk(slot, x)),
            TypedExpr::IndexSet { object, key, value, .. } =>
                walk(slot, object) && walk(slot, key) && walk(slot, value),
            TypedExpr::StringInterp { parts, .. } => parts.iter().all(|p| interp_part_ok(slot, p)),
            TypedExpr::Is { expr, .. } => walk(slot, expr),
            TypedExpr::Return { value, .. } => walk(slot, value),
            TypedExpr::IntLit(..) | TypedExpr::FloatLit(..) | TypedExpr::StringLit(..)
            | TypedExpr::BoolLit(..) | TypedExpr::NullLit(..) | TypedExpr::Fault { .. } => true,
        }
    }
    fn stmt_ok(slot: usize, s: &TypedStmt) -> bool {
        match s {
            TypedStmt::Expr(e) => walk(slot, e),
            TypedStmt::Val { value, .. } => walk(slot, value),
            TypedStmt::Var { value, .. } => walk(slot, value),
            TypedStmt::Destructure { value, .. } => walk(slot, value),
            TypedStmt::ArrayDestructure { value, .. } => walk(slot, value),
            // No element-param use is possible in an import/foreign-import statement.
            TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => true,
        }
    }
    fn interp_part_ok(slot: usize, p: &TypedStringPart) -> bool {
        match p {
            TypedStringPart::Expr(e) => walk(slot, e),
            TypedStringPart::Literal(_) => true,
        }
    }
    walk(slot, body)
}

/// Whether a callback's element parameter `slot` can be read in place in its list.
pub(crate) fn elem_view_eligible(slot: usize, body: &TypedExpr, ctx: &LowerCtx) -> bool {
    elem_used_only_for_scalar_fields(slot, body) && ctx.effects.view_survives(slot, &[], Some(body))
}

/// PATH-1 in-place packed iteration: inline a lambda body whose ELEMENT param (index 0) is bound to
/// a BORROWED packed-array element VIEW — the recorded `(array, index)` — instead of a materialized
/// struct. `param["field"]` reads inside the body lower to const-offset `SealedArrayFieldGet`
/// (`try_lower_packed_elem_field`); any whole-value use materializes on demand (`LocalGet` fallback).
/// The optional index param (index 1, the 0-based source index) binds to `idx` as normal.
///
/// The element struct is NEVER materialized when the body only does field reads — eliminating the
/// per-element `lin_sealed_alloc`+memcpy AND the `AnyVal`-param re-box+`lin_object_get`. The view is
/// removed when this body returns (its lifetime is exactly this one inlined body), so a later
/// combinator in the same function cannot mis-resolve the slot.
pub(crate) fn inline_lambda_body_packed_view(
    params: &[TypedParam],
    body: &TypedExpr,
    array: Temp,
    index: Temp,
    elem_ty: &Type,
    idx: Temp,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> (Temp, Type) {
    let elem_slot = params.first().map(|p| p.slot);
    if let Some(slot) = elem_slot {
        ctx.packed_elem_slots.insert(slot, (array, index, elem_ty.clone()));
        // The address is worth keeping only for reads in an inner loop: taken on every pass of this
        // one, it would stop LLVM testing the list's layout once, outside it.
        if super::effects::read_in_function(body, slot) && !ctx.effects.of_body(&[], body).moves_records() {
            let dst = builder.alloc_temp(Type::Int64);
            builder.emit(Instruction::SealedElemBase { dst, array, index, arr_ty: Type::Array(Box::new(elem_ty.clone())) });
            ctx.elem_bases.insert(slot, dst);
        }
    }
    // Optional index param: bind exactly as the generic inline path does.
    if let Some(p) = params.get(1) {
        let bound = coerce_arg_to_param_repr(idx, &Type::Int32, &p.ty, builder);
        builder.slots.insert(p.slot, bound);
    }
    begin_ret_exit(builder, body.ty());
    let raw = lower_expr(body, builder, ctx);
    let raw_ty = builder.temp_types.get(&raw).cloned().unwrap_or_else(|| body.ty());
    let (raw, body_ty) = finish_ret_exit(builder, raw, raw_ty);
    if let Some(slot) = elem_slot {
        ctx.packed_elem_slots.remove(&slot);
        ctx.elem_bases.remove(&slot);
    }
    (raw, body_ty)
}

/// Coerce `arg` (typed `arg_ty`) to the representation of `param_ty`: box a concrete value into a
/// union/AnyVal param, or unbox a union value into a concrete param; pass through when the
/// representations already match. (A two-directional companion to `coerce_arg_to_param`, which only
/// boxes — the inliner can also need to UNBOX, e.g. an AnyVal element bound to a concrete scalar param.)
pub(crate) fn coerce_arg_to_param_repr(arg: Temp, arg_ty: &Type, param_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    // Two distinct numeric WIDTHS (e.g. an `Int32` element bound to an `Int64` callback param) are the
    // same *representation* (both unboxed scalars, so `type_repr_differs` is false) but NOT the same
    // physical width — a `Coerce` (sext/zext/sitofp/trunc) is still required, else the body computes on
    // the wrong-width value (`shl i32 %x, i64 1` — operand-width mismatch). This fires for a combinator
    // callback whose numeric param widens/narrows the element relative to the source array's element
    // type (`[1,2,3].map((x: Int64) => …)`, or a widening bare-fn callback's eta-expanded inline body).
    if let Some(converted) = convert_for_written_union(arg, arg_ty, param_ty, builder) {
        return converted;
    }
    let numeric_width_differs =
        arg_ty.is_numeric() && param_ty.is_numeric() && arg_ty != param_ty;
    if !type_repr_differs(arg_ty, param_ty) && !numeric_width_differs {
        return arg;
    }
    let dst = builder.alloc_temp(param_ty.clone());
    builder.emit(Instruction::Coerce {
        dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone(),
    });
    dst
}

/// The arguments for a closure call, truncated to its arity (surplus arguments would be ABI UB) and
/// boxed where the parameter is a union.
fn closure_args(raw_args: &[(Temp, Type)], param_tys: &[Type], builder: &mut FuncBuilder) -> Vec<Temp> {
    raw_args
        .iter()
        .take(param_tys.len())
        .enumerate()
        .map(|(i, (t, ty))| {
            // An element read from an array may be a raw sum node, which the boxed ABI cannot take.
            // Converting it here gives the box an owner.
            let raw_sum = crate::repr::sum_type_eligible(ty) || is_nullable_sum(ty);
            if raw_sum && param_tys.get(i).is_some_and(|p| is_union_ty(p) || is_nullable_sum(p)) {
                let json = Type::TypeVar(u32::MAX);
                let boxed = builder.alloc_temp(json.clone());
                builder.emit(Instruction::Coerce { dst: boxed, src: *t, from_ty: ty.clone(), to_ty: json });
                boxed
            } else {
                coerce_arg_to_param(*t, ty, param_tys.get(i), builder)
            }
        })
        .collect()
}

/// Call a body closure temp with arguments, coercing each argument to the closure's
/// declared parameter type (e.g. box a concrete element to AnyVal when the callback param
/// is AnyVal) so the closure ABI lines up. Returns the result temp typed as the closure's
/// declared return type.
pub(crate) fn call_body_closure(body: Temp, raw_args: &[(Temp, Type)], param_tys: &[Type], ret_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    // TRUNCATE to the closure's REAL arity: a combinator may offer MORE arguments (e.g. the
    // trailing 0-based index) than the callback declares. A closure's compiled wrapper has exactly
    // `param_tys.len()` parameters, so calling it with surplus args would be ABI UB — drop them.
    // (The checker normally PADS a shorter callback to the expected arity, but this stays correct
    // even for a callback value that reached here un-padded.)
    let call_args = closure_args(raw_args, param_tys, builder);
    emit_closure_call(body, call_args, ret_ty, builder)
}

/// Call a closure value whose declared result is `ret_ty`.
///
/// A closure returns a boxed `TaggedVal*`. A result held in another form (a sum node, a sealed
/// record, or either one `| Null`) is called as AnyVal and converted: the box then has an owner and
/// is released, and the repr pass never takes the box for the raw value.
pub(crate) fn emit_closure_call(fn_temp: Temp, args: Vec<Temp>, ret_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    let converted = crate::repr::sum_type_eligible(ret_ty)
        || is_nullable_sealed_record(ret_ty)
        || is_nullable_sum(ret_ty)
        || is_sealed_scalar_repr(ret_ty);
    let call_ty = if converted { Type::TypeVar(u32::MAX) } else { ret_ty.clone() };
    let call_dst = builder.alloc_temp(call_ty.clone());
    builder.emit(Instruction::Call {
        dst: call_dst,
        callee: CallTarget::Indirect(fn_temp),
        args,
        ret_ty: call_ty.clone(),
    });
    if !converted {
        return call_dst;
    }
    let dst = builder.alloc_temp(ret_ty.clone());
    builder.emit(Instruction::Coerce { dst, src: call_dst, from_ty: call_ty, to_ty: ret_ty.clone() });
    dst
}

/// `call_body_closure` without the result conversion: the call is typed at `ret_ty` as is.
pub(crate) fn call_body_closure_unbridged(body: Temp, raw_args: &[(Temp, Type)], param_tys: &[Type], ret_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    // TRUNCATE to the closure's REAL arity (see `call_body_closure`): never pass surplus
    // combinator args (e.g. the trailing index) to a callback that declares fewer parameters.
    let call_args = closure_args(raw_args, param_tys, builder);
    let dst = builder.alloc_temp(ret_ty.clone());
    builder.emit(Instruction::Call {
        dst,
        callee: CallTarget::Indirect(body),
        args: call_args,
        ret_ty: ret_ty.clone(),
    });
    dst
}

/// Narrow the `Int64` combinator loop counter to the `Int32` the callback's index parameter
/// expects. `emit_index_loop` carries `i` as `Int64`, but the optional iterator-callback index
/// param is `Int32` (checker + intrinsic signatures), so an explicit truncation is emitted here
/// via `Coerce` (codegen lowers Int64→Int32 as a `trunc`). Returns a fresh `Int32` temp.
pub(crate) fn narrow_loop_index(i: Temp, builder: &mut FuncBuilder) -> Temp {
    let dst = builder.alloc_temp(Type::Int32);
    builder.emit(Instruction::Coerce {
        dst, src: i, from_ty: Type::Int64, to_ty: Type::Int32,
    });
    dst
}

/// Coerce a concrete argument to a union/AnyVal parameter (box it); pass through otherwise.
pub(crate) fn coerce_arg_to_param(arg: Temp, arg_ty: &Type, param_ty: Option<&Type>, builder: &mut FuncBuilder) -> Temp {
    if let Some(converted) = param_ty.and_then(|p| convert_for_written_union(arg, arg_ty, p, builder)) {
        return converted;
    }
    match param_ty {
        Some(pty) if is_union_ty(pty) && !is_union_ty(arg_ty) => box_to_json(arg, arg_ty, builder),
        // A closure is a boxed-ABI wrapper: a RAW `R | Null` element/arg (`is_union_ty` excludes it) must
        // be boxed (null -> TAG_NULL, else a TAG_RECORD over a retained struct) like any other union arg.
        Some(_) if is_nullable_sealed_record(arg_ty) => box_to_json(arg, arg_ty, builder),
        _ => arg,
    }
}

/// `value` converted for the union `written`, which the program writes, where a number it is or may
/// hold has no member of its own type there; `None` where nothing converts.
pub(crate) fn convert_for_written_union(value: Temp, from: &Type, written: &Type, builder: &mut FuncBuilder) -> Option<Temp> {
    // A list is never copied here: a write into the copy would be lost.
    if let (Type::Iterator(item), Type::Array(wanted)) = (from, written) {
        return retag_list(value, item, wanted, written, builder);
    }
    let Type::Union(members) = written else { return None };
    if let Some(member) = lin_check::compat::number_member(from, members) {
        let number = builder.alloc_temp(member.clone());
        builder.emit(Instruction::Coerce { dst: number, src: value, from_ty: from.clone(), to_ty: member.clone() });
        let dst = builder.alloc_temp(written.clone());
        builder.emit(Instruction::Coerce { dst, src: number, from_ty: member.clone(), to_ty: written.clone() });
        return Some(dst);
    }
    let retags = lin_check::compat::number_retags(from, written);
    if retags == 0 {
        return None;
    }
    // The runtime reads the tag out of a box, whatever form the value is held in.
    let any = Type::TypeVar(u32::MAX);
    let boxed = super::coerce::coerce_to_slot_type(value, from, &any, builder);
    let dst = builder.alloc_temp(written.clone());
    builder.emit(Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::Retag(retags), args: vec![boxed], ret_ty: written.clone() });
    Some(dst)
}

/// A new list of the items of `value`, each number converted for the union `wanted`; `None` where no
/// item needs it.
pub(crate) fn retag_list(value: Temp, item: &Type, wanted: &Type, written: &Type, builder: &mut FuncBuilder) -> Option<Temp> {
    let retags = lin_check::compat::list_retags(item, wanted);
    if retags == 0 {
        return None;
    }
    let dst = builder.alloc_temp(written.clone());
    builder.emit(Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::RetagList(retags), args: vec![value], ret_ty: written.clone() });
    Some(dst)
}

/// Allocate an output array whose storage matches `elem_ty`: a flat scalar array for
/// Int32/Int64/Float32/Float64, otherwise a tagged array. Returns (array_temp, is_flat).
pub(crate) fn alloc_output_array(elem_ty: &Type, result_type: &Type, builder: &mut FuncBuilder) -> (Temp, Option<FlatElemKind>) {
    alloc_output_array_with_capacity(elem_ty, result_type, None, builder)
}

/// [`alloc_output_array`] with the initial capacity (an `Int64` count) when the result length is
/// known up front, so the pushes never regrow the buffer.
pub(crate) fn alloc_output_array_with_capacity(
    elem_ty: &Type,
    result_type: &Type,
    capacity: Option<Temp>,
    builder: &mut FuncBuilder,
) -> (Temp, Option<FlatElemKind>) {
    let flat = FlatElemKind::from_type(elem_ty);
    let out = builder.alloc_temp(result_type.clone());
    let intrinsic = match flat {
        Some(kind) => Intrinsic::FlatArrayAlloc(kind),
        None => Intrinsic::ArrayAlloc,
    };
    builder.emit(Instruction::CallIntrinsic {
        dst: out, intrinsic, args: capacity.into_iter().collect(), ret_ty: result_type.clone(),
    });
    (out, flat)
}

/// Push `val` (typed `val_ty`) into an output array allocated by `alloc_output_array`.
/// Flat arrays take the raw scalar; tagged arrays take an AnyVal-boxed value. The reference the
/// output array holds is the ownership pass's to provide (PERFORMANCE.md § Ownership insertion).
pub(crate) fn push_output(out: Temp, flat: Option<FlatElemKind>, elem_ty: &Type, val: Temp, val_ty: &Type, builder: &mut FuncBuilder) {
    let push_dst = builder.alloc_temp(Type::Null);
    match flat {
        Some(kind) => {
            let scalar = coerce_flat_scalar(val, val_ty, elem_ty, builder);
            builder.emit(Instruction::CallIntrinsic {
                dst: push_dst, intrinsic: Intrinsic::FlatArrayPush(kind), args: vec![out, scalar], ret_ty: Type::Null,
            });
        }
        None => {
            let copy = super::coerce::copy_map_record(val, val_ty, elem_ty, builder);
            let (val, val_ty) = if copy == val { (val, val_ty) } else { (copy, elem_ty) };
            // A list of flags, strings, lists or records takes the element as it is, with no box.
            let unboxed = val_ty == elem_ty && (matches!(val_ty, Type::Bool | Type::Str | Type::Array(_)) || is_sealed_scalar_repr(val_ty));
            let boxed = if unboxed { val } else { box_to_json(val, val_ty, builder) };
            builder.emit(Instruction::CallIntrinsic {
                dst: push_dst, intrinsic: Intrinsic::Push, args: vec![out, boxed], ret_ty: Type::Null,
            });
        }
    }
}

/// The raw scalar a flat array of `elem_ty` stores for `val`: unboxed when it arrives as a union,
/// converted when it is a numeric of another width (`[1,2,3].map((x: Int64) => …)`).
fn coerce_flat_scalar(val: Temp, val_ty: &Type, elem_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    if is_union_ty(val_ty) || (val_ty.is_numeric() && elem_ty.is_numeric() && val_ty != elem_ty) {
        let dst = builder.alloc_temp(elem_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: val, from_ty: val_ty.clone(), to_ty: elem_ty.clone() });
        dst
    } else {
        val
    }
}

/// Store the result of iteration `i` of a `map` whose output was allocated for every iteration. A
/// flat output is written in place and stays empty until [`finish_output`], so a fault part way
/// through never exposes an unwritten slot.
pub(crate) fn store_output(out: Temp, flat: Option<FlatElemKind>, elem_ty: &Type, i: Temp, val: Temp, val_ty: &Type, builder: &mut FuncBuilder) {
    let Some(kind) = flat else {
        push_output(out, flat, elem_ty, val, val_ty, builder);
        return;
    };
    let scalar = coerce_flat_scalar(val, val_ty, elem_ty, builder);
    let dst = builder.alloc_temp(Type::Null);
    builder.emit(Instruction::CallIntrinsic {
        dst, intrinsic: Intrinsic::FlatArrayWrite(kind), args: vec![out, i, scalar], ret_ty: Type::Null,
    });
}

pub(crate) fn finish_output(out: Temp, flat: Option<FlatElemKind>, len: Temp, builder: &mut FuncBuilder) {
    if flat.is_none() {
        return;
    }
    let dst = builder.alloc_temp(Type::Null);
    builder.emit(Instruction::CallIntrinsic {
        dst, intrinsic: Intrinsic::FlatArraySetLen, args: vec![out, len], ret_ty: Type::Null,
    });
}

/// True when crossing from `from` to `to` changes the runtime representation across the box / project
/// / re-layout boundary (see `conv::boundary` for the named rows). `None` there = identity.
pub(crate) fn type_repr_differs(from: &Type, to: &Type) -> bool {
    let got = super::conv::boundary(from, to);
    super::conv::trace_query("boundary", got);
    got.is_some()
}

/// True when two CONCRETE numeric types have a different unboxed machine representation, so a
/// value of one must be converted (sitofp/fptrunc/sext/...) to be stored as the other. This is
/// distinct from `type_repr_differs`, which only covers the union/AnyVal box boundary.
///
/// The trigger case is a mixed numeric array literal like `[0, 3.14]`: the checker unifies the
/// element type to Float64 (so the array uses the flat f64 scalar repr), but each integer
/// literal element keeps its own Int32 type. Without this conversion the i32 element flowed
/// straight into `lin_flat_array_push_f64`, producing an i32-arg-to-f64-param type mismatch in
/// the emitted IR. Reusing the existing `Coerce` instruction lets codegen's `compile_ir_coerce`
/// emit the proper int→float / float-width conversion at the push site.
pub(crate) fn scalar_numeric_repr_differs(from: &Type, to: &Type) -> bool {
    let got = super::conv::numeric(from, to);
    super::conv::trace_query("numeric", got);
    got.is_some()
}

/// True when `from` and `to` are BOTH integers of DIFFERENT bit width, so a value of `from`
/// must be physically widened/truncated (sext/zext/trunc) to occupy `to`'s LLVM integer type.
///
/// The motivating bug: a sub-Int32 flat element read inside a branch (`val b: Int32 = if c then
/// uint8arr[i] else 0`) is loaded at its native width (i8) but flows into a PHI typed at the
/// binding's declared width (i32). The PHI codegen does NOT coerce its incomings, so without a
/// widening `Coerce` on the branch value LLVM sees a `phi i32 [ %i8val, … ]` (and a downstream
/// `shl i32 %phi, 8` over an i8 operand) — rejected by the verifier. The same applies to any
/// sub-Int32 element (UInt8/Int8/UInt16/Int16) consumed where a wider int is expected, in an `if`
/// branch OR a `match` arm (both feed a typed PHI through `coerce_to_slot_type`). A direct binding
/// (`val b: Int32 = uint8arr[i]`) reaches the same choke point, so this also makes that path emit
/// the explicit widen rather than relying on a later use site.
///
/// `compile_ir_coerce` picks the extension by the SOURCE type's signedness (sext for signed,
/// zext for unsigned) — so a `UInt8` 0xFF widens to 255, a signed `Int8` -1 to -1.
pub(crate) fn int_width_repr_differs(from: &Type, to: &Type) -> bool {
    let got = super::conv::int_width(from, to);
    super::conv::trace_query("int_width", got);
    got.is_some()
}

/// True when `from` and `to` are FLAT scalar arrays with DIFFERENT element types, so a value of one
/// must be CONVERTED (a fresh, dest-strided buffer with each element widened) to be used as the
/// other — NOT a pointer reinterpret. A flat scalar array stores its elements at the element type's
/// native stride and tags the buffer with that element kind, so binding e.g. a `UInt8[]` value to an
/// `Int32[]` slot and reinterpreting the pointer would read 4 source bytes as one i32 on every
/// indexed access (the whole-array `toString` reads the runtime `elem_tag` and so looked correct,
/// but `arr[0]` uses the static dest stride and did not). Codegen's `compile_ir_coerce` materializes
/// the converted buffer (`flat_array_widen`). This is the whole-array analogue of
/// `scalar_numeric_repr_differs` (the mixed-numeric array LITERAL element case).
pub(crate) fn flat_scalar_array_repr_differs(from: &Type, to: &Type) -> bool {
    let got = super::conv::flat_array(from, to);
    super::conv::trace_query("flat_array", got);
    got.is_some()
}

/// Box a value to AnyVal (TaggedVal*) if it is a concrete (non-union) type.
/// `fromJson` decode (ADR-028). Lower the AnyVal value, box it to the tagged representation if
/// concrete, then emit `CallIntrinsic { FromJson(target) }`. The runtime borrows the input and
/// returns either the SAME pointer retained (+1) on success or a fresh `Error` object — so the
/// result is unconditionally +1 owned, and the input keeps its own ownership
/// (released later by normal liveness). `result_type` is `T | Error` (a boxed union), so the
/// result temp is treated as a union box.
pub(crate) fn lower_from_json(
    target: &Type,
    value: &TypedExpr,
    result_type: &Type,
    named_defs: &[(String, Type)],
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    let value_temp = lower_expr(value, builder, ctx);
    // The runtime walker expects a TaggedVal*; box concrete scalars/strings to AnyVal.
    let boxed = box_to_json(value_temp, &value.ty(), builder);
    let dst = builder.alloc_temp(result_type.clone());
    builder.emit(Instruction::CallIntrinsic {
        dst,
        intrinsic: Intrinsic::FromJson {
            target: Box::new(target.clone()),
            named_defs: named_defs.to_vec(),
            view: false,
            tested: false,
            source: JsonSource::Value,
        },
        args: vec![boxed],
        ret_ty: result_type.clone(),
    });
    // The runtime only borrows its input, so a box made here for a concrete value is the lowerer's to
    // reclaim (it leaked one box per decode of a literal: found by the exact ownership verifier). A
    // plain `Box` aliases the payload the source value still owns, so only the shell goes; a
    // conversion that builds an independent value (a sealed record materialised to an object, ...) owns
    // what it made, so the box is released in full.
    if boxed != value_temp {
        match crate::lower::plan(&value.ty(), &Type::TypeVar(u32::MAX)) {
            // `lin_box_record` RETAINS the packed record it boxes: release that box in full.
            Some(crate::lower::ConvKind::Box) if !is_sealed_scalar_repr(&value.ty()) => {
                ()
            }
            Some(_) => (),
            None => {}
        }
    }
    dst
}

pub(crate) fn box_to_json(val: Temp, val_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    if is_union_ty(val_ty) {
        return val;
    }
    let json = Type::TypeVar(u32::MAX);
    let dst = builder.alloc_temp(json.clone());
    builder.emit(Instruction::Coerce {
        dst, src: val, from_ty: val_ty.clone(), to_ty: json,
    });
    dst
}

/// A 2-argument `range(a, b)` consumed by a counting loop: lowers the bounds and returns
/// `(start: Int32, len: Int64)` so the loop reads element `k` as `start + k` instead of indexing a
/// materialised `Int32[]`. `len` is `end - start` (negative for an empty range, which a `k < len` loop
/// never enters). `None` when `base` is not such a call, or its elements are not read as `Int32`.
pub(crate) fn range_counter_source(
    base: &TypedExpr,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<(Temp, Temp)> {
    let (a, b, step) = range_for_bounds(base, builder, ctx)?;
    if step.is_some() || combinator_read_elem_ty(base, builder, ctx) != Type::Int32 {
        return None;
    }
    let start_raw = lower_expr(a, builder, ctx);
    let end_raw = lower_expr(b, builder, ctx);
    let start = coerce_scalar_exact(start_raw, &a.ty(), &Type::Int32, builder);
    let end = coerce_scalar_exact(end_raw, &b.ty(), &Type::Int32, builder);
    let start64 = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Coerce { dst: start64, src: start, from_ty: Type::Int32, to_ty: Type::Int64 });
    let end64 = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Coerce { dst: end64, src: end, from_ty: Type::Int32, to_ty: Type::Int64 });
    let len = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Binary {
        dst: len, op: BinOp::Sub, lhs: end64, rhs: start64, operand_ty: Type::Int64, ty: Type::Int64,
    });
    Some((start, len))
}

/// Element `k` of a [`range_counter_source`] loop: `start + k` as an `Int32`.
pub(crate) fn range_counter_elem(start: Temp, idx: Temp, builder: &mut FuncBuilder) -> Temp {
    let elem = builder.alloc_temp(Type::Int32);
    builder.emit(Instruction::Binary {
        dst: elem, op: BinOp::Add, lhs: start, rhs: idx, operand_ty: Type::Int32, ty: Type::Int32,
    });
    elem
}

/// What a combinator loop walks.
#[derive(Clone, Copy)]
pub(crate) enum LoopSource {
    /// A lowered iterable value, read by index.
    Values(Temp),
    /// A `reverse(list)` that is never made: element `k` is the list's `len - 1 - k`th.
    Reversed { list: Temp, len: Temp },
    /// A `range(a, b)` that is never materialised: element `k` is `start + k`, for `k < len`.
    Counter { start: Temp, len: Temp },
    /// A `keys(m)` or `values(m)` that is never materialised: element `k` is the map's `k`th key or
    /// value.
    MapWalk { map: Temp, keys: bool },
    /// The windows of a `sliding` or `chunk` that is never made (`windows`).
    Windows(usize),
    /// One window itself: `len` elements of the source list from `from`.
    Range { list: Temp, from: Temp, len: Temp },
    /// A short list literal of numbers that is never made (`FuncBuilder::literals`).
    Literal(usize),
}

impl LoopSource {
    pub(crate) fn lower(expr: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Self {
        if ctx.reversed_walks.contains(&expr.span()) {
            if let Some(source) = reversed_list(expr, ctx) {
                let list = lower_expr(source, builder, ctx);
                let len = emit_iterable_len(list, &source.ty(), builder);
                return LoopSource::Reversed { list, len };
            }
        }
        if let Some(source) = literal_source(expr, builder, ctx) {
            return source;
        }
        match range_counter_source(expr, builder, ctx) {
            Some((start, len)) => LoopSource::Counter { start, len },
            None => match map_walk_source(expr, ctx).filter(|_| ctx.map_walks.contains(&expr.span())) {
                Some((map, keys)) => LoopSource::MapWalk { map: lower_expr(map, builder, ctx), keys },
                None => LoopSource::Values(lower_expr(expr, builder, ctx)),
            },
        }
    }

    /// The list walked, where the source is one. A loop that reads a buffer directly takes no other.
    pub(crate) fn list(self) -> Option<Temp> {
        match self {
            LoopSource::Values(t) => Some(t),
            LoopSource::Counter { .. }
            | LoopSource::Reversed { .. }
            | LoopSource::MapWalk { .. }
            | LoopSource::Windows(_)
            | LoopSource::Range { .. }
            | LoopSource::Literal(_) => None,
        }
    }

    /// The loop bound, an `Int64`. Negative for an empty counter.
    pub(crate) fn len(self, iterable_ty: &Type, builder: &mut FuncBuilder) -> Temp {
        match self {
            LoopSource::Values(t) => emit_iterable_len(t, iterable_ty, builder),
            LoopSource::Counter { len, .. } | LoopSource::Reversed { len, .. } => len,
            LoopSource::Windows(id) => builder.window_loops[id].count,
            LoopSource::Range { len, .. } => len,
            LoopSource::Literal(id) => {
                let len = builder.literals[id].0.len();
                builder.const_temp(Const::Int(len as i64, Type::Int64))
            }
            LoopSource::MapWalk { map, .. } => {
                let len = builder.alloc_temp(Type::Int64);
                builder.emit(Instruction::Call {
                    dst: len,
                    callee: CallTarget::Named("lin_map_raw_len".to_string()),
                    args: vec![map],
                    ret_ty: Type::Int64,
                });
                len
            }
        }
    }

    /// The number of elements, never negative: usable as an allocation capacity.
    pub(crate) fn count(self, iterable_ty: &Type, builder: &mut FuncBuilder) -> Temp {
        let len = self.len(iterable_ty, builder);
        match self {
            LoopSource::Values(_) | LoopSource::Reversed { .. } | LoopSource::MapWalk { .. } => len,
            LoopSource::Counter { .. } => emit_clamp_nonneg_i64(len, builder),
            LoopSource::Windows(_) | LoopSource::Range { .. } | LoopSource::Literal(_) => len,
        }
    }

    /// Element `i` (an `Int64` position), read as `elem_ty`.
    pub(crate) fn elem(self, iterable_ty: &Type, elem_ty: &Type, i: Temp, builder: &mut FuncBuilder) -> Temp {
        match self {
            LoopSource::Values(object) => {
                read_element(object, iterable_ty, elem_ty, i, builder)
            }
            LoopSource::Reversed { list, len } => {
                let [one, last, at] = [Type::Int64, Type::Int64, Type::Int64].map(|ty| builder.alloc_temp(ty));
                builder.emit(Instruction::Const { dst: one, val: Const::Int(1, Type::Int64) });
                builder.emit(Instruction::Binary { dst: last, op: BinOp::Sub, lhs: len, rhs: one, operand_ty: Type::Int64, ty: Type::Int64 });
                builder.emit(Instruction::Binary { dst: at, op: BinOp::Sub, lhs: last, rhs: i, operand_ty: Type::Int64, ty: Type::Int64 });
                read_element(list, iterable_ty, elem_ty, at, builder)
            }
            LoopSource::MapWalk { map, keys } => read_map_entry(keys, map, elem_ty, i, builder),
            LoopSource::Counter { start, .. } => {
                let idx = narrow_loop_index(i, builder);
                let elem = range_counter_elem(start, idx, builder);
                if elem_ty == &Type::Int32 { elem } else { box_to_json(elem, &Type::Int32, builder) }
            }
            LoopSource::Windows(id) => enter_window(id, i, builder),
            LoopSource::Range { list, from, .. } => range_element(list, from, iterable_ty, elem_ty, i, builder),
            LoopSource::Literal(id) => {
                let (items, item_ty) = builder.literals[id].clone();
                let elem = literal_element(&items, &item_ty, i, builder);
                if elem_ty == &item_ty { elem } else { coerce_to_slot_type(elem, &item_ty, elem_ty, builder) }
            }
        }
    }
}

/// The longest list literal a loop walks without making it: each element is one more test per read.
const LITERAL_WALK_MAX: usize = 8;

/// `[a, b, c]` of numbers as the source of a loop: the elements are computed, in order, before the
/// loop starts, and no list holds them (the callback has no way to name one). A literal of constants
/// only is already a static list.
fn literal_source(expr: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<LoopSource> {
    let (elements, item_ty) = walkable_literal(expr)?;
    let item_ty = item_ty.clone();
    let items = elements
        .iter()
        .map(|e| {
            let v = lower_expr(e, builder, ctx);
            coerce_to_slot_type(v, &e.ty(), &item_ty, builder)
        })
        .collect();
    builder.literals.push((items, item_ty));
    Some(LoopSource::Literal(builder.literals.len() - 1))
}

/// The elements and element type of a list literal [`literal_source`] takes.
fn walkable_literal(expr: &TypedExpr) -> Option<(&[TypedExpr], &Type)> {
    let TypedExpr::MakeArray { elements, spreads, ty: Type::Array(item_ty), .. } = expr else { return None };
    let walkable = spreads.is_empty()
        && (1..=LITERAL_WALK_MAX).contains(&elements.len())
        && FlatElemKind::from_type(item_ty).is_some()
        && !elements.iter().all(|e| matches!(e, TypedExpr::IntLit(..) | TypedExpr::FloatLit(..)));
    walkable.then_some((elements.as_slice(), item_ty.as_ref()))
}

/// `val ns = [a, b]` followed by the only use of `ns`, as the list a std loop walks, is that loop
/// over the literal: the block with the literal written there, which [`literal_source`] then takes.
pub(super) fn literal_into_loop(stmts: &[TypedStmt], expr: &TypedExpr, ty: &Type, span: Span, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<TypedExpr> {
    (0..stmts.len()).find_map(|at| {
        let TypedStmt::Val { slot, value, ty: bound, .. } = &stmts[at] else { return None };
        if walkable_literal(value).is_none() || *bound != value.ty() || ctx.global_val_slots.contains_key(slot) {
            return None;
        }
        let mut rest = stmts.to_vec();
        rest.remove(at);
        let mut last = expr.clone();
        let next = match rest.get_mut(at) {
            Some(TypedStmt::Expr(next)) => next,
            Some(TypedStmt::Val { value: next, .. } | TypedStmt::Var { value: next, .. }) => next,
            Some(_) => return None,
            None => &mut last,
        };
        if !into_receiver(evaluated_first(next), *slot, value, builder, ctx) {
            return None;
        }
        let mut mentioned = std::collections::HashSet::new();
        for stmt in &rest[at..] {
            match stmt {
                TypedStmt::Expr(e) => super::expr::expr_mentions(e, &mut mentioned),
                TypedStmt::Val { value, .. }
                | TypedStmt::Var { value, .. }
                | TypedStmt::Destructure { value, .. }
                | TypedStmt::ArrayDestructure { value, .. } => super::expr::expr_mentions(value, &mut mentioned),
                TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
            }
        }
        super::expr::expr_mentions(&last, &mut mentioned);
        (!mentioned.contains(slot)).then(|| TypedExpr::Block { stmts: rest, expr: Box::new(last), ty: ty.clone(), span })
    })
}

/// What `expr` evaluates first: `expr` itself, or that of a block's first statement.
fn evaluated_first(expr: &mut TypedExpr) -> &mut TypedExpr {
    if !matches!(expr, TypedExpr::Block { .. }) {
        return expr;
    }
    let TypedExpr::Block { stmts, expr: last, .. } = expr else { unreachable!() };
    match stmts.first_mut() {
        Some(TypedStmt::Expr(first)) => evaluated_first(first),
        Some(TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. }) => evaluated_first(value),
        _ => evaluated_first(last),
    }
}

/// Put `value` where the chain of std calls `expr` reads `slot` as its innermost receiver.
fn into_receiver(expr: &mut TypedExpr, slot: usize, value: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    let TypedExpr::Call { func, args, .. } = expr else { return false };
    let TypedExpr::LocalGet { slot: callee, .. } = func.as_ref() else { return false };
    let std = builder.intrinsic_slots.contains_key(callee)
        || ctx.import_fn_slots.get(callee).is_some_and(|(sym, _)| sym.starts_with("std_iter_") || sym.starts_with("std_array_"));
    match args.first_mut() {
        Some(receiver) if std => match receiver {
            TypedExpr::LocalGet { slot: s, .. } if *s == slot => {
                *receiver = value.clone();
                true
            }
            other => into_receiver(other, slot, value, builder, ctx),
        },
        _ => false,
    }
}

/// `items[i]`, for an `i` below their number.
fn literal_element(items: &[Temp], item_ty: &Type, i: Temp, builder: &mut FuncBuilder) -> Temp {
    let join = builder.alloc_block("literal_elem");
    let mut incomings = Vec::with_capacity(items.len());
    for (k, item) in items.iter().enumerate().take(items.len() - 1) {
        let at = builder.const_temp(Const::Int(k as i64, Type::Int64));
        let here = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary { dst: here, op: BinOp::Eq, lhs: i, rhs: at, operand_ty: Type::Int64, ty: Type::Bool });
        let found = builder.alloc_block("literal_found");
        let next = builder.alloc_block("literal_next");
        builder.terminate(Terminator::CondJump { cond: here, then_block: found, else_block: next });
        builder.switch_to(found);
        builder.terminate(Terminator::Jump(join));
        incomings.push((*item, found));
        builder.switch_to(next);
    }
    incomings.push((items[items.len() - 1], builder.current_block));
    builder.terminate(Terminator::Jump(join));
    builder.switch_to(join);
    let elem = builder.alloc_temp(item_ty.clone());
    builder.emit(Instruction::Phi { dst: elem, ty: item_ty.clone(), incomings });
    elem
}

/// `iterable[i]` as a combinator loop reads it.
pub(crate) fn read_element(iterable: Temp, iterable_ty: &Type, elem_ty: &Type, i: Temp, builder: &mut FuncBuilder) -> Temp {
    let elem = builder.alloc_temp(elem_ty.clone());
    match FlatElemKind::from_type(elem_ty).filter(|_| builder.checked_read_temps.contains(&iterable)) {
        Some(kind) => builder.emit(Instruction::CallIntrinsic {
            dst: elem, intrinsic: Intrinsic::FlatArrayGetChecked(kind), args: vec![iterable, i], ret_ty: elem_ty.clone(),
        }),
        None => builder.emit(Instruction::Index {
            dst: elem, object: iterable, key: i,
            obj_ty: iterable_ty.clone(), key_ty: Type::Int64, result_ty: elem_ty.clone(),
            nonneg: false,
            proven_inbounds: false,
        }),
    }
    elem
}

fn emit_clamp_nonneg_i64(v: Temp, builder: &mut FuncBuilder) -> Temp {
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let negative = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary {
        dst: negative, op: BinOp::Lt, lhs: v, rhs: zero, operand_ty: Type::Int64, ty: Type::Bool,
    });
    let clamp = builder.alloc_block("len_clamp");
    let join = builder.alloc_block("len_join");
    let preheader = builder.current_block;
    builder.terminate(Terminator::CondJump { cond: negative, then_block: clamp, else_block: join });
    builder.switch_to(clamp);
    builder.terminate(Terminator::Jump(join));
    builder.switch_to(join);
    let out = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Phi { dst: out, ty: Type::Int64, incomings: vec![(zero, clamp), (v, preheader)] });
    out
}

/// `range(start, end)` → a flat Int32 array [start, start+1, ..., end-1].
/// Lowered as: alloc flat array, then a fill loop pushing each value.
pub(crate) fn lower_range(args: &[TypedExpr], builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let start_raw = lower_expr(&args[0], builder, ctx);
    let end_raw = lower_expr(&args[1], builder, ctx);
    // `lin_range` drives a NATIVE i32 loop counter, so its bounds must be concrete i32. A bound
    // whose static type is the dynamic `AnyVal` wildcard (e.g. `i * s` where `i` is an `AnyVal`-typed
    // `for`-lambda param, or arithmetic over a value read out of an AnyVal array) arrives BOXED —
    // unbox it to Int32 here, else the boxed `TaggedVal*` flows into the i32 counter phi (a
    // representation mismatch the verifier rejects). `coerce_to_slot_type` is a no-op when the
    // bound is already a concrete int.
    let start = coerce_to_slot_type(start_raw, &args[0].ty(), &Type::Int32, builder);
    let end = coerce_to_slot_type(end_raw, &args[1].ty(), &Type::Int32, builder);

    // arr = arrayAllocate-style empty flat i32 array (capacity grows via push).
    let arr_ty = Type::Array(Box::new(Type::Int32));
    let arr = builder.alloc_temp(arr_ty.clone());
    builder.emit(Instruction::CallIntrinsic {
        dst: arr,
        intrinsic: Intrinsic::FlatArrayAlloc(FlatElemKind::I32),
        args: vec![],
        ret_ty: arr_ty.clone(),
    });

    let preheader = builder.current_block;
    let header = builder.alloc_block("range_header");
    let body = builder.alloc_block("range_body");
    let exit = builder.alloc_block("range_exit");

    // i phi node: [start, preheader], [i_next, body].
    let i = builder.alloc_temp(Type::Int32);
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(header);
    // Placeholder phi; incomings filled below once i_next exists.
    let i_next = builder.alloc_temp(Type::Int32);
    builder.emit(Instruction::Phi {
        dst: i,
        ty: Type::Int32,
        incomings: vec![(start, preheader), (i_next, body)],
    });
    let cond = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary {
        dst: cond, op: BinOp::Lt, lhs: i, rhs: end,
        operand_ty: Type::Int32, ty: Type::Bool,
    });
    builder.terminate(Terminator::CondJump { cond, then_block: body, else_block: exit });

    builder.switch_to(body);
    // arr.push(i)
    let push_dst = builder.alloc_temp(Type::Null);
    builder.emit(Instruction::CallIntrinsic {
        dst: push_dst,
        intrinsic: Intrinsic::FlatArrayPush(FlatElemKind::I32),
        args: vec![arr, i],
        ret_ty: Type::Null,
    });
    let one = builder.const_temp(Const::Int(1, Type::Int32));
    builder.emit(Instruction::Binary {
        dst: i_next, op: BinOp::Add, lhs: i, rhs: one,
        operand_ty: Type::Int32, ty: Type::Int32,
    });
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(exit);
    arr
}

/// `iter(init, cond, next, current)` → eagerly build an AnyVal array by looping:
/// `s = init(); while cond(s) { push(current(s)); s = next(s) }`. The four callbacks are
/// closures (uniform boxed ABI), so the state is carried as AnyVal.
pub(crate) fn lower_iter(args: &[TypedExpr], result_type: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let json = Type::TypeVar(u32::MAX);
    let init = lower_expr(&args[0], builder, ctx);
    let cond = lower_expr(&args[1], builder, ctx);
    let next = lower_expr(&args[2], builder, ctx);
    let current = lower_expr(&args[3], builder, ctx);

    // Output is a tagged AnyVal array (elements boxed).
    let out = builder.alloc_temp(result_type.clone());
    builder.emit(Instruction::CallIntrinsic {
        dst: out, intrinsic: Intrinsic::ArrayAlloc, args: vec![], ret_ty: result_type.clone(),
    });

    // s0 = init()
    let s0 = builder.alloc_temp(json.clone());
    builder.emit(Instruction::Call {
        dst: s0, callee: CallTarget::Indirect(init), args: vec![], ret_ty: json.clone(),
    });

    let preheader = builder.current_block;
    let header = builder.alloc_block("iter_header");
    let body = builder.alloc_block("iter_body");
    let exit = builder.alloc_block("iter_exit");

    let state = builder.alloc_temp(json.clone());
    let state_next = builder.alloc_temp(json.clone());
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(header);
    builder.emit(Instruction::Phi {
        dst: state, ty: json.clone(), incomings: vec![(s0, preheader), (state_next, body)],
    });
    // keep = cond(state) : Bool
    let keep = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Call {
        dst: keep, callee: CallTarget::Indirect(cond), args: vec![state], ret_ty: Type::Bool,
    });
    builder.terminate(Terminator::CondJump { cond: keep, then_block: body, else_block: exit });

    builder.switch_to(body);
    // push(out, current(state))
    let cur = builder.alloc_temp(json.clone());
    builder.emit(Instruction::Call {
        dst: cur, callee: CallTarget::Indirect(current), args: vec![state], ret_ty: json.clone(),
    });
    let push_dst = builder.alloc_temp(Type::Null);
    builder.emit(Instruction::CallIntrinsic {
        dst: push_dst, intrinsic: Intrinsic::Push, args: vec![out, cur], ret_ty: Type::Null,
    });
    // `Push` retains the payload, so the box `current` returned (an owned +1) is still the loop's.
    // state_next = next(state)
    builder.emit(Instruction::Call {
        dst: state_next, callee: CallTarget::Indirect(next), args: vec![state], ret_ty: json.clone(),
    });
    // Each state box is an owned +1 (a call result): drop the old one once its successor exists,
    // unless `next` handed the same box back.
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(exit);
    // The final state (the `cond` that ended the loop saw it) is released here.
    out
}

/// How `emit_combinator_loop` obtains the per-iteration element it hands to the body callback.
pub(crate) enum ElemAccess<'a> {
    /// MATERIALIZE the element via `Instruction::Index` (`iterable[i]`) into a fresh temp of the
    /// given type, then pass that temp to the body. The standard tagged/flat read (PERFORMANCE.md § Combinator inlining and fusion).
    Materialize(&'a Type),
    /// PATH-1 packed VIEW: do NOT materialize — pass the (already-lowered) `iterable` temp itself
    /// to the body so it can register a packed-element view and read fields by const-offset.
    Packed(Temp),
}

/// What a combinator loop body decided after running — drives how the latch wires back to the header.
pub(crate) enum LoopFlow {
    /// `for`/`map`/`filter`/fusion: the body fell through (it never asks to stop the loop early);
    /// the latch unconditionally increments and back-edges to the header.
    Fallthrough,
    /// `while`: continue to the next iteration only while `cond` (an i1 Bool temp) is true; a false
    /// predicate (or exhausting the source) EXITS the loop. The body's keep/stop split is emitted
    /// here as a `CondJump` from the body's final block.
    ContinueIf(Temp),
}

/// THE single counted-loop emitter shared by every inline combinator (`for`/`while`/`map`/`filter`,
/// the scalar prelude of `reduce` excepted — see its note — and the fusion appliers, which reach it
/// through `emit_index_loop`). Emits the length-bounded `preheader → header(phi i) → body → latch →
/// header` / `exit` skeleton ONCE, parameterized by:
///
///   - `access`: MATERIALIZE the element (`iterable[i]` via `Index`) vs pass a PACKED view of the
///     iterable (no per-element materialize) — the ONE line that used to fork `emit_index_loop` from
///     `emit_packed_index_loop`.
///   - `body_fn(i, elem_or_iterable, …) -> LoopFlow`: builds the body and returns whether the loop
///     falls through (`for`/`map`/`filter`) or breaks on a false predicate (`while`).
///
/// The body may switch basic blocks (an inner combinator / match / multi-branch `if`, or a
/// filter keep/skip split): the latch is a DEDICATED block that the body's final block jumps into,
/// so the header phi's back-edge predecessor is ALWAYS the latch — no `patch_phi_incoming` needed
/// (the latch-relative patching the two hand-rolled emitters used to do is subsumed by always
/// routing the back-edge through the latch). Leaves the builder positioned in the `exit` block.
///
/// ELEMENT-BOX RC is the body's responsibility and is emitted INSIDE `body_fn` (the latch only holds
/// the index increment): the reclaim discipline is identical to before — this helper centralizes the
/// loop SCAFFOLDING, not the per-element ownership decision. (The `Index` op for a union/AnyVal `elem`
/// allocates a fresh 16-byte `TaggedVal*` shell each iteration; `map`/`filter`/`for` reclaim it via
/// their `free_combinator_*` calls, the move-vs-retain subtlety documented at those call sites.)
pub(crate) fn emit_combinator_loop<F>(
    source: LoopSource,
    iterable_ty: &Type,
    access: ElemAccess,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    body_fn: F,
) where
    F: FnOnce(Temp, Temp, &mut FuncBuilder, &mut LowerCtx) -> LoopFlow,
{
    emit_combinator_loop_with_len(source, iterable_ty, None, access, builder, ctx, body_fn)
}

/// [`emit_combinator_loop`] with the iterable's length when the caller already computed it.
pub(crate) fn emit_combinator_loop_with_len<F>(
    source: LoopSource,
    iterable_ty: &Type,
    known_len: Option<Temp>,
    access: ElemAccess,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    body_fn: F,
) where
    F: FnOnce(Temp, Temp, &mut FuncBuilder, &mut LowerCtx) -> LoopFlow,
{
    // len = length(iterable) — tag-checked (0 for a non-array AnyVal) when the iterable is union.
    let len = match known_len {
        Some(len) => len,
        None => source.len(iterable_ty, builder),
    };
    let zero = builder.const_temp(Const::Int(0, Type::Int64));

    let preheader = builder.current_block;
    let header = builder.alloc_block("for_header");
    let body = builder.alloc_block("for_body");
    let latch = builder.alloc_block("for_latch");
    let exit = builder.alloc_block("for_exit");

    let i = builder.alloc_temp(Type::Int64);
    let i_next = builder.alloc_temp(Type::Int64);
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(header);
    // The back-edge always flows through `latch` (the sole predecessor of the header on the loop
    // back-edge), so the phi incoming can be recorded directly — no latch-relative patch needed.
    builder.emit(Instruction::Phi {
        dst: i, ty: Type::Int64,
        incomings: vec![(zero, preheader), (i_next, latch)],
    });
    let cond = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary {
        dst: cond, op: BinOp::Lt, lhs: i, rhs: len,
        operand_ty: Type::Int64, ty: Type::Bool,
    });
    builder.terminate(Terminator::CondJump { cond, then_block: body, else_block: exit });

    builder.switch_to(body);
    let elem = match access {
        ElemAccess::Materialize(elem_ty) => source.elem(iterable_ty, elem_ty, i, builder),
        // Packed view: the body receives the iterable temp + index and reads fields by const-offset.
        ElemAccess::Packed(list) => list,
    };
    let flow = body_fn(i, elem, builder, ctx);
    // `body_fn` may have switched blocks; whatever block it ended in flows into the latch — either
    // unconditionally (fallthrough) or via the keep/stop predicate (while's early exit).
    match flow {
        LoopFlow::Fallthrough => {
            if !builder.is_current_block_terminated() {
                builder.terminate(Terminator::Jump(latch));
            }
        }
        LoopFlow::ContinueIf(keep) => {
            builder.terminate(Terminator::CondJump { cond: keep, then_block: latch, else_block: exit });
        }
    }

    builder.switch_to(latch);
    let one = builder.const_temp(Const::Int(1, Type::Int64));
    builder.emit(Instruction::Binary {
        dst: i_next, op: BinOp::Add, lhs: i, rhs: one,
        operand_ty: Type::Int64, ty: Type::Int64,
    });
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(exit);
}

/// Materializing index-loop over `iterable` (`for`/`map`/`filter` + the fusion appliers): a thin
/// configuration of [`emit_combinator_loop`] that reads `iterable[i]` into a fresh `elem_ty` temp
/// and always falls through to the latch. `body_fn(i, elem)` builds the body (and owns the
/// element-box reclaim). Leaves the builder in the exit block.
pub(crate) fn emit_index_loop<F: FnOnce(Temp, Temp, &mut FuncBuilder, &mut LowerCtx)>(
    source: LoopSource,
    iterable_ty: &Type,
    elem_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    body_fn: F,
) {
    emit_combinator_loop(source, iterable_ty, ElemAccess::Materialize(elem_ty), builder, ctx,
        |i, elem, b, c| {
            body_fn(i, elem, b, c);
            LoopFlow::Fallthrough
        });
}

/// [`emit_index_loop`] over an iterable whose length the caller already computed (`len`, an `Int64`).
pub(crate) fn emit_index_loop_with_len<F: FnOnce(Temp, Temp, &mut FuncBuilder, &mut LowerCtx)>(
    source: LoopSource,
    iterable_ty: &Type,
    elem_ty: &Type,
    len: Temp,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    body_fn: F,
) {
    emit_combinator_loop_with_len(source, iterable_ty, Some(len), ElemAccess::Materialize(elem_ty), builder, ctx,
        |i, elem, b, c| {
            body_fn(i, elem, b, c);
            LoopFlow::Fallthrough
        });
}

/// [`emit_packed_index_loop`] over an iterable whose length the caller already computed.
pub(crate) fn emit_packed_index_loop_with_len<F: FnOnce(Temp, Temp, &mut FuncBuilder, &mut LowerCtx)>(
    iterable: Temp,
    iterable_ty: &Type,
    len: Temp,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    body_fn: F,
) {
    emit_combinator_loop_with_len(LoopSource::Values(iterable), iterable_ty, Some(len), ElemAccess::Packed(iterable), builder, ctx,
        |i, array, b, c| {
            body_fn(i, array, b, c);
            LoopFlow::Fallthrough
        });
}

/// PATH-1 in-place packed iteration loop: a thin configuration of [`emit_combinator_loop`] that does
/// NOT materialize the element — it passes the loop counter `i` (Int64) to `body_fn` along with the
/// (already-lowered) `iterable` temp, so the body can register a packed-element VIEW and read fields
/// by const-offset. `body_fn(i, array, builder, ctx)`.
pub(crate) fn emit_packed_index_loop<F: FnOnce(Temp, Temp, &mut FuncBuilder, &mut LowerCtx)>(
    iterable: Temp,
    iterable_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    body_fn: F,
) {
    emit_combinator_loop(LoopSource::Values(iterable), iterable_ty, ElemAccess::Packed(iterable), builder, ctx,
        |i, array, b, c| {
            body_fn(i, array, b, c);
            LoopFlow::Fallthrough
        });
}

// ===========================================================================================
// COMBINATOR-CHAIN FUSION (path-6, mechanism 6a) — fold map/filter transformer stages into the
// terminal's single loop: read the element once from the base source, inline each transformer's
// literal lambda in order (a filter skip jumps to the loop latch; a map rebinds the carried value),
// and run only the terminal's loop — no intermediate array, no per-stage closure call. ONLY literal
// map/filter lambdas with capture-resolvable closures fuse (the inliner's existing gate); a Stream
// receiver stays lazy. Observably identical to the eager per-stage lowering (map/filter are pure,
// order-preserving, total over the element).
// ===========================================================================================

/// One inlinable transformer stage of a fused combinator chain.
#[derive(Clone)]
pub(crate) enum FuseStage {
    Map { params: Vec<TypedParam>, body: TypedExpr, out_elem_ty: Type },
    Filter { params: Vec<TypedParam>, body: TypedExpr },
    /// `flatMap(f)` where `f: (T, Int32) => U[]`. Unlike Map/Filter (which transform/skip the carried
    /// value in place), a FlatMap stage WRAPS the downstream continuation in an INNER LOOP: it
    /// evaluates `inner = f(elem, idx)` (a fresh `U[]`), then runs ALL downstream stages + the terminal
    /// once per inner element. `inner_elem_ty` is `U` (the inner array's element type). A chain that
    /// contains a FlatMap stage lowers via the CPS engine `emit_flatmap_chain` (single-ownership), NOT
    /// the linear `apply_fuse_stages` path — see `chain_has_flatmap`.
    FlatMap {
        params: Vec<TypedParam>,
        body: TypedExpr,
        inner_elem_ty: Type,
        /// The list and element type the inner elements are pushed onto, where that is all the
        /// rest of the chain does with them.
        append_to: Option<(Temp, Type)>,
    },
}

/// Whether folding a float after `stages` inside their loop is slower than folding the built list:
/// where a step can give nothing for an element, every element still waits on the previous addition.
pub(crate) fn float_fold_would_stall(result_type: &Type, stages: &[FuseStage]) -> bool {
    fn carries_float(ty: &Type) -> bool {
        match ty {
            Type::Float32 | Type::Float64 => true,
            Type::Object { fields, .. } => fields.values().any(carries_float),
            Type::Union(members) | Type::FixedArray(members) => members.iter().any(carries_float),
            _ => false,
        }
    }
    let skips = stages.iter().any(|stage| match stage {
        FuseStage::Map { .. } => false,
        FuseStage::Filter { .. } => true,
        FuseStage::FlatMap { body, .. } => {
            !matches!(peel_list_coerce(body), TypedExpr::MakeArray { elements, .. } if !elements.is_empty())
        }
    });
    skips && carries_float(result_type)
}

/// True when a fused chain contains a FlatMap stage — it must lower via the CPS engine
/// (`emit_flatmap_chain`), since a FlatMap wraps the rest of the pipeline in an inner loop rather than
/// transforming the carried value in place. A flatMap-FREE chain keeps the original linear
/// `apply_fuse_stages`/`emit_fused_loop` lowering byte-identically.
pub(crate) fn chain_has_flatmap(stages: &[FuseStage]) -> bool {
    stages.iter().any(|s| matches!(s, FuseStage::FlatMap { .. }))
}

/// The combinator base name of a (possibly monomorphized) symbol: strip a `$…` monomorph suffix and
/// a leading `std_iter_`/`std_array_` module prefix, returning the bare export name. Used to detect a
/// `flatMap` specialization (`flatMap`, `flatMap$Int32_…`, `std_iter_flatMap`). Returns the matched
/// canonical name for the names the fusion engine cares about, else None.
pub(crate) fn combinator_base_name(sym: &str) -> Option<&'static str> {
    let base = sym.split('$').next().unwrap_or(sym);
    let base = base.rsplit('_').next().unwrap_or(base);
    match base {
        "flatMap" => Some("flatMap"),
        "flatten" => Some("flatten"),
        "some" => Some("some"),
        "every" => Some("every"),
        "find" => Some("find"),
        "minBy" => Some("minBy"),
        "maxBy" => Some("maxBy"),
        "zip" => Some("zip"),
        "zipWith" => Some("zipWith"),
        "append" => Some("append"),
        "prepend" => Some("prepend"),
        "concat" => Some("concat"),
        "sliding" => Some("sliding"),
        "chunk" => Some("chunk"),
        "take" => Some("take"),
        "drop" => Some("drop"),
        "slice" => Some("slice"),
        "reverse" => Some("reverse"),
        "indexOf" => Some("indexOf"),
        "findIndex" => Some("findIndex"),
        "findLastIndex" => Some("findLastIndex"),
        _ => None,
    }
}

/// The module whose export a specialisation must come from to be tagged as [`combinator_base_name`].
pub(crate) fn combinator_origin(base: &str) -> &'static str {
    let array = ["zip", "append", "prepend", "chunk", "slice", "reverse", "indexOf", "findIndex", "findLastIndex", "minBy", "maxBy"];
    if array.contains(&base) { "std/array" } else { "std/iter" }
}

/// Resolve `expr` to a combinator NAME ("map"/"filter"/"reduce"/"for"/"range"/"flatMap"/...) when it
/// is a direct call to one (via an intrinsic slot, an imported stdlib export, or — for `flatMap`, a
/// genuine generic with no intrinsic — a monomorphized top-level spec tagged in `combinator_spec_slots`);
/// else None.
pub(crate) fn combinator_callee_name(expr: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<&'static str> {
    let TypedExpr::Call { func, args, .. } = expr else { return None };
    let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return None };
    // A monomorphized `flatMap` spec resolves via `global_fn_slots`, not an intrinsic/import slot.
    if let Some(name) = ctx.combinator_spec_slots.get(slot) {
        return Some(name);
    }
    let trailing = if let Some(intr) = builder.intrinsic_slots.get(slot) {
        intr.strip_prefix("lin_").unwrap_or(intr)
    } else if let Some((sym, _)) = ctx.import_fn_slots.get(slot) {
        // Strip the ADR-014 overload / monomorph suffix (`$Int32_…`) before the trailing-name
        // match, else an overloaded combinator import (`range`, `while`) is missed and its
        // fusion-chain stage is not recognised.
        sym.split('$').next().unwrap_or(sym).rsplit('_').next()?
    } else {
        return None;
    };
    Some(match trailing {
        "map" => "map",
        "filter" => "filter",
        "reduce" => "reduce",
        "for" => "for",
        // `while` has a condition-only 1-arg overload `(f: () => Boolean)` (ADR-038). Only
        // treat this slot as the ITERABLE combinator when ≥2 args are present (iterable + pred);
        // a 1-arg call is a plain Lin function call into the stdlib 1-arg overload body and must
        // NOT be routed to `lower_while`, which unconditionally reads `args[1]`.
        "while" if args.len() >= 2 => "while",
        "range" => "range",
        "flatMap" => "flatMap",
        "flatten" => "flatten",
        _ => return None,
    })
}

/// What the terminal callback of a chain may do that a stage could see, together with any `others`
/// the fused form would evaluate before the stages run (a `reduce`'s initial value).
pub(crate) fn terminal_effects(callback: &TypedExpr, others: &[&TypedExpr], builder: &FuncBuilder, ctx: &LowerCtx) -> Effects {
    let mut effects = match inlinable_local_fn(callback, builder, ctx) {
        Some((params, body)) => ctx.effects.of_body(&params, &body),
        None => ctx.effects.of_body(&[], &TypedExpr::Call {
            func: Box::new(callback.clone()),
            args: Vec::new(),
            result_type: Type::Null,
            is_tail: false,
            partial: false,
            span: callback.span(),
        }),
    };
    for other in others {
        effects.union(&ctx.effects.of_body(&[], other));
    }
    effects
}

/// The effects of one stage, whose inner lists (for a `flatMap` returning existing ones) are read while
/// the later steps run.
pub(crate) fn stage_effects(params: &[TypedParam], body: &TypedExpr, is_flat_map: bool, ctx: &LowerCtx) -> Effects {
    let mut effects = ctx.effects.of_body(params, body);
    if is_flat_map && spliced_len(body).is_none() {
        effects.also_reads_lists();
    }
    effects
}

/// True when `source` is a list no callback can reach: a range, a literal, or a stage's new result.
fn is_fresh_source(source: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    matches!(source, TypedExpr::MakeArray { .. })
        || matches!(combinator_callee_name(source, builder, ctx), Some("map" | "filter" | "flatMap" | "range" | "zip"))
}

/// Peel a chain of FUSIBLE map/filter/flatMap stages off a terminal's receiver `recv`, returning the
/// base source + the stages in SOURCE ORDER. Stops at the first non-fusible stage (a non-literal
/// lambda, a heap/non-scalar map output, a Stream receiver, wrong arity), returning THAT stage's call
/// as the `base`. A stage is also a barrier when running it interleaved with the steps after it could
/// be told apart from running it to completion first (`lower/effects.rs`); `terminal` is what those
/// steps start from.
///
/// BARRIER SPLITS, NOT KILLS (Wave D): a mid-chain unfusable stage does NOT de-fuse the whole chain.
/// The stages peeled BELOW the barrier (downstream) are kept and fused into the terminal; the `base`
/// returned is the barrier call itself, which the caller lowers via `lower_expr` — and that recurses
/// straight back into this terminal lowering, re-running `extract_fuse_chain` on the barrier's own
/// receiver. So the barrier materialises exactly ONE intermediate array between two FUSED runs (a
/// downstream pass over the barrier's output + an upstream pass producing it), never N unfused stages.
pub(crate) fn extract_fuse_chain<'a>(
    recv: &'a TypedExpr,
    terminal: &Effects,
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> (&'a TypedExpr, Vec<FuseStage>) {
    let mut stages: Vec<FuseStage> = Vec::new();
    // Each stage's call and effects, downstream first.
    let mut peeled: Vec<(&TypedExpr, Effects)> = Vec::new();
    let mut downstream = terminal.clone();
    let mut cur = peel_combinator_coerce(recv, builder, ctx);
    loop {
        let Some(name) = combinator_callee_name(cur, builder, ctx) else { break };
        let TypedExpr::Call { args, .. } = cur else { break };
        let is_map = name == "map";
        let is_filter = name == "filter";
        let is_flat_map = name == "flatMap";
        if (!is_map && !is_filter && !is_flat_map) || args.len() != 2 {
            break;
        }
        if matches!(args[0].ty(), Type::Stream(_)) {
            break;
        }
        let callback = if is_flat_map {
            super::named_callback::flatmap_callback(&args[1], &iter_elem_type(&args[0].ty()), builder, ctx)
        } else {
            inlinable_local_fn(&args[1], builder, ctx)
        };
        let Some((params, body)) = callback else { break };
        // Lowered by itself, over one reused window.
        if is_map && is_window_step(&args[0], &args[1], 0, &[], builder, ctx) {
            break;
        }
        let effects = stage_effects(&params, &body, is_flat_map, ctx);
        if effects.conflicts(&downstream) {
            break;
        }
        // REPR GATE (Step 8.1 widening — sound subset): fuse when the value FLOWING INTO this stage
        // has a representation whose per-element materialize-and-reclaim the fused loop's RC discipline
        // covers (`fuse_elem_repr_reclaimable`): an inline scalar (no RC), a SEALED-SCALAR record
        // (`free_combinator_sealed_elem` → `lin_sealed_release`), or a union/AnyVal box
        // (`free_combinator_elem_box_full`). This widens the original scalar-only gate to the
        // sealed-record sources the RAPTOR scan + any record-combinator code use, reusing the SAME
        // materialize-and-release the single-combinator path already trusts. A plain unsealed
        // `Str[]`/`Object[]` element (neither scalar, sealed, nor union) is NOT reclaimed by either
        // helper on the fused drop path, so it still bails to the per-stage lowering.
        let in_ty = iter_elem_type(&args[0].ty());
        if !fuse_elem_repr_reclaimable(&in_ty) {
            break;
        }
        let stage = if is_flat_map {
            // `flatMap(f)` where `f: (T, Int32) => U[]`. The lambda's RESULT is the inner `U[]`;
            // recover `U` from it. The inner element is read per inner-loop iteration by an
            // `Instruction::Index` materialize, subject to the SAME reclaim discipline as the source
            // element (`free_combinator_*`), so it must have a reclaimable repr — else bail.
            let (_, ret) = callback_signature(&args[1]);
            let inner_elem_ty = iter_elem_type(&ret);
            // The inner element is read per inner-loop iteration by an `Instruction::Index`
            // materialize, subject to the SAME reclaim discipline as the source element
            // (`free_combinator_*`), so its repr must be reclaimable — UNLESS it is `Never`, the
            // element type of an `[]`-only flatMap (`x => []`): the inner array is provably empty, so
            // the inner loop runs zero times and nothing is ever materialized to reclaim. Admitting
            // `Never` lets the empty-inner case fuse (and so reclaim its fresh empty `inner` array on
            // the fused drop path) rather than fall back to the per-stage path.
            if !matches!(inner_elem_ty, Type::Never) && !fuse_elem_repr_reclaimable(&inner_elem_ty) {
                break;
            }
            FuseStage::FlatMap { params: params.to_vec(), body: body.clone(), inner_elem_ty, append_to: None }
        } else if is_map {
            let (_, ret) = callback_signature(&args[1]);
            // A map's OUTPUT must be an inline scalar: it becomes the carried value into the next
            // stage / terminal. A scalar carries with no RC (the proven projection case
            // `t => t["dist"]`); a non-scalar map output would be a fresh heap value threaded through
            // further stages whose multi-stage carry RC is out of scope here (it works for a single
            // map-into-terminal via the alias guard + survivor release, but to keep the fuser's
            // invariant simple we require scalar map outputs — the dominant record-projection shape).
            if !is_inline_scalar(&ret) {
                break;
            }
            FuseStage::Map { params: params.to_vec(), body: body.clone(), out_elem_ty: ret }
        } else {
            FuseStage::Filter { params: params.to_vec(), body: body.clone() }
        };
        stages.push(stage);
        downstream.union(&effects);
        peeled.push((cur, effects));
        cur = peel_combinator_coerce(&args[0], builder, ctx);
    }
    // The fused loop reads its source while the later steps run: none of them may write a list it
    // could be.
    while !peeled.is_empty() && !is_fresh_source(cur, builder, ctx) {
        let mut rest = terminal.clone();
        for (_, effects) in &peeled[..peeled.len() - 1] {
            rest.union(effects);
        }
        if !rest.writes_lists() {
            break;
        }
        stages.pop();
        cur = peeled.pop().expect("a peeled stage").0;
    }
    // After peeling, the BASE source element must also have a reclaimable repr. If not, drop the
    // peeled stages so the terminal lowers its receiver via `lower_expr` (which recurses and re-fuses
    // any sub-chain). This is the BARRIER-AT-THE-BASE case: it splits at the base boundary exactly as
    // a mid-chain barrier splits — never an N-stage de-fusion. With the Wave-D heap-element widening
    // (`is_borrowed_heap_elem`) this now fires only for a genuinely non-reclaimable base (e.g. a raw
    // `Map` element), which combinator chains effectively never have (`values()`/`keys()` interpose a
    // fresh scalar/heap array), so it is close to dead in practice.
    if !fuse_elem_repr_reclaimable(&iter_elem_type(&cur.ty())) {
        stages.clear();
    }
    stages.reverse();
    (cur, stages)
}

/// See through a representation-changing `Coerce` that wraps a FUSIBLE combinator call. A generic
/// `std/iter` `map`/`filter` is typed `(T[]) -> T[]` / `(T[]) -> U[]` over a TYPEVAR element, so its
/// result is a BOXED `Object[]`; when bound at a concrete `Trip[]` annotation the checker inserts an
/// `Array(boxed) -> Array(packed-sealed)` projection `Coerce`. That projection exists ONLY to
/// materialize the intermediate per-stage array in the concrete repr — but a FUSED chain never builds
/// that intermediate (it reads elements straight from the base packed source and runs the terminal in
/// one pass). So for the purpose of chain extraction the Coerce is transparent: peel it to the inner
/// combinator call. Only peels an `Array -> Array` Coerce around a recognised combinator call (the
/// exact generic-combinator boundary); any other Coerce is left intact (the chain stops there).
pub(crate) fn peel_combinator_coerce<'a>(expr: &'a TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> &'a TypedExpr {
    if let TypedExpr::Coerce { expr: inner, from, to, .. } = expr {
        if matches!(from, Type::Array(_) | Type::Iterator(_))
            && matches!(to, Type::Array(_) | Type::Iterator(_))
            && combinator_callee_name(inner, builder, ctx).is_some()
        {
            return inner;
        }
    }
    expr
}

/// True when an element of type `ty`, materialized per-iteration by `Instruction::Index` in a fused
/// combinator loop, is correctly handled by the fused drop/consume discipline. Three reclaim classes,
/// each with a proven discipline at every consuming site (`free_combinator_*` / `fm_reclaim_elem`):
///   - an inline scalar (Int/Float/Bool) — no refcount, nothing to reclaim;
///   - a SEALED-SCALAR record — `Instruction::Index` materializes a fresh +1 packed struct,
///     reclaimed by `free_combinator_sealed_elem` (`lin_sealed_release`, heap-field-walking);
///   - a union/AnyVal box — a fresh +1 box, reclaimed (shell + retained inner) by
///     `free_combinator_elem_box_full`;
///   - a plain heap value (`Str`/`Array`/`Object`/`Iterator`) — `Instruction::Index` on an array
///     source lowers to `lin_array_get` + `unbox_ptr`, a BORROWED interior pointer with NO +1. So
///     there is nothing to reclaim: both `free_combinator_*` helpers (union-only / sealed-only) and
///     `fm_reclaim_elem` correctly NO-OP on it. The one hazard — a terminal that MOVES the borrowed
///     element into a result without taking its own reference — cannot arise in the linear fused
///     paths: every array-producing terminal there is gated to `is_inline_scalar(out_elem_ty)` (so a
///     filter-preserve / heap-map-output never fuses), and the `for`/`reduce` terminals consume by
///     reference. The flatMap CPS engine's terminals DO push the (borrowed) survivor, so they push
///     with `borrowed = is_borrowed_heap_elem(ty)` (retain into the result), mirroring the eager
///     `push(result, x)` retain exactly. (WAVE D: widened from the original scalar/sealed/union gate
///     so heap-element SOURCES and heap flatMap INNER arrays — `["a","b"].flatMap(s => [s, s])` — fuse.)
pub(crate) fn fuse_elem_repr_reclaimable(ty: &Type) -> bool {
    is_inline_scalar(ty) || is_sealed_scalar_repr(ty) || is_union_ty(ty) || is_borrowed_heap_elem(ty)
}

/// True when `ty` is a plain heap value (`Str`/`Array`/`Object`/`Iterator`) read from an array source
/// as a BORROWED interior pointer (no +1) by `Instruction::Index`. Such an element needs no reclaim
/// on a drop/consume path, but DOES need a retain when MOVED into a result array (a combinator that
/// pushes it must use `borrowed = true`, mirroring the eager `push`). Excludes sealed records (a
/// fresh +1 materialize) and unions (a fresh +1 box) — those take the dedicated reclaim helpers.
pub(crate) fn is_borrowed_heap_elem(ty: &Type) -> bool {
    !is_sealed_scalar_repr(ty) && !is_union_ty(ty) && is_heap_ty(ty)
}

/// Apply fused stages for a side-effecting terminal (a filter skip jumps to `skip_block`). Returns
/// the carried (value, type) on the keep path. Source-element reclaim: a map consuming the source
/// frees it; a filter drop frees it; a filter-only chain leaves it as the carried value for the
/// terminal to reclaim. `idx` is the source index; returns the index the terminal sees as well.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_fuse_stages(
    stages: &[FuseStage],
    mut elem: Temp,
    mut elem_ty: Type,
    _: &Type,
    idx: Temp,
    counters: &[Option<Temp>],
    skip_block: BlockId,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<(Temp, Type, Temp)> {
    for (pos, stage) in stages.iter().enumerate() {
        let idx = stage_index(counters, pos, idx, builder);
        match stage {
            FuseStage::Filter { params, body } => {
                let (pred_raw, pred_ty) =
                    inline_lambda_body(params, body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], builder, ctx);
                let keep = if matches!(pred_ty, Type::Bool) {
                    pred_raw
                } else {
                    let d = builder.alloc_temp(Type::Bool);
                    builder.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
                    d
                };
                let keep_block = builder.alloc_block("fuse_keep");
                let drop_block = builder.alloc_block("fuse_drop");
                builder.terminate(Terminator::CondJump { cond: keep, then_block: keep_block, else_block: drop_block });
                builder.switch_to(drop_block);
                builder.terminate(Terminator::Jump(skip_block));
                builder.switch_to(keep_block);
            }
            FuseStage::Map { params, body, out_elem_ty } => {
                let (mapped, mapped_ty) =
                    inline_lambda_body(params, body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], builder, ctx);
                elem = mapped;
                elem_ty = if matches!(mapped_ty, Type::TypeVar(_)) { out_elem_ty.clone() } else { mapped_ty };
            }
            // A flatMap-bearing chain is routed to the CPS engine (`emit_flatmap_fused_loop`) before
            // ever reaching the linear applier — see `chain_has_flatmap`. Unreachable here.
            FuseStage::FlatMap { .. } => unreachable!("flatMap chains use the CPS fusion engine"),
        }
    }
    let idx = stage_index(counters, stages.len(), idx, builder);
    Some((elem, elem_ty, idx))
}

/// The index the consumer at pipeline position `pos` of a linear fused loop receives: its own
/// count of the items that reach it where it has a counter, else the source index.
pub(crate) fn stage_index(counters: &[Option<Temp>], pos: usize, source_idx: Temp, builder: &mut FuncBuilder) -> Temp {
    if counters.get(pos).is_some_and(|c| c.is_some()) {
        fm_next_index(counters, pos, builder)
    } else {
        source_idx
    }
}

/// Counters for a linear (map/filter only) fused chain. A consumer needs one only when it takes an
/// index and a filter precedes it; everywhere else the source index is already its position.
pub(crate) fn linear_alloc_counters(
    stages: &[FuseStage],
    terminal_takes_index: bool,
    builder: &mut FuncBuilder,
) -> Vec<Option<Temp>> {
    let mut filtered = false;
    let mut needed = Vec::with_capacity(stages.len() + 1);
    for stage in stages {
        let (FuseStage::Map { params, body, .. }
        | FuseStage::Filter { params, body }
        | FuseStage::FlatMap { params, body, .. }) = stage;
        needed.push(filtered && takes_index(params, 1, body));
        filtered |= matches!(stage, FuseStage::Filter { .. });
    }
    needed.push(filtered && terminal_takes_index);
    needed.into_iter().map(|n| n.then(|| alloc_index_counter(builder))).collect()
}

/// Whether the callback reads the index parameter at `pos`. Its parameter count does not say:
/// the checker pads a literal lambda to the arity of the signature it is checked against.
pub(crate) fn takes_index(params: &[TypedParam], pos: usize, body: &TypedExpr) -> bool {
    params.get(pos).is_some_and(|p| expr_uses_slot(p.slot, body))
}

fn alloc_index_counter(builder: &mut FuncBuilder) -> Temp {
    let zero = builder.const_temp(Const::Int(0, Type::Int32));
    let cell = builder.alloc_temp(Type::TypeVar(u32::MAX));
    builder.emit(Instruction::MakeCell { dst: cell, init: zero, ty: Type::Int32, stack: false });
    cell
}

/// Drive a fused chain over a base SOURCE for a side-effecting terminal (`for`): an index loop whose
/// body reads the element, applies the stages, then runs `terminal` on the survivor. A filter skip
/// jumps to a per-iteration `fuse_cont` latch; the terminal path converges there. Reuses
/// `emit_index_loop` (back-edge patched to the CURRENT block = fuse_cont, the true latch).
pub(crate) fn emit_fused_loop<T>(
    source: LoopSource,
    iterable_ty: &Type,
    read_elem_ty: &Type,
    stages: &[FuseStage],
    terminal_takes_index: bool,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    mut terminal: T,
) where
    T: FnMut(Temp, Type, Temp, Temp, &Type, &mut FuncBuilder, &mut LowerCtx),
{
    let read_elem_ty = read_elem_ty.clone();
    let counters = linear_alloc_counters(stages, terminal_takes_index, builder);
    emit_index_loop(source, iterable_ty, &read_elem_ty, builder, ctx, |i, elem, b, c| {
        let cont = b.alloc_block("fuse_cont");
        let idx = narrow_loop_index(i, b);
        let src_elem = elem;
        let src_elem_ty = read_elem_ty.clone();
        if let Some((val, val_ty, idx)) =
            apply_fuse_stages(stages, elem, read_elem_ty.clone(), iterable_ty, idx, &counters, cont, b, c)
        {
            terminal(val, val_ty, idx, src_elem, &src_elem_ty, b, c);
        }
        if !b.is_current_block_terminated() {
            b.terminate(Terminator::Jump(cont));
        }
        b.switch_to(cont);
    });
    fm_free_counters(&counters, builder);
}

// ===========================================================================================
// FLATMAP-FUSION (Wave D) — a `flatMap` stage in a fused combinator chain. PUSH-model fusion makes
// flatMap a LOOP NEST, not a fusion barrier: the source is driven by an outer index loop; at a
// FlatMap stage we evaluate `inner = f(elem, idx)` (a fresh `U[]`) and run ALL downstream stages +
// the terminal once per inner element in an INNER index loop. No intermediate per-stage array is
// built (beyond the flatMap's own `inner`, which the language semantics already materialize).
//
// A chain that contains a FlatMap stage lowers via the recursive CPS engine `fm_process` below
// (single-ownership reclaim at each stage's consuming site); a flatMap-FREE chain keeps the original
// linear `apply_fuse_stages`/`emit_fused_loop` lowering BYTE-IDENTICALLY (Wave D adds a stage; it does
// not touch the others). The terminal is supplied as a `&mut dyn FnMut` callback so the SAME engine
// drives `for`/`map`/`filter`/`reduce` terminals.
//
// OWNERSHIP (the RC crux — this fuser has a leak history): `fm_process` CONSUMES the element it is
// handed. On the DROP path (a filter predicate is false) it reclaims the element; on the MAP path it
// reclaims the (now-superseded) input element and threads the fresh map output downstream; on the
// PASS-THROUGH path the element flows downstream and the eventual terminal reclaims it. Reclaim is the
// SAME discipline the single-combinator/linear-fused paths trust — `free_combinator_elem_box_full`
// (union/AnyVal shell+inner) + `free_combinator_sealed_elem` (sealed struct) — a NO-OP for an inline
// scalar. The flatMap's `inner` array is a fresh owned `U[]` released after its inner loop completes.
// Each inner element is a fresh `Index` materialize gated to a reclaimable repr (scalar/sealed/union),
// reclaimed identically to a source element. No alias-tracking is needed because a map stage's output
// is always a fresh SCALAR (gated in `extract_fuse_chain`), so the reclaim of the threaded element at
// its single consuming site never targets a stale/aliased reference (the `map.filter` double-free the
// linear path guards with `src_alive` cannot arise — the reclaim follows the live value, not `src`).

/// The position-indexed output counter for the consumer at pipeline `pos`. Downstream of a flatMap or
/// a filter, the index a stage's lambda receives is the OUTPUT-stream position at that stage (the
/// number of elements delivered to it so far), NOT the source index — matching the eager
/// `arr.flatMap(f).map((y,i)=>…)` semantics where `map` sees the flattened array's positions. Each
/// such counter is a loop-invariant `Int32` heap cell (allocated ONCE before the outer loop, init 0),
/// incremented per element ARRIVING at that position. `None` when that position's lambda is 1-arg (no
/// index used) — then no cell is allocated and no per-element increment is emitted.
pub(crate) fn fm_next_index(counters: &[Option<Temp>], pos: usize, builder: &mut FuncBuilder) -> Temp {
    match counters.get(pos).and_then(|c| *c) {
        Some(cell) => {
            let cur = builder.alloc_temp(Type::Int32);
            builder.emit(Instruction::CellGet { dst: cur, cell, ty: Type::Int32 });
            let one = builder.const_temp(Const::Int(1, Type::Int32));
            let nxt = builder.alloc_temp(Type::Int32);
            builder.emit(Instruction::Binary {
                dst: nxt, op: BinOp::Add, lhs: cur, rhs: one, operand_ty: Type::Int32, ty: Type::Int32,
            });
            builder.emit(Instruction::CellSet { cell, value: nxt, ty: Type::Int32 });
            cur
        }
        // 1-arg consumer at this position — the index is never read; a constant is harmless.
        None => builder.const_temp(Const::Int(0, Type::Int32)),
    }
}

/// Recursive CPS engine for a flatMap-bearing fused chain. Processes `stages[0]` over the carried
/// `elem` (with output index `idx`), then recurses on `stages[1..]`; an empty `stages` runs the
/// terminal. CONSUMES `elem` (see the module note). `pos` is the pipeline position of `stages[0]`
/// (0 = source); `counters[p]` feeds position `p`'s output index. `skip_block` is the latch of the
/// INNERMOST loop currently in scope — a filter drop jumps there (skipping to the next element of
/// whatever loop this stage runs in: the source loop for a pre-flatMap stage, an inner loop for a
/// post-flatMap stage).
#[allow(clippy::too_many_arguments)]
pub(crate) fn fm_process(
    stages: &[FuseStage],
    elem: Temp,
    elem_ty: Type,
    idx: Temp,
    counters: &[Option<Temp>],
    pos: usize,
    skip_block: BlockId,
    terminal: &mut dyn FnMut(Temp, Type, Temp, &mut FuncBuilder, &mut LowerCtx),
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) {
    let Some(stage) = stages.first() else {
        // Terminal: the terminal callback consumes `elem` (push/fold/side-effect + its own reclaim).
        terminal(elem, elem_ty, idx, builder, ctx);
        return;
    };
    match stage {
        FuseStage::Filter { params, body } => {
            let (pred_raw, pred_ty) =
                inline_lambda_body(params, body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], builder, ctx);
            let keep = if matches!(pred_ty, Type::Bool) {
                pred_raw
            } else {
                let d = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
                d
            };
            let keep_block = builder.alloc_block("fm_keep");
            let drop_block = builder.alloc_block("fm_drop");
            builder.terminate(Terminator::CondJump { cond: keep, then_block: keep_block, else_block: drop_block });
            // DROP: reclaim the element, jump to this loop's latch.
            builder.switch_to(drop_block);
            builder.terminate(Terminator::Jump(skip_block));
            // KEEP: pass the (unchanged, still-owned) element downstream at the next position.
            builder.switch_to(keep_block);
            let next_idx = fm_next_index(counters, pos + 1, builder);
            fm_process(&stages[1..], elem, elem_ty, next_idx, counters, pos + 1, skip_block, terminal, builder, ctx);
        }
        FuseStage::Map { params, body, out_elem_ty } => {
            let (mapped, mapped_ty) =
                inline_lambda_body(params, body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], builder, ctx);
            let next_ty = if matches!(mapped_ty, Type::TypeVar(_)) { out_elem_ty.clone() } else { mapped_ty };
            let next_idx = fm_next_index(counters, pos + 1, builder);
            fm_process(&stages[1..], mapped, next_ty, next_idx, counters, pos + 1, skip_block, terminal, builder, ctx);
        }
        FuseStage::FlatMap { params, body, inner_elem_ty, .. } if splices_first(stages) => {
            bind_inline_params(params, &[(elem, elem_ty), (idx, Type::Int32)], builder);
            fm_splice(body, inner_elem_ty, &stages[1..], counters, pos + 1, terminal, builder, ctx);
        }
        FuseStage::FlatMap { params, body, inner_elem_ty, append_to }
            if matches!(peel_list_coerce(body), TypedExpr::Block { stmts, .. } if !stmts.is_empty()) && !has_return(body) =>
        {
            // The block's own bindings come first, so that the steps which make its list can be
            // read where they are written.
            let TypedExpr::Block { stmts, expr, .. } = peel_list_coerce(body) else { unreachable!() };
            bind_inline_params(params, &[(elem, elem_ty.clone()), (idx, Type::Int32)], builder);
            let mut inner = vec![FuseStage::FlatMap {
                params: Vec::new(),
                body: (**expr).clone(),
                inner_elem_ty: inner_elem_ty.clone(),
                append_to: append_to.clone(),
            }];
            inner.extend_from_slice(&stages[1..]);
            super::expr::lower_block_around(stmts, expr, builder, ctx, |builder, ctx| {
                fm_process(&inner, elem, elem_ty.clone(), idx, counters, pos, skip_block, terminal, builder, ctx);
                None
            });
        }
        FuseStage::FlatMap { params, body, inner_elem_ty, append_to } => {
            // A list which is only appended is not built: the callback's steps write to the result.
            if let Some((out, into)) = append_to {
                bind_inline_params(params, &[(elem, elem_ty.clone()), (idx, Type::Int32)], builder);
                if super::written::writable(body, into, builder, ctx) {
                    super::written::write(body, *out, into, builder, ctx);
                    return;
                }
            }
            if let Some(view) = crate::lower::joined_ranges::list_view(body, builder, ctx) {
                bind_inline_params(params, &[(elem, elem_ty), (idx, Type::Int32)], builder);
                let inner_pos = pos + 1;
                view.run(builder, ctx, &mut |value, value_ty, b, c, cont| {
                    let inner_idx = fm_next_index(counters, inner_pos, b);
                    fm_process(&stages[1..], value, value_ty, inner_idx, counters, inner_pos, cont, terminal, b, c);
                });
                return;
            }
            // Evaluate `inner = f(elem, idx)` — a fresh, fully-owned `U[]`.
            let (inner, inner_arr_ty) =
                inline_lambda_body(params, body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], builder, ctx);
            // Read the inner element at the inner array's PROVABLE repr (a `[x, x*2]` literal is a flat
            // scalar buffer; anything else reads tagged — sound for both). Reclaim uses that same type.
            let inner_read_ty = combinator_read_elem_ty(body, builder, ctx);
            let inner_read_ty = checked_elem_ty(inner, &inner_arr_ty, inner_read_ty, builder);
            let _ = inner_elem_ty; // the gate type; `inner_read_ty` is the read/reclaim repr.
            let rest = &stages[1..];
            let inner_pos = pos + 1;
            let done = append_to.as_ref().and_then(|(out, into)| bulk_append::offer_whole(into, inner, &inner_arr_ty, builder, ctx, |_, _| *out));
            // INNER LOOP over `inner`: run the downstream stages + terminal once per inner element.
            emit_index_loop(LoopSource::Values(inner), &inner_arr_ty, &inner_read_ty, builder, ctx, |_j, ielem, b, c| {
                // A per-inner-element continuation: a downstream filter drop jumps HERE (the inner
                // loop's latch), not the source loop's latch. Mirrors `emit_fused_loop`'s `cont`.
                let cont = b.alloc_block("fm_inner_cont");
                let inner_idx = fm_next_index(counters, inner_pos, b);
                fm_process(rest, ielem, inner_read_ty.clone(), inner_idx, counters, inner_pos, cont, terminal, b, c);
                if !b.is_current_block_terminated() {
                    b.terminate(Terminator::Jump(cont));
                }
                b.switch_to(cont);
            });
            if let Some(done) = done {
                builder.terminate(Terminator::Jump(done));
                builder.switch_to(done);
            }
            // The inner array is fully consumed — release the fresh +1 owned `U[]`.
        }
    }
}

/// Allocate the per-position output-index counter cells for a flatMap chain. A cell is allocated for
/// position `p` (1..=stages.len(), the terminal at `stages.len()`) ONLY when that position's consumer
/// lambda declares ≥2 params (so it actually reads an index) — otherwise `None` (no cell, no
/// per-element increment). Position 0 (the source-driven stage) always uses the raw source index.
/// Returns a vec indexed by position (length `stages.len()+1`); index 0 is always `None`.
pub(crate) fn fm_alloc_counters(
    stages: &[FuseStage],
    terminal_param_count: usize,
    builder: &mut FuncBuilder,
) -> Vec<Option<Temp>> {
    let n = stages.len();
    let mut counters: Vec<Option<Temp>> = Vec::with_capacity(n + 1);
    counters.push(None); // position 0: source index (no counter cell)
    for p in 1..=n {
        // The consumer at position `p` is `stages[p]` (a fuse stage) or, at `p == n`, the terminal.
        let param_count = if p < n {
            match &stages[p] {
                FuseStage::Map { params, .. }
                | FuseStage::Filter { params, .. }
                | FuseStage::FlatMap { params, .. } => params.len(),
            }
        } else {
            terminal_param_count
        };
        counters.push((param_count >= 2).then(|| alloc_index_counter(builder)));
    }
    counters
}

/// Free the counter cells allocated by `fm_alloc_counters` (plain `Int32` cells — `FreeCell` just
/// reclaims the allocation, no value release). Called after the outer loop completes.
pub(crate) fn fm_free_counters(counters: &[Option<Temp>], builder: &mut FuncBuilder) {
    for cell in counters.iter().flatten() {
        builder.emit(Instruction::FreeCell { cell: *cell, ty: Type::Int32, stack: false });
    }
}

/// Drive a flatMap-bearing fused chain over `base` (the source) with a terminal callback. Allocates
/// the output-index counters, runs the source index loop, and recurses through `fm_process` per source
/// element. `terminal(survivor, ty, out_idx)` is invoked at the leaf of the pipeline for each
/// surviving element (and CONSUMES it — see the module note).
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_flatmap_fused_loop<T>(
    iterable: Temp,
    iterable_ty: &Type,
    read_elem_ty: &Type,
    stages: &[FuseStage],
    terminal_param_count: usize,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    mut terminal: T,
) where
    T: FnMut(Temp, Type, Temp, &mut FuncBuilder, &mut LowerCtx),
{
    let counters = fm_alloc_counters(stages, terminal_param_count, builder);
    let read_elem_ty = checked_elem_ty(iterable, iterable_ty, read_elem_ty.clone(), builder);
    {
        let counters = &counters;
        let stages = &stages;
        let term: &mut dyn FnMut(Temp, Type, Temp, &mut FuncBuilder, &mut LowerCtx) = &mut terminal;
        emit_index_loop(LoopSource::Values(iterable), iterable_ty, &read_elem_ty, builder, ctx, |i, elem, b, c| {
            let cont = b.alloc_block("fm_src_cont");
            let idx = narrow_loop_index(i, b);
            fm_process(stages, elem, read_elem_ty.clone(), idx, counters, 0, cont, term, b, c);
            if !b.is_current_block_terminated() {
                b.terminate(Terminator::Jump(cont));
            }
            b.switch_to(cont);
        });
    }
    fm_free_counters(&counters, builder);
}

/// Path-8-B devirtualization: when a combinator callback is a BARE reference to a statically-known
/// function (a top-level `val f = (…) => …` or an imported export), resolve the DIRECT call target
/// (`CallTarget::Direct(FuncId)` for a local fn, `CallTarget::Named(sym)` for an import) so the
/// per-element call can be emitted as a direct/named call to the function's NATIVE signature —
/// skipping the heap closure shell + boxed-ABI wrapper + indirect dispatch the closure path emits.
///
/// Returns `(target, param_tys)` where `param_tys` are the callee's DECLARED parameter types (its
/// native signature), used to coerce the loop's element/index args to the native representation.
/// Returns `None` for any non-bare callback (a literal lambda or a stored/passed `Function` value).
pub(crate) fn bare_fn_call_target(
    expr: &TypedExpr,
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> Option<(CallTarget, Vec<Type>)> {
    let TypedExpr::LocalGet { slot, .. } = expr else { return None };
    if builder.intrinsic_slots.contains_key(slot) {
        return None;
    }
    let (params, _) = callback_signature(expr);
    if let Some(&fid) = ctx.global_fn_slots.get(slot) {
        return Some((CallTarget::Direct(fid), params));
    }
    if let Some((sym, param_tys)) = ctx.import_fn_slots.get(slot) {
        if ctx.runtime_record_ret_slots.contains_key(slot) {
            crate::lower::runtime_ffi::reject_indirect_use(sym, "passed as a callback", expr.span());
        }
        let ptys = if param_tys.is_empty() { params } else { param_tys.clone() };
        return Some((CallTarget::Named(sym.clone()), ptys));
    }
    None
}

/// Devirtualized per-element call to a statically-known function (`bare_fn_call_target`): coerce
/// each supplied arg to the callee's native param representation and emit a DIRECT/NAMED `Call` —
/// no closure alloc, no boxed-ABI indirect dispatch. Truncates surplus args beyond param_tys.len().
fn call_body_direct(
    target: CallTarget,
    raw_args: &[(Temp, Type)],
    param_tys: &[Type],
    ret_ty: &Type,
    builder: &mut FuncBuilder,
) -> Temp {
    let n = param_tys.len();
    // Per-call arg scope: this runs inside a loop body with NO per-iteration scope of its own, so an
    // arg projection/box registered here (e.g. a boxed value projected into a `T | Null` param)
    // would otherwise be released in a block that does not dominate it (or leak per iteration).
    // Release them right after the Call instead.
    let mut arg_shell_boxes: Vec<Temp> = Vec::new();
    let call_args: Vec<Temp> = raw_args
        .iter()
        .take(n)
        .enumerate()
        .map(|(i, (t, ty))| {
            let arg = lower_coerce_arg(*t, ty, param_tys.get(i), builder);
            let boxed_scalar = matches!(param_tys.get(i), Some(p) if is_union_ty(p))
                && !is_union_ty(ty)
                && !is_rc_type(ty);
            if boxed_scalar {
                arg_shell_boxes.push(arg);
            }
            arg
        })
        .collect();
    let dst = builder.alloc_temp(ret_ty.clone());
    builder.emit(Instruction::Call {
        dst,
        callee: target,
        args: call_args,
        ret_ty: ret_ty.clone(),
    });
    dst
}

/// `for(iterable, body)` → index loop calling `body(elem)` for side effects; returns Null.
pub(crate) fn lower_for(args: &[TypedExpr], builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    if let Some(callback) = args.get(1).and_then(|f| super::swap::discarding_callback(f, ctx)) {
        let args = [args[0].clone(), callback];
        return scoped(builder, |b| lower_for_step(&args, b, ctx));
    }
    scoped(builder, |b| lower_for_step(args, b, ctx))
}

fn lower_for_step(args: &[TypedExpr], builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let iterable_ty = args[0].ty();
    // STREAM `.for(fn)` (Stage 5): a `for` over a Stream is driven by the runtime, not the
    // index-loop. EOF ends the loop normally (→ Null); the first read Error becomes the for-expr's
    // value (→ Error). So a stream `for` has result type `Null | Error`. The body closure ESCAPES
    // into the runtime call, so it is lowered as an ordinary (non-safe-ctx) closure value.
    if matches!(iterable_ty, Type::Stream(_)) {
        let stream = lower_expr(&args[0], builder, ctx);
        let body = lower_expr(&args[1], builder, ctx);
        let ret_ty = Type::Union(vec![Type::Null, lin_check::resolve::error_type()]);
        let dst = builder.alloc_temp(ret_ty.clone());
        builder.emit(Instruction::CallIntrinsic {
            dst,
            intrinsic: Intrinsic::StreamFor,
            args: vec![stream, body],
            ret_ty: ret_ty.clone(),
        });
        return dst;
    }
    if range_for_bounds(&args[0], builder, ctx).is_none() {
        if let Some(append) = bulk_append::match_append(Some(&args[0]), &args[1], ctx, builder) {
            return bulk_append::lower_list_append(append, builder, ctx, |b, c| {
                lower_for_each(args, b, c);
            });
        }
    }
    lower_for_each(args, builder, ctx)
}

/// `lower_for` over anything but a stream, pushing one element at a time where it pushes.
fn lower_for_each(args: &[TypedExpr], builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let iterable_ty = args[0].ty();
    let (param_tys, _) = callback_signature(&args[1]);
    // FUSED `range(a, b).for(f)`: when the receiver is a direct `range` call, drive a native i32
    // counter `i` in `[a, b)` and call the callback with `i` as the element — skipping the
    // materialized range array entirely (no `lin_range` alloc, no N pushes, no N `Index` reads,
    // and no iterator-handle leak). `range` is always eager + ordered, so this is observably
    // identical to iterating the array. The callback ABI / box-release sequence is UNCHANGED from
    // the generic path below (same boxed element, same return-box release, same shell reclaim), so
    // captured-`var` mutation and any callback return value behave exactly as before.
    if let Some((start_e, end_e, step_e)) = range_for_bounds(&args[0], builder, ctx) {
        return lower_range_for(start_e, end_e, step_e, &args[1], &param_tys, builder, ctx);
    }
    if let Some(zip) = match_zip_callback(&args[0], &args[1], 0, builder, ctx) {
        let lists = zip.lower_lists(builder, ctx);
        emit_index_loop_with_len(LoopSource::Values(lists.a), &lists.a_ty, &lists.a_elem_ty, lists.len, builder, ctx, |i, a, b, c| {
            let other = lists.b_elem(i, b);
            let idx = narrow_loop_index(i, b);
            let _ = inline_lambda_body(&zip.params, &zip.body,
                &[(a, lists.a_elem_ty.clone()), (other, lists.b_elem_ty.clone()), (idx, Type::Int32)], b, c);
        });
        return builder.const_temp(Const::Null);
    }
    // FUSED CHAIN (path-6 6a): base.map/filter chain into the `for` loop (no intermediate array).
    // Requires an inlinable side-effecting body lambda and at least one fusible stage; bails otherwise.
    if let Some((lam_params, lam_body)) = inlinable_local_fn(&args[1], builder, ctx) {
        let terminal = terminal_effects(&args[1], &[], builder, ctx);
        let (base, stages) = extract_fuse_chain(&args[0], &terminal, builder, ctx);
        if !stages.is_empty() {
            let lam_params = lam_params.to_vec();
            let lam_body = lam_body.clone();
            let base_ty = base.ty();
            let read_elem_ty = combinator_read_elem_ty(base, builder, ctx);
            // WAVE D: a flatMap-bearing chain lowers via the CPS engine (loop nest); the `for` body is
            // the terminal, run once per surviving (flattened) element and discarding its result.
            if chain_has_flatmap(&stages) {
                let list = lower_expr(base, builder, ctx);
                emit_flatmap_fused_loop(list, &base_ty, &read_elem_ty, &stages, lam_params.len(),
                    builder, ctx, |val, val_ty, idx, b, c| {
                        let _ =
                            inline_lambda_body(&lam_params, &lam_body, &[(val, val_ty.clone()), (idx, Type::Int32)], b, c);
                        // The `for` body never moves `val` into a result — fully reclaim the survivor.
                    });
                return builder.const_temp(Const::Null);
            }
            let iterable = LoopSource::lower(base, builder, ctx);
            emit_fused_loop(iterable, &base_ty, &read_elem_ty, &stages, takes_index(&lam_params, 1, &lam_body), builder, ctx,
                |val, val_ty, idx, _, _, b, c| {
                    let _ =
                        inline_lambda_body(&lam_params, &lam_body, &[(val, val_ty.clone()), (idx, Type::Int32)], b, c);
                });
            return builder.const_temp(Const::Null);
        }
    }
    // Read elements at the source's PROVABLE runtime representation: flat-scalar only when the
    // source is a provably-flat producer, else the tagged AnyVal read (sound for a `[]`+push array
    // mistyped as flat). See `combinator_read_elem_ty` (PERFORMANCE.md § Combinator inlining and fusion).
    if let Some((lam_params, lam_body)) = inlinable_local_fn(&args[1], builder, ctx) {
        if let Some(source) = window_source(&args[0], &args[1], 0, &[], false, builder, ctx) {
            let elem_ty = iter_elem_type(&iterable_ty);
            emit_index_loop(source, &iterable_ty, &elem_ty, builder, ctx, |i, elem, b, c| {
                let idx = narrow_loop_index(i, b);
                let _ = inline_lambda_body(&lam_params, &lam_body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], b, c);
            });
            return builder.const_temp(Const::Null);
        }
    }
    let read_elem_ty = combinator_read_elem_ty(&args[0], builder, ctx);
    let source = LoopSource::lower(&args[0], builder, ctx);

    // DEVIRTUALIZED FAST PATH (path-8-B): a BARE statically-known fn body (`xs.for(printIt)`) is
    // called DIRECTLY per element — no closure shell, no boxed-ABI wrapper, no per-element index
    // box, no indirect dispatch. `call_body_direct` coerces the element arg to the callee's native
    // param repr (the index arg too, when the callee declares it).
    if let Some((target, native_params)) = bare_fn_call_target(&args[1], builder, ctx) {
        let native_ret = match args[1].ty() {
            Type::Function { ret, .. } => *ret,
            _ => Type::Null,
        };
        let elem_ty = read_elem_ty.clone();
        emit_index_loop(source, &iterable_ty, &read_elem_ty, builder, ctx, |i, elem, b, _| {
            let idx = narrow_loop_index(i, b);
            let _ = call_body_direct(
                target.clone(), &[(elem, elem_ty.clone()), (idx, Type::Int32)], &native_params, &native_ret, b);
        });
        return builder.const_temp(Const::Null);
    }

    // INLINE FAST PATH (capturing-closure inline): a literal side-effecting lambda — capturing OR not —
    // is spliced into the loop body, its param bound to the element, with no closure alloc and no
    // per-element box ABI / indirect call. Captured slots resolve through the enclosing builder's
    // bindings (ADR-024 cell/global semantics preserved); the back-edge is patched latch-relative by
    // `emit_index_loop` even when the inlined body emits its own blocks (inner combinator / match / if).
    if let Some((lam_params, lam_body)) = inlinable_local_fn(&args[1], builder, ctx) {
        let lam_params = lam_params.to_vec();
        let lam_body = lam_body.clone();
        let elem_ty = read_elem_ty.clone();
        // PATH-1 in-place packed iteration: a packed sealed-scalar array source iterates over the
        // contiguous buffer with NO per-element materialize — the element param is bound to a
        // borrowed `(array, index)` view, and its `p["field"]` reads lower to const-offset loads
        // (`try_lower_packed_elem_field`). Gated to bodies that use the element ONLY for scalar
        // field reads (`elem_used_only_for_scalar_fields`): a whole-value use (passing `p` to a
        // call, storing it, comparing it) falls through to the generic materialize path below —
        // identical to today's boxed behaviour, so no correctness regression.
        if let Some(list) = source.list().filter(|_| is_sealed_scalar_array(&iterable_ty)
            && lam_params.first().map(|p| elem_view_eligible(p.slot, &lam_body, ctx)).unwrap_or(false))
        {
            let static_elem = iter_elem_type(&iterable_ty);
            emit_packed_index_loop(list, &iterable_ty, builder, ctx, |i, array, b, c| {
                let idx = narrow_loop_index(i, b);
                let _ = inline_lambda_body_packed_view(
                    &lam_params, &lam_body, array, i, &static_elem, idx, b, c);
            });
            return builder.const_temp(Const::Null);
        }
        emit_index_loop(source, &iterable_ty, &read_elem_ty, builder, ctx, |i, elem, b, c| {
            // Optional 0-based SOURCE index; narrowed Int64→Int32. `inline_lambda_body` binds by the
            // lambda's OWN param count, so a 1-param `x => …` simply ignores this surplus arg.
            let idx = narrow_loop_index(i, b);
            let _ =
                inline_lambda_body(&lam_params, &lam_body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], b, c);
            // `for` discards the body result; release it if it owns a heap value (no-op for a scalar).
            // ELEMENT-BOX RC: a union/AnyVal source read (`lin_array_get_tagged`) allocated a fresh +1
            // element box (shell + a retained inner). A side-effecting `for` body NEVER moves the
            // element into a result (no `push`/`set` of `elem` itself — those are `map`/`filter`/the
            // body's own owned values), so the element box is genuinely dropped: FULLY release it
            // (shell + inner) exactly as the filter-SKIP path does, else every element's inner leaks.
            // No-op for a flat-scalar read (no box was allocated).
            // A PACKED sealed-array source materialized a fresh +1 element struct; the body read a copy
            // out of it (side effect), so release it or it leaks per iteration.
        });
        return builder.const_temp(Const::Null);
    }

    let body = lower_callback_in_safe_ctx(&args[1], builder, ctx);
    let elem_ty = read_elem_ty.clone();
    // The callback closure uses the uniform BOXED ABI: it ALWAYS returns a freshly-allocated,
    // independently-owned `TaggedVal*` (e.g. `lin_box_null()` for a void-ish body, `lin_box_int`
    // for an int result, or — for an assignment body like `acc = concat(...)` — its own owned +1
    // ref, now distinct from the cell/global's shell thanks to the clone-on-store above). `for`
    // discards that value, so we MUST call with a union ret_ty (forcing codegen to emit a
    // `call ptr` rather than a `call void` that silently drops the returned box) and then
    // tag-aware release it every iteration, inside the loop body before the back-edge — never
    // registered as scope-owned (that would release once AFTER the loop, leaking per-iteration).
    let boxed = Type::TypeVar(u32::MAX);
    emit_index_loop(source, &iterable_ty, &read_elem_ty, builder, ctx, |i, elem, b, _| {
        // The optional 0-based SOURCE index (`(item, i) => …`); narrowed Int64→Int32 and, WHEN the
        // callback actually declares it, BOXED in IR. The boxing matters for RC: the uniform closure
        // ABI takes every arg as a `TaggedVal*`, so codegen would otherwise box this `Int32` itself — a
        // fresh per-iteration box invisible to the IR and therefore never freed (the per-iteration
        // index-box leak, ASan-confirmed ~16 B/iter independent of source representation). Boxing here
        // makes it a tracked union temp that joins `elem_boxes` below and is reclaimed each iteration;
        // codegen sees an already-boxed ptr and passes it through (no double-box). When the callback
        // declares only `(item)` the index arg is truncated away by `call_body_closure_unbridged`,
        // so we leave it a raw `Int32` (no orphan box to leak) — it is never passed.
        let idx_raw = narrow_loop_index(i, b);
        let (idx, idx_ty) = if param_tys.len() >= 2 {
            (box_to_json(idx_raw, &Type::Int32, b), Type::TypeVar(u32::MAX))
        } else {
            (idx_raw, Type::Int32)
        };
        call_body_closure_unbridged(body, &[(elem, elem_ty.clone()), (idx, idx_ty)], &param_tys, &boxed, b);
        // A PACKED sealed-array source materialized a fresh +1 element struct each iteration; `for`
        // discards it (a side-effecting body never moves the struct out), so release it or it leaks.
    });
    builder.const_temp(Const::Null)
}

/// The label of the header of a `range` loop over one row of a table of offsets
/// (`range(starts[k], starts[k + 1])`). Such a loop usually runs a few times, so codegen does not
/// split it into the loops which run without bounds checks: entering those costs more than the
/// checks do.
pub const ROW_LOOP_HEADER: &str = "range_row_header";

/// Whether `start` and `end` are two neighbouring elements of one list.
fn is_table_row(start: &TypedExpr, end: &TypedExpr) -> bool {
    let (TypedExpr::Index { object: from, key: k, .. }, TypedExpr::Index { object: to, key: next, .. }) = (start, end) else {
        return false;
    };
    let TypedExpr::BinaryOp { left, op: lin_parse::ast::BinOp::Add, right, .. } = &**next else { return false };
    matches!(**right, TypedExpr::IntLit(1, ..)) && same_value_path(from, to) && same_value_path(k, left)
}

/// Whether two expressions name the same variable, or the same field or element of one.
fn same_value_path(a: &TypedExpr, b: &TypedExpr) -> bool {
    match (a, b) {
        (TypedExpr::LocalGet { slot: a, .. }, TypedExpr::LocalGet { slot: b, .. }) => a == b,
        (TypedExpr::FieldGet { object: a, field: f, .. }, TypedExpr::FieldGet { object: b, field: g, .. }) => f == g && same_value_path(a, b),
        (TypedExpr::Index { object: a, key: k, .. }, TypedExpr::Index { object: b, key: l, .. }) => same_value_path(a, b) && same_value_path(k, l),
        (TypedExpr::StringLit(a, ..), TypedExpr::StringLit(b, ..)) => a == b,
        _ => false,
    }
}

/// Fused lowering for `range(start, end).for(body)`: an i32 counted loop
/// `for (i = start; i < end; i++) body(i)` that calls the callback directly with the counter as the
/// element — no materialized range array, no per-element `Index`/`lin_array_get_tagged`. The element
/// is an unboxed `Int32` (the counter); `call_body_closure_unbridged` boxes it for the callback
/// ABI exactly as the generic `for` does over a flat-i32 source, and the per-iteration release /
/// shell-reclaim sequence is byte-for-byte the generic-path logic — so RC behaviour (captured-`var`
/// mutation, callback-return discard) is identical.
pub(crate) fn lower_range_for(
    start_e: &TypedExpr,
    end_e: &TypedExpr,
    step_e: Option<&TypedExpr>,
    callback: &TypedExpr,
    param_tys: &[Type],
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    // Bounds (and optional step) drive a native i32 counter; coerce to Int32 (mirrors `lower_range`).
    let start_raw = lower_expr(start_e, builder, ctx);
    let end_raw = lower_expr(end_e, builder, ctx);
    let start = coerce_scalar_exact(start_raw, &start_e.ty(), &Type::Int32, builder);
    let end = coerce_scalar_exact(end_raw, &end_e.ty(), &Type::Int32, builder);
    // A loop which only pushes a part of a list is first offered to the runtime.
    let appended = match bulk_append::match_append(None, callback, ctx, builder) {
        Some(append) if step_e.is_none() => {
            let from = coerce_scalar_exact(start, &Type::Int32, &Type::Int64, builder);
            let to = coerce_scalar_exact(end, &Type::Int32, &Type::Int64, builder);
            Some(bulk_append::emit_guard(from, to, builder, ctx, |b, c| {
                (lower_expr(append.target, b, c), lower_expr(append.source, b, c))
            }))
        }
        _ => None,
    };
    let step = step_e.map(|se| {
        let step_raw = lower_expr(se, builder, ctx);
        coerce_scalar_exact(step_raw, &se.ty(), &Type::Int32, builder)
    });

    // A step of 0 is a runtime fault, checked once before the loop; a nonzero constant step folds it away.
    if let Some(step_val) = step {
        let nonzero_literal = matches!(step_e, Some(TypedExpr::IntLit(v, _, _)) if *v as i32 != 0);
        if !nonzero_literal {
            let zero = builder.const_temp(Const::Int(0, Type::Int32));
            let is_zero = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Binary {
                dst: is_zero, op: BinOp::Eq, lhs: step_val, rhs: zero,
                operand_ty: Type::Int32, ty: Type::Bool,
            });
            let fault_block = builder.alloc_block("range_step_zero");
            let ok_block = builder.alloc_block("range_step_ok");
            builder.terminate(Terminator::CondJump { cond: is_zero, then_block: fault_block, else_block: ok_block });
            builder.switch_to(fault_block);
            let msg = builder.const_temp(Const::Str("range: step must not be 0".to_string()));
            let fault_dst = builder.alloc_temp(Type::Null);
            builder.emit(Instruction::Call {
                dst: fault_dst, callee: CallTarget::Named("lin_type_fault".to_string()),
                args: vec![msg], ret_ty: Type::Null,
            });
            builder.terminate(Terminator::Unreachable);
            builder.switch_to(ok_block);
        }
    }

    let elem_ty = Type::Int32;
    let boxed = Type::TypeVar(u32::MAX);

    // INLINE FAST PATH (capturing-closure inline): a literal lambda callback — capturing OR not — is
    // spliced into the loop body. Its element param binds to the UNBOXED i32 counter; captured slots
    // resolve through the enclosing builder's slots/cell_slots/global_var_slots (the SAME bindings the
    // closure would have captured), so a captured `var` mutation hits the same shared global/cell —
    // ADR-024 intact. No closure alloc, no per-element box, no indirect call, no return-box release.
    let inline_lam = inlinable_local_fn(callback, builder, ctx);
    // Lower the (boxed) callback closure ONLY when we are NOT inlining — otherwise the closure value
    // is unused.
    let body = if inline_lam.is_none() {
        Some(lower_callback_in_safe_ctx(callback, builder, ctx))
    } else {
        None
    };

    // CK.1a: mark the range IV as non-negative when the start is a provably non-negative
    // constant literal. We check `start_raw` (the pre-coerce temp) because `coerce_to_slot_type`
    // returns it unchanged for the common Int32→Int32 case, and check `start` too (the coerced
    // result) in case they differ. Only the inline path (literal lambda) uses this: the indirect
    // call path boxes i through the generic closure ABI anyway.
    let start_is_nonneg = builder.temp_is_nonneg_int_const(start_raw)
        || builder.temp_is_nonneg_int_const(start);
    let ascending = match step_e {
        None => true,
        Some(TypedExpr::IntLit(v, _, _)) => *v as i32 > 0,
        Some(_) => false,
    };
    let trip_count = step.map(|step_val| stepped_range_len(start, end, step_val, builder));

    let preheader = builder.current_block;
    let header = builder.alloc_block(if step.is_none() && is_table_row(start_e, end_e) { ROW_LOOP_HEADER } else { "range_for_header" });
    let body_block = builder.alloc_block("range_for_body");
    let exit = builder.alloc_block("range_for_exit");

    let i = builder.alloc_temp(Type::Int32);
    let i_next = builder.alloc_temp(Type::Int32);
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(header);
    builder.emit(Instruction::Phi {
        dst: i,
        ty: Type::Int32,
        incomings: vec![(start, preheader), (i_next, body_block)],
    });
    let cond = builder.alloc_temp(Type::Bool);
    // A stepped loop counts its iterations: comparing the element with `end` would overflow near the
    // `Int32` limits. `k` is the position of the element.
    let counter = match trip_count {
        None => {
            builder.emit(Instruction::Binary {
                dst: cond, op: BinOp::Lt, lhs: i, rhs: end,
                operand_ty: Type::Int32, ty: Type::Bool,
            });
            None
        }
        Some(count) => {
            let zero = builder.const_temp(Const::Int(0, Type::Int64));
            let k = builder.alloc_temp(Type::Int64);
            let k_next = builder.alloc_temp(Type::Int64);
            builder.emit(Instruction::Phi {
                dst: k, ty: Type::Int64, incomings: vec![(zero, preheader), (k_next, body_block)],
            });
            builder.emit(Instruction::Binary {
                dst: cond, op: BinOp::Lt, lhs: k, rhs: count,
                operand_ty: Type::Int64, ty: Type::Bool,
            });
            Some((k, k_next))
        }
    };
    builder.terminate(Terminator::CondJump { cond, then_block: body_block, else_block: exit });

    builder.switch_to(body_block);
    if let Some((lam_params, lam_body)) = inline_lam {
        let lam_params = lam_params.to_vec();
        let lam_body = lam_body.clone();
        // CK.1a: register `i` as a non-negative range IV so `lower_expr` sets `nonneg: true`
        // on any `Index { key: i, ... }` inside the inlined body. This enables the
        // flat-array read path to skip the negative-wrap select, emitting the canonical
        // `0 <= i < len` IRCE-eligible bounds check. The signal is scoped to this inline
        // body: we remove it after the body is lowered.
        if start_is_nonneg && ascending {
            builder.nonneg_range_ivs.insert(i);
        }
        // Bind the element param (and optional index param) to the unboxed i32 counter, lower the body
        // inline, then discard its (owned) result. Captured slots are NOT rebound — they resolve to the
        // enclosing function's live bindings. `inline_lambda_body` binds by the lambda's OWN param count
        // (a 1-param `i => …` ignores the surplus index arg).
        let index = if lam_params.len() >= 2 { range_position(i, start, counter, builder) } else { i };
        let _ = inline_lambda_body(
            &lam_params, &lam_body, &[(i, elem_ty.clone()), (index, Type::Int32)], builder, ctx,
        );
        // Clean up: remove `i` from nonneg set after body inlining (its scope ends here).
        builder.nonneg_range_ivs.remove(&i);
    } else {
        let body = body.expect("non-inline range-for lowers the callback closure");
        // The callback receives the element and, optionally, its position. Box BOTH in IR up front: the uniform closure ABI takes every
        // arg as a `TaggedVal*`, so codegen would otherwise box each raw `Int32` itself — fresh
        // per-iteration boxes invisible to the IR and therefore never freed (the index-box leak; see
        // the generic `for` path). Boxing here makes them tracked union temps that join `elem_boxes`
        // and are reclaimed each iteration; codegen passes the already-boxed ptr through (no double-box).
        // The index is only boxed/passed when the callback declares it (else it is truncated away — no
        // orphan box to leak); the element box is always passed.
        let json = Type::TypeVar(u32::MAX);
        let elem_box = box_to_json(i, &Type::Int32, builder);
        let mut raw_args = vec![(elem_box, json.clone())];
        if param_tys.len() >= 2 {
            let index = range_position(i, start, counter, builder);
            raw_args.push((box_to_json(index, &Type::Int32, builder), json.clone()));
        }
        call_body_closure_unbridged(
            body, &raw_args, param_tys, &boxed, builder,
        );
    }
    // The inlined body may have switched basic blocks (an inner combinator / match / multi-branch if):
    // the increment + back-edge must originate from the CURRENT block (the true loop latch), and the
    // header phi's back-edge predecessor patched to it so SSA dominance holds (the spike's hang bug).
    let latch = builder.current_block;
    let increment = match step {
        None => builder.const_temp(Const::Int(1, Type::Int32)),
        Some(step_val) => step_val,
    };
    builder.emit(Instruction::Binary {
        dst: i_next, op: BinOp::Add, lhs: i, rhs: increment,
        operand_ty: Type::Int32, ty: Type::Int32,
    });
    if let Some((k, k_next)) = counter {
        let one = builder.const_temp(Const::Int(1, Type::Int64));
        builder.emit(Instruction::Binary {
            dst: k_next, op: BinOp::Add, lhs: k, rhs: one,
            operand_ty: Type::Int64, ty: Type::Int64,
        });
    }
    builder.terminate(Terminator::Jump(header));
    builder.patch_phi_incoming(header, i, body_block, latch);
    if let Some((k, _)) = counter {
        builder.patch_phi_incoming(header, k, body_block, latch);
    }

    builder.switch_to(exit);
    if let Some(done) = appended {
        builder.terminate(Terminator::Jump(done));
        builder.switch_to(done);
    }
    builder.const_temp(Const::Null)
}

/// The position of element `i` in a fused `range.for`.
fn range_position(i: Temp, start: Temp, counter: Option<(Temp, Temp)>, builder: &mut FuncBuilder) -> Temp {
    if let Some((k, _)) = counter {
        return narrow_loop_index(k, builder);
    }
    let position = builder.alloc_temp(Type::Int32);
    builder.emit(Instruction::Binary {
        dst: position, op: BinOp::Sub, lhs: i, rhs: start, operand_ty: Type::Int32, ty: Type::Int32,
    });
    position
}

/// How many elements `range(start, end, step)` holds, as an `Int64` that is zero or negative for an
/// empty range: `(end - start + step - sign(step)) / step`. `step` is not zero.
fn stepped_range_len(start: Temp, end: Temp, step: Temp, builder: &mut FuncBuilder) -> Temp {
    let [start, end, step] = [start, end, step].map(|t| {
        let dst = builder.alloc_temp(Type::Int64);
        builder.emit(Instruction::Coerce { dst, src: t, from_ty: Type::Int32, to_ty: Type::Int64 });
        dst
    });
    let int64 = |op: BinOp, lhs: Temp, rhs: Temp, builder: &mut FuncBuilder| {
        let dst = builder.alloc_temp(Type::Int64);
        builder.emit(Instruction::Binary { dst, op, lhs, rhs, operand_ty: Type::Int64, ty: Type::Int64 });
        dst
    };
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let one = builder.const_temp(Const::Int(1, Type::Int64));
    let minus_one = builder.const_temp(Const::Int(-1, Type::Int64));
    let negative = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary {
        dst: negative, op: BinOp::Lt, lhs: step, rhs: zero, operand_ty: Type::Int64, ty: Type::Bool,
    });
    let down = builder.alloc_block("range_step_down");
    let join = builder.alloc_block("range_step_sign");
    let preheader = builder.current_block;
    builder.terminate(Terminator::CondJump { cond: negative, then_block: down, else_block: join });
    builder.switch_to(down);
    builder.terminate(Terminator::Jump(join));
    builder.switch_to(join);
    let sign = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Phi { dst: sign, ty: Type::Int64, incomings: vec![(minus_one, down), (one, preheader)] });
    let span = int64(BinOp::Sub, end, start, builder);
    let reach = int64(BinOp::Add, span, step, builder);
    let numerator = int64(BinOp::Sub, reach, sign, builder);
    int64(BinOp::Div, numerator, step, builder)
}

/// `while(iterable, body)` → like `for`, but stops early when `body(elem)` returns false.
pub(crate) fn lower_while(args: &[TypedExpr], builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    if let Some(out) = lower_fused_search(Search::While, args, &Type::Null, builder, ctx) {
        return out;
    }
    let iterable_ty = args[0].ty();
    let (param_tys, _) = callback_signature(&args[1]);
    // Read at the source's PROVABLE representation (PERFORMANCE.md § Combinator inlining and fusion): tagged AnyVal read unless provably flat,
    // so a `[]`+push array mistyped as a flat `T[]` is read correctly (not as raw flat scalars).
    let read_elem_ty = combinator_read_elem_ty(&args[0], builder, ctx);
    let source = LoopSource::lower(&args[0], builder, ctx);

    // INLINE FAST PATH (mirrors `lower_for`): a literal predicate lambda — capturing OR not — is
    // spliced into the loop body, its param bound to the element, with no closure alloc and no
    // per-element box ABI / indirect call. The body's `Boolean` result drives the keep/stop split
    // directly: `true` continues, `false` (or exhaustion) exits. Captured slots resolve through the
    // enclosing builder's bindings (ADR-024). Unlike `for`/`map`/`filter`, `while` must EXIT early on
    // a false predicate, not just skip — so it drives `emit_combinator_loop` with `LoopFlow::ContinueIf`
    // (the helper wires the body's `keep` Bool into a `CondJump → latch / exit`).
    if let Some((lam_params, lam_body)) = inlinable_local_fn(&args[1], builder, ctx) {
        let lam_params = lam_params.to_vec();
        let lam_body = lam_body.clone();
        let elem_ty = read_elem_ty.clone();
        emit_combinator_loop(source, &iterable_ty, ElemAccess::Materialize(&elem_ty), builder, ctx,
            |i, elem, b, c| {
                // keep = body(elem, i) : Bool — `inline_lambda_body` binds by the lambda's OWN param
                // count, so a 1-param `x => …` ignores the surplus index arg.
                let idx = narrow_loop_index(i, b);
                let (pred_raw, pred_ty) =
                    inline_lambda_body(&lam_params, &lam_body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], b, c);
                // Coerce the predicate result to an i1 Bool (concrete-Bool body: no-op; an AnyVal/boxed-bool
                // body is unboxed via Coerce) — same as `lower_filter`'s inline path.
                let keep = if matches!(pred_ty, Type::Bool) {
                    pred_raw
                } else {
                    let d = b.alloc_temp(Type::Bool);
                    b.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
                    d
                };
                // FULLY reclaim the per-iteration element box (inner + shell): the predicate body never
                // moves the element into a result, so the box is genuinely dropped (no-op for a
                // flat-scalar read). Reclaimed BEFORE the keep/stop branch (both exits drop it), so it
                // runs once regardless of which way the branch goes; `keep` is an unboxed Bool and can
                // never alias the element box. A packed sealed-array source materialized a fresh
                // struct — release it too. (The inlined body may have switched blocks; this runs in
                // whatever block is now current, which the helper then `CondJump`s from.)
                LoopFlow::ContinueIf(keep)
            });
        return builder.const_temp(Const::Null);
    }

    // DEVIRTUALIZED FAST PATH (path-8-B generalized): a BARE statically-known predicate
    // (`xs.while(isValid)`) — call it DIRECTLY per element, no closure shell/indirect dispatch.
    let elem_ty = read_elem_ty;
    if let Some((target, native_params)) = bare_fn_call_target(&args[1], builder, ctx) {
        emit_combinator_loop(source, &iterable_ty, ElemAccess::Materialize(&elem_ty), builder, ctx,
            |i, elem, b, _| {
                let idx = narrow_loop_index(i, b);
                let keep = call_body_direct(
                    target.clone(), &[(elem, elem_ty.clone()), (idx, Type::Int32)],
                    &native_params, &Type::Bool, b);
                LoopFlow::ContinueIf(keep)
            });
        return builder.const_temp(Const::Null);
    }

    let body = lower_callback_in_safe_ctx(&args[1], builder, ctx);
    emit_combinator_loop(source, &iterable_ty, ElemAccess::Materialize(&elem_ty), builder, ctx,
        |i, elem, b, _| {
            // keep = body(elem, i) : Bool — continue only while true. `i` (the 0-based SOURCE index) is
            // narrowed Int64→Int32; truncated away when the callback declares only `(item)`.
            let idx = narrow_loop_index(i, b);
            let keep = call_body_closure_unbridged(body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], &param_tys, &Type::Bool, b);
            // A PACKED sealed-array source materialized a fresh +1 element struct; `while` discards it
            // (the predicate body never moves the struct out), so release it or it leaks per iteration.
            LoopFlow::ContinueIf(keep)
        });
    builder.const_temp(Const::Null)
}

/// Zero-arg `while(() => Boolean)` — condition-only loop. The callback takes no arguments and
/// returns `true` to continue, `false` to stop.
///
/// INLINE FAST PATH: when `callback` is an inlinable capturing lambda (or a stored lambda bound
/// via `inlinable_local_fn`), splice the body DIRECTLY into a `while_header → while_exit` loop
/// with no closure alloc, no per-iteration indirect call, no box/unbox ABI. The inlined body may
/// switch blocks (inner `if`/nested combinator); the back-edge `CondJump` is emitted from
/// whatever block the inlined body ends in, jumping back to `while_header` (true) or `while_exit`
/// (false). This replaces the `whileLoop` TCO path that previously allocated a closure each call
/// and dispatched it per iteration via `%ir_fnp(env)`.
///
/// Falls through to the stdlib call (`std_iter_while*`) when the callback is not inlinable —
/// guaranteeing a sound fallback for genuinely non-resolvable captures.
pub(crate) fn lower_zero_arg_while(
    callback: &TypedExpr,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let Some((lam_params, lam_body)) = inlinable_local_fn(callback, builder, ctx) else {
        return None;
    };
    let lam_params = lam_params.to_vec();
    let lam_body = lam_body.clone();

    let header = builder.alloc_block("while_header");
    let exit = builder.alloc_block("while_exit");
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(header);
    // Inline the zero-arg body. It takes no element params; pass an empty slice and let
    // `inline_lambda_body` bind none (the lambda declares zero params). The body result is
    // `Boolean` (the loop-continuation predicate).
    let (pred_raw, pred_ty) = inline_lambda_body(&lam_params, &lam_body, &[], builder, ctx);
    // Coerce to a concrete i1 Bool (an AnyVal/boxed-bool body is unboxed via Coerce; a concrete
    // Bool body is a no-op; same pattern as `lower_while` / `lower_filter` inline paths).
    let keep = if matches!(pred_ty, Type::Bool) {
        pred_raw
    } else {
        let d = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
        d
    };
    // The inlined body may have switched blocks. Emit the back-edge CondJump from CURRENT block
    // (the body's final block after all inner control flow) back to `header` (true) or to `exit`
    // (false). This is sound even when the body emits its own blocks (inner if/for/match) because
    // `inline_lambda_body` returns control at the merge/exit point of those inner constructs.
    builder.terminate(Terminator::CondJump { cond: keep, then_block: header, else_block: exit });

    builder.switch_to(exit);
    Some(builder.const_temp(Const::Null))
}

/// The `Bool` a search loop leaves with: `ran_out` from its `header`, `settled` from `decided`, where
/// the predicate answered.
fn search_result([ran_out, settled]: [Temp; 2], header: BlockId, decided: BlockId, builder: &mut FuncBuilder) -> Temp {
    let result = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Phi { dst: result, ty: Type::Bool, incomings: vec![(ran_out, header), (settled, decided)] });
    result
}

/// `some(iterable, predicate)` → `true` if any element satisfies predicate, `false` otherwise.
/// Short-circuits on the first match. Uses the same `smat_fd` direct-struct-pointer path as
/// `for`/`while` when the source is a sealed-ptr array — avoids per-element materialization.
pub(crate) fn lower_some(args: &[TypedExpr], builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    scoped(builder, |b| lower_some_step(args, b, ctx))
}

fn lower_some_step(args: &[TypedExpr], builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    if let Some(out) = lower_fused_search(Search::Some, args, &Type::Bool, builder, ctx) {
        return out;
    }
    let iterable_ty = args[0].ty();
    let (param_tys, _) = callback_signature(&args[1]);
    let read_elem_ty = combinator_read_elem_ty(&args[0], builder, ctx);
    let source = window_source(&args[0], &args[1], 0, &[], false, builder, ctx)
        .unwrap_or_else(|| LoopSource::lower(&args[0], builder, ctx));

    // DEVIRTUALIZED FAST PATH (path-8-B): a BARE statically-known predicate (`xs.some(isEven)`)
    // is called DIRECTLY per element — no closure shell / boxed-ABI / indirect dispatch.
    if let Some((target, native_params)) = bare_fn_call_target(&args[1], builder, ctx) {
        let elem_ty = read_elem_ty.clone();
        let len = source.len(&iterable_ty, builder);
        let zero = builder.const_temp(Const::Int(0, Type::Int64));
        let [false_val, true_val] = [false, true].map(|b| builder.const_temp(Const::Bool(b)));
        let preheader = builder.current_block;
        let header = builder.alloc_block("some_header");
        let body_block = builder.alloc_block("some_body");
        let latch = builder.alloc_block("some_latch");
        let exit = builder.alloc_block("some_exit");
        let i = builder.alloc_temp(Type::Int64);
        let i_next = builder.alloc_temp(Type::Int64);
        builder.terminate(Terminator::Jump(header));
        builder.switch_to(header);
        builder.emit(Instruction::Phi {
            dst: i, ty: Type::Int64, incomings: vec![(zero, preheader), (i_next, latch)],
        });
        let cond_len = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary {
            dst: cond_len, op: BinOp::Lt, lhs: i, rhs: len, operand_ty: Type::Int64, ty: Type::Bool,
        });
        builder.terminate(Terminator::CondJump { cond: cond_len, then_block: body_block, else_block: exit });
        builder.switch_to(body_block);
        let elem = source.elem(&iterable_ty, &elem_ty, i, builder);
        let idx = narrow_loop_index(i, builder);
        let pred = call_body_direct(target, &[(elem, elem_ty.clone()), (idx, Type::Int32)], &native_params, &Type::Bool, builder);
        let back_block = builder.current_block;
        builder.terminate(Terminator::CondJump { cond: pred, then_block: exit, else_block: latch });
        builder.switch_to(latch);
        let one = builder.const_temp(Const::Int(1, Type::Int64));
        builder.emit(Instruction::Binary {
            dst: i_next, op: BinOp::Add, lhs: i, rhs: one, operand_ty: Type::Int64, ty: Type::Int64,
        });
        builder.terminate(Terminator::Jump(header));
        builder.patch_phi_incoming(header, i, body_block, back_block);
        builder.switch_to(exit);
        return search_result([false_val, true_val], header, back_block, builder);
    }

    // INLINE FAST PATH: literal lambda is spliced into the loop — no closure alloc, no
    // per-element box ABI / indirect call. The loop exits on first match (ContinueIf(!found)).
    // Element-box RC: mirrors `lower_while`'s predicate path exactly (fully reclaimed).
    // Result: build an explicit PHI (Bool) that starts `false` and flips to `true` when the
    // predicate fires, then the header re-checks it to short-circuit.
    if let Some((lam_params, lam_body)) = inlinable_local_fn(&args[1], builder, ctx) {
        let lam_params = lam_params.to_vec();
        let lam_body = lam_body.clone();

        // PATH-1 in-place packed iteration: a packed sealed-scalar array source — the predicate
        // uses the element ONLY for field reads (`elem_used_only_for_scalar_fields`) — iterates
        // over the contiguous buffer with NO per-element materialize. The element param is bound
        // to a borrowed `(array, index)` view; `p["field"]` reads lower to const-offset
        // `SealedArrayFieldGet` loads. Falls back to the generic materialize path when the
        // predicate uses the element as a whole value (passing it, storing it, etc.).
        if let Some(list) = source.list().filter(|_| is_sealed_scalar_array(&iterable_ty)
            && lam_params.first().map(|p| elem_view_eligible(p.slot, &lam_body, ctx)).unwrap_or(false))
        {
            let static_elem = iter_elem_type(&iterable_ty);
            let len = source.len(&iterable_ty, builder);
            let zero = builder.const_temp(Const::Int(0, Type::Int64));
            let [false_val, true_val] = [false, true].map(|b| builder.const_temp(Const::Bool(b)));
            let preheader = builder.current_block;
            let header = builder.alloc_block("some_header");
            let body_block = builder.alloc_block("some_body");
            let latch = builder.alloc_block("some_latch");
            let exit = builder.alloc_block("some_exit");
            let i = builder.alloc_temp(Type::Int64);
            let i_next = builder.alloc_temp(Type::Int64);
            builder.terminate(Terminator::Jump(header));
            builder.switch_to(header);
            builder.emit(Instruction::Phi {
                dst: i, ty: Type::Int64, incomings: vec![(zero, preheader), (i_next, latch)],
            });
            let cond_len = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Binary {
                dst: cond_len, op: BinOp::Lt, lhs: i, rhs: len,
                operand_ty: Type::Int64, ty: Type::Bool,
            });
            builder.terminate(Terminator::CondJump { cond: cond_len, then_block: body_block, else_block: exit });
            builder.switch_to(body_block);
            let idx = narrow_loop_index(i, builder);
            // Bind element as packed view (no materialize). Any p["field"] inside the body lowers
            // to a const-offset SealedArrayFieldGet; whole-value uses fall back to Index.
            let (pred_raw, pred_ty) = inline_lambda_body_packed_view(
                &lam_params, &lam_body, list, i, &static_elem, idx, builder, ctx);
            let pred = if matches!(pred_ty, Type::Bool) {
                pred_raw
            } else {
                let d = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
                d
            };
            // No element box to reclaim — the packed view never allocated a struct.
            let back_block = builder.current_block;
            builder.terminate(Terminator::CondJump { cond: pred, then_block: exit, else_block: latch });
            builder.switch_to(latch);
            let one = builder.const_temp(Const::Int(1, Type::Int64));
            builder.emit(Instruction::Binary {
                dst: i_next, op: BinOp::Add, lhs: i, rhs: one,
                operand_ty: Type::Int64, ty: Type::Int64,
            });
            builder.terminate(Terminator::Jump(header));
            builder.patch_phi_incoming(header, i, body_block, back_block);
            builder.switch_to(exit);
            return search_result([false_val, true_val], header, back_block, builder);
        }

        let elem_ty = read_elem_ty.clone();

        // The loop leaves as soon as the predicate decides.
        let len = source.len(&iterable_ty, builder);
        let zero = builder.const_temp(Const::Int(0, Type::Int64));
        let [false_val, true_val] = [false, true].map(|b| builder.const_temp(Const::Bool(b)));

        let start = skip_undecided_blocks(
            source, &iterable_ty, &elem_ty, len, &lam_params, &lam_body, true, builder, ctx,
        );
        let skipped = match (start, source) {
            (Some(_), LoopSource::Values(list)) => Some(list),
            _ => None,
        };
        let start = start.unwrap_or(zero);
        let preheader = builder.current_block;
        let header = builder.alloc_block("some_header");
        let body_block = builder.alloc_block("some_body");
        let latch = builder.alloc_block("some_latch");
        let exit = builder.alloc_block("some_exit");

        let i = builder.alloc_temp(Type::Int64);
        let i_next = builder.alloc_temp(Type::Int64);

        builder.terminate(Terminator::Jump(header));

        builder.switch_to(header);
        builder.emit(Instruction::Phi {
            dst: i, ty: Type::Int64, incomings: vec![(start, preheader), (i_next, latch)],
        });
        let cond_len = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary {
            dst: cond_len, op: BinOp::Lt, lhs: i, rhs: len,
            operand_ty: Type::Int64, ty: Type::Bool,
        });
        builder.terminate(Terminator::CondJump { cond: cond_len, then_block: body_block, else_block: exit });

        builder.switch_to(body_block);
        let elem = match skipped {
            Some(list) => read_in_bounds(list, &iterable_ty, &elem_ty, i, builder),
            None => source.elem(&iterable_ty, &elem_ty, i, builder),
        };
        let idx = narrow_loop_index(i, builder);
        let (pred_raw, pred_ty) =
            inline_lambda_body(&lam_params, &lam_body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], builder, ctx);
        let pred = if matches!(pred_ty, Type::Bool) {
            pred_raw
        } else {
            let d = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
            d
        };
        let back_block = builder.current_block;
        builder.terminate(Terminator::CondJump { cond: pred, then_block: exit, else_block: latch });

        builder.switch_to(latch);
        let one = builder.const_temp(Const::Int(1, Type::Int64));
        builder.emit(Instruction::Binary {
            dst: i_next, op: BinOp::Add, lhs: i, rhs: one,
            operand_ty: Type::Int64, ty: Type::Int64,
        });
        builder.terminate(Terminator::Jump(header));
        builder.patch_phi_incoming(header, i, body_block, back_block);

        builder.switch_to(exit);
        return search_result([false_val, true_val], header, back_block, builder);
    }

    // Non-inline path: callback is a pre-compiled closure. Use a heap cell for the result.
    let body = lower_callback_in_safe_ctx(&args[1], builder, ctx);
    let elem_ty = read_elem_ty;
    // Allocate a Bool cell initialised to `false`.
    let false_init = builder.const_temp(Const::Bool(false));
    let result_cell = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::MakeCell { dst: result_cell, init: false_init, ty: Type::Bool, stack: false });
    emit_combinator_loop(source, &iterable_ty, ElemAccess::Materialize(&elem_ty), builder, ctx,
        |i, elem, b, _| {
            let idx = narrow_loop_index(i, b);
            let idx_box = if param_tys.len() >= 2 {
                (box_to_json(idx, &Type::Int32, b), Type::TypeVar(u32::MAX))
            } else {
                (idx, Type::Int32)
            };
            let pred = call_body_closure_unbridged(
                body, &[(elem, elem_ty.clone()), idx_box], &param_tys, &Type::Bool, b);
            // Write found=true to cell, then continue while !found.
            b.emit(Instruction::CellSet { cell: result_cell, value: pred, ty: Type::Bool });
            let not_found = b.alloc_temp(Type::Bool);
            b.emit(Instruction::Unary { dst: not_found, op: UnaryOp::Not, operand: pred, ty: Type::Bool });
            LoopFlow::ContinueIf(not_found)
        });
    let result = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::CellGet { dst: result, cell: result_cell, ty: Type::Bool });
    builder.emit(Instruction::FreeCell { cell: result_cell, ty: Type::Bool, stack: false });
    result
}

/// `every(iterable, predicate)` → `true` if all elements satisfy predicate, `false` otherwise.
/// Short-circuits on the first failure. Mirrors `lower_some` but inverts the semantics.
pub(crate) fn lower_every(args: &[TypedExpr], builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    scoped(builder, |b| lower_every_step(args, b, ctx))
}

fn lower_every_step(args: &[TypedExpr], builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    if let Some(out) = lower_fused_search(Search::Every, args, &Type::Bool, builder, ctx) {
        return out;
    }
    let iterable_ty = args[0].ty();
    let (param_tys, _) = callback_signature(&args[1]);
    let read_elem_ty = combinator_read_elem_ty(&args[0], builder, ctx);
    let source = window_source(&args[0], &args[1], 0, &[], false, builder, ctx)
        .unwrap_or_else(|| LoopSource::lower(&args[0], builder, ctx));

    // DEVIRTUALIZED FAST PATH (path-8-B): a BARE statically-known predicate (`xs.every(isPositive)`)
    // is called DIRECTLY per element — no closure shell / boxed-ABI / indirect dispatch.
    if let Some((target, native_params)) = bare_fn_call_target(&args[1], builder, ctx) {
        let elem_ty = read_elem_ty.clone();
        let len = source.len(&iterable_ty, builder);
        let zero = builder.const_temp(Const::Int(0, Type::Int64));
        let [false_val, true_val] = [false, true].map(|b| builder.const_temp(Const::Bool(b)));
        let preheader = builder.current_block;
        let header = builder.alloc_block("every_header");
        let body_block = builder.alloc_block("every_body");
        let latch = builder.alloc_block("every_latch");
        let exit = builder.alloc_block("every_exit");
        let i = builder.alloc_temp(Type::Int64);
        let i_next = builder.alloc_temp(Type::Int64);
        builder.terminate(Terminator::Jump(header));
        builder.switch_to(header);
        builder.emit(Instruction::Phi {
            dst: i, ty: Type::Int64, incomings: vec![(zero, preheader), (i_next, latch)],
        });
        let cond_len = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary {
            dst: cond_len, op: BinOp::Lt, lhs: i, rhs: len, operand_ty: Type::Int64, ty: Type::Bool,
        });
        builder.terminate(Terminator::CondJump { cond: cond_len, then_block: body_block, else_block: exit });
        builder.switch_to(body_block);
        let elem = source.elem(&iterable_ty, &elem_ty, i, builder);
        let idx = narrow_loop_index(i, builder);
        let pred = call_body_direct(target, &[(elem, elem_ty.clone()), (idx, Type::Int32)], &native_params, &Type::Bool, builder);
        let back_block = builder.current_block;
        builder.terminate(Terminator::CondJump { cond: pred, then_block: latch, else_block: exit });
        builder.switch_to(latch);
        let one = builder.const_temp(Const::Int(1, Type::Int64));
        builder.emit(Instruction::Binary {
            dst: i_next, op: BinOp::Add, lhs: i, rhs: one, operand_ty: Type::Int64, ty: Type::Int64,
        });
        builder.terminate(Terminator::Jump(header));
        builder.patch_phi_incoming(header, i, body_block, back_block);
        builder.switch_to(exit);
        return search_result([true_val, false_val], header, back_block, builder);
    }

    // INLINE FAST PATH: literal lambda spliced in. Loop while predicate holds (stop on first false).
    // Result starts `true`; the PHI flips to `false` when predicate fails.
    if let Some((lam_params, lam_body)) = inlinable_local_fn(&args[1], builder, ctx) {
        let lam_params = lam_params.to_vec();
        let lam_body = lam_body.clone();

        // PATH-1 in-place packed iteration: mirrors lower_some's packed path but tracks `all_match`
        // (starts true, set to false on first failing element). No per-element materialize.
        if let Some(list) = source.list().filter(|_| is_sealed_scalar_array(&iterable_ty)
            && lam_params.first().map(|p| elem_view_eligible(p.slot, &lam_body, ctx)).unwrap_or(false))
        {
            let static_elem = iter_elem_type(&iterable_ty);
            let len = source.len(&iterable_ty, builder);
            let zero = builder.const_temp(Const::Int(0, Type::Int64));
            let [false_val, true_val] = [false, true].map(|b| builder.const_temp(Const::Bool(b)));
            let preheader = builder.current_block;
            let header = builder.alloc_block("every_header");
            let body_block = builder.alloc_block("every_body");
            let latch = builder.alloc_block("every_latch");
            let exit = builder.alloc_block("every_exit");
            let i = builder.alloc_temp(Type::Int64);
            let i_next = builder.alloc_temp(Type::Int64);
            builder.terminate(Terminator::Jump(header));
            builder.switch_to(header);
            builder.emit(Instruction::Phi {
                dst: i, ty: Type::Int64, incomings: vec![(zero, preheader), (i_next, latch)],
            });
            let cond_len = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Binary {
                dst: cond_len, op: BinOp::Lt, lhs: i, rhs: len,
                operand_ty: Type::Int64, ty: Type::Bool,
            });
            builder.terminate(Terminator::CondJump { cond: cond_len, then_block: body_block, else_block: exit });
            builder.switch_to(body_block);
            let idx = narrow_loop_index(i, builder);
            let (pred_raw, pred_ty) = inline_lambda_body_packed_view(
                &lam_params, &lam_body, list, i, &static_elem, idx, builder, ctx);
            let pred = if matches!(pred_ty, Type::Bool) {
                pred_raw
            } else {
                let d = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
                d
            };
            let back_block = builder.current_block;
            builder.terminate(Terminator::CondJump { cond: pred, then_block: latch, else_block: exit });
            builder.switch_to(latch);
            let one = builder.const_temp(Const::Int(1, Type::Int64));
            builder.emit(Instruction::Binary {
                dst: i_next, op: BinOp::Add, lhs: i, rhs: one,
                operand_ty: Type::Int64, ty: Type::Int64,
            });
            builder.terminate(Terminator::Jump(header));
            builder.patch_phi_incoming(header, i, body_block, back_block);
            builder.switch_to(exit);
            return search_result([true_val, false_val], header, back_block, builder);
        }

        let elem_ty = read_elem_ty.clone();

        let len = source.len(&iterable_ty, builder);
        let zero = builder.const_temp(Const::Int(0, Type::Int64));
        let [false_val, true_val] = [false, true].map(|b| builder.const_temp(Const::Bool(b)));

        let start = skip_undecided_blocks(
            source, &iterable_ty, &elem_ty, len, &lam_params, &lam_body, false, builder, ctx,
        );
        let skipped = match (start, source) {
            (Some(_), LoopSource::Values(list)) => Some(list),
            _ => None,
        };
        let start = start.unwrap_or(zero);
        let preheader = builder.current_block;
        let header = builder.alloc_block("every_header");
        let body_block = builder.alloc_block("every_body");
        let latch = builder.alloc_block("every_latch");
        let exit = builder.alloc_block("every_exit");

        let i = builder.alloc_temp(Type::Int64);
        let i_next = builder.alloc_temp(Type::Int64);

        builder.terminate(Terminator::Jump(header));

        builder.switch_to(header);
        builder.emit(Instruction::Phi {
            dst: i, ty: Type::Int64, incomings: vec![(start, preheader), (i_next, latch)],
        });
        let cond_len = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary {
            dst: cond_len, op: BinOp::Lt, lhs: i, rhs: len,
            operand_ty: Type::Int64, ty: Type::Bool,
        });
        builder.terminate(Terminator::CondJump { cond: cond_len, then_block: body_block, else_block: exit });

        builder.switch_to(body_block);
        let elem = match skipped {
            Some(list) => read_in_bounds(list, &iterable_ty, &elem_ty, i, builder),
            None => source.elem(&iterable_ty, &elem_ty, i, builder),
        };
        let idx = narrow_loop_index(i, builder);
        let (pred_raw, pred_ty) =
            inline_lambda_body(&lam_params, &lam_body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], builder, ctx);
        let pred = if matches!(pred_ty, Type::Bool) {
            pred_raw
        } else {
            let d = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
            d
        };
        let back_block = builder.current_block;
        builder.terminate(Terminator::CondJump { cond: pred, then_block: latch, else_block: exit });

        builder.switch_to(latch);
        let one = builder.const_temp(Const::Int(1, Type::Int64));
        builder.emit(Instruction::Binary {
            dst: i_next, op: BinOp::Add, lhs: i, rhs: one,
            operand_ty: Type::Int64, ty: Type::Int64,
        });
        builder.terminate(Terminator::Jump(header));
        builder.patch_phi_incoming(header, i, body_block, back_block);

        builder.switch_to(exit);
        return search_result([true_val, false_val], header, back_block, builder);
    }

    // Non-inline path: use a MakeCell for the result (starts true, flipped to false on failure).
    let body = lower_callback_in_safe_ctx(&args[1], builder, ctx);
    let elem_ty = read_elem_ty;
    let true_init = builder.const_temp(Const::Bool(true));
    let result_cell = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::MakeCell { dst: result_cell, init: true_init, ty: Type::Bool, stack: false });
    emit_combinator_loop(source, &iterable_ty, ElemAccess::Materialize(&elem_ty), builder, ctx,
        |i, elem, b, _| {
            let idx = narrow_loop_index(i, b);
            let idx_box = if param_tys.len() >= 2 {
                (box_to_json(idx, &Type::Int32, b), Type::TypeVar(u32::MAX))
            } else {
                (idx, Type::Int32)
            };
            let pred_tv = call_body_closure_unbridged(
                body, &[(elem, elem_ty.clone()), idx_box], &param_tys, &Type::Bool, b);
            // Write predicate result and continue while it holds.
            b.emit(Instruction::CellSet { cell: result_cell, value: pred_tv, ty: Type::Bool });
            LoopFlow::ContinueIf(pred_tv)
        });
    let result = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::CellGet { dst: result, cell: result_cell, ty: Type::Bool });
    builder.emit(Instruction::FreeCell { cell: result_cell, ty: Type::Bool, stack: false });
    result
}

/// `find(iterable, predicate)` → first element satisfying predicate, or `Null`.
/// Short-circuits on first match. Returns `T | Null`.
/// What an inline `find` carries its result as: a box, except for a sum type's `S | Null`, which is a raw
/// nullable node that a box-typed temp would hold without being one.
pub(crate) fn find_carry_ty(result_type: &Type) -> Type {
    if crate::repr::nullable_sum(result_type).is_some() { result_type.clone() } else { Type::TypeVar(u32::MAX) }
}

/// A box-typed phi takes the `Null` constant as it is; a node-typed one takes it as the null node.
pub(crate) fn find_carry_null(null: Temp, carry: &Type, builder: &mut FuncBuilder) -> Temp {
    if matches!(carry, Type::TypeVar(_)) { null } else { coerce_arg_to_param_repr(null, &Type::Null, carry, builder) }
}

pub(crate) fn find_carry_elem(elem: Temp, elem_ty: &Type, carry: &Type, builder: &mut FuncBuilder) -> Temp {
    if matches!(carry, Type::TypeVar(_)) {
        box_to_json(elem, elem_ty, builder)
    } else {
        coerce_arg_to_param_repr(elem, elem_ty, carry, builder)
    }
}

pub(crate) fn lower_find(args: &[TypedExpr], result_type: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    if let Some(out) = lower_fused_search(Search::Find, args, result_type, builder, ctx) {
        return out;
    }
    let iterable_ty = args[0].ty();
    let (ni_param_tys, _) = callback_signature(&args[1]);
    let mut read_elem_ty = combinator_read_elem_ty(&args[0], builder, ctx);
    let source = LoopSource::lower(&args[0], builder, ctx);
    // The element kept is the result, so it must be read as the list's element type.
    if let LoopSource::Values(list) | LoopSource::Reversed { list, .. } = source {
        read_elem_ty = checked_elem_ty(list, &iterable_ty, read_elem_ty, builder);
    }

    // DEVIRTUALIZED FAST PATH (path-8-B): a BARE statically-known predicate (`xs.find(isEven)`)
    // is called DIRECTLY per element — no closure shell / boxed-ABI / indirect dispatch.
    if let Some((target, native_params)) = bare_fn_call_target(&args[1], builder, ctx) {
        let elem_ty = read_elem_ty.clone();
        let carry = find_carry_ty(result_type);
        let len = source.len(&iterable_ty, builder);
        let zero = builder.const_temp(Const::Int(0, Type::Int64));
        let null_val = builder.const_temp(Const::Null);
        let null_val = find_carry_null(null_val, &carry, builder);
        let false_val = builder.const_temp(Const::Bool(false));
        let preheader = builder.current_block;
        let header = builder.alloc_block("find_header");
        let body_block = builder.alloc_block("find_body");
        let latch = builder.alloc_block("find_latch");
        let exit = builder.alloc_block("find_exit");
        let i = builder.alloc_temp(Type::Int64);
        let i_next = builder.alloc_temp(Type::Int64);
        let result = builder.alloc_temp(carry.clone());
        let result_next = builder.alloc_temp(carry.clone());
        let found = builder.alloc_temp(Type::Bool);
        let found_next = builder.alloc_temp(Type::Bool);
        builder.terminate(Terminator::Jump(header));
        builder.switch_to(header);
        builder.emit(Instruction::Phi {
            dst: i, ty: Type::Int64, incomings: vec![(zero, preheader), (i_next, latch)],
        });
        builder.emit(Instruction::Phi {
            dst: result, ty: carry.clone(), incomings: vec![(null_val, preheader), (result_next, latch)],
        });
        builder.emit(Instruction::Phi {
            dst: found, ty: Type::Bool, incomings: vec![(false_val, preheader), (found_next, latch)],
        });
        let cond_len = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary {
            dst: cond_len, op: BinOp::Lt, lhs: i, rhs: len, operand_ty: Type::Int64, ty: Type::Bool,
        });
        let not_found = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Unary { dst: not_found, op: UnaryOp::Not, operand: found, ty: Type::Bool });
        let cond = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary {
            dst: cond, op: BinOp::And, lhs: cond_len, rhs: not_found, operand_ty: Type::Bool, ty: Type::Bool,
        });
        builder.terminate(Terminator::CondJump { cond, then_block: body_block, else_block: exit });
        builder.switch_to(body_block);
        let elem = source.elem(&iterable_ty, &elem_ty, i, builder);
        let idx = narrow_loop_index(i, builder);
        let pred = call_body_direct(target, &[(elem, elem_ty.clone()), (idx, Type::Int32)], &native_params, &Type::Bool, builder);
        // Keep/skip based on pred. Box elem when kept (to carry as T|Null result).
        let llvm_merge = builder.alloc_block("find_merge");
        let llvm_keep = builder.alloc_block("find_keep");
        let llvm_skip = builder.alloc_block("find_skip");
        builder.terminate(Terminator::CondJump { cond: pred, then_block: llvm_keep, else_block: llvm_skip });
        builder.switch_to(llvm_keep);
        let elem_boxed = find_carry_elem(elem, &elem_ty, &carry, builder);
        let keep_end = builder.current_block;
        builder.terminate(Terminator::Jump(llvm_merge));
        builder.switch_to(llvm_skip);
        let skip_end = builder.current_block;
        builder.terminate(Terminator::Jump(llvm_merge));
        builder.switch_to(llvm_merge);
        builder.emit(Instruction::Phi {
            dst: result_next, ty: carry.clone(),
            incomings: vec![(elem_boxed, keep_end), (result, skip_end)],
        });
        builder.emit(Instruction::Binary {
            dst: found_next, op: BinOp::Or, lhs: found, rhs: pred, operand_ty: Type::Bool, ty: Type::Bool,
        });
        builder.terminate(Terminator::Jump(latch));
        builder.switch_to(latch);
        let one = builder.const_temp(Const::Int(1, Type::Int64));
        builder.emit(Instruction::Binary {
            dst: i_next, op: BinOp::Add, lhs: i, rhs: one, operand_ty: Type::Int64, ty: Type::Int64,
        });
        builder.terminate(Terminator::Jump(header));
        builder.switch_to(exit);
        // A union/AnyVal element read is a fresh +1 box (`lin_array_get_tagged`); the kept one is the
        // result, so the caller owns it — register it or every hit leaks the box + inner (#242).
        // A PACKED sealed-record element is kept as a `lin_box_record` box (+1, RETAINS the struct):
        // that fresh phi box is the caller's to release too, on top of the projection the coerce
        // below makes (#273: `find` leaked a box + a struct per hit).
        if carry != *result_type && !matches!(result_type, Type::TypeVar(_)) {
            let dst = builder.alloc_temp(result_type.clone());
            builder.emit(Instruction::Coerce { dst, src: result, from_ty: carry, to_ty: result_type.clone() });
            return dst;
        }
        return result;
    }

    // INLINE FAST PATH: literal lambda spliced in.
    if let Some((lam_params, lam_body)) = inlinable_local_fn(&args[1], builder, ctx) {
        let lam_params = lam_params.to_vec();
        let lam_body = lam_body.clone();
        let elem_ty = read_elem_ty.clone();
        let carry = find_carry_ty(result_type);

        let len = source.len(&iterable_ty, builder);
        let zero = builder.const_temp(Const::Int(0, Type::Int64));
        let null_val = builder.const_temp(Const::Null);
        let null_val = find_carry_null(null_val, &carry, builder);

        let start = skip_undecided_blocks(
            source, &iterable_ty, &elem_ty, len, &lam_params, &lam_body, true, builder, ctx,
        );
        let skipped = match (start, source) {
            (Some(_), LoopSource::Values(list)) => Some(list),
            _ => None,
        };
        let start = start.unwrap_or(zero);
        // Over a packed record list the predicate reads in place and only the element found takes a
        // reference. The list must not change, or the one kept may be another than the one tested.
        let in_place = match source {
            LoopSource::Values(list)
                if is_sealed_scalar_array(&iterable_ty)
                    && skipped.is_none()
                    && lam_params.first().is_some_and(|p| elem_view_eligible(p.slot, &lam_body, ctx))
                    && !ctx.effects.of_body(&lam_params, &lam_body).moves_records() =>
            {
                Some(list)
            }
            _ => None,
        };
        let preheader = builder.current_block;
        let header = builder.alloc_block("find_header");
        let body_block = builder.alloc_block("find_body");
        let latch = builder.alloc_block("find_latch");
        let exit = builder.alloc_block("find_exit");

        let i = builder.alloc_temp(Type::Int64);
        let i_next = builder.alloc_temp(Type::Int64);
        // result: union (T | Null), starts Null
        let result = builder.alloc_temp(carry.clone());
        let result_next = builder.alloc_temp(carry.clone());
        // found: Bool phi to short-circuit
        let found = builder.alloc_temp(Type::Bool);
        let found_next = builder.alloc_temp(Type::Bool);
        let false_val = builder.const_temp(Const::Bool(false));

        builder.terminate(Terminator::Jump(header));

        builder.switch_to(header);
        builder.emit(Instruction::Phi {
            dst: i, ty: Type::Int64, incomings: vec![(start, preheader), (i_next, latch)],
        });
        builder.emit(Instruction::Phi {
            dst: result, ty: carry.clone(), incomings: vec![(null_val, preheader), (result_next, latch)],
        });
        builder.emit(Instruction::Phi {
            dst: found, ty: Type::Bool, incomings: vec![(false_val, preheader), (found_next, latch)],
        });
        // Continue while i < len AND !found
        let cond_len = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary {
            dst: cond_len, op: BinOp::Lt, lhs: i, rhs: len,
            operand_ty: Type::Int64, ty: Type::Bool,
        });
        let not_found = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Unary {
            dst: not_found, op: UnaryOp::Not, operand: found, ty: Type::Bool,
        });
        let cond = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary {
            dst: cond, op: BinOp::And, lhs: cond_len, rhs: not_found,
            operand_ty: Type::Bool, ty: Type::Bool,
        });
        builder.terminate(Terminator::CondJump { cond, then_block: body_block, else_block: exit });

        builder.switch_to(body_block);
        let elem = match (in_place, skipped) {
            (Some(_), _) => None,
            (None, Some(list)) => Some(read_in_bounds(list, &iterable_ty, &elem_ty, i, builder)),
            (None, None) => Some(source.elem(&iterable_ty, &elem_ty, i, builder)),
        };
        let idx = narrow_loop_index(i, builder);
        let (pred_raw, pred_ty) = match (elem, in_place) {
            (Some(elem), _) => {
                inline_lambda_body(&lam_params, &lam_body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], builder, ctx)
            }
            (None, list) => {
                let list = list.expect("an element is read unless the list is read in place");
                let static_elem = iter_elem_type(&iterable_ty);
                inline_lambda_body_packed_view(&lam_params, &lam_body, list, i, &static_elem, idx, builder, ctx)
            }
        };
        let pred = if matches!(pred_ty, Type::Bool) {
            pred_raw
        } else {
            let d = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
            d
        };
        // When pred is true, box the element to union for the result phi (T | Null).
        // When pred is false, we'll reuse `result` (the previous phi value). We implement this
        // as a conditional branch: pred_true → box elem; pred_false → reuse result; merge via phi.
        let llvm_merge = builder.alloc_block("find_merge");
        let llvm_keep = builder.alloc_block("find_keep");
        let llvm_skip = builder.alloc_block("find_skip");
        let body_end_block = builder.current_block;
        builder.terminate(Terminator::CondJump { cond: pred, then_block: llvm_keep, else_block: llvm_skip });

        // pred_true: box the element, retain it (+1)
        builder.switch_to(llvm_keep);
        let elem = elem.unwrap_or_else(|| source.elem(&iterable_ty, &elem_ty, i, builder));
        let elem_boxed = find_carry_elem(elem, &elem_ty, &carry, builder);
        let keep_end = builder.current_block;
        builder.terminate(Terminator::Jump(llvm_merge));

        // pred_false: release element (not kept), keep previous result
        builder.switch_to(llvm_skip);
        let skip_end = builder.current_block;
        builder.terminate(Terminator::Jump(llvm_merge));

        // merge: pick elem_boxed or result
        builder.switch_to(llvm_merge);
        builder.emit(Instruction::Phi {
            dst: result_next, ty: carry.clone(),
            incomings: vec![(elem_boxed, keep_end), (result, skip_end)],
        });
        builder.emit(Instruction::Binary {
            dst: found_next, op: BinOp::Or, lhs: found, rhs: pred,
            operand_ty: Type::Bool, ty: Type::Bool,
        });
        builder.terminate(Terminator::Jump(latch));

        builder.switch_to(latch);
        let one = builder.const_temp(Const::Int(1, Type::Int64));
        builder.emit(Instruction::Binary {
            dst: i_next, op: BinOp::Add, lhs: i, rhs: one,
            operand_ty: Type::Int64, ty: Type::Int64,
        });
        builder.terminate(Terminator::Jump(header));
        // Suppress "unused" warnings for body_end_block — it's needed for the conditional branch.
        let _ = body_end_block;

        builder.switch_to(exit);
        // Coerce result to the declared return type (T | Null).
        // A union/AnyVal element read is a fresh +1 box (`lin_array_get_tagged`); the kept one is the
        // result, so the caller owns it — register it or every hit leaks the box + inner (#242).
        // A PACKED sealed-record element is kept as a `lin_box_record` box (+1, RETAINS the struct):
        // that fresh phi box is the caller's to release too, on top of the projection the coerce
        // below makes (#273: `find` leaked a box + a struct per hit).
        if carry != *result_type && !matches!(result_type, Type::TypeVar(_)) {
            let dst = builder.alloc_temp(result_type.clone());
            builder.emit(Instruction::Coerce { dst, src: result, from_ty: carry, to_ty: result_type.clone() });
            return dst;
        }
        return result;
    }

    // Non-inline path: callback is a pre-compiled closure.
    // Use an explicit loop identical to the inline path, but call the closure via CallTarget::Indirect.
    // We ALWAYS materialize elements to TaggedVal (json) so the element is always a fresh owned +1
    // reference (via lin_array_get_tagged). This avoids double-ownership issues with ref types.
    let body = lower_callback_in_safe_ctx(&args[1], builder, ctx);
    let param_tys = ni_param_tys;
    let _ = read_elem_ty; // elem is always materialized to json in non-inline path
    let json = Type::TypeVar(u32::MAX);
    // Materialize elem as tagged: always Index with result_ty = json.
    let ni_elem_ty = json.clone();

    let len = source.len(&iterable_ty, builder);
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let null_val2 = builder.const_temp(Const::Null);
    let false_val2 = builder.const_temp(Const::Bool(false));

    let preheader2 = builder.current_block;
    let header2 = builder.alloc_block("nifind_header");
    let body_block2 = builder.alloc_block("nifind_body");
    let latch2 = builder.alloc_block("nifind_latch");
    let exit2 = builder.alloc_block("nifind_exit");

    let i2 = builder.alloc_temp(Type::Int64);
    let i2_next = builder.alloc_temp(Type::Int64);
    let result2 = builder.alloc_temp(json.clone());
    let result2_next = builder.alloc_temp(json.clone());
    let found2 = builder.alloc_temp(Type::Bool);
    let found2_next = builder.alloc_temp(Type::Bool);

    builder.terminate(Terminator::Jump(header2));

    builder.switch_to(header2);
    builder.emit(Instruction::Phi {
        dst: i2, ty: Type::Int64, incomings: vec![(zero, preheader2), (i2_next, latch2)],
    });
    builder.emit(Instruction::Phi {
        dst: result2, ty: json.clone(), incomings: vec![(null_val2, preheader2), (result2_next, latch2)],
    });
    builder.emit(Instruction::Phi {
        dst: found2, ty: Type::Bool, incomings: vec![(false_val2, preheader2), (found2_next, latch2)],
    });
    let cond_len2 = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary {
        dst: cond_len2, op: BinOp::Lt, lhs: i2, rhs: len, operand_ty: Type::Int64, ty: Type::Bool,
    });
    let not_found2 = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Unary {
        dst: not_found2, op: UnaryOp::Not, operand: found2, ty: Type::Bool,
    });
    let cond2 = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary {
        dst: cond2, op: BinOp::And, lhs: cond_len2, rhs: not_found2,
        operand_ty: Type::Bool, ty: Type::Bool,
    });
    builder.terminate(Terminator::CondJump { cond: cond2, then_block: body_block2, else_block: exit2 });

    builder.switch_to(body_block2);
    // Read as TaggedVal (always). lin_array_get_tagged returns a fresh owned +1 reference.
    let elem2 = source.elem(&iterable_ty, &ni_elem_ty, i2, builder);
    let idx2 = narrow_loop_index(i2, builder);
    // Call the closure with (elem, idx): elem is already union so it's passed directly;
    // idx is boxed if the param expects union.
    let pred2_raw = call_body_closure_unbridged(
        body, &[(elem2, ni_elem_ty.clone()), (idx2, Type::Int32)], &param_tys, &json, builder);
    let pred2 = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Coerce { dst: pred2, src: pred2_raw, from_ty: json.clone(), to_ty: Type::Bool });

    // When pred=true: keep elem2 as the result (don't release it).
    // When pred=false: release elem2 (it's a fresh TaggedVal; we don't keep it).
    let ni_merge2 = builder.alloc_block("nifind_merge");
    let ni_keep2 = builder.alloc_block("nifind_keep");
    let ni_skip2 = builder.alloc_block("nifind_skip");
    builder.terminate(Terminator::CondJump { cond: pred2, then_block: ni_keep2, else_block: ni_skip2 });

    // pred=true: elem2 is the found element (owned TaggedVal +1). Don't release it.
    builder.switch_to(ni_keep2);
    let ni_keep2_end = builder.current_block;
    builder.terminate(Terminator::Jump(ni_merge2));

    // pred=false: release the materialized element (inner + shell via lin_tagged_release).
    builder.switch_to(ni_skip2);
    let ni_skip2_end = builder.current_block;
    builder.terminate(Terminator::Jump(ni_merge2));

    builder.switch_to(ni_merge2);
    // result2_next = pred ? elem2 : result2 (previous)
    builder.emit(Instruction::Phi {
        dst: result2_next, ty: json.clone(),
        incomings: vec![(elem2, ni_keep2_end), (result2, ni_skip2_end)],
    });
    builder.emit(Instruction::Binary {
        dst: found2_next, op: BinOp::Or, lhs: found2, rhs: pred2,
        operand_ty: Type::Bool, ty: Type::Bool,
    });
    builder.terminate(Terminator::Jump(latch2));

    builder.switch_to(latch2);
    let one2 = builder.const_temp(Const::Int(1, Type::Int64));
    builder.emit(Instruction::Binary {
        dst: i2_next, op: BinOp::Add, lhs: i2, rhs: one2,
        operand_ty: Type::Int64, ty: Type::Int64,
    });
    builder.terminate(Terminator::Jump(header2));

    builder.switch_to(exit2);
    // The kept element is a fresh +1 box (`lin_array_get_tagged`) the caller owns (#242).
    if !matches!(result_type, Type::TypeVar(_)) {
        let dst = builder.alloc_temp(result_type.clone());
        builder.emit(Instruction::Coerce { dst, src: result2, from_ty: json, to_ty: result_type.clone() });
        return dst;
    }
    result2
}

/// True when `func` resolves to a `flatMap` combinator (a monomorphized top-level spec tagged in
/// `combinator_spec_slots`, or an imported `std_iter_flatMap` symbol) — the lone-`flatMap` dispatch
/// the fusion engine should drive directly rather than calling the eager stdlib body. Mirrors the
/// `combinator_callee_name` resolution, restricted to `flatMap` (the only generic combinator with no
/// intrinsic). A genuine intrinsic combinator never reaches here (it dispatched earlier in `lower_call`).
pub(crate) fn callee_is_flatmap(func: &TypedExpr, ctx: &LowerCtx) -> bool {
    let TypedExpr::LocalGet { slot, .. } = func else { return false };
    if ctx.combinator_spec_slots.get(slot) == Some(&"flatMap") {
        return true;
    }
    ctx.import_fn_slots
        .get(slot)
        .map(|(sym, _)| combinator_base_name(sym) == Some("flatMap"))
        .unwrap_or(false)
}

/// WAVE D — LONE `flatMap`: fuse `base.<…>.flatMap(f)` with NO downstream stage into the CPS loop
/// nest, pushing each flattened inner element straight into the result array (no eager stdlib body,
/// no per-source-element closure call). Returns `None` (caller falls back to the eager call) when the
/// `flatMap` callback is not an inlinable lambda, the receiver is a lazy `Stream`, or an element repr
/// in the chain is not fuse-reclaimable.
///
/// OWNERSHIP of the push terminal — the inner element `val` arrives from the FlatMap stage's inner
/// `Index` read at one of three reprs, each pushed + reclaimed to mirror the eager `inner.for(x =>
/// push(result, x))` exactly:
///   - SCALAR — pushed by value into a flat result (no RC); `fm_reclaim_elem` is a no-op.
///   - BORROWED HEAP (`Str`/`Array`/`Object`) — a borrowed interior pointer (no +1). `push_output`
///     with `borrowed = true` RETAINS it into the (tagged) result and self-balances the fresh box it
///     allocates; `fm_reclaim_elem` is a no-op (not union/sealed). Net: result owns +1, the borrow is
///     untouched (the inner array's release drops its own element ref). Mirrors eager `push` (retains).
///   - UNION/SEALED — a FRESH +1 box/struct. `push_output` (borrowed=false) takes the retaining
///     `lin_push_dyn` (the result owns its own ref) and does NOT release the box; `fm_reclaim_elem`
///     fully releases the original +1 box/struct. Net balanced.
pub(crate) fn lower_flatmap_terminal(
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    if args.len() != 2 {
        return None;
    }
    // A lazy Stream receiver stays lazy (driven by the runtime) — never fused.
    if matches!(args[0].ty(), Type::Stream(_)) {
        return None;
    }

    // DEVIRTUALIZED FAST PATH (path-8-B generalized): bare named fn callback —
    // outer index loop calls fn directly to get the inner array, inner index loop pushes each
    // element. No closure shell, no indirect dispatch, no intermediate eager-stdlib body call.
    let elem_ty = iter_elem_type(&args[0].ty());
    let written = super::named_callback::flatmap_callback(&args[1], &elem_ty, builder, ctx);
    let target = if written.is_some() { None } else { bare_fn_call_target(&args[1], builder, ctx) };
    if let Some((target, native_params)) = target {
        let (_, fm_ret) = callback_signature(&args[1]);
        let out_elem_ty = match result_type {
            Type::Array(t) | Type::Iterator(t) => (**t).clone(),
            // KEEP: result_type is the checker's declared return (always Array(T) for lin_flatMap, but
            // AnyVal is the correct safe fallback if for any reason it isn't — the caller decides repr).
            _ => Type::TypeVar(u32::MAX),
        };
        let inner_elem_ty = iter_elem_type(&fm_ret);
        // Only fuse when the inner element repr is reclaimable (same gate as the inline path).
        if !matches!(inner_elem_ty, Type::Never) && !fuse_elem_repr_reclaimable(&inner_elem_ty) {
            // Fallthrough to inline path or generic stdlib.
        } else {
            let source_ty = args[0].ty();
            let read_elem_ty = combinator_read_elem_ty(&args[0], builder, ctx);
            let source = lower_expr(&args[0], builder, ctx);
            let (out, flat) = alloc_output_array(&out_elem_ty, result_type, builder);
            let json = Type::TypeVar(u32::MAX);
            // Outer loop: for each element of the source, call fn(elem) -> inner[].
            emit_index_loop(LoopSource::Values(source), &source_ty, &read_elem_ty, builder, ctx, |i, elem, b, c| {
                let idx = narrow_loop_index(i, b);
                let inner = call_body_direct(
                    target.clone(), &[(elem, read_elem_ty.clone()), (idx, Type::Int32)],
                    &native_params, &fm_ret, b);
                let done = bulk_append::offer_whole(&out_elem_ty, inner, &fm_ret, b, c, |_, _| out);
                // Inner loop: iterate the produced inner array and push each element.
                let inner_len = emit_iterable_len(inner, &fm_ret, b);
                let zero = b.const_temp(Const::Int(0, Type::Int64));
                let j = b.alloc_temp(Type::Int64);
                let j_next = b.alloc_temp(Type::Int64);
                let inner_preheader = b.current_block;
                let inner_header = b.alloc_block("flatmap_inner_header");
                let inner_body = b.alloc_block("flatmap_inner_body");
                let inner_exit = b.alloc_block("flatmap_inner_exit");
                b.terminate(Terminator::Jump(inner_header));
                b.switch_to(inner_header);
                b.emit(Instruction::Phi {
                    dst: j, ty: Type::Int64,
                    incomings: vec![(zero, inner_preheader), (j_next, inner_body)],
                });
                let inner_cond = b.alloc_temp(Type::Bool);
                b.emit(Instruction::Binary {
                    dst: inner_cond, op: BinOp::Lt, lhs: j, rhs: inner_len,
                    operand_ty: Type::Int64, ty: Type::Bool,
                });
                b.terminate(Terminator::CondJump {
                    cond: inner_cond, then_block: inner_body, else_block: inner_exit,
                });
                b.switch_to(inner_body);
                let inner_elem = b.alloc_temp(json.clone());
                b.emit(Instruction::Index {
                    dst: inner_elem, object: inner, key: j,
                    obj_ty: fm_ret.clone(), key_ty: Type::Int64, result_ty: json.clone(),
                    nonneg: false,
                proven_inbounds: false,
                });
                push_output(out, flat, &out_elem_ty, inner_elem, &json, b);
                let one = b.const_temp(Const::Int(1, Type::Int64));
                b.emit(Instruction::Binary {
                    dst: j_next, op: BinOp::Add, lhs: j, rhs: one,
                    operand_ty: Type::Int64, ty: Type::Int64,
                });
                b.terminate(Terminator::Jump(inner_header));
                b.switch_to(inner_exit);
                if let Some(done) = done {
                    b.terminate(Terminator::Jump(done));
                    b.switch_to(done);
                }
                // Release the inner array (we borrowed its elements; now done).
            });
            return Some(out);
        }
    }

    let (fm_params, fm_body) = written?;
    // The flatMap inner element repr must be fuse-reclaimable (or `Never`, the provably-empty
    // `x => []` inner) — same gate as `extract_fuse_chain`'s FlatMap arm.
    let (_, ret) = callback_signature(&args[1]);
    let inner_elem_ty = iter_elem_type(&ret);
    if !matches!(inner_elem_ty, Type::Never) && !fuse_elem_repr_reclaimable(&inner_elem_ty) {
        return None;
    }
    // Peel any upstream map/filter/flatMap stages off the receiver, then append THIS flatMap as the
    // final (downstream-most) stage. `extract_fuse_chain` may have cleared the upstream stages if the
    // base element repr is not reclaimable — re-check it ourselves so we never fuse over a leaky base.
    let terminal = stage_effects(&fm_params, &fm_body, true, ctx);
    let (base, mut stages) = extract_fuse_chain(&args[0], &terminal, builder, ctx);
    if !fuse_elem_repr_reclaimable(&iter_elem_type(&base.ty())) {
        return None;
    }
    let literal = literal_list_elements(&fm_body);
    if literal.is_none() {
        stages.push(FuseStage::FlatMap { params: fm_params.clone(), body: fm_body.clone(), inner_elem_ty, append_to: None });
    }
    let base_ty = base.ty();
    let read_elem_ty = combinator_read_elem_ty(base, builder, ctx);
    let out_elem_ty = match result_type {
        Type::Array(t) | Type::Iterator(t) => (**t).clone(),
        // KEEP: same defensive fallback as the bare-fn path above — the checker always produces
        // Array(T) for flatMap, but AnyVal is safe if the declared type is unexpectedly dynamic.
        _ => Type::TypeVar(u32::MAX),
    };
    let (out, flat) = alloc_output_array(&out_elem_ty, result_type, builder);
    if literal.is_none() {
        if let Some(FuseStage::FlatMap { append_to, .. }) = stages.last_mut() {
            *append_to = Some((out, out_elem_ty.clone()));
        }
    }
    let iterable = lower_expr(base, builder, ctx);
    // A push terminal reads no output index; a literal body does when it declares one.
    let terminal_params = if literal.is_some() { fm_params.len() } else { 1 };
    emit_flatmap_fused_loop(iterable, &base_ty, &read_elem_ty, &stages, terminal_params, builder, ctx,
        |val, val_ty, idx, b, c| {
            let Some(elements) = literal else {
                push_output(out, flat, &out_elem_ty, val, &val_ty, b);
                return;
            };
            bind_inline_params(&fm_params, &[(val, val_ty), (idx, Type::Int32)], b);
            let values: Vec<(Temp, Type)> = elements.iter().map(|e| (lower_expr(e, b, c), e.ty())).collect();
            for (value, ty) in values {
                push_output(out, flat, &out_elem_ty, value, &ty, b);
            }
            // Reclaim the survivor: a no-op for a scalar / borrowed-heap (push_output self-balanced
            // those), a full release for a fresh +1 union/sealed box (the result took its own ref).
        });
    Some(out)
}

/// Whether `call` calls the export `name` of `std/iter`, and no other function of that name.
pub(super) fn calls_std_iter(call: &TypedExpr, name: &str, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    let TypedExpr::Call { func, partial: false, .. } = call else { return false };
    let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return false };
    combinator_callee_name(call, builder, ctx) == Some(name)
        && ctx.import_fn_slots.get(slot).is_none_or(|(sym, _)| sym.starts_with("std_iter_"))
}

/// Whether the value of `body` is a list made there, which nothing else holds once it is returned.
pub(super) fn makes_a_new_list(body: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    match peel_list_coerce(body) {
        TypedExpr::MakeArray { .. } => true,
        TypedExpr::If { then_br, else_br, .. } => makes_a_new_list(then_br, builder, ctx) && makes_a_new_list(else_br, builder, ctx),
        block @ TypedExpr::Block { expr, .. } => !has_return(block) && makes_a_new_list(expr, builder, ctx),
        call => ["map", "filter", "flatMap"].iter().any(|name| calls_std_iter(call, name, builder, ctx)),
    }
}

/// `xs.map(f).flatten()` as `xs.flatMap(f)`, which builds no list of lists. `flatten` reads the
/// inner lists after the last call of `f`, so `f` must return lists no later call can change.
pub(crate) fn lower_mapped_flatten(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let [mapped] = args else { return None };
    let TypedExpr::Call { args: map_args, .. } = mapped else { return None };
    let [source, f] = map_args.as_slice() else { return None };
    let Type::Array(elem) = result_type else { return None };
    let flatten = TypedExpr::Call {
        func: Box::new(func.clone()),
        args: args.to_vec(),
        result_type: result_type.clone(),
        is_tail: false,
        partial: false,
        span: func.span(),
    };
    // A test which mocks `flatten` calls the mock.
    if is_union_ty(elem)
        || ctx.replaced_syms.iter().any(|sym| sym.starts_with("std_iter_flatten"))
        || !calls_std_iter(&flatten, "flatten", builder, ctx)
        || !calls_std_iter(mapped, "map", builder, ctx)
        || !matches!(mapped.ty(), Type::Array(inner) if *inner == *result_type)
        || callback_signature(f).1 != *result_type
    {
        return None;
    }
    let (_, body) = super::named_callback::flatmap_callback(f, &iter_elem_type(&source.ty()), builder, ctx)?;
    if !makes_a_new_list(&body, builder, ctx) {
        return None;
    }
    lower_flatmap_terminal(&[source.clone(), f.clone()], result_type, builder, ctx)
}

/// `map(iterable, f)` → new array of `f(elem)` for each element.
pub(crate) fn lower_map(args: &[TypedExpr], result_type: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    scoped(builder, |b| lower_map_step(args, result_type, b, ctx))
}

fn lower_map_step(args: &[TypedExpr], result_type: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let iterable_ty = args[0].ty();
    let (param_tys, cb_ret) = callback_signature(&args[1]);

    // Output element type per the map's declared result type; storage matches it.
    let out_elem_ty = match result_type {
        Type::Array(t) | Type::Iterator(t) => (**t).clone(),
        // KEEP: lin_map always returns Array(U) per the checker; AnyVal fallback is defensive for
        // any future call site where result_type is unexpectedly a stream/union/dynamic type.
        _ => Type::TypeVar(u32::MAX),
    };
    // Read at the source's PROVABLE representation: a flat scalar only for a provably-flat producer
    // (range/map/filter result, flat literal), else the tagged AnyVal read — sound for a `[]`+push
    // array mistyped as a flat `T[]` (PERFORMANCE.md § Combinator inlining and fusion).
    let elem_ty = combinator_read_elem_ty(&args[0], builder, ctx);

    // FUSED CHAIN (path-6 6a, Step 8.1 array-producing terminal): base.map/filter chain into THIS
    // map's loop, building ONE result array in a single pass (no intermediate per-stage array). The
    // terminal map lambda is applied to each survivor and pushed. Requires an inlinable body lambda
    // and at least one fusible upstream stage; bails otherwise.
    // Gate to a SCALAR output element: the terminal map projects to a flat scalar array (the dominant
    // `.map(t => t.field)` shape), so each push is by value with no per-element RC and no packed
    // struct-push. A heap/sealed OUTPUT element (`map(t => t)` / `map(t => {…})` producing `Trip[]` /
    // `Object[]`) is left to the per-stage path (the packed-struct-push repr boundary is out of scope).
    if is_inline_scalar(&out_elem_ty) {
    if let Some((lam_params, lam_body)) = inlinable_local_fn(&args[1], builder, ctx) {
        let terminal = terminal_effects(&args[1], &[], builder, ctx);
        let (base, stages) = extract_fuse_chain(&args[0], &terminal, builder, ctx);
        if !stages.is_empty() {
            let lam_params = lam_params.to_vec();
            let lam_body = lam_body.clone();
            let base_ty = base.ty();
            let read_elem_ty = combinator_read_elem_ty(base, builder, ctx);
            let (out, flat) = alloc_output_array(&out_elem_ty, result_type, builder);
            // WAVE D: flatMap-bearing chain → CPS loop nest; the terminal map runs per flattened element.
            if chain_has_flatmap(&stages) {
                let list = lower_expr(base, builder, ctx);
                emit_flatmap_fused_loop(list, &base_ty, &read_elem_ty, &stages, lam_params.len(),
                    builder, ctx, |val, val_ty, idx, b, c| {
                        let (mapped, mapped_ty) =
                            inline_lambda_body(&lam_params, &lam_body, &[(val, val_ty.clone()), (idx, Type::Int32)], b, c);
                        push_output(out, flat, &out_elem_ty, mapped, &mapped_ty, b);
                    });
                return out;
            }
            let iterable = LoopSource::lower(base, builder, ctx);
            emit_fused_loop(iterable, &base_ty, &read_elem_ty, &stages, takes_index(&lam_params, 1, &lam_body), builder, ctx,
                |val, val_ty, idx, _, _, b, c| {
                    let (mapped, mapped_ty) =
                        inline_lambda_body(&lam_params, &lam_body, &[(val, val_ty.clone()), (idx, Type::Int32)], b, c);
                    // `mapped` is the terminal lambda's freshly-owned result (+1) — MOVE into `out`.
                    push_output(out, flat, &out_elem_ty, mapped, &mapped_ty, b);
                });
            return out;
        }
    }
    }

    if let Some(zip) = match_zip_callback(&args[0], &args[1], 0, builder, ctx) {
        let lists = zip.lower_lists(builder, ctx);
        let (out, flat) = alloc_output_array_with_capacity(&out_elem_ty, result_type, Some(lists.len), builder);
        emit_index_loop_with_len(LoopSource::Values(lists.a), &lists.a_ty, &lists.a_elem_ty, lists.len, builder, ctx, |i, a, b, c| {
            let other = lists.b_elem(i, b);
            let idx = narrow_loop_index(i, b);
            let (mapped, mapped_ty) = inline_lambda_body(&zip.params, &zip.body,
                &[(a, lists.a_elem_ty.clone()), (other, lists.b_elem_ty.clone()), (idx, Type::Int32)], b, c);
            store_output(out, flat, &out_elem_ty, i, mapped, &mapped_ty, b);
        });
        finish_output(out, flat, lists.len, builder);
        return out;
    }

    let source = window_source(&args[0], &args[1], 0, &[], false, builder, ctx)
        .unwrap_or_else(|| LoopSource::lower(&args[0], builder, ctx));
    let out_cap = source.count(&iterable_ty, builder);

    // DEVIRTUALIZED FAST PATH (path-8-B): a BARE statically-known fn callback (`xs.map(square)`)
    // calls it DIRECTLY per element — no heap closure shell, no boxed-ABI wrapper, no indirect
    // dispatch — so LLVM can inline the body across the call. Args are coerced to the callee's
    // native param repr by `lower_coerce_arg` (same as any direct call).
    if let Some((target, native_params)) = bare_fn_call_target(&args[1], builder, ctx) {
        let (out, flat) = alloc_output_array_with_capacity(&out_elem_ty, result_type, Some(out_cap), builder);
        emit_index_loop_with_len(source, &iterable_ty, &elem_ty, out_cap, builder, ctx, |i, elem, b, _| {
            let idx = narrow_loop_index(i, b);
            let mapped = call_body_direct(
                target.clone(), &[(elem, elem_ty.clone()), (idx, Type::Int32)], &native_params, &cb_ret, b);
            store_output(out, flat, &out_elem_ty, i, mapped, &cb_ret, b);
        });
        finish_output(out, flat, out_cap, builder);
        return out;
    }

    // INLINE FAST PATH (PERFORMANCE.md § Combinator inlining and fusion + capturing-closure inline): a literal lambda — capturing OR not — is
    // spliced directly into the loop, its param bound to the element temp and its body lowered inline,
    // with no closure alloc and no per-element box/unbox/indirect call. Captured slots resolve through
    // the enclosing builder's bindings (see `inlinable_capturing_lambda`); the CFG back-edge is patched
    // latch-relative by `emit_index_loop` even when the inlined body emits its own blocks.
    if let Some((lam_params, lam_body)) = inlinable_local_fn(&args[1], builder, ctx) {
        let lam_params = lam_params.to_vec();
        let lam_body = lam_body.clone();
        let (out, flat) = alloc_output_array_with_capacity(&out_elem_ty, result_type, Some(out_cap), builder);
        // PATH-1 in-place packed iteration: `map(ts, x => x["a"])` over a packed sealed-scalar array
        // reads the mapped field by const-offset, NO per-element materialize. Gated to bodies that
        // use the element ONLY for scalar field reads (`x => x["a"]`, `(x,i) => x["a"]+i`); a
        // whole-value map (`x => x`, `x => {…x…}`) needs the materialized struct and falls through.
        if let Some(list) = source.list().filter(|_| is_sealed_scalar_array(&iterable_ty)
            && lam_params.first().map(|p| elem_view_eligible(p.slot, &lam_body, ctx)).unwrap_or(false))
        {
            let static_elem = iter_elem_type(&iterable_ty);
            emit_packed_index_loop_with_len(list, &iterable_ty, out_cap, builder, ctx, |i, array, b, c| {
                let idx = narrow_loop_index(i, b);
                let (mapped, mapped_ty) = inline_lambda_body_packed_view(
                    &lam_params, &lam_body, array, i, &static_elem, idx, b, c);
                store_output(out, flat, &out_elem_ty, i, mapped, &mapped_ty, b);
                // A tagged field read (`x => x["named"]`, a union) is a fresh +1 box the retaining push
                // left with the loop: give it up (stage 7).
            });
            finish_output(out, flat, out_cap, builder);
            return out;
        }
        emit_index_loop_with_len(source, &iterable_ty, &elem_ty, out_cap, builder, ctx, |i, elem, b, c| {
            // Optional 0-based SOURCE index; narrowed Int64→Int32. `inline_lambda_body` binds by the
            // lambda's OWN param count, so a 1-param `x => …` simply ignores this surplus arg.
            let idx = narrow_loop_index(i, b);
            let (mapped, mapped_ty) =
                inline_lambda_body(&lam_params, &lam_body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], b, c);
            // `mapped` is the lambda's freshly-owned result (+1) — MOVE it into the result array.
            store_output(out, flat, &out_elem_ty, i, mapped, &mapped_ty, b);
            // A PACKED sealed-array source materialized a fresh +1 element struct; the body read a
            // copy out of it (scalar field / re-boxed object), so release it or it leaks per element.
        });
        finish_output(out, flat, out_cap, builder);
        return out;
    }

    let f = lower_callback_in_safe_ctx(&args[1], builder, ctx);
    let (out, flat) = alloc_output_array_with_capacity(&out_elem_ty, result_type, Some(out_cap), builder);

    emit_index_loop_with_len(source, &iterable_ty, &elem_ty, out_cap, builder, ctx, |i, elem, b, _| {
        let idx = narrow_loop_index(i, b);
        let mapped = call_body_closure(f, &[(elem, elem_ty.clone()), (idx, Type::Int32)], &param_tys, &cb_ret, b);
        // `mapped` is the callback's freshly-owned result (+1) — MOVE it into the result array.
        store_output(out, flat, &out_elem_ty, i, mapped, &cb_ret, b);
    });
    finish_output(out, flat, out_cap, builder);
    out
}

/// The shortest source whose length `filter` reserves for: about 1 MB of elements.
const FILTER_RESERVE_FROM: i64 = 1 << 18;

/// Before the loop of a `filter` over `len` elements: reserve them all if there are many. The result
/// is the test `trim_filtered` branches on again. A counted range takes no memory for its elements,
/// so its length says nothing of what there is room for, and nothing is reserved.
fn reserve_filtered(source: LoopSource, out: Temp, len: Temp, builder: &mut FuncBuilder) -> Option<Temp> {
    if matches!(source, LoopSource::Counter { .. }) {
        return None;
    }
    let from = builder.const_temp(Const::Int(FILTER_RESERVE_FROM, Type::Int64));
    let large = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: large, op: BinOp::GtEq, lhs: len, rhs: from, operand_ty: Type::Int64, ty: Type::Bool });
    call_when(large, "lin_array_reserve_filtered", vec![out, len], builder);
    Some(large)
}

fn trim_filtered(out: Temp, large: Option<Temp>, builder: &mut FuncBuilder) {
    if let Some(large) = large {
        call_when(large, "lin_array_trim_filtered", vec![out], builder);
    }
}

fn call_when(cond: Temp, runtime_fn: &str, args: Vec<Temp>, builder: &mut FuncBuilder) {
    let call_block = builder.alloc_block("filter_large");
    let join_block = builder.alloc_block("filter_sized");
    builder.terminate(Terminator::CondJump { cond, then_block: call_block, else_block: join_block });
    builder.switch_to(call_block);
    let dst = builder.alloc_temp(Type::Null);
    builder.emit(Instruction::Call { dst, callee: CallTarget::Named(runtime_fn.to_string()), args, ret_ty: Type::Null });
    builder.terminate(Terminator::Jump(join_block));
    builder.switch_to(join_block);
}

/// `filter(iterable, pred)` → new array of elements where `pred(elem)` is true.
pub(crate) fn lower_filter(args: &[TypedExpr], result_type: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let iterable_ty = args[0].ty();
    let (param_tys, _) = callback_signature(&args[1]);

    // filter preserves the element type; storage matches it.
    let out_elem_ty = match result_type {
        Type::Array(t) | Type::Iterator(t) => (**t).clone(),
        // KEEP: lin_filter always returns Array(T) per the checker; AnyVal fallback is defensive for
        // any future call site where result_type is unexpectedly a stream/union/dynamic type.
        _ => Type::TypeVar(u32::MAX),
    };
    // Read at the source's PROVABLE representation (PERFORMANCE.md § Combinator inlining and fusion): flat scalar for a provably-flat
    // producer, else tagged AnyVal (sound for a `[]`+push array mistyped as flat).
    let elem_ty = combinator_read_elem_ty(&args[0], builder, ctx);

    // FUSED CHAIN (path-6 6a, Step 8.1 array-producing terminal): base.map/filter chain into THIS
    // filter's loop, building ONE result array in a single pass. Gated to a SCALAR output element
    // (the survivor a flat scalar, e.g. `xs.map(t => t.field).filter(x => x > k)`): each kept element
    // pushes by value with no per-element RC. A heap/sealed survivor (a `Trip[]`-preserving filter
    // chain) is left to the per-stage path — its packed/borrowed push RC is out of scope here.
    if is_inline_scalar(&out_elem_ty) {
        if let Some((lam_params, lam_body)) = inlinable_local_fn(&args[1], builder, ctx) {
            let terminal = terminal_effects(&args[1], &[], builder, ctx);
        let (base, stages) = extract_fuse_chain(&args[0], &terminal, builder, ctx);
            if !stages.is_empty() {
                let lam_params = lam_params.to_vec();
                let lam_body = lam_body.clone();
                let base_ty = base.ty();
                let read_elem_ty = combinator_read_elem_ty(base, builder, ctx);
                let (out, flat) = alloc_output_array(&out_elem_ty, result_type, builder);
                // WAVE D: a flatMap-bearing chain → CPS loop nest; the terminal filter runs per
                // flattened element. The survivor is a flat scalar (gated `is_inline_scalar` above),
                // so a kept element pushes by value (no RC) and a dropped one is discarded — the
                // `fm_reclaim_elem` (no-op for a scalar) keeps the consume-site discipline uniform.
                if chain_has_flatmap(&stages) {
                    let list = lower_expr(base, builder, ctx);
                    emit_flatmap_fused_loop(list, &base_ty, &read_elem_ty, &stages, lam_params.len(),
                        builder, ctx, |val, val_ty, idx, b, c| {
                            let (pred_raw, pred_ty) = inline_lambda_body(
                                &lam_params, &lam_body, &[(val, val_ty.clone()), (idx, Type::Int32)], b, c);
                            let keep = if matches!(pred_ty, Type::Bool) {
                                pred_raw
                            } else {
                                let d = b.alloc_temp(Type::Bool);
                                b.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
                                d
                            };
                            let keep_block = b.alloc_block("fm_ffilter_keep");
                            let drop_block = b.alloc_block("fm_ffilter_drop");
                            let join_block = b.alloc_block("fm_ffilter_skip");
                            b.terminate(Terminator::CondJump { cond: keep, then_block: keep_block, else_block: drop_block });
                            // KEEP: push the scalar by value (gated), then reclaim the survivor (no-op
                            // for a scalar — keeps the consume-site discipline uniform with the engine).
                            b.switch_to(keep_block);
                            push_output(out, flat, &out_elem_ty, val, &val_ty, b);
                            b.terminate(Terminator::Jump(join_block));
                            // DROP: reclaim the discarded survivor (no-op scalar).
                            b.switch_to(drop_block);
                            b.terminate(Terminator::Jump(join_block));
                            b.switch_to(join_block);
                        });
                    return out;
                }
                let iterable = LoopSource::lower(base, builder, ctx);
                emit_fused_loop(iterable, &base_ty, &read_elem_ty, &stages, takes_index(&lam_params, 1, &lam_body), builder, ctx,
                    |val, val_ty, idx, _src_elem, _src_elem_ty, b, c| {
                        // The survivor `val` is a flat scalar (gated). Run the terminal predicate; on
                        // keep, push the scalar by value (no RC, no retain); on drop, discard. The
                        // upstream stages already reclaimed any source materialize before producing the
                        // scalar survivor, so there is nothing to free here either way.
                        let (pred_raw, pred_ty) = inline_lambda_body(
                            &lam_params, &lam_body, &[(val, val_ty.clone()), (idx, Type::Int32)], b, c);
                        let keep = if matches!(pred_ty, Type::Bool) {
                            pred_raw
                        } else {
                            let d = b.alloc_temp(Type::Bool);
                            b.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
                            d
                        };
                        let keep_block = b.alloc_block("ffilter_keep");
                        let join_block = b.alloc_block("ffilter_skip");
                        b.terminate(Terminator::CondJump { cond: keep, then_block: keep_block, else_block: join_block });
                        b.switch_to(keep_block);
                        push_output(out, flat, &out_elem_ty, val, &val_ty, b);
                        b.terminate(Terminator::Jump(join_block));
                        b.switch_to(join_block);
                    });
                return out;
            }
        }
    }

    let source = LoopSource::lower(&args[0], builder, ctx);
    let len = source.len(&iterable_ty, builder);

    // DEVIRTUALIZED FAST PATH (path-8-B): a BARE statically-known predicate (`xs.filter(isEven)`)
    // is called DIRECTLY per element — no closure shell / boxed-ABI / indirect dispatch. The
    // predicate's native return is Bool (i1); `call_body_direct` coerces the element arg to the
    // native param repr. The keep/skip split + element-box reclaim is byte-for-byte the closure path.
    if let Some((target, native_params)) = bare_fn_call_target(&args[1], builder, ctx) {
        let (out, flat) = alloc_output_array(&out_elem_ty, result_type, builder);
        let large = reserve_filtered(source, out, len, builder);
        emit_index_loop_with_len(source, &iterable_ty, &elem_ty, len, builder, ctx, |i, elem, b, _| {
            let idx = narrow_loop_index(i, b);
            let keep = call_body_direct(
                target.clone(), &[(elem, elem_ty.clone()), (idx, Type::Int32)], &native_params, &Type::Bool, b);
            let keep_block = b.alloc_block("filter_keep");
            let drop_block = b.alloc_block("filter_drop");
            let join_block = b.alloc_block("filter_skip");
            b.terminate(Terminator::CondJump { cond: keep, then_block: keep_block, else_block: drop_block });
            b.switch_to(keep_block);
            push_output(out, flat, &out_elem_ty, elem, &elem_ty, b);
            b.terminate(Terminator::Jump(join_block));
            b.switch_to(drop_block);
            b.terminate(Terminator::Jump(join_block));
            b.switch_to(join_block);
        });
        trim_filtered(out, large, builder);
        return out;
    }

    // INLINE FAST PATH (PERFORMANCE.md § Combinator inlining and fusion + capturing-closure inline): a literal predicate lambda — capturing
    // OR not — is spliced into the loop; its body's Bool result drives the keep/skip split directly —
    // no closure, no boxed call. Captured slots resolve through the enclosing builder's bindings; the
    // keep/skip blocks the body and the predicate join emit are patched latch-relative by
    // `emit_index_loop`.
    if let Some((lam_params, lam_body)) = inlinable_local_fn(&args[1], builder, ctx) {
        let lam_params = lam_params.to_vec();
        let lam_body = lam_body.clone();
        let (out, flat) = alloc_output_array(&out_elem_ty, result_type, builder);
        let large = reserve_filtered(source, out, len, builder);
        emit_index_loop_with_len(source, &iterable_ty, &elem_ty, len, builder, ctx, |i, elem, b, c| {
            // Optional 0-based SOURCE index (the source position, even though filter's OUTPUT
            // position differs); narrowed Int64→Int32. Ignored by a 1-param predicate.
            let idx = narrow_loop_index(i, b);
            let (pred_raw, pred_ty) =
                inline_lambda_body(&lam_params, &lam_body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], b, c);
            // Coerce the predicate result to an i1 Bool (a concrete-Bool body needs no coercion;
            // an AnyVal/boxed-bool body is unboxed via Coerce).
            let keep = if matches!(pred_ty, Type::Bool) {
                pred_raw
            } else {
                let d = b.alloc_temp(Type::Bool);
                b.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
                d
            };
            let keep_block = b.alloc_block("filter_keep");
            let drop_block = b.alloc_block("filter_drop");
            let join_block = b.alloc_block("filter_skip");
            b.terminate(Terminator::CondJump { cond: keep, then_block: keep_block, else_block: drop_block });
            b.switch_to(keep_block);
            // KEEP: `elem` is BORROWED from the source array — the result array must take its own
            // reference (retain on a tagged concrete-rc push; see `push_output`). A union element is
            // pushed by the retaining `lin_push_dyn`, so the per-element box still owns its +1:
            // release it fully (shell AND inner), exactly as on the drop path (#202).
            push_output(out, flat, &out_elem_ty, elem, &elem_ty, b);
            b.terminate(Terminator::Jump(join_block));
            b.switch_to(drop_block);
            // SKIP: the element is dropped, nothing owns it — FULLY release the per-element box
            // (shell + the inner +1 that `lin_array_get_tagged` retained), else every skipped
            // element's inner leaks (the `filter`-over-`split` residual).
            b.terminate(Terminator::Jump(join_block));
            b.switch_to(join_block);
        });
        trim_filtered(out, large, builder);
        return out;
    }

    let pred = lower_callback_in_safe_ctx(&args[1], builder, ctx);
    let (out, flat) = alloc_output_array(&out_elem_ty, result_type, builder);
    let large = reserve_filtered(source, out, len, builder);
    emit_index_loop_with_len(source, &iterable_ty, &elem_ty, len, builder, ctx, |i, elem, b, _| {
        let idx = narrow_loop_index(i, b);
        let keep = call_body_closure(pred, &[(elem, elem_ty.clone()), (idx, Type::Int32)], &param_tys, &Type::Bool, b);
        let keep_block = b.alloc_block("filter_keep");
        let drop_block = b.alloc_block("filter_drop");
        let join_block = b.alloc_block("filter_skip");
        b.terminate(Terminator::CondJump { cond: keep, then_block: keep_block, else_block: drop_block });
        b.switch_to(keep_block);
        // KEEP: retain on the tagged concrete-rc push, then reclaim the box shell.
        push_output(out, flat, &out_elem_ty, elem, &elem_ty, b);
        b.terminate(Terminator::Jump(join_block));
        b.switch_to(drop_block);
        // SKIP: fully release the dropped element's box.
        b.terminate(Terminator::Jump(join_block));
        b.switch_to(join_block);
    });
    trim_filtered(out, large, builder);
    out
}

/// WAVE D: fused `base.<…flatMap…>.reduce(init, f)` over a SCALAR accumulator. A flatMap chain is a
/// loop nest, so the accumulator can't ride a single loop phi (the linear `lower_fused_reduce` model);
/// instead it lives in a heap cell carried through the CPS engine. At the terminal we load the cell,
/// fold `acc = f(acc, survivor, outIdx)`, store it back. The accumulator is a concrete scalar (the
/// caller gates `is_inline_scalar(result_type)`), so the cell store is a plain write (no RC) and the
/// cell free reclaims only the allocation. The reducer's optional 3rd param is the OUTPUT index.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_fused_reduce_flatmap(
    base: &TypedExpr,
    stages: &[FuseStage],
    reducer_params: &[TypedParam],
    reducer_body: &TypedExpr,
    init_expr: &TypedExpr,
    init_ty: &Type,
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    let base_ty = base.ty();
    let acc_ty = result_type.clone();
    let read_elem_ty = combinator_read_elem_ty(base, builder, ctx);
    let iterable = lower_expr(base, builder, ctx);
    let init_raw = lower_expr(init_expr, builder, ctx);
    let init = coerce_arg_to_param_repr(init_raw, init_ty, &acc_ty, builder);
    // Accumulator cell (scalar — no value RC on store/free).
    let acc_cell = builder.alloc_temp(Type::TypeVar(u32::MAX));
    builder.emit(Instruction::MakeCell { dst: acc_cell, init, ty: acc_ty.clone(), stack: true });
    // The reducer's index is its THIRD param; allocate an output counter only if it's declared.
    let want_out_idx = reducer_params.len() >= 3;
    emit_flatmap_fused_loop(iterable, &base_ty, &read_elem_ty, stages,
        if want_out_idx { 2 } else { 1 }, builder, ctx,
        |sv, sv_ty, out_idx, b, c| {
            let cur = b.alloc_temp(acc_ty.clone());
            b.emit(Instruction::CellGet { dst: cur, cell: acc_cell, ty: acc_ty.clone() });
            let (acc_next_raw, acc_next_ty) = inline_lambda_body(
                reducer_params, reducer_body,
                &[(cur, acc_ty.clone()), (sv, sv_ty.clone()), (out_idx, Type::Int32)], b, c);
            let acc_next = coerce_arg_to_param_repr(acc_next_raw, &acc_next_ty, &acc_ty, b);
            b.emit(Instruction::CellSet { cell: acc_cell, value: acc_next, ty: acc_ty.clone() });
            // The reducer READ the survivor (a fold consumes by reference) — reclaim it (no-op scalar).
        });
    // The terminal counter (position = stages.len()) was allocated INSIDE emit_flatmap_fused_loop, but
    // the accumulator cell is ours — load the final value and free the cell.
    let result = builder.alloc_temp(acc_ty.clone());
    builder.emit(Instruction::CellGet { dst: result, cell: acc_cell, ty: acc_ty.clone() });
    builder.emit(Instruction::FreeCell { cell: acc_cell, ty: acc_ty.clone(), stack: true });
    result
}

/// `reduce(iterable, init, f)` → fold `acc = f(acc, elem)` over the elements.
/// The reducer `f` takes `(AnyVal, AnyVal)`, so the accumulator and element are carried as
/// AnyVal (boxed); the final accumulator is coerced back to `result_type`.
/// Fused base.<map/filter...>.reduce(init, f) over a scalar accumulator (path-6 6a): a single loop
/// over the BASE source whose body reads the element, applies the transformer `stages` inline (a
/// filter skip carries the accumulator UNCHANGED to the latch; a map rebinds the carried value), then
/// folds acc = f(acc, survivor). No intermediate array per stage, no per-stage closure call. The
/// accumulator is carried UNBOXED through a value phi (gated to a scalar result_type by the caller).
#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_fused_reduce(
    base: &TypedExpr,
    stages: &[FuseStage],
    reducer_params: &[TypedParam],
    reducer_body: &TypedExpr,
    init_expr: &TypedExpr,
    init_ty: &Type,
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    let iterable_ty = base.ty();
    let acc_ty = result_type.clone();
    let read_elem_ty = combinator_read_elem_ty(base, builder, ctx);

    let source = LoopSource::lower(base, builder, ctx);
    let init_raw = lower_expr(init_expr, builder, ctx);
    let init = coerce_arg_to_param_repr(init_raw, init_ty, &acc_ty, builder);

    let len = source.len(&iterable_ty, builder);
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let counters = linear_alloc_counters(stages, takes_index(reducer_params, 2, reducer_body), builder);

    let preheader = builder.current_block;
    let header = builder.alloc_block("freduce_header");
    let body = builder.alloc_block("freduce_body");
    let latch = builder.alloc_block("freduce_latch");
    let exit = builder.alloc_block("freduce_exit");

    let i = builder.alloc_temp(Type::Int64);
    let i_next = builder.alloc_temp(Type::Int64);
    let acc = builder.alloc_temp(acc_ty.clone());
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(header);
    builder.emit(Instruction::Phi {
        dst: i, ty: Type::Int64, incomings: vec![(zero, preheader), (i_next, latch)],
    });
    builder.emit(Instruction::Phi {
        dst: acc, ty: acc_ty.clone(), incomings: vec![(init, preheader), (acc, latch)],
    });
    let cond = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary {
        dst: cond, op: BinOp::Lt, lhs: i, rhs: len, operand_ty: Type::Int64, ty: Type::Bool,
    });
    builder.terminate(Terminator::CondJump { cond, then_block: body, else_block: exit });

    builder.switch_to(body);
    let idx = narrow_loop_index(i, builder);
    let elem = source.elem(&iterable_ty, &read_elem_ty, i, builder);
    // Every latch predecessor contributes (acc value, predecessor): a SKIPPED element carries the
    // unchanged `acc`; a KEPT element carries the folded `acc_next`.
    let mut acc_incomings: Vec<(Temp, BlockId)> = Vec::new();
    let survivor = apply_fuse_stages_reduce(
        stages, elem, read_elem_ty.clone(), &iterable_ty, idx, &counters, acc, latch, &mut acc_incomings, builder, ctx,
    );
    if let Some((sv, sv_ty, idx)) = survivor {
        let (acc_next_raw, acc_next_ty) = inline_lambda_body(
            reducer_params, reducer_body,
            &[(acc, acc_ty.clone()), (sv, sv_ty.clone()), (idx, Type::Int32)], builder, ctx,
        );
        let acc_next = coerce_arg_to_param_repr(acc_next_raw, &acc_next_ty, &acc_ty, builder);
        if sv == elem {
        } else {
            // A map stage produced a FRESH survivor (e.g. a projected heap value) distinct from the
            // source element. The reducer READ it (a fold consumes by reference, producing the scalar
            // acc), so nothing else owns it — release it or it leaks one per element. A scalar
            // survivor `Release` is a no-op; a heap survivor (string/object) is reclaimed.
        }
        let keep_latch_pred = builder.current_block;
        builder.terminate(Terminator::Jump(latch));
        acc_incomings.push((acc_next, keep_latch_pred));
    }

    builder.switch_to(latch);
    let acc_latch = builder.alloc_temp(acc_ty.clone());
    builder.emit(Instruction::Phi { dst: acc_latch, ty: acc_ty.clone(), incomings: acc_incomings });
    let one = builder.const_temp(Const::Int(1, Type::Int64));
    builder.emit(Instruction::Binary {
        dst: i_next, op: BinOp::Add, lhs: i, rhs: one, operand_ty: Type::Int64, ty: Type::Int64,
    });
    builder.terminate(Terminator::Jump(header));
    builder.patch_phi_incoming_value(header, acc, acc, acc_latch, latch);

    builder.switch_to(exit);
    fm_free_counters(&counters, builder);
    acc
}

/// Like `apply_fuse_stages`, but for the FUSED REDUCE loop: a filter skip carries the unchanged
/// accumulator `acc` to the shared `latch`. Returns the surviving (value, type) on the keep path.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_fuse_stages_reduce(
    stages: &[FuseStage],
    mut elem: Temp,
    mut elem_ty: Type,
    _: &Type,
    idx: Temp,
    counters: &[Option<Temp>],
    acc: Temp,
    latch: BlockId,
    acc_incomings: &mut Vec<(Temp, BlockId)>,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<(Temp, Type, Temp)> {
    for (pos, stage) in stages.iter().enumerate() {
        let idx = stage_index(counters, pos, idx, builder);
        match stage {
            FuseStage::Filter { params, body } => {
                let (pred_raw, pred_ty) =
                    inline_lambda_body(params, body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], builder, ctx);
                let keep = if matches!(pred_ty, Type::Bool) {
                    pred_raw
                } else {
                    let d = builder.alloc_temp(Type::Bool);
                    builder.emit(Instruction::Coerce { dst: d, src: pred_raw, from_ty: pred_ty, to_ty: Type::Bool });
                    d
                };
                let keep_block = builder.alloc_block("freduce_keep");
                let drop_block = builder.alloc_block("freduce_drop");
                builder.terminate(Terminator::CondJump { cond: keep, then_block: keep_block, else_block: drop_block });
                builder.switch_to(drop_block);
                let drop_pred = builder.current_block;
                builder.terminate(Terminator::Jump(latch));
                acc_incomings.push((acc, drop_pred));
                builder.switch_to(keep_block);
            }
            FuseStage::Map { params, body, out_elem_ty } => {
                let (mapped, mapped_ty) =
                    inline_lambda_body(params, body, &[(elem, elem_ty.clone()), (idx, Type::Int32)], builder, ctx);
                elem = mapped;
                elem_ty = if matches!(mapped_ty, Type::TypeVar(_)) { out_elem_ty.clone() } else { mapped_ty };
            }
            // flatMap chains route to the CPS engine before reaching this linear reduce applier.
            FuseStage::FlatMap { .. } => unreachable!("flatMap chains use the CPS fusion engine"),
        }
    }
    let idx = stage_index(counters, stages.len(), idx, builder);
    Some((elem, elem_ty, idx))
}

pub(crate) fn lower_reduce(args: &[TypedExpr], result_type: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    scoped(builder, |b| lower_reduce_step(args, result_type, b, ctx))
}

/// The function `callback` only forwards its parameters to, when that is one `reduce` inlines
/// ([`LowerCtx::record_reducers`]). A function passed by name arrives as such a lambda.
fn named_record_reducer(callback: &TypedExpr, ctx: &LowerCtx) -> Option<(usize, TypedExpr)> {
    let TypedExpr::Function { params, body, .. } = callback else { return None };
    let TypedExpr::Call { func, args, partial: false, .. } = &**body else { return None };
    let TypedExpr::LocalGet { slot, .. } = &**func else { return None };
    let reducer = ctx.record_reducers.get(slot)?;
    let TypedExpr::Function { params: taken, .. } = reducer else { return None };
    let forwarded = args.len() == params.len()
        && args.iter().zip(params).all(|(a, p)| matches!(a, TypedExpr::LocalGet { slot, .. } if *slot == p.slot))
        && taken.len() == params.len()
        && taken.iter().zip(params).all(|(t, p)| t.ty == p.ty);
    forwarded.then(|| (*slot, reducer.clone()))
}

fn lower_reduce_step(args: &[TypedExpr], result_type: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let json = Type::TypeVar(u32::MAX);

    if let Some((slot, reducer)) = named_record_reducer(&args[2], ctx) {
        let mut args = args.to_vec();
        args[2] = reducer.clone();
        // Not again inside its own body, where it may fold with a reducer that folds with it.
        ctx.record_reducers.remove(&slot);
        let folded = lower_reduce_step(&args, result_type, builder, ctx);
        ctx.record_reducers.insert(slot, reducer);
        return folded;
    }

    // FUSED CHAIN: the stages of an inlinable map/filter/flatMap chain run inside the reduce loop.
    if let Some((lam_params, lam_body)) = inlinable_local_fn(&args[2], builder, ctx) {
        let terminal = terminal_effects(&args[2], &[&args[1]], builder, ctx);
        let (base, stages) = extract_fuse_chain(&args[0], &terminal, builder, ctx);
        // A flatMap loop nest has no single back-edge for an accumulator phi, and the cell it uses
        // instead holds scalars only.
        let accumulates = is_inline_scalar(result_type)
            || (!chain_has_flatmap(&stages) && !float_fold_would_stall(result_type, &stages));
        if !stages.is_empty() && accumulates {
            let lam_params = lam_params.to_vec();
            let lam_body = lam_body.clone();
            let init_ty = args[1].ty();
            if chain_has_flatmap(&stages) {
                return lower_fused_reduce_flatmap(
                    base, &stages, &lam_params, &lam_body, &args[1], &init_ty, result_type, builder, ctx);
            }
            return lower_fused_reduce(base, &stages, &lam_params, &lam_body, &args[1], &init_ty, result_type, builder, ctx);
        }
    }

    let iterable_ty = args[0].ty();
    let (param_tys, _) = callback_signature(&args[2]);
    // Read at the source's PROVABLE representation (PERFORMANCE.md § Combinator inlining and fusion): a flat scalar for a provably-flat
    // producer, else the tagged AnyVal read (sound for a `[]`+push array mistyped as flat).
    let elem_ty = combinator_read_elem_ty(&args[0], builder, ctx);
    let init_ty = args[1].ty();

    let acc_is_raw = is_inline_scalar(result_type)
        || (matches!(result_type,
            Type::Map { .. } | Type::Object { .. } | Type::Str | Type::Array(_) | Type::FixedArray(_))
            && !is_union_ty(result_type));
    // A `zip(a, b)` receiver is walked as its two lists (`lower/zip.rs`).
    let zip = if acc_is_raw { match_zip_callback(&args[0], &args[2], 1, builder, ctx) } else { None };
    let lists = zip.as_ref().map(|z| z.lower_lists(builder, ctx));
    let source = match &lists {
        Some(lists) => LoopSource::Values(lists.a),
        None => acc_is_raw
            .then(|| window_source(&args[0], &args[2], 1, &[&args[1]], true, builder, ctx))
            .flatten()
            .unwrap_or_else(|| LoopSource::lower(&args[0], builder, ctx)),
    };
    let elem_ty = lists.as_ref().map_or(elem_ty, |l| l.a_elem_ty.clone());

    // INLINE PATH (PERFORMANCE.md § Combinator inlining and fusion): an inlinable reducer with a concrete accumulator
    // (an unboxed scalar, or the raw pointer of a string, map, object, record or array) carries it in the
    // loop phi in its own representation and splices the body in: no box, unbox or closure call per
    // element. Ownership insertion places the accumulator's references. A union or AnyVal accumulator
    // takes the boxed path below, whose phi carries a box.
    if acc_is_raw {
        let callback = match &zip {
            Some(z) => Some((z.params.clone(), z.body.clone())),
            None => inlinable_local_fn(&args[2], builder, ctx).map(|(p, b)| (p.to_vec(), b.clone())),
        };
        if let Some((lam_params, lam_body)) = callback {
            let acc_ty = result_type.clone();
            let init_raw = lower_expr(&args[1], builder, ctx);
            // The init must match the accumulator representation.
            let init = coerce_arg_to_param_repr(init_raw, &init_ty, &acc_ty, builder);

            // Tag-checked length (0 for a non-array AnyVal) when union. See emit_iterable_len.
            let iterable_ty = lists.as_ref().map_or_else(|| iterable_ty.clone(), |l| l.a_ty.clone());
            let len = match &lists {
                Some(lists) => lists.len,
                None => source.len(&iterable_ty, builder),
            };
            let zero = builder.const_temp(Const::Int(0, Type::Int64));

            let preheader = builder.current_block;
            let header = builder.alloc_block("reduce_header");
            let body = builder.alloc_block("reduce_body");
            let exit = builder.alloc_block("reduce_exit");

            let i = builder.alloc_temp(Type::Int64);
            let i_next = builder.alloc_temp(Type::Int64);
            let acc = builder.alloc_temp(acc_ty.clone());
            builder.terminate(Terminator::Jump(header));

            builder.switch_to(header);
            builder.emit(Instruction::Phi {
                dst: i, ty: Type::Int64, incomings: vec![(zero, preheader), (i_next, body)],
            });
            // The accumulator phi back-edge value is filled in after the body is lowered (the body
            // may switch blocks, e.g. an `if` inside the reducer — `patch_phi_incoming`).
            builder.emit(Instruction::Phi {
                dst: acc, ty: acc_ty.clone(), incomings: vec![(init, preheader), (acc, body)],
            });
            let cond = builder.alloc_temp(Type::Bool);
            builder.emit(Instruction::Binary {
                dst: cond, op: BinOp::Lt, lhs: i, rhs: len, operand_ty: Type::Int64, ty: Type::Bool,
            });
            builder.terminate(Terminator::CondJump { cond, then_block: body, else_block: exit });

            builder.switch_to(body);
            // PATH-1 in-place packed iteration: a reducer `(acc, x) => acc + x["a"]` over a packed
            // sealed-scalar array whose body uses the ELEMENT param (index 1) ONLY for scalar field
            // reads → bind that param to a borrowed (array, index) view (const-offset reads, no
            // materialize).
            let packed_values = match source {
                LoopSource::Values(list) | LoopSource::Range { list, .. }
                    if lists.is_none() && is_sealed_scalar_array(&iterable_ty)
                    && lam_params.get(1).is_some_and(|p| elem_view_eligible(p.slot, &lam_body, ctx)) => Some(list),
                _ => None,
            };
            let (acc_next_raw, acc_next_ty) = if let Some(list) = packed_values {
                let position = match source {
                    LoopSource::Range { from, .. } => window_position(from, i, builder),
                    _ => i,
                };
                let static_elem = iter_elem_type(&iterable_ty);
                let idx = narrow_loop_index(i, builder);
                if let Some(p) = lam_params.first() {
                    let bound = coerce_arg_to_param_repr(acc, &acc_ty, &p.ty, builder);
                    builder.slots.insert(p.slot, bound);
                }
                if let Some(p) = lam_params.get(1) {
                    ctx.packed_elem_slots.insert(p.slot, (list, position, static_elem.clone()));
                }
                if let Some(p) = lam_params.get(2) {
                    let b = coerce_arg_to_param_repr(idx, &Type::Int32, &p.ty, builder);
                    builder.slots.insert(p.slot, b);
                }
                begin_ret_exit(builder, lam_body.ty());
                let raw = lower_expr(&lam_body, builder, ctx);
                let raw_ty = builder.temp_types.get(&raw).cloned().unwrap_or_else(|| lam_body.ty());
                let (raw, bty) = finish_ret_exit(builder, raw, raw_ty);
                if let Some(p) = lam_params.get(1) { ctx.packed_elem_slots.remove(&p.slot); }
                (raw, bty)
            } else {
                let elem = source.elem(&iterable_ty, &elem_ty, i, builder);
                // acc_next = <lambda body>(acc, elem, i), inlined. The reducer params are (acc, elem)
                // plus the OPTIONAL 0-based SOURCE index `i` (narrowed Int64→Int32). A 2-param
                // `(acc, x) => …` reducer ignores the surplus index arg.
                let mut call_args = vec![(acc, acc_ty.clone()), (elem, elem_ty.clone())];
                if let Some(lists) = &lists {
                    call_args.push((lists.b_elem(i, builder), lists.b_elem_ty.clone()));
                }
                call_args.push((narrow_loop_index(i, builder), Type::Int32));
                inline_lambda_body(&lam_params, &lam_body, &call_args, builder, ctx)
            };
            let acc_next = coerce_arg_to_param_repr(acc_next_raw, &acc_next_ty, &acc_ty, builder);
            let one = builder.const_temp(Const::Int(1, Type::Int64));
            builder.emit(Instruction::Binary {
                dst: i_next, op: BinOp::Add, lhs: i, rhs: one, operand_ty: Type::Int64, ty: Type::Int64,
            });
            // The body may have switched blocks; patch both phis' back-edge predecessors + the acc
            // phi's incoming value to the actual loop-back block / computed accumulator.
            let back_block = builder.current_block;
            builder.terminate(Terminator::Jump(header));
            builder.patch_phi_incoming(header, i, body, back_block);
            builder.patch_phi_incoming_value(header, acc, acc, acc_next, back_block);

            builder.switch_to(exit);
            return acc;
        }
    }

    // DEVIRTUALIZED FAST PATH (path-8-B generalized): a BARE statically-known reducer
    // (`xs.reduce(init, add)`) calls it DIRECTLY per element — no closure shell, no boxed-ABI
    // wrapper, no indirect dispatch — so LLVM can inline the body. The accumulator phi uses the
    // declared `result_type` when it is a scalar (unboxed); otherwise falls back to AnyVal like the
    // generic path below (a heap/union accumulator must ride a uniform boxed pointer through the phi).
    if let Some((target, native_params)) = bare_fn_call_target(&args[2], builder, ctx) {
        let native_ret = match args[2].ty() {
            Type::Function { ret, .. } => *ret,
            _ => result_type.clone(),
        };
        let acc_ty = if is_inline_scalar(result_type) { result_type.clone() } else { json.clone() };
        let init_raw = lower_expr(&args[1], builder, ctx);
        let init = coerce_arg_to_param_repr(init_raw, &init_ty, &acc_ty, builder);
        let read_elem_ty = if is_inline_scalar(&elem_ty) { elem_ty.clone() } else { json.clone() };

        let len = source.len(&iterable_ty, builder);
        let zero = builder.const_temp(Const::Int(0, Type::Int64));
        let preheader = builder.current_block;
        let header = builder.alloc_block("reduce_header");
        let body_blk = builder.alloc_block("reduce_body");
        let exit = builder.alloc_block("reduce_exit");
        let i = builder.alloc_temp(Type::Int64);
        let i_next = builder.alloc_temp(Type::Int64);
        let acc = builder.alloc_temp(acc_ty.clone());
        let acc_next = builder.alloc_temp(acc_ty.clone());
        builder.terminate(Terminator::Jump(header));
        builder.switch_to(header);
        builder.emit(Instruction::Phi {
            dst: i, ty: Type::Int64, incomings: vec![(zero, preheader), (i_next, body_blk)],
        });
        builder.emit(Instruction::Phi {
            dst: acc, ty: acc_ty.clone(), incomings: vec![(init, preheader), (acc_next, body_blk)],
        });
        let cond = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary {
            dst: cond, op: BinOp::Lt, lhs: i, rhs: len, operand_ty: Type::Int64, ty: Type::Bool,
        });
        builder.terminate(Terminator::CondJump { cond, then_block: body_blk, else_block: exit });
        builder.switch_to(body_blk);
        let elem = source.elem(&iterable_ty, &read_elem_ty, i, builder);
        let idx = narrow_loop_index(i, builder);
        // Direct call: pass (acc, elem, idx) coerced to callee's native params. call_body_direct
        // truncates to the declared arity so a 2-param reducer ignores the index arg.
        let new_acc = call_body_direct(
            target, &[(acc, acc_ty.clone()), (elem, read_elem_ty.clone()), (idx, Type::Int32)],
            &native_params, &native_ret, builder);
        // Coerce the direct-call result back to the phi's accumulator type.
        let new_acc_coerced = coerce_arg_to_param_repr(new_acc, &native_ret, &acc_ty, builder);
        let one = builder.const_temp(Const::Int(1, Type::Int64));
        builder.emit(Instruction::Binary {
            dst: i_next, op: BinOp::Add, lhs: i, rhs: one, operand_ty: Type::Int64, ty: Type::Int64,
        });
        let back_block = builder.current_block;
        builder.terminate(Terminator::Jump(header));
        builder.patch_phi_incoming(header, i, body_blk, back_block);
        builder.patch_phi_incoming_value(header, acc, acc_next, new_acc_coerced, back_block);
        builder.switch_to(exit);
        // A union result is the box itself, except a sum type, which callers hold as a `*SumNode`.
        let boxed_result = is_union_ty(result_type) && !crate::repr::sum_type_eligible(result_type);
        let result = if boxed_result || acc_ty == *result_type {
            acc
        } else {
            let out = builder.alloc_temp(result_type.clone());
            builder.emit(Instruction::Coerce {
                dst: out, src: acc, from_ty: acc_ty, to_ty: result_type.clone(),
            });
            out
        };
        return result;
    }

    let init_raw = lower_expr(&args[1], builder, ctx);
    let copy = super::coerce::copy_map_record(init_raw, &init_ty, result_type, builder);
    let (init_raw, init_ty) = if copy == init_raw { (init_raw, init_ty) } else { (copy, result_type.clone()) };
    // A sum-eligible init is physically a raw `*SumNode`; the boxed-AnyVal phi (and the closure ABI's
    // boxed params) need it materialized into an AnyVal box first.
    let init = if crate::repr::sum_type_eligible(&init_ty) {
        let boxed = builder.alloc_temp(json.clone());
        builder.emit(Instruction::Coerce {
            dst: boxed, src: init_raw, from_ty: init_ty.clone(), to_ty: json.clone(),
        });
        boxed
    } else {
        // The phi owns every accumulator box, so the init must be an independently-owned +1 box:
        // a union init may alias a borrowed local, and a freshly boxed concrete init shares its
        // inner payload with the raw value that its own scope still releases.
        let boxed = box_to_json(init_raw, &init_ty, builder);
        if is_sealed_scalar_repr(&init_ty) || is_nullable_sealed_record(&init_ty) || is_nullable_sum(&init_ty) {
            // (A nullable record is boxed the same way, `lin_box_record` on the non-null arm.)
            // Boxing a sealed record (`lin_box_record`) RETAINS the struct, so the fresh box already
            // owns an independent +1 on it: take the box as the phi's owned accumulator. Cloning it
            // and freeing only the shell (below) would strand the box's retain — one leaked sealed
            // struct per reduce call (#220).
            boxed
        } else {
            let owned = builder.alloc_temp(json.clone());
            builder.emit(Instruction::Copy { dst: owned, src: boxed });
            owned
        }
    };
    let f = lower_callback_in_safe_ctx(&args[2], builder, ctx);

    // Tag-checked length (0 for a non-array AnyVal) when union. See emit_iterable_len.
    let len = source.len(&iterable_ty, builder);
    let zero = builder.const_temp(Const::Int(0, Type::Int64));

    let preheader = builder.current_block;
    let header = builder.alloc_block("reduce_header");
    let body = builder.alloc_block("reduce_body");
    let exit = builder.alloc_block("reduce_exit");

    let i = builder.alloc_temp(Type::Int64);
    let i_next = builder.alloc_temp(Type::Int64);
    let acc = builder.alloc_temp(json.clone());
    let acc_next = builder.alloc_temp(json.clone());
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(header);
    builder.emit(Instruction::Phi {
        dst: i, ty: Type::Int64, incomings: vec![(zero, preheader), (i_next, body)],
    });
    builder.emit(Instruction::Phi {
        dst: acc, ty: json.clone(), incomings: vec![(init, preheader), (acc_next, body)],
    });
    let cond = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary {
        dst: cond, op: BinOp::Lt, lhs: i, rhs: len, operand_ty: Type::Int64, ty: Type::Bool,
    });
    builder.terminate(Terminator::CondJump { cond, then_block: body, else_block: exit });

    builder.switch_to(body);
    // Read the element at the TAGGED (AnyVal) representation, not its concrete static type. The
    // per-iteration `ReleaseIfDistinct` below relies on the element being a freshly-OWNED +1 box
    // (the `lin_array_get_tagged` contract). A concrete heap element type (e.g. a monomorphized
    // `String` from a generic `reduce<T>`) would instead lower the Index to the BORROWED
    // `lin_array_get`, so releasing it each iteration over-releases the array's own reference and
    // frees live elements (a non-mutating reducer then returns a dangling pointer → blank/garbage).
    // A flat scalar element keeps its concrete read (no owned box to balance); only heap/union
    // elements are forced tagged here.
    let read_elem_ty = if is_inline_scalar(&elem_ty) { elem_ty.clone() } else { json.clone() };
    let elem = source.elem(&iterable_ty, &read_elem_ty, i, builder);
    // acc_next = f(acc, elem[, i]). acc is carried as AnyVal; coerce both args to the reducer's
    // declared param types. A 3-param reducer `(acc, item, i) => …` also receives the OPTIONAL
    // 0-based SOURCE index (narrowed Int64→Int32); a 2-param reducer omits it (its closure wrapper
    // has only two parameters, so passing a third would be ABI UB).
    // The element and index are boxed explicitly for the boxed closure ABI so the fresh shells can
    // be reclaimed after the call (the callee only borrows them).
    let acc_arg = coerce_arg_to_param(acc, &json, param_tys.first(), builder);
    let elem_arg = box_to_json(elem, &read_elem_ty, builder);
    let mut call_args = vec![acc_arg, elem_arg];
    let mut boxed_args: Vec<(Temp, Temp)> = vec![(elem, elem_arg)];
    if param_tys.len() >= 3 {
        let idx = narrow_loop_index(i, builder);
        let idx_arg = box_to_json(idx, &Type::Int32, builder);
        call_args.push(idx_arg);
        boxed_args.push((idx, idx_arg));
    }
    builder.emit(Instruction::Call {
        dst: acc_next, callee: CallTarget::Indirect(f), args: call_args, ret_ty: json.clone(),
    });
    // FULLY reclaim the per-iteration element box (inner + shell): `lin_array_get_tagged` returned it
    // as a fresh +1 with its inner heap payload retained, and the reducer BORROWS it (its return
    // `acc_next` is its own freshly-owned +1), so the element box is dropped each iteration — release
    // it or every heap-bearing element's inner leaks (the boxed-reduce analogue of the `for` leak). The
    // `if distinct` guard covers a reducer that returns the element verbatim (`(acc, x) => x`), where
    // `acc_next` would alias the element box and the phi/exit release already owns it. A flat-scalar
    // element box has no inner, so this degrades to a shell free.
    // The accumulator's AnyVal box is owned solely by the phi (the init box above, then each callback
    // result), so the superseded one is dropped each iteration.
    let one = builder.const_temp(Const::Int(1, Type::Int64));
    builder.emit(Instruction::Binary {
        dst: i_next, op: BinOp::Add, lhs: i, rhs: one, operand_ty: Type::Int64, ty: Type::Int64,
    });
    // Reading an element may have switched blocks.
    let back_block = builder.current_block;
    builder.terminate(Terminator::Jump(header));
    builder.patch_phi_incoming(header, i, body, back_block);
    builder.patch_phi_incoming(header, acc, body, back_block);

    builder.switch_to(exit);
    // Coerce the AnyVal accumulator back to the declared result type. A sum-eligible union is
    // physically a `*SumNode`, not a boxed value, so it is projected out of the AnyVal box.
    if is_union_ty(result_type) && !crate::repr::sum_type_eligible(result_type) {
        // The phi owns the final accumulator box (a fresh +1: the cloned init, or the last callback
        // result) and a union result hands it to the caller AS the value — register it so the
        // enclosing scope releases it (#273: `minBy`/`maxBy`'s `_reduceJ` leaked one box + pair per call).
        acc
    } else {
        let out = builder.alloc_temp(result_type.clone());
        builder.emit(Instruction::Coerce {
            dst: out, src: acc, from_ty: json.clone(), to_ty: result_type.clone(),
        });
        // The phi owns the final accumulator BOX. Unboxing a heap result (array / string / map /
        // object) yields a BORROWED interior pointer, so without this the box's reference is never
        // released and the whole accumulator leaks once per reduce call. Take an independent owning
        // reference for the result (retain), register it with the enclosing scope, and drop the
        // box. A sealed-record result is PROJECTED into a fresh +1 struct by the coerce, so it is
        // already owned (register only).
        // Likewise a flat-scalar array result: the AnyVal -> `T[]` coerce (`lin_array_as_flat`) hands
        // back a +1-owned array (a retained alias or a converted copy).
        // Must match codegen `is_flat_scalar` (which excludes Bool).
        let flat_scalar_array = matches!(result_type, Type::Array(e) if is_inline_scalar(e) && !matches!(**e, Type::Bool));
        // A sealed-record ARRAY result is likewise projected (`sealed_array_project_owned`: a
        // retained keep-packed buffer or a rebuilt array, always a fresh +1) out of the box; it fell
        // through every branch below, so neither the projection nor the phi's box was released
        // (#290, `P[]` via `reduce`).
        if is_sealed_scalar_repr(result_type) || flat_scalar_array || is_sealed_scalar_array(result_type) {
        } else if is_nullable_sealed_record(result_type) || is_nullable_sum(result_type) {
            // `R | Null` / `S | Null`: the coerce projects the box into a raw nullable pointer (a
            // fresh +1 struct/node, or null); the phi-owned box is still live. Neither was released.
        } else if crate::repr::sum_type_eligible(result_type) {
            // A sum result is projected out of the box as a fresh +1 `*SumNode` (a keep-packed box
            // is unwrapped and retained, a materialized map projected); the phi-owned box is still
            // live and must be dropped, or its node (and the whole tree) leaks per call.
        } else if is_rc_type(result_type) && !is_sealed_scalar_array(result_type) {
            // #251: `out` is an unboxed ALIAS of `acc`'s payload. Release the phi-owned box at
            // SCOPE EXIT (after every use of the alias), not here: an immediate Release let RC
            // elision pair `out`'s Retain with its last-use Release and drop both, leaving the
            // alias dangling once this Release freed the array.
        }
        out
    }
}

pub(crate) fn lower_sort(args: &[TypedExpr], result_type: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let arr_ty = args[0].ty();
    // Element type — from the array's static element type.
    let elem_ty = match result_type {
        Type::Array(t) | Type::Iterator(t) => (**t).clone(),
        _ => iter_elem_type(&arr_ty),
    };

    let arr = lower_expr(&args[0], builder, ctx);
    let natural = super::natural_order::of_comparator(&args[1], &ctx.natural_orders);
    if let Some(order) = natural {
        if let Some(sorted) = sort_natural(arr, &arr_ty, &elem_ty, result_type, order.descending, builder) {
            return sorted;
        }
    }
    let (lam_params, lam_body) = match inlinable_capturing_lambda(&args[1], builder, ctx) {
        Some((params, body)) => (params.to_vec(), body.clone()),
        None => comparator_as_lambda(&args[1], builder, ctx),
    };
    let n = emit_iterable_len(arr, &arr_ty, builder); // Int64

    if let Some(flat) = FlatElemKind::from_type(&elem_ty) {
        // Two copies of the input in the list's own layout, taken whole: the one to sort, and the merge's scratch.
        let tag = builder.const_temp(Const::Int(flat_array_tag(flat) as i64, Type::UInt8));
        let start = builder.const_temp(Const::Int(0, Type::Int64));
        let copy = |builder: &mut FuncBuilder| {
            let buf = builder.alloc_temp(result_type.clone());
            builder.emit(Instruction::Call {
                dst: buf,
                callee: CallTarget::Named("lin_array_slice_as".to_string()),
                args: vec![arr, start, n, tag],
                ret_ty: result_type.clone(),
            });
            buf
        };
        let out = copy(builder);
        // Floats that the runtime sorts need no scratch copy: it is made only where the merge runs.
        let floats = natural
            .filter(|order| order.ties_kept && matches!(flat, FlatElemKind::F32 | FlatElemKind::F64))
            .map(|order| sort_unless_done("lin_sort_natural_floats", vec![out], order.descending, builder));
        let work = copy(builder);
        let merge = difference_key(&lam_params, &lam_body, ctx).filter(|key| key.ty == elem_ty).and_then(|key| {
            matches!(key.of, TypedExpr::LocalGet { .. })
                .then(|| sort_unless_done("lin_sort_by_difference", vec![out], key.descending, builder))
        });
        emit_merge_sort(n, out, work, result_type, &elem_ty, builder, ctx, |a, b, builder, ctx| {
            inline_lambda_body(&lam_params, &lam_body, &[(a, elem_ty.clone()), (b, elem_ty.clone())], builder, ctx)
        });
        for sorted in merge.into_iter().chain(floats) {
            builder.terminate(Terminator::Jump(sorted));
            builder.switch_to(sorted);
        }
        return out;
    }

    // Records and strings: the merge orders a list of positions, so it moves no element and counts no
    // reference. The
    // positions index a snapshot taken before the first call, which the comparator cannot reach.
    let snapshot = copy_records(arr, &arr_ty, n, &elem_ty, result_type, builder, None);
    // The snapshot holds its records until the sort ends, so the comparator borrows each one.
    if is_sealed_scalar_array(result_type) {
        builder.record_pointer_temps.insert(snapshot);
    }
    // The snapshot of fewer than two elements is sorted already, and needs no positions.
    let two = builder.const_temp(Const::Int(2, Type::Int64));
    let short = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: short, op: BinOp::Lt, lhs: n, rhs: two, operand_ty: Type::Int64, ty: Type::Bool });
    let as_is = builder.alloc_block("sort_as_is");
    let by_positions = builder.alloc_block("sort_positions");
    let done = builder.alloc_block("sort_done");
    builder.terminate(Terminator::CondJump { cond: short, then_block: as_is, else_block: by_positions });
    builder.switch_to(as_is);
    builder.terminate(Terminator::Jump(done));
    builder.switch_to(by_positions);
    let index_ty = Type::Array(Box::new(Type::Int32));
    let [order, work] = std::array::from_fn(|_| alloc_output_array_with_capacity(&Type::Int32, &index_ty, Some(n), builder));
    emit_counted(n, builder, |i, b| {
        let position = narrow_loop_index(i, b);
        for (buf, flat) in [order, work] {
            store_output(buf, flat, &Type::Int32, i, position, &Type::Int32, b);
        }
    });
    finish_output(order.0, order.1, n, builder);
    finish_output(work.0, work.1, n, builder);
    let merge = difference_key(&lam_params, &lam_body, ctx).map(|key| {
        let key_ty = Type::Array(Box::new(key.ty.clone()));
        let (keys, flat) = alloc_output_array_with_capacity(&key.ty, &key_ty, Some(n), builder);
        emit_counted(n, builder, |position, b| {
            let param = std::slice::from_ref(&lam_params[key.param]);
            let elem = read_in_bounds(snapshot, result_type, &elem_ty, position, b);
            let value = inline_lambda_body(param, key.of, &[(elem, elem_ty.clone())], b, ctx).0;
            store_output(keys, flat, &key.ty, position, value, &key.ty, b);
        });
        finish_output(keys, flat, n, builder);
        sort_unless_done("lin_order_by_difference", vec![keys, order.0], key.descending, builder)
    });
    let merge = merge.or_else(|| {
        let keys = super::sort_keys::of_comparator(&args[1], &ctx.sort_keys)?;
        Some(sort_by_keys(&keys, snapshot, result_type, &elem_ty, n, order.0, builder, ctx))
    });
    emit_merge_sort(n, order.0, work.0, &index_ty, &Type::Int32, builder, ctx, |a, b, builder, ctx| {
        let [a, b] = [a, b].map(|position| coerce_scalar_exact(position, &Type::Int32, &Type::Int64, builder));
        let [a, b] = [a, b].map(|position| read_in_bounds(snapshot, result_type, &elem_ty, position, builder));
        inline_lambda_body(&lam_params, &lam_body, &[(a, elem_ty.clone()), (b, elem_ty.clone())], builder, ctx)
    });
    if let Some(sorted) = merge {
        builder.terminate(Terminator::Jump(sorted));
        builder.switch_to(sorted);
    }
    let sorted = copy_records(snapshot, result_type, n, &elem_ty, result_type, builder, Some(order.0));
    let from = builder.current_block;
    builder.terminate(Terminator::Jump(done));
    builder.switch_to(done);
    let out = builder.alloc_temp(result_type.clone());
    builder.emit(Instruction::Phi { dst: out, ty: result_type.clone(), incomings: vec![(snapshot, as_is), (sorted, from)] });
    out
}

/// A sorted copy of a list of strings or integers in natural order, without calling the comparator:
/// equal elements cannot be told apart, so any correct sort gives what the merge would have. `None`
/// for other elements (floats, whose equal values and NaN need the care `lower_sort` takes).
fn sort_natural(arr: Temp, arr_ty: &Type, elem_ty: &Type, result_type: &Type, descending: bool, builder: &mut FuncBuilder) -> Option<Temp> {
    let flat = FlatElemKind::from_type(elem_ty);
    let symbol = match flat {
        Some(FlatElemKind::F32 | FlatElemKind::F64) => return None,
        Some(_) => "lin_sort_natural_ints",
        None if *elem_ty == Type::Str => "lin_sort_natural_strings",
        None => return None,
    };
    let n = emit_iterable_len(arr, arr_ty, builder);
    let out = match flat {
        Some(flat) => {
            let tag = builder.const_temp(Const::Int(flat_array_tag(flat) as i64, Type::UInt8));
            let start = builder.const_temp(Const::Int(0, Type::Int64));
            let buf = builder.alloc_temp(result_type.clone());
            builder.emit(Instruction::Call {
                dst: buf,
                callee: CallTarget::Named("lin_array_slice_as".to_string()),
                args: vec![arr, start, n, tag],
                ret_ty: result_type.clone(),
            });
            buf
        }
        None => copy_records(arr, arr_ty, n, elem_ty, result_type, builder, None),
    };
    let descending = builder.const_temp(Const::Int(descending as i64, Type::Int32));
    let done = builder.alloc_temp(Type::Int32);
    builder.emit(Instruction::Call { dst: done, callee: CallTarget::Named(symbol.to_string()), args: vec![out, descending], ret_ty: Type::Int32 });
    Some(out)
}

/// The runtime's element tag for a flat list of `kind`.
fn flat_array_tag(kind: FlatElemKind) -> u8 {
    use lin_common::tags::*;
    match kind {
        FlatElemKind::U8 => TAG_UINT8,
        FlatElemKind::I8 => TAG_INT8,
        FlatElemKind::U16 => TAG_UINT16,
        FlatElemKind::I16 => TAG_INT16,
        FlatElemKind::I32 => TAG_INT32,
        FlatElemKind::U32 => TAG_UINT32,
        FlatElemKind::I64 => TAG_INT64,
        FlatElemKind::U64 => TAG_UINT64,
        FlatElemKind::F32 => TAG_FLOAT32,
        FlatElemKind::F64 => TAG_FLOAT64,
    }
}

/// The key of a comparator that is `key(a) - key(b)`, or `key(b) - key(a)` when `descending`, where
/// the key is an element itself or one of its fields: `Int32`, or `Int64` under `toInt32`.
struct DifferenceKey<'a> {
    /// The parameter `of` reads.
    param: usize,
    of: &'a TypedExpr,
    ty: Type,
    descending: bool,
}

/// `x` where `body` is `std/number`'s `toInt32(x)` of an `Int32`, which it leaves alone, or of an
/// `Int64`, of which it keeps the low 32 bits: the sign of a difference that an `Int32` holds.
fn narrowed_by_to_int32<'a>(body: &'a TypedExpr, ctx: &LowerCtx) -> Option<&'a TypedExpr> {
    let TypedExpr::Call { func, args, partial: false, .. } = body else { return None };
    let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return None };
    let (symbol, params) = ctx.import_fn_slots.get(slot)?;
    if symbol.split('$').next() != Some("std_number_toInt32") || ctx.replaced_syms.contains(symbol) {
        return None;
    }
    let [arg] = args.as_slice() else { return None };
    let arg = match arg {
        TypedExpr::Coerce { expr, .. } if expr.ty() == Type::Int32 => expr.as_ref(),
        other => other,
    };
    (arg.ty() == Type::Int32 || (arg.ty() == Type::Int64 && params.as_slice() == [Type::Int64])).then_some(arg)
}

fn difference_key<'a>(params: &[TypedParam], body: &'a TypedExpr, ctx: &LowerCtx) -> Option<DifferenceKey<'a>> {
    let body = match body {
        TypedExpr::Block { stmts, expr, .. } if stmts.is_empty() => expr.as_ref(),
        other => other,
    };
    let body = narrowed_by_to_int32(body, ctx).unwrap_or(body);
    let TypedExpr::BinaryOp { left, op: lin_parse::ast::BinOp::Sub, right, result_type: ty, .. } = body else { return None };
    if !matches!(ty, Type::Int32 | Type::Int64) {
        return None;
    }
    let [first, second] = params else { return None };
    // What `e` reads of the parameter in `slot`: the element itself (`None`) or a named field.
    let read = |e: &TypedExpr, slot: usize| -> Option<Option<String>> {
        let is_param = |e: &TypedExpr| matches!(e, TypedExpr::LocalGet { slot: s, .. } if *s == slot);
        match e {
            _ if e.ty() != *ty => None,
            TypedExpr::LocalGet { .. } => is_param(e).then_some(None),
            TypedExpr::Index { object, key, .. } if is_param(object) => match key.as_ref() {
                TypedExpr::StringLit(name, ..) => Some(Some(name.clone())),
                _ => None,
            },
            TypedExpr::FieldGet { object, field, .. } if is_param(object) => Some(Some(field.clone())),
            _ => None,
        }
    };
    let same = |a: Option<Option<String>>, b: Option<Option<String>>| a.is_some() && a == b;
    if same(read(left, first.slot), read(right, second.slot)) {
        Some(DifferenceKey { param: 0, of: left, ty: ty.clone(), descending: false })
    } else if same(read(left, second.slot), read(right, first.slot)) {
        Some(DifferenceKey { param: 0, of: right, ty: ty.clone(), descending: true })
    } else {
        None
    }
}

/// Below this many elements the comparator merge is as fast as reading the keys out. A float's bits
/// rarely pack beside another key, which makes its break-even longer.
const MIN_KEYED_LEN: i64 = 512;
const MIN_KEYED_FLOAT_LEN: i64 = 4096;

/// Put each of `keys` of the elements of `snapshot` in a list of its own and have the runtime order
/// the positions by them. Leaves the builder where the comparator merge starts, for a short list or
/// where the runtime declines, and returns the block both paths continue in.
#[allow(clippy::too_many_arguments)]
fn sort_by_keys(
    keys: &[super::sort_keys::SortKey],
    snapshot: Temp,
    snapshot_ty: &Type,
    elem_ty: &Type,
    n: Temp,
    order: Temp,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> BlockId {
    let float = keys.iter().any(|k| matches!(k.ty, Type::Float32 | Type::Float64));
    let min_len = if float { MIN_KEYED_FLOAT_LEN } else { MIN_KEYED_LEN };
    let min = builder.const_temp(Const::Int(min_len, Type::Int64));
    let short = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: short, op: BinOp::Lt, lhs: n, rhs: min, operand_ty: Type::Int64, ty: Type::Bool });
    let merge = builder.alloc_block("sort_by_comparator");
    let keyed = builder.alloc_block("sort_by_keys");
    let sorted = builder.alloc_block("sorted");
    builder.terminate(Terminator::CondJump { cond: short, then_block: merge, else_block: keyed });
    builder.switch_to(keyed);

    let columns: Vec<(Temp, _)> = keys
        .iter()
        .map(|key| {
            let list_ty = Type::Array(Box::new(key.ty.clone()));
            alloc_output_array_with_capacity(&key.ty, &list_ty, Some(n), builder)
        })
        .collect();
    emit_counted(n, builder, |position, b| {
        for (key, (list, flat)) in keys.iter().zip(&columns) {
            let elem = read_in_bounds(snapshot, snapshot_ty, elem_ty, position, b);
            let param = std::slice::from_ref(&key.param);
            let value = inline_lambda_body(param, &key.read, &[(elem, elem_ty.clone())], b, ctx).0;
            store_output(*list, *flat, &key.ty, position, value, &key.ty, b);
        }
    });
    for (list, flat) in &columns {
        finish_output(*list, *flat, n, builder);
    }
    let mask = |flag: fn(&super::sort_keys::SortKey) -> bool| {
        keys.iter().enumerate().map(|(i, k)| i64::from(flag(k)) << i).sum::<i64>()
    };
    let mut args = vec![order];
    args.extend((0..super::sort_keys::MAX_KEYS).map(|i| columns[i.min(columns.len() - 1)].0));
    for value in [keys.len() as i64, mask(|k| k.descending), mask(|k| k.difference)] {
        args.push(builder.const_temp(Const::Int(value, Type::Int32)));
    }
    let done = builder.alloc_temp(Type::Int32);
    builder.emit(Instruction::Call {
        dst: done,
        callee: CallTarget::Named("lin_order_by_keys".to_string()),
        args,
        ret_ty: Type::Int32,
    });
    let zero = builder.const_temp(Const::Int(0, Type::Int32));
    let declined = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: declined, op: BinOp::Eq, lhs: done, rhs: zero, operand_ty: Type::Int32, ty: Type::Bool });
    builder.terminate(Terminator::CondJump { cond: declined, then_block: merge, else_block: sorted });
    builder.switch_to(merge);
    sorted
}

/// Call the runtime sort `symbol`, which declines (returns 0) where a difference of two keys would
/// overflow. Leaves the builder in the block for that case, to merge with the comparator, and returns
/// the block both paths continue in.
fn sort_unless_done(symbol: &str, mut args: Vec<Temp>, descending: bool, builder: &mut FuncBuilder) -> BlockId {
    args.push(builder.const_temp(Const::Int(descending as i64, Type::Int32)));
    let done = builder.alloc_temp(Type::Int32);
    builder.emit(Instruction::Call { dst: done, callee: CallTarget::Named(symbol.to_string()), args, ret_ty: Type::Int32 });
    let zero = builder.const_temp(Const::Int(0, Type::Int32));
    let declined = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: declined, op: BinOp::Eq, lhs: done, rhs: zero, operand_ty: Type::Int32, ty: Type::Bool });
    let merge = builder.alloc_block("sort_by_comparator");
    let sorted = builder.alloc_block("sorted");
    builder.terminate(Terminator::CondJump { cond: declined, then_block: merge, else_block: sorted });
    builder.switch_to(merge);
    sorted
}

/// `list[position]`, where `position` comes from a permutation of the list's positions.
fn read_in_bounds(list: Temp, list_ty: &Type, elem_ty: &Type, position: Temp, builder: &mut FuncBuilder) -> Temp {
    let elem = builder.alloc_temp(elem_ty.clone());
    builder.emit(Instruction::Index {
        dst: elem, object: list, key: position,
        obj_ty: list_ty.clone(), key_ty: Type::Int64, result_ty: elem_ty.clone(),
        nonneg: true, proven_inbounds: true,
    });
    elem
}

/// A new record list of `len` elements of `source`: element `i` is `source[order[i]]`, or `source[i]`
/// without an `order`.
fn copy_records(
    source: Temp,
    source_ty: &Type,
    len: Temp,
    elem_ty: &Type,
    result_type: &Type,
    builder: &mut FuncBuilder,
    order: Option<Temp>,
) -> Temp {
    let (out, flat) = alloc_output_array_with_capacity(elem_ty, result_type, Some(len), builder);
    emit_counted(len, builder, |i, b| {
        let at = match order {
            Some(order) => {
                let position = b.alloc_temp(Type::Int32);
                b.emit(Instruction::Index {
                    dst: position, object: order, key: i,
                    obj_ty: Type::Array(Box::new(Type::Int32)), key_ty: Type::Int64, result_ty: Type::Int32,
                    nonneg: true, proven_inbounds: false,
                });
                coerce_scalar_exact(position, &Type::Int32, &Type::Int64, b)
            }
            None => i,
        };
        let elem = match order {
            Some(_) => read_in_bounds(source, source_ty, elem_ty, at, b),
            None => LoopSource::Values(source).elem(source_ty, elem_ty, at, b),
        };
        store_output(out, flat, elem_ty, i, elem, elem_ty, b);
    });
    finish_output(out, flat, len, builder);
    out
}

/// `for i in 0..n` over an `Int64` counter.
fn emit_counted(n: Temp, builder: &mut FuncBuilder, body_fn: impl FnOnce(Temp, &mut FuncBuilder)) {
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let one = builder.const_temp(Const::Int(1, Type::Int64));
    let preheader = builder.current_block;
    let header = builder.alloc_block("sort_copy_hdr");
    let body = builder.alloc_block("sort_copy_body");
    let latch = builder.alloc_block("sort_copy_latch");
    let exit = builder.alloc_block("sort_copy_exit");
    let i = builder.alloc_temp(Type::Int64);
    let i_next = builder.alloc_temp(Type::Int64);
    builder.terminate(Terminator::Jump(header));
    builder.switch_to(header);
    builder.emit(Instruction::Phi { dst: i, ty: Type::Int64, incomings: vec![(zero, preheader), (i_next, latch)] });
    let cond = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: cond, op: BinOp::Lt, lhs: i, rhs: n, operand_ty: Type::Int64, ty: Type::Bool });
    builder.terminate(Terminator::CondJump { cond, then_block: body, else_block: exit });
    builder.switch_to(body);
    body_fn(i, builder);
    builder.terminate(Terminator::Jump(latch));
    builder.switch_to(latch);
    builder.emit(Instruction::Binary { dst: i_next, op: BinOp::Add, lhs: i, rhs: one, operand_ty: Type::Int64, ty: Type::Int64 });
    builder.terminate(Terminator::Jump(header));
    builder.switch_to(exit);
}

/// Stable bottom-up merge sort of the `n` elements of `out`, with `work` (a buffer of the same type and
/// contents) as scratch; the result is left in `out`. `compare(a, b)` lowers the comparator.
#[allow(clippy::too_many_arguments)]
fn emit_merge_sort(
    n: Temp,
    out: Temp,
    work: Temp,
    buf_ty: &Type,
    elem_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    compare: impl FnOnce(Temp, Temp, &mut FuncBuilder, &mut LowerCtx) -> (Temp, Type),
) {
    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let one = builder.const_temp(Const::Int(1, Type::Int64));

    // ---- WIDTH loop: width = 1; while width < n; width *= 2 ----
    let w_pre = builder.current_block;
    let w_header = builder.alloc_block("sort_w_hdr");
    let w_body = builder.alloc_block("sort_w_body");
    let w_exit = builder.alloc_block("sort_w_exit");
    let width = builder.alloc_temp(Type::Int64);
    let width_next = builder.alloc_temp(Type::Int64);
    builder.terminate(Terminator::Jump(w_header));
    builder.switch_to(w_header);
    builder.emit(Instruction::Phi { dst: width, ty: Type::Int64, incomings: vec![(one, w_pre), (width_next, w_body)] });
    let w_cond = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: w_cond, op: BinOp::Lt, lhs: width, rhs: n, operand_ty: Type::Int64, ty: Type::Bool });
    builder.terminate(Terminator::CondJump { cond: w_cond, then_block: w_body, else_block: w_exit });
    builder.switch_to(w_body);
    let two_w = builder.alloc_temp(Type::Int64);
    let two = builder.const_temp(Const::Int(2, Type::Int64));
    builder.emit(Instruction::Binary { dst: two_w, op: BinOp::Mul, lhs: width, rhs: two, operand_ty: Type::Int64, ty: Type::Int64 });

    // ---- LO loop: lo = 0; while lo < n; lo += 2*width — merge each run pair out[..] -> work[..] ----
    let lo_pre = builder.current_block;
    let lo_header = builder.alloc_block("sort_lo_hdr");
    let lo_body = builder.alloc_block("sort_lo_body");
    let lo_exit = builder.alloc_block("sort_lo_exit");
    let lo = builder.alloc_temp(Type::Int64);
    let lo_next = builder.alloc_temp(Type::Int64);
    builder.terminate(Terminator::Jump(lo_header));
    builder.switch_to(lo_header);
    builder.emit(Instruction::Phi { dst: lo, ty: Type::Int64, incomings: vec![(zero, lo_pre), (lo_next, lo_body)] });
    let lo_cond = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: lo_cond, op: BinOp::Lt, lhs: lo, rhs: n, operand_ty: Type::Int64, ty: Type::Bool });
    builder.terminate(Terminator::CondJump { cond: lo_cond, then_block: lo_body, else_block: lo_exit });
    builder.switch_to(lo_body);
    // lo_b = min(lo + width, n); hi = min(lo + 2*width, n)
    let lo_plus_w = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Binary { dst: lo_plus_w, op: BinOp::Add, lhs: lo, rhs: width, operand_ty: Type::Int64, ty: Type::Int64 });
    let lo_b = emit_min_i64(lo_plus_w, n, builder);
    let lo_plus_2w = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Binary { dst: lo_plus_2w, op: BinOp::Add, lhs: lo, rhs: two_w, operand_ty: Type::Int64, ty: Type::Int64 });
    let hi = emit_min_i64(lo_plus_2w, n, builder);

    // ---- MERGE loop: i in [lo, lo_b), j in [lo_b, hi), k in [lo, hi). Stable: tie → take left. ----
    // Carries i, j, k as phis (k = i + j - lo_b always, but a phi keeps it simple). The comparator body
    // is inlined at the single `cmp(out[i], out[j]) <= 0` decision — the unboxed hot path.
    let m_pre = builder.current_block;
    let m_header = builder.alloc_block("sort_m_hdr");
    let m_body = builder.alloc_block("sort_m_body");
    let m_take_l = builder.alloc_block("sort_m_takel");
    let m_take_r = builder.alloc_block("sort_m_taker");
    let m_cmp = builder.alloc_block("sort_m_cmp");
    let m_advance = builder.alloc_block("sort_m_adv");
    let m_exit = builder.alloc_block("sort_m_exit");
    let mi = builder.alloc_temp(Type::Int64);
    let mj = builder.alloc_temp(Type::Int64);
    let mk = builder.alloc_temp(Type::Int64);
    let mi_next = builder.alloc_temp(Type::Int64);
    let mj_next = builder.alloc_temp(Type::Int64);
    let mk_next = builder.alloc_temp(Type::Int64);
    builder.terminate(Terminator::Jump(m_header));
    builder.switch_to(m_header);
    builder.emit(Instruction::Phi { dst: mi, ty: Type::Int64, incomings: vec![(lo, m_pre), (mi_next, m_advance)] });
    builder.emit(Instruction::Phi { dst: mj, ty: Type::Int64, incomings: vec![(lo_b, m_pre), (mj_next, m_advance)] });
    builder.emit(Instruction::Phi { dst: mk, ty: Type::Int64, incomings: vec![(lo, m_pre), (mk_next, m_advance)] });
    let m_cond = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: m_cond, op: BinOp::Lt, lhs: mk, rhs: hi, operand_ty: Type::Int64, ty: Type::Bool });
    builder.terminate(Terminator::CondJump { cond: m_cond, then_block: m_body, else_block: m_exit });

    // m_body: decide which side to take. If left exhausted (i >= lo_b) → take right; if right exhausted
    // (j >= hi) → take left; else compare.
    builder.switch_to(m_body);
    let l_exhausted = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: l_exhausted, op: BinOp::GtEq, lhs: mi, rhs: lo_b, operand_ty: Type::Int64, ty: Type::Bool });
    let after_l = builder.alloc_block("sort_m_chk_r");
    builder.terminate(Terminator::CondJump { cond: l_exhausted, then_block: m_take_r, else_block: after_l });
    builder.switch_to(after_l);
    let r_exhausted = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: r_exhausted, op: BinOp::GtEq, lhs: mj, rhs: hi, operand_ty: Type::Int64, ty: Type::Bool });
    builder.terminate(Terminator::CondJump { cond: r_exhausted, then_block: m_take_l, else_block: m_cmp });

    // m_cmp: cmp(out[i], out[j]) <= 0 → take left (stable), else take right. Comparator inlined.
    builder.switch_to(m_cmp);
    let a_val = builder.alloc_temp(elem_ty.clone());
    builder.emit(Instruction::Index { dst: a_val, object: out, key: mi, obj_ty: buf_ty.clone(), key_ty: Type::Int64, result_ty: elem_ty.clone() , nonneg: true, proven_inbounds: true});
    let b_val = builder.alloc_temp(elem_ty.clone());
    builder.emit(Instruction::Index { dst: b_val, object: out, key: mj, obj_ty: buf_ty.clone(), key_ty: Type::Int64, result_ty: elem_ty.clone() , nonneg: true, proven_inbounds: true});
    let (cmp_raw, cmp_ty) = compare(a_val, b_val, builder, ctx);
    // The comparator returns an Int32 cmp value; coerce a boxed/widened result to a concrete Int32.
    let cmp_i32 = coerce_arg_to_param_repr(cmp_raw, &cmp_ty, &Type::Int32, builder);
    let zero32 = builder.const_temp(Const::Int(0, Type::Int32));
    let take_left = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: take_left, op: BinOp::LtEq, lhs: cmp_i32, rhs: zero32, operand_ty: Type::Int32, ty: Type::Bool });
    builder.terminate(Terminator::CondJump { cond: take_left, then_block: m_take_l, else_block: m_take_r });

    // m_take_l: work[k] = out[i]; i += 1
    builder.switch_to(m_take_l);
    let lv = builder.alloc_temp(elem_ty.clone());
    builder.emit(Instruction::Index { dst: lv, object: out, key: mi, obj_ty: buf_ty.clone(), key_ty: Type::Int64, result_ty: elem_ty.clone() , nonneg: true, proven_inbounds: true});
    builder.emit(Instruction::IndexSet { object: work, key: mk, value: lv, obj_ty: buf_ty.clone(), key_ty: Type::Int64, val_ty: elem_ty.clone(), nonneg: true, proven_inbounds: true });
    let mi_inc = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Binary { dst: mi_inc, op: BinOp::Add, lhs: mi, rhs: one, operand_ty: Type::Int64, ty: Type::Int64 });
    builder.terminate(Terminator::Jump(m_advance));
    let take_l_block = m_take_l;

    // m_take_r: work[k] = out[j]; j += 1
    builder.switch_to(m_take_r);
    let rv = builder.alloc_temp(elem_ty.clone());
    builder.emit(Instruction::Index { dst: rv, object: out, key: mj, obj_ty: buf_ty.clone(), key_ty: Type::Int64, result_ty: elem_ty.clone() , nonneg: true, proven_inbounds: true});
    builder.emit(Instruction::IndexSet { object: work, key: mk, value: rv, obj_ty: buf_ty.clone(), key_ty: Type::Int64, val_ty: elem_ty.clone(), nonneg: true, proven_inbounds: true });
    let mj_inc = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Binary { dst: mj_inc, op: BinOp::Add, lhs: mj, rhs: one, operand_ty: Type::Int64, ty: Type::Int64 });
    builder.terminate(Terminator::Jump(m_advance));
    let take_r_block = m_take_r;

    // m_advance: k += 1; i/j carried via phis from whichever branch ran. Taking LEFT advances i and
    // leaves j unchanged; taking RIGHT advances j and leaves i unchanged.
    builder.switch_to(m_advance);
    builder.emit(Instruction::Phi { dst: mi_next, ty: Type::Int64, incomings: vec![(mi_inc, take_l_block), (mi, take_r_block)] });
    builder.emit(Instruction::Phi { dst: mj_next, ty: Type::Int64, incomings: vec![(mj, take_l_block), (mj_inc, take_r_block)] });
    builder.emit(Instruction::Binary { dst: mk_next, op: BinOp::Add, lhs: mk, rhs: one, operand_ty: Type::Int64, ty: Type::Int64 });
    builder.terminate(Terminator::Jump(m_header));

    // ---- after merge of this run pair: lo += 2*width ----
    builder.switch_to(m_exit);
    builder.emit(Instruction::Binary { dst: lo_next, op: BinOp::Add, lhs: lo, rhs: two_w, operand_ty: Type::Int64, ty: Type::Int64 });
    // The lo phi's back-edge predecessor is THIS block (`m_exit`), not the provisional `lo_body`: the
    // run-pair merge spans the merge sub-loop, so control returns to `lo_header` from here.
    builder.patch_phi_incoming(lo_header, lo, lo_body, m_exit);
    builder.terminate(Terminator::Jump(lo_header));

    // ---- lo_exit: copy work[0..n) back into out[0..n) so the result lives in `out` ----
    builder.switch_to(lo_exit);
    {
        let pre = builder.current_block;
        let header = builder.alloc_block("sort_cb_hdr");
        let body = builder.alloc_block("sort_cb_body");
        let exit = builder.alloc_block("sort_cb_exit");
        let i = builder.alloc_temp(Type::Int64);
        let i_next = builder.alloc_temp(Type::Int64);
        builder.terminate(Terminator::Jump(header));
        builder.switch_to(header);
        builder.emit(Instruction::Phi { dst: i, ty: Type::Int64, incomings: vec![(zero, pre), (i_next, body)] });
        let cond = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary { dst: cond, op: BinOp::Lt, lhs: i, rhs: n, operand_ty: Type::Int64, ty: Type::Bool });
        builder.terminate(Terminator::CondJump { cond, then_block: body, else_block: exit });
        builder.switch_to(body);
        let wv = builder.alloc_temp(elem_ty.clone());
        builder.emit(Instruction::Index { dst: wv, object: work, key: i, obj_ty: buf_ty.clone(), key_ty: Type::Int64, result_ty: elem_ty.clone() , nonneg: true, proven_inbounds: true});
        builder.emit(Instruction::IndexSet { object: out, key: i, value: wv, obj_ty: buf_ty.clone(), key_ty: Type::Int64, val_ty: elem_ty.clone(), nonneg: true, proven_inbounds: true });
        builder.emit(Instruction::Binary { dst: i_next, op: BinOp::Add, lhs: i, rhs: one, operand_ty: Type::Int64, ty: Type::Int64 });
        builder.terminate(Terminator::Jump(header));
        builder.switch_to(exit);
    }
    // width *= 2, back to the width header. The width phi's back-edge predecessor is THIS block (the
    // copy-back exit), not the provisional `w_body`: a full pass spans the lo/merge/copy-back loops.
    let w_back_block = builder.current_block;
    builder.emit(Instruction::Binary { dst: width_next, op: BinOp::Mul, lhs: width, rhs: two, operand_ty: Type::Int64, ty: Type::Int64 });
    builder.patch_phi_incoming(w_header, width, w_body, w_back_block);
    builder.terminate(Terminator::Jump(w_header));

    builder.switch_to(w_exit);
}

// ===========================================================================================
// PAIR-ELIDE helper: detect `([k, v] => body)` destructuring lambdas
// ===========================================================================================

/// If `lam_params` is a single-param lambda and `lam_body` is a `Block` whose first statement
/// is an `ArrayDestructure` of exactly that param into two elements (and no rest), return
/// `(arr_slot, elem0_slot, elem0_ty, elem1_slot, elem1_ty, actual_body_expr)` so the caller
/// can skip building the intermediate `[key, val]` pair array and bind key/val directly into
/// the element slots at their concrete types (avoiding per-use unboxing in the body).
///
/// Conservatively returns `None` if `arr_slot` appears in `actual_body` (rare, but guards against
/// code that reads the whole pair after destructuring it).
fn try_extract_pair_destructure_body<'a>(
    lam_params: &[TypedParam],
    lam_body: &'a TypedExpr,
) -> Option<(usize, usize, Type, usize, Type, &'a TypedExpr)> {
    // Require exactly one lambda parameter.
    if lam_params.len() != 1 {
        return None;
    }
    let param_slot = lam_params[0].slot;
    // Body must be a Block whose first statement is an ArrayDestructure of the param slot.
    let TypedExpr::Block { stmts, expr: actual_body, .. } = lam_body else { return None };
    if stmts.is_empty() {
        return None;
    }
    let TypedStmt::ArrayDestructure {
        arr_slot,
        value,
        elements,
        rest,
        ..
    } = &stmts[0] else { return None };
    // The value being destructured must be LocalGet of the param slot.
    let TypedExpr::LocalGet { slot: vs, .. } = value else { return None };
    if *vs != param_slot { return None; }
    // Must destructure exactly two elements, no rest.
    if elements.len() != 2 || rest.is_some() { return None; }
    let elem0_slot = elements[0].1;
    let elem0_ty  = elements[0].2.clone();
    let elem1_slot = elements[1].1;
    let elem1_ty  = elements[1].2.clone();
    // Only fire when stmts has exactly ONE statement (the destructure) so `actual_body` covers
    // all the remaining work. Most `([k,v] => ...)` patterns have no extra stmts between the
    // destructure and the body expression.
    if stmts.len() != 1 {
        return None;
    }
    // Guard: arr_slot must NOT appear in actual_body (would need the whole pair materialized).
    if expr_uses_slot(*arr_slot, actual_body) {
        return None;
    }
    Some((*arr_slot, elem0_slot, elem0_ty, elem1_slot, elem1_ty, actual_body.as_ref()))
}

/// True if `slot` appears as a `LocalGet` or `LocalSet` anywhere in `expr`.
pub(crate) fn expr_uses_slot(slot: usize, expr: &TypedExpr) -> bool {
    match expr {
        TypedExpr::LocalGet { slot: s, .. } | TypedExpr::LocalSet { slot: s, .. } => *s == slot,
        TypedExpr::Block { stmts, expr, .. } =>
            stmts.iter().any(|s| stmt_uses_slot(slot, s)) || expr_uses_slot(slot, expr),
        TypedExpr::BinaryOp { left, right, .. } => expr_uses_slot(slot, left) || expr_uses_slot(slot, right),
        TypedExpr::UnaryOp { operand, .. } => expr_uses_slot(slot, operand),
        TypedExpr::Coerce { expr: e, .. } | TypedExpr::Retag { expr: e, .. } => expr_uses_slot(slot, e),
        TypedExpr::Call { func, args, .. } => expr_uses_slot(slot, func) || args.iter().any(|a| expr_uses_slot(slot, a)),
        TypedExpr::If { cond, then_br, else_br, .. } =>
            expr_uses_slot(slot, cond) || expr_uses_slot(slot, then_br) || expr_uses_slot(slot, else_br),
        TypedExpr::Match { scrutinee, arms, .. } =>
            expr_uses_slot(slot, scrutinee) || arms.iter().any(|a| {
                a.guard.as_ref().is_some_and(|g| expr_uses_slot(slot, g)) || expr_uses_slot(slot, &a.body)
            }),
        TypedExpr::MakeObject { fields, spreads, computed_fields, .. } =>
            fields.iter().any(|(_, v)| expr_uses_slot(slot, v))
                || spreads.iter().any(|s| expr_uses_slot(slot, s))
                || computed_fields.iter().any(|(k, v)| expr_uses_slot(slot, k) || expr_uses_slot(slot, v)),
        TypedExpr::MakeArray { elements, .. } => elements.iter().any(|e| expr_uses_slot(slot, e)),
        TypedExpr::FieldGet { object, .. } => expr_uses_slot(slot, object),
        TypedExpr::Index { object, key, .. } => expr_uses_slot(slot, object) || expr_uses_slot(slot, key),
        TypedExpr::IndexSet { object, key, value, .. } =>
            expr_uses_slot(slot, object) || expr_uses_slot(slot, key) || expr_uses_slot(slot, value),
        TypedExpr::StringInterp { parts, .. } => parts.iter().any(|p| match p {
            TypedStringPart::Expr(e) => expr_uses_slot(slot, e),
            TypedStringPart::Literal(_) => false,
        }),
        TypedExpr::Is { expr: e, .. } | TypedExpr::FromJson { value: e, .. }
        | TypedExpr::Return { value: e, .. } =>
            expr_uses_slot(slot, e),
        TypedExpr::Function { params, body, .. } => {
            expr_uses_slot(slot, body)
                || params.iter().any(|p| p.default.as_ref().is_some_and(|d| expr_uses_slot(slot, d)))
        }
        TypedExpr::IntLit(..) | TypedExpr::FloatLit(..) | TypedExpr::StringLit(..)
        | TypedExpr::BoolLit(..) | TypedExpr::NullLit(..) | TypedExpr::Fault { .. } => false,
    }
}

fn stmt_uses_slot(slot: usize, stmt: &TypedStmt) -> bool {
    match stmt {
        TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } | TypedStmt::Expr(value) =>
            expr_uses_slot(slot, value),
        TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } =>
            expr_uses_slot(slot, value),
        TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => false,
    }
}

// ===========================================================================================
// ENTRIES INLINE — `obj.entries(f)` over a typed `{ K: V }` map (Type::Map receiver)
// ===========================================================================================
//
// When `std_object_entries` is called with 2 args (obj, f) and:
//   (a) `obj` is a `Type::Map` receiver (a raw `LinMap*` in IR), AND
//   (b) `f` is an inlinable capturing lambda
//
// …we bypass the stdlib body (a `lin_keys` loop doing a per-key lookup and pair build — ADR-026)
// and emit a direct slot-walk loop instead:
//
//   len = lin_map_raw_len(map)
//   for i in 0..len:
//       key_box = lin_map_raw_key_at(map, i)   // owned TaggedVal* (+1)
//       val_box = lin_map_raw_value_at(map, i)  // owned TaggedVal* (+1)
//       pair    = [key_box, val_box]             // pair array; MakeArray MOVES the key/val PAYLOADS in
//       FreeBoxShell(key_box); FreeBoxShell(val_box)   // the 16-byte box shells stay with us: free them
//       body result = inline f(pair)             // lambda body runs inline, no closure alloc
//       Release(result)                          // discard body result
//       Release(pair as TypeVar(MAX))            // pair release walks + releases key/val inside
//   return Null
//
// RC contract:
//   - `lin_map_raw_key_at` / `lin_map_raw_value_at` return fresh OWNED TaggedVal* boxes (+1).
//   - `MakeArray` copies tag+payload into the array slots via `lin_array_push_tagged` (no retain);
//     the payload moves into the array: free only the two box SHELLS (`FreeBoxShell`), never release them.
//   - `Coerce(pair, Array(TypeVar(MAX)) → TypeVar(MAX))` → `lin_box_array(pair)` → `pair_box`
//     (TaggedVal*(TAG_ARRAY) shell, no extra retain on pair's refcount).
//   - `Release(pair_box, TypeVar(MAX))` → `lin_tagged_release(pair_box)` → TAG_ARRAY →
//     `lin_array_release(pair)` → rc=0 → free pair buffer, walk elements, release key+val.
//   - `pair_box` and `pair` are LOCAL temporaries NOT registered scope-owned; released inline in
//     the loop body before the back-edge (a scope-owned release would leak every iteration).

/// Inline lowering for `std_object_entries(map, callback)` when `map` is a `Type::Map` receiver
/// and `callback` is an inlinable capturing lambda. Falls through (`None`) otherwise.
pub(crate) fn lower_entries_inline(
    args: &[TypedExpr],
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    // Gate: 2-arg call, Map receiver, inlinable callback OR bare named fn.
    if args.len() != 2 {
        return None;
    }
    if !matches!(args[0].ty(), Type::Map { .. }) {
        return None;
    }

    // DEVIRTUALIZED FAST PATH (path-8-B generalized): bare named fn callback — build the pair
    // array exactly like the inline path, then call the fn directly (direct/named call, not a
    // closure shell or indirect dispatch).
    if let Some((target, native_params)) = bare_fn_call_target(&args[1], builder, ctx) {
        let fn_ret_ty = match args[1].ty() {
            Type::Function { ret, .. } => *ret,
            _ => Type::Null,
        };
        let map = lower_expr(&args[0], builder, ctx);
        let json = Type::TypeVar(u32::MAX);
        let len = builder.alloc_temp(Type::Int64);
        builder.emit(Instruction::Call {
            dst: len,
            callee: CallTarget::Named("lin_map_raw_len".to_string()),
            args: vec![map],
            ret_ty: Type::Int64,
        });
        let zero = builder.const_temp(Const::Int(0, Type::Int64));
        let preheader = builder.current_block;
        let header = builder.alloc_block("entries_header");
        let body_blk = builder.alloc_block("entries_body");
        let latch = builder.alloc_block("entries_latch");
        let exit = builder.alloc_block("entries_exit");
        let i = builder.alloc_temp(Type::Int64);
        let i_next = builder.alloc_temp(Type::Int64);
        builder.terminate(Terminator::Jump(header));
        builder.switch_to(header);
        builder.emit(Instruction::Phi {
            dst: i, ty: Type::Int64,
            incomings: vec![(zero, preheader), (i_next, latch)],
        });
        let cond = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Binary {
            dst: cond, op: BinOp::Lt, lhs: i, rhs: len,
            operand_ty: Type::Int64, ty: Type::Bool,
        });
        builder.terminate(Terminator::CondJump { cond, then_block: body_blk, else_block: exit });
        builder.switch_to(body_blk);
        let key_box = builder.alloc_temp(json.clone());
        builder.emit(Instruction::Call {
            dst: key_box, callee: CallTarget::Named("lin_map_raw_key_at".to_string()),
            args: vec![map, i], ret_ty: json.clone(),
        });
        let val_box = builder.alloc_temp(json.clone());
        builder.emit(Instruction::Call {
            dst: val_box, callee: CallTarget::Named("lin_map_raw_value_at".to_string()),
            args: vec![map, i], ret_ty: json.clone(),
        });
        let pair_ty = Type::Array(Box::new(json.clone()));
        let pair = builder.alloc_temp(pair_ty.clone());
        builder.emit(Instruction::MakeArray {
            dst: pair, elements: vec![key_box, val_box], spreads: vec![],
            elem_ty: json.clone(),
        });
        // `MakeArray` copies each box's tag+payload into the pair (the payload reference moves in);
        // the 16-byte `lin_map_raw_*_at` shells stay with us: reclaim them.
        let pair_box = builder.alloc_temp(json.clone());
        builder.emit(Instruction::Coerce {
            dst: pair_box, src: pair, from_ty: pair_ty, to_ty: json.clone(),
        });
        // Direct call to fn(pair_box): same pair_box ownership as the inline path.
        let _ = call_body_direct(
            target, &[(pair_box, json.clone())], &native_params, &fn_ret_ty, builder);
        finish_entries_loop(builder, i, i_next, header, latch, exit);
        return Some(builder.const_temp(Const::Null));
    }

    let lam = inlinable_local_fn(&args[1], builder, ctx)?;
    let lam_params = lam.0.to_vec();
    let lam_body = lam.1.clone();

    let map = lower_expr(&args[0], builder, ctx);
    let json = Type::TypeVar(u32::MAX);

    // len = lin_map_raw_len(map)
    let len = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Call {
        dst: len,
        callee: CallTarget::Named("lin_map_raw_len".to_string()),
        args: vec![map],
        ret_ty: Type::Int64,
    });

    let zero = builder.const_temp(Const::Int(0, Type::Int64));
    let preheader = builder.current_block;
    let header = builder.alloc_block("entries_header");
    let body_blk = builder.alloc_block("entries_body");
    let latch = builder.alloc_block("entries_latch");
    let exit = builder.alloc_block("entries_exit");

    let i = builder.alloc_temp(Type::Int64);
    let i_next = builder.alloc_temp(Type::Int64);
    builder.terminate(Terminator::Jump(header));

    builder.switch_to(header);
    builder.emit(Instruction::Phi {
        dst: i,
        ty: Type::Int64,
        incomings: vec![(zero, preheader), (i_next, latch)],
    });
    let cond = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary {
        dst: cond,
        op: BinOp::Lt,
        lhs: i,
        rhs: len,
        operand_ty: Type::Int64,
        ty: Type::Bool,
    });
    builder.terminate(Terminator::CondJump { cond, then_block: body_blk, else_block: exit });

    builder.switch_to(body_blk);

    let split = split_pair_param(&lam_params, &lam_body, ctx);
    let destructured = try_extract_pair_destructure_body(&lam_params, &lam_body).or_else(|| {
        split.as_ref().map(|(pair, key_slot, key_ty, value_slot, value_ty, body)| {
            (*pair, *key_slot, key_ty.clone(), *value_slot, value_ty.clone(), body)
        })
    });
    if let Some((arr_slot, elem0_slot, elem0_ty, elem1_slot, elem1_ty, actual_body)) = &destructured {
        if entry_read(true, elem0_ty).is_some() && entry_read(false, elem1_ty).is_some() {
            let mut read = |is_key: bool, ty: &Type, builder: &mut FuncBuilder| {
                let (symbol, ret_ty) = entry_read(is_key, ty).expect("checked above");
                let raw = builder.alloc_temp(ret_ty.clone());
                builder.emit(Instruction::Call {
                    dst: raw,
                    callee: CallTarget::Named(symbol.to_string()),
                    args: vec![map, i],
                    ret_ty: ret_ty.clone(),
                });
                coerce_arg_to_param_repr(raw, &ret_ty, ty, builder)
            };
            let key = read(true, elem0_ty, builder);
            let value = read(false, elem1_ty, builder);
            builder.slots.insert(*arr_slot, key);
            builder.slots.insert(*elem0_slot, key);
            builder.slots.insert(*elem1_slot, value);
            let _ = inline_lambda_body(&[], actual_body, &[], builder, ctx);
            finish_entries_loop(builder, i, i_next, header, latch, exit);
            return Some(builder.const_temp(Const::Null));
        }
    }

    // key_box = lin_map_raw_key_at(map, i)   owned TaggedVal*
    let key_box = builder.alloc_temp(json.clone());
    builder.emit(Instruction::Call {
        dst: key_box,
        callee: CallTarget::Named("lin_map_raw_key_at".to_string()),
        args: vec![map, i],
        ret_ty: json.clone(),
    });
    // val_box = lin_map_raw_value_at(map, i)  owned TaggedVal*
    let val_box = builder.alloc_temp(json.clone());
    builder.emit(Instruction::Call {
        dst: val_box,
        callee: CallTarget::Named("lin_map_raw_value_at".to_string()),
        args: vec![map, i],
        ret_ty: json.clone(),
    });

    // PAIR-ELIDE FAST PATH: when the callback is `([k, v] => body)` — a lambda whose ENTIRE
    // parameter is immediately destructured into exactly two slots — skip building the
    // `[key_box, val_box]` pair array altogether.  Instead, bind key_box and val_box DIRECTLY
    // into the destructured slots and inline `body` straight.  This removes per-iteration:
    //   lin_array_alloc(4) + 2x lin_array_push_tagged + lin_box_array
    //   + 2x lin_unbox_ptr + 2x lin_array_get_tagged + lin_tagged_release(pair_box)
    //
    // RC contract:
    //   - key_box and val_box are owned (RC=1 each) from lin_map_raw_key_at/value_at.
    //   - We bind them directly into the pair-element slots (NOT registered owned in body scope).
    //   - `rc_insert` gives any RC read inside the inlined body its own reference and releases it.
    //   - After the body we release key_box and val_box explicitly (RC->0->freed).
    if let Some((arr_slot, elem0_slot, elem0_ty, elem1_slot, elem1_ty, actual_body)) = destructured {
        // Coerce key_box/val_box from TypeVar(MAX) to concrete types so body uses see the
        // concrete representation and avoid per-use unboxing.  (For a plain TypeVar(MAX) param
        // `coerce_arg_to_param_repr` is a no-op; for a concrete type it unboxes once upfront.)
        let key_bound = coerce_arg_to_param_repr(key_box, &json, &elem0_ty, builder);
        let val_bound = coerce_arg_to_param_repr(val_box, &json, &elem1_ty, builder);
        // Pre-insert the element slots so `lower_expr(actual_body)` inside inline_lambda_body
        // finds them without us having to construct TypedParam values.
        // arr_slot is bound to key_box as a placeholder (guards against accidental whole-pair reads).
        builder.slots.insert(arr_slot, key_box);
        builder.slots.insert(elem0_slot, key_bound);
        builder.slots.insert(elem1_slot, val_bound);
        // Use inline_lambda_body with an empty params list — the slots are already bound above.
        // This gives us the FreeCell / pop_scope machinery for any `var` cells created in the body.
        let _ = inline_lambda_body(&[], actual_body, &[], builder, ctx);
        // Release our owned key_box and val_box now that the body is done with them.
        finish_entries_loop(builder, i, i_next, header, latch, exit);
        return Some(builder.const_temp(Const::Null));
    }

    // STANDARD PATH: build the pair array and pass it to the callback.
    // pair = [key_box, val_box] — MakeArray emits lin_array_alloc + lin_array_push_tagged for each
    // element. MakeArray MOVES the elements' PAYLOADS into the array slots (no retain), so
    // key_box/val_box must not be released (that would drop the moved payload): only their
    // 16-byte shells are still ours, and are freed with `FreeBoxShell` right after the pair is built.
    let pair_ty = Type::Array(Box::new(json.clone()));
    let pair = builder.alloc_temp(pair_ty.clone());
    builder.emit(Instruction::MakeArray {
        dst: pair,
        elements: vec![key_box, val_box],
        spreads: vec![],
        elem_ty: json.clone(),
    });
    // The pair took each box's payload (it moved in); only the 16-byte shells are still ours.

    // Box pair (LinArray*) into a TaggedVal* shell so inline_lambda_body can pass it to the
    // lambda param as AnyVal (TypeVar(MAX)) without a second boxing coerce happening inside
    // coerce_arg_to_param_repr — that inner coerce would emit a SECOND lin_box_array on the
    // raw LinArray* pointer, which lin_unbox_ptr would then correctly strip… but the ORIGINAL
    // LinArray* would be double-owned and the lambda param's Index would still route through
    // the boxed pointer correctly. More importantly: passing the RAW LinArray* with type
    // TypeVar(MAX) misleads coerce_arg_to_param_repr into skipping the coerce (both sides
    // appear to have union repr TypeVar), so the body's Index sees a raw LinArray* and calls
    // lin_unbox_ptr on it → misaligned read → crash (observed). Box explicitly here so the
    // LLVM sees: lin_box_array(pair) → pair_box (TaggedVal*(TAG_ARRAY)), then pass pair_box
    // to the body. After the body, lin_tagged_release(pair_box) → reads TAG_ARRAY →
    // lin_array_release(pair) → dec pair rc to 0 → free pair + walk elements (key/val reclaimed).
    let pair_box = builder.alloc_temp(json.clone());
    builder.emit(Instruction::Coerce {
        dst: pair_box,
        src: pair,
        from_ty: pair_ty.clone(),
        to_ty: json.clone(),
    });

    // Inline the lambda body with `pair_box` (TaggedVal*) as the argument.
    // The body accesses pair_box[0]/pair_box[1] via Index { obj_ty: TypeVar(MAX) }:
    //   lin_unbox_ptr(pair_box) → pair (LinArray*) → lin_array_get_tagged(pair, 0) ✓
    let _ = inline_lambda_body(
        &lam_params,
        &lam_body,
        &[(pair_box, json.clone())],
        builder,
        ctx,
    );
    // `entries` callback is side-effecting; discard the body result.
    // Release the pair box: lin_tagged_release(pair_box) → TAG_ARRAY → lin_array_release(pair)
    // → rc=0 → free pair + walk elements → release key/val payloads inside.

    finish_entries_loop(builder, i, i_next, header, latch, exit);
    Some(builder.const_temp(Const::Null))
}

/// The key or value, as `ty`, of the entry at position `args[1]` of the map `args[0]`.
pub(crate) fn lower_map_entry(
    is_key: bool,
    args: &[TypedExpr],
    ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    let map = lower_expr(&args[0], builder, ctx);
    let position = lower_expr(&args[1], builder, ctx);
    let position = coerce_arg_to_param_repr(position, &args[1].ty(), &Type::Int64, builder);
    read_map_entry(is_key, map, ty, position, builder)
}

/// The `i`th key or value of `map`, as `ty`, with a reference for the caller.
pub(crate) fn read_map_entry(is_key: bool, map: Temp, ty: &Type, i: Temp, builder: &mut FuncBuilder) -> Temp {
    let (mut symbol, ret_ty) = entry_read(is_key, ty).unwrap_or_else(|| {
        let symbol = if is_key { "lin_map_raw_key_at" } else { "lin_map_raw_value_at" };
        (symbol, Type::TypeVar(u32::MAX))
    });
    // No callback of a loop that reads here writes a map, so a string can stay the map's.
    if ret_ty == Type::Str {
        symbol = if is_key { MAP_KEY_STR_BORROW } else { MAP_VALUE_STR_BORROW };
    }
    let raw = builder.alloc_temp(ret_ty.clone());
    builder.emit(Instruction::Call {
        dst: raw,
        callee: CallTarget::Named(symbol.to_string()),
        args: vec![map, i],
        ret_ty: ret_ty.clone(),
    });
    coerce_arg_to_param_repr(raw, &ret_ty, ty, builder)
}

/// The string reads of an entry that take no reference: the result is valid while the map is.
pub(crate) const MAP_KEY_STR_BORROW: &str = "lin_map_key_str_borrow";
pub(crate) const MAP_VALUE_STR_BORROW: &str = "lin_map_value_str_borrow";

/// Whether `symbol` returns a string that stays the map's.
pub(crate) fn is_map_str_borrow(symbol: &str) -> bool {
    symbol == MAP_KEY_STR_BORROW || symbol == MAP_VALUE_STR_BORROW
}

/// Whether `symbol` reads an entry of a map by position as an unboxed value.
pub(crate) fn is_map_entry_read(symbol: &str) -> bool {
    is_map_str_borrow(symbol)
        || matches!(symbol, "lin_map_key_i64_at" | "lin_map_value_i64_at" | "lin_map_value_f64_at")
}

/// The runtime read of an entry's key or value as `ty`, and what it returns, for the types that need
/// no box.
fn entry_read(is_key: bool, ty: &Type) -> Option<(&'static str, Type)> {
    match ty {
        t if t.is_integer() => Some((if is_key { "lin_map_key_i64_at" } else { "lin_map_value_i64_at" }, Type::Int64)),
        Type::Float64 if !is_key => Some(("lin_map_value_f64_at", Type::Float64)),
        Type::Str => Some((if is_key { "lin_map_key_str_at" } else { "lin_map_value_str_at" }, Type::Str)),
        _ => None,
    }
}

/// Close an `entries` slot walk: from wherever the body ended, step `i` and leave the builder at `exit`.
fn finish_entries_loop(builder: &mut FuncBuilder, i: Temp, i_next: Temp, header: BlockId, latch: BlockId, exit: BlockId) {
    if !builder.is_current_block_terminated() {
        builder.terminate(Terminator::Jump(latch));
    }
    builder.switch_to(latch);
    let one = builder.const_temp(Const::Int(1, Type::Int64));
    builder.emit(Instruction::Binary {
        dst: i_next, op: BinOp::Add, lhs: i, rhs: one,
        operand_ty: Type::Int64, ty: Type::Int64,
    });
    builder.terminate(Terminator::Jump(header));
    builder.switch_to(exit);
}

/// Any other comparator, evaluated once here, as `(a, b) => cmp(a, b)` for `lower_sort` to inline.
fn comparator_as_lambda(cmp: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> (Vec<TypedParam>, TypedExpr) {
    let ty = cmp.ty();
    let Type::Function { params: param_tys, ret, .. } = &ty else {
        unreachable!("try_inline_sort admits only function-typed comparators")
    };
    let span = cmp.span();
    // An immutable binding is called where it stands, so a known function is called directly.
    let fixed = matches!(cmp, TypedExpr::LocalGet { slot, .. }
        if !ctx.global_var_slots.contains(slot) && !builder.cell_slots.contains_key(slot));
    let func = if fixed {
        cmp.clone()
    } else {
        let value = lower_expr(cmp, builder, ctx);
        let slot = ctx.fresh_slot();
        builder.slots.insert(slot, value);
        TypedExpr::LocalGet { slot, ty: ty.clone(), span }
    };
    let params: Vec<TypedParam> = param_tys
        .iter()
        .map(|ty| TypedParam { slot: ctx.fresh_slot(), name: String::new(), ty: ty.clone(), default: None })
        .collect();
    let call = TypedExpr::Call {
        func: Box::new(func),
        args: params.iter().map(|p| TypedExpr::LocalGet { slot: p.slot, ty: p.ty.clone(), span }).collect(),
        result_type: (**ret).clone(),
        is_tail: false,
        partial: false,
        span,
    };
    (params, call)
}

/// `min(a, b)` over two Int64 temps via a select-style CondJump+phi. Used by `lower_sort` for the
/// run-boundary clamps (`min(lo+width, n)`).
pub(crate) fn emit_min_i64(a: Temp, b: Temp, builder: &mut FuncBuilder) -> Temp {
    let cond = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Binary { dst: cond, op: BinOp::Lt, lhs: a, rhs: b, operand_ty: Type::Int64, ty: Type::Bool });
    let then_b = builder.alloc_block("min_a");
    let else_b = builder.alloc_block("min_b");
    let mrg = builder.alloc_block("min_mrg");
    builder.terminate(Terminator::CondJump { cond, then_block: then_b, else_block: else_b });
    builder.switch_to(then_b);
    builder.terminate(Terminator::Jump(mrg));
    builder.switch_to(else_b);
    builder.terminate(Terminator::Jump(mrg));
    builder.switch_to(mrg);
    let out = builder.alloc_temp(Type::Int64);
    builder.emit(Instruction::Phi { dst: out, ty: Type::Int64, incomings: vec![(a, then_b), (b, else_b)] });
    out
}

// ===========================================================================================
// FUSED MAP→JOIN (R3-B)
//
// `xs.map(elemFn).join(sep)` where `elemFn` is an inlinable literal lambda returning `Str`.
//
// Eliminates the intermediate `String[]` that the un-fused path builds:
//   map:  alloc String[] → per-element { inline_fn(elem) → push into array }
//   join: walk String[] → concatenate into result → free String[]
//
// Fused path: alloc LinStrBuf → per-element { inline_fn(elem) → push_owned into buf } →
//             finish buf → result String.  One alloc + one pass, no intermediate array.
//
// GATE (conservative, falls through to the split path on any miss):
//   - callee symbol starts with "std_string_join" and has 2 args
//   - args[0] is a call to `lin_map` / `std_iter_map` / `std_array_map` with 2 args
//   - args[0].args[1] is an inlinable literal lambda returning `Type::Str` (or StrLit)
//   - source receiver is not a Stream
//
// RC discipline:
//   - Each per-element lambda result is a fresh owned (+1) LinString.
//     `lin_strbuf_push_owned` appends its bytes and releases it — no leak.
//   - The source element (elem) is reclaimed by the standard combinator helpers after the push.
//   - `lin_strbuf_finish` transfers ownership of the accumulated bytes into a fresh LinString* (+1).
//     The caller (or scope-exit release) will decrement it.
//   - `sep` is BORROWED throughout; `lin_strbuf_push_borrow` does not release it.
// ===========================================================================================

/// True when `ty` is a string type (Str or a StrLit singleton — same runtime representation).
fn is_str_type(ty: &Type) -> bool {
    matches!(ty, Type::Str | Type::StrLit(_))
}

/// If `body` IS a `StringInterp`, or is a zero-statement `Block` whose tail expression IS a
/// `StringInterp`, return its parts. Returns `None` otherwise.
///
/// We only peel one level of Block here because: (a) the lambda body from a simple interpolation
/// like `s => "${s["stop"]}…"` compiles to a bare `StringInterp` in the checker; (b) a block
/// with statements must not be silently inlined — the statements may have side-effects that must
/// run before the parts, which `emit_interp_parts_into_buf` would not preserve. Limiting to a
/// block with no statements (i.e. a parenthesised bare interp) is safe.
fn extract_interp_parts(body: &TypedExpr) -> Option<&[TypedStringPart]> {
    match body {
        TypedExpr::StringInterp { parts, .. } => Some(parts),
        TypedExpr::Block { stmts, expr, .. } if stmts.is_empty() => {
            if let TypedExpr::StringInterp { parts, .. } = expr.as_ref() {
                Some(parts)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Whether `ty` is an integer or bool type that can be formatted directly into a `LinStrBuf`
/// via `lin_strbuf_push_i64`/`lin_strbuf_push_bool` without allocating an intermediate `LinString`.
fn is_direct_buf_numeric(ty: &Type) -> bool {
    matches!(ty,
        Type::Int8 | Type::UInt8 | Type::Int16 | Type::UInt16 |
        Type::Int32 | Type::UInt32 | Type::Int64 |
        Type::Bool
    )
}

/// Emit each part of a string interpolation DIRECTLY into `buf` (a `LinStrBuf*` temp), without
/// materialising an intermediate fragment `LinString`.
///
/// RC discipline:
///   - `Literal` parts: emitted as immortal const-string temps → `lin_strbuf_push_borrow` (no
///     retain/release).
///   - `Expr` parts typed as `Str`/`StrLit`: lowered, then `Intrinsic::ToString` is called
///     (which RETAINS the string, returning an owned +1 copy), then `lin_strbuf_push_owned`
///     (copies bytes and releases the +1 copy).
///   - `Expr` parts typed as integer/bool: lowered to their flat scalar, then
///     `lin_strbuf_push_i64`, `lin_strbuf_push_u64` (for `UInt64`) or `lin_strbuf_push_bool`
///     (no `LinString` alloc at all).
///   - `Expr` parts of any other type: lowered, then `Intrinsic::ToString` → `push_owned`.
///
/// The params of the enclosing lambda must already be bound in `builder.slots` before this is
/// called (done by `inline_lambda_body` or equivalent). `builder` is responsible for scope
/// management; callers must have already pushed a scope.
fn emit_interp_parts_into_buf(
    parts: &[TypedStringPart],
    buf: Temp,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) {
    for part in parts {
        match part {
            TypedStringPart::Literal(s) => {
                let lit = builder.const_temp(Const::Str(s.clone()));
                let void = builder.alloc_temp(Type::Null);
                builder.emit(Instruction::Call {
                    dst: void,
                    callee: CallTarget::Named("lin_strbuf_push_borrow".to_string()),
                    args: vec![buf, lit],
                    ret_ty: Type::Null,
                });
            }
            TypedStringPart::Expr(e) => {
                let val = lower_expr(e, builder, ctx);
                let ty = builder.temp_types.get(&val).cloned().unwrap_or_else(|| e.ty());
                if ty == Type::Bool {
                    let void = builder.alloc_temp(Type::Null);
                    builder.emit(Instruction::Call {
                        dst: void,
                        callee: CallTarget::Named("lin_strbuf_push_bool".to_string()),
                        args: vec![buf, val],
                        ret_ty: Type::Null,
                    });
                } else if ty == Type::UInt64 {
                    let void = builder.alloc_temp(Type::Null);
                    builder.emit(Instruction::Call {
                        dst: void,
                        callee: CallTarget::Named("lin_strbuf_push_u64".to_string()),
                        args: vec![buf, val],
                        ret_ty: Type::Null,
                    });
                } else if is_direct_buf_numeric(&ty) {
                    // Widen to i64 for lin_strbuf_push_i64 via a ToString + push_owned path, but
                    // skip the alloc: emit an IntToString then push_owned. Actually, for the
                    // direct-push path, we emit lin_strbuf_push_i64 which takes an i64 arg. Since
                    // IR lowering at this level doesn't emit LLVM directly, we need the runtime to
                    // accept the unwidened int, or we widen here. We model the widen as a Coerce in
                    // the IR; codegen handles integer-narrowing/widening via sign/zero-extend.
                    // Emit a Coerce from the concrete int type to Int64 so codegen can sign-extend:
                    let i64_val = if matches!(ty, Type::Int64) {
                        val
                    } else {
                        let dst = builder.alloc_temp(Type::Int64);
                        builder.emit(Instruction::Coerce {
                            dst,
                            src: val,
                            from_ty: ty.clone(),
                            to_ty: Type::Int64,
                        });
                        dst
                    };
                    let void = builder.alloc_temp(Type::Null);
                    builder.emit(Instruction::Call {
                        dst: void,
                        callee: CallTarget::Named("lin_strbuf_push_i64".to_string()),
                        args: vec![buf, i64_val],
                        ret_ty: Type::Null,
                    });
                } else {
                    // General path: ToString produces an owned +1 string; push_owned copies+releases.
                    let str_temp = builder.alloc_temp(Type::Str);
                    builder.emit(Instruction::CallIntrinsic {
                        dst: str_temp,
                        intrinsic: Intrinsic::ToString,
                        args: vec![val],
                        ret_ty: Type::Str,
                    });
                    let void = builder.alloc_temp(Type::Null);
                    builder.emit(Instruction::Call {
                        dst: void,
                        callee: CallTarget::Named("lin_strbuf_push_owned".to_string()),
                        args: vec![buf, str_temp],
                        ret_ty: Type::Null,
                    });
                }
            }
        }
    }
}

/// Attempt to fuse `join(map(xs, f), sep)` into a single buffer-build pass.
/// Returns `Some(result_temp)` on success, `None` to fall through to the split path.
///
/// `join_args` = the two arguments of the `std_string_join` call: `[map_expr, sep_expr]`.
pub(crate) fn lower_map_join(
    join_args: &[TypedExpr],
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    if join_args.len() != 2 { return None; }
    let map_expr  = &join_args[0];
    let sep_expr  = &join_args[1];

    // Confirm map_expr is a map call with an inlinable lambda.
    let name = combinator_callee_name(map_expr, builder, ctx)?;
    if name != "map" { return None; }
    let TypedExpr::Call { args: map_args, .. } = map_expr else { return None };
    if map_args.len() != 2 { return None; }
    // Do not fuse over a Stream receiver (streams are lazy; a materialized String[] isn't produced).
    if matches!(map_args[0].ty(), Type::Stream(_)) { return None; }

    let (lam_params, lam_body) = inlinable_local_fn(&map_args[1], builder, ctx)?;
    // The lambda must return a Str (or StrLit — same runtime repr). Any other return type means the
    // caller will boxed-concat strings and is handled correctly by the split path.
    let (_, cb_ret) = callback_signature(&map_args[1]);
    if !is_str_type(&cb_ret) { return None; }

    let lam_params = lam_params.to_vec();
    let lam_body   = lam_body.clone();

    // Lower the source array and separator.  Both are fully owned by the caller's scope; we borrow
    // sep for the duration of the loop and release it normally at the caller's scope exit.
    crate::lower::zip::mark_map_walk_chain(&map_args[0], vec![&map_args[1]], builder, ctx);
    let source      = LoopSource::lower(&map_args[0], builder, ctx);
    let iterable_ty = map_args[0].ty();
    let elem_ty     = combinator_read_elem_ty(&map_args[0], builder, ctx);
    let sep         = lower_expr(sep_expr, builder, ctx);

    // Allocate a growable string buffer.  We type the buf temp as `Str` so codegen emits
    // `ptr` (NOT `void`/const_null) for the call result, without registering it owned (no
    // scope-exit release — lin_strbuf_finish consumes and frees the buffer itself).
    let buf_ty = Type::Str;
    let buf = builder.alloc_temp(buf_ty.clone());
    builder.emit(Instruction::Call {
        dst: buf,
        callee: CallTarget::Named("lin_strbuf_new".to_string()),
        args: vec![],
        ret_ty: buf_ty.clone(),
    });

    // Helper closure: shared separator + strbuf push logic, independent of how `s` was obtained.
    let mj_push = |i: Temp, s: Temp, buf: Temp, sep: Temp, b: &mut FuncBuilder| {
        let zero64     = b.const_temp(Const::Int(0, Type::Int64));
        let is_first   = b.alloc_temp(Type::Bool);
        b.emit(Instruction::Binary {
            dst: is_first, op: BinOp::Eq,
            lhs: i, rhs: zero64,
            operand_ty: Type::Int64, ty: Type::Bool,
        });
        let sep_block  = b.alloc_block("mj_sep");
        let cont_block = b.alloc_block("mj_cont");
        b.terminate(Terminator::CondJump { cond: is_first, then_block: cont_block, else_block: sep_block });
        b.switch_to(sep_block);
        // lin_strbuf_push_borrow is void: use Type::Null so codegen emits a void call.
        let void0 = b.alloc_temp(Type::Null);
        b.emit(Instruction::Call {
            dst: void0,
            callee: CallTarget::Named("lin_strbuf_push_borrow".to_string()),
            args: vec![buf, sep],
            ret_ty: Type::Null,
        });
        b.terminate(Terminator::Jump(cont_block));
        b.switch_to(cont_block);
        let void1 = b.alloc_temp(Type::Null);
        b.emit(Instruction::Call {
            dst: void1,
            callee: CallTarget::Named("lin_strbuf_push_owned".to_string()),
            args: vec![buf, s],
            ret_ty: Type::Null,
        });
    };

    // Helper: emit only the separator (no element push — used by interp-fuse path).
    let mj_sep = |i: Temp, buf: Temp, sep: Temp, b: &mut FuncBuilder| {
        let zero64     = b.const_temp(Const::Int(0, Type::Int64));
        let is_first   = b.alloc_temp(Type::Bool);
        b.emit(Instruction::Binary {
            dst: is_first, op: BinOp::Eq,
            lhs: i, rhs: zero64,
            operand_ty: Type::Int64, ty: Type::Bool,
        });
        let sep_block  = b.alloc_block("ij_sep");
        let cont_block = b.alloc_block("ij_cont");
        b.terminate(Terminator::CondJump { cond: is_first, then_block: cont_block, else_block: sep_block });
        b.switch_to(sep_block);
        let void0 = b.alloc_temp(Type::Null);
        b.emit(Instruction::Call {
            dst: void0,
            callee: CallTarget::Named("lin_strbuf_push_borrow".to_string()),
            args: vec![buf, sep],
            ret_ty: Type::Null,
        });
        b.terminate(Terminator::Jump(cont_block));
        b.switch_to(cont_block);
    };

    // Check whether the lambda body is a StringInterp — if so, fuse the parts directly into the
    // buffer (R6: interp-join fusion), eliminating the per-element fragment string allocation.
    let interp_parts = extract_interp_parts(&lam_body).map(|p| p.to_vec());

    // PACKED-VIEW fast path: a sealed-scalar-array source whose lambda uses the element ONLY for
    // scalar field reads — bind a borrowed (array, index) view instead of materializing a fresh
    // struct per element. No `lin_sealed_alloc` + memcpy + RC per iteration.
    // Gated identically to the packed-view paths in `lower_map` and `lower_for`.
    if let Some(list) = source.list().filter(|_| is_sealed_scalar_array(&iterable_ty)
        && lam_params.first().map(|p| elem_view_eligible(p.slot, &lam_body, ctx)).unwrap_or(false))
    {
        let static_elem = iter_elem_type(&iterable_ty);
        if let Some(ref parts) = interp_parts {
            let parts = parts.clone();
            emit_packed_index_loop(list, &iterable_ty, builder, ctx, |i, array, b, c| {
                let idx = narrow_loop_index(i, b);
                // Bind params (packed-view style) and emit interp parts directly into buf.
                let elem_slot = lam_params.first().map(|p| p.slot);
                if let Some(slot) = elem_slot {
                    c.packed_elem_slots.insert(slot, (array, i, static_elem.clone()));
                }
                if let Some(p) = lam_params.get(1) {
                    let bound = coerce_arg_to_param_repr(idx, &Type::Int32, &p.ty, b);
                    b.slots.insert(p.slot, bound);
                }
                mj_sep(i, buf, sep, b);
                emit_interp_parts_into_buf(&parts, buf, b, c);
                if let Some(slot) = elem_slot {
                    c.packed_elem_slots.remove(&slot);
                }
                // No element box to reclaim — the packed view never allocated a struct.
            });
        } else {
            emit_packed_index_loop(list, &iterable_ty, builder, ctx, |i, array, b, c| {
                let idx = narrow_loop_index(i, b);
                let (s, _) = inline_lambda_body_packed_view(
                    &lam_params, &lam_body, array, i, &static_elem, idx, b, c);
                mj_push(i, s, buf, sep, b);
                // No element box to reclaim — the packed view never allocated a struct.
            });
        }
    } else if let Some(ref parts) = interp_parts {
        // Interp-fuse generic path: inline params normally, emit interp parts into buf.
        let parts = parts.clone();
        emit_index_loop(source, &iterable_ty, &elem_ty, builder, ctx, |i, elem, b, c| {
            let idx = narrow_loop_index(i, b);
            // Push scope + bind params (mirrors inline_lambda_body).
            for (pi, param) in lam_params.iter().enumerate() {
                let arg_pair = match pi {
                    0 => Some((elem, elem_ty.clone())),
                    1 => Some((idx, Type::Int32)),
                    _ => None,
                };
                if let Some((t, arg_ty)) = arg_pair {
                    let bound = coerce_arg_to_param_repr(t, &arg_ty, &param.ty, b);
                    b.slots.insert(param.slot, bound);
                }
            }
            mj_sep(i, buf, sep, b);
            emit_interp_parts_into_buf(&parts, buf, b, c);
        });
    } else {
        // Generic path: materialize each element, inline the lambda, reclaim the element box.
        emit_index_loop(source, &iterable_ty, &elem_ty, builder, ctx, |i, elem, b, c| {
            let idx = narrow_loop_index(i, b);
            let (s, _) = inline_lambda_body(&lam_params, &lam_body,
                &[(elem, elem_ty.clone()), (idx, Type::Int32)], b, c);
            mj_push(i, s, buf, sep, b);
        });
    }

    // Materialise the buffer into a fresh owned LinString.
    let result = builder.alloc_temp(Type::Str);
    builder.emit(Instruction::Call {
        dst: result,
        callee: CallTarget::Named("lin_strbuf_finish".to_string()),
        args: vec![buf],
        ret_ty: Type::Str,
    });
    Some(result)
}
