use super::*;

// -------------------------------------------------------------------------
// Default-argument adapters
// -------------------------------------------------------------------------

/// If `params` carry any defaults, pre-assign a FuncId + symbol for each shortfall arity
/// `required ..total` and queue an `AdapterSpec` to be lowered after the main pass. `real_fid`
/// is the real function's id; `real_slot` is its binding slot (so the adapter body can issue a
/// `Direct` call through `global_fn_slots`). Returns immediately if there are no defaults.
/// An anonymous function declared to return `String` returns the owned `LinString*` itself, like a
/// named function, instead of through the uniform boxed (`TypeVar`) return: its typed closure entry
/// is then the body, and the boxed wrapper boxes the string for runtime callers.
pub(crate) fn returns_raw_string(ret_type: &Type) -> bool {
    matches!(ret_type, Type::Str)
}

pub(crate) fn register_default_adapters(
    real_fid: FuncId,
    real_slot: usize,
    real_symbol_prefix: &str,
    params: &[TypedParam],
    ret_type: &Type,
    span: Span,
    ctx: &mut LowerCtx,
) {
    let total = params.len();
    let required = params.iter().filter(|p| p.default.is_none()).count();
    if required == total {
        return; // no optional parameters
    }
    // Idempotent: a pre-scan may register a function's adapters before its body is lowered, so the
    // per-`Val` call in `lower_stmt` must not register them a second time (which would mint a
    // duplicate adapter FuncId/symbol and emit two LLVM definitions of the same `$default` symbol).
    if ctx.default_descriptors.contains_key(&real_fid) {
        return;
    }
    let real_fn_ty = Type::Function {
        params: params.iter().map(|p| p.ty.clone()).collect(),
        ret: Box::new(ret_type.clone()),
        required,
        lset: lin_check::types::LambdaSet::Top,
        opaque: false,
    };
    // A monomorphized spec of a generic optional-default function can be REPRESENTATIONALLY
    // INVALID to default-fill: `at = <T, D>(…, default: D = null)` instantiated at `D = Int32`
    // (the SUPPLIED-arg call `at(ints, i, 0)`) yields a spec whose `default` param is `Int32`,
    // but its default VALUE is `null` (type `Null`, a boxed `ptr`). An adapter that binds the
    // `Int32` param to `null` emits an `i32`-param call passed a `ptr` — an LLVM ABI mismatch.
    // Such an adapter is also DEAD: an OMITTED-arg call binds `D` from the default's type (`Null`),
    // monomorphizing to the DISTINCT `at$…_Null` spec (whose default param IS `Null`-typed and
    // whose adapter is well-formed), never to the concrete-`D` spec. So when ANY defaultable param's
    // monomorphized type cannot hold its default value's representation, we skip the descriptor for
    // this spec entirely: only fully-supplied DIRECT calls reach it, and those need no adapter (no
    // under-arity indirect call to this spec value can occur). Non-generic optional params (e.g.
    // `pad: String = " "`) are unaffected — the default's type matches the param representation.
    // A default whose VALUE type cannot inhabit the (monomorphized) PARAM type. The canonical
    // hazard is a `Null` default into a concrete-scalar param: `Null` is a boxed `ptr`, while the
    // param is an unboxed `i32`/`f64`/string-ptr that a `Null` simply cannot represent. (A `Null`
    // default into a `Null`, union, or `AnyVal` param is fine — the param holds a ptr there.)
    fn default_cannot_inhabit_param(default_ty: &Type, param_ty: &Type) -> bool {
        matches!(default_ty, Type::Null)
            && !matches!(param_ty, Type::Null)
            && !is_union_ty(param_ty)
            && !is_nullable_sealed_record(param_ty) // NullableRecord is a nullable ptr; null inhabits it
            && !is_nullable_sum(param_ty) // PERFORMANCE.md § Nullable sums: likewise a nullable `*SumNode`
            && !matches!(param_ty, Type::TypeVar(_))
    }
    let any_default_repr_invalid = params[required..].iter().any(|p| {
        match p.default.as_deref() {
            Some(d) => default_cannot_inhabit_param(&d.ty(), &p.ty),
            None => false,
        }
    });
    if any_default_repr_invalid {
        return;
    }

    // Descriptor entries: one per arity in required..=total. The last (k == total) is the
    // real function itself; the rest are default-fill adapters.
    let mut entries: Vec<FuncId> = Vec::with_capacity(total - required + 1);
    for arity in required..total {
        let adapter_fid = ctx.alloc_func_id();
        let symbol = format!("{}$default{}", real_symbol_prefix, arity);
        ctx.default_adapters.insert((real_fid, arity), adapter_fid);
        entries.push(adapter_fid);
        ctx.pending_adapters.push(AdapterSpec {
            adapter_fid,
            symbol,
            real_slot,
            real_fn_ty: real_fn_ty.clone(),
            params: params.to_vec(),
            arity,
            ret_type: ret_type.clone(),
            span,
        });
    }
    entries.push(real_fid);
    ctx.default_descriptors.insert(real_fid, DefaultDescriptor { required, total, entries });
}

/// Synthesize and lower one default-fill adapter (see `AdapterSpec`). The adapter is built as
/// a `TypedExpr::Function` whose parameters are the first `arity` params (defaults stripped),
/// and whose body is a block that binds each remaining parameter to its default expression and
/// then calls the real function with the full argument list. Reusing `TypedExpr` means the
/// normal lowering path handles RC, coercion, and chained/earlier-param default references.
pub(crate) fn lower_adapter(spec: &AdapterSpec, nested: Option<&NestedAdapter>, ctx: &mut LowerCtx) {
    let AdapterSpec { adapter_fid, symbol, real_slot, real_fn_ty, params, arity, ret_type, span } = spec;
    let span = *span;

    // Adapter parameters: the first `arity` real params, defaults removed (they are now
    // mandatory inputs). They reuse the real params' slots so default expressions that
    // reference earlier parameters resolve to the same LocalGet slots.
    let adapter_params: Vec<TypedParam> = params[..*arity]
        .iter()
        .map(|p| TypedParam { slot: p.slot, name: p.name.clone(), ty: p.ty.clone(), default: None })
        .collect();

    // Body block: bind each defaulted param to its default, then call the real function.
    let mut stmts: Vec<TypedStmt> = Vec::new();
    for p in &params[*arity..] {
        let default_expr = p.default.as_ref()
            .expect("optional param must carry a default")
            .as_ref()
            .clone();
        stmts.push(TypedStmt::Val {
            slot: p.slot,
            name: None,
            value: default_expr,
            ty: p.ty.clone(),
            annotated: false,
            span,
        });
    }

    // Full-arity call to the real function: f(p0, p1, ..., p_{total-1}).
    let real_func = TypedExpr::LocalGet { slot: *real_slot, ty: real_fn_ty.clone(), span };
    let call_args: Vec<TypedExpr> = params
        .iter()
        .map(|p| TypedExpr::LocalGet { slot: p.slot, ty: p.ty.clone(), span })
        .collect();
    let call = TypedExpr::Call {
        func: Box::new(real_func),
        args: call_args,
        result_type: ret_type.clone(),
        // NOT a tail call: the `TailCall` terminator self-jumps to the current function's
        // entry (the adapter), but this call targets the *real* function. Marking it tail
        // would make the adapter loop on itself. A plain Direct call is correct.
        is_tail: false,
        // A full-arity call: never itself a partial application or default-fill.
        partial: false,
        span,
    };
    let body = TypedExpr::Block {
        stmts,
        expr: Box::new(call),
        ty: ret_type.clone(),
        span,
    };

    // Lower through the normal function path under the adapter's forced id. The adapter of a
    // top-level function captures nothing. A local function's adapter is a closure over the same
    // captures, so its defaults can read them and it shares the env its entry is called with.
    let mut host = FuncBuilder::new(
        ctx.alloc_func_id(), None, vec![], false, Type::Null, ctx.intrinsics.clone(),
    );
    let (name, forced_ret, captures) = match nested {
        Some(n) => {
            host.slots = n.builder.slots.clone();
            host.temp_types = n.builder.temp_types.clone();
            host.temp_count = n.builder.temp_count;
            host.cell_slots = n.builder.cell_slots.clone();
            host.local_direct_fns = n.builder.local_direct_fns.clone();
            host.local_direct_fns.insert(NESTED_SELF_SLOT, n.call.clone());
            (None, Some(n.call.ret.clone()), n.captures)
        }
        None => (Some(symbol.as_str()), None, &[][..]),
    };
    lower_function_expr_with_id(
        Some(*adapter_fid),
        forced_ret,
        name,
        &adapter_params,
        &body,
        ret_type,
        captures,
        false,
        &mut host,
        ctx,
    );
}

/// The slot a local function's default adapter calls the function through; no binding has it.
const NESTED_SELF_SLOT: usize = usize::MAX;

/// What the default adapters of a local function share with it.
pub(crate) struct NestedAdapter<'a> {
    captures: &'a [Capture],
    /// The function the local one is defined in, where its captures are read.
    builder: &'a FuncBuilder,
    /// The direct call of the local function, passing the adapter's own env on.
    call: super::SelfCall,
}

