//! Lower TypedModule (tree-shaped) into LinModule (flat 3-address IR).
//!
//! Strategy:
//! - Walk typed IR recursively, emitting instructions into the current block.
//! - Control flow (if, match) creates new basic blocks; continuations resume in a fresh merge block.
//! - Nested functions are lifted to top-level LinFunctions.
//! - RC (Retain/Release) instructions are inserted pessimistically here; the rc_elide pass removes
//!   provably redundant pairs.

use std::collections::HashMap;

use lin_check::typed_ir::*;
use lin_check::types::Type;
use lin_parse::ast::BinOp;
use lin_common::Span;

use crate::ir::*;

mod rc;
mod coerce;
mod stmt;
mod expr;
mod call;
mod runtime_ffi;
mod combinator;
mod packed_source;
mod string_reads;
mod splice;
mod extreme;
mod conv;
mod swap;
pub use conv::{aliases_source, plan_aliases_source, named_record_projection_is_fresh, nullable_record_projection_is_fresh, nullable_record_target_is_identity, repr_box_is_fresh, repr_projection_is_fresh, map_narrowing_is_bare_unbox, coerce_report, contains_sealed, convert, repr_conversions, ReprConv, plan, ConvKind, ConvPlan, Ownership};
mod match_;
mod member_test;
mod narrowed_chain;
mod func;
mod effects;
mod read_only;
mod fused_ends;
mod zip;
mod find_position;
mod iter_source;
pub(crate) mod inline_spec;
mod from_entries;
mod natural_order;
mod sort_keys;
mod block_search;
mod joined_ranges;
mod windows;
mod written;
mod named_callback;
mod arg_by;
mod bulk_append;
mod slice_view;
pub use func::cell_content_kind;
pub use expr::index_set_source_stays_owned;

pub(crate) use rc::*;
pub use coerce::*;
pub(crate) use stmt::*;
pub(crate) use expr::*;
pub(crate) use call::*;
pub(crate) use combinator::*;
pub use combinator::ROW_LOOP_HEADER;
pub(crate) use packed_source::*;
pub(crate) use string_reads::*;
pub(crate) use match_::*;
pub(crate) use func::*;
pub(crate) use effects::*;
pub use effects::SharedEffects;
mod private_maps;
pub(crate) use fused_ends::*;
pub(crate) use zip::*;
pub(crate) use block_search::*;
pub(crate) use joined_ranges::*;
pub(crate) use windows::*;
pub(crate) use joined_ranges::peel_widening;
pub(crate) use slice_view::{callee_name, is_reader};

/// Entry point: lower a TypedModule to a LinModule, plus any monomorphization diagnostics
/// (e.g. a generic call whose type parameters cannot be inferred). Diagnostics are empty for
/// ordinary modules and for well-formed generic programs.
pub fn lower_module(module: &TypedModule) -> (LinModule, Vec<lin_common::Diagnostic>) {
    let no_imports: std::collections::BTreeMap<String, TypedModule> = Default::default();
    lower_module_with_imports(module, &no_imports, &HashMap::new())
}

fn replaced_symbols(replaced: &crate::monomorphize::ReplacedExports) -> std::collections::HashSet<String> {
    replaced
        .iter()
        .flat_map(|(path, names)| {
            let key = mangle_module_key(path);
            names.iter().map(move |n| format!("{}_{}", key, n))
        })
        .collect()
}

/// Like `lower_module`, but with access to the importing program's already-typed imported modules.
/// This lets the monomorphizer specialize generic functions that live in an IMPORTED module
/// (including stdlib): a call to an imported generic is specialized in THIS module by cloning and
/// re-homing the imported body (see `monomorphize_with_imports`). Cross-module generic
/// instantiation is the whole point of the generics milestone — `range(0,n).map(x=>x*2)…` lowers
/// to a flat unboxed Int32 pipeline because `map`/`filter`/`reduce` specialize at `Int32` here.
pub fn lower_module_with_imports(
    module: &TypedModule,
    imports: &std::collections::BTreeMap<String, TypedModule>,
    replaced: &crate::monomorphize::ReplacedExports,
) -> (LinModule, Vec<lin_common::Diagnostic>) {
    lower_entry_module_with_imports(module, imports, replaced, None, true, &SharedEffects::default())
}

/// Like `lower_module_with_imports`, for an ENTRY module that a dependency imports back (#298).
/// `entry_key` is the entry's canonical module key (`mangle_module_key` is applied here). The
/// entry is then the ONLY compiled copy of itself: its top-level functions are emitted under their
/// import-style symbols `{module_key}_{name}` (the symbols the cycle members' `Named` calls already
/// target), and each top-level non-function `val` also gets `{module_key}_{name}__valref` (borrowed)
/// and `__val` (owned) wrappers that read the entry's own module global. Importers therefore share the entry's globals/`var`s and its
/// init runs exactly once, in `main`. `None` is the ordinary program lowering.
///
/// `inline_named_reducers` is off for a build that must keep each function's own body (coverage, debug).
pub fn lower_entry_module_with_imports(
    module: &TypedModule,
    imports: &std::collections::BTreeMap<String, TypedModule>,
    replaced: &crate::monomorphize::ReplacedExports,
    entry_key: Option<&str>,
    inline_named_reducers: bool,
    effects: &SharedEffects,
) -> (LinModule, Vec<lin_common::Diagnostic>) {
    // Monomorphization: materialize concrete copies of generic functions (single-module
    // `identity$Int32` AND cross-module `std_array_map$…`) and route calls to them BEFORE lowering,
    // so the backend emits native unboxed scalars. The clone is taken only when the module actually
    // uses a generic function (its own or an imported one); ordinary modules skip it entirely and
    // lower byte-for-byte as before.
    let mut diagnostics = Vec::new();
    // Build a mutable owned copy: either the monomorphized version (if the module uses generics)
    // or a fresh clone (for the sinking pass below). We always need a mutable copy.
    let mut owned: TypedModule = if crate::monomorphize::module_uses_generic(module, imports) {
        let mut m = module.clone();
        // An entry that importers call back keeps every generic original: an importer that does not
        // specialise a call issues a boxed `Named` call to `{module_key}_{name}`.
        diagnostics = if entry_key.is_some() {
            crate::monomorphize::monomorphize_entry_with_imports(&mut m, imports, replaced)
        } else {
            crate::monomorphize::monomorphize_with_imports(&mut m, imports, replaced)
        };
        m
    } else {
        module.clone()
    };
    // #298: give the entry's top-level functions their import-style symbols (a cross-module
    // specialisation keeps its own name: it is local to this module).
    let entry_module_key = entry_key.map(mangle_module_key);
    if let Some(mk) = &entry_module_key {
        let spec_slots: std::collections::HashSet<usize> = owned.spec_origins.keys().copied().collect();
        for stmt in owned.statements.iter_mut() {
            if let TypedStmt::Val { slot, value: TypedExpr::Function { name: Some(n), .. }, .. } = stmt {
                if !spec_slots.contains(slot) {
                    *n = format!("{}_{}", mk, n);
                }
            }
        }
    }
    // Val-sinking pass (R3-C): move pure `val` bindings that are only used in one branch of an
    // immediately-following `if` into that branch, so they are not computed on the other path.
    // Runs after monomorphization (slot numbering is stable) and before lowering, so the lowerer
    // emits allocation+RC only when the branch is taken.
    crate::sink_pure_val::run(&mut owned);
    crate::to_string::run(&mut owned, replaced);
    let module: &TypedModule = &owned;

    let mut ctx = LowerCtx::new();
    ctx.splice_helpers = inline_named_reducers;
    named_callback::note(module, &mut ctx);
    ctx.thread_visible = module.thread_visible.iter().copied().collect();
    ctx.replaced_syms = replaced_symbols(replaced);
    // A mocked export is not the body the module declares.
    if replaced.is_empty() {
        ctx.effects = EffectIndex::new(module, imports, effects);
        ctx.unwritten_params = crate::monomorphize::unwritten_params(module, imports, true);
    }
    ctx.intrinsics = module.intrinsics.clone();
    ctx.next_slot = crate::monomorphize::max_slot(module) + 1;
    for stmt in &module.statements {
        natural_order::note(stmt, &mut ctx.natural_orders);
        sort_keys::note(stmt, &mut ctx.sort_keys);
    }

    // Allocate the main function id FIRST so it is FuncId(0): codegen names the
    // FuncId(0) function "main", and everything else `__lin_fn_<id>` or its own name.
    let main_id = ctx.alloc_func_id();

    // Pre-collect global function slot assignments so cross-references work.
    let mut global_fn_slots: HashMap<usize, FuncId> = HashMap::new();
    for stmt in &module.statements {
        if let TypedStmt::Val {
            slot,
            value: TypedExpr::Function { name, params, thread_bound, body, .. },
            ..
        } = stmt
        {
            let fid = ctx.alloc_func_id();
            if *thread_bound {
                ctx.thread_bound_fns.insert(fid);
            }
            global_fn_slots.insert(*slot, fid);
            ctx.global_fn_params.insert(*slot, params.iter().map(|p| p.ty.clone()).collect());
            if inline_named_reducers {
                ctx.note_record_reducer(*slot, stmt);
            }
            // WAVE D: tag a monomorphized `std/iter` `flatMap` specialization so the fusion engine's
            // `combinator_callee_name` can recognise its call. The spec's `name` is the original
            // export name (`flatMap`) or a mangled monomorph (`flatMap$Int32_…`); match the base.
            // Also tag `some`/`every`/`find` specs so the global-fn-slot path in `lower_call` can
            // redirect them to the IR intrinsic lowering with the original call-site lambda visible.
            // Gate on `spec_origins` containing this slot with origin "std/iter" so user-defined
            // functions named `find`/`some`/`every` are never mistakenly redirected.
            if let Some(n) = name {
                ctx.tag_reader_spec(*slot, n, module.spec_origins.get(slot));
                if let Some(base) = combinator_base_name(n) {
                    let is_stdlib_spec = base == "flatMap"
                        || module.spec_origins.get(slot).is_some_and(|o| o == combinator_origin(base));
                    if is_stdlib_spec {
                        ctx.combinator_spec_slots.insert(*slot, base);
                    }
                }
                // Tag a monomorphized flat-producer spec (`arrayAllocateFilled$Int32`, …) so
                // `is_provably_flat_producer` recognises its result as a flat buffer. Gate on a
                // trusted std/iter|std/array origin so a user fn named `range` is never tagged.
                if params.len() == 1 && is_std_spec(n, "std/object", "entries", module.spec_origins.get(slot)) {
                    ctx.entries_spec_slots.insert(*slot);
                }
                if params.len() == 1 && is_std_spec(n, "std/object", "fromEntries", module.spec_origins.get(slot)) {
                    ctx.from_entries_spec_slots.insert(*slot);
                }
                if is_std_spec(n, "std/array", "reverse", module.spec_origins.get(slot)) {
                    ctx.reverse_spec_slots.insert(*slot);
                }
                if is_std_spec(n, "std/array", "push", module.spec_origins.get(slot)) {
                    ctx.push_spec_slots.insert(*slot);
                }
                if is_std_spec(n, "std/array", "at", module.spec_origins.get(slot)) {
                    ctx.at_spec_slots.insert(*slot);
                }
                if is_std_spec(n, "std/object", "omit", module.spec_origins.get(slot)) {
                    ctx.omit_spec_slots.insert(*slot);
                }
                if is_std_spec(n, "std/object", "merge", module.spec_origins.get(slot)) {
                    ctx.merge_spec_slots.insert(*slot);
                }
                if is_std_spec(n, "std/iter", "iterOf", module.spec_origins.get(slot)) {
                    ctx.iter_of_spec_slots.insert(*slot);
                }
                if inline_spec::INLINED_SPECS.iter().any(|(export, origin)| is_std_spec(n, origin, export, module.spec_origins.get(slot))) {
                    ctx.inlined_spec_bodies.insert(*slot, (params.clone(), (**body).clone()));
                }
                if is_std_spec(n, "std/object", "keys", module.spec_origins.get(slot)) {
                    ctx.keys_spec_slots.insert(*slot);
                }
                if is_std_spec(n, "std/object", "values", module.spec_origins.get(slot)) {
                    ctx.values_spec_slots.insert(*slot);
                }
                if is_flat_producer_spec_name(n)
                    && module.spec_origins.get(slot).map(|o| o == "std/iter" || o == "std/array").unwrap_or(false)
                {
                    ctx.flat_producer_spec_slots.insert(*slot);
                }
                // Tag monomorphized `range` specs so `range_for_bounds` can fuse a
                // `range(…).for(f)` call whose receiver is a global-fn-slots spec rather than
                // an intrinsic or import slot. Arity distinguishes 2-arg (no step) from 3-arg.
                if is_range_spec_name(n)
                    && module.spec_origins.get(slot).map(|o| o == "std/iter").unwrap_or(false)
                {
                    match params.len() {
                        2 => { ctx.range2_spec_slots.insert(*slot); }
                        3 => { ctx.range3_spec_slots.insert(*slot); }
                        _ => {}
                    }
                }
            }
        }
    }
    ctx.global_fn_slots = global_fn_slots.clone();
    register_call_aliases(module, None, &Default::default(), &mut ctx);
    bind_to_thread(module, &mut ctx);
    // D3b: record cross-module monomorphized spec slots so the call lowering can apply
    // array-element / container-insertion slot projection instead of anon-param sharing.
    ctx.spec_origin_slots = module.spec_origins.keys().copied().collect();

    // Pre-scan for `var` slots mutably captured by closures — these become heap cells.
    for stmt in &module.statements {
        collect_mutable_capture_slots_stmt(stmt, &mut ctx.mutable_cell_slots);
    }
    // Pre-scan for owning-typed `var` slots reassigned inside an `if`/`match` branch — these also
    // become heap cells (a plain SSA temp can't release-old / merge ownership across the join).
    {
        let mut owning_vars: HashMap<usize, Type> = HashMap::new();
        for stmt in &module.statements {
            collect_branch_reassigned_var_slots_stmt(
                stmt,
                false,
                &mut owning_vars,
                &mut ctx.branch_reassigned_var_slots,
            );
        }
    }

    // Top-level non-function vals AND top-level vars become module globals so closures can
    // read them (closures can't see `main`'s SSA temps). A top-level `var` additionally needs
    // its writes mirrored to the global — both at its definition and at every reassignment,
    // including reassignments inside closures (see TypedStmt::Var and LocalSet lowering).
    for stmt in &module.statements {
        match stmt {
            TypedStmt::Val { slot, value, ty, .. } if !matches!(value, TypedExpr::Function { .. }) => {
                ctx.global_val_slots.insert(*slot, ty.clone());
            }
            TypedStmt::Var { slot, ty, .. } => {
                ctx.global_val_slots.insert(*slot, ty.clone());
                ctx.global_var_slots.insert(*slot);
            }
            // Destructured bindings (and `...rest`) are immutable top-level vals too: publish
            // them as globals so closures/functions can read them (issue #94).
            TypedStmt::Destructure { fields, rest, .. } => {
                for (_, slot, ty) in fields {
                    ctx.global_val_slots.insert(*slot, ty.clone());
                }
                if let Some(rs) = rest {
                    ctx.global_val_slots.insert(*rs, Type::TypeVar(u32::MAX));
                }
            }
            TypedStmt::ArrayDestructure { elements, rest, .. } => {
                for (_, slot, ty) in elements {
                    ctx.global_val_slots.insert(*slot, ty.clone());
                }
                if let Some((rs, rty)) = rest {
                    ctx.global_val_slots.insert(*rs, rty.clone());
                }
            }
            _ => {}
        }
    }

    // #298: guard the entry's top-level `val`/`var` globals with once-guarded init functions (emitted
    // where `main` reaches each definition), so an importer that reads one before `main` has run its
    // definition triggers the definition instead of reading an uninitialised global. A `var` held in
    // a heap cell (captured/branch-reassigned) is not a global and is left as it was.
    if let Some(mk) = &entry_module_key {
        ctx.lazy_global_init = true;
        for (i, stmt) in module.statements.iter().enumerate() {
            // Every global slot this statement binds (a destructuring binds several).
            let bound: Vec<(usize, Type)> = match stmt {
                TypedStmt::Val { slot, value, ty, .. } if !matches!(value, TypedExpr::Function { .. }) => vec![(*slot, ty.clone())],
                TypedStmt::Var { slot, ty, .. } if !ctx.slot_is_cell(*slot) => vec![(*slot, ty.clone())],
                TypedStmt::Destructure { fields, rest, .. } => fields
                    .iter()
                    .map(|(_, sl, t)| (*sl, t.clone()))
                    .chain(rest.iter().map(|sl| (*sl, Type::TypeVar(u32::MAX))))
                    .collect(),
                TypedStmt::ArrayDestructure { elements, rest, .. } => elements
                    .iter()
                    .map(|(_, sl, t)| (*sl, t.clone()))
                    .chain(rest.iter().map(|(sl, t)| (*sl, t.clone())))
                    .collect(),
                _ => continue,
            };
            if bound.is_empty() || !bound.iter().all(|(sl, _)| ctx.global_val_slots.contains_key(sl)) {
                continue;
            }
            let sym = format!("{}__entry_init_{}", mk, i);
            for (sl, _) in &bound {
                ctx.entry_lazy.insert(*sl, sym.clone());
            }
            ctx.entry_stmt_init.insert(i, (sym, bound));
        }
    }

    // Pre-register default-argument adapters for EVERY top-level function before lowering any
    // body. A default-fill call dispatches to `default_adapters[(fid, k)]`; that entry must exist
    // by the time the call is lowered. Because a call site (in `main` or an earlier function) can
    // precede the callee's own `Val` statement — most acutely for monomorphized generic specs,
    // which are appended AFTER the call sites that reference them — registering lazily per-`Val`
    // (as `lower_stmt` also does, idempotently) is too late. Do it up front here.
    for stmt in &module.statements {
        if let TypedStmt::Val {
            slot,
            value: TypedExpr::Function { name: Some(name), params, ret_type, span: fn_span, .. },
            ..
        } = stmt
        {
            if let Some(&fid) = ctx.global_fn_slots.get(slot) {
                register_default_adapters(fid, *slot, name, params, ret_type, *fn_span, &mut ctx);
            }
        }
    }

    // Build the top-level "main" function containing module-level statements.
    let mut builder = FuncBuilder::new(main_id, None, vec![], false, Type::Int32, ctx.intrinsics.clone());

    for (i, stmt) in module.statements.iter().enumerate() {
        if let Some((sym, bound)) = ctx.entry_stmt_init.get(&i).cloned() {
            emit_entry_init_fn(stmt, i as u32, i as u64, &sym, &bound, &mut ctx);
            let dst = builder.alloc_temp(Type::Null);
            builder.emit(Instruction::Call { dst, callee: CallTarget::Named(sym), args: vec![], ret_ty: Type::Null });
            if !matches!(stmt, TypedStmt::Var { .. }) {
                // `main` reads each (now initialised) binding from its global from here on.
                for (slot, ty) in bound {
                    let read = TypedExpr::LocalGet { slot, ty, span: Span::dummy() };
                    let t = lower_expr(&read, &mut builder, &mut ctx);
                    builder.slots.insert(slot, t);
                }
            }
            continue;
        }
        lower_stmt(stmt, &mut builder, &mut ctx);
    }

    // Return 0 from main.
    let zero = builder.const_temp(Const::Int(0, Type::Int32));
    builder.terminate(Terminator::Return(Some(zero)));
    builder.seal();

    let main_fn = builder.finish();
    ctx.functions.push(main_fn);

    // ADR-036: emit each test `replace` body under the import export's CANONICAL mangled symbol
    // (`{module_key}_{name}` for functions, `{sym}__val` for vals). The replaced export's own
    // module skipped emitting that symbol (see `lower_import_module_with_imports`'s
    // `replaced_exports` handling), so the single LLVM definition is the mock — every caller,
    // however the import path is spelled, resolves to it. Lowered AFTER `main` so any sibling
    // top-level fns the body references are already in `global_fn_slots`.
    lower_replacements(&module.replacements, &mut ctx);

    if let Some(mk) = &entry_module_key {
        emit_global_val_wrappers(module, mk, &mut ctx);
    }

    // Synthesize default-argument adapters queued during the main pass. Each lowers into
    // ctx.pending_functions (drained below).
    let adapters = std::mem::take(&mut ctx.pending_adapters);
    for spec in &adapters {
        lower_adapter(spec, None, &mut ctx);
    }

    // Compile nested functions collected during lowering.
    while let Some(pending) = ctx.pending_functions.pop() {
        ctx.functions.push(pending);
    }

    // Coverage: stamp each cross-module specialization's origin module path onto its LinFunction so
    // codegen attributes the spec's regions to the generic definition's source file. `spec_origins`
    // is keyed by the spec's top-level slot; `global_fn_slots` maps that to its FuncId.
    set_coverage_origins(&mut ctx.functions, &global_fn_slots, &module.spec_origins);

    let reading_params = reading_functions(&ctx.unwritten_params, &global_fn_slots);
    let lin_module = LinModule {
        functions: ctx.functions,
        global_fn_slots,
        intrinsics: ctx.intrinsics,
        default_descriptors: ctx.default_descriptors,
        heap_facts: None, immutable: None, imported: false, initialises: std::mem::take(&mut ctx.initialises), reading_params,
        foreign_symbols: std::mem::take(&mut ctx.foreign_symbols),
    };
    // Lowering errors recorded by this module (and by imports lowered before it on this thread).
    diagnostics.extend(take_lowering_errors());
    (lin_module, diagnostics)
}

