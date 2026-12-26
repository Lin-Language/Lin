use super::*;
use lin_check::typed_ir::ObjEntry;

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
        TypedExpr::Is { expr, .. } => recur(expr, in_branch, owning_vars, out),
        TypedExpr::Return { value, .. } => recur(value, in_branch, owning_vars, out),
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
        TypedExpr::Is { expr, .. } => {
            collect_mutable_capture_slots_expr(expr, out);
        }
        TypedExpr::Return { value, .. } => collect_mutable_capture_slots_expr(value, out),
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

/// A type stored at runtime as a TaggedVal* pointer (AnyVal/union/dynamic).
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

/// True iff `ty` is `S | Null` where `S` is an eligible sum type — the PERFORMANCE.md § Nullable sums NullableSumNode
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
/// (Str/Array/FixedArray/Object/Iterator). Boxing one of these into an AnyVal/union param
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
/// The local-recursion tail-call UAF. The result is a fully-owned packed struct (a fresh +1), NOT a
/// borrowed-inner box shell, so `arg_box_is_caller_owned_shell` must EXCLUDE it (kept in lockstep
/// with the projection guard in `lower_coerce_arg`).
pub(crate) fn arg_projects_unsealed_into_nullable_record(arg_ty: &Type, param_ty: &Type) -> bool {
    if !is_nullable_record_param(param_ty) || crate::repr::nullable_sealed_record(param_ty).is_some() {
        return false;
    }
    match arg_ty {
        Type::Object { fields, sealed: false, .. } => {
            !fields.is_empty() && Type::sealable_record_fields(fields)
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
        // A SEALED SCALAR RECORD boxed into an AnyVal param MATERIALIZES a FRESH inner heap value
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
            // a shell on a tail call would leak one struct per iteration.
            && !arg_projects_unsealed_into_nullable_record(arg_ty, p),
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

/// Whether a tuple of type `arg_ty` is passed to a list parameter as it is.
fn shares_tuple(arg_ty: &Type, param_ty: &Type) -> bool {
    matches!(lin_check::compat::list_slot_for(arg_ty, param_ty), Some(Type::Array(e))
        if !e.is_flat_scalar() && !super::conv::contains_sealed(e) && !matches!(**e, Type::Array(_)))
}

/// Whether a call converts a tuple of type `arg_ty` to a new list for a parameter of type `param_ty`.
pub(crate) fn tuple_argument_copied(arg_ty: &Type, param_ty: &Type) -> bool {
    !shares_tuple(arg_ty, param_ty) && (flat_scalar_array_repr_differs(arg_ty, param_ty) || type_repr_differs(arg_ty, param_ty))
}

/// The new list a call makes of a tuple has the tuple's fixed length.
fn fix_tuple_copy_length(arg_ty: &Type, param_ty: &Type, copy: Temp, builder: &mut FuncBuilder) {
    if !matches!(arg_ty, Type::FixedArray(es) if !es.is_empty()) || !matches!(param_ty, Type::Array(_)) {
        return;
    }
    let dst = builder.alloc_temp(Type::Null);
    builder.emit(Instruction::Call { dst, callee: CallTarget::Named("lin_array_fix_length".to_string()), args: vec![copy], ret_ty: Type::Null });
}

/// Coerce a call argument to the callee's declared parameter type: box a concrete value
/// for an AnyVal/union param, OR widen/narrow a numeric mismatch (e.g. an Int32 literal `0`
/// passed to an Int64 param) so the call signature matches.
pub(crate) fn lower_coerce_arg(arg: Temp, arg_ty: &Type, param_ty: Option<&Type>, builder: &mut FuncBuilder) -> Temp {
    let Some(param_ty) = param_ty else { return arg; };
    if crate::map_copy::map_record_copy(arg_ty, param_ty).is_some() && super::conv::representation(arg_ty, param_ty).is_none() {
        return arg;
    }
    // A value narrowed to a sum type by control flow (`match v is Null => … else => f(v)` over a
    // `Sum | Null` read) keeps the BOXED temp it was read as; only its static type is the sum. Pass
    // the temp's physical type so the sum param projects it instead of reading the box as a node.
    let physical_ty = builder.temp_types.get(&arg).cloned();
    // (PERFORMANCE.md § Nullable sums: likewise for a `S | Null` param / arg.)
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
    // literal as AnyVal — which the callee (reading constant struct offsets) then misreads as a
    // struct → heap corruption / segfault. Since the literal's fields are all sealed-eligible and
    // structural compatibility guarantees it has the named type's shape, PROJECT it into the
    // sealed struct layout (a fresh +1 owned struct) so the representation matches the callee.
    if matches!(param_ty, Type::Named(_)) {
        if let Type::Object { fields, sealed, .. } = arg_ty {
            if !*sealed && !fields.is_empty() && fields.values().all(is_sealed_field_ty) {
                // Unsealed object whose fields are all sealed-eligible: project it into the
                // named type's packed sealed struct layout so the callee's constant field-slot
                // reads don't misread a boxed LinObject.
                let sealed_ty = Type::sealed_object(fields.clone().into());
                let dst = builder.alloc_temp(sealed_ty.clone());
                builder.emit(Instruction::Coerce {
                    dst,
                    src: arg,
                    from_ty: arg_ty.clone(),
                    to_ty: sealed_ty.clone(),
                });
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
    // representation — a generic TypeVar/AnyVal array (the type-erased combinator fallback's param),
    // an unsealed `Object[]`, or any boxed array — must be MATERIALIZED to the boxed tagged `Object[]`
    // view (`sealed_array_to_tagged`), else the callee reads the packed buffer through the boxed
    // `lin_array_get_tagged`/`lin_object_get` machinery → misaligned deref / corruption. The reverse
    // (boxed → sealed array) is the param's own sealed-scalar-array case, handled by `type_repr_differs`
    // below / the result Coerce. The materialized tagged array is a fresh +1 the arg scope releases.
    // Fire ONLY when the param element is a genuinely BOXED representation (a generic TypeVar/AnyVal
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
        // AnyVal-array param is not released by the owning model). It is released right after the call by
        // the `sealed_array_arg_materialized` branch in the call-site arg loop (matching the existing
        // sealed-array→AnyVal-param `full_release_boxes` path) — NOT registered owned here. The source
        // sealed array keeps its own ownership.
        return dst;
    }
    // PERFORMANCE.md § Nullable sums NullableSumNode PARAM (`S | Null`): a `*SumNode` (any eligible sum / its `Named`
    // alias), `null`, or another `S | Null` is the SAME raw nullable pointer — pass it through. Any
    // other source (a boxed union / AnyVal / a variant record) is PROJECTED into a fresh +1 node (or
    // null), owned by the call scope.
    if is_nullable_sum(param_ty) {
        if !type_repr_differs(arg_ty, param_ty) {
            return arg;
        }
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        return dst;
    }
    // PERFORMANCE.md § Nullable sums NullableSumNode ARG into a non-nullable-sum param. Into a sum param (a narrowed
    // non-null value) or its `Named` alias it is the same pointer. Into a boxed param (AnyVal / union /
    // generic) it is boxed: a fresh +1 materialized map box (or the null box), independent of the
    // source, owned by the call scope.
    if is_nullable_sum(arg_ty) {
        if !type_repr_differs(arg_ty, param_ty) {
            return arg;
        }
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        return dst;
    }
    // UNBOXED SUM TYPE (unboxed-sumtype Stage 3): a BOXED/AnyVal arg flowing into a sum-typed PARAM
    // (physically a `*SumNode` under the ABI) must be PROJECTED into a fresh `*SumNode` — codegen's
    // call-arg coercion (`compile_ir_coerce_with_repr` / `box_value` reverse) lowers a boxed→sum edge
    // via `sumnode_project_from_boxed`, which allocates a fresh +1 node. Emit an explicit `Coerce`
    // here and REGISTER IT OWNED so the call-site scope releases that +1 after the call — else it
    // leaks one SumNode subtree per call (ASan: a 48-byte/iteration leak that scales with the loop).
    // Fires when the param IS a Stage-eligible sum type but the arg is NOT already physically a sum
    // value (a boxed `sum|Null`, a partially-expanded recursive union from a container field read, or
    // an AnyVal source). When the arg IS already the eligible sum union, it is a verbatim SumNode
    // pointer pass-through (no coercion) handled by the fall-through `arg` return below.
    if crate::repr::sum_type_eligible(param_ty)
        && !crate::repr::sum_type_eligible(arg_ty)
        && !matches!(arg_ty, Type::Named(_))
    {
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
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
        // NOT just any sealed:true record. Trip{Service{AnyVal}} is sealed:true but NOT NullableRecord.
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
        // release then calls `lin_sealed_release` on that boxed
        // map → reads the TaggedVal's tag byte as a refcount header, corrupting/freeing the box: a
        // use-after-free (garbage at shallow depth, segfault deep).
        //
        // Fix: ONLY for the unresolved-Named form, emit the boundary Coerce to a RESOLVED nullable
        // union built from the arg's own sealable fields (`T = {x: Int32}` and the arg IS `{x: Int32}`,
        // so the sealed layout is identical). Codegen then takes the SAME reverse `nr_proj` path the
        // nested case uses, producing the packed struct the slot's NullableRecord release expects.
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
                return dst;
            }
        }
    }
    // Box/unbox across the union boundary.
    if is_union_ty(param_ty) != is_union_ty(arg_ty) {
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        // UNBOX (union arg → concrete param) aliases a heap payload's inner or reads a scalar out of the box;
        // WIDEN (concrete arg → union param) wraps the inner without a retain, except a sealed record, which is
        // materialized into a fresh object, and a boxed union into a `T | Null` sealed-record param, which is
        // projected into a fresh struct. `rc_insert` owns all of it, including the self-tail-call case where the
        // result becomes the next iteration's parameter (`conv_def` / `box_shell`).
        return dst;
    }
    // A tuple or a flat scalar array of a different element type flowing into a flat numeric array
    // param: materialize a fresh packed buffer (the call's arg scope releases it).
    let shares_tuple = shares_tuple(arg_ty, param_ty);
    if !shares_tuple && flat_scalar_array_repr_differs(arg_ty, param_ty) {
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        fix_tuple_copy_length(arg_ty, param_ty, dst, builder);
        return dst;
    }
    // Numeric width/kind mismatch between two concrete numeric types.
    if arg_ty.is_numeric() && param_ty.is_numeric() && arg_ty != param_ty {
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        return dst;
    }
    // Sealed scalar-record boundary: a wider/AnyVal/unsealed (or differently-shaped sealed) argument
    // flowing into a sealed scalar-record param must be PROJECTED into the param's struct layout
    // (and a sealed arg into an AnyVal/unsealed param MATERIALIZED). Without this a DIRECT call passes
    // a boxed LinObject straight into a function that reads struct offsets → garbage. Mirrors
    // `type_repr_differs`'s sealed arm.
    if type_repr_differs(arg_ty, param_ty) {
        let dst = builder.alloc_temp(param_ty.clone());
        builder.emit(Instruction::Coerce { dst, src: arg, from_ty: arg_ty.clone(), to_ty: param_ty.clone() });
        // An unsealed object / boxed value projected into a `T | Null` record param is a fresh +1 too.
        fix_tuple_copy_length(arg_ty, param_ty, dst, builder);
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
    let Type::Object { fields: target_fields, .. } = slot_ty else { return None };
    if !spreads.is_empty() {
        if let Some(fieldwise) = spread_as_fields(value, slot_ty, target_fields, ctx) {
            return Some(lower_expr(&fieldwise, builder, ctx));
        }
        return merged_then_converted(value, slot_ty, builder, ctx);
    }
    if !target_fields.keys().all(|k| fields.iter().any(|(fk, _)| fk == k)) {
        return None;
    }
    let lowered_fields: Vec<(String, Temp)> = fields
        .iter()
        .map(|(k, v)| {
            let entered = target_fields.get(k).and_then(|ft| super::expr::literal_entering_slot(v, ft));
            let v = entered.as_ref().unwrap_or(v);
            let (t, vty) = lower_member(v, target_fields.get(k), builder, ctx);
            let (t, vty) = match target_fields.get(k) {
                Some(ft) => {
                    let copy = copy_map_record(t, &vty, ft, builder);
                    if copy == t { (t, vty) } else { (copy, ft.clone()) }
                }
                None => (t, vty),
            };
            // #224: a BOXED (union / AnyVal) value flowing into a raw nullable-record slot (`m: M | Null`
            // filled by `if c then {..} else null`, whose type is the anonymous union) must be
            // PROJECTED to the raw `*sealed M` / null first — storing the box pointer in the slot made
            // every later read walk a TaggedVal as a struct.
            if let Some(ft) = target_fields.get(k) {
                if is_nullable_sealed_record(ft) && is_fresh_nr_projection(&vty, ft) {
                    return (k.clone(), coerce_to_slot_type(t, &vty, ft, builder));
                }
            }
            (k.clone(), coerce_tuple_field_to_flat(t, &vty, target_fields.get(k), builder))
        })
        .collect();
    let dst = builder.alloc_temp(slot_ty.clone());
    builder.emit(Instruction::MakeObject { dst, fields: lowered_fields, spreads: vec![], computed_fields: vec![], order: vec![], ty: slot_ty.clone(), stack: false });
    Some(dst)
}

/// A spread literal that cannot be built field by field into `slot_ty`: merged at its open type,
/// then converted as a whole, so that what the source holds is shared as far as conversion allows.
/// `None` for a literal that is already open.
fn merged_then_converted(value: &TypedExpr, slot_ty: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    let record = Type::sealed_fields(&value.ty())?.clone();
    let open = Type::object(record);
    let mut merged = value.clone();
    if let TypedExpr::MakeObject { ty, .. } = &mut merged {
        *ty = open.clone();
    }
    let converted = TypedExpr::Coerce { span: value.span(), expr: Box::new(merged), from: open, to: slot_ty.clone() };
    Some(lower_expr(&converted, builder, ctx))
}

struct SpreadPlan {
    sources: Vec<indexmap::IndexMap<String, Type>>,
    order: Vec<ObjEntry>,
    /// The entry, by position in `order`, that each key's value comes from.
    provider: std::collections::HashMap<String, usize>,
}

/// Where each field of a spread literal comes from, if `spread_as_fields` can build it.
fn spread_plan(value: &TypedExpr, target_fields: &indexmap::IndexMap<String, Type>) -> Option<SpreadPlan> {
    let TypedExpr::MakeObject { fields, spreads, computed_fields, order, .. } = value else { return None };
    if !computed_fields.is_empty() {
        return None;
    }
    let sources = spreads
        .iter()
        .map(|spread| Type::sealed_fields(&spread.ty()).cloned())
        .collect::<Option<Vec<_>>>()?;
    let order = if order.is_empty() {
        lin_check::typed_ir::default_obj_entry_order(fields.len(), spreads.len(), 0)
    } else {
        order.clone()
    };
    // The last entry holding a key provides it. A key a spread's type does not list is left alone,
    // as the checker requires of a value that may hide it.
    let mut provider = std::collections::HashMap::new();
    for (at, entry) in order.iter().enumerate() {
        match *entry {
            ObjEntry::Field(i) => {
                provider.insert(fields[i].0.clone(), at);
            }
            ObjEntry::Spread(i) => provider.extend(sources[i].keys().map(|key| (key.clone(), at))),
            ObjEntry::Computed(_) => return None,
        }
    }
    // Each value goes into its field as it is: nothing here converts one. A string literal type is
    // stored as a string.
    let as_is = |target: &Type, have: &Type| target.stores_as_is(have) || matches!((target, have), (Type::Str, Type::StrLit(_)));
    let typed_as_target = target_fields.iter().all(|(key, target)| {
        provider.get(key).is_some_and(|&at| match order[at] {
            ObjEntry::Field(i) => as_is(target, &fields[i].1.ty()),
            ObjEntry::Spread(i) => as_is(target, &sources[i][key]),
            ObjEntry::Computed(_) => false,
        })
    });
    if !typed_as_target {
        return None;
    }
    Some(SpreadPlan { sources, order, provider })
}

/// The variant of `sum` that a spread literal builds, as its discriminant and fields.
fn spread_variant(value: &TypedExpr, sum: &Type) -> Option<(String, String, indexmap::IndexMap<String, Type>)> {
    let TypedExpr::MakeObject { spreads, ty, .. } = value else { return None };
    if spreads.is_empty() {
        return None;
    }
    let key = crate::repr::sum_type_discriminant_of(sum)?;
    let Type::Object { fields: built, .. } = ty else { return None };
    let Some(Type::StrLit(disc)) = built.get(&key) else { return None };
    let fields = crate::repr::sumnode_variant_by_disc(sum, disc)?;
    Some((key, disc.clone(), fields))
}

/// A literal that spreads records, such as `{ ...p, "x": 1 }`, rewritten to name every field of
/// the sealed record it builds: the fields taken from a spread are read at the spread's place in
/// the literal, so a later entry that writes to the source does not change them. `None` unless
/// every spread is a sealed record and every field has an entry that provides it, at a type the
/// field stores as it is.
fn spread_as_fields(
    value: &TypedExpr,
    slot_ty: &Type,
    target_fields: &indexmap::IndexMap<String, Type>,
    ctx: &mut LowerCtx,
) -> Option<TypedExpr> {
    let SpreadPlan { sources, order, provider } = spread_plan(value, target_fields)?;
    let TypedExpr::MakeObject { fields, spreads, span, .. } = value else { return None };

    let mut stmts = Vec::new();
    let mut built = Vec::new();
    let mut bind = |value: TypedExpr, stmts: &mut Vec<TypedStmt>| {
        let (slot, ty, span) = (ctx.fresh_slot(), value.ty(), value.span());
        stmts.push(TypedStmt::Val { slot, name: None, value, ty: ty.clone(), annotated: false, span });
        TypedExpr::LocalGet { slot, ty, span }
    };
    for (at, entry) in order.iter().enumerate() {
        match *entry {
            ObjEntry::Field(i) => {
                let (key, field) = &fields[i];
                let entered = target_fields.get(key).and_then(|ft| super::expr::literal_entering_slot(field, ft));
                let local = bind(entered.unwrap_or_else(|| field.clone()), &mut stmts);
                if provider[key] == at {
                    built.push((key.clone(), local));
                }
            }
            ObjEntry::Spread(i) => {
                let source = match &spreads[i] {
                    local @ TypedExpr::LocalGet { .. } => local.clone(),
                    other => bind(other.clone(), &mut stmts),
                };
                for (key, ty) in &sources[i] {
                    if provider[key] != at || !target_fields.contains_key(key) {
                        continue;
                    }
                    let read = TypedExpr::FieldGet {
                        object: Box::new(source.clone()),
                        field: key.clone(),
                        result_type: ty.clone(),
                        span: *span,
                    };
                    let local = bind(read, &mut stmts);
                    built.push((key.clone(), local));
                }
            }
            ObjEntry::Computed(_) => return None,
        }
    }
    let literal = TypedExpr::MakeObject {
        fields: built,
        spreads: vec![],
        computed_fields: vec![],
        order: vec![],
        spread_shadows: vec![],
        ty: slot_ty.clone(),
        span: *span,
    };
    Some(TypedExpr::Block { stmts, expr: Box::new(literal), ty: slot_ty.clone(), span: *span })
}

/// A tuple-typed record field value flowing into a flat-numeric-array field (`xs: Float64[]`) is
/// converted to a fresh packed buffer (registered owned); every other field is returned as is.
pub(crate) fn coerce_tuple_field_to_flat(t: Temp, value_ty: &Type, field_ty: Option<&Type>, builder: &mut FuncBuilder) -> Temp {
    let Some(field_ty) = field_ty else { return t };
    if matches!(value_ty, Type::FixedArray(_)) && flat_scalar_array_repr_differs(value_ty, field_ty) {
        let dst = coerce_to_slot_type(t, value_ty, field_ty, builder);
        return dst;
    }
    t
}

/// Whether `SealedArrayFieldGet` can read a field of type `field` out of an element: a scalar, a pointer
/// held in the record, or a boxed union, borrowed from its tagged slot.
pub(crate) fn field_readable_in_place(field: &Type) -> bool {
    use lin_check::classify::{classify, TypeClass};
    field.is_flat_scalar()
        || matches!(field, Type::Bool)
        || field.is_sealed_heap_field()
        || (field.is_sealed_tagged_field() && matches!(classify(field), TypeClass::Boxed(_)))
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
    // Scalars are RC-free; anything else read in place is borrowed from the element, and `rc_insert`
    // takes the reader's own reference. A non-field key falls back to materialising the element.
    let concrete_field_ty = match &arr_ty {
        Type::Array(elem) => match elem.as_ref() {
            Type::Object { fields, .. } => fields.get(field).cloned(),
            _ => None,
        },
        _ => None,
    };
    let concrete_field_ty = concrete_field_ty?;
    if !field_readable_in_place(&concrete_field_ty) {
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
        base: None,
        dst: raw,
        array: array_temp,
        index: index_temp,
        field: field.to_string(),
        arr_ty,
        result_ty: concrete_field_ty.clone(),
    });
    // Coerce to result_ty if needed (e.g. widening, boxing). When they match, this is a no-op.
    let coerced = coerce_to_slot_type(raw, &concrete_field_ty, result_ty, builder);
    Some(coerced)
}

/// PATH-1 in-place packed iteration: a `param["field"]` / `param.field` read where `param` is a
/// lambda element param bound to a BORROWED packed-array element VIEW (`ctx.packed_elem_slots`).
/// Emits a single const-offset `SealedArrayFieldGet` straight off the recorded `(array, index)` —
/// the SAME instruction the shipped `arr[i]["field"]` fusion uses — instead of the generic path that
/// would materialize a per-element struct then read it (or, worse, re-box it to a `LinObject` and do
/// a dynamic `lin_object_get` because the param's declared type is `AnyVal`). Returns `Some(dst)` on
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
    if !field_readable_in_place(&concrete_field_ty) {
        return None;
    }
    // Read the field at its CONCRETE type (the const-offset load yields an unboxed scalar or
    // raw pointer). `result_ty` is the static type of `p["field"]`, which — because the element
    // param `p` is declared `AnyVal` on the callback ABI — is typically `AnyVal`/`TypeVar` (NOT the
    // concrete scalar). Allocating `dst` at `result_ty` while the instruction stores a raw scalar
    // or pointer would mistype the temp (codegen then mis-handles the value). So read at the
    // concrete type, then COERCE to `result_ty` (boxing the scalar into a `TaggedVal*` when
    // `result_ty` is AnyVal) and register that fresh box owned so the body scope releases it —
    // without this the per-iteration operand box leaks. When `result_ty` already equals the
    // concrete type (a typed-element callback, post-monomorphization), the coerce is a no-op.
    let arr_ty = Type::Array(Box::new(elem_ty));
    let raw = builder.alloc_temp(concrete_field_ty.clone());
    builder.emit(Instruction::SealedArrayFieldGet {
        base: ctx.elem_bases.get(slot).copied(),
        dst: raw,
        array,
        index,
        field: field.to_string(),
        arr_ty,
        result_ty: concrete_field_ty.clone(),
    });
    let coerced = coerce_to_slot_type(raw, &concrete_field_ty, result_ty, builder);
    if coerced != raw && is_union_ty(result_ty) {
        // A freshly boxed scalar (or boxed heap value): own it so scope exit reclaims the box.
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
    // FieldGet/Index path: a union/AnyVal field is relocated into a fresh owned box; a concrete heap
    // field is retained; a scalar needs nothing (the owning-read trichotomy, `owning_strategy`;
    // `rc_insert` adds the clone or retain).
    Some(dst)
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
    if let Some(t) = try_lower_node_literal(value, slot_ty, builder, ctx) {
        return t;
    }
    if let Some(t) = try_lower_sealed_literal(value, slot_ty, builder, ctx) {
        return t;
    }
    let t = lower_expr(value, builder, ctx);
    coerce_to_slot_type(t, &value.ty(), slot_ty, builder)
}

/// Whether every value `value` can produce is written as an object literal naming a variant of `sum`.
fn builds_sum_literal(value: &TypedExpr, sum: &Type) -> bool {
    match value {
        TypedExpr::Block { expr, .. } => builds_sum_literal(expr, sum),
        TypedExpr::If { then_br, else_br, .. } => builds_sum_literal(then_br, sum) && builds_sum_literal(else_br, sum),
        TypedExpr::Match { arms, .. } => !arms.is_empty() && arms.iter().all(|a| builds_sum_literal(&a.body, sum)),
        TypedExpr::Coerce { expr, to, .. } => Type::sum_canon(to) == *sum && builds_sum_literal(expr, sum),
        TypedExpr::MakeObject { fields, spreads, computed_fields, .. } if spreads.is_empty() && computed_fields.is_empty() => {
            crate::repr::sum_type_discriminant_of(sum).is_some_and(|key| {
                fields.iter().any(|(k, v)| {
                    *k == key && matches!(v, TypedExpr::StringLit(s, _, _) if crate::repr::sumnode_variant_by_disc(sum, s).is_some())
                })
            })
        }
        TypedExpr::MakeObject { .. } => spread_variant(value, sum).is_some_and(|(_, _, variant)| spread_plan(value, &variant).is_some()),
        _ => false,
    }
}

/// `value` built straight into the node where it is a literal and `slot_ty` is a sum type, or a
/// sum type or `Null`.
pub(crate) fn try_lower_node_literal(value: &TypedExpr, slot_ty: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    let target = super::match_::sum_literal_target(&Type::sum_canon(slot_ty))?;
    let t = try_lower_sum_literal(value, &target, builder, ctx)?;
    let slot_ty = Type::sum_canon(slot_ty);
    if slot_ty == target {
        return Some(t);
    }
    // The pointer is unchanged, but the slot's type has a representation of its own, which the
    // conversions that follow go by.
    let dst = builder.alloc_temp(slot_ty.clone());
    builder.emit(Instruction::Coerce { dst, src: t, from_ty: target, to_ty: slot_ty });
    Some(dst)
}

/// Lower a value written inside a literal whose slot is `slot_ty`, with the type of the result.
pub(crate) fn lower_member(value: &TypedExpr, slot_ty: Option<&Type>, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> (Temp, Type) {
    if let Some(slot) = slot_ty {
        if let Some(t) = try_lower_node_literal(value, slot, builder, ctx) {
            return (t, slot.clone());
        }
    }
    (lower_expr(value, builder, ctx), value.ty())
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
    let canon = Type::sum_canon(slot_ty);
    let slot_ty = &canon;
    if !crate::repr::sum_type_eligible(slot_ty) || !builds_sum_literal(value, slot_ty) {
        return None;
    }
    // A spread literal of a known variant names every field, so it is built like any other.
    if let Some((key, disc, variant)) = spread_variant(value, slot_ty) {
        let record = Type::sealed_object(variant.clone());
        let mut fieldwise = spread_as_fields(value, &record, &variant, ctx)?;
        if let TypedExpr::Block { expr, .. } = &mut fieldwise {
            if let TypedExpr::MakeObject { fields, .. } = expr.as_mut() {
                for (_, v) in fields.iter_mut().filter(|(k, _)| *k == key) {
                    *v = TypedExpr::StringLit(disc.clone(), Type::StrLit(disc.clone()), v.span());
                }
            }
        }
        return try_lower_sum_literal(&fieldwise, slot_ty, builder, ctx);
    }
    // A literal that ends a block or a branch is built into the node where it is written.
    match value {
        TypedExpr::Block { stmts, expr, span, .. } => {
            let into = TypedExpr::Coerce { from: expr.ty(), to: slot_ty.clone(), expr: expr.clone(), span: expr.span() };
            let block = TypedExpr::Block { stmts: stmts.clone(), expr: Box::new(into), ty: slot_ty.clone(), span: *span };
            return Some(lower_expr(&block, builder, ctx));
        }
        TypedExpr::If { .. } | TypedExpr::Match { .. } => {
            let mut joined = value.clone();
            if let TypedExpr::If { result_type, .. } | TypedExpr::Match { result_type, .. } = &mut joined {
                *result_type = slot_ty.clone();
            }
            return Some(lower_expr(&joined, builder, ctx));
        }
        _ => {}
    }
    let TypedExpr::MakeObject { fields, .. } = value else { return None };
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
    // The unique recursive self-name: a variant field typed `Named(self_name)` is a recursive child
    // whose CHILD SUM TYPE is `slot_ty` itself (direct self-recursion). Used to push a nested literal
    // into the right child sum slot so it constructs a `SumNode`.
    let self_name = crate::repr::sum_recursive_self_name(slot_ty);
    // A recursive child is a node of the ROOT sum (a sub-union's children are nodes of the full sum).
    let child_sum = Type::sum_canon(slot_ty);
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
            // A NULLABLE recursive child (`Named(self) | Null`, PERFORMANCE.md § Nullable sum children): the slot holds a raw
            // `*SumNode` or null, i.e. an `S | Null` value. Coerce the field value to that type
            // (identity for `S` / `S | Null` / `Null`, a projection from a boxed source).
            let is_nullable_child = self_name.as_deref().is_some_and(|n| {
                variant_fields.as_ref().and_then(|vf| vf.get(k)).is_some_and(|ft| Type::is_nullable_named(ft, n))
            });
            // A NULLABLE RECORD field (`P | Null`, or a variant record's own `Named(B) | Null`,
            // PERFORMANCE.md § Nullable record fields in sums): the slot holds a raw nullable `*sealed P`. Coerce the value to the slot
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
                coerce_to_slot_type(t_raw, &raw_ty, &nr_ty, builder)
            } else if is_nullable_child {
                let ns_ty = nullable_sum_slot_ty(&child_sum);
                // A nested literal is built straight into the child sum (`slot_ty`): its temp is
                // already a `*SumNode`, so the coerce into `S | Null` is the identity (no
                // projection of the variant-record-typed value, no second owned registration).
                let (t_raw, raw_ty) = if let Some(inner) = try_lower_sum_literal(v, &child_sum, builder, ctx) {
                    (inner, child_sum.clone())
                } else {
                    (lower_expr(v, builder, ctx), v.ty())
                };
                coerce_to_slot_type(t_raw, &raw_ty, &ns_ty, builder)
            } else if is_recursive_child {
                // Lower the raw value first (without the coerce), then coerce to the slot type.
                let (t_raw, raw_ty) = if let Some(inner) = try_lower_sum_literal(v, slot_ty, builder, ctx) {
                    // Nested literal: already a SumNode* (type = the child sum slot), registered
                    // owned. No coerce needed. Using the literal's own variant-record type here (#216)
                    // emitted an identity Coerce whose result aliased `inner`; with a heap-field
                    // variant (`{ "k": "neg", "x": build(d) }`) it neither moved nor retained, so the
                    // scope released the node the parent still referenced (use-after-free).
                    (inner, slot_ty.clone())
                } else if let Some(inner) = try_lower_sealed_literal(v, &child_sum, builder, ctx) {
                    (inner, v.ty())
                } else {
                    (lower_expr(v, builder, ctx), v.ty())
                };
                coerce_to_slot_type(t_raw, &raw_ty, &child_sum, builder)
            } else {
                lower_member(v, variant_fields.as_ref().and_then(|vf| vf.get(k)), builder, ctx).0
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
    Some(dst)
}

/// True when the variant field type `fty` of an eligible sum is a NULLABLE RECORD slot (PERFORMANCE.md § Nullable record fields in sums):
/// `P | Null` with `P` a sealed record, or `Named(n) | Null` naming a variant record's own alias
/// (not the sum's recursive self-name, which is a nullable SUM child slot).
pub(crate) fn is_sum_nullable_record_slot(fty: &Type, self_name: Option<&str>) -> bool {
    if crate::repr::nullable_sealed_record(fty).is_some() {
        return true;
    }
    Type::nullable_named_name(fty).is_some_and(|n| Some(n.as_str()) != self_name)
}

/// The `S | Null` type of a nullable child slot of the eligible sum `sum_ty` (PERFORMANCE.md § Nullable sum children): the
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

/// Whether a `from` value going into a `to` slot must be a copy the slot owns.
pub(crate) fn needs_own_copy(from: &Type, to: &Type) -> bool {
    crate::map_copy::map_record_copy(from, to).is_some()
        || crate::map_copy::sum_relayout(from, to)
        || crate::map_copy::sum_widens(from, to)
        || crate::map_copy::sum_list_relayout(from, to).is_some()
        || crate::map_copy::tuple_relayout(from, to)
        || function_slot(from, to).is_some()
}

/// The function type a slot of type `to` takes a `from` function as, where that needs a function that
/// copies what passes through it: `to` itself, or the one function member of a union.
fn function_slot<'a>(from: &Type, to: &'a Type) -> Option<&'a Type> {
    let member = match to {
        Type::Union(members) => {
            let mut functions = members.iter().filter(|m| matches!(m, Type::Function { .. }));
            functions.next().filter(|_| functions.next().is_none())?
        }
        _ => to,
    };
    crate::map_copy::function_copy(from, member).map(|_| member)
}

/// `t`, or a copy of it where it is a record going into other field types.
pub(crate) fn copy_map_record(t: Temp, value_ty: &Type, slot_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    if !needs_own_copy(value_ty, slot_ty) {
        return t;
    }
    if function_slot(value_ty, slot_ty).is_some_and(|member| member != slot_ty) {
        return coerce_to_slot_type(t, value_ty, slot_ty, builder);
    }
    // A field's type may spell a recursive sum one level expanded, which only its canonical form
    // shows to be a node.
    let slot_ty = &Type::sum_canon(slot_ty);
    let dst = builder.alloc_temp(slot_ty.clone());
    builder.emit(Instruction::Coerce { dst, src: t, from_ty: value_ty.clone(), to_ty: slot_ty.clone() });
    dst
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
        // Only a genuinely BOXED source (AnyVal wildcard / a multi-member union). A bare `Named(..)`
        // (e.g. a `match x is n` narrowing of a self-recursive record) is physically the raw
        // sealed pointer, which codegen forwards unchanged (`nr_like_src` / reverse branch) --
        // `is_union_ty` is true for it, so it must be excluded explicitly.
        && matches!(value_ty, Type::Union(_) | Type::TypeVar(_))
        && !is_nullable_sealed_record(value_ty)
        && !crate::repr::is_named_nullable_union(value_ty)
        && !crate::repr::sum_type_eligible(value_ty)
}

/// PERFORMANCE.md § Nullable sums: a value coerced INTO a `S | Null` slot from anything that is not already a raw
/// `*SumNode` (a boxed union / AnyVal, a variant record) is a FRESH +1 projection (or null).
pub(crate) fn is_fresh_ns_projection(value_ty: &Type, slot_ty: &Type) -> bool {
    is_nullable_sum(slot_ty) && type_repr_differs(value_ty, slot_ty)
}

/// A raw nullable record (`P | Null`, resolved) coerced into a BOXED union / AnyVal slot: codegen's
/// `box_nullable_record` builds a FRESH +1 box (`lin_box_record` retains the struct; null is the
/// null box), independent of the source. Nothing else reclaims it (a borrowed field read printed
/// or passed to an AnyVal param leaked one box + struct reference per evaluation).
pub(crate) fn is_fresh_nr_box(value_ty: &Type, slot_ty: &Type) -> bool {
    is_nullable_sealed_record(value_ty)
        && is_union_ty(slot_ty)
        && !matches!(slot_ty, Type::Named(_))
        && !crate::repr::is_named_nullable_union(slot_ty)
}

/// The box a tuple slot holds for the sum value `t`: the value itself, not a copy.
pub(crate) fn box_sum_for_slot(t: Temp, builder: &mut FuncBuilder) -> Temp {
    let dst = builder.alloc_temp(Type::TypeVar(u32::MAX));
    builder.emit(Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::BoxSum, args: vec![t], ret_ty: Type::TypeVar(u32::MAX) });
    dst
}

/// The record a raw nullable record of type `from` holds, when `to` is a record laid out otherwise.
pub(crate) fn narrowed_record_member(from: &Type, to: &Type) -> Option<Type> {
    let fields = Type::nullable_record_fields(from)?;
    let other = match to {
        Type::Named(name) => Type::named_record_fields(name)?,
        _ => Type::sealed_fields(to)?.clone(),
    };
    (!Type::same_layout(&fields, &other)).then(|| Type::sealed_object(fields))
}

/// Coerce a value temp to a slot's declared type when their runtime representations
/// differ (box concrete → union, or unbox union → concrete). Returns the (possibly new)
/// temp; a no-op when representations match.
pub(crate) fn coerce_to_slot_type(t: Temp, value_ty: &Type, slot_ty: &Type, builder: &mut FuncBuilder) -> Temp {
    if let Some(member) = function_slot(value_ty, slot_ty).filter(|member| *member != slot_ty) {
        let copy = builder.alloc_temp(member.clone());
        builder.emit(Instruction::Coerce { dst: copy, src: t, from_ty: value_ty.clone(), to_ty: member.clone() });
        return coerce_to_slot_type(copy, member, slot_ty, builder);
    }
    // A `S | Null` / `R | Null` slot holds a raw nullable pointer. A `null` entering one, a literal included, takes
    // the slot's type: everything that reads the name goes by the type of the value it holds (#470).
    let null_into_nullable_ptr = matches!(value_ty, Type::Null) && (is_nullable_sum(slot_ty) || is_nullable_sealed_record(slot_ty));
    // The pointer is unchanged, but a temp left typed as the bare record is boxed as one by codegen
    // while lowering, going by the slot's type, takes it for a value that is already boxed or null.
    let record_into_nullable_ptr = !is_union_ty(value_ty)
        && (is_nullable_sealed_record(slot_ty) || crate::repr::is_named_nullable_union(slot_ty))
        && builder.temp_types.get(&t).is_some_and(|held| is_sealed_scalar_repr(held));
    if null_into_nullable_ptr
        || record_into_nullable_ptr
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

/// Coerce one branch of an `if`/`match` (used as a value) to the representation the merge phi
/// carries. Ownership of the merged value is the ownership pass's (`rc_insert`); this only decides
/// how each branch value enters the phi.
pub(crate) fn coerce_if_branch(raw: Temp, value_ty: &Type, result_type: &Type, builder: &mut FuncBuilder) -> Temp {
    let explicit = |builder: &mut FuncBuilder| {
        let dst = builder.alloc_temp(result_type.clone());
        builder.emit(Instruction::Coerce { dst, src: raw, from_ty: value_ty.clone(), to_ty: result_type.clone() });
        dst
    };
    // `Null` cannot reach a number or a flag, so such a branch is never taken; the phi still needs a
    // value of its own representation from it.
    if matches!(value_ty, Type::Null | Type::Never) {
        if result_type.is_integer() {
            return builder.const_temp(Const::Int(0, result_type.clone()));
        }
        if result_type.is_float() {
            return builder.const_temp(Const::Float(0.0, result_type.clone()));
        }
        if matches!(result_type, Type::Bool) {
            return builder.const_temp(Const::Bool(false));
        }
        if !is_union_ty(result_type) && is_rc_type(result_type) {
            return builder.const_temp(Const::Null);
        }
    }
    // A union/AnyVal value into a CONCRETE rc merge: unbox it.
    if is_union_ty(value_ty) && !is_union_ty(result_type) && is_rc_type(result_type) {
        return explicit(builder);
    }
    let same_repr = !matches!(value_ty, Type::Null) && !type_repr_differs(value_ty, result_type);
    // PERFORMANCE.md § Nullable sums `S | Null` merge (a raw nullable `*SumNode`): a `*SumNode` / `S | Null` branch value is
    // the same pointer; anything else (`null`, a boxed union, a variant record) is converted.
    if is_nullable_sum(result_type) {
        return if same_repr { raw } else { coerce_to_slot_type(raw, value_ty, result_type, builder) };
    }
    // `R | Null` merge (R a sealed record, a raw nullable struct pointer, PERFORMANCE.md § Nullable records): a PACKED record is
    // the same pointer but enters through an explicit identity Coerce, since the producer's repr
    // (PackedStruct) and the merge's (NullableRecord) are different carry classes.
    if is_nullable_sealed_record(result_type) && same_repr {
        return if is_sealed_scalar_repr(value_ty) { explicit(builder) } else { raw };
    }
    // A `S | Null` or `*SumNode` value merging into a wider boxed union is materialised, and a boxed
    // union merging into an eligible SUM result is re-projected (#302): both put a single carry
    // class in the phi. Any other union value into a union merge is forwarded as it is.
    let converts = (is_nullable_sum(value_ty) && is_union_ty(result_type))
        || (crate::repr::sum_type_eligible(value_ty)
            && !crate::repr::sum_type_eligible(result_type)
            && is_union_ty(result_type))
        || (crate::repr::sum_type_eligible(result_type)
            && !crate::repr::sum_type_eligible(value_ty)
            && !matches!(value_ty, Type::Null)
            && type_repr_differs(value_ty, result_type));
    if !converts && is_union_ty(result_type) && is_union_ty(value_ty) && !needs_own_copy(value_ty, result_type) {
        return raw;
    }
    coerce_to_slot_type(raw, value_ty, result_type, builder)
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
    retag_literal(expr, false)
}

/// As [`retag_fresh_literal_for_anyval`] for a slot that is exactly `AnyVal`: an `if` / `match` whose
/// other branches are not retaggable (`null`, a number, a record) keeps those as they are, and the
/// branches join as `AnyVal`.
pub(crate) fn retag_fresh_literal_for_anyval_slot(expr: &TypedExpr) -> Option<TypedExpr> {
    retag_literal(expr, true)
}

/// Retag `expr` for a slot of type `slot_ty` (`AnyVal` or `AnyVal[]`).
pub(crate) fn retag_for_slot(expr: &TypedExpr, slot_ty: &Type) -> Option<TypedExpr> {
    if slot_ty.is_any_val() { retag_fresh_literal_for_anyval_slot(expr) } else { retag_fresh_literal_for_anyval(expr) }
}

fn retag_literal(expr: &TypedExpr, dynamic: bool) -> Option<TypedExpr> {
    let any_arr = Type::Array(Box::new(Type::TypeVar(u32::MAX)));
    let any_val = Type::TypeVar(u32::MAX);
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
                } else if matches!(e, TypedExpr::MakeObject { .. }) {
                    out.push(retag_literal(e, false).unwrap_or_else(|| e.clone()));
                } else if Type::sealed_fields(&t).is_some() {
                    out.push(e.clone());
                } else {
                    out.push(retag_literal(e, false)?);
                }
            }
            Some(TypedExpr::MakeArray { elements: out, spreads: vec![], ty: any_arr, span: *span })
        }
        TypedExpr::MakeObject { fields, spreads, computed_fields, order, spread_shadows, ty: Type::Object { fields: tys, sealed: false, .. }, span }
            if spreads.is_empty() && computed_fields.is_empty() =>
        {
            let mut tys = tys.clone();
            let mut changed = false;
            let mut out = Vec::with_capacity(fields.len());
            for (k, v) in fields {
                let t = v.ty();
                // A record someone else holds is stored by pointer, as `val a: AnyVal = record` is.
                let new = if Type::sealed_fields(&t).is_some() && !matches!(v, TypedExpr::MakeObject { .. }) {
                    Some(TypedExpr::Coerce { expr: Box::new(v.clone()), from: t, to: any_val.clone(), span: v.span() })
                } else {
                    retag_literal(v, false)
                };
                changed |= new.is_some();
                let new = new.unwrap_or_else(|| v.clone());
                tys.insert(k.clone(), new.ty());
                out.push((k.clone(), new));
            }
            changed.then(|| TypedExpr::MakeObject {
                fields: out,
                spreads: vec![],
                computed_fields: vec![],
                order: order.clone(),
                spread_shadows: spread_shadows.clone(),
                ty: Type::object(tys.into()),
                span: *span,
            })
        }
        TypedExpr::Block { stmts, expr: tail, span, .. } => {
            let t = retag_literal(tail, dynamic)?;
            let ty = t.ty();
            Some(TypedExpr::Block { stmts: stmts.clone(), expr: Box::new(t), ty, span: *span })
        }
        TypedExpr::If { cond, then_br, else_br, span, .. } => {
            let t = retag_literal(then_br, dynamic);
            let e = retag_literal(else_br, dynamic);
            let both = t.is_some() && e.is_some();
            if !both && !(dynamic && (t.is_some() || e.is_some())) {
                return None;
            }
            let result_type = if both && t.as_ref().map(|x| x.ty()) == Some(any_arr.clone()) && e.as_ref().map(|x| x.ty()) == Some(any_arr.clone()) { any_arr } else { any_val };
            Some(TypedExpr::If {
                cond: cond.clone(),
                then_br: Box::new(t.unwrap_or_else(|| (**then_br).clone())),
                else_br: Box::new(e.unwrap_or_else(|| (**else_br).clone())),
                result_type,
                span: *span,
            })
        }
        TypedExpr::Match { scrutinee, arms, span, .. } => {
            let mut new_arms = Vec::with_capacity(arms.len());
            let mut retagged = 0;
            for a in arms {
                let mut a2 = a.clone();
                match retag_literal(&a.body, dynamic) {
                    Some(b) => {
                        a2.body = b;
                        retagged += 1;
                    }
                    None if dynamic => {}
                    None => return None,
                }
                new_arms.push(a2);
            }
            if retagged == 0 {
                return None;
            }
            let result_type = if new_arms.iter().all(|a| a.body.ty() == any_arr) { any_arr } else { any_val };
            Some(TypedExpr::Match { scrutinee: scrutinee.clone(), arms: new_arms, result_type, span: *span })
        }
        _ => None,
    }
}