/// ADR-036: lower each test `replace` body to a top-level definition under the export's
/// canonical mangled symbol. Function mocks become a `LinFunction` named exactly `{module_key}_
/// {name}`; non-function (val) mocks become a zero-arg `{sym}__val` wrapper. The replaced
/// export's own module skipped emitting that symbol, so this is the sole definition and every
/// caller resolves to it (single LLVM symbol). Run from the MAIN module lowering only.
pub(crate) fn lower_replacements(replacements: &[Replacement], ctx: &mut LowerCtx) {
    for Replacement { sym, is_function, value, ty, span, .. } in replacements {
        let span = *span;
        if *is_function {
            // The export's declared signature drives the emitted function's ABI so callers
            // (which build the call from the import's declared param/ret types) match.
            let (decl_params, decl_ret): (Vec<Type>, Type) = match ty {
                Type::Function { params, ret, .. } => (params.clone(), (**ret).clone()),
                _ => (vec![], Type::Null),
            };
            let fid = ctx.alloc_func_id();
            let mut host = FuncBuilder::new(
                ctx.alloc_func_id(), None, vec![], false, Type::Null, ctx.intrinsics.clone(),
            );
            match value {
                // Primary case: a lambda literal — lower its body directly under the symbol.
                // Params were checked against the export signature, so their types match the
                // declared ABI; we force the declared return type for exactness.
                TypedExpr::Function { params, body, captures, thread_bound, .. } => {
                    lower_function_expr_with_id(
                        Some(fid), None, Some(sym.as_str()),
                        params, body, &decl_ret, captures, *thread_bound, &mut host, ctx,
                    );
                }
                // Fallback: any other function-typed expr (e.g. `replace f = otherFn`). Emit a
                // forwarding wrapper with synthetic params that evaluates the expr and calls it.
                other => {
                    // Synthetic param slots in a high range so they never collide with the
                    // checker's slots (referenced only within this generated body).
                    let base = usize::MAX / 2;
                    let synth_params: Vec<TypedParam> = decl_params
                        .iter()
                        .enumerate()
                        .map(|(i, pty)| TypedParam {
                            slot: base + i,
                            name: format!("__rp{}", i),
                            ty: pty.clone(),
                            default: None,
                        })
                        .collect();
                    let call_args: Vec<TypedExpr> = synth_params
                        .iter()
                        .map(|p| TypedExpr::LocalGet { slot: p.slot, ty: p.ty.clone(), span })
                        .collect();
                    let call = TypedExpr::Call {
                        func: Box::new(other.clone()),
                        args: call_args,
                        result_type: decl_ret.clone(),
                        is_tail: false,
                        partial: false,
                        span,
                    };
                    lower_function_expr_with_id(
                        Some(fid), None, Some(sym.as_str()),
                        &synth_params, &call, &decl_ret, &[], false, &mut host, ctx,
                    );
                }
            }
        } else {
            // Non-function val mock: emit the `{sym}__val` zero-arg wrapper (mirrors the import
            // export path), so reads of the binding (a `Named` call to the wrapper) hit the mock.
            let fid = ctx.alloc_func_id();
            let wrapper_name = format!("{}__val", sym);
            let mut wb = FuncBuilder::new(
                fid, Some(wrapper_name), vec![], false, ty.clone(), ctx.intrinsics.clone(),
            );
            let t = lower_expr(value, &mut wb, ctx);
            let t = coerce_to_slot_type(t, &value.ty(), ty, &mut wb);
            if !wb.is_current_block_terminated() {
                if matches!(ty, Type::Null | Type::Never) {
                    wb.terminate(Terminator::Return(None));
                } else {
                    wb.terminate(Terminator::Return(Some(t)));
                }
            }
            wb.seal();
            ctx.functions.push(wb.finish());
        }
    }
}

// -------------------------------------------------------------------------
// Nested function lowering
// -------------------------------------------------------------------------

pub(crate) fn lower_function_expr(
    name: Option<&str>,
    params: &[TypedParam],
    body: &TypedExpr,
    ret_type: &Type,
    captures: &[Capture],
    thread_bound: bool,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    lower_function_expr_with_id(None, None, name, params, body, ret_type, captures, thread_bound, builder, ctx)
}

/// Lower a closure that is being passed as a callback argument, forcing its return type to
/// the parameter's declared callback return (so AST-compiled higher-order callees receive a
/// raw value). Only used when that return is a concrete (non-union, non-void) type.
pub(crate) fn lower_callback_arg(
    forced_ret: &Type,
    name: Option<&str>,
    params: &[TypedParam],
    body: &TypedExpr,
    ret_type: &Type,
    captures: &[Capture],
    thread_bound: bool,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    lower_function_expr_with_id(None, Some(forced_ret.clone()), name, params, body, ret_type, captures, thread_bound, builder, ctx)
}

/// Whether a local function `val` returns its declared type rather than the closure ABI's box. A
/// capture-free one does, like a top-level function, and so does any that returns a plain scalar:
/// calls by name read the value directly, and the closure entries box it for indirect callers.
pub(crate) fn local_keeps_declared_ret(capture_free: bool, params: &[TypedParam], ret_type: &Type) -> bool {
    (capture_free && params.iter().all(|p| p.default.is_none())) || ret_type.is_numeric() || matches!(ret_type, Type::Bool)
}