fn reading_functions(params: &HashMap<(usize, usize), bool>, slots: &HashMap<usize, FuncId>) -> Vec<(FuncId, usize)> {
    params.iter().filter(|(_, only_reads)| **only_reads).filter_map(|((slot, i), _)| Some((*slots.get(slot)?, *i))).collect()
}

/// The module's `var`s, thread-bound imports and the top-level functions reaching either.
fn bind_to_thread(module: &TypedModule, ctx: &mut LowerCtx) {
    ctx.thread_bound_imports = module.thread_bound_imports.clone();
    let mut bound = module.thread_bound_imports.clone().into_iter().collect::<std::collections::HashSet<_>>();
    bound.extend(module.statements.iter().filter_map(|s| match s {
        TypedStmt::Var { slot, .. } => Some(*slot),
        _ => None,
    }));
    let fns: Vec<(usize, &TypedExpr, bool)> = module
        .statements
        .iter()
        .filter_map(|s| match s {
            TypedStmt::Val { slot, value: value @ TypedExpr::Function { thread_bound, .. }, .. } => {
                Some((*slot, value, *thread_bound))
            }
            _ => None,
        })
        .collect();
    let mut grew = true;
    while grew {
        grew = false;
        for &(slot, value, marked) in &fns {
            if !bound.contains(&slot) && (marked || refers_to_any(value, &bound)) {
                bound.insert(slot);
                grew = true;
                if let Some(&fid) = ctx.global_fn_slots.get(&slot) {
                    ctx.thread_bound_fns.insert(fid);
                }
            }
        }
    }
    ctx.thread_bound_slots = bound;
}

pub(crate) fn refers_to_any(e: &TypedExpr, slots: &std::collections::HashSet<usize>) -> bool {
    if let TypedExpr::LocalGet { slot, .. } | TypedExpr::LocalSet { slot, .. } = e {
        if slots.contains(slot) {
            return true;
        }
    }
    let mut found = false;
    lin_check::typed_ir::for_each_child(e, &mut |c| found = found || refers_to_any(c, slots));
    found
}

/// The wrappers importers call for a module's non-function `val`s; each reads the module's own global
/// (initialised once), so there is one value shared with every importer.
///   `{module_key}_{name}__valref`: BORROWED (no retain, nothing for the caller to release) — the
///   global lives for the whole program and a `val` is never reassigned, so a reader borrows it
///   exactly as a closure reads a global of its own module. Importers call this one.
///   `{module_key}_{name}__val`: an owned read (for code re-homed from the module by a generic).
fn emit_global_val_wrappers(module: &TypedModule, mk: &str, ctx: &mut LowerCtx) {
    for stmt in &module.statements {
        if let TypedStmt::Val { slot, value, ty, name: Some(name), .. } = stmt {
            if ctx.literal_val_slots.contains(slot) {
                for suffix in [BORROWED_VAL_SUFFIX, "__val"] {
                    let fid = ctx.alloc_func_id();
                    let sym = format!("{}_{}{}", mk, name, suffix);
                    if suffix == BORROWED_VAL_SUFFIX {
                        register_borrowed_val_wrapper(&sym);
                    }
                    let mut wb = FuncBuilder::new(fid, Some(sym), vec![], false, ty.clone(), ctx.intrinsics.clone());
                    let t = lower_expr(value, &mut wb, ctx);
                    let t = coerce_to_slot_type(t, &value.ty(), ty, &mut wb);
                    wb.terminate(Terminator::Return(Some(t)));
                    wb.seal();
                    ctx.functions.push(wb.finish());
                }
                continue;
            }
            if matches!(value, TypedExpr::Function { .. }) || !ctx.global_val_slots.contains_key(slot) {
                continue;
            }
            for borrowed in [true, false] {
                let fid = ctx.alloc_func_id();
                let sym = format!("{}_{}{}", mk, name, if borrowed { BORROWED_VAL_SUFFIX } else { "__val" });
                if borrowed {
                    register_borrowed_val_wrapper(&sym);
                }
                let mut wb = FuncBuilder::new(fid, Some(sym), vec![], false, ty.clone(), ctx.intrinsics.clone());
                let t = if borrowed {
                    ensure_entry_init(*slot, &mut wb, ctx);
                    let g = wb.alloc_temp(ty.clone());
                    wb.emit(Instruction::GlobalValGet { dst: g, slot: *slot, ty: ty.clone(), immutable: false });
                    g
                } else {
                    let read = TypedExpr::LocalGet { slot: *slot, ty: ty.clone(), span: Span::dummy() };
                    lower_expr(&read, &mut wb, ctx)
                };
                if matches!(ty, Type::Null | Type::Never) {
                    wb.terminate(Terminator::Return(None));
                } else {
                    wb.terminate(Terminator::Return(Some(t)));
                }
                wb.seal();
                ctx.functions.push(wb.finish());
            }
        }
    }
}

