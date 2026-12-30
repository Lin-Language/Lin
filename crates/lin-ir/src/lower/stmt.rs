use super::*;

// -------------------------------------------------------------------------
// Statement lowering
// -------------------------------------------------------------------------

pub(crate) fn lower_stmt(stmt: &TypedStmt, builder: &mut FuncBuilder, ctx: &mut LowerCtx) {
    // #154: a fresh scalar array literal bound to an `AnyVal` var/val is built tagged (no typed
    // alias can exist), so dynamic non-number stores work.
    // CL.4: a local `AnyVal`-returning function literal has its returned literal retagged BEFORE it
    // is recorded in `local_fn_exprs`, so the inlined copy builds the same tagged array.
    if let TypedStmt::Expr(e) = stmt {
        if let Some(statement) = super::swap::discarded(e, ctx) {
            return lower_stmt_inner(&TypedStmt::Expr(statement), builder, ctx);
        }
    }
    if let TypedStmt::Val { value: TypedExpr::Function { body, ret_type, .. }, .. } = stmt {
        if ret_type.is_any_val() || matches!(ret_type, Type::Array(i) if i.is_any_val()) {
            if let Some(nb) = super::coerce::retag_for_slot(body, ret_type) {
                let mut s2 = stmt.clone();
                if let TypedStmt::Val { value: TypedExpr::Function { body: b2, .. }, .. } = &mut s2 {
                    **b2 = nb;
                }
                return lower_stmt_inner(&s2, builder, ctx);
            }
        }
    }
    if let TypedStmt::Val { ty, value, .. } | TypedStmt::Var { ty, value, .. } = stmt {
        let any_ty = ty.is_any_val() || matches!(ty, Type::Array(i) if i.is_any_val());
        let retagged = if any_ty {
            super::coerce::retag_for_slot(value, ty)
        } else if matches!(ty, Type::Object { .. }) {
            super::coerce::retag_object_literal_fields(value, ty)
        } else {
            None
        };
        {
            if let Some(re) = retagged {
                let mut s2 = stmt.clone();
                if let TypedStmt::Val { value: v, .. } | TypedStmt::Var { value: v, .. } = &mut s2 {
                    *v = re;
                }
                return lower_stmt_inner(&s2, builder, ctx);
            }
        }
    }
    lower_stmt_inner(stmt, builder, ctx)
}