/// Lower a function literal. `forced_fid` reuses a pre-assigned FuncId (for top-level
/// named functions registered in `global_fn_slots` during the pre-scan, so that
/// `CallTarget::Direct` references resolve to the actually-emitted function); pass
/// None to allocate a fresh id (anonymous/nested closures).
pub(crate) fn lower_function_expr_with_id(
    forced_fid: Option<FuncId>,
    forced_ret: Option<Type>,
    name: Option<&str>,
    params: &[TypedParam],
    body: &TypedExpr,
    ret_type: &Type,
    captures: &[Capture],
    thread_bound: bool,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    let self_slot = ctx.pending_self_slot.take();
    let group = ctx.pending_group.take();
    let typed_local_ret = if forced_ret.is_none()
        && forced_fid.is_none()
        && self_slot.is_some()
        && local_keeps_declared_ret(captures.is_empty(), params, ret_type)
    {
        Some(ret_type.clone())
    } else {
        None
    };
    let forced_ret = forced_ret.or(typed_local_ret);
    let forced_ret = forced_ret.as_ref();
    // The safe-callback context describes how THIS closure value is consumed (a synchronous
    // combinator argument), not how closures nested in its body are: a closure created inside the
    // body may be returned or stored. Lower the body with the context cleared and restore it for
    // this closure's own capture decisions below.
    let saved_safe_depth = std::mem::replace(&mut ctx.safe_callback_depth, 0);
    // #154: a fresh scalar array literal returned from an `AnyVal`-returning function is built tagged.
    let retagged_body = if ret_type.is_any_val() || matches!(ret_type, Type::Array(i) if i.is_any_val()) { super::coerce::retag_for_slot(body, ret_type) } else { None };
    let body = retagged_body.as_ref().unwrap_or(body);
    let collapsed_body = super::coerce::collapse_alias_union_tail(body, ret_type);
    let body = collapsed_body.as_ref().unwrap_or(body);
    let statement = super::swap::discarded(body, ctx).filter(|_| *ret_type == Type::Null);
    let body = statement.as_ref().unwrap_or(body);
    let fid = group.as_ref().map(|g| g.1).or(forced_fid).unwrap_or_else(|| ctx.alloc_func_id());

    // Build param temps for the inner function.
    let mut inner_param_count = 0u32;
    let mut inner_params: Vec<(Temp, Type)> = Vec::new();

    // Known before the body is lowered, which may build this function's own closure.
    let thread_bound = thread_bound
        || (!ctx.thread_bound_slots.is_empty() && super::refers_to_any(body, &ctx.thread_bound_slots));
    if thread_bound {
        ctx.thread_bound_fns.insert(fid);
    }

    // Closure env pointer as first param (if any captures).
    let is_closure = !captures.is_empty();
    if is_closure {
        let env_temp = Temp(inner_param_count);
        inner_param_count += 1;
        inner_params.push((env_temp, Type::Null)); // env pointer; actual type resolved at codegen
    }

    // Explicit parameters.
    let mut slot_to_temp: HashMap<usize, Temp> = HashMap::new();
    for param in params {
        let t = Temp(inner_param_count);
        inner_param_count += 1;
        inner_params.push((t, param.ty.clone()));
        slot_to_temp.insert(param.slot, t);
    }

    let mut inner_builder = FuncBuilder {
        id: fid,
        name: name.map(|s| s.to_string()),
        params: inner_params,
        is_closure,
        ret_ty: ret_type.clone(),
        blocks: Vec::new(),
        current_block: BlockId(0),
        current_span: None,
        temp_count: inner_param_count,
        temp_types: {
            let mut m = HashMap::new();
            for (t, ty) in &{
                let mut v = if is_closure { vec![(Temp(0), Type::Null)] } else { vec![] };
                for p in params { let t = Temp(v.len() as u32); v.push((t, p.ty.clone())); }
                v
            } {
                m.insert(*t, ty.clone());
            }
            m
        },
        sum_scrut_box: HashMap::new(),
        compound_pattern: 0,
        deferred_narrowing: false,
        block_counter: 1,
        slots: slot_to_temp,
        intrinsic_slots: builder.intrinsic_slots.clone(),
        flat_val_slots: Default::default(),
        checked_read_temps: Default::default(),
        record_pointer_temps: Default::default(),
        window_loops: Vec::new(),
        literals: Vec::new(),
        windows: Default::default(),
        window_keys: Default::default(),
        inbounds_keys: Default::default(),
        diverged_blocks: std::collections::HashSet::new(),
        cell_slots: HashMap::new(),
        created_cells: Vec::new(),
        // A function is not in its own env. Where it uses its own name as a value, the closure
        // is built afresh over that env, as for a sibling; alone it is a group of one.
        group: group.as_ref().map(|g| g.0.clone()).or_else(|| {
            self_slot.map(|slot| {
                let own = super::GroupMember {
                    slot,
                    fid,
                    params: params.iter().map(|p| p.ty.clone()).collect(),
                    ret: ret_type.clone(),
                    closure_ty: Type::Function {
                        params: params.iter().map(|p| p.ty.clone()).collect(),
                        ret: Box::new(ret_type.clone()),
                        required: params.iter().filter(|p| p.default.is_none()).count(),
                        lset: lin_check::types::LambdaSet::Top,
                        opaque: false,
                    },
                };
                std::rc::Rc::new(super::FnGroup { members: vec![own], captures: captures.to_vec() })
            })
        }),
        group_calls: HashMap::new(),
        nonneg_range_ivs: std::collections::HashSet::new(),
        store_results: Vec::new(),
        local_fn_exprs: HashMap::new(),
        splice_candidates: Default::default(),
        spliced: Default::default(),
        local_direct_fns: builder.local_direct_fns.clone(),
        self_call: None,
        ret_exits: Vec::new(),
    };

    if let Some((g, _)) = &group {
        for m in &g.members {
            if Some(m.slot) != self_slot {
                inner_builder.group_calls.insert(
                    m.slot,
                    super::SelfCall { slot: m.slot, fid: m.fid, is_closure: !g.captures.is_empty(), params: m.params.clone(), ret: m.ret.clone() },
                );
            }
        }
    }

    // Add entry block. Tag it with the function body's span so coverage records a
    // region covering the whole function body (the most important coverage region).
    inner_builder.blocks.push(BasicBlock {
        id: BlockId(0),
        label: Some("entry".into()),
        instructions: Vec::new(),
        terminator: Terminator::Unreachable,
        span: Some(body.span()),
        instr_spans: Vec::new(),
    });

    // Add capture slots: captured variables become FieldGet on the env pointer.
    if is_closure {
        let env_temp = Temp(0);
        for (i, cap) in captures.iter().enumerate() {
            // A mutable capture holds a heap-cell POINTER (shared by reference); an
            // immutable one holds the captured value directly.
            let cap_ty = if cap.is_mutable { Type::TypeVar(u32::MAX) } else { capture_value_ty(cap, builder) };
            let cap_t = inner_builder.alloc_temp(cap_ty.clone());
            // Env access is a raw struct load by index, NOT a Lin object field access.
            inner_builder.emit(Instruction::EnvCapture {
                dst: cap_t,
                env: env_temp,
                index: i as u32,
                ty: cap_ty,
            });
            inner_builder.slots.insert(cap.outer_slot, cap_t);
            if cap.is_mutable {
                // Inside the closure, this slot is a cell: reads/writes go through it.
                // Promote a `Null`-typed cell to `AnyVal` to match the outer MakeCell promotion
                // (see TypedStmt::Var) — otherwise a `found = item` write would coerce the
                // value to Null (storing a null pointer) and reads would always see null.
                let inner_cell_ty = if matches!(cap.ty, Type::Null) { Type::TypeVar(u32::MAX) } else { cap.ty.clone() };
                inner_builder.cell_slots.insert(cap.outer_slot, inner_cell_ty);
            }
        }
    }

     // body scope
    // DEBUG (Phase 3): record each parameter's source name + type as a DWARF formal-parameter, so
    // a `--debug` build shows function params by name in the debugger. Purely additive metadata
    // (see `Instruction::DebugDeclare`): it emits no machine code and is ignored by non-debug
    // codegen. Use the function body span for the declared line (params have no own span). Skip
    // the implicit closure env pointer (it has no source name). Captured `var`s become cell
    // pointers and are intentionally NOT declared (their logical value is behind a deref).
    for (i, param) in params.iter().enumerate() {
        if let Some(&t) = inner_builder.slots.get(&param.slot) {
            inner_builder.emit(Instruction::DebugDeclare {
                temp: t,
                name: param.name.clone(),
                ty: param.ty.clone(),
                // 1-based parameter ordinal (DWARF `arg:` index). Each must be distinct.
                param_no: Some((i + 1) as u32),
                span: body.span(),
            });
        }
    }
    // RETURN-position sealed-literal fast path (sealed-records Stage 1). When the body IS an object
    // LITERAL whose declared return type is a sealed scalar record, construct the packed struct
    // DIRECTLY (`try_lower_sealed_literal`) instead of lowering a boxed `lin_object_alloc` and then
    // emitting a project-into-sealed `Coerce` at the return site (below). The boxed path left the
    // boxed `LinObject` intermediate ORPHANED — `pop_scope_releasing_keep(&[ret_temp, raw_ret])`
    // keeps `raw_ret` (the box) on the assumption it backs the return value, but the actual return
    // value is the FRESH sealed struct the Coerce materialized, so the box (+ its String field[s])
    // leaked on EVERY call. The fast path produces the sealed struct as `raw_ret` itself (already
    // a fresh +1), so there is no box, no return-coercion, and no leak. Only fires when the
    // effective return target IS the sealed record: anonymous closures use the boxed (TypeVar) ABI
    // and so fall through to the boxed path (where the boxed-object result is correct). The
    // `effective_ret` here MUST match the one recomputed below (same inputs, all known pre-body).
    let void_ret_pre = matches!(ret_type, Type::Null | Type::Never);
    let effective_ret_pre = if let Some(fr) = forced_ret {
        fr.clone()
    } else if forced_fid.is_none() && !void_ret_pre && !returns_raw_string(ret_type) {
        Type::TypeVar(u32::MAX)
    } else {
        ret_type.clone()
    };
    // A local function's adapters are known before its body is lowered, so that the body can call
    // itself with defaulted arguments omitted.
    let nested_adapters = if params.iter().any(|p| p.default.is_some()) && !ctx.default_descriptors.contains_key(&fid) {
        let queued = ctx.pending_adapters.len();
        register_default_adapters(fid, NESTED_SELF_SLOT, "", params, ret_type, body.span(), ctx);
        ctx.pending_adapters.split_off(queued)
    } else {
        Vec::new()
    };
    inner_builder.self_call = self_slot.map(|slot| super::SelfCall {
        slot,
        fid,
        is_closure,
        params: params.iter().map(|p| p.ty.clone()).collect(),
        ret: effective_ret_pre.clone(),
    });
    // RETURN-position UNBOXED-SUM fast path (unboxed-sumtype Stage 2). When the body IS a sum-type
    // construction LITERAL whose effective return type is a sum type, construct the packed `SumNode`
    // DIRECTLY (`try_lower_sum_literal`, which also pushes the per-variant expected type into each
    // RECURSIVE CHILD field so a nested child literal is built AS a `SumNode` too — design §6 gap 1)
    // instead of lowering a boxed `LinObject` and projecting it at the return site. The boxed path
    // boxed the nested children as plain objects, then stored those boxed-object pointers into the
    // parent node's owned `*SumNode` child slots — reading a child's discriminant then read boxed
    // memory → garbage tag → "non-exhaustive match". This makes a TAIL-RETURN sum literal lower
    // identically to a `val n: <Sum> = {…}; n` binding (which already routes through
    // `lower_value_into_slot` → `try_lower_sum_literal`), closing the tail-return pushdown gap.
    // Make `packed_elem_slots` function-scoped while lowering THIS body. A packed-array-element
    // VIEW recorded in an OUTER function (`val r = arr[i]`) carries (array,index) TEMPS valid only
    // there; a nested closure must NOT re-emit `SealedArrayFieldGet` off them (codegen → `ptr null`
    // → arith panic). Hide them during body lowering — captured uses fall to the generic FieldGet
    // on the env value — and restore before the MakeClosure capture-reads (below), which run in the
    // outer builder and DO need the view to materialize a captured element by value.
    let saved_packed_elem_slots = std::mem::take(&mut ctx.packed_elem_slots);
    begin_ret_exit(&mut inner_builder, ret_type.clone());
    let body_value = if super::match_::sum_literal_target(&effective_ret_pre).is_some() {
        match super::coerce::try_lower_node_literal(body, &effective_ret_pre, &mut inner_builder, ctx) {
            Some(t) => t,
            None => lower_expr(body, &mut inner_builder, ctx),
        }
    } else if crate::repr::sum_type_eligible(ret_type)
        && matches!(effective_ret_pre, Type::TypeVar(u32::MAX))
        && matches!(body, TypedExpr::MakeObject { .. } | TypedExpr::Block { .. })
    {
        // A closure with the uniform boxed-return ABI (`effective_ret_pre` is `TypeVar(MAX)`) whose
        // DECLARED return is an unboxed sum: build the literal straight into a `SumNode` (moving a
        // recursive child such as a `reduce` accumulator into it) and let the return coercion box
        // the node. Lowering it as a sealed variant record instead boxed a record the boxed->SumNode
        // projection cannot read, and re-materialised the child subtree per call (#206).
        match try_lower_sum_literal(body, ret_type, &mut inner_builder, ctx) {
            Some(t) => t,
            None => lower_expr(body, &mut inner_builder, ctx),
        }
    } else if is_sealed_scalar_repr(&effective_ret_pre) {
        match try_lower_sealed_literal(body, &effective_ret_pre, &mut inner_builder, ctx) {
            Some(t) => t,
            None => lower_expr(body, &mut inner_builder, ctx),
        }
    } else {
        lower_expr(body, &mut inner_builder, ctx)
    };
    let body_value_ty = inner_builder.temp_types.get(&body_value).cloned().unwrap_or_else(|| body.ty());
    let (raw_ret, _) = finish_ret_exit(&mut inner_builder, body_value, body_value_ty);
    // Use the lowered temp's ACTUAL type for the return coercion, not the surface
    // `body.ty()`. They can disagree when the body reads a mutably-captured `var` whose
    // declared type was widened by reassignment: e.g. `var found = null; ...; found` has
    // surface type `Null`, but the cell (and the CellGet temp) is `AnyVal`. Trusting the
    // stale `Null` would coerce the live AnyVal value to a boxed null on return.
    let body_ty = inner_builder.temp_types.get(&raw_ret).cloned().unwrap_or_else(|| body.ty());
    // Closure return ABI:
    // - `forced_ret` (set when this closure is a callback argument whose parameter declares
    //   a concrete return, e.g. groupBy's `keyFn: (AnyVal) => String`): return exactly that
    //   type so AST-compiled higher-order callees, which call back with the declared
    //   signature, get a raw (unboxed) value.
    // - otherwise an ANONYMOUS closure (no pre-assigned FuncId — i.e. not a top-level named
    //   function) uses the uniform boxed (AnyVal) ABI: it is only ever reached through the
    //   closure calling convention (incl. AST `build_closure_call_typed`, which reads the
    //   result's payload at offset 8), so it must always return a boxed TaggedVal*. This
    //   applies even to capture-less closures (which were previously mis-returning raw).
    // - top-level named functions (forced_fid set) keep their declared return — they are
    //   Direct-called with exact signatures.
    // - void (Null/Never) returns stay void.
    let is_anonymous = forced_fid.is_none();
    let void_ret = matches!(ret_type, Type::Null | Type::Never);
    // A tuple returned as a list becomes it before the boxed closure ABI hides which it is.
    let (raw_ret, body_ty) = match lin_check::compat::list_slot_for(&body_ty, ret_type) {
        Some(list) if !inner_builder.is_current_block_terminated() => {
            (coerce_to_slot_type(raw_ret, &body_ty, list, &mut inner_builder), list.clone())
        }
        _ => (raw_ret, body_ty),
    };
    let effective_ret = if let Some(fr) = forced_ret {
        fr.clone()
    } else if is_anonymous && !void_ret && !returns_raw_string(ret_type) {
        Type::TypeVar(u32::MAX)
    } else {
        ret_type.clone()
    };
    // ADR-009: a closure declared to return a scalar or a `String` whose body is a dynamic
    // (`AnyVal`) value returns it through the boxed closure ABI, and the caller reads the box as
    // the declared type. Check the box's kind here, as a named function's return conversion does
    // (`(): Int32 => v` with `v` a `String` box faults instead of returning garbage). The checked
    // conversion's result is unused: the box itself is still what is returned.
    let body_dynamic = body_ty.is_any_val() || matches!(&body_ty, Type::Union(ms) if ms.iter().any(|m| m.is_any_val()));
    if body_dynamic
        && effective_ret != *ret_type
        && !inner_builder.is_current_block_terminated()
        && (ret_type.is_numeric() || matches!(ret_type, Type::Bool | Type::IntLit(_) | Type::Str))
    {
        let dst = inner_builder.alloc_temp(ret_type.clone());
        inner_builder.emit(Instruction::Coerce { dst, src: raw_ret, from_ty: body_ty.clone(), to_ty: ret_type.clone() });
    }
    // A scalar numeric width change on the return path (e.g. a `Float32` body value returned
    // where the declaration says `Float64`, or a narrower int) is a representation change codegen
    // must materialize via fpext/fptrunc/sext (`compile_ir_coerce`'s numeric-widening arm), just
    // like at a binding/slot store (`coerce_to_slot_type`). Without it the raw (e.g. `float`) value
    // flowed straight into the `Return`/box site and emitted invalid LLVM (a `float` operand where
    // the signature declares `double`). `type_repr_differs` only covers the union/AnyVal box boundary,
    // so the scalar-numeric case is checked separately — mirroring `coerce_to_slot_type`.
    let ret_coerced;
    // #206: an anonymous closure (uniform boxed-return ABI) whose body is an unboxed-sum value
    // returns it KEEP-PACKED: a `TaggedVal(TAG_SUMNODE)` shell over a retained node (O(1)), instead
    // of materializing the whole subtree into a boxed map just so the caller can re-project it
    // (a `reduce` whose accumulator is a sum tree was O(n) per step, O(n^2) overall). Every reader
    // of a boxed sum tag-dispatches (`sumnode_project_from_boxed`, `lin_union_force_to_map`, ...).
    // The node's own scope-exit release (`sum_materialized_return` below) balances the retain here.
    let keep_packed_sum_return = !inner_builder.is_current_block_terminated()
        && is_anonymous
        && forced_ret.is_none()
        && !void_ret
        && crate::repr::sum_type_eligible(&body_ty)
        // Only when the DECLARED return is itself an unboxed sum: a closure declared `: AnyVal`
        // hands its result to dynamic readers, which expect a materialized map.
        && crate::repr::sum_type_eligible(ret_type);
    let ret_temp = if keep_packed_sum_return {
        let dst = inner_builder.alloc_temp(effective_ret.clone());
        inner_builder.emit(Instruction::Call {
            dst,
            callee: CallTarget::Named("lin_box_sumnode".to_string()),
            args: vec![raw_ret],
            ret_ty: effective_ret.clone(),
        });
        ret_coerced = true;
        dst
    } else if !inner_builder.is_current_block_terminated()
        && (type_repr_differs(&body_ty, &effective_ret)
            || scalar_numeric_repr_differs(&body_ty, &effective_ret)
            // ADR-018: a literal bound to a function-type annotation returns the ANNOTATED width
            // (e.g. a `(UInt8): UInt8` literal under `(UInt8) => Int32`): zext/sext at return.
            || (int_width_repr_differs(&body_ty, &effective_ret)
                && body_ty.bit_width() < effective_ret.bit_width())
            || flat_scalar_array_repr_differs(&body_ty, &effective_ret)
            || anon_object_slot_repr_differs(&body_ty, &effective_ret))
    {
        let dst = inner_builder.alloc_temp(effective_ret.clone());
        inner_builder.emit(Instruction::Coerce {
            dst, src: raw_ret, from_ty: body_ty.clone(), to_ty: effective_ret.clone(),
        });
        ret_coerced = true;
        dst
    } else {
        ret_coerced = false;
        raw_ret
    };
    // `raw_ret` is normally KEPT alongside `ret_temp`: when the return coercion BOXES a concrete
    // heap value into a union/AnyVal (`lin_box_object`/`_array`/`_str`/…), the box borrows
    // `raw_ret`'s pointer WITHOUT bumping its rc, so releasing `raw_ret` would free what the
    // returned box wraps. The ONE case where keeping `raw_ret` is wrong is the REVERSE edge: an
    // UNBOX of a union/AnyVal body to a SCALAR (non-rc) result — e.g. an `AnyVal` body `j[0]["x"]`
    // returned as the declared `Int32`. There codegen reads the scalar value out of the box; the
    // returned `ret_temp` is a plain scalar that owns NO heap pointer, so the box `raw_ret` is a
    // fresh +1 `TaggedVal` that nothing else references. Keeping it ORPHANS it (a 16-byte per-call
    // leak through the dynamic field/index read); releasing it frees only the box shell (plus its
    // cached/scalar inner, which is a no-op) — safe, no double-free.
    //
    // CRUCIALLY this excludes unboxing to a CONCRETE HEAP type (Object/Array/String/Map): there
    // `ret_temp` is the box's INNER pointer (the returned value), so releasing `raw_ret` would drop
    // that pointer's rc and free the value being returned (a use-after-free / double-free). So the
    // exclusion is gated on the result being NON-rc. Every other coercion (box, numeric width,
    // flat-array widen, unbox-to-heap) keeps `raw_ret` exactly as before.
    let unboxes_to_scalar = ret_coerced
        && is_union_ty(&body_ty)
        && !is_union_ty(&effective_ret)
        && !is_rc_type(&effective_ret);
    // SEALED PROJECTION from a concrete heap object: when a concrete unsealed `LinObject*`
    // (`raw_ret`) is PROJECTED into a fresh sealed struct (`ret_temp`), the projection produces
    // an INDEPENDENT copy — it calls `lin_object_get` for each field and retains the heap values
    // it stores. `raw_ret` is NOT aliased by `ret_temp` (unlike the box case where the box
    // borrows `raw_ret`'s inner pointer). Keeping `raw_ret` in `return_keep` prevents
    // `pop_scope_releasing_keep` from emitting a Release for it → the `LinObject*` leaks (one
    // per call). Release `raw_ret` by NOT keeping it.
    //
    // Gate: `ret_coerced` (a coercion happened) + `raw_ret` is a concrete RC object (not a union
    // box, so the box-inner-aliasing concern does not apply) + `effective_ret` is a sealed scalar
    // record (a projection, not a box). A sealed array target or a union target uses the box
    // path and must keep `raw_ret`.
    let sealed_projection_from_object = ret_coerced
        && !is_union_ty(&body_ty)
        && is_rc_type(&body_ty)
        && is_sealed_scalar_repr(&effective_ret);
    // D3b ANON OBJECT PROJECTION: same logic as sealed_projection_from_object but the result
    // is an unsealed LinObject* (not a packed sealed struct). `boxed_object_project` produces a
    // FRESH +1 LinObject with only the target fields — `raw_ret` is not aliased by `ret_temp`.
    // Must release `raw_ret` via scope-exit rather than keeping it, to avoid a per-call leak.
    let anon_object_projection_from_object = ret_coerced
        && !is_union_ty(&body_ty)
        && is_rc_type(&body_ty)
        && anon_object_slot_repr_differs(&body_ty, &effective_ret);
    // SEALED-ARRAY PROJECTION from a union box: a union/AnyVal body (`raw_ret` is a `TaggedVal*` box)
    // returned as a declared sealed-record array (`: T[]`). The return coercion is
    // `sealed_array_project_owned` (compile_ir_coerce's `to_sealed_arr && !from_sealed_arr` +
    // `is_union_type(from)` arm), which produces a FRESH +1-OWNED packed array (`ret_temp`) — it
    // RETAINS the kept-packed buffer (kp) or rebuilds a new one. `ret_temp` therefore does NOT alias
    // `raw_ret` in the borrow sense, so `raw_ret` (the box) must be FULLY released at scope exit
    // (`lin_tagged_release`: free the shell AND decrement its inner), which balances project_owned's
    // retain. Keeping `raw_ret` (the default) leaks the box shell + an inner ref every call (an
    // RSS-linear leak, e.g. `f(): T[] => xs.flatMap(...).reduce(seed, …)` where reduce returns the
    // boxed seed). Mirrors `sealed_projection_from_object` but for a union (boxed) body + array target.
    let sealed_array_projection_from_union = ret_coerced
        && is_union_ty(&body_ty)
        && is_sealed_scalar_array(&effective_ret);
    // SUM MATERIALIZATION: a `*SumNode` body returned through a non-sum (AnyVal/union) slot is
    // DEEP-COPIED into a boxed map by the return coercion, so `ret_temp` does not alias `raw_ret`
    // and the node must be released at scope exit rather than kept.
    let sum_materialized_return = ret_coerced
        && crate::repr::sum_type_eligible(&body_ty)
        && !crate::repr::sum_type_eligible(&effective_ret)
        && is_union_ty(&effective_ret);
    // NULLABLE-RECORD BOX: a `T | Null` sealed-record body (a raw nullable pointer; NOT `is_union_ty`)
    // returned through a union/AnyVal slot is boxed by codegen's `box_nullable_record` (`lin_box_record`),
    // which RETAINS the struct -- `ret_temp` owns an independent +1. `raw_ret` (an owning read /
    // call result) keeps its own +1 and must be released at scope exit, not kept (it leaked one
    // reference per call).
    let nullable_record_boxed_return = ret_coerced
        && (is_nullable_sealed_record(&body_ty) || is_nullable_sum(&body_ty))
        && is_union_ty(&effective_ret);
    // NULLABLE-RECORD RE-PROJECTION: a `PtR | Null` body (an `if`/`match` merging a reordered or
    // narrower record with `null`) returned as `Pt | Null` of another layout is re-projected into a
    // fresh struct (`conv_nullable_record_source`). `ret_temp` does not alias `raw_ret`, which keeps its
    // own +1 and must be released at scope exit (#490).
    let nullable_record_reproject_return = ret_coerced
        && matches!(super::conv::boundary(&body_ty, &effective_ret), Some(super::conv::ConvKind::NullableRecordReproject));
    // SEALED-RECORD BOX: a packed sealed-record body returned through a union/AnyVal slot is wrapped by
    // codegen's sealed->union Coerce (`lin_box_record`, which RETAINS the struct, or a fresh
    // materialized map). Either way `ret_temp` owns an independent +1 and `raw_ret` (an owning
    // read / call result / retained param) keeps its own +1, so it must be released at scope exit,
    // not kept (it leaked one sealed struct per call, e.g. a `(acc: Rec, k) => acc` reducer, #201).
    let sealed_record_boxed_return = ret_coerced
        && is_sealed_scalar_repr(&body_ty)
        && is_union_ty(&effective_ret);
    // SEALED -> BOXED-OBJECT RETURN: a packed sealed record body returned as a declared record type
    // that is NOT packable (a nullable-scalar field, `{ v: Int32, n: Int32 | Null }`): codegen
    // MATERIALIZES a fresh independent `LinMap`, so `raw_ret` keeps its own +1 and must be released
    // at scope exit, not kept (#250).
    let sealed_to_boxed_object_return = ret_coerced
        && is_sealed_scalar_repr(&body_ty)
        && matches!(effective_ret, Type::Object { .. })
        && !is_sealed_scalar_repr(&effective_ret);
    // BOXED OBJECT -> SUM: a concrete boxed object body (a sum-typed literal that fell back from the
    // `SumNode` fast path, e.g. one with a spread) returned as a declared unboxed sum is PROJECTED
    // into a fresh `SumNode` (`sumnode_project_from_boxed`, a deep copy). `ret_temp` does not alias
    // `raw_ret`, so the object keeps its own +1 and must be released at scope exit, not kept (it
    // leaked the object and everything it retained on every call, #453).
    let sum_projection_from_object = ret_coerced
        && !is_union_ty(&body_ty)
        && is_rc_type(&body_ty)
        && !crate::repr::sum_type_eligible(&body_ty)
        && crate::repr::sum_type_eligible(&effective_ret)
        // Representations do not exist yet at lowering time, so require a body that is PROVABLY a boxed
        // object: the result of a `MakeObject` with a spread (`make_object_repr` can never make that a
        // `SumNode`). A value merely TYPED as an object (a variant-narrowed binding, a `Copy`/`Phi` of a
        // sum) may already be a `SumNode` at runtime, where the return coercion is an identity that
        // aliases `raw_ret`, and releasing it would free the node being returned.
        && inner_builder.blocks.iter().flat_map(|b| b.instructions.iter()).any(|i| {
            matches!(i, Instruction::MakeObject { dst, spreads, .. } if *dst == raw_ret && !spreads.is_empty())
        });
    let return_keep: Vec<Temp> = if void_ret {
        // A void (`: Null`/`Never`) function emits `Return(None)` — the body value is NOT returned.
        // Keep NOTHING, so an OWNED heap body value (now possible since a `: Null` body may be any
        // type — e.g. ending in `m[k] = v`, which evaluates to the stored heap value) is RELEASED
        // at scope exit rather than leaked. Previously a void body was always `Null` (a non-owning
        // const), so keeping it was harmless; an owned body value must be dropped here.
        vec![]
    } else if unboxes_to_scalar
        || sealed_projection_from_object
        || anon_object_projection_from_object
        || sealed_array_projection_from_union
        || sum_materialized_return
        || nullable_record_boxed_return
        || nullable_record_reproject_return
        || sealed_record_boxed_return
        || sealed_to_boxed_object_return
        || sum_projection_from_object
    {
        // For these cases `raw_ret` does not alias `ret_temp`: release it via scope-exit. For
        // `sealed_array_projection_from_union`, `raw_ret` is a union box whose full release
        // (`lin_tagged_release`) frees the shell and decrements its inner, balancing the +1 that
        // `sealed_array_project_owned` added to the returned packed array.
        vec![ret_temp]
    } else {
        // Default: keep both ret_temp and raw_ret from scope-exit release.
        // For unboxes_to_concrete_heap, raw_ret is kept here (preventing scope-exit Release which
        // would incorrectly call lin_tagged_release → decrement inner + free shell). The shell is
        // freed separately via FreeBoxShell below, after scope pop.
        vec![ret_temp, raw_ret]
    };
    // Captured-cell cleanup: free PROVABLY-non-escaping cells created in this function body.
    // A cell is freed here only if NO closure capturing it escaped (see the escape analysis at
    // MakeClosure). `FreeCell` releases the cell's owned value (tag-aware/concrete) then frees
    // the cell allocation. Done at the single function-scope exit (this block, before the
    // scope-release Releases and the Return) — never inside the loop that uses it. Skipped when
    // the block already diverged (dead code). A cell pointer is never the return value (returns
    // come from CellGet copies, which `rc_insert` clones/retains independently), but we still
    // exclude ret_temp/raw_ret defensively. A cell a surviving closure captured is refcounted
    // (`CaptureRelease::Cell`), so this only drops the creator's reference.
    if !inner_builder.is_current_block_terminated() {
        let to_free: Vec<(Temp, Type)> = inner_builder
            .created_cells
            .iter()
            // Only free entry-block cells: the entry block dominates this exit block, so the
            // MakeCell dominates the FreeCell (LLVM SSA dominance). A cell created inside a
            // conditional/loop branch is left leaking (sound — see `created_cells` doc).
            .filter(|(c, _, blk)| {
                (*blk == BlockId(0)
                    || block_dominates_exit_acyclic(&inner_builder.blocks, *blk, inner_builder.current_block))
                    && !return_keep.contains(c)
            })
            .map(|(c, ty, _)| (*c, ty.clone()))
            .collect();
        for (cell, ty) in to_free {
            inner_builder.emit(Instruction::FreeCell { cell, ty, stack: false });
        }
    }
    if !inner_builder.is_current_block_terminated() {
        // Void-returning functions must Return(None) — codegen gives them a void LLVM
        // signature, so returning a value would be a type mismatch.
        if void_ret {
            inner_builder.terminate(Terminator::Return(None));
        } else {
            inner_builder.terminate(Terminator::Return(Some(ret_temp)));
        }
    }

    let compiled_ret = effective_ret.clone();
    inner_builder.ret_ty = effective_ret;
    let inner_fn = inner_builder.finish();
    ctx.pending_functions.push(inner_fn);
    ctx.safe_callback_depth = saved_safe_depth;
    // Restore the outer function's packed-elem views before the capture-reads below — they run in
    // the outer builder and consult `packed_elem_slots` to materialize a captured element view.
    ctx.packed_elem_slots = saved_packed_elem_slots;

    // A top-level function's adapters were registered before its body was lowered. A local
    // one's are built here, where its captures are in scope.
    if !nested_adapters.is_empty() {
        let call = super::SelfCall {
            slot: NESTED_SELF_SLOT,
            fid,
            is_closure,
            params: params.iter().map(|p| p.ty.clone()).collect(),
            ret: compiled_ret,
        };
        for spec in nested_adapters {
            lower_adapter(&spec, Some(&NestedAdapter { captures, builder, call: call.clone() }), ctx);
        }
    }

    // In the outer function, emit a MakeClosure instruction.
    //
    // OWNING-CAPTURE MODEL (mirrors the array/object container rule): the closure env owns one
    // reference per heap/union capture, so the closure may safely OUTLIVE the scope that
    // produced the captured value (e.g. a closure returned from a `map` callback into the result
    // array). For each captured value temp:
    //   - a mutably-captured `var` stores the CELL POINTER (shared by reference, ADR-024); the
    //     cell has its own MakeCell/FreeCell/escaping-cell lifecycle, so it stays borrow-only —
    //     do NOT retain it here, and do NOT release it on closure free.
    //   - a concrete-rc value (Str/Array/Object/Function) is retained in place (`Retain`), so the
    //     env holds an independent +1; `lin_closure_release` drops it via the capture descriptor.
    //   - a union/AnyVal value is CLONED (`CloneBox` → `lin_tagged_clone`) so the env owns its OWN
    //     `TaggedVal*` box (never an alias of a borrowed caller box, whose free would double-free
    //     the shared box); `lin_closure_release` frees that owned box.
    // Scalars need no ownership. This is the store-side discipline of `rc_insert`, applied to the
    // closure env.
    let (capture_temps, capture_kinds) = build_capture_env(captures, body.span(), builder, ctx);

    if let Some(slot) = self_slot {
        if !is_closure && params.iter().all(|p| p.default.is_none()) {
            builder.local_direct_fns.insert(
                slot,
                super::SelfCall { slot, fid, is_closure: false, params: params.iter().map(|p| p.ty.clone()).collect(), ret: effective_ret_pre.clone() },
            );
        }
    }

    let closure_ty = Type::Function {
        params: params.iter().map(|p| p.ty.clone()).collect(),
        ret: Box::new(ret_type.clone()),
        required: params.iter().filter(|p| p.default.is_none()).count(),
        lset: lin_check::types::LambdaSet::Top,
        opaque: false,
    };
    let dst = builder.alloc_temp(closure_ty.clone());
    builder.emit(Instruction::MakeClosure {
        dst,
        func: fid,
        captures: capture_temps,
        capture_kinds,
        ret_ty: closure_ty.clone(),
        thread_bound,
    });
    dst
}