/// Symbol suffix of the generated wrapper that returns a BORROWED reference to a module's `val`
/// (see `emit_global_val_wrappers`).
pub(crate) const BORROWED_VAL_SUFFIX: &str = "__valref";

static BORROWED_VAL_WRAPPERS: std::sync::Mutex<Option<std::collections::HashSet<String>>> =
    std::sync::Mutex::new(None);

/// Record a generated borrowed-read wrapper symbol (`{module_key}_{name}__valref` of a known exported
/// `val`), at its definition and at every importer's binding to it, so the ownership passes can tell
/// it from a user function that merely ends in the same suffix.
pub(crate) fn register_borrowed_val_wrapper(sym: &str) {
    BORROWED_VAL_WRAPPERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .insert(sym.to_string());
}

/// True for a symbol registered as a generated borrowed-read wrapper. The ownership passes and
/// verifiers recognise a call to or a definition of one through this, the single place the
/// convention lives.
pub(crate) fn is_borrowed_val_wrapper(sym: &str) -> bool {
    sym.ends_with(BORROWED_VAL_SUFFIX)
        && BORROWED_VAL_WRAPPERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|s| s.contains(sym))
}

/// A `val` bound directly to a scalar or string literal: a compile-time constant needing no storage.
fn is_literal_val(value: &TypedExpr, ty: &Type) -> bool {
    matches!(
        value,
        TypedExpr::IntLit(..) | TypedExpr::FloatLit(..) | TypedExpr::StringLit(..) | TypedExpr::BoolLit(..)
    ) && !is_union_ty(ty)
}

/// Process-wide id of one module definition's once-guard (`lin_entry_begin`/`lin_entry_end` key a
/// single table shared by every module): a 64-bit hash of the module key and statement index.
fn init_guard_id(module_key: &str, stmt_index: usize) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in module_key.bytes().chain([0u8]).chain(stmt_index.to_le_bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h | (1 << 63)
}

/// Ends the name of the function holding a once-guarded definition, which codegen keeps out of line
/// so that the check in front of it can be inlined.
pub const ONCE_SUFFIX: &str = "__once";

/// Emit the once-guarded init function for one top-level definition (#298): `if done return;` and a
/// call to a second function, `r = lin_entry_begin(id); if r == 2 or r == 3 fault; if r == 0 return; <definition>; make the bound values
/// immortal; done = true; lin_entry_end(id)`. `lin_entry_begin` (runtime, `entry_once.rs`) makes the
/// definition run exactly once across threads: the same thread re-entering it while it runs is
/// reading the definition during its own initialisation (a runtime fault), another thread waits
/// until it is done. The done flag is a module global per statement, stored release / loaded
/// acquire (codegen `is_init_flag_slot`).
///
/// The value of a `val`/destructuring is a program-lifetime global shared by every thread that
/// reads it, so it is made immortal: retain/release become no-ops and a racing non-atomic count
/// can never free it. A `var` is reassigned, so its values stay ordinary.
fn emit_entry_init_fn(stmt: &TypedStmt, id: u32, rt_id: u64, sym: &str, bound: &[(usize, Type)], ctx: &mut LowerCtx) {
    // A per-statement flag global; ids are small indices, so these never collide with real slots.
    let flag_slot = usize::MAX - 1 - id as usize;
    let once = format!("{}{}", sym, ONCE_SUFFIX);
    let mut check_done = FuncBuilder::new(ctx.alloc_func_id(), Some(sym.to_string()), vec![], false, Type::Null, ctx.intrinsics.clone());
    let slow = check_done.alloc_block("entry_init_slow");
    let ready = check_done.alloc_block("entry_init_ready");
    let flag = check_done.alloc_temp(Type::Bool);
    check_done.emit(Instruction::GlobalValGet { dst: flag, slot: flag_slot, ty: Type::Bool, immutable: false });
    check_done.terminate(Terminator::CondJump { cond: flag, then_block: ready, else_block: slow });
    check_done.switch_to(slow);
    let called = check_done.alloc_temp(Type::Null);
    check_done.emit(Instruction::Call { dst: called, callee: CallTarget::Named(once.clone()), args: vec![], ret_ty: Type::Null });
    check_done.terminate(Terminator::Jump(ready));
    check_done.switch_to(ready);
    check_done.terminate(Terminator::Return(None));
    check_done.seal();
    ctx.functions.push(check_done.finish());

    let fid = ctx.alloc_func_id();
    ctx.initialises.insert(fid, bound.iter().map(|(slot, _)| *slot).collect());
    let mut ib = FuncBuilder::new(fid, Some(once), vec![], false, Type::Null, ctx.intrinsics.clone());
    let begin = ib.alloc_block("entry_init_begin");
    let cycle = ib.alloc_block("entry_init_cycle");
    let not_reentered = ib.alloc_block("entry_init_not_reentered");
    let poisoned_blk = ib.alloc_block("entry_init_poisoned");
    let check = ib.alloc_block("entry_init_check");
    let do_init = ib.alloc_block("entry_init_do");
    let done = ib.alloc_block("entry_init_done");
    ib.terminate(Terminator::Jump(begin));
    ib.switch_to(begin);
    let id_t = ib.const_temp(Const::Int(rt_id as i64, Type::Int64));
    let go = ib.alloc_temp(Type::Int32);
    ib.emit(Instruction::Call { dst: go, callee: CallTarget::Named("lin_entry_begin".to_string()), args: vec![id_t], ret_ty: Type::Int32 });
    let two = ib.const_temp(Const::Int(2, Type::Int32));
    let reentered = ib.alloc_temp(Type::Bool);
    ib.emit(Instruction::Binary { dst: reentered, op: BinOp::Eq, lhs: go, rhs: two, operand_ty: Type::Int32, ty: Type::Bool });
    ib.terminate(Terminator::CondJump { cond: reentered, then_block: cycle, else_block: not_reentered });
    ib.switch_to(not_reentered);
    let three = ib.const_temp(Const::Int(3, Type::Int32));
    let poisoned = ib.alloc_temp(Type::Bool);
    ib.emit(Instruction::Binary { dst: poisoned, op: BinOp::Eq, lhs: go, rhs: three, operand_ty: Type::Int32, ty: Type::Bool });
    ib.terminate(Terminator::CondJump { cond: poisoned, then_block: poisoned_blk, else_block: check });
    ib.switch_to(cycle);
    let name = match stmt {
        TypedStmt::Val { name: Some(n), .. } | TypedStmt::Var { name: Some(n), .. } => n.clone(),
        TypedStmt::Destructure { fields, .. } if !fields.is_empty() => {
            fields.iter().map(|(n, _, _)| n.as_str()).collect::<Vec<_>>().join(", ")
        }
        TypedStmt::Destructure { .. } => "(destructured binding)".to_string(),
        TypedStmt::ArrayDestructure { .. } => "(destructured binding)".to_string(),
        _ => String::new(),
    };
    for (blk, text) in [(cycle, "read during its own initialisation"), (poisoned_blk, "is unavailable: its initialiser faulted")] {
        ib.switch_to(blk);
        let msg = ib.const_temp(Const::Str(format!("value `{}` {}", name, text)));
        let fault_dst = ib.alloc_temp(Type::Null);
        ib.emit(Instruction::Call { dst: fault_dst, callee: CallTarget::Named("lin_type_fault".to_string()), args: vec![msg], ret_ty: Type::Null });
        ib.terminate(Terminator::Unreachable);
    }
    ib.switch_to(check);
    let zero = ib.const_temp(Const::Int(0, Type::Int32));
    let run = ib.alloc_temp(Type::Bool);
    ib.emit(Instruction::Binary { dst: run, op: BinOp::NotEq, lhs: go, rhs: zero, operand_ty: Type::Int32, ty: Type::Bool });
    ib.terminate(Terminator::CondJump { cond: run, then_block: do_init, else_block: done });
    ib.switch_to(do_init);
    lower_stmt(stmt, &mut ib, ctx);
    if !matches!(stmt, TypedStmt::Var { .. }) {
        for (slot, ty) in bound {
            let kind = cell_content_kind(ty).code();
            if kind == 0 || kind == 6 {
                continue;
            }
            let g = ib.alloc_temp(ty.clone());
            ib.emit(Instruction::GlobalValGet { dst: g, slot: *slot, ty: ty.clone(), immutable: false });
            let k = ib.const_temp(Const::Int(kind as i64, Type::UInt8));
            let imm_dst = ib.alloc_temp(Type::Null);
            ib.emit(Instruction::Call { dst: imm_dst, callee: CallTarget::Named("lin_immortalize".to_string()), args: vec![g, k], ret_ty: Type::Null });
        }
    }
    let t = ib.const_temp(Const::Bool(true));
    ib.emit(Instruction::GlobalValSet { slot: flag_slot, value: t, ty: Type::Bool, immutable: false });
    let end_dst = ib.alloc_temp(Type::Null);
    ib.emit(Instruction::Call { dst: end_dst, callee: CallTarget::Named("lin_entry_end".to_string()), args: vec![id_t], ret_ty: Type::Null });
    ib.terminate(Terminator::Jump(done));
    ib.switch_to(done);
    ib.terminate(Terminator::Return(None));
    ib.seal();
    ctx.functions.push(ib.finish());
}

/// Before a read/write of a once-guarded top-level global (an imported module's, or an entry
/// module's that importers can reach), run its once-guarded initialiser (a no-op call once initialised). Nothing for any other slot.
pub(crate) fn ensure_entry_init(slot: usize, builder: &mut FuncBuilder, ctx: &LowerCtx) {
    if let Some(sym) = ctx.entry_lazy.get(&slot) {
        let dst = builder.alloc_temp(Type::Null);
        builder.emit(Instruction::Call { dst, callee: CallTarget::Named(sym.clone()), args: vec![], ret_ty: Type::Null });
    }
}