fn lower_stmt_inner(stmt: &TypedStmt, builder: &mut FuncBuilder, ctx: &mut LowerCtx) {
    match stmt {
        TypedStmt::Val { slot, value, ty, name, span, .. } => {
            // For the conversion into the binding, emitted after the value's own instructions.
            builder.set_span(value.span());
            // A top-level function val was pre-assigned a FuncId in `global_fn_slots`
            // during the module pre-scan (so `CallTarget::Direct` references resolve).
            // Reuse that id when lowering the function body, otherwise a fresh id is
            // allocated and the Direct call target points at a non-existent function.
            if let (TypedExpr::Function { name, params, body, ret_type, captures, span: fn_span, thread_bound, .. }, Some(&fid)) =
                (value, ctx.global_fn_slots.get(slot))
            {
                // Register default-fill adapters for this top-level function (no-op if it has
                // no optional parameters). The real symbol is the function's own name.
                if let Some(real_name) = name.as_deref() {
                    register_default_adapters(fid, *slot, real_name, params, ret_type, *fn_span, ctx);
                }
                let t = lower_function_expr_with_id(
                    Some(fid), None, name.as_deref(), params, body, ret_type, captures, *thread_bound, builder, ctx,
                );
                builder.slots.insert(*slot, t);
            } else {
                // PATH-2: a packed-elem-view slot registered by the enclosing Block pre-scan —
                // the array and index are already lowered and recorded in `packed_elem_slots`; the
                // element is never materialized here (any field read goes through
                // `try_lower_packed_elem_field`; a whole-value use falls back via the `LocalGet`
                // handler). Skip the `lower_value_into_slot` call entirely for this slot.
                if ctx.packed_elem_slots.contains_key(slot) {
                    // No slot → builder.slots entry is needed: `LocalGet` checks packed_elem_slots
                    // first and returns before reaching the builder.slots lookup.
                    return;
                }
                super::natural_order::note(stmt, &mut ctx.natural_orders);
        super::sort_keys::note(stmt, &mut ctx.sort_keys);
                if matches!(value, TypedExpr::Function { .. }) && super::splice::declare(*slot, value, builder, ctx) {
                    return;
                }
                // CL.4 LSS: if this val is a non-global capturing Function literal, record its
                // TypedExpr so `inlinable_local_fn` can unwrap a `LocalGet{slot}` back to the
                // original lambda body when the value is later passed as a combinator callback.
                // Only non-global (local) function vals participate — top-level functions use the
                // `global_fn_slots` path above and are handled by CL.3 no-capture devirt.
                if matches!(value, TypedExpr::Function { .. })
                    && !ctx.global_fn_slots.contains_key(slot)
                {
                    builder.local_fn_exprs.insert(*slot, value.clone());
                }
                // Store the value in the slot's declared representation: a concrete value
                // bound to an AnyVal/union slot must be boxed so later reads (LocalGet, is/has)
                // see a TaggedVal*. A sealed scalar-record slot bound to an object literal is
                // constructed directly as a packed struct (fast path inside lower_value_into_slot).
                if matches!(value, TypedExpr::Function { .. }) {
                    ctx.pending_self_slot = Some(*slot);
                }
                let t = lower_value_into_slot(value, ty, builder, ctx);
                ctx.pending_self_slot = None;
                builder.slots.insert(*slot, t);
                if is_runtime_flat_call(value, ctx) {
                    builder.flat_val_slots.insert(*slot);
                }
                // DEBUG (Phase 3): declare this `val` as a named DWARF local so it shows by name
                // in the debugger under `--debug`. Metadata-only (see `Instruction::DebugDeclare`).
                if let Some(n) = name {
                    builder.emit(Instruction::DebugDeclare {
                        temp: t, name: n.clone(), ty: ty.clone(), param_no: None, span: *span,
                    });
                }
                // Also publish top-level vals to their module global (for closure reads).
                // A `val` binding is single-store and never reassigned, so the global is
                // immutable: mark it foldable (`immutable: true`).
                if ctx.global_val_slots.contains_key(slot) {
                    // An entry-module init function releases its scope temps, so the global owns its
                    // own reference there (`lazy_global_init`), exactly as for an imported `var`.
                    builder.emit(Instruction::GlobalValSet { slot: *slot, value: t, ty: ty.clone(), immutable: !ctx.lazy_global_init });
                    mark_thread_visible(*slot, t, ty, builder, ctx);
                }
            }
        }
        TypedStmt::Var { slot, value, ty, name, span, .. } => {
            // For the conversion into the binding, emitted after the value's own instructions.
            builder.set_span(value.span());
            if ctx.slot_is_cell(*slot) {
                // Mutably captured by a closure, or an owning-typed var reassigned inside a branch:
                // store in a heap cell shared by reference.
                // The slot maps to the cell-pointer temp; reads/writes go through it.
                //
                // Cell type: a `var x = null` is typed `Null` by the checker even when later
                // reassigned to other types (the checker doesn't widen it). A `Null` cell
                // would store/read a null pointer and box every read back to null. Promote
                // such cells to `AnyVal` (TypeVar) so the cell holds boxed values across the
                // closure boundary — matching the AST path's pointer-cell model. Boxing of
                // the init and of each reassigned value is handled by coerce_to_slot_type.
                let cell_ty = if matches!(ty, Type::Null) { Type::TypeVar(u32::MAX) } else { ty.clone() };
                let raw = lower_expr(value, builder, ctx);
                // The cell owns an independent reference to its initial value (mirrors the
                // reassignment path in LocalSet) so the cell's release-on-reassign stays
                // balanced. Concrete rc: retain in place; union: clone the box so the cell owns
                // its own TaggedVal* (and free the transient coercion box shell).
                let t = coerce_to_slot_type(raw, &value.ty(), &cell_ty, builder);
                let cell = builder.alloc_temp(Type::TypeVar(u32::MAX));
                builder.emit(Instruction::MakeCell { dst: cell, init: t, ty: cell_ty.clone(), stack: false });
                builder.cell_slots.insert(*slot, cell_ty.clone());
                builder.slots.insert(*slot, cell);
                // Track this cell for the captured-cell escape analysis: it becomes a
                // scope-exit FreeCell candidate unless a capturing closure is later lowered
                // outside safe-combinator-callback context (which marks it escaping). Record the
                // creation block so we only free entry-block cells (dominance — see field doc).
                let create_block = builder.current_block;
                builder.created_cells.push((cell, cell_ty, create_block));
            } else {
                let raw = lower_expr(value, builder, ctx);
                // Transfer ownership of any transient coercion box (concrete heap value → union
                // slot) into the scope's owned set, mirroring the `val`-binding path, so the box
                // shell is reclaimed at scope exit rather than orphaned.
                let t = coerce_to_slot_type(raw, &value.ty(), ty, builder);
                // Plain mutable temp; tracked per var slot, updated on LocalSet.
                builder.slots.insert(*slot, t);
                // DEBUG (Phase 3): declare this plain `var` as a named DWARF local. Cell-backed
                // `var`s (mutably captured by a closure) are handled separately above and are NOT
                // declared — their slot temp is a heap-cell POINTER whose logical value is behind a
                // deref, which the current emission does not model. Metadata-only.
                if let Some(n) = name {
                    builder.emit(Instruction::DebugDeclare {
                        temp: t, name: n.clone(), ty: ty.clone(), param_no: None, span: *span,
                    });
                }
                // A top-level `var` is also published to its module global so closures (which
                // can't see main's SSA temps) can read/write it. Writes inside closures go
                // through GlobalValSet (see LocalSet); reads through GlobalValGet (LocalGet).
                if ctx.global_val_slots.contains_key(slot) {
                    // The global owns an independent reference to its initial value (mirrors
                    // LocalSet) so release-on-reassign stays balanced. Concrete rc: retain in
                    // place; union: clone the box so the global owns its own TaggedVal*. (This
                    // runs once per program, so the transient init box is not freed here — only
                    // per-iteration reassignment boxes, freed at the LocalSet site, matter for
                    // the leak. `t` also stays live in the plain slot, though global_var reads
                    // always go through GlobalValGet.)
                    let gv = t;
                    // Top-level `var`: mutable shared state (reassigned via LocalSet), never
                    // foldable — `immutable: false` keeps the global at external linkage.
                    builder.emit(Instruction::GlobalValSet { slot: *slot, value: gv, ty: ty.clone(), immutable: false });
                }
            }
        }
        TypedStmt::Import { path, bindings, .. } => {
            // Imported modules are compiled through the IR pipeline (compile_import_from_ir),
            // so each exported symbol already exists in the LLVM module
            // under its mangled name `{module_key}_{name}`. Resolve each binding slot to
            // either a `Named` call target (function exports) or a zero-arg val-wrapper
            // (non-function exports), matching the AST path's `compile_stmt` Import logic.
            let module_key = mangle_module_key(path);
            for b in bindings {
                if let (false, Type::Function { params, .. }) = (b.is_value, &b.ty) {
                    // ADR-014: an imported overload member carries the exporting module's exact
                    // mangled function name in `symbol`; use it so the target matches the emitted
                    // `{module_key}_{Function.name}`. Ordinary imports use the plain export name.
                    let local_sym = b.symbol.as_deref().unwrap_or(&b.name);
                    let sym = format!("{}_{}", module_key, local_sym);
                    ctx.import_fn_slots.insert(b.slot, (sym, params.clone()));
                    // Imported stdlib combinator (map/for/filter/…): a closure passed as its
                    // callback argument is consumed synchronously and never escapes — record the
                    // callback arg index so captured cells stay freeable. Restricted to the
                    // `std/iter` module, which owns the combinator exports (ADR-038), so a
                    // same-named export from elsewhere isn't trusted. A Stream receiver bypasses
                    // this path (the stream redirect in `lower_call` returns before the callback
                    // arg is lowered), so a lazily-retained stream callback never gets the context.
                    if module_key == "std_iter" {
                        if let Some(idx) = safe_combinator_callback_index(&b.name) {
                            ctx.safe_combinator_slots.insert(b.slot, idx);
                        }
                    }
                } else if ctx.replaced_syms.contains(&format!("{}_{}", module_key, b.name)) {
                    let wrapper = format!("{}_{}__val", module_key, b.name);
                    ctx.import_val_slots.insert(b.slot, (wrapper, b.ty.clone()));
                } else {
                    // A top-level `val` is one program-lifetime module global of its exporter,
                    // initialised once; read it through the borrowed wrapper (no retain, no release,
                    // no copy) like a closure reads a global of its own module.
                    let wrapper = format!("{}_{}{}", module_key, b.name, super::BORROWED_VAL_SUFFIX);
                    super::register_borrowed_val_wrapper(&wrapper);
                    ctx.import_val_slots.insert(b.slot, (wrapper, b.ty.clone()));
                    ctx.import_val_borrowed.insert(b.slot);
                    if let (Some(end), Type::Function { params, .. }) = (b.alias.last(), &b.ty) {
                        if super::alias_holds(&b.alias, None, ctx) {
                            if let Some(path) = &end.module {
                                let sym = format!("{}_{}", mangle_module_key(path), end.symbol);
                                ctx.alias_syms.insert(b.slot, (sym, params.clone()));
                            }
                        }
                    }
                }
            }
        }
        TypedStmt::ForeignImport { path, bindings, span } => {
            // Foreign (FFI) functions are declared as external LLVM symbols under their
            // own unmangled name; resolve valid function bindings to a `Named` target.
            for b in bindings {
                if let Type::Function { params, ret, .. } = &b.ty {
                    if b.valid {
                        let symbol = match path.as_str() {
                            "lin-runtime" => super::runtime_ffi::runtime_symbol(&b.name, ret),
                            _ => b.name.clone(),
                        };
                        ctx.foreign_symbols.insert(symbol.clone());
                        ctx.import_fn_slots.insert(b.slot, (symbol, params.clone()));
                        if path == "lin-runtime" {
                            let rec = super::runtime_ffi::record_return_target(ret);
                            super::runtime_ffi::check_runtime_decl(&b.name, params.len(), rec.is_some(), *span);
                            if super::runtime_ffi::returns_flat_scalar_array(&b.name, ret) {
                                ctx.runtime_flat_ret_slots.insert(b.slot);
                            }
                            if let Some(rec) = rec {
                                ctx.runtime_record_ret_slots.insert(b.slot, rec);
                            }
                        }
                    }
                }
            }
        }
        TypedStmt::Destructure {
            obj_slot,
            value,
            fields,
            rest,
            obj_ty,
            ..
        } => {
            let dobj_ty = value.ty();
            let obj_temp = lower_expr(value, builder, ctx);
            builder.slots.insert(*obj_slot, obj_temp);
            // #82: destructuring a string-keyed map `{ String: V }` reads each entry exactly like
            // `m["k"]` (type `V | Null`), reusing the Index lowering so a sealed-record value is
            // converted out of the TaggedVal map slot into its `Rec | Null` raw-pointer layout.
            let is_map = match obj_ty {
                Type::Map { key, .. } => !key.is_integer(),
                Type::Union(vs) => {
                    vs.iter().filter(|v| **v != Type::Null).count() == 1
                        && vs.iter().any(|v| matches!(v, Type::Map { key, .. } if !key.is_integer()))
                }
                _ => false,
            };
            // #554: a boxed (AnyVal / union) source is read by codegen's tag-dispatch union read,
            // which hands back a fresh +1 box: lower it as the `o["k"]` it is, so the result is owned
            // (a `FieldGet` is a borrowed read, and the box leaked once per destructure).
            // A sum source (`Expr = Num | Add`) takes `Index` too: its field read dispatches on the
            // node's variant, where a `FieldGet` reads a fixed offset (garbage for another variant).
            // #573: a nullable source (`R | Null`) reads each field as `r["k"]` too, which is `Null`
            // through a null source; a `FieldGet` read through the null pointer.
            let is_boxed = is_union_ty(obj_ty) || obj_ty.without_null().is_some();
            // #566: the source is a BOXED record — an anonymous/unsealed object (a `LinMap` at
            // runtime), e.g. the anon-layout parameter of a generic specialized at a named record.
            // A `FieldGet` off it hands back the slot's `TaggedVal` box, but a nullable sealed-record
            // field's type means the raw nullable struct pointer, so the box was returned and then
            // read as a record (a heap-buffer-overflow). Read it as the `o["k"]` it is, which
            // projects the box into a fresh +1 struct (or null) the binding owns — the same routing
            // #554 added for a boxed source and #538 for a match pattern. A non-nullable sealed-record
            // field, or an array of them, is projected the same way, so it too is owned. Gated on the VALUE's type
            // (`dobj_ty`), not the annotation (`obj_ty`): `val { next }: { ..unsealed.. } = node`
            // destructures a sealed `Node` struct, which the borrowed `FieldGet` reads correctly.
            // A record or sum field is read as `o["k"]` whatever the source: the read may return a reference
            // of its own (a map, a projected node), which the binding has to release.
            let boxed_record_src = matches!(dobj_ty, Type::Object { sealed: false, .. });
            for (field_name, binding_slot, field_ty) in fields {
                let may_read_fresh = matches!(field_ty, Type::Object { .. }) || crate::repr::sum_type_eligible(field_ty) || is_nullable_sum(field_ty);
                if is_map || is_boxed || may_read_fresh || (boxed_record_src && (is_nullable_sealed_record(field_ty) || is_sealed_scalar_repr(field_ty) || is_sealed_scalar_array(field_ty))) {
                    let idx = TypedExpr::Index {
                        object: Box::new(TypedExpr::LocalGet {
                            slot: *obj_slot,
                            ty: obj_ty.clone(),
                            span: Span::dummy(),
                        }),
                        key: Box::new(TypedExpr::StringLit(field_name.clone(), Type::Str, Span::dummy())),
                        result_type: field_ty.clone(),
                        span: Span::dummy(),
                    };
                    let dst = lower_expr(&idx, builder, ctx);
                    builder.slots.insert(*binding_slot, dst);
                    publish_destructured_global(*binding_slot, dst, field_ty, builder, ctx);
                    continue;
                }
                // A record parameter specialised at a caller layout that types this field otherwise
                // reads it at the layout's type and converts, as `o["k"]` does.
                let held = match &dobj_ty {
                    Type::Object { fields, sealed: true, .. } => fields.get(field_name).filter(|t| *t != field_ty),
                    _ => None,
                };
                if let Some(held) = held {
                    let read = TypedExpr::Index {
                        object: Box::new(TypedExpr::LocalGet { slot: *obj_slot, ty: dobj_ty.clone(), span: Span::dummy() }),
                        key: Box::new(TypedExpr::StringLit(field_name.clone(), Type::Str, Span::dummy())),
                        result_type: held.clone(),
                        span: Span::dummy(),
                    };
                    let converted = TypedExpr::Coerce { expr: Box::new(read), from: held.clone(), to: field_ty.clone(), span: Span::dummy() };
                    let dst = lower_expr(&converted, builder, ctx);
                    builder.slots.insert(*binding_slot, dst);
                    publish_destructured_global(*binding_slot, dst, field_ty, builder, ctx);
                    continue;
                }
                let _key_temp = builder.const_temp(Const::Str(field_name.clone()));
                let dst = builder.alloc_temp(field_ty.clone());
                builder.emit(Instruction::FieldGet {
                    dst,
                    object: obj_temp,
                    field: field_name.clone(),
                    obj_ty: dobj_ty.clone(),
                    result_ty: field_ty.clone(),
                });
                builder.slots.insert(*binding_slot, dst);
                publish_destructured_global(*binding_slot, dst, field_ty, builder, ctx);
            }
            // `...rest` binds a new object with all fields except the destructured ones.
            if let Some(rest_slot) = rest {
                let rest_ty = Type::TypeVar(u32::MAX);
                // A raw sum node is a `*SumNode`, not a box or a map: materialise it to a boxed map first, as the
                // `...rest` of a match arm does (#709).
                let (rest_src, rest_src_ty) = if crate::repr::sum_type_eligible(&dobj_ty) || is_nullable_sum(&dobj_ty) {
                    let m = builder.alloc_temp(rest_ty.clone());
                    builder.emit(Instruction::Coerce { dst: m, src: obj_temp, from_ty: dobj_ty.clone(), to_ty: rest_ty.clone() });
                    (m, rest_ty.clone())
                } else {
                    (obj_temp, dobj_ty.clone())
                };
                let dst = builder.alloc_temp(rest_ty.clone());
                builder.emit(Instruction::ObjectRest {
                    dst,
                    src: rest_src,
                    src_ty: rest_src_ty,
                    exclude: fields.iter().map(|(name, _, _)| name.clone()).collect(),
                });
                builder.slots.insert(*rest_slot, dst);
                publish_destructured_global(*rest_slot, dst, &Type::TypeVar(u32::MAX), builder, ctx);
            }
        }
        TypedStmt::ArrayDestructure {
            arr_slot,
            value,
            elem_ty,
            elements,
            rest,
            ..
        } => {
            let arr_obj_ty = value.ty();
            let arr_temp = lower_expr(value, builder, ctx);
            builder.slots.insert(*arr_slot, arr_temp);
            // A boxed (AnyVal / union) source has no static array layout: dispatch on its runtime
            // tag. A non-array is a clean runtime error, never a bad-layout read (#118).
            let boxed_src = is_union_ty(&arr_obj_ty);
            if boxed_src {
                let is_arr = builder.alloc_temp(Type::Bool);
                builder.emit(Instruction::ArrayLenCheck { dst: is_arr, val: arr_temp, n: 0, at_least: true });
                let ok_block = builder.alloc_block("destr_arr_ok");
                let bad_block = builder.alloc_block("destr_arr_bad");
                builder.terminate(Terminator::CondJump { cond: is_arr, then_block: ok_block, else_block: bad_block });
                builder.switch_to(bad_block);
                builder.set_span(value.span());
                let msg = builder.const_temp(Const::Str("cannot destructure a non-array value as an array".to_string()));
                builder.emit(Instruction::Panic { msg });
                builder.terminate(Terminator::Unreachable);
                builder.switch_to(ok_block);
            }
            for (index, binding_slot, field_ty) in elements {
                let idx_temp = builder.const_temp(Const::Int(*index as i64, Type::Int64));
                let dst = builder.alloc_temp(field_ty.clone());
                builder.emit(Instruction::Index {
                    dst,
                    object: arr_temp,
                    key: idx_temp,
                    obj_ty: arr_obj_ty.clone(),
                    key_ty: Type::Int64,
                    result_ty: field_ty.clone(),
                nonneg: false,
                proven_inbounds: false,
                });
                // A union-typed element read out of an array / tuple is a fresh +1 box
                // (`index_result_convention`): the binding owns it. It leaked one box per
                // destructure (found by the exact ownership verifier).
                if is_union_ty(field_ty)
                    && crate::ownership_verify::index_result_convention(&arr_obj_ty, &Type::Int64) == Convention::Own
                {
                } else if is_sealed_scalar_repr(field_ty) && crate::rc_exact::index_result_fresh(&arr_obj_ty, &Type::Int64, field_ty) {
                    // a sealed-record element of a boxed array / tuple is projected into a fresh +1 struct by codegen: the
                    // binding owns it (#368: `([a, b]: [P, P]) =>` leaked both records)
                } else if crate::rc_exact::array_open_object_elem_read(&arr_obj_ty, field_ty) {
                    // an open-object element is unboxed into a fresh +1 map (#507)
                }
                builder.slots.insert(*binding_slot, dst);
                publish_destructured_global(*binding_slot, dst, field_ty, builder, ctx);
            }
            if let Some((rest_slot, rest_ty)) = rest {
                // rest = arr[elements.len() .. length(arr)] via lin_array_slice_as (layout from rest_ty).
                let start = builder.const_temp(Const::Int(elements.len() as i64, Type::Int64));
                // Unbox a boxed source to a raw array for length + slicing.
                let arr_temp = if boxed_src {
                    let raw_ty = Type::Array(Box::new(Type::TypeVar(u32::MAX)));
                    let raw = builder.alloc_temp(raw_ty.clone());
                    builder.emit(Instruction::Coerce {
                        dst: raw, src: arr_temp, from_ty: arr_obj_ty.clone(), to_ty: raw_ty,
                    });
                    raw
                } else {
                    arr_temp
                };
                let len = builder.alloc_temp(Type::Int64);
                builder.emit(Instruction::CallIntrinsic {
                    dst: len, intrinsic: Intrinsic::Length, args: vec![arr_temp], ret_ty: Type::Int64,
                });
                let dst = builder.alloc_temp(rest_ty.clone());
                // The rest array's static type decides its physical layout (flat-scalar elements
                // MUST be flat: consumers such as interpolation read by static type).
                // `lin_array_slice_as` checks the source's REAL layout and converts if needed.
                let tag = builder.const_temp(Const::Int(rest_elem_tag(rest_ty) as i64, Type::UInt8));
                builder.emit(Instruction::Call {
                    dst,
                    callee: CallTarget::Named("lin_array_slice_as".to_string()),
                    args: vec![arr_temp, start, len, tag],
                    ret_ty: rest_ty.clone(),
                });
                builder.slots.insert(*rest_slot, dst);
                publish_destructured_global(*rest_slot, dst, rest_ty, builder, ctx);
            }
            let _ = elem_ty;
        }
        TypedStmt::Expr(expr) => match discarded_union_branches(expr) {
            Some(effects) => {
                lower_expr(&effects, builder, ctx);
            }
            None => {
                lower_expr(expr, builder, ctx);
            }
        },
    }
}