/// The env words and release kinds for a closure over `captures`, read from `builder`'s slots.
fn build_capture_env(
    captures: &[Capture],
    span: lin_common::Span,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> (Vec<Temp>, Vec<CaptureRelease>) {
    let mut capture_temps: Vec<Temp> = Vec::with_capacity(captures.len());
    let mut capture_kinds: Vec<CaptureRelease> = Vec::with_capacity(captures.len());
    for cap in captures {
        // #163: capture a narrowed `*SumNode` at its STORED sum type (`capture_value_ty`), the
        // same type the closure body's capture slot was given above.
        let widened_cap;
        let cap = if !cap.is_mutable && capture_value_ty(cap, builder) != cap.ty {
            widened_cap = Capture { ty: capture_value_ty(cap, builder), ..cap.clone() };
            &widened_cap
        } else {
            cap
        };
        let base = builder
            .slots
            .get(&cap.outer_slot)
            .copied()
            .or_else(|| materialize_group_member(cap.outer_slot, builder, ctx))
            .or_else(|| super::splice::materialize(cap.outer_slot, builder, ctx))
            .unwrap_or_else(|| {
            // A packed-array-element VIEW (`val r = arr[i]`) is VIRTUAL — no materialized slot
            // (reads re-emit a const-offset field load), so the slot lookup above MISSES. Capturing
            // it would otherwise allocate an UNINITIALIZED temp → `r` reads as null inside the
            // closure. Materialize the whole element here (the fresh +1 sealed struct the generic
            // `Index` path yields — same as expr.rs's whole-value PATH-1) and own it for scope-exit
            // release; the owning-capture logic below then Retains it into the env.
            if let Some((array, index, elem_ty)) = ctx.packed_elem_slots.get(&cap.outer_slot).cloned() {
                let mat = builder.alloc_temp(elem_ty.clone());
                builder.emit(Instruction::Index {
                    dst: mat,
                    object: array,
                    key: index,
                    obj_ty: Type::Array(Box::new(elem_ty.clone())),
                    key_ty: Type::Int64,
                    result_ty: elem_ty.clone(),
                    nonneg: false,
                    proven_inbounds: false,
                });
                mat
            } else {
                builder.alloc_temp(cap.ty.clone())
            }
        });
        // A capture of a union slot NARROWED to a concrete member (`if r is Tree then
        // for(xs, k => r["kids"])`: `r` stored as the `Tree | Error` box, captured at `Tree`) is
        // read through the ordinary narrowing `LocalGet`, so the env holds the member's
        // representation the closure body reads it at. Storing the box itself made the body
        // read the box header as the sealed struct (a garbage length / segfault, #737). The read
        // is owned and released at scope exit; the owning-capture logic below takes the env's +1.
        let base = match builder.temp_types.get(&base).cloned() {
            Some(stored)
                if !cap.is_mutable
                    && builder.slots.contains_key(&cap.outer_slot)
                    && stored != cap.ty
                    && is_union_ty(&stored)
                    && !is_union_ty(&cap.ty) =>
            {
                let read = TypedExpr::LocalGet { slot: cap.outer_slot, ty: cap.ty.clone(), span: span };
                lower_expr(&read, builder, ctx)
            }
            _ => base,
        };
        // Mutable-cell captures (the var-by-reference cell pointer) stay borrow-only — the cell
        // has its own MakeCell/FreeCell/escaping-cell lifecycle, so the env must NOT own it.
        if cap.is_mutable {
            // The cell is refcounted: a closure that may outlive the creating function (anything
            // but a synchronous combinator callback argument) owns a reference on it, taken by
            // codegen when the closure is built and dropped when the closure is freed. The
            // creator's own reference is released by `FreeCell` at its scope exit, so the cell
            // lives exactly as long as its last user (#290: it used to be leaked outright
            // whenever a closure escaped).
            capture_temps.push(base);
            capture_kinds.push(if ctx.safe_callback_depth == 0 {
                CaptureRelease::Cell(cell_content_kind(&cap.ty).code())
            } else {
                CaptureRelease::None
            });
            continue;
        }
        if !needs_owning(&cap.ty) {
            capture_temps.push(base);
            capture_kinds.push(CaptureRelease::None);
            continue;
        }
        if type_is_streamish_ir(&cap.ty) {
            // MOVE capture (streams brief §9): a Stream is captured by MOVE into the closure. The
            // closure owns one reference and releases it when it is freed; a thread copy of the env
            // (async thunk, worker) takes its OWN reference with a retain at spawn time, so the
            // closure can be spawned again. The affine check (Stage 6) guarantees the source never
            // touches the stream again. The env's reference is the ownership pass's to provide.
            capture_temps.push(base);
            capture_kinds.push(CaptureRelease::Move);
        } else if crate::repr::sum_type_eligible(&cap.ty) {
            // A `*SumNode` (PERFORMANCE.md § Sum nodes) is a raw refcounted node, not a box: retain it and release
            // it with the sumnode release (deep-copied across threads by `clone_sumnode`).
            // `CaptureRelease::Tagged` handed it to `lin_tagged_release` / `lin_transfer_clone`,
            // which read the node header as a `TaggedVal`.
            capture_temps.push(base);
            capture_kinds.push(CaptureRelease::SumNode);
        } else if is_union_ty(&cap.ty) {
            // Env owns its own boxed TaggedVal*.
            let owned = builder.alloc_temp(cap.ty.clone());
            builder.emit(Instruction::Copy { dst: owned, src: base });
            capture_temps.push(owned);
            capture_kinds.push(CaptureRelease::Tagged);
        } else {
            // Concrete rc: take an independent reference; the env holds the same pointer +1.
            capture_temps.push(base);
            capture_kinds.push(match &cap.ty {
                Type::Str | Type::StrLit(_) => CaptureRelease::Str,
                // An `Iterator` is a `LinArray`-backed handle released by `lin_array_release`
                // (codegen `emit_release`); a `Map` is a `LinMap`, the same word `Object` releases.
                // Both were retained above but fell through to `None` (never released: #290).
                Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) => CaptureRelease::Array,
                Type::Map { .. } => CaptureRelease::Object,
                // A SEALED scalar record is a packed struct, not a LinObject — its capture must be
                // released via lin_sealed_release_self (CaptureRelease::Sealed), NOT lin_object_release.
                Type::Object { .. } if is_sealed_scalar_repr(&cap.ty) => CaptureRelease::Sealed,
                Type::Object { .. } => CaptureRelease::Object,
                Type::Function { .. } => CaptureRelease::Closure,
                // PERFORMANCE.md § Nullable sums: a raw nullable `*SumNode`.
                _ if is_nullable_sum(&cap.ty) => CaptureRelease::SumNode,
                // A raw nullable sealed-record pointer (`R | Null`): retained above, released by the
                // null-safe self-sized sealed release (it fell through to `None` and leaked).
                _ if is_nullable_sealed_record(&cap.ty) => CaptureRelease::Sealed,
                // is_rc_type covers exactly the above; any other owning type is union (handled).
                _ => CaptureRelease::None,
            });
        }
    }
    (capture_temps, capture_kinds)
}

