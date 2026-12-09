use super::*;

/// Collect `var` slots that are mutably captured by any (possibly nested) closure within
/// a statement. Such slots are stored as heap cells shared by reference.
/// Collect `var` slots of an OWNING (rc/union) type that are reassigned INSIDE an `if`/`match`
/// branch. Such a var cannot be a plain SSA temp (release-old-on-overwrite and per-branch join
/// ownership are unrepresentable — the superseded initial value leaks on the taken branch and the
/// slot can dangle), so it is routed through a heap cell (which handles release-old + coherent
/// post-join reads). We record the declared type of every `var` we descend past so that when a
/// reassignment to it is seen inside a branch we can tell whether it needs owning. Nested function
/// bodies are NOT descended into here: their `var`s have their own slot namespace and their own
/// pre-scan; a capture of an OUTER var becomes a cell via the capture analysis instead.
pub(crate) fn collect_branch_reassigned_var_slots_stmt(
    stmt: &TypedStmt,
    in_branch: bool,
    owning_vars: &mut HashMap<usize, Type>,
    out: &mut std::collections::HashSet<usize>,
) {
    match stmt {
        TypedStmt::Var { slot, ty, value, .. } => {
            if needs_owning(ty) {
                owning_vars.insert(*slot, ty.clone());
            }
            collect_branch_reassigned_var_slots_expr(value, in_branch, owning_vars, out);
        }
        TypedStmt::Val { value, .. } => {
            collect_branch_reassigned_var_slots_expr(value, in_branch, owning_vars, out);
        }
        TypedStmt::Expr(e) => collect_branch_reassigned_var_slots_expr(e, in_branch, owning_vars, out),
        TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => {
            collect_branch_reassigned_var_slots_expr(value, in_branch, owning_vars, out);
        }
        TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
    }
}