/// A direct self tail call is typed with the function's return ALIAS (`Named`), not the record the
/// alias names, so an `if`/`match` that merges it with a record literal is typed `Alias | { .. }`:
/// one runtime type under two names. Lowered as a union, the literal is boxed into it and projected
/// back out at the return. When every arm that reaches the merge builds its record fresh (a literal
/// or a call result), re-type the merge as the record, so the literal is the returned allocation.
/// An arm that yields an existing binding keeps the union: its coercion is the copy that lets a
/// record carried round the tail-call loop live in a reused stack slot.
pub(crate) fn collapse_alias_union_tail(expr: &TypedExpr, ret: &Type) -> Option<TypedExpr> {
    let Type::Object { name: Some(alias), .. } = ret else { return None };
    Type::sealed_fields(ret)?;
    if !is_alias_union(&expr.ty(), alias, ret) {
        return None;
    }
    fresh_record_tail(expr, alias, ret)
}

fn is_alias_union(ty: &Type, alias: &str, rec: &Type) -> bool {
    matches!(ty, Type::Union(ms) if ms.len() == 2
        && ms.iter().any(|m| matches!(m, Type::Named(n) if n == alias))
        && ms.iter().any(|m| matches!(m, Type::Object { .. }) && m.layout_eq(rec)))
}