thread_local! {
    /// Errors found while lowering (a representation the lowerer cannot convert soundly). Drained
    /// into the main module's diagnostics, which abort the build. Imports are lowered before the
    /// main module, on the same thread.
    static LOWERING_ERRORS: std::cell::RefCell<Vec<lin_common::Diagnostic>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn push_lowering_error(d: lin_common::Diagnostic) {
    LOWERING_ERRORS.with(|e| e.borrow_mut().push(d));
}

pub fn take_lowering_errors() -> Vec<lin_common::Diagnostic> {
    LOWERING_ERRORS.with(|e| std::mem::take(&mut *e.borrow_mut()))
}

fn is_std_spec(name: &str, module: &str, export: &str, origin: Option<&String>) -> bool {
    name.split('$').next() == Some(export) && origin.is_some_and(|o| o == module)
}

/// Stamp `LinFunction.coverage_origin` for cross-module monomorphized specializations. `spec_origins`
/// maps each specialization's top-level `val` slot to its origin module path; `global_fn_slots` maps
/// that slot to the FuncId of the emitted function. Shared by the main and import lowering paths.
fn set_coverage_origins(
    functions: &mut [LinFunction],
    global_fn_slots: &HashMap<usize, FuncId>,
    spec_origins: &HashMap<usize, String>,
) {
    if spec_origins.is_empty() {
        return;
    }
    let mut fid_origin: HashMap<FuncId, String> = HashMap::new();
    for (slot, origin) in spec_origins {
        if let Some(&fid) = global_fn_slots.get(slot) {
            fid_origin.insert(fid, origin.clone());
        }
    }
    for f in functions.iter_mut() {
        if let Some(origin) = fid_origin.get(&f.id) {
            f.coverage_origin = Some(origin.clone());
        }
    }
}

/// Whether calls through `hops` may go straight to the last: none before it is mocked, which would
/// replace what the later ones see.
fn alias_holds(hops: &[lin_check::fn_alias::Hop], module_key: Option<&str>, ctx: &LowerCtx) -> bool {
    hops.split_last().is_some_and(|(_, before)| {
        before.iter().all(|hop| {
            let key = hop.module.as_deref().map(mangle_module_key).or_else(|| module_key.map(str::to_string));
            key.is_none_or(|key| !ctx.replaced_syms.contains(&format!("{}_{}", key, hop.symbol)))
        })
    })
}

/// Records the module's top-level `val`s that only name a function, for `lower_call`.
fn register_call_aliases(
    module: &TypedModule,
    module_key: Option<&str>,
    replaced_exports: &std::collections::HashSet<String>,
    ctx: &mut LowerCtx,
) {
    let aliases = lin_check::fn_alias::function_aliases(module);
    if aliases.is_empty() {
        return;
    }
    for stmt in &module.statements {
        let TypedStmt::Val { slot, ty: Type::Function { params, .. }, name, .. } = stmt else { continue };
        let Some(alias) = aliases.get(slot) else { continue };
        if name.as_ref().is_some_and(|n| replaced_exports.contains(n)) || !alias_holds(&alias.hops, module_key, ctx) {
            continue;
        }
        match (alias.local, alias.hops.last()) {
            (Some(function), _) => {
                ctx.alias_slots.insert(*slot, function);
            }
            (None, Some(lin_check::fn_alias::Hop { module: Some(path), symbol })) => {
                let sym = format!("{}_{}", mangle_module_key(path), symbol);
                ctx.alias_syms.insert(*slot, (sym, params.clone()));
            }
            _ => {}
        }
    }
}

/// Lower an IMPORTED TypedModule to a LinModule for the IR pipeline.
///
/// Unlike `lower_module`, this does NOT emit a `main`; instead it lowers every top-level
/// exported binding so the importing module can resolve it by mangled symbol name:
///   - exported FUNCTIONS become `LinFunction`s named `{module_key}_{name}`, compiled with
///     their declared concrete signature (NOT the uniform boxed closure ABI) — the importer
///     resolves them via `CallTarget::Named` and builds the call from the declared types.
///   - every top-level NON-FUNCTION val (including one of function type built by a call) is one
///     module global initialised at most once by a once-guarded init function; importers read it
///     through the borrowed `{module_key}_{name}__valref` wrapper (an owned `__val` wrapper also
///     exists for re-homed generic code). Top-level `var`s and destructured bindings use the same
///     per-definition once-guarded initialisation.
///
/// `module_key` is `mangle_module_key(path)`. Sibling references (function→function) resolve
/// through `global_fn_slots` (Direct calls to the mangled symbols); cross-module imports,
/// foreign bindings, and intrinsics resolve exactly as in the main lowering.
pub fn lower_import_module(module: &TypedModule, module_key: &str) -> LinModule {
    let no_imports: std::collections::BTreeMap<String, TypedModule> = Default::default();
    let no_replaced: std::collections::HashSet<String> = std::collections::HashSet::new();
    lower_import_module_with_imports(module, module_key, &no_imports, &no_replaced, &HashMap::new(), true, &SharedEffects::default())
}

/// Like `lower_import_module`, but with the program's already-typed imported modules so an import
/// that ITSELF makes cross-module generic calls (e.g. `examples/report` → `std/array.reduce`) gets
/// those calls specialized here instead of falling to the boxed type-erased generic (which returns
/// `AnyVal` and crashes a concrete-scalar use site). Mirrors the top-level `lower_module_with_imports`
/// monomorphization, but keeps every generic original (external importers may still call them
/// boxed). No-op (byte-identical lowering) when the module neither defines nor uses any generic.
pub fn lower_import_module_with_imports(
    module: &TypedModule,
    module_key: &str,
    imports: &std::collections::BTreeMap<String, TypedModule>,
    replaced_exports: &std::collections::HashSet<String>,
    all_replaced: &crate::monomorphize::ReplacedExports,
    inline_named_reducers: bool,
    effects: &SharedEffects,
) -> LinModule {
    // Monomorphize this import's generic calls: its OWN single-module sibling calls (e.g. stdlib
    // `sum`/`min` calling the now-generic `reduce`) AND any CROSS-MODULE generic call it makes into
    // its imports (resolved via `imports`). Without this, such a call gets a concrete `result_type`
    // from the checker but lowers to the boxed generic symbol — a representation mismatch that
    // crashes codegen. Generic originals are all KEPT (external importers may issue a boxed `Named`
    // call to them). No-op for a module that neither defines nor uses a generic (byte-identical).
    let mut owned: TypedModule = if crate::monomorphize::module_uses_generic(module, imports) {
        let mut m = module.clone();
        for d in crate::monomorphize::monomorphize_import_with_imports(&mut m, imports, all_replaced, replaced_exports) {
            if d.severity == lin_common::Severity::Error {
                push_lowering_error(d);
            }
        }
        m
    } else {
        module.clone()
    };
    // Val-sinking pass: same pass applied to imported modules so the optimization fires in
    // imported module bodies (e.g. raptor-algorithm-factory's sortedTrips.for callback).
    crate::sink_pure_val::run(&mut owned);
    crate::to_string::run(&mut owned, all_replaced);
    let module: &TypedModule = &owned;

    let mut ctx = LowerCtx::new();
    ctx.splice_helpers = inline_named_reducers;
    named_callback::note(module, &mut ctx);
    ctx.thread_visible = module.thread_visible.iter().copied().collect();
    ctx.replaced_syms = replaced_symbols(all_replaced);
    if all_replaced.is_empty() {
        ctx.effects = EffectIndex::new(module, imports, effects);
        ctx.unwritten_params = crate::monomorphize::unwritten_params(module, imports, true);
    }
    ctx.intrinsics = module.intrinsics.clone();
    ctx.next_slot = crate::monomorphize::max_slot(module) + 1;
    for stmt in &module.statements {
        let mocked = matches!(stmt, TypedStmt::Val { name: Some(name), .. } if replaced_exports.contains(name));
        if !mocked {
            natural_order::note(stmt, &mut ctx.natural_orders);
            sort_keys::note(stmt, &mut ctx.sort_keys);
        }
    }

    // Pre-assign a FuncId + mangled symbol name to every top-level function so sibling
    // Direct calls (and the importer's Named calls) resolve to the same symbol.
    let mut global_fn_slots: HashMap<usize, FuncId> = HashMap::new();
    let mut fn_names: HashMap<FuncId, String> = HashMap::new();
    for stmt in &module.statements {
        if let TypedStmt::Val {
            slot,
            value: TypedExpr::Function { name: Some(name), params, body, .. },
            ty,
            ..
        } = stmt
        {
            ctx.global_fn_params.insert(*slot, params.iter().map(|p| p.ty.clone()).collect());
            if inline_spec::INLINED_SPECS.iter().any(|(export, origin)| is_std_spec(name, origin, export, module.spec_origins.get(slot))) {
                ctx.inlined_spec_bodies.insert(*slot, (params.clone(), (**body).clone()));
            }
            // ADR-036: a `replace`d export is NOT emitted here. Route its slot through
            // `import_fn_slots` to the canonical symbol so even THIS module's internal sibling
            // calls become `Named` calls to the symbol the main (test) module will define. The
            // single LLVM symbol then resolves to the mock for every caller. No FuncId / body.
            if replaced_exports.contains(name) {
                let sym = format!("{}_{}", module_key, name);
                let param_tys: Vec<Type> = match ty {
                    Type::Function { params, .. } => params.clone(),
                    _ => vec![],
                };
                ctx.import_fn_slots.insert(*slot, (sym, param_tys));
                continue;
            }
            let fid = ctx.alloc_func_id();
            global_fn_slots.insert(*slot, fid);
            if inline_named_reducers {
                ctx.note_record_reducer(*slot, stmt);
            }
            fn_names.insert(fid, format!("{}_{}", module_key, name));
            // Stdlib-internal combinator call (e.g. `map`'s body calls the sibling `for`):
            // record the callback arg index so cells captured by the closure passed to it stay
            // freeable. Restricted to `std/iter`, which owns the combinator exports (ADR-038);
            // a Stream receiver bypasses this path entirely (the stream redirect returns before
            // the callback arg is lowered, so a lazily-retained stream callback never gets the
            // safe context — see the stream-combinator dispatch in `lower_call`).
            if module_key == "std_iter" {
                if let Some(idx) = safe_combinator_callback_index(name) {
                    ctx.safe_combinator_slots.insert(*slot, idx);
                }
            }
            // Tag monomorphized specs of `std/iter` `some`/`every`/`find`/`flatMap` so the
            // global-fn-slot path in `lower_call` can redirect them to the IR intrinsic lowering
            // with the original call-site lambda visible. Same gate as in `lower_module`:
            // require spec_origins to confirm this is a stdlib-derived spec, not a user function.
            ctx.tag_reader_spec(*slot, name, module.spec_origins.get(slot));
            if let Some(base) = combinator_base_name(name) {
                let is_stdlib_spec = base == "flatMap"
                    || module.spec_origins.get(slot).is_some_and(|o| o == combinator_origin(base));
                if is_stdlib_spec {
                    ctx.combinator_spec_slots.insert(*slot, base);
                }
            }
            if matches!(ty, Type::Function { params, .. } if params.len() == 1)
                && is_std_spec(name, "std/object", "entries", module.spec_origins.get(slot))
            {
                ctx.entries_spec_slots.insert(*slot);
            }
            if is_std_spec(name, "std/object", "fromEntries", module.spec_origins.get(slot)) {
                ctx.from_entries_spec_slots.insert(*slot);
            }
            if is_std_spec(name, "std/array", "reverse", module.spec_origins.get(slot)) {
                ctx.reverse_spec_slots.insert(*slot);
            }
            if is_std_spec(name, "std/array", "push", module.spec_origins.get(slot)) {
                ctx.push_spec_slots.insert(*slot);
            }
            if is_std_spec(name, "std/array", "at", module.spec_origins.get(slot)) {
                ctx.at_spec_slots.insert(*slot);
            }
            if is_std_spec(name, "std/object", "omit", module.spec_origins.get(slot)) {
                ctx.omit_spec_slots.insert(*slot);
            }
            if is_std_spec(name, "std/object", "merge", module.spec_origins.get(slot)) {
                ctx.merge_spec_slots.insert(*slot);
            }
            if is_std_spec(name, "std/iter", "iterOf", module.spec_origins.get(slot)) {
                ctx.iter_of_spec_slots.insert(*slot);
            }
            if is_std_spec(name, "std/object", "keys", module.spec_origins.get(slot)) {
                ctx.keys_spec_slots.insert(*slot);
            }
            if is_std_spec(name, "std/object", "values", module.spec_origins.get(slot)) {
                ctx.values_spec_slots.insert(*slot);
            }
            // See `lower_module`: tag a monomorphized flat-producer spec so its result reads flat.
            if is_flat_producer_spec_name(name)
                && module.spec_origins.get(slot).map(|o| o == "std/iter" || o == "std/array").unwrap_or(false)
            {
                ctx.flat_producer_spec_slots.insert(*slot);
            }
            // Tag monomorphized `range` specs (mirrors lower_module's population).
            if is_range_spec_name(name)
                && module.spec_origins.get(slot).map(|o| o == "std/iter").unwrap_or(false)
            {
                let param_count = match ty {
                    Type::Function { params, .. } => params.len(),
                    _ => 0,
                };
                match param_count {
                    2 => { ctx.range2_spec_slots.insert(*slot); }
                    3 => { ctx.range3_spec_slots.insert(*slot); }
                    _ => {}
                }
            }
        }
    }
    ctx.global_fn_slots = global_fn_slots.clone();
    register_call_aliases(module, Some(module_key), replaced_exports, &mut ctx);
    bind_to_thread(module, &mut ctx);

    // A `replace`d `val` is mocked by the test module's owned `{module_key}_{name}__val` wrapper, so
    // reads of it from inside this module resolve to the mock like every other caller's. Every other
    // top-level non-function `val` becomes a module global below (registered once the mutable-capture
    // pre-scan has run) that all readers share.
    for stmt in &module.statements {
        if let TypedStmt::Val { slot, value, ty, name: Some(name), .. } = stmt {
            if matches!(value, TypedExpr::Function { .. }) || !replaced_exports.contains(name) { continue; }
            let wrapper = format!("{}_{}__val", module_key, name);
            ctx.import_val_slots.insert(*slot, (wrapper, ty.clone()));
        }
    }

    // Mutable-capture pre-scan (heap cells) — same as the main lowering.
    for stmt in &module.statements {
        collect_mutable_capture_slots_stmt(stmt, &mut ctx.mutable_cell_slots);
    }
    // Branch-reassigned owning-`var` pre-scan (heap cells) — same as the main lowering.
    {
        let mut owning_vars: HashMap<usize, Type> = HashMap::new();
        for stmt in &module.statements {
            collect_branch_reassigned_var_slots_stmt(
                stmt,
                false,
                &mut owning_vars,
                &mut ctx.branch_reassigned_var_slots,
            );
        }
    }

    // Every top-level non-function `val`, `var` and destructured binding is ONE module global,
    // initialised once by a once-guarded per-definition init function (`lin_entry_begin`) that every
    // reader runs first (`ensure_entry_init`): a `val`'s initialiser runs at most once per program,
    // and a `var` is persistent shared state an exported function mutates. Initialisation stays lazy
    // per definition, which import cycles rely on. A `var` that is
    // mutably captured by a closure is already a heap cell (MakeCell) — that path takes priority in
    // `lower_stmt`, so it is NOT also made a global (the global would never be written and reads
    // would route to it incorrectly).
    ctx.lazy_global_init = true;
    let mut init_stmts: Vec<(usize, String, Vec<(usize, Type)>)> = Vec::new();
    for (i, stmt) in module.statements.iter().enumerate() {
        let bound: Vec<(usize, Type)> = match stmt {
            TypedStmt::Val { slot, value, ty, name, .. } => {
                if matches!(value, TypedExpr::Function { .. })
                    || name.as_ref().is_some_and(|n| replaced_exports.contains(n))
                {
                    continue;
                }
                if let (true, Some(n)) = (is_literal_val(value, ty), name) {
                    ctx.literal_val_slots.insert(*slot);
                    let wrapper = format!("{}_{}{}", module_key, n, BORROWED_VAL_SUFFIX);
                    register_borrowed_val_wrapper(&wrapper);
                    ctx.import_val_slots.insert(*slot, (wrapper, ty.clone()));
                    ctx.import_val_borrowed.insert(*slot);
                    continue;
                }
                vec![(*slot, ty.clone())]
            }
            TypedStmt::Var { slot, ty, .. } => {
                if ctx.mutable_cell_slots.contains(slot) {
                    continue;
                }
                ctx.global_var_slots.insert(*slot);
                vec![(*slot, ty.clone())]
            }
            TypedStmt::Destructure { fields, rest, .. } => fields
                .iter()
                .map(|(_, sl, t)| (*sl, t.clone()))
                .chain(rest.iter().map(|sl| (*sl, Type::TypeVar(u32::MAX))))
                .collect(),
            TypedStmt::ArrayDestructure { elements, rest, .. } => elements
                .iter()
                .map(|(_, sl, t)| (*sl, t.clone()))
                .chain(rest.iter().map(|(sl, t)| (*sl, t.clone())))
                .collect(),
            _ => continue,
        };
        let sym = format!("{}__init_{}", module_key, i);
        for (sl, t) in &bound {
            ctx.global_val_slots.insert(*sl, t.clone());
            ctx.entry_lazy.insert(*sl, sym.clone());
        }
        init_stmts.push((i, sym, bound));
    }

    // Resolve this module's OWN imports/foreign bindings into the slot maps so function
    // bodies can call them. We run the relevant arms of `lower_stmt` against a throwaway
    // builder (Import/ForeignImport emit no instructions — they only populate ctx).
    let mut resolver = FuncBuilder::new(
        ctx.alloc_func_id(), None, vec![], false, Type::Null, ctx.intrinsics.clone(),
    );
    for stmt in &module.statements {
        if matches!(stmt, TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. }) {
            lower_stmt(stmt, &mut resolver, &mut ctx);
        }
    }

    // Pre-register default-fill adapters for every exported function before lowering any body, so
    // a default-fill call from an EARLIER function body to a LATER one (or to a monomorphized spec
    // appended after the call site) finds its adapter. Mirrors the main-module pre-scan; the
    // per-body call below is idempotent.
    for stmt in &module.statements {
        if let TypedStmt::Val {
            slot,
            value: TypedExpr::Function { params, ret_type, span: fn_span, .. },
            ..
        } = stmt
        {
            if let Some(&fid) = ctx.global_fn_slots.get(slot) {
                if let Some(real_name) = fn_names.get(&fid).cloned() {
                    register_default_adapters(fid, *slot, &real_name, params, ret_type, *fn_span, &mut ctx);
                }
            }
        }
    }

    for (i, sym, bound) in &init_stmts {
        emit_entry_init_fn(&module.statements[*i], *i as u32, init_guard_id(module_key, *i), sym, bound, &mut ctx);
    }

    // Lower each exported top-level function body under its forced mangled symbol name and
    // pre-assigned FuncId. We need a host builder to call `lower_function_expr_with_id`,
    // which appends the finished function to `ctx.pending_functions`.
    let mut host = FuncBuilder::new(
        ctx.alloc_func_id(), None, vec![], false, Type::Null, ctx.intrinsics.clone(),
    );
    for stmt in &module.statements {
        if let TypedStmt::Val {
            slot,
            value: TypedExpr::Function { params, body, ret_type, captures, span: fn_span, thread_bound, .. },
            ..
        } = stmt
        {
            if let Some(&fid) = ctx.global_fn_slots.get(slot) {
                let mangled = fn_names.get(&fid).cloned();
                // Register default-fill adapters under the mangled export symbol, so importers
                // can issue Named calls to `{module_key}_{name}$default{k}`.
                if let Some(real_name) = mangled.as_deref() {
                    register_default_adapters(fid, *slot, real_name, params, ret_type, *fn_span, &mut ctx);
                }
                lower_function_expr_with_id(
                    Some(fid), None, mangled.as_deref(), params, body, ret_type, captures, *thread_bound,
                    &mut host, &mut ctx,
                );
            }
        }
    }

    emit_global_val_wrappers(module, module_key, &mut ctx);

    // Synthesize default-argument adapters for exported functions.
    let adapters = std::mem::take(&mut ctx.pending_adapters);
    for spec in &adapters {
        lower_adapter(spec, None, &mut ctx);
    }

    // Collect all lifted/nested functions produced during lowering.
    while let Some(pending) = ctx.pending_functions.pop() {
        ctx.functions.push(pending);
    }

    // Coverage: stamp cross-module specialization origins (this import may itself specialize a
    // generic from a further module, e.g. `examples/report` → `std/array.reduce`).
    set_coverage_origins(&mut ctx.functions, &global_fn_slots, &module.spec_origins);

    let reading_params = reading_functions(&ctx.unwritten_params, &global_fn_slots);
    LinModule {
        functions: ctx.functions,
        global_fn_slots,
        intrinsics: ctx.intrinsics,
        default_descriptors: ctx.default_descriptors,
        heap_facts: None, immutable: None, imported: true, initialises: std::mem::take(&mut ctx.initialises), reading_params,
        foreign_symbols: std::mem::take(&mut ctx.foreign_symbols),
    }
}