/// An `if` or `match` whose union value is thrown away, rewritten to run its branches for their
/// effects, so no arm boxes a value nothing reads.
fn discarded_union_branches(expr: &TypedExpr) -> Option<TypedExpr> {
    let effects = |branch: &TypedExpr, span: lin_common::Span| TypedExpr::Block {
        stmts: vec![TypedStmt::Expr(branch.clone())],
        expr: Box::new(TypedExpr::NullLit(span)),
        ty: Type::Null,
        span,
    };
    match expr {
        TypedExpr::If { cond, then_br, else_br, result_type, span } if is_union_ty(result_type) => {
            Some(TypedExpr::If {
                cond: cond.clone(),
                then_br: Box::new(effects(then_br, *span)),
                else_br: Box::new(effects(else_br, *span)),
                result_type: Type::Null,
                span: *span,
            })
        }
        TypedExpr::Match { scrutinee, arms, result_type, span } if is_union_ty(result_type) => {
            Some(TypedExpr::Match {
                scrutinee: scrutinee.clone(),
                arms: arms
                    .iter()
                    .map(|arm| TypedMatchArm { body: effects(&arm.body, arm.span), ..arm.clone() })
                    .collect(),
                result_type: Type::Null,
                span: *span,
            })
        }
        _ => None,
    }
}