fn fresh_record_tail(expr: &TypedExpr, alias: &str, rec: &Type) -> Option<TypedExpr> {
    let ty = expr.ty();
    let diverges = matches!(&ty, Type::Named(n) if n == alias);
    let merged = is_alias_union(&ty, alias, rec);
    let retyped = || if merged { rec.clone() } else { ty.clone() };
    match expr {
        TypedExpr::Call { is_tail: true, .. } if diverges => Some(expr.clone()),
        TypedExpr::MakeObject { .. } | TypedExpr::Call { .. } if ty.layout_eq(rec) => Some(expr.clone()),
        TypedExpr::Block { stmts, expr: tail, span, .. } if diverges || merged || ty.layout_eq(rec) => {
            let t = fresh_record_tail(tail, alias, rec)?;
            Some(TypedExpr::Block { stmts: stmts.clone(), expr: Box::new(t), ty: retyped(), span: *span })
        }
        TypedExpr::If { cond, then_br, else_br, span, .. } if diverges || merged || ty.layout_eq(rec) => {
            let t = fresh_record_tail(then_br, alias, rec)?;
            let e = fresh_record_tail(else_br, alias, rec)?;
            Some(TypedExpr::If { cond: cond.clone(), then_br: Box::new(t), else_br: Box::new(e), result_type: retyped(), span: *span })
        }
        TypedExpr::Match { scrutinee, arms, span, .. } if diverges || merged || ty.layout_eq(rec) => {
            let mut new_arms = Vec::with_capacity(arms.len());
            for a in arms {
                let mut a2 = a.clone();
                a2.body = fresh_record_tail(&a.body, alias, rec)?;
                new_arms.push(a2);
            }
            Some(TypedExpr::Match { scrutinee: scrutinee.clone(), arms: new_arms, result_type: retyped(), span: *span })
        }
        _ => None,
    }
}

/// #154: an object literal coerced to a record type whose field is `AnyVal` (or `AnyVal[]`): retag
/// each such field's fresh scalar array literal so it is built tagged. Returns `None` when nothing
/// changes.
pub(crate) fn retag_object_literal_fields(expr: &TypedExpr, to: &Type) -> Option<TypedExpr> {
    let (TypedExpr::MakeObject { fields, spreads, computed_fields, order, spread_shadows, ty, span }, Type::Object { fields: tf, .. }) = (expr, to) else {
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
        spread_shadows: spread_shadows.clone(),
        ty: new_ty,
        span: *span,
    })
}