// -------------------------------------------------------------------------
// Context shared across the whole module lowering
// -------------------------------------------------------------------------

pub(crate) struct LowerCtx {
    functions: Vec<LinFunction>,
    pending_functions: Vec<LinFunction>,
    func_counter: u32,
    /// The module's next local slot that nothing uses.
    pub(crate) next_slot: usize,
    /// What each function may do that another step of a combinator chain could see.
    effects: EffectIndex,
    /// See [`crate::monomorphize::unwritten_params`].
    unwritten_params: HashMap<(usize, usize), bool>,
    /// Bindings made by lowering itself, numbered far above any source slot.
    synthetic_slots: usize,
    /// Sources `version_over_packed_source` has already decided to read tag-checked.
    tagged_source_slots: std::collections::HashSet<usize>,
    /// Bindings of a number list whose every combinator read tests the buffer's tag.
    checked_source_slots: std::collections::HashSet<usize>,
    /// Bindings of a record list whose storage `version_over_record_source` is testing.
    records_source_slots: std::collections::HashSet<usize>,
    /// Bindings of a record list known to hold its records by pointer.
    record_pointer_slots: std::collections::HashSet<usize>,
    intrinsics: HashMap<usize, String>,
    global_fn_slots: HashMap<usize, FuncId>,
    /// Top-level function slot → its DECLARED parameter types (the resolved types the callee's body
    /// is lowered with). A call's `func.ty()` may still carry an unexpanded `Named` alias for a
    /// forward / recursive reference; the declared type decides the callee's physical param (#163).
    global_fn_params: HashMap<usize, Vec<Type>>,
    /// Top-level functions that fold into a record, which `reduce` inlines.
    pub(crate) record_reducers: HashMap<usize, TypedExpr>,
    /// Import binding slots that resolve to a compiled function in the LLVM module.
    /// slot → (mangled LLVM symbol name e.g. `std_io_print`, declared param types).
    /// Imported modules are compiled through the IR pipeline (`compile_import_from_ir`), so
    /// the symbol already exists; the IR `CallTarget::Named` resolver looks it up by name.
    /// Param types drive arg boxing (concrete → AnyVal param).
    foreign_symbols: std::collections::HashSet<String>,
    import_fn_slots: HashMap<usize, (String, Vec<Type>)>,
    /// Slots of `val`s that only name a function (`lin_check::fn_alias`), which a call giving every
    /// argument calls directly: the function's slot in this module, or its symbol and parameters.
    alias_slots: HashMap<usize, usize>,
    alias_syms: HashMap<usize, (String, Vec<Type>)>,
    /// `lin-runtime` FFI slots whose declared return type carries a sealed record: slot -> that
    /// record. A call through one gets the record's descriptors as hidden trailing args (PERFORMANCE.md § Runtime-built records,
    /// `runtime_ffi`).
    runtime_record_ret_slots: HashMap<usize, Type>,
    /// `lin-runtime` FFI slots whose declared return is a flat scalar array that the runtime
    /// guarantees to build in flat form (`lin_common::tags::RUNTIME_FLAT_ARRAY_RETURNS`), so a read
    /// of the call's result is a typed flat load instead of the tagged read.
    runtime_flat_ret_slots: std::collections::HashSet<usize>,
    /// Import binding slots for non-function exported vals. slot → (val-wrapper symbol
    /// name `{module_key}_{name}__val`, value type). Reading the binding calls the
    /// zero-arg wrapper to compute the value.
    import_val_slots: HashMap<usize, (String, Type)>,
    /// Canonical symbols `{module_key}_{name}` of exports a test `replace`s. A replaced value
    /// export is mocked by an owned `{sym}__val` wrapper rather than the exporter's module global,
    /// so importers read it owned through that wrapper.
    replaced_syms: std::collections::HashSet<String>,
    /// Comparators bound to a `val` that sort in natural order, by slot: descending or not.
    pub(crate) natural_orders: HashMap<usize, natural_order::NaturalOrder>,
    pub(crate) sort_keys: HashMap<usize, Vec<sort_keys::SortKey>>,
    /// Imported-module `val` slots whose value is a scalar or string LITERAL. They have no global and
    /// no guard: the `__valref`/`__val` wrappers just return the literal, so LLVM inlines and folds
    /// it into every importer exactly like a local constant.
    literal_val_slots: std::collections::HashSet<usize>,
    /// `var` slots that are mutably captured by an inner closure. These are stored as
    /// heap cells (MakeCell) shared by reference; reads/writes go through CellGet/CellSet
    /// and closures capture the cell pointer (ADR-024).
    mutable_cell_slots: std::collections::HashSet<usize>,
    /// `var` slots of an OWNING (rc/union) type that are REASSIGNED inside conditional control
    /// flow (an `if`/`match` branch). A plain SSA temp cannot model release-old-on-overwrite and
    /// per-branch ownership across a join: the superseded initial value leaks on the taken branch
    /// and the slot can dangle / double-free. So — like a mutably-captured var — these are routed
    /// through a heap CELL (MakeCell/CellGet/CellSet), which RELEASES the old value on each write
    /// and reads the current value coherently after the join. Scalars and straight-line-only
    /// reassignments stay on the plain-SSA fast path. (Module-global vars handle this via the
    /// global slot and are excluded.)
    branch_reassigned_var_slots: std::collections::HashSet<usize>,
    /// Top-level non-function `val` slots (with their type). These are emitted as LLVM
    /// globals so closures — which can't see `main`'s SSA temps — can read them.
    global_val_slots: HashMap<usize, Type>,
    /// The subset of `global_val_slots` that are top-level `var`s (mutable). Reads of these
    /// MUST always go through `GlobalValGet` (never a cached local SSA temp), because a
    /// closure call may have mutated the global since the last local write. Writes go through
    /// `GlobalValSet`.
    global_var_slots: std::collections::HashSet<usize>,
    /// The start bounds of ranges `version_over_string_reads` has already decided.
    string_read_ranges: std::collections::HashSet<usize>,
    /// Top-level values another thread reads.
    thread_visible: std::collections::HashSet<usize>,
    /// Default-argument adapters for top-level functions. `(real fid, arity k)` → adapter fid.
    /// The adapter takes the first `k` parameters, fills the remaining defaults, and tail-calls
    /// the real function. A non-partial call supplying `k < total` args is routed here.
    default_adapters: HashMap<(FuncId, usize), FuncId>,
    /// Adapter bodies queued for lowering after the main pass (see `AdapterSpec`).
    pending_adapters: Vec<AdapterSpec>,
    /// Real FuncId → default-argument descriptor (for the closure-value indirect path).
    default_descriptors: HashMap<FuncId, DefaultDescriptor>,
    /// Function slots that are KNOWN synchronous, non-retaining higher-order combinators
    /// (`for`/`while`/`map`/`filter`/`reduce`/`find`/`some`/`every`), mapped to the argument
    /// index of their callback parameter. A closure literal lowered as THAT argument is consumed
    /// synchronously and never retained/stored/returned, so heap cells it captures do not escape.
    /// Populated for: stdlib imports (matched by export name) and stdlib-internal calls (matched
    /// in `lower_import_module`). Used alongside the intrinsic combinators (`lin_for` etc.).
    safe_combinator_slots: HashMap<usize, usize>,
    /// Top-level function slots that are a monomorphized stdlib `flatMap` specialization
    /// (`std/iter`'s `flatMap$…`), mapped to the canonical combinator name `"flatMap"`. Unlike
    /// `map`/`filter`/`reduce` (thin intrinsic wrappers rewritten to `lin_*` slots by
    /// `try_inline_combinator_wrapper`, so they carry an intrinsic slot), `flatMap` is a genuine
    /// generic that monomorphizes to a top-level spec resolved via `global_fn_slots` — neither an
    /// intrinsic nor an import slot. `combinator_callee_name` consults this map so a `flatMap` stage
    /// is recognised by the fusion engine (Wave D). Populated in the top-level pre-scan by matching
    /// the spec's `name` against the `std_iter_flatMap`/`flatMap$…` shape.
    combinator_spec_slots: HashMap<usize, &'static str>,
    /// Monomorphised stdlib functions that only read their list (`slice_view`).
    reader_spec_slots: HashMap<usize, &'static str>,
    /// Lists bound here that nothing can write (`slice_view::note_private_list`).
    private_lists: std::collections::HashSet<usize>,
    /// Slots made up for list views passed straight to a call, counting down from `usize::MAX`.
    view_slot_count: usize,
    /// Slots of the specialisations of `std/object`'s `entries(map)`.
    entries_spec_slots: std::collections::HashSet<usize>,
    /// Slots of the specialisations of `std/object`'s `fromEntries(pairs)`.
    from_entries_spec_slots: std::collections::HashSet<usize>,
    values_spec_slots: std::collections::HashSet<usize>,
    keys_spec_slots: std::collections::HashSet<usize>,
    omit_spec_slots: std::collections::HashSet<usize>,
    merge_spec_slots: std::collections::HashSet<usize>,
    iter_of_spec_slots: std::collections::HashSet<usize>,
    at_spec_slots: std::collections::HashSet<usize>,
    reverse_spec_slots: std::collections::HashSet<usize>,
    /// Slots of the specialisations of `std/array`'s `push`.
    push_spec_slots: std::collections::HashSet<usize>,
    /// Set while lowering the `concat` which `bulk_append::lower_record_concat` falls back to.
    plain_concat: bool,
    /// The `reverse(list)` calls, by span, that a walk reads backwards out of `list` without making
    /// the copy.
    reversed_walks: std::collections::HashSet<lin_common::Span>,
    /// The functions a `flatMap` callback may be read through ([`named_callback`]), and the slots
    /// given to their copies.
    expandable: std::collections::HashMap<usize, named_callback::Expandable>,
    copy_slots: std::cell::Cell<usize>,
    /// Parameters and body of each specialisation [`inline_spec`] may copy into its callers.
    inlined_spec_bodies: std::collections::HashMap<usize, (Vec<TypedParam>, TypedExpr)>,
    /// Whether helpers may be spliced into their callers: not in a build that keeps each function's own body.
    pub(crate) splice_helpers: bool,
    /// The `values(m)` and `keys(m)` calls, by span, whose loop may read `m` itself
    /// ([`mark_map_walk`]).
    map_walks: std::collections::HashSet<lin_common::Span>,
    /// Slots of monomorphized FLAT-PRODUCER specs (`range`/`map`/`filter`/`arrayAllocate`/
    /// `arrayAllocateFilled`) that resolve via `global_fn_slots` (rehomed local specs, e.g.
    /// `arrayAllocateFilled$Int32`). `is_provably_flat_producer` consults this so a combinator
    /// reading such a producer's result uses flat scalar reads, not tagged get + unbox. Populated
    /// in the pre-scan, gated on a trusted std/iter|std/array origin + a flat-producer base name.
    flat_producer_spec_slots: std::collections::HashSet<usize>,
    /// Slots of monomorphized 2-arg `range$Int32_Int32_…` specs (origin std/iter) that resolve
    /// via `global_fn_slots`. `range_for_bounds` consults this so a `.for` whose receiver is
    /// such a spec is recognised and fused to a native i32 counter loop (no array materialization).
    range2_spec_slots: std::collections::HashSet<usize>,
    /// Slots of monomorphized 3-arg `range$Int32_Int32_Int32_…` specs (origin std/iter) that
    /// resolve via `global_fn_slots`. Like `range2_spec_slots` but for the step variant.
    range3_spec_slots: std::collections::HashSet<usize>,
    /// >0 while lowering an expression that is a SYNCHRONOUS, non-retained callback argument
    /// to a known consuming combinator (for/while/map/filter/reduce). A closure literal
    /// (`MakeClosure`) lowered while this is >0 is PROVABLY consumed-and-discarded by the
    /// combinator within the same function call — it is never bound, returned, or stored — so
    /// the heap cell(s) it captures do not escape and may be freed at the creating function's
    /// scope exit. When this is 0, any captured cell is conservatively marked escaping (left
    /// leaking). See `FreeCell` and the captured-cell escape analysis.
    safe_callback_depth: u32,
    /// The slot of the LOCAL function `val` whose literal is about to be lowered (set by the `val`
    /// statement, taken by `lower_function_expr_with_id`): the body's non-tail self-calls become
    /// direct calls (#736; the checker never captures a function in its own env).
    pub(crate) pending_self_slot: Option<usize>,
    /// Functions whose closure values may not be handed to another thread (they reach a module `var`).
    pub(crate) thread_bound_fns: std::collections::HashSet<FuncId>,
    /// Module-level bindings whose use ties a function to this thread. A literal referring to one is
    /// bound too, including those monomorphisation wrote after the checker marked the module.
    pub(crate) thread_bound_slots: std::collections::HashSet<usize>,
    /// `TypedModule::thread_bound_imports` of the module being lowered.
    pub(crate) thread_bound_imports: std::collections::BTreeSet<usize>,
    /// Set while lowering a member of a mutually recursive local function group: the group and the
    /// member's pre-allocated function id.
    pub(crate) pending_group: Option<(std::rc::Rc<FnGroup>, FuncId)>,
    /// PATH-1 in-place packed iteration: lambda param slots that are bound to a BORROWED packed
    /// sealed-array element view rather than a materialized struct. slot → (array_temp, index_temp,
    /// sealed element type). A `param["field"]` read on such a slot lowers to a const-offset
    /// `SealedArrayFieldGet` straight off the packed buffer (no per-element materialize, no boxed
    /// `lin_object_get`); any OTHER use of the param (passing it as a whole value, storing it)
    /// materializes the element on demand via `materialize_packed_elem_view`. Populated only inside
    /// the inline combinator fast paths over a `is_sealed_scalar_array` receiver, and cleared when
    /// the inlined body's scope exits.
    packed_elem_slots: HashMap<usize, (Temp, Temp, Type)>,
    /// The `SealedElemBase` of a view in `packed_elem_slots`.
    elem_bases: HashMap<usize, Temp>,
    /// #298: top-level `val`/`var` slots of an entry module that a dependency imports back, each
    /// mapped to the symbol of its once-guarded init function. A read/write of such a global from
    /// anywhere (an entry function, an importer's `__val` wrapper) first calls that function, so
    /// the value exists whichever of `main` or the importer reaches it first.
    entry_lazy: HashMap<usize, String>,
    /// Statement index -> (init function symbol, the global slots/types that statement binds).
    entry_stmt_init: HashMap<usize, (String, Vec<(usize, Type)>)>,
    /// Slots bound by an import of the entry module's `val`s (read borrowed through `__valref`).
    import_val_borrowed: std::collections::HashSet<usize>,
    /// Imported module: top-level globals are initialised lazily by the once-guarded init
    /// function, so reads must not be folded as link-time constants.
    lazy_global_init: bool,
    initialises: HashMap<FuncId, Vec<usize>>,
    /// Slots of CROSS-MODULE generic monomorphization specs (e.g. `push$Obj_type_String` cloned
    /// from `std/array`). Populated from `module.spec_origins`. Used by D3b: when calling a
    /// cross-module spec with a wider unsealed object arg than the param type, project-copy the
    /// arg to the narrower slot type. This does NOT apply to local anon-param functions (D3a
    /// sharing takes priority for those).
    spec_origin_slots: std::collections::HashSet<usize>,
}