/// A top-level destructured binding is an immutable module global (like a top-level `val`), so
/// closures and functions can read it. No-op for local destructures (slot not in the global map).
/// In an imported module the global is initialised lazily and owns its own reference (as a
/// top-level `var` does), which `rc_insert` gives it.
fn publish_destructured_global(slot: usize, t: Temp, ty: &Type, builder: &mut FuncBuilder, ctx: &LowerCtx) {
    if ctx.global_val_slots.contains_key(&slot) {
        builder.emit(Instruction::GlobalValSet { slot, value: t, ty: ty.clone(), immutable: !ctx.lazy_global_init });
        mark_thread_visible(slot, t, ty, builder, ctx);
    }
}

/// Whether a value of type `ty` can hold something typed `AnyVal`, the only place an unpacked list
/// that a test could later repack is found.
fn may_hold_dynamic(ty: &Type) -> bool {
    match ty {
        Type::TypeVar(_) | Type::Named(_) => true,
        Type::Array(e) => may_hold_dynamic(e),
        Type::FixedArray(es) | Type::Union(es) => es.iter().any(may_hold_dynamic),
        Type::Object { fields, .. } => fields.values().any(may_hold_dynamic),
        Type::Map { value, .. } => may_hold_dynamic(value),
        _ => false,
    }
}