/// A closure value for a sibling of the group the function being built belongs to: the sibling
/// shares this function's env layout, so it is built over the captures this function holds.
pub(crate) fn materialize_group_member(slot: usize, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    let group = builder.group.clone()?;
    let member = group.members.iter().find(|m| m.slot == slot)?;
    let (captures, capture_kinds) = build_capture_env(&group.captures, lin_common::Span::dummy(), builder, ctx);
    let dst = builder.alloc_temp(member.closure_ty.clone());
    builder.emit(Instruction::MakeClosure {
        dst,
        func: member.fid,
        captures,
        capture_kinds,
        ret_ty: member.closure_ty.clone(),
        thread_bound: ctx.thread_bound_fns.contains(&member.fid),
    });
    Some(dst)
}

// -------------------------------------------------------------------------
// String interpolation lowering
// -------------------------------------------------------------------------

pub(crate) fn lower_string_interp(
    parts: &[TypedStringPart],
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    if parts.is_empty() {
        return builder.const_temp(Const::Str(String::new()));
    }

    // Collect all parts as string temps. Literal parts produce immortal const temps (not owned);
    // Expr parts go through ToString and produce fresh +1 owned strings.
    let mut part_temps: Vec<Temp> = Vec::with_capacity(parts.len());
    let mut owned_parts: Vec<Temp> = Vec::new(); // owned per-part temps to release after build_n

    for part in parts {
        match part {
            TypedStringPart::Literal(s) => {
                part_temps.push(builder.const_temp(Const::Str(s.clone())));
            }
            TypedStringPart::Expr(expr) => {
                let val = lower_expr(expr, builder, ctx);
                // ToString returns OWNED (+1) for every input type.
                let dst = builder.alloc_temp(Type::Str);
                builder.emit(Instruction::CallIntrinsic {
                    dst,
                    intrinsic: Intrinsic::ToString,
                    args: vec![val],
                    ret_ty: Type::Str,
                });
                part_temps.push(dst);
                owned_parts.push(dst);
            }
        }
    }

    // If there is only one part and it was a plain literal, return it directly (immortal const).
    if part_temps.len() == 1 && owned_parts.is_empty() {
        return part_temps[0];
    }

    // Emit a single StringBuildN call: borrows all parts, returns one fresh +1 string.
    // lin_string_build_n(parts_ptr: *const *const LinString, n: u32) -> *mut LinString
    // codegen will stack-allocate the parts array and pass its pointer + count.
    let dst = builder.alloc_temp(Type::Str);
    builder.emit(Instruction::CallIntrinsic {
        dst,
        intrinsic: Intrinsic::StringBuildN,
        args: part_temps,
        ret_ty: Type::Str,
    });

    // The final result is a fresh +1 string. Register it owned identically to the old path.
    dst
}