/// A default-fill adapter to be synthesized and lowered. `f@k` takes the first `k` parameters
/// of `f`, binds each remaining parameter to its default expression, then calls `f` with the
/// full argument list. Built as a synthetic `TypedExpr::Function` so it reuses the normal
/// function-lowering path (RC, coercion, chained/earlier-param default references).
pub(crate) struct AdapterSpec {
    adapter_fid: FuncId,
    symbol: String,
    /// Slot of the real function (resolved through `global_fn_slots` for the inner call).
    real_slot: usize,
    real_fn_ty: Type,
    /// All parameters of the real function, in order (carrying their defaults).
    params: Vec<TypedParam>,
    /// Number of leading parameters this adapter accepts; the rest are defaulted.
    arity: usize,
    ret_type: Type,
    span: Span,
}

impl LowerCtx {
    fn tag_reader_spec(&mut self, slot: usize, name: &str, origin: Option<&String>) {
        if !origin.is_some_and(|o| o == "std/array" || o == "std/iter" || o == "std/string") {
            return;
        }
        if let Some(name) = slice_view::reader_name(name.split('$').next().unwrap_or(name)) {
            self.reader_spec_slots.insert(slot, name);
        }
    }

    pub(crate) fn fresh_view_slot(&mut self) -> usize {
        self.view_slot_count += 1;
        usize::MAX - self.view_slot_count
    }
}

impl LowerCtx {
    /// A slot for a binding of a copied function.
    pub(crate) fn fresh_copy_slot(&self) -> usize {
        self.copy_slots.set(self.copy_slots.get() + 1);
        (1 << 49) + self.copy_slots.get()
    }

    pub(crate) fn fresh_slot(&mut self) -> usize {
        self.synthetic_slots += 1;
        (1 << 48) + self.synthetic_slots
    }

    /// True if `slot` should be lowered as a heap CELL rather than a plain SSA temp: either it is
    /// mutably captured by a closure (ADR-024) or it is an owning-typed `var` reassigned inside a
    /// branch (release-old + post-join coherence). A top-level (module-global) var is excluded —
    /// it is handled through its module global slot, which is already join-coherent.
    fn slot_is_cell(&self, slot: usize) -> bool {
        self.mutable_cell_slots.contains(&slot)
            || (self.branch_reassigned_var_slots.contains(&slot) && !self.global_var_slots.contains(&slot))
    }

    fn new() -> Self {
        Self {
            functions: Vec::new(),
            pending_functions: Vec::new(),
            func_counter: 0,
            next_slot: 0,
            effects: Default::default(),
            unwritten_params: Default::default(),
            synthetic_slots: 0,
            tagged_source_slots: Default::default(),
            checked_source_slots: Default::default(),
            records_source_slots: Default::default(),
            record_pointer_slots: Default::default(),
            intrinsics: HashMap::new(),
            global_fn_slots: HashMap::new(),
            global_fn_params: HashMap::new(),
            record_reducers: HashMap::new(),
            global_var_slots: std::collections::HashSet::new(),
            string_read_ranges: std::collections::HashSet::new(),
            thread_visible: std::collections::HashSet::new(),
            foreign_symbols: Default::default(),
            import_fn_slots: HashMap::new(),
            alias_slots: HashMap::new(),
            alias_syms: HashMap::new(),
            runtime_record_ret_slots: HashMap::new(),
            runtime_flat_ret_slots: std::collections::HashSet::new(),
            import_val_slots: HashMap::new(),
            replaced_syms: std::collections::HashSet::new(),
            natural_orders: HashMap::new(),
            sort_keys: HashMap::new(),
            literal_val_slots: std::collections::HashSet::new(),
            mutable_cell_slots: std::collections::HashSet::new(),
            branch_reassigned_var_slots: std::collections::HashSet::new(),
            global_val_slots: HashMap::new(),
            default_adapters: HashMap::new(),
            pending_adapters: Vec::new(),
            default_descriptors: HashMap::new(),
            safe_combinator_slots: HashMap::new(),
            combinator_spec_slots: HashMap::new(),
            reader_spec_slots: HashMap::new(),
            private_lists: Default::default(),
            view_slot_count: 0,
            entries_spec_slots: Default::default(),
            from_entries_spec_slots: Default::default(),
            values_spec_slots: Default::default(),
            keys_spec_slots: Default::default(),
            omit_spec_slots: Default::default(),
            merge_spec_slots: Default::default(),
            iter_of_spec_slots: Default::default(),
            at_spec_slots: Default::default(),
            reverse_spec_slots: Default::default(),
            push_spec_slots: Default::default(),
            plain_concat: false,
            reversed_walks: Default::default(),
            expandable: Default::default(),
            copy_slots: Default::default(),
            inlined_spec_bodies: Default::default(),
            splice_helpers: true,
            map_walks: Default::default(),
            flat_producer_spec_slots: std::collections::HashSet::new(),
            range2_spec_slots: std::collections::HashSet::new(),
            range3_spec_slots: std::collections::HashSet::new(),
            safe_callback_depth: 0,
            pending_self_slot: None,
            thread_bound_fns: Default::default(),
            thread_bound_slots: Default::default(),
            thread_bound_imports: Default::default(),
            pending_group: None,
            packed_elem_slots: HashMap::new(),
            elem_bases: HashMap::new(),
            entry_lazy: HashMap::new(),
            entry_stmt_init: HashMap::new(),
            import_val_borrowed: std::collections::HashSet::new(),
            lazy_global_init: false,
            initialises: HashMap::new(),
            spec_origin_slots: std::collections::HashSet::new(),
        }
    }