/// Whether a value of type `ty` can hold a `Boolean[]`, whose one-byte form, when empty, a test
/// changes.
fn may_hold_flags(ty: &Type) -> bool {
    match ty {
        Type::Array(e) => **e == Type::Bool || may_hold_flags(e),
        Type::FixedArray(es) | Type::Union(es) => es.iter().any(may_hold_flags),
        Type::Object { fields, .. } => fields.values().any(may_hold_flags),
        Type::Map { value, .. } => may_hold_flags(value),
        _ => false,
    }
}

/// Tell the runtime a module value is read by another thread, so its lists are never repacked.
fn mark_thread_visible(slot: usize, t: Temp, ty: &Type, builder: &mut FuncBuilder, ctx: &LowerCtx) {
    let kind = cell_content_kind(ty).code();
    let dynamic = may_hold_dynamic(ty);
    if !ctx.thread_visible.contains(&slot) || kind == 0 || kind == 6 || !(dynamic || may_hold_flags(ty)) {
        return;
    }
    // 0x80: only empty lists of flags to deal with (`lin_mark_thread_visible`).
    let kind = if dynamic { kind } else { kind | 0x80 };
    let kind = builder.const_temp(Const::Int(kind as i64, Type::UInt8));
    let dst = builder.alloc_temp(Type::Null);
    builder.emit(Instruction::Call {
        dst,
        callee: CallTarget::Named("lin_mark_thread_visible".to_string()),
        args: vec![t, kind],
        ret_ty: Type::Null,
    });
}

// -------------------------------------------------------------------------
// Expression lowering
// -------------------------------------------------------------------------

/// Runtime `elem_tag` the `...rest` array must have for static type `ty`: the flat-scalar tag
/// for a flat-scalar element type, else 0xFF (tagged).
pub(crate) fn rest_elem_tag(ty: &Type) -> u8 {
    use lin_common::tags::*;
    match ty {
        Type::Array(e) => match &**e {
            Type::Int8 => TAG_INT8,
            Type::UInt8 => TAG_UINT8,
            Type::Int16 => TAG_INT16,
            Type::UInt16 => TAG_UINT16,
            Type::Int32 => TAG_INT32,
            Type::UInt32 => TAG_UINT32,
            Type::Int64 => TAG_INT64,
            Type::UInt64 => TAG_UINT64,
            Type::Float32 => TAG_FLOAT32,
            Type::Float64 => TAG_FLOAT64,
            _ => 0xFF,
        },
        _ => 0xFF,
    }
}