// -------------------------------------------------------------------------
// Pattern helpers
// -------------------------------------------------------------------------

pub(crate) fn pattern_type_check(pattern: &TypedPattern) -> (Type, lin_common::Span) {
    match pattern {
        TypedPattern::TypeCheck(ty, span) => (ty.clone(), *span),
        TypedPattern::TypeCheckDeep(ty, _, span) => (ty.clone(), *span),
        TypedPattern::Binding(_, ty, span) => (ty.clone(), *span),
        TypedPattern::Wildcard(span) => (Type::Never, *span),
        TypedPattern::Literal(e) => (e.ty(), e.span()),
        TypedPattern::Object { span, .. } => (Type::Never, *span),
        TypedPattern::Array { span, .. } => (Type::Never, *span),
    }
}

pub(crate) fn pattern_required_fields(pattern: &TypedPattern) -> Vec<String> {
    match pattern {
        TypedPattern::Object { fields, .. } => fields.iter().map(|f| f.key.clone()).collect(),
        _ => vec![],
    }
}

pub(crate) fn stmt_defines_slot(stmt: &TypedStmt, slot: usize) -> bool {
    match stmt {
        TypedStmt::Val { slot: s, .. } => *s == slot,
        TypedStmt::Var { slot: s, .. } => *s == slot,
        TypedStmt::Destructure { obj_slot, fields, .. } => {
            *obj_slot == slot || fields.iter().any(|(_, s, _)| *s == slot)
        }
        _ => false,
    }
}