pub(crate) fn collect_branch_reassigned_var_slots_expr(
    expr: &TypedExpr,
    in_branch: bool,
    owning_vars: &mut HashMap<usize, Type>,
    out: &mut std::collections::HashSet<usize>,
) {
    let recur =
        |e: &TypedExpr, b: bool, ov: &mut HashMap<usize, Type>, o: &mut std::collections::HashSet<usize>| {
            collect_branch_reassigned_var_slots_expr(e, b, ov, o)
        };
    match expr {
        TypedExpr::LocalSet { slot, value, .. } => {
            if in_branch && owning_vars.contains_key(slot) {
                out.insert(*slot);
            }
            recur(value, in_branch, owning_vars, out);
        }
        // A nested function body owns its own slot namespace; descend with a FRESH owning-var map
        // and reset the branch flag — its declarations and reassignments are scoped to it.
        TypedExpr::Function { body, .. } => {
            let mut inner_owning: HashMap<usize, Type> = HashMap::new();
            collect_branch_reassigned_var_slots_expr(body, false, &mut inner_owning, out);
        }
        TypedExpr::Block { stmts, expr, .. } => {
            for s in stmts {
                collect_branch_reassigned_var_slots_stmt(s, in_branch, owning_vars, out);
            }
            recur(expr, in_branch, owning_vars, out);
        }
        // Reassignments inside ANY branch arm need a cell. The condition/scrutinee runs
        // unconditionally, but descending it with `in_branch` unchanged is harmless (a reassign in
        // a condition is itself only sound as a cell anyway).
        TypedExpr::If { cond, then_br, else_br, .. } => {
            recur(cond, in_branch, owning_vars, out);
            recur(then_br, true, owning_vars, out);
            recur(else_br, true, owning_vars, out);
        }
        TypedExpr::Match { scrutinee, arms, .. } => {
            recur(scrutinee, in_branch, owning_vars, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    recur(g, true, owning_vars, out);
                }
                recur(&arm.body, true, owning_vars, out);
            }
        }
        TypedExpr::Call { func, args, .. } => {
            recur(func, in_branch, owning_vars, out);
            for a in args {
                recur(a, in_branch, owning_vars, out);
            }
        }
        TypedExpr::BinaryOp { left, right, .. } => {
            recur(left, in_branch, owning_vars, out);
            recur(right, in_branch, owning_vars, out);
        }
        TypedExpr::UnaryOp { operand, .. } => recur(operand, in_branch, owning_vars, out),
        TypedExpr::Coerce { expr, .. } => recur(expr, in_branch, owning_vars, out),
        TypedExpr::MakeArray { elements, .. } => {
            for e in elements {
                recur(e, in_branch, owning_vars, out);
            }
        }
        TypedExpr::MakeObject { fields, spreads, computed_fields, .. } => {
            for (_, v) in fields {
                recur(v, in_branch, owning_vars, out);
            }
            for s in spreads {
                recur(s, in_branch, owning_vars, out);
            }
            for (k, v) in computed_fields {
                recur(k, in_branch, owning_vars, out);
                recur(v, in_branch, owning_vars, out);
            }
        }
        TypedExpr::Index { object, key, .. } => {
            recur(object, in_branch, owning_vars, out);
            recur(key, in_branch, owning_vars, out);
        }
        TypedExpr::IndexSet { object, key, value, .. } => {
            recur(object, in_branch, owning_vars, out);
            recur(key, in_branch, owning_vars, out);
            recur(value, in_branch, owning_vars, out);
        }
        TypedExpr::FieldGet { object, .. } => recur(object, in_branch, owning_vars, out),
        TypedExpr::Is { expr, .. } | TypedExpr::Has { expr, .. } => recur(expr, in_branch, owning_vars, out),
        TypedExpr::StringInterp { parts, .. } => {
            for p in parts {
                if let TypedStringPart::Expr(e) = p {
                    recur(e, in_branch, owning_vars, out);
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn collect_mutable_capture_slots_stmt(stmt: &TypedStmt, out: &mut std::collections::HashSet<usize>) {
    match stmt {
        TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } => {
            collect_mutable_capture_slots_expr(value, out);
        }
        TypedStmt::Expr(e) => collect_mutable_capture_slots_expr(e, out),
        TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => {
            collect_mutable_capture_slots_expr(value, out);
        }
        TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
    }
}

pub(crate) fn collect_mutable_capture_slots_expr(expr: &TypedExpr, out: &mut std::collections::HashSet<usize>) {
    match expr {
        TypedExpr::Function { captures, body, .. } => {
            for cap in captures {
                if cap.is_mutable {
                    out.insert(cap.outer_slot);
                }
            }
            collect_mutable_capture_slots_expr(body, out);
        }
        TypedExpr::Block { stmts, expr, .. } => {
            for s in stmts { collect_mutable_capture_slots_stmt(s, out); }
            collect_mutable_capture_slots_expr(expr, out);
        }
        TypedExpr::If { cond, then_br, else_br, .. } => {
            collect_mutable_capture_slots_expr(cond, out);
            collect_mutable_capture_slots_expr(then_br, out);
            collect_mutable_capture_slots_expr(else_br, out);
        }
        TypedExpr::Match { scrutinee, arms, .. } => {
            collect_mutable_capture_slots_expr(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard { collect_mutable_capture_slots_expr(g, out); }
                collect_mutable_capture_slots_expr(&arm.body, out);
            }
        }
        TypedExpr::Call { func, args, .. } => {
            collect_mutable_capture_slots_expr(func, out);
            for a in args { collect_mutable_capture_slots_expr(a, out); }
        }
        TypedExpr::BinaryOp { left, right, .. } => {
            collect_mutable_capture_slots_expr(left, out);
            collect_mutable_capture_slots_expr(right, out);
        }
        TypedExpr::UnaryOp { operand, .. } => {
            collect_mutable_capture_slots_expr(operand, out);
        }
        TypedExpr::Coerce { expr, .. } | TypedExpr::LocalSet { value: expr, .. } => {
            collect_mutable_capture_slots_expr(expr, out);
        }
        TypedExpr::MakeArray { elements, .. } => {
            for e in elements { collect_mutable_capture_slots_expr(e, out); }
        }
        TypedExpr::MakeObject { fields, spreads, computed_fields, .. } => {
            for (_, v) in fields { collect_mutable_capture_slots_expr(v, out); }
            for s in spreads { collect_mutable_capture_slots_expr(s, out); }
            for (k, v) in computed_fields {
                collect_mutable_capture_slots_expr(k, out);
                collect_mutable_capture_slots_expr(v, out);
            }
        }
        TypedExpr::Index { object, key, .. } => {
            collect_mutable_capture_slots_expr(object, out);
            collect_mutable_capture_slots_expr(key, out);
        }
        TypedExpr::IndexSet { object, key, value, .. } => {
            collect_mutable_capture_slots_expr(object, out);
            collect_mutable_capture_slots_expr(key, out);
            collect_mutable_capture_slots_expr(value, out);
        }
        TypedExpr::FieldGet { object, .. } => collect_mutable_capture_slots_expr(object, out),
        TypedExpr::Is { expr, .. } | TypedExpr::Has { expr, .. } => {
            collect_mutable_capture_slots_expr(expr, out);
        }
        TypedExpr::StringInterp { parts, .. } => {
            for p in parts {
                if let TypedStringPart::Expr(e) = p { collect_mutable_capture_slots_expr(e, out); }
            }
        }
        _ => {}
    }
}

/// Mangle an import path into the LLVM symbol prefix codegen uses for that module's
/// exports. Must match `register_import`'s `path.replace("/", "_").replace("-", "_")`.
pub fn mangle_module_key(path: &str) -> String {
    lin_common::mangle_module_key(path)
}

/// A type stored at runtime as a TaggedVal* pointer (Json/union/dynamic).
/// Mirrors codegen's `Codegen::is_union_type`. `Shared<T>` is a boxed `TaggedVal*(TAG_SHARED)`,
/// so it belongs here: it follows the OWNING model and its RC dispatches through the tag-aware
/// `lin_tagged_retain`/`lin_tagged_release`, whose TAG_SHARED arm does the atomic box rc.
/// `Stream<T>` is likewise a boxed `TaggedVal*(TAG_STREAM)` whose RC dispatches through the
/// tag-aware path (the TAG_STREAM arm decrements the stream box's refcount, closing the fd at
/// zero) — so it is owning too. `Promise<T>` is a boxed `TaggedVal*(TAG_PROMISE)` on the same
/// tag-aware RC path, so it belongs here too. `Opaque(_)` handles (e.g. TarEntry) are boxed
/// `TaggedVal*(TAG_*)` on the same tag-aware RC path — must be listed here so that closure
/// captures CloneBox them (rather than CaptureRelease::None, which would UAF after the
/// creating scope exits).
///
/// Stage 3 NullableRecord: `T | Null` where T is a sealed record is EXCLUDED from `is_union_ty`.
/// Such a union is represented as a raw nullable sealed-struct pointer (NOT a `TaggedVal*` box),
/// so it must not flow through any of the `TaggedVal` boxing/cloning/releasing paths. The repr
/// pass seeds it as `Packed(NullableRecord)` and codegen dispatches on that repr separately.
pub(crate) fn is_union_ty(ty: &Type) -> bool {
    lin_check::classify::classify(ty).is_boxed_union()
}

/// True iff `ty` is a `T | Null` union where `T` is a sealed record — the Stage-3 NullableRecord
/// repr. Such a value is physically a raw nullable `*sealed_T` pointer (not a `TaggedVal*`).
/// Delegates to `repr::nullable_sealed_record` as the single gate definition.
pub(crate) fn is_nullable_sealed_record(ty: &Type) -> bool {
    crate::repr::nullable_sealed_record(ty).is_some()
}

/// True iff `ty` is `S | Null` where `S` is an eligible sum type — the ADR-099 NullableSumNode
/// repr: physically a raw nullable `*SumNode` (NOT a `TaggedVal*`), so it is excluded from
/// `is_union_ty` exactly like a NullableRecord. Ownership is the concrete-rc model (Retain).
pub(crate) fn is_nullable_sum(ty: &Type) -> bool {
    crate::repr::nullable_sum(ty).is_some()
}

/// True if `ty` IS a `Stream` or a `Union` containing one. A streamish capture crosses a thread
/// boundary by MOVE (CAP_MOVE), not copy. Mirrors `lin_check::checker::expr::type_is_streamish`.
pub(crate) fn type_is_streamish_ir(ty: &Type) -> bool {
    match ty {
        Type::Stream(_) => true,
        Type::Union(variants) => variants.iter().any(type_is_streamish_ir),
        _ => false,
    }
}

/// A concrete heap-allocated value type whose box wraps a refcounted heap pointer
/// (Str/Array/FixedArray/Object/Iterator). Boxing one of these into a Json/union param
/// (via Coerce → `lin_box_str`/`lin_box_array`/`lin_box_object`) allocates a FRESH 16-byte
/// `TaggedVal*` shell whose inner is the (separately owned) heap pointer. Scalars
/// (int/bool/float/null) are excluded: their boxes may be cached/immutable.
pub(crate) fn is_heap_ty(ty: &Type) -> bool {
    lin_check::classify::classify(ty).is_shell_boxed_heap()
}

/// Whether `lower_coerce_arg` PROJECTS a fresh UNSEALED object arg into a packed NullableRecord
/// struct (the `go(n-1, {"x": n})` self-tail-call accumulator case). Fires ONLY for the UNRESOLVED
/// Named param form (`Union([Named("T"), Null])`), where codegen's `nr_proj` cannot resolve the
/// sealed fields and would otherwise box the object as TAG_MAP into a NullableRecord slot — the
/// ADR-082 follow-up UAF. The result is a fully-owned packed struct (`register_owned`), NOT a
/// borrowed-inner box shell, so `arg_box_is_caller_owned_shell` must EXCLUDE it (kept in lockstep
/// with the projection guard in `lower_coerce_arg`).
pub(crate) fn arg_projects_unsealed_into_nullable_record(arg_ty: &Type, param_ty: &Type) -> bool {
    if !is_nullable_record_param(param_ty) || crate::repr::nullable_sealed_record(param_ty).is_some() {
        return false;
    }
    match arg_ty {
        Type::Object { fields, sealed: false, .. } => {
            !fields.is_empty() && fields.values().all(|f| f.is_sealed_field())
        }
        _ => false,
    }
}

/// Whether passing an argument of `arg_ty` to a parameter of `param_ty` causes
/// `lower_coerce_arg` to box a CONCRETE HEAP value into a fresh, caller-owned `TaggedVal*`
/// shell. The shell's inner heap pointer is owned separately (released by the arg's own
/// scope-exit release), so after the call the caller must free ONLY the shell.
/// True iff: param is union, arg is concrete heap. Excludes already-union args (the box
/// belongs to someone else) and scalar args (cached boxes).
pub(crate) fn arg_box_is_caller_owned_shell(arg_ty: &Type, param_ty: Option<&Type>) -> bool {
    match param_ty {
        // A SEALED SCALAR RECORD boxed into a Json param MATERIALIZES a FRESH inner heap value
        // (`box_object(LinObject)`) whose inner is NOT borrowed, so freeing only the shell would leak
        // the fresh inner object + its field references. It is FULLY released via the owning model
        // instead (see the call-arg loop's `full_release_boxes`), so it is NOT a shell-only box.
        // NOTE: a SEALED-RECORD ARRAY with keep-packed boxing (`lin_box_array`) IS a shell-only box —
        // the inner is owned by the caller's own rc scope, not by the fresh box. Include it here.
        Some(p) => is_union_ty(p) && !is_union_ty(arg_ty) && is_heap_ty(arg_ty)
            && !is_sealed_scalar_repr(arg_ty)
            // An Object arg flowing into a Named param passes through as-is (no box shell is
            // created by lower_coerce_arg — the callee compiled the Named param as its resolved
            // type, a raw LinMap*, so we pass the raw pointer directly). Claiming it IS a shell
            // here would cause lin_tagged_free_box on a raw LinMap* after the call → heap corruption.
            && !(matches!(arg_ty, Type::Object { .. }) && matches!(p, Type::Named(_)))
            // A sum-projected arg is fully owned + released by the owning model (a fresh `*SumNode`),
            // NOT a borrowed-inner box shell — freeing its "shell" would mismatched-size dealloc the
            // SumNode and the owning release would then double-free it.
            && !sum_arg_projected(arg_ty, p)
            // A fresh unsealed object PROJECTED into a NullableRecord param is a fully-owned packed
            // struct (the owning model releases it), NOT a borrowed-inner box shell — retaining it as
            // a shell on a tail call would leak one struct per iteration (ADR-082 follow-up).
            && !arg_projects_unsealed_into_nullable_record(arg_ty, p),
        None => false,
    }
}

/// Whether passing a SCALAR (Int/Float/Bool/Null) argument to a `Json`/union parameter boxes it
/// into a fresh, caller-owned `TaggedVal*` shell (`lin_box_int32`/`box_float64`/…) that the callee
/// borrows and never releases. A NON-cached scalar box (a large int / any float) is a fresh heap
/// shell with NO heap inner payload, so reclaiming the SHELL after the call balances it. Freeing is
/// done via `FreeBoxShellIfDistinct` → `lin_tagged_free_box_if_distinct`, which is CACHED-BOX SAFE
/// (small-int/bool boxes are immortal statics and never freed) and result-alias safe (a callee that
/// returns its Json param hands the same box back as the result — skipped when shell == result).
/// Without this, `f(1_000_000)` / `f(3.14)` into a Json param leaked the 16-byte box shell per call.
///
/// A `T | Null` NullableRecord is EXCLUDED: `is_union_ty` reports it `false` (it is a raw-pointer
/// repr, not a `TaggedVal` union), so it would otherwise slip through this "not-union, not-heap →
/// scalar-like" gate. But it is NOT a cached scalar — when the value is PHYSICALLY boxed (e.g. a
/// `Record | Null` bound to a union field-index result, `r["value"]`), the box→Json coerce is an
/// IDENTITY that shares the box, so `FreeBoxShellIfDistinct` would free the still-live source value
/// (`toString(v)` then reusing `v` → use-after-free). Leaving it out costs at most a 16-byte shell
/// per call in the rarer genuine-raw-pointer case; correctness on the boxed case is mandatory.
pub(crate) fn arg_box_is_caller_owned_scalar_shell(arg_ty: &Type, param_ty: Option<&Type>) -> bool {
    match param_ty {
        Some(p) => is_union_ty(p) && !is_union_ty(arg_ty) && !is_heap_ty(arg_ty)
            && !is_sealed_scalar_repr(arg_ty)
            && !is_nullable_sealed_record(arg_ty)
            && !is_nullable_sum(arg_ty)
            && !sum_arg_projected(arg_ty, p),
        None => false,
    }
}

/// Whether an argument expression produces a freshly-allocated value (a function/closure
/// literal, a literal allocation, or a call result) whose +1 reference can be transferred
/// to a consuming callee or container. Mirrors AST `expr_is_owned_alloc` exactly.
pub(crate) fn expr_is_fresh_alloc(expr: &TypedExpr) -> bool {
    match expr {
        TypedExpr::Call { .. }
        | TypedExpr::MakeArray { .. }
        | TypedExpr::MakeObject { .. }
        | TypedExpr::StringLit { .. }
        | TypedExpr::StringInterp { .. }
        | TypedExpr::Function { .. } => true,
        // If/Match are owned iff every branch/arm is owned (exactly one runs per execution).
        TypedExpr::If { then_br, else_br, .. } => {
            expr_is_fresh_alloc(then_br) && expr_is_fresh_alloc(else_br)
        }
        TypedExpr::Match { arms, .. } => {
            !arms.is_empty() && arms.iter().all(|a| expr_is_fresh_alloc(&a.body))
        }
        TypedExpr::Block { expr, .. } => expr_is_fresh_alloc(expr),
        TypedExpr::Coerce { expr, .. } => expr_is_fresh_alloc(expr),
        _ => false,
    }
}

/// After a (non-tail) call, free the 16-byte `TaggedVal*` SHELL of each argument box that
/// WE freshly allocated by coercing a concrete heap value into a Json/union parameter (see
/// `arg_box_is_caller_owned_shell`). Json/union params are BORROWED: the callee never
/// releases them (every parameter of a Lin function is a borrow, function-typed ones included —
/// the universal convention, incl. stdlib for/map/filter/reduce), so the caller owns and must
/// reclaim the shell.
///
/// Frees only the shell, never the inner heap payload (that pointer is owned separately and
/// released by the arg's own scope-exit release — freeing it here would double-free).
///
/// Uses `FreeBoxShellIfDistinct` against the call result `dst`: a callee that simply returns
/// its Json param (e.g. an identity/pass-through) hands the very same box back as the result,
/// which the caller now owns (`register_owned(dst)`) and will release later — freeing that
/// shell here would corrupt the returned value, so we skip it when the shell == result.
pub(crate) fn free_arg_box_shells(shell_boxes: &[Temp], dst: Temp, builder: &mut FuncBuilder) {
    for &shell in shell_boxes {
        builder.emit(Instruction::FreeBoxShellIfDistinct { val: shell, other: dst });
    }
}

/// Coerce a call argument to the callee's declared parameter type: box a concrete value
/// for a Json/union param, OR widen/narrow a numeric mismatch (e.g. an Int32 literal `0`
/// passed to an Int64 param) so the call signature matches.
pub(crate) fn lower_coerce_arg(arg: Temp, arg_ty: &Type, param_ty: Option<&Type>, builder: &mut FuncBuilder) -> Temp {
    let Some(param_ty) = param_ty else { return arg; };
    // A value narrowed to a sum type by control flow (`match v is Null => … else => f(v)` over a
    // `Sum | Null` read) keeps the BOXED temp it was read as; only its static type is the sum. Pass
    // the temp's physical type so the sum param projects it instead of reading the box as a node.
    let physical_ty = builder.temp_types.get(&arg).cloned();
    // (ADR-099: likewise for a `S | Null` param / arg.)
    let sumish = |t: &Type| crate::repr::sum_type_eligible(t) || is_nullable_sum(t);
    let arg_ty = match &physical_ty {
        Some(t) if sumish(param_ty)
            && sumish(arg_ty)
            && !sumish(t)
            && is_union_ty(t) => t,
        _ => arg_ty,
    };
    // A sealed scalar-record arg flowing into a `Named` param (a recursive/self-referential type
    // reference that resolution left unexpanded) is passed THROUGH unchanged: the callee reads
    // the SAME unresolved `Named` param consistently as the sealed struct (its body's FieldGet
    // obj_ty is the expanded sealed Object), so the struct pointer flows as an opaque ptr without
    // a representation change. Without this, the `Named`-is-union-ish check below would box the
    // sealed struct (materialize → box_object) at e.g. a recursive self-call, storing a boxed
    // object back into a slot the body reads as a struct → garbage (caught by b_access). For
    // Stage 1, the only sealed-producing types are non-recursive named records whose `Named`
    // resolves to that sealed Object, so this pass-through is the correct representation.
    if is_sealed_scalar_repr(arg_ty) && matches!(param_ty, Type::Named(_)) {
        return arg;
    }
    // An UNSEALED object value (e.g. a record LITERAL, which `lower_expr` builds as a boxed
    // LinObject) flowing into a `Named` param that the callee reads as a SEALED struct. This is
    // the self-recursive-call case: the outer binding's function type resolves the param to the
    // sealed `Object`, but inside the body the recursive reference still carries the unexpanded
    // `Named` alias, so `func.ty()` hands us `Named(_)` here. The union arm below would box the
    // literal as Json — which the callee (reading constant struct offsets) then misreads as a
    // struct → heap corruption / segfault. Since the literal's fields are all sealed-eligible and
    // structural compatibility guarantees it has the named type's shape, PROJECT it into the
    // sealed struct layout (a fresh +1 owned struct) so the representation matches the callee.
    if matches!(param_ty, Type::Named(_)) {
        if let Type::Object { fields, sealed, .. } = arg_ty {
            if !*sealed && !fields.is_empty() && fields.values().all(is_sealed_field_ty) {
                // Unsealed object whose fields are all sealed-eligible: project it into the
                // named type's packed sealed struct layout so the callee's constant field-slot
                // reads don't misread a boxed LinObject.
                let sealed_ty = Type::sealed_object(fields.clone());
                let dst = builder.alloc_temp(sealed_ty.clone());
                builder.emit(Instruction::Coerce {
                    dst,
                    src: arg,
                    from_ty: arg_ty.clone(),
                    to_ty: sealed_ty.clone(),
                });
                builder.register_owned(dst, sealed_ty);
                return dst;
            }
            // Any Object (sealed or unsealed) flowing into a `Named` param where the callee
            // compiled the param as its resolved type — a LinMap* (boxed LinObject). Passing a
            // raw LinMap* here is correct. Without this guard the `is_union_ty(Named)` check
            // below would box it into a 16-byte TaggedVal* shell, which lin_map_get then reads
            // as a LinMap* — reading (*taggedval).len/slots instead of the real LinMap fields,
            // a heap-buffer-overflow. This fires when:
            //   1. An unsealed object with non-packable fields (e.g. Function-typed fields).
            //   2. A sealed object that is not a packed struct (has Function/non-packable fields
            //      at the top level, like GroupStationDepartAfterQuery.resultsFactory.getResults).
            // Both cases: the callee reads it as LinMap* via lin_map_get — no boxing needed.
            return arg;
        }
    }
    // SEALED-RECORD ARRAY BOUNDARY (Problem A / Stage 3b): a sealed-record array (packed/contiguous
    // representation, elem_tag 0xFE) flowing into a param that is NOT itself that same sealed-array
    // representation — a generic TypeVar/Json array (the type-erased combinator fallback's param),
    // an unsealed `Object[]`, or any boxed array — must be MATERIALIZED to the boxed tagged `Object[]`
    // view (`sealed_array_to_tagged`), else the callee reads the packed buffer through the boxed
    // `lin_array_get_tagged`/`lin_object_get` machinery → misaligned deref / corruption. The reverse
    // (boxed → sealed array) is the param's own sealed-scalar-array case, handled by `type_repr_differs`
    // below / the result Coerce. The materialized tagged array is a fresh +1 the arg scope releases.
    // Fire ONLY when the param element is a genuinely BOXED representation (a generic TypeVar/Json
    // wildcard, a union, or an unsealed `Object` — i.e. the type-erased boxed-fallback combinator's
    // `T[]` param). A param array whose element is a `Named` (an unexpanded self-referential alias,
    // the SELF-RECURSIVE-call case — e.g. `sumX(arr: Point[], …)` calling itself) reads the SAME
    // packed sealed struct consistently, so it must be passed THROUGH unchanged: materializing it
    // would store a boxed Object[] back into a slot the loop body reads as a packed array (observed:
    // recursive `arr[i].x` sum returned garbage after the first iteration). Mirrors the `Named`
    // pass-through guards above.
    if is_sealed_scalar_array(arg_ty)
        && !is_sealed_scalar_array(param_ty)
        && param_elem_needs_materialize(param_ty)
    {
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        // The materialized tagged `Object[]` is a FRESH fully-owned +1 the callee BORROWS (a TypeVar/
        // Json-array param is not released by the owning model). It is released right after the call by
        // the `sealed_array_arg_materialized` branch in the call-site arg loop (matching the existing
        // sealed-array→Json-param `full_release_boxes` path) — NOT registered owned here. The source
        // sealed array keeps its own ownership.
        return dst;
    }
    // ADR-099 NullableSumNode PARAM (`S | Null`): a `*SumNode` (any eligible sum / its `Named`
    // alias), `null`, or another `S | Null` is the SAME raw nullable pointer — pass it through. Any
    // other source (a boxed union / Json / a variant record) is PROJECTED into a fresh +1 node (or
    // null), owned by the call scope.
    if is_nullable_sum(param_ty) {
        if !type_repr_differs(arg_ty, param_ty) {
            return arg;
        }
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        builder.register_owned(dst, param_ty.clone());
        return dst;
    }
    // ADR-099 NullableSumNode ARG into a non-nullable-sum param. Into a sum param (a narrowed
    // non-null value) or its `Named` alias it is the same pointer. Into a boxed param (Json / union /
    // generic) it is boxed: a fresh +1 materialized map box (or the null box), independent of the
    // source, owned by the call scope.
    if is_nullable_sum(arg_ty) {
        if !type_repr_differs(arg_ty, param_ty) {
            return arg;
        }
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        builder.register_owned(dst, param_ty.clone());
        return dst;
    }
    // UNBOXED SUM TYPE (unboxed-sumtype Stage 3): a BOXED/Json arg flowing into a sum-typed PARAM
    // (physically a `*SumNode` under the ABI) must be PROJECTED into a fresh `*SumNode` — codegen's
    // call-arg coercion (`compile_ir_coerce_with_repr` / `box_value` reverse) lowers a boxed→sum edge
    // via `sumnode_project_from_boxed`, which allocates a fresh +1 node. Emit an explicit `Coerce`
    // here and REGISTER IT OWNED so the call-site scope releases that +1 after the call — else it
    // leaks one SumNode subtree per call (ASan: a 48-byte/iteration leak that scales with the loop).
    // Fires when the param IS a Stage-eligible sum type but the arg is NOT already physically a sum
    // value (a boxed `sum|Null`, a partially-expanded recursive union from a container field read, or
    // a Json source). When the arg IS already the eligible sum union, it is a verbatim SumNode
    // pointer pass-through (no coercion) handled by the fall-through `arg` return below.
    if crate::repr::sum_type_eligible(param_ty)
        && !crate::repr::sum_type_eligible(arg_ty)
        && !matches!(arg_ty, Type::Named(_))
    {
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        builder.register_owned(dst, param_ty.clone());
        return dst;
    }
    // #163: a BOXED sub-union of a recursive sum (`Named(n)` children) passed to a parameter that
    // still names the sum alias `n`. The callee reads a `*SumNode` of `n`'s layout, but which `n`
    // (two modules may each define one) is not decidable here. Top-level callees resolve their
    // declared param type before this point (`global_fn_params`); anything that still reaches here
    // is a compile error rather than a box passed where a node is read.
    if let Type::Named(n) = param_ty {
        if matches!(arg_ty, Type::Union(_))
            && !crate::repr::sum_type_eligible(arg_ty)
            && !is_nullable_sum(arg_ty)
            && Type::sum_recursive_self_name(arg_ty).as_deref() == Some(n.as_str())
            && Type::sum_alias_has_variants_of(n, arg_ty)
        {
            crate::lower::push_lowering_error(lin_common::Diagnostic::error(
                builder.current_span.unwrap_or_else(lin_common::Span::dummy),
                format!(
                    "cannot pass a narrowed sub-union of `{n}` to a parameter typed `{n}` through this call; pass it to a top-level function, or match on it first"
                ),
            ));
        }
    }
    // Stage 3 NullableRecord: `T → T|Null` where the param is NullableRecord-eligible. The
    // raw sealed struct ptr IS the NullableRecord repr — pass through with no coerce/boxing.
    // Similarly `Null → T|Null` and `T|Null → T|Null` (same type) pass through naturally.
    // Also handles `Union([Named("T"), Null])` — a self-recursive Named alias in the union;
    // the Named is the sealed record type and passes through identically.
    if is_nullable_record_param(param_ty) {
        // Check that the arg type is a NullableRecord-eligible sealed record (all fields sealable),
        // NOT just any sealed:true record. Trip{Service{Json}} is sealed:true but NOT NullableRecord.
        let arg_is_nullable_record_eligible = crate::repr::sealed_fields(arg_ty).is_some();
        let arg_is_null = matches!(arg_ty, Type::Null);
        let arg_is_nullable = crate::repr::nullable_sealed_record(arg_ty).is_some()
            || is_nullable_record_param(arg_ty);
        // Different RESOLVED layouts (`{v,s} | Null` arg into a `{s} | Null` param, or the same fields in another
        // order, #495): the raw pointer cannot be reinterpreted (field offsets differ) — re-project via a Coerce
        // (fresh +1, registered owned so the call scope reclaims it). `same_layout`, not `!=`: a field map's
        // equality ignores order.
        if let (Some(af), Some(pf)) = (
            crate::repr::nullable_sealed_record(arg_ty),
            crate::repr::nullable_sealed_record(param_ty),
        ) {
            if !Type::same_layout(af, pf) {
                let dst = builder.alloc_temp(param_ty.clone());
                builder.emit(Instruction::Coerce {
                    dst,
                    src: arg,
                    from_ty: arg_ty.clone(),
                    to_ty: param_ty.clone(),
                });
                builder.register_owned(dst, param_ty.clone());
                return dst;
            }
        }
        // A SEALED record arg whose layout differs from the param's record (width subtyping, or a
        // literal that omitted nullable fields): the same raw-pointer problem — re-project it (stage 7).
        if let (Some(af), Some(pf)) = (
            crate::repr::sealed_fields(arg_ty),
            crate::repr::nullable_sealed_record(param_ty),
        ) {
            let same = Type::same_layout(af, pf);
            if !same {
                let dst = builder.alloc_temp(param_ty.clone());
                builder.emit(Instruction::Coerce {
                    dst,
                    src: arg,
                    from_ty: arg_ty.clone(),
                    to_ty: param_ty.clone(),
                });
                builder.register_owned(dst, param_ty.clone());
                return dst;
            }
        }
        if arg_is_nullable_record_eligible || arg_is_null || arg_is_nullable {
            return arg;
        }
        // FRESH UNSEALED OBJECT into a NullableRecord param (the self-tail-call `go(n-1, {"x": n})`
        // accumulator case). The checker types an object literal flowing into a `T | Null` param as
        // an UNSEALED `Object { sealed: false }` (no `is_sealed_field` gate above fires).
        //
        // When the param is the RESOLVED nullable union (`Union([Object{sealed:true,name:T}, Null])`
        // — e.g. a NESTED closure `scan` whose env-captured signature carries the expanded record),
        // the generic `is_union_ty` boundary Coerce below already lowers correctly: codegen's reverse
        // `nr_proj` path resolves `sealed_fields(inner)` and projects the unsealed object into a fresh
        // packed struct matching the NullableRecord slot. Leave that case alone.
        //
        // The BUG is the UNRESOLVED Named form (`Union([Named("T"), Null])` — a TOP-LEVEL directly-
        // called `go` whose param type still names the alias). There `nr_proj` calls
        // `sealed_fields(Named("T"))` → None → falls through to `lin_box_map`, storing a BOXED
        // TaggedVal into a slot whose repr is NullableRecord (a raw packed-struct pointer). The slot's
        // RC release (`emit_tco_release_old` / `_final`) then calls `lin_sealed_release` on that boxed
        // map → reads the TaggedVal's tag byte as a refcount header, corrupting/freeing the box: a
        // use-after-free (garbage at shallow depth, segfault deep — ADR-082 follow-up).
        //
        // Fix: ONLY for the unresolved-Named form, emit the boundary Coerce to a RESOLVED nullable
        // union built from the arg's own sealable fields (`T = {x: Int32}` and the arg IS `{x: Int32}`,
        // so the sealed layout is identical). Codegen then takes the SAME reverse `nr_proj` path the
        // nested case uses, producing the packed struct the slot's NullableRecord release expects.
        // Register owned so the call-arg scope (or the TCO back-edge release-old) reclaims its +1.
        if arg_projects_unsealed_into_nullable_record(arg_ty, param_ty) {
            if let Type::Object { fields, .. } = arg_ty {
                let inner = Type::Object { fields: fields.clone(), sealed: true, name: None };
                let resolved = Type::Union(vec![inner, Type::Null]);
                let dst = builder.alloc_temp(resolved.clone());
                builder.emit(Instruction::Coerce {
                    dst,
                    src: arg,
                    from_ty: arg_ty.clone(),
                    to_ty: resolved.clone(),
                });
                builder.register_owned(dst, resolved);
                return dst;
            }
        }
    }
    // Box/unbox across the union boundary.
    if is_union_ty(param_ty) != is_union_ty(arg_ty) {
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        // UNBOX (union arg → concrete param). Two sub-cases, split on whether the unboxed value is a
        // HEAP pointer or a SCALAR:
        //
        //  - HEAP payload (`param_ty` is rc): `dst` aliases the SOURCE box's inner heap payload
        //    (e.g. `concat(b,b)` returns a boxed array, unboxed to the `UInt8[]` param). The inner
        //    pointer now lives in the param slot, so if this arg flows into a self-tail-call
        //    (`doubleUp(concat(b,b), n)`), `release_owned_for_tail_call` must NOT release the box —
        //    that would free the very array threaded into the slot (a double-free). Record the alias
        //    so the box is treated as kept (its shell is left to the dead-block release, the
        //    pre-existing accepted per-tail-call shell leak).
        //
        //  - SCALAR payload (`param_ty` is e.g. Int32): the unbox reads the scalar OUT of the box;
        //    the box's inner is NOT threaded into the slot, so the box `arg` is genuinely orphaned
        //    after the Coerce. Recording an escape-alias here would (wrongly) make
        //    `release_owned_for_tail_call` treat it as kept, leaking one 16-byte `TaggedVal` per loop
        //    iteration (calc `parseTermLoop`/`parseExprLoop`, csv `scanRows`). So DON'T alias: leave
        //    `arg` as a plain owned temp and let `release_owned_for_tail_call`'s non-arg live-block
        //    release reclaim it before the back-edge (leg1 FINDINGS §2).
        // (both the UNBOX heap/scalar split below and the WIDEN sealed-record exception further down
        // are now decided by the single ownership authority `escape_alias_convention`, which encodes
        // exactly this `is_union_ty`/`is_rc_type`/`is_sealed_scalar_repr` predicate — see its doc.)
        // A `Fresh` conversion result is an independent +1 (it owns its own reference, or is a copy), so
        // it does not alias `arg`'s inner: the source box must still be released across a self-tail-call
        // back-edge, not kept as an alias of it.
        let unbox_fresh = crate::lower::conv::convert(arg_ty, param_ty).is_some_and(|p| {
            p.kind == crate::lower::conv::ConvKind::Unbox && p.result == crate::lower::conv::Ownership::Fresh
        });
        if !unbox_fresh && crate::ownership_verify::escape_alias_convention(arg_ty, param_ty, is_sealed_scalar_repr(arg_ty)) {
            builder.record_escape_alias(dst, arg);
        }
        // WIDEN (concrete heap arg → union param): the Coerce `box_object`/`box_array`/… wraps the
        // inner WITHOUT bumping its rc — the box `dst` ALIASES `arg`'s inner heap payload. The source
        // `arg` stays registered owned in scope (its +1 is released at scope exit). For a normal call
        // that is correct (the box is a transient borrow consumed by the callee; the accepted
        // per-call shell residual is unchanged). But when this arg flows into a SELF-TAIL-CALL whose
        // param is the union (`scanRouteAt(…, trip, …)` re-threading a `match x is T => x` narrowed
        // `Trip` into the `Trip | Null` tail param), the box `dst` becomes the new param-slot value
        // and must SURVIVE the back-edge — yet `release_owned_for_tail_call` would release `arg`'s +1
        // (the box is not itself a kept arg unless aliased), freeing the inner while it is still
        // threaded into the slot AND still owned by a durable container (`tripsByRoute` + a
        // `kConnections` Conn) → double-free. Record the alias so the keep-set treats `arg` as kept
        // whenever the box `dst` is a kept tail-call arg (symmetric to the unbox alias above): the
        // inner survives into the slot, exactly as the source-box does in the unbox direction. No RC
        // accounting changes for non-tail calls (the alias is only consulted by the tail-call keep
        // expansion).
        //
        // EXCEPTION — a SEALED scalar record arg: the Coerce is NOT a cheap pointer-wrap. It runs
        // `sealed_materialize_to_object` → `box_object`, building a FRESH, INDEPENDENT `LinObject`
        // (it RETAINS the struct's heap fields into the new object), so the box `dst` does NOT alias
        // `arg`'s inner — `arg` (the source packed struct) is a genuine orphan once the box is built.
        // Recording the escape-alias here would mark that orphan as KEPT across the back-edge, so
        // `release_owned_for_tail_call` never releases it → the whole sealed struct (and the `id`
        // String / `stops` array it owns) leaks every iteration: the `scanRouteAt(…, mk(pi), …)`
        // tail-recursive `Trip | Null` threading leak (ASan-confirmed scaling, the RAPTOR RANGE-phase
        // RSS growth). The materialized box `dst` is the tail-call arg; the back-edge keeps it and
        // the TCO release-old reclaims it (its retained heap fields too). So DON'T alias for a sealed
        // arg — let the source struct be released before the back-edge. (Non-sealed heap args keep
        // the alias: their box genuinely shares the inner pointer threaded into the slot.)
        // [Both the UNBOX and this WIDEN decision are made by the single `escape_alias_convention`
        // call above — the predicate it evaluates is exactly the union of these two conditions.]
        // A boxed union arg into a `T | Null` sealed-record param is PROJECTED into a fresh +1
        // struct (#123 family): reclaim it with the call's arg scope.
        let _ = register_nr_projection(arg, dst, arg_ty, param_ty, builder);
        // #224: a raw `*SumNode` arg flowing into a CONCRETE (non-union) param — `keys(sum)` /
        // `values(sum)` take `{ K: V }` — is MATERIALIZED to a fresh +1 `LinMap`, independent of the
        // node. Own it so the call scope releases it (it leaked the whole materialized map per call).
        if crate::repr::sum_type_eligible(arg_ty) && !is_union_ty(param_ty) && is_rc_type(param_ty) {
            builder.register_owned(dst, param_ty.clone());
        }
        // A `Named` (unexpanded recursive-alias) arg into a SEALED scalar-record param — e.g. an
        // element read from a `Tree[]` field (`kids.for(k => walk(k))`) — is PROJECTED by the unbox
        // into a fresh +1 struct that the callee only borrows. Reclaim it with the call's arg scope,
        // else every such call leaks the node (#173: a plain recursive tree walk leaked the tree).
        if matches!(arg_ty, Type::Named(_)) && is_sealed_scalar_repr(param_ty) {
            builder.register_owned(dst, param_ty.clone());
        }
        // Likewise a boxed Json/generic-`T` (`TypeVar`) arg into a SEALED record param (an un-substituted
        // generic lambda param passed on to a typed callback: `arr.for(item => keyFn(item))`): the
        // unbox PROJECTS a fresh +1 struct the callee only borrows (#262: countBy/groupBy/scan/… leaked
        // one struct per element).
        if matches!(arg_ty, Type::TypeVar(_)) && is_sealed_scalar_repr(param_ty) {
            builder.register_owned(dst, param_ty.clone());
        }
        // The conversion table is the authority for what the result owns: any conversion it calls
        // `Fresh` that no branch above registered (an `AnyVal` unboxed to a flat scalar array via
        // `lin_array_as_flat`, or to a `{ K: V }` map via `lin_to_map`: each returns an independent
        // +1 the callee only borrows) leaks one allocation per call unless the call scope owns it
        // (#309).
        if unbox_fresh && !builder.is_owned_in_current_scope(dst) {
            builder.register_owned(dst, param_ty.clone());
        }
        return dst;
    }
    // A tuple or a flat scalar array of a different element type flowing into a flat numeric array
    // param: materialize a fresh packed buffer (the call's arg scope releases it).
    if flat_scalar_array_repr_differs(arg_ty, param_ty) {
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        builder.register_owned(dst, param_ty.clone());
        return dst;
    }
    // Numeric width/kind mismatch between two concrete numeric types.
    if arg_ty.is_numeric() && param_ty.is_numeric() && arg_ty != param_ty {
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        return dst;
    }
    // Sealed scalar-record boundary: a wider/Json/unsealed (or differently-shaped sealed) argument
    // flowing into a sealed scalar-record param must be PROJECTED into the param's struct layout
    // (and a sealed arg into a Json/unsealed param MATERIALIZED). Without this a DIRECT call passes
    // a boxed LinObject straight into a function that reads struct offsets → garbage. Mirrors
    // `type_repr_differs`'s sealed arm.
    if type_repr_differs(arg_ty, param_ty) {
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        // A projection that produces a sealed scalar record is a fresh +1 owned struct: register
        // it so the call's arg-scope releases it (sealed release path). Materialization to a boxed
        // object is likewise fresh and registered by its own (object) owning model downstream.
        if is_sealed_scalar_repr(param_ty) {
            builder.register_owned(dst, param_ty.clone());
        }
        // An unsealed object / boxed value projected into a `T | Null` record param is a fresh +1 too.
        let _ = register_nr_projection(arg, dst, arg_ty, param_ty, builder);
        // A packed sealed record flowing into a BOXED-object param (a record type with a
        // non-packable field, e.g. `String | Null`): codegen materializes a fresh `LinMap` the
        // callee only borrows. Own it so the call scope releases it (#250).
        if is_sealed_scalar_repr(arg_ty)
            && matches!(param_ty, Type::Object { .. })
            && !is_sealed_scalar_repr(param_ty)
        {
            builder.register_owned(dst, param_ty.clone());
        }
        // The same for a packed record handed to a generic keyed-map parameter (`keys`/`values`/
        // `entries({ "a": 1 })`): the record is materialised into a fresh map the callee only borrows.
        if is_sealed_scalar_repr(arg_ty) && matches!(param_ty, Type::Map { .. }) && !builder.is_owned_in_current_scope(dst) {
            builder.register_owned(dst, param_ty.clone());
        }
        // A `*SumNode` arg flowing into a NON-sum union param (`S | Null`, Json): codegen MATERIALIZES
        // it into a fresh boxed map (`TaggedVal*` + `LinObject`) the callee only borrows. Register
        // it owned so the call scope releases it, else every call leaks the whole subtree (#159).
        if crate::repr::sum_type_eligible(arg_ty) && is_union_ty(param_ty) && !crate::repr::sum_type_eligible(param_ty) {
            builder.register_owned(dst, param_ty.clone());
        }
        return dst;
    }
    arg
}

/// Lower `value` directly into a sealed scalar-record `slot_ty` AS a packed struct when `value`
/// is an object LITERAL providing exactly (at least) the target fields, with no spreads. Returns
/// `Some(temp)` having constructed the struct in place (field values stored by offset) — skipping
/// the build-boxed-LinObject-then-project round-trip the generic coercion would otherwise pay
/// (an `lin_object_alloc` + N sets + N `lin_object_get`). Returns `None` when the fast path does
/// not apply (caller falls back to `lower_expr` + `coerce_to_slot_type`). This is the construction
/// half of the sealed-records win (sealed-records Stage 1); it fires for `val p: T = { … }`,
/// `(…): T => { … }` returns, and arg/assignment boundaries.
pub(crate) fn try_lower_sealed_literal(
    value: &TypedExpr,
    slot_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    if !is_sealed_scalar_repr(slot_ty) {
        return None;
    }
    let (fields, spreads) = match value {
        TypedExpr::MakeObject { fields, spreads, .. } => (fields, spreads),
        _ => return None,
    };
    if !spreads.is_empty() {
        return None;
    }
    let Type::Object { fields: target_fields, .. } = slot_ty else { return None };
    if !target_fields.keys().all(|k| fields.iter().any(|(fk, _)| fk == k)) {
        return None;
    }
    let lowered_fields: Vec<(String, Temp)> = fields
        .iter()
        .map(|(k, v)| {
            let t = lower_expr(v, builder, ctx);
            let vty = v.ty();
            // #224: a BOXED (union / Json) value flowing into a raw nullable-record slot (`m: M | Null`
            // filled by `if c then {..} else null`, whose type is the anonymous union) must be
            // PROJECTED to the raw `*sealed M` / null first — storing the box pointer in the slot made
            // every later read walk a TaggedVal as a struct.
            if let Some(ft) = target_fields.get(k) {
                if is_nullable_sealed_record(ft) && is_fresh_nr_projection(&vty, ft) {
                    return (k.clone(), coerce_to_slot_type_owning_bind(t, &vty, ft, builder));
                }
            }
            (k.clone(), coerce_tuple_field_to_flat(t, &vty, target_fields.get(k), builder))
        })
        .collect();
    let dst = builder.alloc_temp(slot_ty.clone());
    builder.emit(Instruction::MakeObject { dst, fields: lowered_fields, spreads: vec![], computed_fields: vec![], order: vec![], ty: slot_ty.clone(), stack: false });
    builder.register_owned(dst, slot_ty.clone());
    Some(dst)
}

/// A tuple-typed record field value flowing into a flat-numeric-array field (`xs: Float64[]`) is
/// converted to a fresh packed buffer (registered owned); every other field is returned as is.
pub(crate) fn coerce_tuple_field_to_flat(t: Temp, value_ty: &Type, field_ty: Option<&Type>, builder: &mut FuncBuilder) -> Temp {
    let Some(field_ty) = field_ty else { return t };
    if matches!(value_ty, Type::FixedArray(_)) && flat_scalar_array_repr_differs(value_ty, field_ty) {
        let dst = coerce_to_slot_type(t, value_ty, field_ty, builder);
        builder.register_owned(dst, field_ty.clone());
        return dst;
    }
    t
}

/// FUSED `arr[i].field` / `arr[i]["field"]` over a SEALED-RECORD ARRAY (Stage 3). When `object`
/// is `Index{ array, key }` with `array` an all-scalar sealed-record array, and `field` is a SCALAR
/// field of the element record, emit a single `SealedArrayFieldGet` (a constant-offset load from the
/// contiguous element) instead of materializing a standalone sealed struct for the element then
/// reading its field. Returns `Some(dst)` on the fast path, `None` to fall through to the generic
/// path. Sound because the field is a scalar (no RC, no escaping interior pointer). The array base
/// is BORROWED where possible (a bare local) so no retain/release pair is paid in the hot loop.
pub(crate) fn try_lower_sealed_array_field(
    object: &TypedExpr,
    field: &str,
    result_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let TypedExpr::Index { object: array, key, .. } = object else { return None };
    let arr_ty = array.ty();
    if !is_sealed_scalar_array(&arr_ty) {
        return None;
    }
    // Determine whether the field is a scalar or a heap pointer. Scalars are RC-free;
    // heap fields (String, Array, FixedArray, Map, nested sealed record) are BORROWED interior
    // pointers — the caller must Retain them into an owned reference. Non-field keys and
    // non-sealed-heap-field types fall back to the generic (materialization) path.
    let concrete_field_ty = match &arr_ty {
        Type::Array(elem) => match elem.as_ref() {
            Type::Object { fields, .. } => fields.get(field).cloned(),
            _ => None,
        },
        _ => None,
    };
    let concrete_field_ty = concrete_field_ty?;
    let scalar = concrete_field_ty.is_flat_scalar() || matches!(concrete_field_ty, Type::Bool);
    let heap_field = concrete_field_ty.is_sealed_heap_field();
    if !(scalar || heap_field) {
        return None;
    }
    // Lower the index, then the (borrowed where possible) array base last — mirrors the Index
    // borrow-ordering rule so a key that reassigns the array global can't dangle a borrowed base.
    let (array_temp, index_temp) = if lower_container_base_borrowed_check(array, ctx) {
        let index_temp = lower_expr(key, builder, ctx);
        let array_temp = lower_container_base_borrowed(array, builder, ctx)
            .unwrap_or_else(|| lower_expr(array, builder, ctx));
        (array_temp, index_temp)
    } else {
        let array_temp = lower_expr(array, builder, ctx);
        let index_temp = lower_expr(key, builder, ctx);
        (array_temp, index_temp)
    };
    // Emit the SealedArrayFieldGet at the CONCRETE field type (a raw scalar or raw interior
    // pointer). If result_ty differs (e.g. a coercion target), we coerce after the read.
    let raw = builder.alloc_temp(concrete_field_ty.clone());
    builder.emit(Instruction::SealedArrayFieldGet {
        dst: raw,
        array: array_temp,
        index: index_temp,
        field: field.to_string(),
        arr_ty,
        result_ty: concrete_field_ty.clone(),
    });
    // Heap field: the load yields a BORROWED interior pointer owned by the packed buffer.
    // Retain it so the caller holds an independent +1 (snapshot semantics — same as FieldGet).
    if heap_field {
        builder.emit(Instruction::Retain { val: raw, ty: concrete_field_ty.clone() });
        builder.register_owned(raw, concrete_field_ty.clone());
    }
    // Coerce to result_ty if needed (e.g. widening, boxing). When they match, this is a no-op.
    let coerced = coerce_to_slot_type(raw, &concrete_field_ty, result_ty, builder);
    if coerced != raw && is_union_ty(result_ty) {
        builder.register_owned(coerced, result_ty.clone());
    }
    Some(coerced)
}

/// PATH-1 in-place packed iteration: a `param["field"]` / `param.field` read where `param` is a
/// lambda element param bound to a BORROWED packed-array element VIEW (`ctx.packed_elem_slots`).
/// Emits a single const-offset `SealedArrayFieldGet` straight off the recorded `(array, index)` —
/// the SAME instruction the shipped `arr[i]["field"]` fusion uses — instead of the generic path that
/// would materialize a per-element struct then read it (or, worse, re-box it to a `LinObject` and do
/// a dynamic `lin_object_get` because the param's declared type is `Json`). Returns `Some(dst)` on
/// the fast path, `None` (no view, or an unsupported field type) to fall back.
///
/// Sound for SCALAR fields: a pure const-offset load with no RC. Sound for HEAP fields
/// (String/Array/FixedArray/Map/nested-sealed-Object): a const-offset `load ptr` returning a
/// BORROWED interior pointer owned by the packed buffer; a `Retain` is emitted so the caller
/// holds an independent +1, preventing a use-after-free if the array is freed before the field
/// value is used. This covers all `Type::is_sealed_heap_field()` field types, replacing the old
/// scalar+String-only limit that forced a whole-struct materialization for every Array/record
/// heap-field access (`retain_sealed_payload_fields` hotspot). The recorded `array`/`index` temps
/// are the view's own (live for the whole view scope), so no dangling borrowed pointer.
pub(crate) fn try_lower_packed_elem_field(
    object: &TypedExpr,
    field: &str,
    result_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let TypedExpr::LocalGet { slot, .. } = object else { return None };
    let (array, index, elem_ty) = ctx.packed_elem_slots.get(slot)?.clone();
    // Only a SCALAR field is a sound const-offset read here (no RC, no interior-pointer escape).
    // The in-place gate is `is_sealed_scalar_array` (all fields scalar/Bool), so this always holds
    // for a declared field — but a non-declared key (safe-access → Null) must fall back.
    let concrete_field_ty = match &elem_ty {
        Type::Object { fields, .. } => fields.get(field).cloned(),
        _ => None,
    };
    let concrete_field_ty = concrete_field_ty?;
    // SCALAR/Bool: a pure const-offset load, no RC. HEAP (String, Array, FixedArray, Map, nested
    // sealed record): a const-offset `load ptr` yielding a BORROWED interior pointer (the array
    // still owns it) — sound iff the result is RETAINED when it escapes the read (snapshot
    // semantics), handled below. This covers all `is_sealed_heap_field` types, replacing the old
    // scalar+String-only limit that forced a whole-struct materialization for every Array/record
    // field access (the `retain_sealed_payload_fields` hotspot for Trip["stopTimes"]/["service"]).
    let scalar = concrete_field_ty.is_flat_scalar() || matches!(concrete_field_ty, Type::Bool);
    let heap_field = concrete_field_ty.is_sealed_heap_field();
    if !(scalar || heap_field) {
        return None;
    }
    // Read the field at its CONCRETE type (the const-offset load yields an unboxed scalar or
    // raw pointer). `result_ty` is the static type of `p["field"]`, which — because the element
    // param `p` is declared `Json` on the callback ABI — is typically `Json`/`TypeVar` (NOT the
    // concrete scalar). Allocating `dst` at `result_ty` while the instruction stores a raw scalar
    // or pointer would mistype the temp (codegen then mis-handles the value). So read at the
    // concrete type, then COERCE to `result_ty` (boxing the scalar into a `TaggedVal*` when
    // `result_ty` is Json) and register that fresh box owned so the body scope releases it —
    // without this the per-iteration operand box leaks. When `result_ty` already equals the
    // concrete type (a typed-element callback, post-monomorphization), the coerce is a no-op.
    let arr_ty = Type::Array(Box::new(elem_ty));
    let raw = builder.alloc_temp(concrete_field_ty.clone());
    builder.emit(Instruction::SealedArrayFieldGet {
        dst: raw,
        array,
        index,
        field: field.to_string(),
        arr_ty,
        result_ty: concrete_field_ty.clone(),
    });
    // A HEAP field read is a BORROWED interior pointer (the packed buffer owns it). Snapshot
    // semantics: the reader must own its own reference, so retain it (and register owned so the body
    // scope releases it). This mirrors the generic FieldGet's `is_rc_type` retain. A scalar needs no
    // RC. The subsequent coerce-to-Json (if any) boxes the (now-owned) value into a TaggedVal*.
    if heap_field {
        builder.emit(Instruction::Retain { val: raw, ty: concrete_field_ty.clone() });
        builder.register_owned(raw, concrete_field_ty.clone());
    }
    let coerced = coerce_to_slot_type(raw, &concrete_field_ty, result_ty, builder);
    if coerced != raw && is_union_ty(result_ty) {
        // A freshly boxed scalar (or boxed heap value): own it so scope exit reclaims the box.
        builder.register_owned(coerced, result_ty.clone());
    }
    Some(coerced)
}

/// FUSED `arr[i].field` / `arr[i]["field"]` over a BOXED `Object[]` whose element is a sealed/typed
/// record stored as a heap `LinObject` (the boxed `Token[]` representation: a record with heap
/// fields, which the packed-sealed-array gate REJECTS, so the array stays a boxed `Object[]`). When
/// `object` is `Index{ array, key }` with `array` such an array and `field` is a declared field of
/// the element record, emit a single `BoxedArrayFieldGet` (borrowed element box + one `lin_object_get`)
/// instead of the generic `arr[i]` path that MATERIALIZES the whole element into a fresh sealed
/// struct (alloc + read every field + per-field retain + reload + release) just to read one field.
/// Returns `Some(dst)` on the fast path, `None` to fall through to the generic path.
///
/// Sound: `lin_array_get` returns a BORROWED interior `*TaggedVal` (no fresh box, no release owed),
/// and `dst` is registered owned with a `Retain` for an RC `result_ty` — identical ownership to the
/// materialize-then-read path it replaces, so the boxed element's lifetime is unchanged. Only fires
/// for the SEALED-element case (so the element is a real `LinObject`, never a packed buffer): the
/// `is_sealed_scalar_array` guard EXCLUDES packed sealed-scalar arrays (handled by the
/// `SealedArrayFieldGet` fusion), and the element must be a sealed record (`is_sealed_scalar_repr`).
pub(crate) fn try_lower_boxed_array_field(
    object: &TypedExpr,
    field: &str,
    result_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let TypedExpr::Index { object: array, key, .. } = object else { return None };
    let arr_ty = array.ty();
    // Must be an array of a SEALED record (the boxed `Object[]` shape) that is NOT a packed
    // sealed-scalar array (which the `SealedArrayFieldGet` fusion already handles).
    let elem = match &arr_ty {
        Type::Array(e) => e.as_ref(),
        _ => return None,
    };
    if !is_sealed_scalar_repr(elem) {
        return None;
    }
    if is_sealed_scalar_array(&arr_ty) {
        return None;
    }
    // #330: the fused read is a BORROWED interior read, sound only for a scalar, String, Array, FixedArray, Map, Function or unsealed Object field.
    // A field that is boxed (union, AnyVal) or PROJECTED into a packed form (nullable record, sum,
    // nested record) is a fresh or box-shaped value, so those take the generic element path.
    if !matches!(
        lin_check::classify::classify(result_ty),
        lin_check::classify::TypeClass::Scalar
            | lin_check::classify::TypeClass::Heap(
                lin_check::classify::HeapKind::Str
                    | lin_check::classify::HeapKind::Array
                    | lin_check::classify::HeapKind::FixedArray
                    | lin_check::classify::HeapKind::Map
                    | lin_check::classify::HeapKind::Function
                    | lin_check::classify::HeapKind::Object
            )
    ) {
        return None;
    }
    // The field must actually be a declared field of the element record (else the generic path's
    // safe-access → Null handling applies; keep that conservative behavior).
    let field_present = matches!(elem, Type::Object { fields, .. } if fields.contains_key(field));
    if !field_present {
        return None;
    }
    // Lower the index, then the (borrowed where possible) array base last — mirror the Index
    // borrow-ordering rule (a key that reassigns the array global can't dangle a borrowed base).
    let (array_temp, index_temp) = if lower_container_base_borrowed_check(array, ctx) {
        let index_temp = lower_expr(key, builder, ctx);
        let array_temp = lower_container_base_borrowed(array, builder, ctx)
            .unwrap_or_else(|| lower_expr(array, builder, ctx));
        (array_temp, index_temp)
    } else {
        let array_temp = lower_expr(array, builder, ctx);
        let index_temp = lower_expr(key, builder, ctx);
        (array_temp, index_temp)
    };
    let dst = builder.alloc_temp(result_ty.clone());
    builder.emit(Instruction::BoxedArrayFieldGet {
        dst,
        array: array_temp,
        index: index_temp,
        field: field.to_string(),
        arr_ty,
        result_ty: result_ty.clone(),
    });
    // The borrowed field read becomes an owned value (snapshot semantics), exactly like the generic
    // FieldGet/Index path: a union/Json field is relocated into a fresh owned box; a concrete heap
    // field is retained; a scalar needs nothing. This is the owning-read trichotomy — route it
    // through `own_for_read` (→ the ownership authority `owning_strategy`) instead of re-deriving the
    // union/rc/scalar split inline.
    Some(own_for_read(dst, result_ty, builder))
}

/// Lower `value` into a slot of declared type `slot_ty`, producing a temp in the slot's
/// representation. Uses the sealed-literal direct-construction fast path when applicable
/// (`try_lower_sealed_literal`), otherwise `lower_expr` + `coerce_to_slot_type`.
pub(crate) fn lower_value_into_slot(
    value: &TypedExpr,
    slot_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Temp {
    if let Some(t) = try_lower_sum_literal(value, slot_ty, builder, ctx) {
        return t;
    }
    if let Some(t) = try_lower_sealed_literal(value, slot_ty, builder, ctx) {
        return t;
    }
    let t = lower_expr(value, builder, ctx);
    coerce_to_slot_type_owning_bind(t, &value.ty(), slot_ty, builder)
}

/// UNBOXED SUM TYPE (unboxed-sumtype Stage 1) — direct SumNode construction fast path. When `value`
/// is an object literal (no spreads) flowing into a Stage-1-eligible sum-type slot, emit a
/// `MakeObject` whose `ty` IS the sum type so the repr pass labels the temp `Packed(SumNode)` and
/// codegen's MakeObject branch packs it DIRECTLY via `sumnode_construct` — skipping the
/// build-a-boxed-`LinObject`-then-`sumnode_project_from_boxed` round-trip the generic coercion path
/// would otherwise pay every construction (the dominant cost the sum-dispatch benchmark exposed).
/// The discriminant field must be a `StrLit` (the variant tag); otherwise fall through (None).
pub(crate) fn try_lower_sum_literal(
    value: &TypedExpr,
    slot_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    if !crate::repr::sum_type_eligible(slot_ty) {
        return None;
    }
    let (fields, spreads) = match value {
        TypedExpr::MakeObject { fields, spreads, .. } => (fields, spreads),
        _ => return None,
    };
    if !spreads.is_empty() {
        return None;
    }
    // The discriminant field's value must be a string literal so codegen can statically pick the
    // variant tag. Codegen reads the disc field TEMP's type as `StrLit` (a string const is otherwise
    // typed plain `Str`), so force the disc temp's recorded type to `StrLit(value)`.
    let disc_key = crate::repr::sum_type_discriminant_of(slot_ty)?;
    // The variant this literal builds (selected by its discriminant StrLit value) — used to find the
    // declared field types so a RECURSIVE CHILD field's nested literal is pushed into its child sum
    // slot (so it constructs a `SumNode`, not a boxed object). NESTED-LITERAL DISCRIMINANT PUSHDOWN
    // (design §6 gap 1).
    let variant_fields: Option<indexmap::IndexMap<String, Type>> = fields
        .iter()
        .find(|(k, _)| k == &disc_key)
        .and_then(|(_, v)| match v {
            TypedExpr::StringLit(s, _, _) => crate::repr::sumnode_variant_by_disc(slot_ty, s),
            _ => None,
        });
    // Bail BEFORE lowering any field (a field expression with side effects must not be lowered twice
    // when the caller falls back to the generic path): the discriminant value must be a string
    // literal naming a known variant.
    if variant_fields.is_none() {
        return None;
    }
    // The unique recursive self-name: a variant field typed `Named(self_name)` is a recursive child
    // whose CHILD SUM TYPE is `slot_ty` itself (direct self-recursion). Used to push a nested literal
    // into the right child sum slot so it constructs a `SumNode`.
    let self_name = crate::repr::sum_recursive_self_name(slot_ty);
    // `recursive_children` stores (slot_temp, src_expr, raw_temp_before_coerce).
    // `slot_temp` is the SumNode*-typed temp passed to MakeObject (after coerce if any).
    // `raw_temp_before_coerce` is the temp produced by lower_expr BEFORE any coerce was
    // applied; it may equal `slot_temp` when no coerce was needed.
    let mut recursive_children: Vec<(Temp, &TypedExpr, Temp)> = Vec::new();
    // Nullable child slots (ADR-100), same triple: their ownership transfer differs (below).
    let mut nullable_children: Vec<(Temp, &TypedExpr, Temp)> = Vec::new();
    let lowered_fields: Vec<(String, Temp)> = fields
        .iter()
        .map(|(k, v)| {
            // RECURSIVE CHILD pushdown (design §6 gap 1): a field whose variant slot type is a
            // recursive self-child (`Named(self_name)`) carries a nested literal that must be
            // constructed AS a SumNode. Lower it into the child sum slot (== `slot_ty`, recursing
            // through `try_lower_sum_literal`) instead of as a plain (boxed) object literal.
            let is_recursive_child = self_name.as_deref().is_some_and(|n| {
                matches!(variant_fields.as_ref().and_then(|vf| vf.get(k)),
                    Some(Type::Named(fn_name)) if fn_name == n)
            });
            // A NULLABLE recursive child (`Named(self) | Null`, ADR-100): the slot holds a raw
            // `*SumNode` or null, i.e. an `S | Null` value. Coerce the field value to that type
            // (identity for `S` / `S | Null` / `Null`, a projection from a boxed source).
            let is_nullable_child = self_name.as_deref().is_some_and(|n| {
                variant_fields.as_ref().and_then(|vf| vf.get(k)).is_some_and(|ft| Type::is_nullable_named(ft, n))
            });
            // A NULLABLE RECORD field (`P | Null`, or a variant record's own `Named(B) | Null`,
            // ADR-101): the slot holds a raw nullable `*sealed P`. Coerce the value to the slot
            // type here (identity for `P` / `P | Null` / `null`, a fresh registered projection from
            // a boxed source) so codegen stores the raw pointer and retains it for the node; the
            // value's own registration (a fresh literal, a projection) is released by this scope.
            let nullable_record_ty = if is_nullable_child {
                None
            } else {
                variant_fields
                    .as_ref()
                    .and_then(|vf| vf.get(k))
                    .filter(|ft| is_sum_nullable_record_slot(ft, self_name.as_deref()))
                    .map(|ft| {
                        // A variant's own `Named(B) | Null` slot holds the variant record itself:
                        // coerce to that RESOLVED `{..B..} | Null`, so a boxed source is projected
                        // into a sealed `B` (never left a box) without a name lookup.
                        if Type::nullable_named_name(ft).is_some() {
                            let vf = variant_fields.as_ref().unwrap().clone();
                            Type::Union(vec![Type::sealed_object(vf), Type::Null])
                        } else {
                            ft.clone()
                        }
                    })
            };
            let t = if let Some(nr_ty) = nullable_record_ty {
                let inner = crate::repr::nullable_sealed_record(&nr_ty)
                    .map(|_| match &nr_ty {
                        Type::Union(ms) => ms.iter().find(|m| !matches!(m, Type::Null)).cloned(),
                        _ => None,
                    })
                    .flatten();
                let (t_raw, raw_ty) = match inner.as_ref().and_then(|p| try_lower_sealed_literal(v, p, builder, ctx).map(|t| (t, p.clone()))) {
                    Some(x) => x,
                    None => (lower_expr(v, builder, ctx), v.ty()),
                };
                coerce_to_slot_type_owning_bind(t_raw, &raw_ty, &nr_ty, builder)
            } else if is_nullable_child {
                let ns_ty = nullable_sum_slot_ty(slot_ty);
                // A nested literal is built straight into the child sum (`slot_ty`): its temp is
                // already a `*SumNode`, so the coerce into `S | Null` is the identity (no
                // projection of the variant-record-typed value, no second owned registration).
                let (t_raw, raw_ty) = if let Some(inner) = try_lower_sum_literal(v, slot_ty, builder, ctx) {
                    (inner, slot_ty.clone())
                } else {
                    (lower_expr(v, builder, ctx), v.ty())
                };
                let t_coerced = coerce_to_slot_type_owning_bind(t_raw, &raw_ty, &ns_ty, builder);
                nullable_children.push((t_coerced, v, t_raw));
                t_coerced
            } else if is_recursive_child {
                // Lower the raw value first (without the coerce), then coerce to the slot type.
                // We record BOTH so the ownership-transfer decision below can distinguish a
                // pfb-Coerce case (raw_temp IS owned — the CloneBox result — but the returned
                // coerced SumNode* is NOT, because pfb already provides +1) from a bare-param
                // case (raw_temp NOT owned either).
                let (t_raw, raw_ty) = if let Some(inner) = try_lower_sum_literal(v, slot_ty, builder, ctx) {
                    // Nested literal: already a SumNode* (type = the child sum slot), registered
                    // owned. No coerce needed. Using the literal's own variant-record type here (#216)
                    // emitted an identity Coerce whose result aliased `inner`; with a heap-field
                    // variant (`{ "k": "neg", "x": build(d) }`) it neither moved nor retained, so the
                    // scope released the node the parent still referenced (use-after-free).
                    (inner, slot_ty.clone())
                } else if let Some(inner) = try_lower_sealed_literal(v, slot_ty, builder, ctx) {
                    (inner, v.ty())
                } else {
                    (lower_expr(v, builder, ctx), v.ty())
                };
                let t_coerced = coerce_to_slot_type_owning_bind(t_raw, &raw_ty, slot_ty, builder);
                recursive_children.push((t_coerced, v, t_raw));
                t_coerced
            } else {
                lower_expr(v, builder, ctx)
            };
            if k == &disc_key {
                if let TypedExpr::StringLit(s, _, _) = v {
                    builder.temp_types.insert(t, Type::StrLit(s.clone()));
                }
            }
            (k.clone(), t)
        })
        .collect();
    // Bail if the discriminant didn't resolve to a StrLit temp (e.g. a computed key) — fall back to
    // the boxed coercion path, which `sumnode_project_from_boxed` handles soundly.
    let disc_ok = lowered_fields.iter().any(|(k, t)| {
        k == &disc_key && matches!(builder.temp_types.get(t), Some(Type::StrLit(_)))
    });
    if !disc_ok {
        return None;
    }
    let dst = builder.alloc_temp(slot_ty.clone());
    builder.emit(Instruction::MakeObject {
        dst,
        fields: lowered_fields,
        spreads: vec![],
        computed_fields: vec![],
        order: vec![],
        ty: slot_ty.clone(),
        stack: false,
    });
    // Transfer each recursive child's ownership into the SumNode (the node owns +1 of each child,
    // released by its KIND_SUMNODE drop walk). A fresh child literal's +1 MOVES into the node
    // (unregister from this scope); a borrowed child sub-expr is retained. Mirrors the
    // `transfer_into_container` rule for array/object element inserts — codegen does not retain at
    // the store, so this is the sole balancing reference for the node's owned child slot.
    //
    // EXCEPTION — SUMNODE-COERCE RECURSIVE CHILD (SumNode double-retain fix):
    // When a recursive child value `v` has a type that is NOT directly sum-type-eligible (e.g.
    // `Union([...with Named("Ast") children...])` — an intermediate form the monomorphizer may
    // produce when one level of Named alias is expanded), but the `slot_ty` IS sum-type-eligible,
    // `type_repr_differs` detects a repr change and a Coerce instruction is emitted. Codegen's
    // `compile_ir_coerce` for this cross-SumNode-boundary case calls `sumnode_project_from_boxed`
    // (pfb) → the pfb_kp or pfb_proj path — BOTH of which already provide +1 for the SumNode slot.
    //
    // In this case `t_coerced` (the SumNode* from pfb) is NOT registered owned (the Coerce
    // instruction does not register its result), but `t_raw` (the pre-Coerce value, e.g. a
    // TaggedVal* from a CloneBox) IS owned in scope. The scope-exit Release of `t_raw` emits
    // `lin_tagged_release` which decrements the inner SumNode once — exactly cancelling the
    // `lin_tagged_clone`'s +1. Pfb's +1 then accounts for the BinOp.right slot ownership.
    //
    // Emitting an ADDITIONAL `Retain` via `transfer_into_container` adds a second +1 that is
    // never balanced → SumNode leak (one per BinOp construction). SKIP the Retain by checking:
    //   `t_raw IS owned` (a CloneBox/fresh source) AND `t_coerced != t_raw` (a Coerce fired).
    //
    // By contrast, for a BORROWED param child (e.g. `"left": left`):
    //   `t_raw NOT owned` AND `t_coerced == t_raw` (no Coerce, same repr) → Retain STILL fires.
    // For a FRESH literal child (nested SumNode literal, `try_lower_sum_literal` path):
    //   `t_raw IS owned` AND `t_coerced == t_raw` (no Coerce, already SumNode*) → Transfer.
    // A nullable child: when a conversion fired (a variant record / boxed value PROJECTED into
    // `S | Null`), the projection is a fresh +1 that `coerce_to_slot_type_owning_bind` registered
    // for this scope — MOVE it into the node (the scope would otherwise free the slot's node). The
    // raw source keeps its own registration. Same pointer (no conversion): the standard
    // container-insert rule (transfer a fresh value, retain a borrowed one).
    for (t_coerced, src, t_raw) in &nullable_children {
        if t_coerced != t_raw {
            if builder.is_owned_in_scope(*t_coerced) {
                builder.unregister_owned_once(*t_coerced);
            } else {
                builder.emit(Instruction::Retain { val: *t_coerced, ty: nullable_sum_slot_ty(slot_ty) });
            }
        } else {
            builder.transfer_into_container(*t_coerced, src, true);
        }
    }
    for (t_coerced, src, t_raw) in &recursive_children {
        let raw_owned = builder.is_owned_in_scope(*t_raw);
        let coerce_fired = t_coerced != t_raw;
        let pfb_provides_plus1 = coerce_fired && raw_owned;
        // The coerced child is a fresh +1 projection that `coerce_to_slot_type_owning_bind`
        // REGISTERED for this scope (e.g. a sealed variant record `Num` projected into the sum's
        // child slot): MOVE that +1 into the node instead of leaving the scope to release it (a
        // double-release of the child; #204).
        if coerce_fired && builder.is_owned_in_scope(*t_coerced) {
            builder.unregister_owned_once(*t_coerced);
            continue;
        }
        if !pfb_provides_plus1 {
            builder.transfer_into_container(*t_coerced, src, true);
        }
        // When pfb_provides_plus1 is true: skip — pfb (+1) + scope-exit tagged_release (-1 on
        // inner SumNode) net to exactly +1 for the slot ownership. No extra Retain needed.
    }
    builder.register_owned(dst, slot_ty.clone());
    Some(dst)
}

/// True when the variant field type `fty` of an eligible sum is a NULLABLE RECORD slot (ADR-101):
/// `P | Null` with `P` a sealed record, or `Named(n) | Null` naming a variant record's own alias
/// (not the sum's recursive self-name, which is a nullable SUM child slot).
pub(crate) fn is_sum_nullable_record_slot(fty: &Type, self_name: Option<&str>) -> bool {
    if crate::repr::nullable_sealed_record(fty).is_some() {
        return true;
    }
    Type::nullable_named_name(fty).is_some_and(|n| Some(n.as_str()) != self_name)
}

/// The `S | Null` type of a nullable child slot of the eligible sum `sum_ty` (ADR-100): the
/// flattened `Union([V1, …, Vn, Null])` the checker produces for `S | Null`.
pub(crate) fn nullable_sum_slot_ty(sum_ty: &Type) -> Type {
    match sum_ty {
        Type::Union(vs) => {
            let mut ms = vs.clone();
            ms.push(Type::Null);
            Type::Union(ms)
        }
        other => Type::Union(vec![other.clone(), Type::Null]),
    }
}

/// True when `from` and `to` are BOTH UNSEALED OBJECTS with DIFFERENT field sets
/// (D3b anon-slot widen): both are physically `LinObject*` but different shapes — the
/// source is WIDER (or merely different) and the slot must project-copy to sever sharing.
/// Only fires for a genuine field mismatch; exact-shape pass-through is a no-op.
///
/// EXCEPTION (`!tf.is_empty()`): an EMPTY target `{}` is the OPEN/top object type, not a closed
/// zero-field record. Coercing into it is a WIDEN ("any object"), so the source must pass through
/// keeping ALL its dynamic fields — never project-copy to a 0-field object. Without this guard a
/// value flowing into a `{}`-typed slot (e.g. a `{}[]` element, the factory-of-counters pattern)
/// is stripped to an empty `LinObject` → every field reads `Null` (scalar) or a garbage pointer
/// (Function field → segfault on call). Regression: `test_var_cell_escaping_via_object_in_loop_body`.
pub(crate) fn anon_object_slot_repr_differs(from: &Type, to: &Type) -> bool {
    let got = super::conv::anon_object(from, to);
    super::conv::trace_query("anon_object", got);
    got.is_some()
}

/// A BOXED union value (e.g. `if c then { .. } else null`, whose branches build a boxed map)
/// coerced into a `T | Null` sealed-record slot: codegen's `nr_proj` PROJECTS it into a FRESH +1
/// packed struct (null on the null path; release is null-safe). The source box keeps its own
/// owner, so nothing else reclaims the projection -- it leaked ~one record per evaluation (#123).
/// Register it for scope-exit release. No-op when `coerced` is not such a fresh projection: a
/// `T | Null` / `Named | Null` source is a raw pointer that codegen forwards unchanged
/// (`nr_like_src` identity), so registering it would double-release.
pub(crate) fn is_fresh_nr_projection(value_ty: &Type, slot_ty: &Type) -> bool {
    if is_fresh_ns_projection(value_ty, slot_ty) {
        return true;
    }
    // A `Named("T") | Null` slot (self-recursive record, #181): codegen projects a boxed source into
    // a fresh sealed child, or (for a record that is not sealable) clones the box -- either way a
    // fresh +1.
    if crate::repr::is_named_nullable_union(slot_ty)
        && matches!(value_ty, Type::Union(_) | Type::TypeVar(_))
        && !is_nullable_sealed_record(value_ty)
        && !crate::repr::is_named_nullable_union(value_ty)
        && !crate::repr::sum_type_eligible(value_ty)
        && !is_nullable_sum(value_ty)
    {
        return true;
    }
    // Stage 7: a sealed record whose layout differs from the destination record's (width subtyping, a
    // literal that omitted nullable fields) is re-projected into a fresh struct.
    if is_nullable_sealed_record(slot_ty)
        && is_sealed_scalar_repr(value_ty)
        && matches!(super::conv::boundary(value_ty, slot_ty), Some(super::conv::ConvKind::NullableRecordProject))
    {
        return true;
    }
    // A nullable record of another layout (`PtR | Null` into `Pt | Null`: reordered or narrower) is
    // re-projected into a fresh struct (or stays null), never the source pointer (#490).
    if matches!(super::conv::boundary(value_ty, slot_ty), Some(super::conv::ConvKind::NullableRecordReproject)) {
        return true;
    }
    // Stage 7: an UNSEALED object (a map: `{}`, or a literal that did not adopt the expected sealed
    // type) into a `T | Null` record slot is projected into a fresh packed struct as well.
    if is_nullable_sealed_record(slot_ty) && matches!(value_ty, Type::Object { sealed: false, .. }) {
        return true;
    }
    is_nullable_sealed_record(slot_ty)
        // Only a genuinely BOXED source (Json wildcard / a multi-member union). A bare `Named(..)`
        // (e.g. a `match x is n` narrowing of a self-recursive record) is physically the raw
        // sealed pointer, which codegen forwards unchanged (`nr_like_src` / reverse branch) --
        // `is_union_ty` is true for it, so it must be excluded explicitly.
        && matches!(value_ty, Type::Union(_) | Type::TypeVar(_))
        && !is_nullable_sealed_record(value_ty)
        && !crate::repr::is_named_nullable_union(value_ty)
        && !crate::repr::sum_type_eligible(value_ty)
}

/// ADR-099: a value coerced INTO a `S | Null` slot from anything that is not already a raw
/// `*SumNode` (a boxed union / Json, a variant record) is a FRESH +1 projection (or null).
pub(crate) fn is_fresh_ns_projection(value_ty: &Type, slot_ty: &Type) -> bool {
    is_nullable_sum(slot_ty) && type_repr_differs(value_ty, slot_ty)
}

/// ADR-099: a `S | Null` value coerced OUT to a boxed (union / Json) slot is boxed into a FRESH
/// +1 materialized map (or the null box), independent of the source node.
pub(crate) fn is_fresh_ns_box(value_ty: &Type, slot_ty: &Type) -> bool {
    is_nullable_sum(value_ty) && is_union_ty(slot_ty)
}

/// Returns true when `coerced` was registered owned: the scope then releases it in full, so a
/// caller must NOT also `FreeBoxShell` it (a double free of the shell).
pub(crate) fn register_nr_projection(t: Temp, coerced: Temp, value_ty: &Type, slot_ty: &Type, builder: &mut FuncBuilder) -> bool {
    if coerced != t && (is_fresh_ns_projection(value_ty, slot_ty) || is_fresh_ns_box(value_ty, slot_ty)) {
        builder.register_owned(coerced, slot_ty.clone());
        return true;
    }
    if coerced != t && (is_fresh_nr_projection(value_ty, slot_ty) || is_fresh_nr_box(value_ty, slot_ty)) {
        builder.register_owned(coerced, slot_ty.clone());
        return true;
    }
    false
}

/// A boxed union / Json value (e.g. a `lin_array_slice_dyn` result) coerced into a packed
/// sealed-record ARRAY slot is PROJECTED by `sealed_array_project_owned` into a fresh +1 array
/// independent of the source box. When the result is then stored (retained) into a cell / global,
/// that projection's own +1 must be reclaimed: register it for scope-exit release (#273: `sliding`
/// leaked one packed array per call). Returns true when registered.
pub(crate) fn register_sealed_array_projection(t: Temp, coerced: Temp, value_ty: &Type, slot_ty: &Type, builder: &mut FuncBuilder) -> bool {
    if coerced != t && is_sealed_scalar_array(slot_ty) && is_union_ty(value_ty) && !is_sealed_scalar_array(value_ty) {
        builder.register_owned(coerced, slot_ty.clone());
        return true;
    }
    false
}

/// A raw nullable record (`P | Null`, resolved) coerced into a BOXED union / Json slot: codegen's
/// `box_nullable_record` builds a FRESH +1 box (`lin_box_record` retains the struct; null is the
/// null box), independent of the source. Nothing else reclaims it (a borrowed field read printed
/// or passed to a Json param leaked one box + struct reference per evaluation).
pub(crate) fn is_fresh_nr_box(value_ty: &Type, slot_ty: &Type) -> bool {
    is_nullable_sealed_record(value_ty)
        && is_union_ty(slot_ty)
        && !matches!(slot_ty, Type::Named(_))
        && !crate::repr::is_named_nullable_union(slot_ty)
}


/// Coerce a value into a (plain, non-cell) local/global SLOT the binding will OWN, transferring
/// ownership of any transient coercion box into the scope's owned set so scope-exit reclaims it.
///
/// This is the BINDING analogue of `coerce_and_own_store` (the CELL/global case, which clones the
/// box and frees the transient shell). Here the binding does NOT clone — the box IS the value the
/// slot holds — so the scope must OWN the box itself.
///
/// The leak this fixes: when `coerce_to_slot_type` boxes a CONCRETE heap value (`is_rc_type`
/// true: Str/Array/FixedArray/Object/Iterator) into a UNION slot, it emits a `Coerce`
/// (`lin_box_object`/`lin_box_array`/`lin_box_str`) producing a fresh 16-byte `TaggedVal*` shell
/// `b` that wraps the raw inner WITHOUT bumping the inner's rc, and registers NOTHING for `b`.
/// `lower_expr` already `register_owned`'d the raw inner (a fresh alloc, or a retained read).
/// Scope-exit then releases the raw inner (rc 1→0, frees it) but orphans `b`'s shell → 16 B leak.
///
/// Fix: the box `b` becomes the owned union representation. `register_owned(b, slot_ty)` so
/// scope-exit releases it via `lin_tagged_release` — which frees BOTH the shell AND drops the
/// inner's rc — and `unregister_owned(raw)` so the inner's single +1 transfers INTO the box
/// (otherwise scope-exit would also release the inner → double-free). Exactly mirrors the
/// `coerce_if_branch` "concrete value boxed to union" case (the box owns its inner via the kept
/// raw temp) and `transfer_into_container`'s fresh-alloc unregister.
///
/// No-op (delegates to `coerce_to_slot_type` only) when: representations match (no box made), the
/// slot is not a union (e.g. sealed-scalar element coercion — the only other caller of
/// `lower_value_into_slot`), or the value is already a union (the box is a clone/forward handled
/// elsewhere) or non-rc (scalar→union boxing carries no inner heap payload to balance — the cached
/// scalar box has nothing to release, and the raw scalar is not registered owned anyway).
pub(crate) fn coerce_to_slot_type_owning_bind(t: Temp, value_ty: &Type, slot_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    // Box-transfer ownership fact (whether widening this concrete-rc value into the union slot makes
    // a fresh box that takes over the source's inner +1 — so the lowerer must MOVE that reference)
    // lives in the ownership authority; `type_repr_differs` is the lower-only repr predicate it
    // requires, passed in. Distinct from `box_shell_reclaim` (the cell/global clone case) by the
    // `is_rc_type(value)` conjunct it folds in — see `bound_box_moves_inner`.
    let made_fresh_box = crate::ownership_verify::bound_box_moves_inner(
        value_ty,
        slot_ty,
        type_repr_differs(value_ty, slot_ty),
    );
    // A flat scalar array kind/width change (e.g. UInt8[] → Int32[]) MATERIALIZES a fresh,
    // independent +1-owned buffer (codegen's `flat_array_widen`) — the source array keeps its own
    // reference (released by its own scope). Unlike the union-box case the source is NOT consumed,
    // so leave `t` registered; just register the fresh result so the binding's scope releases it.
    let made_fresh_array = flat_scalar_array_repr_differs(value_ty, slot_ty);
    // A BOXED-element array (a combinator result `pts.map(...)` whose lambda returns an unsealed
    // object literal, runtime repr = `Object[]` of boxed `LinObject`s) bound to a packed
    // sealed-scalar-array slot (`Pt[]`). `type_repr_differs`'s new sealed-array arm emits a `Coerce`
    // whose codegen `sealed_array_project_owned` PROJECTS the boxed array into a FRESH +1-owned packed
    // 0xFE buffer (rebuild branch — the source is genuinely boxed, never keep-packed here because a
    // keep-packed source would be a bare Json/union caught by the union arm, not an
    // `Array(boxed-element)`). Like the flat-array widen, the source array (`t`) is NOT consumed and
    // keeps its own +1 (released by its own scope); register the fresh packed result so the binding's
    // scope releases it. Mirrors the explicit-`TypedExpr::Coerce` sealed-array arm (lower_expr ~3337).
    let sealed_array_reprojected =
        param_elem_is_boxed_repr(value_ty) && is_sealed_scalar_array(slot_ty);
    // A KEEP-PACKED sealed array (P[]) boxed into a union/AnyVal slot: codegen's `lin_box_array`
    // produces a 16-byte shell that BORROWS the source pointer (no rc bump). The source (`t`) is
    // already registered owned and will be released separately. The box shell must be freed via
    // FreeBoxShell only — NOT lin_tagged_release (which would also release the inner, causing a
    // spurious extra release → double-free). Register the box for shell-only reclaim.
    let keep_packed_arr_shell = made_fresh_box && is_sealed_scalar_array(value_ty);
    // A KEEP-PACKED sealed record (P) boxed into a union/AnyVal slot: codegen's `lin_box_record`
    // RETAINS the inner (+1), so the box is truly owned (shell + inner retain). The source (`t`)
    // keeps all its own registrations (alloc rc + own_for_read retain); the box adds one MORE owned
    // reference that must be released via lin_tagged_release (decrement inner + free shell).
    // Do NOT unregister_owned(t) — the source's registrations still balance its references.
    let keep_packed_rec_owned = made_fresh_box && (is_sealed_scalar_repr(value_ty) || is_nullable_sum(value_ty));
    let coerced = coerce_to_slot_type(t, value_ty, slot_ty, builder);
    // Did this site register `coerced` as a fresh owned result (or box shell)? Cross-checked against
    // the conversion table's ownership under `LIN_CONV_DRIFT` (`conv::ownership_drift_check`).
    let mut registered_fresh = false;
    if sealed_array_reprojected {
        // The reproject builds a new packed buffer that does NOT consume the source: the source
        // array (`t`) keeps its own +1 (released by its own scope), so register only the fresh
        // result for scope-exit release.
        if coerced != t {
            builder.register_owned(coerced, slot_ty.clone());
            registered_fresh = true;
        }
    } else if keep_packed_arr_shell {
        // Shell-only box: the source (`t`) remains registered; only free the box shell at scope exit.
        if coerced != t {
            builder.register_box_shell(coerced);
            registered_fresh = true;
        }
    } else if keep_packed_rec_owned {
        // Owned box (lin_box_record retains): register for full lin_tagged_release; source stays registered.
        if coerced != t {
            builder.register_owned(coerced, slot_ty.clone());
            registered_fresh = true;
        }
    } else if made_fresh_box {
        // The box now owns the inner's +1; the scope releases the box (freeing shell + inner). Drop only
        // the MOST RECENT registration of the source: a read of a named binding holds the binding's own
        // registration (its creation +1) under the read's retain, and removing every registration would
        // lose the binding's release (one closure leaked per `val u: A | F = g`, #437).
        builder.unregister_owned_once(t);
        builder.register_owned(coerced, slot_ty.clone());
        registered_fresh = true;
    } else if made_fresh_array && coerced != t {
        builder.register_owned(coerced, slot_ty.clone());
        registered_fresh = true;
    } else if coerced != t
        && crate::repr::sum_type_eligible(value_ty)
        && !crate::repr::sum_type_eligible(slot_ty)
        && is_union_ty(slot_ty)
    {
        // `*SumNode` bound into a non-sum union slot (`val o: Ex | Null = e`): codegen MATERIALIZES a
        // fresh independent boxed map; the source node keeps its own scope. Own the box (#159).
        builder.register_owned(coerced, slot_ty.clone());
        registered_fresh = true;
    } else if coerced != t
        && is_sealed_scalar_repr(value_ty)
        && matches!(slot_ty, Type::Object { .. })
        && !is_sealed_scalar_repr(slot_ty)
    {
        // A packed sealed record bound to a BOXED-object slot (a record type with a non-sealable
        // field, e.g. `{ v: Int32, n: Int32 | Null }`): codegen MATERIALIZES a fresh independent
        // `LinMap` (+1); the source keeps its own scope. Own the map or it leaks (#250).
        builder.register_owned(coerced, slot_ty.clone());
        registered_fresh = true;
    } else if coerced != t
        && crate::repr::sum_type_eligible(slot_ty)
    {
        // A value bound into a sum slot through a re-projection: a `*SumNode` of a DIFFERENT node
        // layout, or a boxed union whose payload is not yet packable (e.g. a generic
        // `Result<Int32, ?E>` call result bound as `Result<Int32, String>`). Codegen builds a fresh
        // independent `*SumNode` (+1); the source keeps its own scope. Own the projection or it leaks one node per evaluation (found by the conversion
        // table's ownership cross-check: `SumReproject` is `Fresh`).
        builder.register_owned(coerced, slot_ty.clone());
        registered_fresh = true;
    } else {
        registered_fresh = register_nr_projection(t, coerced, value_ty, slot_ty, builder);
        // The conversion table is the authority for what a conversion's result owns
        // (`conv::convert(..).result`). Any conversion it calls `Fresh` that no branch above
        // registered (a boxed value projected into a sealed record, a nullable record re-laid-out,
        // an unsealed object projected into a record: each builds an independent +1) would leak one
        // allocation per evaluation; own it. The source keeps its own scope.
        if !registered_fresh
            && coerced != t
            && crate::lower::conv::convert(value_ty, slot_ty)
                .is_some_and(|p| p.result == crate::lower::conv::Ownership::Fresh)
        {
            builder.register_owned(coerced, slot_ty.clone());
            registered_fresh = true;
        }
    }
    super::conv::ownership_drift_check(value_ty, slot_ty, coerced != t, registered_fresh);
    coerced
}

/// Coerce a value temp to a slot's declared type when their runtime representations
/// differ (box concrete → union, or unbox union → concrete). Returns the (possibly new)
/// temp; a no-op when representations match.
pub(crate) fn coerce_to_slot_type(t: Temp, value_ty: &Type, slot_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    // A `Null`-typed value PRODUCED by an instruction (a call returning `Null`, a narrowed read) flowing into a
    // `S | Null` / `R | Null` slot: the slot's physical form is a raw nullable pointer, so widen it explicitly (the
    // conversion yields the null pointer) rather than letting the merge join a boxed-`Null` producer with the nullable
    // class (#470). A `Const Null` already inherits the slot's class and needs no coerce.
    let null_into_nullable_ptr = matches!(value_ty, Type::Null)
        && (is_nullable_sum(slot_ty) || is_nullable_sealed_record(slot_ty))
        && !builder.is_const_def(t);
    if null_into_nullable_ptr
        || type_repr_differs(value_ty, slot_ty)
        || scalar_numeric_repr_differs(value_ty, slot_ty)
        || int_width_repr_differs(value_ty, slot_ty)
        || flat_scalar_array_repr_differs(value_ty, slot_ty)
    {
        let dst = builder.alloc_temp(slot_ty.clone());
        builder.emit(Instruction::Coerce {
            dst, src: t, from_ty: value_ty.clone(), to_ty: slot_ty.clone(),
        });
        dst
    } else {
        t
    }
}

/// `coerce_to_slot_type`, plus an explicit `Coerce` between two DIFFERENT numeric scalar types
/// even when the conversion is a no-op at the machine level (`UInt32` -> `Int32`: same bit width,
/// different signedness). Used where a value joins a phi/slot of a fixed scalar type, so the
/// merged class holds one scalar repr instead of leaving the difference to codegen's implicit
/// widening (#299).
pub(crate) fn coerce_scalar_exact(t: Temp, value_ty: &Type, slot_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    if value_ty != slot_ty && value_ty.is_numeric() && slot_ty.is_numeric() {
        let dst = builder.alloc_temp(slot_ty.clone());
        builder.emit(Instruction::Coerce {
            dst, src: t, from_ty: value_ty.clone(), to_ty: slot_ty.clone(),
        });
        return dst;
    }
    coerce_to_slot_type(t, value_ty, slot_ty, builder)
}

/// Coerce one branch of an `if` (used as a value) to the merge's result representation, producing
/// a result the merge OWNS independently. Returns `(merge_value, keep_set, owns_plus_one)`:
/// `keep_set` lists temps the branch scope must NOT release; `owns_plus_one` is true when
/// `merge_value` carries an independent +1 reference (so the merge must register+release it).
///
/// Two use-after-free hazards drive this, both for the `if isFailure(r) then r else …`
/// propagation idiom where `r` is an owned local (`val r = deep()`) whose +1 lives in the
/// ENCLOSING (function-body) scope — not the branch scope:
///
/// 1. UNBOX to a CONCRETE merge type. A plain `Coerce` (union → concrete) yields the box's
///    INTERIOR pointer with NO new reference, so the concrete value ALIASES the box's inner
///    payload. The merge releases it once; meanwhile the enclosing scope releases `r`'s box —
///    freeing the very payload the result aliases.
/// 2. A UNION merge value that aliases `r`'s box. The merge phi just forwards `r`'s box; the
///    enclosing scope releases `r` BEFORE the function-return clone (or any later use) runs,
///    so the forwarded box dangles.
///
/// Fix in both cases: take an INDEPENDENT reference. For (1), `CloneBox` then unbox the clone
/// then free the clone's shell — the concrete result owns a +1 inner. For (2), `CloneBox` a
/// branch value that is NOT owned by the branch's own scope (a `val`-local read, a param, a
/// projection) into a fresh +1 box. A value already owned by the CURRENT branch scope (a fresh
/// allocation / call result) just transfers its +1. A concrete value boxed to union transfers
/// via the kept raw temp.
pub(crate) fn coerce_if_branch(
    raw: Temp,
    value_ty: &Type,
    result_type: &Type,
    builder: &mut FuncBuilder,
) -> (Temp, Vec<Temp>, bool) {
    // (1) Unbox a union/Json value to a CONCRETE rc merge representation: take an independent
    // reference via clone-then-unbox so the merge result does not alias a payload freed by the
    // source box's own owner.
    if is_union_ty(value_ty) && !is_union_ty(result_type) && is_rc_type(result_type) {
        let cloned = builder.alloc_temp(value_ty.clone());
        builder.emit(Instruction::CloneBox { dst: cloned, src: raw, ty: value_ty.clone() });
        let unboxed = builder.alloc_temp(result_type.clone());
        builder.emit(Instruction::Coerce {
            dst: unboxed, src: cloned, from_ty: value_ty.clone(), to_ty: result_type.clone(),
        });
        // The clone's inner payload (+1) now lives on as `unboxed`; reclaim the clone's
        // 16-byte box shell (the inner survives). `raw` (the source box) is left to its own
        // owner — do not keep it. The merge owns `unboxed` (+1 concrete rc).
        builder.emit(Instruction::FreeBoxShell { val: cloned });
        return (unboxed, vec![unboxed], true);
    }
    // ADR-099 `S | Null` merge result (a raw nullable `*SumNode`). A `*SumNode` / `S | Null` branch
    // value is the same pointer: transfer its +1 when the branch scope owns it, else retain so the
    // merge owns an independent reference. `null` carries nothing. Anything else (a boxed union, a
    // variant record) is projected into a fresh +1 node.
    if is_nullable_sum(result_type) {
        if matches!(value_ty, Type::Null) {
            // The null pointer: releasing it is a no-op, so the merge may own it uniformly with
            // the other branch (an `if c then e else null` merge must stay registered).
            let v = coerce_to_slot_type(raw, value_ty, result_type, builder);
            return (v, vec![v, raw], true);
        }
        if !type_repr_differs(value_ty, result_type) {
            if builder.is_owned_in_current_scope(raw) {
                return (raw, vec![raw], true);
            }
            builder.emit(Instruction::Retain { val: raw, ty: result_type.clone() });
            return (raw, vec![raw], true);
        }
        let converted = coerce_to_slot_type(raw, value_ty, result_type, builder);
        return (converted, vec![converted], true);
    }
    // `R | Null` merge result (R a sealed record; a raw nullable struct pointer, ADR-095). Same
    // convention as the nullable-sum arm above: the merge owns exactly one independent reference.
    // A branch value that is a +1 owned by this branch scope transfers it; a borrowed one is
    // retained; `null` carries nothing (release is null-safe); a value needing a re-layout is a
    // fresh projection. Falling through to the concrete-merge arm reported `owned = false`
    // (`is_rc_type` excludes nullable records), orphaning the branch's +1: one record leaked per
    // evaluation (#290, `val v: P | Null = if c then x else x`).
    if is_nullable_sealed_record(result_type) {
        if matches!(value_ty, Type::Null) {
            let v = coerce_to_slot_type(raw, value_ty, result_type, builder);
            // A `Null`-narrowed READ of a nullable record (`if v == null then v else v`) is null at runtime, but the other arm
            // carries a +1: take the same (null-safe, no-op) reference here so both phi operands hold one and the merge's single
            // release is balanced on every path (the exact verifier saw a borrowed parameter against an owned value)
            if !builder.is_const_def(v) && !builder.is_owned_in_current_scope(v) {
                builder.emit(Instruction::Retain { val: v, ty: result_type.clone() });
            }
            return (v, vec![v, raw], true);
        }
        if !type_repr_differs(value_ty, result_type) {
            // A PACKED record flowing into the `R | Null` merge is the same pointer, but it must go
            // through an explicit identity Coerce: the producer's repr (PackedStruct) and the merge's
            // (NullableRecord) are different carry classes (an un-annotated `if c then { .. } else null`).
            let src = if is_sealed_scalar_repr(value_ty) {
                let d = builder.alloc_temp(result_type.clone());
                builder.emit(Instruction::Coerce { dst: d, src: raw, from_ty: value_ty.clone(), to_ty: result_type.clone() });
                d
            } else {
                raw
            };
            if builder.is_owned_in_current_scope(raw) {
                return (src, vec![raw, src], true);
            }
            builder.emit(Instruction::Retain { val: src, ty: result_type.clone() });
            return (src, vec![src], true);
        }
    }
    // ADR-099: a `S | Null` value merging into a wider BOXED union (`if f then e else "none"`) is
    // boxed into an INDEPENDENT fresh +1 copy (`box_nullable_sumnode`): the merge owns the box,
    // the raw node stays with (and is released by) its own scope.
    if is_nullable_sum(value_ty) && is_union_ty(result_type) {
        let converted = coerce_to_slot_type(raw, value_ty, result_type, builder);
        return (converted, vec![converted], true);
    }
    // A sum-typed value (physically a `*SumNode`) merging into a non-sum union result (e.g. an
    // inner `Shape` if-result flowing into a `Shape | Null` merge) is a representation change:
    // materialize it explicitly. Forwarding it as a union would put a SumNode and a boxed value in
    // one phi carry class. The coerce result is a fresh +1 owned by the merge; the source stays
    // with its own scope.
    if crate::repr::sum_type_eligible(value_ty)
        && !crate::repr::sum_type_eligible(result_type)
        && is_union_ty(result_type)
    {
        let converted = coerce_to_slot_type(raw, value_ty, result_type, builder);
        return (converted, vec![converted], true);
    }
    // A BOXED union (a generic call result, `Result<Int32, ?E>`) merging into an eligible SUM result
    // (`Result<Int32, String>`): the sum merge is physically a `*SumNode`, so the branch value must be
    // re-projected (`ConvKind::SumReproject`, result `Fresh`). Forwarding the box (the union rule
    // below, `is_union_ty(sum)` is true) put a boxed value and a `*SumNode` in one phi carry class,
    // which resolved `Boxed` while consumers read it as a SumNode (#302). The projection is an
    // independent +1 the merge owns; the source box stays with its branch scope.
    if crate::repr::sum_type_eligible(result_type)
        && !crate::repr::sum_type_eligible(value_ty)
        && !matches!(value_ty, Type::Null)
        && type_repr_differs(value_ty, result_type)
    {
        let converted = coerce_to_slot_type(raw, value_ty, result_type, builder);
        return (converted, vec![converted], true);
    }
    // (2) Union merge value. Ensure it is an independently-owned +1 box.
    if is_union_ty(result_type) {
        if is_union_ty(value_ty) {
            if builder.is_owned_in_current_scope(raw) {
                // Fresh in this branch (a call result / allocation owned by the branch scope):
                // transfer its +1 to the merge. Keep it across the branch pop.
                return (raw, vec![raw], true);
            }
            // Borrowed (a `val`-local read like `r`, a param, a projection): clone into a fresh
            // +1 box so an enclosing release of the source box cannot free what the merge holds.
            let cloned = builder.alloc_temp(value_ty.clone());
            builder.emit(Instruction::CloneBox { dst: cloned, src: raw, ty: value_ty.clone() });
            return (cloned, vec![cloned], true);
        }
        // Concrete value boxed to union: the fresh box owns its inner (the kept raw transfers
        // its +1 into the box). The merge owns the box.
        let boxed = coerce_to_slot_type(raw, value_ty, result_type, builder);
        // A SEALED record is boxed by `lin_box_record` (which RETAINS the struct) or materialised into a fresh map: either way the
        // box owns an independent reference and the branch's own reference to the record stays the branch scope's to release
        // (keeping `raw` leaked one record per evaluation, #370 `Int32 | Error`). The borrowing boxers (`lin_box_str`, ...) take
        // no reference, so there the raw's +1 is what the box carries.
        if is_sealed_scalar_repr(value_ty) {
            return (boxed, vec![boxed], true);
        }
        // A nullable sealed record (`R | Null`, a raw nullable struct pointer) is boxed the same way
        // (`NullableRecordBox`, `box_nullable_record` -> the retaining `lin_box_record`, a fresh +1 in
        // the conversion table): the branch keeps its own reference to release (keeping `raw` leaked
        // a `NodeR | Null` call result per evaluation of `if c then head["next"] else mkN(i)`, #523).
        if is_nullable_sealed_record(value_ty) && boxed != raw {
            return (boxed, vec![boxed], true);
        }
        return (boxed, vec![boxed, raw], true);
    }
    // Concrete merge, concrete branch (or scalar unbox): the existing coercion, no extra
    // ownership. Keep BOTH the value and the raw pre-coercion temp — a box (e.g. lin_box_object)
    // shares the underlying pointer, so releasing the raw would free what the kept box wraps.
    //
    // RC OWNERSHIP: for heap result types (String/Array/Object) the branch may contain a retained
    // read of the raw value (e.g. a narrowed-union LocalGet emits Coerce+Retain+register_owned in
    // the branch scope). That Retain is kept by `pop_scope_releasing_keep` but NOT re-registered in
    // the parent scope when `owned=false` — the +1 is orphaned, causing an RC leak that inflates to
    // u32 overflow under high-iteration workloads (RAPTOR queue-factory: malloc_consolidate error).
    // Fix: return `owned=true` for RC result types so `lower_if` calls `register_owned(result_dst)`
    // in the enclosing scope, balancing the branch's kept Retain via the normal scope-exit Release.
    // Scalar result types (Bool/Int/Float/Null) are unaffected: `needs_owning` guards register_owned.
    let val = coerce_to_slot_type(raw, value_ty, result_type, builder);
    (val, vec![val, raw], is_rc_type(result_type))
}

pub(crate) fn const_type(c: &Const) -> Type {
    match c {
        Const::Int(_, t) => t.clone(),
        Const::Float(_, t) => t.clone(),
        Const::Bool(_) => Type::Bool,
        Const::Null => Type::Null,
        Const::Str(_) => Type::Str,
    }
}

/// #154: a FRESH array literal that flows directly into a dynamic (`AnyVal`) slot has no typed
/// alias, so it is rebuilt as a TAGGED `AnyVal[]` instead of a flat scalar array, and a later
/// dynamic non-number store (`j[0] = "s"`) just works. Looks through block / if / match tails and
/// nested literals. Only literals made purely of scalar elements (or nested such literals) are
/// retagged; anything else (functions, streams, strings, records, spreads, existing variables) is
/// left exactly as it was, so behaviour matches the un-retagged lowering.
pub(crate) fn retag_fresh_literal_for_anyval(expr: &TypedExpr) -> Option<TypedExpr> {
    let any_arr = Type::Array(Box::new(Type::TypeVar(u32::MAX)));
    match expr {
        TypedExpr::MakeArray { elements, spreads, span, ty } if spreads.is_empty() && !elements.is_empty() => {
            let orig_elem = match ty { Type::Array(i) => (**i).clone(), _ => return None };
            let mut out = Vec::with_capacity(elements.len());
            for e in elements {
                let t = e.ty();
                if t.is_numeric() || matches!(t, Type::Bool) {
                    // Mixed numerics (`[1, 2.5]`) are unified to one width by the flat array; keep
                    // that behaviour by only retagging when every element already has the array's
                    // element type (otherwise leave the literal as inferred).
                    if t != orig_elem {
                        return None;
                    }
                    out.push(e.clone());
                } else {
                    out.push(retag_fresh_literal_for_anyval(e)?);
                }
            }
            Some(TypedExpr::MakeArray { elements: out, spreads: vec![], ty: any_arr, span: *span })
        }
        TypedExpr::Block { stmts, expr: tail, span, .. } => {
            let t = retag_fresh_literal_for_anyval(tail)?;
            Some(TypedExpr::Block { stmts: stmts.clone(), expr: Box::new(t), ty: any_arr, span: *span })
        }
        TypedExpr::If { cond, then_br, else_br, span, .. } => {
            let t = retag_fresh_literal_for_anyval(then_br)?;
            let e = retag_fresh_literal_for_anyval(else_br)?;
            Some(TypedExpr::If { cond: cond.clone(), then_br: Box::new(t), else_br: Box::new(e), result_type: any_arr, span: *span })
        }
        TypedExpr::Match { scrutinee, arms, span, .. } => {
            let mut new_arms = Vec::with_capacity(arms.len());
            for a in arms {
                let mut a2 = a.clone();
                a2.body = retag_fresh_literal_for_anyval(&a.body)?;
                new_arms.push(a2);
            }
            Some(TypedExpr::Match { scrutinee: scrutinee.clone(), arms: new_arms, result_type: any_arr, span: *span })
        }
        _ => None,
    }
}

/// #154: an object literal coerced to a record type whose field is `AnyVal` (or `AnyVal[]`): retag
/// each such field's fresh scalar array literal so it is built tagged. Returns `None` when nothing
/// changes.
pub(crate) fn retag_object_literal_fields(expr: &TypedExpr, to: &Type) -> Option<TypedExpr> {
    let (TypedExpr::MakeObject { fields, spreads, computed_fields, order, ty, span }, Type::Object { fields: tf, .. }) = (expr, to) else {
        return None;
    };
    let mut changed = false;
    let mut new_ty = ty.clone();
    let mut new_fields = Vec::with_capacity(fields.len());
    for (k, v) in fields {
        let slot_any = tf.get(k).is_some_and(|t| t.is_any_val() || matches!(t, Type::Array(i) if i.is_any_val()));
        match slot_any.then(|| retag_fresh_literal_for_anyval(v)).flatten() {
            Some(re) => {
                changed = true;
                if let Type::Object { fields: nf, .. } = &mut new_ty {
                    nf.insert(k.clone(), re.ty());
                }
                new_fields.push((k.clone(), re));
            }
            None => new_fields.push((k.clone(), v.clone())),
        }
    }
    if !changed {
        return None;
    }
    Some(TypedExpr::MakeObject {
        fields: new_fields,
        spreads: spreads.clone(),
        computed_fields: computed_fields.clone(),
        order: order.clone(),
        ty: new_ty,
        span: *span,
    })
}