    /// Keep a function that returns the record it is first given. Spliced into a `reduce` loop, its
    /// `{ ...acc, .. }` can write into the accumulator, which a call would only lend it.
    fn note_record_reducer(&mut self, slot: usize, stmt: &TypedStmt) {
        let TypedStmt::Val { value, .. } = stmt else { return };
        let TypedExpr::Function { params, body, ret_type, thread_bound: false, .. } = value else { return };
        if params.len() >= 2
            && matches!(ret_type, Type::Object { sealed: true, .. })
            && params[0].ty == *ret_type
            && !combinator::expr_uses_slot(slot, body)
        {
            self.record_reducers.insert(slot, value.clone());
        }
    }

    fn alloc_func_id(&mut self) -> FuncId {
        let id = FuncId(self.func_counter);
        self.func_counter += 1;
        id
    }
}

// -------------------------------------------------------------------------
// Function builder — accumulates blocks for a single function being compiled
// -------------------------------------------------------------------------

pub(crate) struct FuncBuilder {
    id: FuncId,
    name: Option<String>,
    params: Vec<(Temp, Type)>,
    is_closure: bool,
    ret_ty: Type,
    blocks: Vec<BasicBlock>,
    current_block: BlockId,
    /// The source span attributed to instructions emitted right now. Threaded by the lowerer at
    /// statement/expression boundaries (`with_span`) and stamped onto every instruction by `emit`,
    /// so the codegen DWARF pass can attach statement-granularity `DILocation`s under `--debug`.
    /// Purely debug metadata — does not affect IR semantics or non-debug codegen.
    current_span: Option<lin_common::Span>,
    pub(crate) temp_count: u32,
    temp_types: HashMap<Temp, Type>,
    /// A raw `SumNode` match scrutinee -> its boxed copy, materialised once per match for the
    /// `is R` schema-walk fallback (`MatchesSchema` needs a `TaggedVal*`).
    sum_scrut_box: HashMap<Temp, Temp>,
    /// Depth of the compound (array or object) pattern being tested, and whether one of its parts
    /// left repacking to be settled.
    compound_pattern: u32,
    deferred_narrowing: bool,
    block_counter: u32,
    /// Lin slot → temp mapping for the current scope.
    slots: HashMap<usize, Temp>,
    intrinsic_slots: HashMap<usize, String>,
    /// `val` slots in this function bound directly to a provably flat runtime-returned array, so
    /// a later read of the slot is as flat as the call that produced it (a `val` is never rebound).
    flat_val_slots: std::collections::HashSet<usize>,
    /// The temps a `checked_source_slots` binding has been read into.
    checked_read_temps: std::collections::HashSet<Temp>,
    /// The temps a `record_pointer_slots` binding has been read into.
    record_pointer_temps: std::collections::HashSet<Temp>,
    /// The window loops of the function, and the windows bound now (`windows`).
    window_loops: Vec<WindowLoop>,
    /// The elements and element type of each list literal walked without being made.
    literals: Vec<(Vec<Temp>, Type)>,
    windows: HashMap<usize, Window>,
    /// The positions written in window reads, by the slot standing for each, and the temps holding
    /// the positions in the source.
    window_keys: HashMap<usize, (TypedExpr, Window)>,
    inbounds_keys: std::collections::HashSet<Temp>,
    /// Blocks that are dead continuations after a diverging TailCall. They carry a fresh
    /// temp so `lower_expr` can return one, but control never reaches them; they must not
    /// become phi predecessors of an enclosing if/match merge.
    diverged_blocks: std::collections::HashSet<BlockId>,
    /// Slots stored as heap cells (mutably-captured `var`s): slot → stored value type.
    /// `slots[slot]` holds the cell-pointer temp; LocalGet/LocalSet go through the cell.
    cell_slots: HashMap<usize, Type>,
    /// Captured-`var` heap cells (MakeCell) created in THIS function body, in creation order:
    /// (cell temp, stored value type, creation block). Candidates for scope-exit freeing. Only
    /// cells created in the ENTRY block (BlockId(0)) are freed — the entry block dominates every
    /// block, so the function-scope-exit block (where FreeCell is emitted) is guaranteed
    /// dominated by the MakeCell, satisfying LLVM SSA dominance. Cells created inside a
    /// conditional/loop branch (e.g. `_qsort`'s `var i` inside `if lo < hi`) are NOT in the
    /// entry block, would fail dominance at the merge exit, and are left leaking (sound).
    created_cells: Vec<(Temp, Type, BlockId)>,
    /// The group of mutually recursive local functions this function belongs to.
    pub(crate) group: Option<std::rc::Rc<FnGroup>>,
    /// Direct calls to the other members of `group`: they share this function's env layout, so the
    /// call passes its own env on.
    pub(crate) group_calls: HashMap<usize, SelfCall>,
    /// Temps that are provably non-negative range induction variables (range-for IVs whose
    /// start expression is a non-negative literal). `lower_expr` sets `nonneg: true` on any
    /// `Instruction::Index` whose `key` temp is in this set, enabling the flat-array read
    /// path to skip the negative-wrap select and emit the IRCE-eligible `0 <= idx < len` form.
    pub(crate) nonneg_range_ivs: std::collections::HashSet<Temp>,
    /// The conversions that give a store's value back at its own type (`lower_stored`).
    pub(crate) store_results: Vec<Temp>,
    /// CL.4 LSS: local val bindings whose value is a Function expression (possibly capturing).
    /// Slot → cloned TypedExpr::Function. Populated in `lower_stmt` for non-global `val`s whose
    /// value is a capturing Function literal. `inlinable_local_fn` consults this map to unwrap a
    /// `LocalGet{slot}` back to the original lambda body, enabling the combinator inline path to
    /// fire even when the callback arrives as a stored value rather than an inline literal.
    pub(crate) local_fn_exprs: HashMap<usize, TypedExpr>,
    /// Helpers the block being lowered will splice, and those already declared (see `splice`).
    pub(crate) splice_candidates: std::collections::HashSet<usize>,
    pub(crate) spliced: HashMap<usize, std::rc::Rc<splice::Spliced>>,
    /// Local function `val`s that capture nothing and have no default parameters, by binding slot: a call through
    /// the slot (from this function or a nested one) is a direct call of the function, not a call through the
    /// closure value and its boxed wrapper. Inherited by nested function builders (lexical scope).
    pub(crate) local_direct_fns: HashMap<usize, SelfCall>,
    /// A local function `val`'s own slot while its body is lowered (see `SelfCall`).
    pub(crate) self_call: Option<SelfCall>,
    /// The exits `return` jumps to: the function being lowered, then any lambda body inlined into
    /// it (innermost last). See `RetExit`.
    pub(crate) ret_exits: Vec<RetExit>,
}

/// Where the `return`s of one function (or inlined lambda body) go: a single exit block whose phi
/// merges the returned values with the value of the body's final expression.
pub(crate) struct RetExit {
    /// The function's result type; every returned value is coerced to it.
    pub(crate) ty: Type,
    /// The exit block, created by the first `return`.
    pub(crate) block: Option<BlockId>,
    /// `(value, predecessor)` of each `return` lowered so far.
    pub(crate) incomings: Vec<(Temp, BlockId)>,
    /// For each entry of `incomings`: the non-entry captured-`var` cells made when it was lowered.
    pub(crate) cells_at: Vec<Vec<(Temp, Type, BlockId)>>,
}

/// How a local function `val` calls itself from its own body: its env is not one of its captures
/// (it does not exist while the env is built), so a non-tail self-call is a DIRECT call of the
/// function, passing its own env parameter on, and reading its closure-ABI return (#736).
#[derive(Clone, Debug)]
pub(crate) struct SelfCall {
    pub(crate) slot: usize,
    pub(crate) fid: FuncId,
    pub(crate) is_closure: bool,
    pub(crate) params: Vec<Type>,
    pub(crate) ret: Type,
}

/// A member of a mutually recursive local function group (see `lower_fn_group`).
#[derive(Debug)]
pub(crate) struct GroupMember {
    pub(crate) slot: usize,
    pub(crate) fid: FuncId,
    pub(crate) params: Vec<Type>,
    /// The return type the compiled function actually produces (its closure-ABI return).
    pub(crate) ret: Type,
    pub(crate) closure_ty: Type,
}

/// Mutually recursive local functions sharing one environment layout: `captures` is the union of
/// the members' captures other than the members themselves.
#[derive(Debug)]
pub(crate) struct FnGroup {
    pub(crate) members: Vec<GroupMember>,
    pub(crate) captures: Vec<Capture>,
}

impl FuncBuilder {
    /// Whether what is being lowered is a lambda body spliced into this function.
    pub(crate) fn in_inlined_body(&self) -> bool {
        self.ret_exits.len() > 1
    }

    fn new(
        id: FuncId,
        name: Option<String>,
        params: Vec<(Temp, Type)>,
        is_closure: bool,
        ret_ty: Type,
        intrinsic_slots: HashMap<usize, String>,
    ) -> Self {
        let entry_id = BlockId(0);
        let entry_block = BasicBlock {
            id: entry_id,
            label: Some("entry".into()),
            instructions: Vec::new(),
            terminator: Terminator::Unreachable,
            span: None,
            instr_spans: Vec::new(),
        };
        let mut temp_types = HashMap::new();
        let mut temp_count = 0u32;
        for (t, ty) in &params {
            temp_types.insert(*t, ty.clone());
            if t.0 >= temp_count {
                temp_count = t.0 + 1;
            }
        }
        Self {
            id,
            name,
            params,
            is_closure,
            ret_ty,
            blocks: vec![entry_block],
            current_block: entry_id,
            current_span: None,
            temp_count,
            temp_types,
            sum_scrut_box: HashMap::new(),
            compound_pattern: 0,
            deferred_narrowing: false,
            block_counter: 1,
            slots: HashMap::new(),
            intrinsic_slots,
            flat_val_slots: std::collections::HashSet::new(),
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
            group: None,
            group_calls: HashMap::new(),
            nonneg_range_ivs: std::collections::HashSet::new(),
            store_results: Vec::new(),
            local_fn_exprs: HashMap::new(),
            splice_candidates: Default::default(),
            spliced: Default::default(),
            local_direct_fns: HashMap::new(),
            self_call: None,
            ret_exits: Vec::new(),
        }
    }

    fn alloc_temp(&mut self, ty: Type) -> Temp {
        let t = Temp(self.temp_count);
        self.temp_count += 1;
        self.temp_types.insert(t, ty);
        t
    }

    fn alloc_block(&mut self, label: impl Into<String>) -> BlockId {
        let id = BlockId(self.block_counter);
        self.block_counter += 1;
        self.blocks.push(BasicBlock {
            id,
            label: Some(label.into()),
            instructions: Vec::new(),
            terminator: Terminator::Unreachable,
            span: None,
            instr_spans: Vec::new(),
        });
        id
    }

    /// Record the source span of a block (used for coverage region emission).
    /// Only sets the span if it has not already been set.
    fn set_block_span(&mut self, id: BlockId, span: lin_common::Span) {
        if let Some(b) = self.blocks.iter_mut().find(|b| b.id == id) {
            if b.span.is_none() {
                b.span = Some(span);
            }
        }
    }

    fn current_block_mut(&mut self) -> &mut BasicBlock {
        let id = self.current_block;
        self.blocks.iter_mut().find(|b| b.id == id).unwrap()
    }