/// True if the statement REASSIGNS `slot` (a `var x = ...` reassignment, i.e. a `LocalSet`)
/// anywhere within it, including inside nested control flow / sub-expressions. Used by `Block`
/// lowering to decide whether an outer slot's value was mutated inside the block and so must
/// PERSIST after the block — as opposed to a block-local definition, whose binding is restored.
/// Without this, a reassignment of an outer plain-SSA `var` inside a block (e.g. `if c then sts =
/// e`) was reverted to the pre-block temp on block exit, dropping the write (the closure-local-
/// `var`-mutated-in-`if` bug).
pub(crate) fn stmt_reassigns_slot(stmt: &TypedStmt, slot: usize) -> bool {
    match stmt {
        TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } => expr_reassigns_slot(value, slot),
        TypedStmt::Expr(e) => expr_reassigns_slot(e, slot),
        TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => {
            expr_reassigns_slot(value, slot)
        }
        TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => false,
    }
}

pub(crate) fn expr_reassigns_slot(expr: &TypedExpr, slot: usize) -> bool {
    match expr {
        TypedExpr::LocalSet { slot: s, .. } if *s == slot => true,
        // A nested function body has its OWN slot namespace; a reassignment of the SAME outer
        // slot inside it is a captured-`var` mutation handled through the cell, not a plain-SSA
        // rebind of the enclosing block's slot — so do not recurse into nested functions here.
        TypedExpr::Function { .. } => false,
        _ => {
            let mut found = false;
            crate::monomorphize::for_each_child(expr, &mut |c| found = found || expr_reassigns_slot(c, slot));
            found
        }
    }
}

/// The type a non-mutable capture is stored in the closure env at. A local `*SumNode` narrowed to a
/// sub-union (an outer match's `else` arm, `sum_read_narrowed`) is captured at its STORED sum type:
/// the outer slot's temp is the raw node, and the closure body's reads of the capture then narrow
/// (or widen, for a nested match / a full-sum call) exactly as an outer read does (#163). Capturing
/// it at the narrowed type cloned the node as a `TaggedVal` box, or read a `B | C` sub-union with
/// the full sum's tags.
fn capture_value_ty(cap: &Capture, builder: &FuncBuilder) -> Type {
    if let Some(stored) = builder.slots.get(&cap.outer_slot).and_then(|t| builder.temp_types.get(t)) {
        if crate::lower::expr::sum_read_narrowed(stored, &cap.ty) {
            return stored.clone();
        }
    }
    cap.ty.clone()
}