    /// Returns true when `t` was produced by a `Const::Int(v, _)` instruction with `v >= 0`,
    /// found anywhere in the already-emitted instructions of the current function. Used by
    /// `lower_range_for` to prove a range start is non-negative before marking its IV as such.
    pub(crate) fn temp_is_nonneg_int_const(&self, t: Temp) -> bool {
        for b in &self.blocks {
            for instr in &b.instructions {
                if let Instruction::Const { dst, val: Const::Int(v, _) } = instr {
                    if *dst == t && *v >= 0 {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// The value `dst` was converted from, where a conversion made it in the current block.
    fn coerce_source(&self, dst: Temp) -> Option<Temp> {
        let block = self.blocks.iter().find(|b| b.id == self.current_block)?;
        block.instructions.iter().rev().find_map(|i| match i {
            Instruction::Coerce { dst: d, src, .. } if *d == dst => Some(*src),
            _ => None,
        })
    }

    fn emit(&mut self, mut instr: Instruction) {
        // The lowerer emits no reference counting (PERFORMANCE.md § Ownership insertion, stage 9 item 8): `rc_insert` derives all of it.
        debug_assert!(
            !matches!(
                instr,
                Instruction::Retain { .. }
                    | Instruction::Release { .. }
                    | Instruction::FreeBoxShell { .. }
                    | Instruction::FreeBoxShellIfDistinct { .. }
                    | Instruction::ReleaseIfDistinct { .. }
                    | Instruction::ReleaseRawIfDistinct { .. }
                    | Instruction::CloneBox { .. }
            ),
            "the lowerer emitted RC: {instr:?}"
        );
        // A nullable record narrowed into a record of another layout is taken as its own record first,
        // which is the same pointer, so that it converts as that record does.
        if let Instruction::Coerce { dst, src, from_ty, to_ty } = &instr {
            if let Some(member) = coerce::narrowed_record_member(from_ty, to_ty) {
                let (dst, src, from_ty, to_ty) = (*dst, *src, from_ty.clone(), to_ty.clone());
                let narrowed = self.alloc_temp(member.clone());
                self.emit(Instruction::Coerce { dst: narrowed, src, from_ty, to_ty: member.clone() });
                self.emit(Instruction::Coerce { dst, src: narrowed, from_ty: member, to_ty });
                return;
            }
        }
        // A tuple stored in a union as a list becomes the list first, then enters the union as one does.
        if let Instruction::Coerce { dst, src, from_ty: from_ty @ Type::FixedArray(_), to_ty: to_ty @ Type::Union(_) } = &instr {
            if let Some(list) = lin_check::compat::list_slot_for(from_ty, to_ty) {
                let (dst, src, from_ty, to_ty, list) = (*dst, *src, from_ty.clone(), to_ty.clone(), list.clone());
                let copy = self.alloc_temp(list.clone());
                self.emit(Instruction::Coerce { dst: copy, src, from_ty, to_ty: list.clone() });
                self.emit(Instruction::Coerce { dst, src: copy, from_ty: list, to_ty });
                return;
            }
        }
        // PERFORMANCE.md § Nullable sums: an intrinsic / dynamic type test dispatches on its operands' boxed
        // (`TaggedVal*`) form, but a `S | Null` operand is a raw nullable `*SumNode`. Box it (a fresh
        // +1 materialized map, or the null box) for the duration of the scope.
        let ns_operands: Vec<Temp> = match &instr {
            // `BoxSum` boxes the node itself.
            Instruction::CallIntrinsic { intrinsic, args, .. } if !matches!(intrinsic, Intrinsic::BoxSum) => args.clone(),
            // `is Null` and `is` the whole of the sum are pointer tests on the raw node.
            Instruction::IsType { val, ty, .. }
                if matches!(ty, Type::Null)
                    || self.temp_types.get(val).is_some_and(|t| match_::is_whole_nullable_sum(t, ty)) =>
            {
                Vec::new()
            }
            Instruction::IsType { val, .. }
            | Instruction::HasPattern { val, .. }
            | Instruction::MatchesSchema { val, .. } => vec![*val],
            _ => Vec::new(),
        }
        .into_iter()
        .filter(|t| self.temp_types.get(t).is_some_and(is_nullable_sum))
        .collect();
        if !ns_operands.is_empty() {
            let json = Type::TypeVar(u32::MAX);
            let mut boxed: Vec<(Temp, Temp)> = Vec::new();
            for t in ns_operands {
                if boxed.iter().any(|(s, _)| *s == t) {
                    continue;
                }
                let ty = self.temp_types.get(&t).cloned().unwrap_or(Type::Null);
                let b = self.alloc_temp(json.clone());
                self.emit(Instruction::Coerce { dst: b, src: t, from_ty: ty, to_ty: json.clone() });
                boxed.push((t, b));
            }
            let swap = |t: &mut Temp| {
                if let Some((_, b)) = boxed.iter().find(|(s, _)| s == t) {
                    *t = *b;
                }
            };
            match &mut instr {
                Instruction::CallIntrinsic { args, .. } => args.iter_mut().for_each(swap),
                Instruction::IsType { val, .. }
                | Instruction::HasPattern { val, .. }
                | Instruction::MatchesSchema { val, .. } => swap(val),
                _ => {}
            }
        }
        let span = self.current_span;
        let block = self.current_block_mut();
        block.instructions.push(instr);
        // Keep the per-instruction debug-span side-table in lockstep with `instructions`.
        // Backfill with `None` if some earlier `emit` somehow skipped (defensive; in practice
        // every push goes through here so they stay 1:1).
        while block.instr_spans.len() < block.instructions.len() - 1 {
            block.instr_spans.push(None);
        }
        block.instr_spans.push(span);
    }

    /// Set the source span attributed to subsequently-emitted instructions. Called at
    /// statement/expression lowering boundaries so DWARF gets statement-granularity locations.
    fn set_span(&mut self, span: lin_common::Span) {
        self.current_span = Some(span);
    }

    fn terminate(&mut self, term: Terminator) {
        self.current_block_mut().terminator = term;
    }

    fn switch_to(&mut self, block: BlockId) {
        self.current_block = block;
    }

    /// Patch the back-edge predecessor block of the `Phi` writing `dst` in `header`. Used by loop
    /// scaffolds whose body may switch basic blocks (e.g. `filter`'s keep/skip split): the phi's
    /// back-edge must name the block that actually jumps back to the header, not the nominal loop
    /// body block. `old_block` is the placeholder predecessor recorded when the phi was emitted.
    fn patch_phi_incoming(&mut self, header: BlockId, dst: Temp, old_block: BlockId, new_block: BlockId) {
        if old_block == new_block {
            return;
        }
        if let Some(b) = self.blocks.iter_mut().find(|b| b.id == header) {
            for instr in b.instructions.iter_mut() {
                if let Instruction::Phi { dst: pdst, incomings, .. } = instr {
                    if *pdst == dst {
                        for inc in incomings.iter_mut() {
                            if inc.1 == old_block {
                                inc.1 = new_block;
                            }
                        }
                    }
                }
            }
        }
    }

    /// Patch a header phi `dst`'s back-edge incoming: replace the provisional `(old_value,
    /// old_block)` pair with the real `(new_value, new_block)`. Used by the inlined-reduce loop,
    /// whose accumulator phi back-edge value (the lowered reducer body's result) and predecessor
    /// block are only known after the body — which may switch blocks — is lowered.
    fn patch_phi_incoming_value(
        &mut self,
        header: BlockId,
        dst: Temp,
        old_value: Temp,
        new_value: Temp,
        new_block: BlockId,
    ) {
        if let Some(b) = self.blocks.iter_mut().find(|b| b.id == header) {
            for instr in b.instructions.iter_mut() {
                if let Instruction::Phi { dst: pdst, incomings, .. } = instr {
                    if *pdst == dst {
                        for inc in incomings.iter_mut() {
                            if inc.0 == old_value {
                                inc.0 = new_value;
                                inc.1 = new_block;
                            }
                        }
                    }
                }
            }
        }
    }

    fn seal(&mut self) {
        // No-op placeholder for future dominance/phi optimizations.
    }

    /// Remove the conversions of stored values that nothing reads.
    fn drop_unread_store_results(&mut self) {
        let mut candidates: std::collections::HashSet<Temp> = std::mem::take(&mut self.store_results).into_iter().collect();
        while !candidates.is_empty() {
            let mut read: std::collections::HashSet<Temp> = std::collections::HashSet::new();
            for block in &self.blocks {
                for instr in &block.instructions {
                    read.extend(crate::liveness::instr_use_def(instr).0);
                }
                read.extend(crate::liveness::terminator_uses(&block.terminator));
            }
            let unread: Vec<Temp> = candidates.iter().copied().filter(|t| !read.contains(t)).collect();
            if unread.is_empty() {
                return;
            }
            for block in &mut self.blocks {
                block.retain_instructions(|i| !matches!(i, Instruction::Coerce { dst, .. } if unread.contains(dst)));
            }
            for t in unread {
                candidates.remove(&t);
                self.temp_types.remove(&t);
            }
        }
    }

    fn finish(mut self) -> LinFunction {
        self.drop_unread_store_results();
        if let Ok(want) = std::env::var("LIN_DUMP_IR") {
            let nm = self.name.clone().unwrap_or_default();
            if want.is_empty() || nm.contains(&want) {
                eprintln!("=== IR fn {} ({:?}) ===", nm, self.params.iter().map(|(t, ty)| (t.0, ty)).collect::<Vec<_>>());
                for b in &self.blocks {
                    eprintln!("  block {} {:?}:", b.id.0, b.label);
                    for inst in &b.instructions {
                        eprintln!("    {:?}", inst);
                    }
                    eprintln!("    term: {:?}", b.terminator);
                }
            }
        }
        LinFunction {
            id: self.id,
            name: self.name,
            params: self.params,
            is_closure: self.is_closure,
            ret_ty: self.ret_ty,
            boxed_return: false,
            // Conventions are inferred by a dedicated pass (`infer_conventions`) AFTER the whole
            // module is lowered (it needs the finished blocks + liveness). Default to the
            // conservative `Own` everywhere here — byte-for-byte today's behaviour.
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: self.blocks,
            temp_types: self.temp_types,
            temp_count: self.temp_count,
            intrinsic_slots: self.intrinsic_slots.clone(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: std::collections::HashMap::new(),
            tco_exact_slots: Vec::new(),
            consumed_global_slots: Vec::new(),
            alias_boxes: Default::default(),
            borrowed_record_lists: self.record_pointer_temps,
            ret_may_alias: false,
            rc_taken: Default::default(),
            never_frozen: Default::default(),
            checked_writes: Default::default(),
            interleaved_loops: Default::default(),
        }
    }

    /// Emit a Const instruction and return the fresh temp.
    fn const_temp(&mut self, val: Const) -> Temp {
        let ty = const_type(&val);
        let dst = self.alloc_temp(ty);
        self.emit(Instruction::Const { dst, val });
        dst
    }

    /// Snapshot the plain SSA var-slot → (temp, type) bindings before lowering a branch. Excludes
    /// heap-cell slots (their `slots` entry is a stable cell pointer — reassignment goes through
    /// the cell, not by rebinding the slot) and global var slots (read/written through the module
    /// global, so reassignment is already join-coherent). What remains is exactly the set of slots
    /// whose value lives in a function-local SSA temp that a branch can rebind — the slots that
    /// need a join phi if mutated. Vals never reassign, so although vals are included here they
    /// can never be detected as "reassigned" and so never get a (harmless) phi.
    fn plain_var_slot_snapshot(&self, ctx: &LowerCtx) -> Vec<(usize, Temp, Type)> {
        let mut snapshot: Vec<_> = self.slots
            .iter()
            .filter(|(slot, _)| {
                !self.cell_slots.contains_key(*slot) && !ctx.global_var_slots.contains(*slot)
            })
            .map(|(slot, temp)| {
                let ty = self.temp_types.get(temp).cloned().unwrap_or(Type::Null);
                (*slot, *temp, ty)
            })
            .collect();
        snapshot.sort_unstable_by_key(|(slot, _, _)| *slot);
        snapshot
    }

    /// Given a pre-branch slot snapshot, return the slots whose `slots` entry the branch REBOUND
    /// to a different temp (i.e. a `var` reassigned inside the branch), as (slot, new temp).
    fn collect_reassigned_slots(&self, pre: &[(usize, Temp, Type)], ctx: &LowerCtx) -> Vec<(usize, Temp)> {
        pre.iter()
            .filter_map(|(slot, old_temp, _)| {
                if self.cell_slots.contains_key(slot) || ctx.global_var_slots.contains(slot) {
                    return None;
                }
                match self.slots.get(slot) {
                    Some(new_temp) if new_temp != old_temp => Some((*slot, *new_temp)),
                    _ => None,
                }
            })
            .collect()
    }

    /// Restore the plain var-slot bindings captured by `plain_var_slot_snapshot`, and drop those a
    /// branch declared, so code lowered later never names a temp that does not dominate it. A branch
    /// can be lowered twice (an inlined lambda), binding the same slot again.
    fn restore_plain_var_slots(&mut self, pre: &[(usize, Temp, Type)], ctx: &LowerCtx) {
        let outer: std::collections::HashSet<usize> = pre.iter().map(|(slot, _, _)| *slot).collect();
        let cells = &self.cell_slots;
        self.slots.retain(|slot, _| {
            outer.contains(slot) || cells.contains_key(slot) || ctx.global_var_slots.contains(slot)
        });
        for (slot, temp, _) in pre {
            self.slots.insert(*slot, *temp);
        }
    }

    fn is_current_block_terminated(&self) -> bool {
        let id = self.current_block;
        // A diverged (post-tail-call) block is effectively terminated: control never
        // reaches it, so callers must not append a Jump or treat it as a phi predecessor.
        if self.diverged_blocks.contains(&id) {
            return true;
        }
        self.blocks
            .iter()
            .find(|b| b.id == id)
            .map(|b| !matches!(b.terminator, Terminator::Unreachable))
            .unwrap_or(false)
    }
}