/// True when `cand` (a non-entry block) provably dominates `exit` AND is executed at most once per
/// call: every entry->exit path passes through it (exit is unreachable from the entry once `cand` is
/// removed) and it is not on a cycle. A cell created in such a block (e.g. after a top-level
/// `val x = if … else …`, which opens a merge block) is initialised before the function-exit
/// `FreeCell`, so freeing it there is sound (#273: `drop`'s `var i` cell leaked 4 B/call). A function
/// with a tail-call back-edge is excluded (its body re-runs).
pub(super) fn block_dominates_exit_acyclic(blocks: &[BasicBlock], cand: BlockId, exit: BlockId) -> bool {
    if blocks.iter().any(|b| matches!(b.terminator, Terminator::TailCall { .. })) {
        return false;
    }
    block_dominates_exit_ignoring_tail_calls(blocks, cand, exit)
}

/// `block_dominates_exit_acyclic` without the tail-call exclusion: a `TailCall` has no successor, so
/// the check holds for the blocks of one iteration of a self-tail-calling function.
fn block_dominates_exit_ignoring_tail_calls(blocks: &[BasicBlock], cand: BlockId, exit: BlockId) -> bool {
    use std::collections::{HashMap, HashSet};
    let index: HashMap<BlockId, usize> = blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    let succs = |b: &BasicBlock| -> Vec<BlockId> {
        match &b.terminator {
            Terminator::Jump(t) => vec![*t],
            Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
            Terminator::Switch { cases, default, .. } => {
                let mut v: Vec<BlockId> = cases.iter().map(|(_, b)| *b).collect();
                v.push(*default);
                v
            }
            _ => vec![],
        }
    };
    let (Some(_), Some(_)) = (index.get(&cand), index.get(&exit)) else { return false };
    // Reachability from `start` avoiding `skip`.
    let reach = |start: BlockId, skip: Option<BlockId>| -> HashSet<BlockId> {
        let mut seen = HashSet::new();
        let mut stack = vec![start];
        while let Some(b) = stack.pop() {
            if Some(b) == skip || !seen.insert(b) { continue; }
            if let Some(&i) = index.get(&b) {
                stack.extend(succs(&blocks[i]));
            }
        }
        seen
    };
    let entry = blocks[0].id;
    if cand == entry { return true; }
    if reach(entry, Some(cand)).contains(&exit) { return false; }
    // Not on a cycle: cand is unreachable from its own successors.
    let own = &blocks[index[&cand]];
    for s in succs(own) {
        if reach(s, None).contains(&cand) { return false; }
    }
    true
}

/// The release/transfer kind of the VALUE a captured `var` cell holds (#403): the same decision the
/// owning-capture path above makes for an immutable capture of that type, so the runtime can
/// deep-copy the cell's content (`worker(...)` gives the worker a private cell) and release it.
pub fn cell_content_kind(ty: &Type) -> CaptureRelease {
    if !needs_owning(ty) {
        return CaptureRelease::None;
    }
    if type_is_streamish_ir(ty) {
        return CaptureRelease::Move;
    }
    if crate::repr::sum_type_eligible(ty) {
        return CaptureRelease::SumNode;
    }
    if is_union_ty(ty) {
        return CaptureRelease::Tagged;
    }
    match ty {
        Type::Str | Type::StrLit(_) => CaptureRelease::Str,
        Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) => CaptureRelease::Array,
        Type::Map { .. } => CaptureRelease::Object,
        Type::Object { .. } if is_sealed_scalar_repr(ty) => CaptureRelease::Sealed,
        Type::Object { .. } => CaptureRelease::Object,
        Type::Function { .. } => CaptureRelease::Closure,
        _ if is_nullable_sum(ty) => CaptureRelease::SumNode,
        _ if is_nullable_sealed_record(ty) => CaptureRelease::Sealed,
        _ => CaptureRelease::None,
    }
}

/// Drop the creator's reference to every captured `var` cell of this function that is initialised on
/// every path to the current block, ahead of a self `TailCall`. The jump re-runs the body, so the
/// function-exit `FreeCell` (reached only by a `Return`) never sees these cells. A closure that
/// captured one holds its own reference.
pub(super) fn free_cells_before_tail_call(builder: &mut FuncBuilder) {
    let current = builder.current_block;
    let to_free: Vec<(Temp, Type)> = builder
        .created_cells
        .iter()
        .filter(|(_, _, blk)| *blk == BlockId(0) || block_dominates_exit_ignoring_tail_calls(&builder.blocks, *blk, current))
        .map(|(c, ty, _)| (*c, ty.clone()))
        .collect();
    for (cell, ty) in to_free {
        builder.emit(Instruction::FreeCell { cell, ty, stack: false });
    }
}

/// Open the exit of a function (or inlined lambda body) whose result type is `ty`.
pub(crate) fn begin_ret_exit(builder: &mut FuncBuilder, ty: Type) {
    builder.ret_exits.push(RetExit { ty, block: None, incomings: Vec::new(), cells_at: Vec::new() });
}

/// Lower `return value`: coerce the value to the result type, leave for the exit block, and continue
/// in a dead block (nothing after a `return` runs).
pub(crate) fn lower_return(value: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let exit_ty = builder.ret_exits.last().expect("`return` lowered outside a function").ty.clone();
    let retagged = if exit_ty.is_any_val() || matches!(&exit_ty, Type::Array(i) if i.is_any_val()) {
        super::coerce::retag_for_slot(value, &exit_ty)
    } else {
        None
    };
    let value = retagged.as_ref().unwrap_or(value);
    let (raw, value_ty) = super::coerce::lower_member(value, Some(&exit_ty), builder, ctx);
    if builder.is_current_block_terminated() {
        return raw;
    }
    let value_ty = builder.temp_types.get(&raw).cloned().unwrap_or(value_ty);
    let v = super::coerce::coerce_if_branch(raw, &value_ty, &exit_ty, builder);
    let pred = builder.current_block;
    let exit_block = match builder.ret_exits.last().and_then(|e| e.block) {
        Some(b) => b,
        None => {
            let b = builder.alloc_block("ret_exit");
            builder.ret_exits.last_mut().expect("exit").block = Some(b);
            b
        }
    };
    let cells: Vec<(Temp, Type, BlockId)> =
        builder.created_cells.iter().filter(|(_, _, blk)| *blk != BlockId(0)).cloned().collect();
    let exit = builder.ret_exits.last_mut().expect("exit");
    exit.incomings.push((v, pred));
    exit.cells_at.push(cells);
    builder.terminate(Terminator::Jump(exit_block));
    let post = builder.alloc_block("ret_post");
    builder.diverged_blocks.insert(post);
    builder.switch_to(post);
    builder.alloc_temp(Type::Null)
}

/// Close the exit opened by `begin_ret_exit`. `raw` is the value of the body's final expression
/// (type `raw_ty`). With no `return` lowered the value is passed through unchanged; otherwise it
/// joins the returned values at the exit block and the result is their phi, typed as the result type.
pub(crate) fn finish_ret_exit(builder: &mut FuncBuilder, raw: Temp, raw_ty: Type) -> (Temp, Type) {
    let exit = builder.ret_exits.pop().expect("unbalanced return exit");
    let Some(block) = exit.block else { return (raw, raw_ty) };
    let mut incomings = exit.incomings;
    let mut cells_at = exit.cells_at;
    if !builder.is_current_block_terminated() && matches!(raw_ty, Type::Never) {
        builder.terminate(Terminator::Unreachable);
    } else if !builder.is_current_block_terminated() {
        let v = super::coerce::coerce_if_branch(raw, &raw_ty, &exit.ty, builder);
        incomings.push((v, builder.current_block));
        cells_at.push(builder.created_cells.iter().filter(|(_, _, blk)| *blk != BlockId(0)).cloned().collect());
        builder.terminate(Terminator::Jump(block));
    }
    free_cells_on_paths_to_exit(builder, &incomings, &cells_at, block);
    builder.switch_to(block);
    let dst = builder.alloc_temp(exit.ty.clone());
    builder.emit(Instruction::Phi { dst, ty: exit.ty.clone(), incomings });
    (dst, exit.ty)
}

/// A captured-`var` cell made outside the entry block is freed where the code that made it ends,
/// which a path leaving through `return` skips. Free such a cell at the end of each path into `exit`
/// that it dominates, unless the function-exit pass will free it (it is still tracked and its block
/// dominates `exit`).
fn free_cells_on_paths_to_exit(
    builder: &mut FuncBuilder,
    incomings: &[(Temp, BlockId)],
    cells_at: &[Vec<(Temp, Type, BlockId)>],
    exit: BlockId,
) {
    if cells_at.iter().all(|c| c.is_empty()) {
        return;
    }
    for ((_, pred), cells) in incomings.iter().zip(cells_at) {
        for (cell, ty, made_in) in cells {
            if !block_dominates_exit_ignoring_tail_calls(&builder.blocks, *made_in, *pred) {
                continue;
            }
            let tracked = builder.created_cells.iter().any(|(c, _, _)| c == cell);
            if tracked && block_dominates_exit_ignoring_tail_calls(&builder.blocks, *made_in, exit) {
                continue;
            }
            if let Some(b) = builder.blocks.iter_mut().find(|b| b.id == *pred) {
                b.instructions.push(Instruction::FreeCell { cell: *cell, ty: ty.clone(), stack: false });
                b.instr_spans.push(None);
            }
        }
    }
}
