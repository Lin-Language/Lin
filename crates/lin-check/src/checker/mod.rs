use lin_common::{Diagnostic, Span};
use lin_parse::ast::{Expr, Module, Stmt};

use crate::compat::is_compatible_env;
use helpers::collect_type_subs;
use crate::env::TypeEnv;
use crate::resolve::resolve_type_spanned;
use crate::typed_ir::*;
use crate::types::Type;

mod call;
mod flow;
mod expr;
mod fold_diag;
mod function;
mod helpers;
mod join_narrow;
mod narrow_copy;
mod is_proof;
mod json_float;
mod unannotated;
mod poisoned;
mod type_order;
mod destructure;
mod hints;
pub(crate) use hints::is_typo;
pub use helpers::{dynamic_container_record_item_bind, integer_range, weak_anyval_bind};
mod intrinsics;
mod literal_tails;
mod pair_shape;
mod literal_widen;
mod fn_adapt;
mod ops;
mod after_call;
mod alias_written;
mod any_widening;
mod seed_join;
mod source_help;
mod stale;
mod stored_copy;
mod local_mix;
mod param_use;
mod pattern;
pub(crate) mod same_record;
mod stmt;
mod stream_dispatch;
pub(crate) mod thread_globals;
pub(crate) mod returns;

/// Transient checker state captured by `checker_state_snapshot` and rolled back by
/// `restore_checker_state` when a speculative check is DISCARDED.
#[derive(Clone)]
pub(crate) struct CheckerSnapshot {
    function_scope_depths: usize,
    capture_frames: Vec<std::collections::HashSet<usize>>,
    scope_depth: usize,
    current_function: Option<String>,
    in_tail_position: bool,
    param_def_span_types: usize,
    handle_calls: usize,
    diagnostics: usize,
    expr_type_records: usize,
    span_type_map: usize,
    solved_log: usize,
    consumed_streams: std::collections::HashSet<usize>,
    index_narrowings: Vec<crate::checker::expr::IndexNarrow>,
    function_typed_context: bool,
    ret_frames: Vec<returns::RetFrame>,
    discard_tail: bool,
}

#[derive(Clone)]
pub struct Checker {
    env: TypeEnv,
    diagnostics: Vec<Diagnostic>,
    current_function: Option<String>,
    /// True when compiling an expression that is in tail position of current_function.
    in_tail_position: bool,
    /// What checking the literal data written at a span against a type gave, while the outermost
    /// literal that several records could be is open (or a result literal of literal_tails.rs),
    /// and how many such literals are. Without it
    /// each level of a nested literal is checked twice or more.
    literal_trials: std::collections::HashMap<(u32, u32, u32, String), Result<TypedExpr, Diagnostic>>,
    literal_trial_depth: usize,
    /// Set while checking an object/array literal against the dynamic top type (`AnyVal`): such a
    /// literal is wire-shaped data, so it stays a string-keyed map (decision 2 packs typed records only).
    pub(crate) dynamic_literal: bool,
    /// Set while checking a `has` pattern, which narrows nothing and so claims nothing (is_proof.rs).
    in_has_pattern: bool,
    intrinsic_slots: std::collections::HashMap<usize, String>,
    /// Bindings whose value is an `AnyVal` because something was declared so (see `is_declared_anyval`).
    declared_anyval_slots: std::collections::HashSet<usize>,
    /// Set of slots that were forward-declared and should reuse their slot on binding.
    forward_declared: std::collections::HashSet<usize>,
    /// Statements a `check_stmt` call wants emitted AFTER the statement it returns (the nested
    /// sub-destructures of `val [[a, b], c] = …`). Drained by `check_stmt_into`.
    pub(crate) trailing_stmts: Vec<TypedStmt>,
    /// Stack of capture sets — one entry per nested function being compiled.
    /// The inner-most function accumulates captures here.
    capture_stack: Vec<std::collections::HashMap<usize, Capture>>,
    /// Scope depth when each function was entered (parallel to capture_stack).
    function_scope_depths: Vec<usize>,
    /// Source offset of each function being checked (parallel to `capture_stack`).
    fn_starts: Vec<u32>,
    /// Variables assigned, or whose narrowing a call invalidated, while checking each function
    /// being checked (parallel to `capture_stack`); the set a call of that function can change.
    frame_assigned: Vec<std::collections::HashSet<usize>>,
    /// Source offsets of every assignment in the module, by variable name.
    assign_positions: std::collections::HashMap<String, Vec<u32>>,
    /// The names some function literal of the module assigns.
    closure_assigned: std::collections::HashSet<String>,
    /// Variables that a closure which is still reachable (stored, returned, or handed to a function
    /// that may keep it) assigns: any call that can run it invalidates their narrowing.
    escaped_assigned: std::collections::HashSet<usize>,
    /// For each function literal completed and not yet consumed by a call or a statement end, the
    /// variables it may assign when run.
    closure_log: Vec<std::collections::HashSet<usize>>,
    /// (use_span, display_type, def_span) — collected for every identifier use.
    /// Used by the LSP for hover and go-to-definition.
    pub span_type_map: Vec<(Span, String, Option<Span>)>,
    /// When true, `infer_expr` records every successfully-inferred expression's type (see
    /// `expr_types`). Set by the LSP only; off for build/check/test so they pay nothing.
    pub record_expr_types: bool,
    /// Raw (unzonked) records behind `expr_types`: (node `span()`, node `full_span()`, type).
    /// Rolled back with discarded speculative checks (`checker_state_snapshot`).
    expr_type_records: Vec<(Span, Span, Type)>,
    /// (node `span()`, node `full_span()`, zonked display type) for every expression inferred
    /// while `record_expr_types` was set — rendered at the end of `check_module` (on success AND
    /// failure, so a half-typed file still yields the types of what did check). The span pair
    /// identifies the AST node; the LSP uses it to type a dot-completion receiver.
    pub expr_types: Vec<(Span, Span, String)>,
    /// The zonked `Type` behind each `expr_types` entry (same order). LSP only: lets it ask the
    /// compat check (`compat::is_compatible_env`) about a receiver instead of comparing rendered names.
    pub expr_types_raw: Vec<(Span, Span, Type)>,
    /// Pre-resolved import types: (module_path, export_name) -> Type.
    /// When set, used instead of fresh TypeVars for import bindings.
    pub import_types: std::collections::HashMap<(String, String), Type>,
    /// Imported function overload sets (ADR-014 cross-module): (module_path, name) → all members
    /// as (function type, mangled emitted symbol). Seeded from `ModuleSignature.overloads`. When an
    /// imported name appears here it is registered as an overload set in the env, so the ordinary
    /// call-site overload resolution applies and each member lowers to its own `Named` target.
    pub import_overloads: std::collections::HashMap<(String, String), Vec<(Type, String)>>,
    /// `(import path, export name)` of imported exports that are values rather than function
    /// declarations (see `ImportSlot::is_value`).
    pub import_value_exports: std::collections::HashSet<(String, String)>,
    /// The imported values that only name a function (`ModuleSignature::fn_aliases`).
    pub import_aliases: std::collections::HashMap<(String, String), Vec<crate::fn_alias::Hop>>,
    /// `(import path, export)` pairs whose use from another thread touches the exporting module's
    /// shared mutable state (`TypedModule::shared_state_exports` of the imports).
    pub import_shared_state: std::collections::HashSet<(String, String)>,
    /// This module's own `shared_state_exports`, computed by `check_thread_global_access`.
    pub(crate) shared_state_exports: std::collections::BTreeSet<String>,
    pub(crate) thread_bound_imports: std::collections::BTreeSet<usize>,
    /// `TypedModule::thread_reads` / `agg_reach`, computed by `check_thread_global_access`.
    pub(crate) thread_reads: Vec<ThreadRead>,
    pub(crate) agg_reach: std::collections::BTreeMap<String, Vec<ThreadRoot>>,
    /// Stdlib export index: export-name -> list of stdlib module paths that export it. Used to
    /// suggest the RIGHT module when an `import { x } from "m"` names an `x` that `m` doesn't
    /// export but some other stdlib module does (e.g. `gunzip` lives in `std/compress`).
    pub stdlib_export_index: std::collections::HashMap<String, Vec<String>>,
    /// Exported `type` decls visible from imports: (module_path, type_name) -> (params, body).
    /// An `import { Foo } from "m"` whose `Foo` matches an entry here registers it into the
    /// type env so `Foo` resolves in type annotations (the type-level analogue of `import_types`).
    pub import_type_decls: std::collections::HashMap<(String, String), (Vec<String>, Type)>,
    /// Import paths whose FULL signature (value + type exports) is loaded — i.e. resolved into a
    /// complete `TypedModule`. An `import { x } from "p"` naming an `x` that path `p` does not
    /// export is rejected ONLY when `p` is in this set, so partial-knowledge contexts (SCC Phase-2
    /// value-only seeding, isolated checks) never produce a false "no export".
    pub fully_resolved_import_paths: std::collections::HashSet<String>,
    /// Global accumulator of TypeVar solutions discovered during inference.
    /// Populated by every call to collect_type_subs. Used by the zonking pass.
    solved_type_vars: std::collections::HashMap<u32, Type>,
    /// Insertion order of `solved_type_vars` keys (it is insert-only), for speculative rollback.
    solved_type_var_log: Vec<u32>,
    /// TypeVar IDs from imported module signatures. These are generic "any" slots
    /// that must never be solved to a concrete type in this module's zonking pass.
    protected_type_vars: std::collections::HashSet<u32>,
    /// Slots of mutable global (`var`) bindings. Used by the async var-capture check.
    mutable_global_slots: std::collections::HashMap<usize, String>,
    /// Set by a call site just before checking a callback argument: for each declared callback
    /// parameter, whether the iterator index-parameter check applies (`false` = skip: a type
    /// variable bound only by a literal default). Set only for a bare lambda argument and taken at
    /// the start of `infer_function_with_hints` (issue #36). `None` = unknown, apply the check.
    pub(crate) callback_declared_concrete: Option<Vec<bool>>,
    /// Parameter types already known to hold `AnyVal`, for a callback that is otherwise inferred
    /// without hints. Taken at the start of `infer_function`.
    callback_known_params: Option<Vec<Option<Type>>>,
    /// Affine resource tracking (streams brief §7): slots of `Stream`-typed `val` bindings that
    /// have already been CONSUMED (read as a value). A `Stream` is use-at-most-once; reading the
    /// same binding twice is a use-after-move ERROR. Flow-sensitive: if/match snapshot this set
    /// per branch and merge conservatively (a binding consumed in ANY branch is consumed after).
    /// Dropping (never consuming) is FINE — the RC finalizer closes the fd; only double-use errors.
    consumed_streams: std::collections::HashSet<usize>,
    /// When true, an `AnyVal` value is permitted to flow into a fully-concrete target without
    /// an explicit `fromJson` decode (ADR-009). Set only for the trusted stdlib, whose
    /// wrappers forward `AnyVal` handles into concrete intrinsic/foreign params by design.
    /// User modules check with `false`, so `val p: Person = readJson(...)` is a type error.
    pub lenient_json: bool,
    /// When true, `lin_*` compiler intrinsics may be referenced by name (as call targets or
    /// values). True for trusted stdlib modules (which re-export them under clean names) and when
    /// the `LIN_ALLOW_INTRINSICS` test escape hatch is set; false for user code, which must use the
    /// stdlib wrappers (ADR-032). Set by the compile pipeline from `is_stdlib`.
    pub allow_intrinsics: bool,
    /// Phase 0 monomorphized generics: maps a generic function's binding name to the
    /// (type-param name → quantified TypeVar id) assignment chosen during forward declaration.
    /// `infer_function` reuses the SAME ids so the forward-declared signature (used by call-site
    /// inference) and the body's parameter types agree. The ids live in the ≥9000 range so they
    /// behave like intrinsic generic slots: never globally solved, instantiated per call site via
    /// a local subs map (`collect_and_save_subs` skips ≥9000).
    /// Each entry is keyed by the function literal's span as well as the name, so the members of
    /// a generic OVERLOAD set (several `val f = <K>(...)` in one scope, ADR-014) each keep their
    /// own ids instead of all binding the last member's.
    generic_fn_params: std::collections::HashMap<String, Vec<(Span, Vec<(String, u32)>)>>,
    /// Next free quantified-generic TypeVar id (≥9000, above the intrinsic slot 9000).
    next_generic_tv: u32,
    /// Quantified-generic TypeVar ids carrying a NUMERIC bound (ADR-008, reversed). A `Number`
    /// parameter annotation resolves to a FRESH constrained generic TypeVar in this set: arithmetic
    /// is permitted on it (the bound guarantees a numeric family), and at each call site the binding
    /// concrete type must satisfy the bound (a `String`/`Bool`/… argument is rejected). Each `Number`
    /// occurrence mints its own id, so `(a: Number, b: Number)` lets `a`/`b` specialize independently.
    /// Monomorphization (`lin-ir`) then produces a native unboxed copy per concrete family — zero
    /// runtime cost, matching `Int32`. See `resolve_param_type` and the call-site bound check.
    pub(crate) numeric_tvs: std::collections::HashSet<u32>,
    pub(crate) rec_keep: std::collections::HashSet<u32>,
    /// Where an identifier is the callee of a call, not a value.
    callee_starts: std::collections::HashSet<u32>,
    /// The typed arguments, up to the source that may be a stream, of a call that
    /// `split_call_on_stream` has to finish.
    split_sources: Vec<TypedExpr>,
    /// Phase 4.5b: element-type hint for an INTERMEDIATE `val <name> = lin_array_allocate(..)`
    /// binding inside a combinator whose declared return is `Array(elem)`. When the active value
    /// binding's name matches `.0` and its RHS is a fresh `lin_array_allocate` call, `check_stmt`
    /// pins the binding's element type to `.1` (the declared-return element), so monomorphization
    /// turns `Array(U)` into a concrete `Array(Int32)` and codegen emits a flat allocation that
    /// matches the flat reader. Set/cleared around the body in `infer_function`; gated to the
    /// allocation intrinsic so no other binding's representation changes. See ADR for rationale.
    array_alloc_elem_hint: Option<(String, Type)>,
    /// Origin of each value-import binding, keyed by the LOCAL name it is bound under (honouring
    /// `as` aliases). `(module_path, export_name)`. Used by `replace <name> = ...` (ADR-036) to
    /// resolve which imported export a mock targets, so lowering can override its canonical symbol.
    import_origins: std::collections::HashMap<String, (String, String)>,
    /// Absolute directory of the file being checked; `std/process.sourceDir()` folds to it.
    pub source_dir: Option<String>,
    /// Local slot -> export name, for bindings imported from `std/async` (a shadowing local has a different slot).
    std_async_slots: std::collections::HashMap<usize, String>,
    /// Env slots of the import bindings of std/object's read-only `keys`/`values`/`entries`
    /// (every overload member). Only a call whose callee resolves to one of THESE slots may pass a
    /// record / `AnyVal` object into a generic `{ K: V }` param (ADR-026) — a shadowing local of
    /// the same name has a different slot.
    pub(crate) object_map_reader_slots: std::collections::HashSet<usize>,
    /// Env slots of the import bindings of std/array's `sortBy` and `searchBy`, each with the
    /// position of its key function. A call through one of these slots has the key function's return
    /// type checked for orderability (ADR-031): an object key would silently compare equal at
    /// runtime, so it is a compile-time error.
    pub(crate) sort_key_slots: std::collections::HashMap<usize, usize>,
    /// Import binding slots of std/array's `push` (`dynamic_container_record_item_bind`).
    pub(crate) std_push_slots: std::collections::HashSet<usize>,
    /// Collected `replace` overrides (ADR-036), threaded into `TypedModule::replacements`.
    replacements: Vec<crate::typed_ir::Replacement>,
    /// Sum aliases this module's own type decls registered (persisted as `TypedModule.sum_aliases`).
    own_sum_aliases: Vec<(String, Type)>,
    /// Record bounds of the hidden type parameters this module declared (`TypedModule.record_bounds`).
    own_record_bounds: Vec<(u32, indexmap::IndexMap<String, Type>)>,
    /// The signatures of this module's imported functions by local name, with the module path
    /// (`param_use` reads them before the import statements are checked).
    import_sigs: std::collections::HashMap<String, (String, Vec<Type>)>,
    /// Parameter names by local function name, one list per overload.
    call_names: std::collections::HashMap<String, Vec<Vec<String>>>,
    /// The `(module, export)` behind each local name imported from the stdlib.
    std_imports: std::collections::HashMap<String, (String, String)>,
    probing_swap: bool,
    /// The records a local about to be declared is later given beside a hidden parameter's record.
    pub(crate) local_mix: Vec<lin_parse::ast::Expr>,
    /// The `val` about to be checked is written through later in its block (`v["f"] = ..`).
    pub(crate) alias_written: bool,
    /// The functions, by the start of their span, whose declared record return type is the type of
    /// the hidden record parameter at this index (the body returns only that parameter).
    bound_returns: std::collections::HashMap<u32, crate::compat::BoundReturn>,
    /// The next call is a whole statement, so nothing reads its result.
    statement_call: bool,
    /// Spread a sum variable as the variant an `if` test named.
    spread_as_tested: bool,
    /// Calls that end a callback body and whose values are discarded.
    discarded_results: Vec<(Span, Type)>,
    /// Literals written with a type suffix, which no context retypes (spec §21).
    suffixed_literals: std::collections::HashSet<(u32, u32, u32)>,
    /// Functions (by the start of their span) whose name is read before their definition is checked,
    /// by an earlier statement or by their own body. Such a reader holds the forward-declared
    /// signature, so the definition returns exactly the declared type.
    read_early: std::collections::HashSet<u32>,
    /// This module's identity tag (hash of its source). Every `type` declaration it makes gets the
    /// module-qualified id `Name@<tag>`, which is what `Type::Named` cycle references carry
    /// (simplification stage 3). Empty for tag-less checkers (unit tests, the LSP): ids are then
    /// bare names, i.e. the pre-stage-3 behaviour.
    pub module_tag: String,
    /// First id of this module's quantified type-parameter range (0: the shared legacy range).
    pub generic_tv_base: u32,
    /// Import path -> the tag of the module that path resolved to, so an imported type's id
    /// (`Name@<tag>`) can be rebuilt on the importing side.
    pub import_module_tags: std::collections::HashMap<String, String>,
    /// `(id, params, resolved body)` of every `type` declaration THIS module made, persisted in
    /// `TypedModule.decls` so a cache hit re-registers them (stage 3).
    own_decls: Vec<(String, Vec<String>, Type)>,
    /// The narrowed names the arms being checked may read from a copy: a write through one is typed
    /// against the tested type, never against the union.
    pub(crate) narrow_copied: Vec<narrow_copy::NarrowCopy>,
    /// `(std/iter export, call span)` for every call of a stream-only-redirected combinator on a
    /// definite-Stream receiver; checked against `replacements` at module end (#89).
    stream_only_calls: Vec<(String, Span)>,
    bound_arguments: Vec<any_widening::BoundArgument>,
    /// One frame per function being checked (innermost last): what its `return`s must satisfy and
    /// what they produced. See `checker::returns`.
    ret_frames: Vec<returns::RetFrame>,
    /// True while the final value of a multi-statement body is checked: whatever is not a `return` there is
    /// discarded and the body falls off its end with `Null`.
    discard_tail: bool,
    /// Read block bodies in their pre-`return` meaning (the final expression is the value) unless
    /// the body already uses `return`. Set only by `lin migrate-return`.
    pub legacy_block_tail: bool,
    /// Slots widened by the branches of the `if`/`match` just checked that fall through.
    survivor_kills: std::collections::HashSet<usize>,
    /// Index-narrowing invalidations (`Some(name)`: a write to `name`, `None`: a call) made by the
    /// branches of the `if`/`match` just checked that fall through.
    survivor_events: Vec<Option<String>>,
    /// Every index-narrowing invalidation so far, in order; `in_branch` slices it per region.
    pub(crate) index_events: Vec<Option<String>>,
    pub(crate) last_branch_events: Vec<Option<String>>,
    /// Reads of an index place whose narrowing was dropped, with why. Used to explain a later error.
    pub(crate) dropped_reads: Vec<(Span, crate::checker::expr::DropCause)>,
    /// Index places a type test has read, with the slot of the binding each is rooted at.
    tested_places: Vec<(crate::checker::expr::PlacePath, usize)>,
    /// Later reads of those places, which the test did not narrow. Used to explain a later error.
    reads_after_test: Vec<Span>,
    /// The `AnyVal` variables whose narrowing a write ended, by slot, with that write.
    pub(crate) anyval_ended: std::collections::HashMap<usize, crate::checker::expr::DropCause>,
    /// The facts of every structural `is` test that kept its value as the same record.
    pub(crate) same_record_views: Vec<same_record::SameView>,
    /// Library functions (module, export) imported as plain bindings, by the slot they were bound to.
    /// Functions bound by `val` that write nothing (`note_write_free`).
    pub(crate) write_free_slots: std::collections::HashSet<usize>,
    /// What calling each `val` function certainly writes (see `stale`).
    pub(crate) function_writes: std::collections::HashMap<usize, stale::Writes>,
    /// How many right operands of `&&`/`||` are being checked.
    pub(crate) condition_operands: usize,
    pub(crate) std_import_slots: std::collections::HashMap<usize, (String, String)>,
    /// Exports a `replace` in the program mocks: a call to one may run any code.
    pub mocked_exports: std::collections::HashSet<(String, String)>,
    /// Definition-site (`name_span`, inferred `Type`) entry for EVERY function/lambda parameter
    /// with a name span — recorded when the param is typed in `infer_function`(`_with_hints`),
    /// whether or not the param is ever used. At the end of `check_module` each `Type` is zonked
    /// (so a parameter whose type was inferred from the call context resolves to the concrete
    /// type, not an unsolved `?T`) and appended to `span_type_map` as a self-entry
    /// (`use_span == def_span == name_span`). This makes a parameter's inferred type recoverable
    /// directly at its name span for LSP inlay hints, including UNUSED unannotated params (which
    /// `infer_ident` never records, since only USES populate `span_type_map`). Metadata-only.
    param_def_span_types: Vec<(Span, Type)>,
    /// The type variables created for parameters that have neither an annotation nor a type from
    /// their context, with each parameter's name and span. A use of the function solves them.
    inferred_params: std::collections::HashMap<u32, (String, Span)>,
    /// The variable of each of `inferred_params`, by the parameter's name span.
    inferred_by_span: std::collections::HashMap<Span, u32>,
    /// The name span of each of `inferred_params`, by the parameter's slot.
    inferred_slots: std::collections::HashMap<usize, Span>,
    /// The argument whose use solved each of `inferred_params`.
    inferred_first_use: std::collections::HashMap<u32, Span>,
    /// The `(position, variable)` of each declared function's parameters in `inferred_params`, by
    /// the span of the function's name.
    inferred_of_function: std::collections::HashMap<Span, Vec<(usize, u32)>>,
    /// Slots bound by a failed declaration with no annotation, the spans that use them, and the
    /// type aliases that failed.
    poisoned_slots: std::collections::HashSet<usize>,
    poisoned_uses: Vec<Span>,
    failed_types: std::collections::HashSet<String>,
    /// Generic type declarations of this module that reach themselves through generic ones.
    cyclic_generics: std::collections::HashSet<String>,
    /// Set on every pass over the module but the first.
    rechecking: bool,
    /// The types an earlier pass over the module found for parameters, by name span.
    param_seeds: std::collections::HashMap<Span, unannotated::Seed>,
    /// Those of `inferred_params` that belong to a function a `val` declares.
    declared_inferred_params: std::collections::HashSet<u32>,
    /// (call span, result type) of every call whose result is a parameterised opaque handle
    /// (`worker(...)` → `Worker<Msg, Reply>`, ADR-040) with a type-variable argument. Re-checked
    /// after inference finishes: an argument still unsolved then (`val w = worker(n => n + 1, ...)`)
    /// can never be specialised, so it is reported AT the call rather than at a later `request`.
    handle_calls: Vec<HandleCall>,
    /// Definition-site (`name_span`, inferred `Type`) entry for every simple `val`/`var` binding.
    /// Pushed in `check_stmt` once the binding's final type is known (after `typed_value.ty()`
    /// and any annotation reconciliation). At end of `check_module` each `Type` is zonked and
    /// appended to `span_type_map` as a self-entry (`use_span == def_span == name_span`), so
    /// the LSP can colour the binding NAME correctly (e.g. `function` when the RHS is a lambda).
    /// Only simple `Pattern::Ident` bindings emit an entry; destructuring patterns are skipped.
    /// Purely additive metadata: does not affect `typed_module`, inferred types, or diagnostics.
    binding_def_span_types: Vec<(Span, Type)>,
    /// Path-11 lambda-set inference: monotonic id generator for syntactic lambdas. Each
    /// `TypedExpr::Function` the checker builds is stamped with a fresh id (≥1; 0 means
    /// "unassigned"), so its function type can carry `LambdaSet::singleton(id)`. Inert metadata —
    /// used only by the shadow-mode classification/statistics pass (`crate::lambda_set_stats`).
    next_lambda_id: u32,
    /// Active flow-narrowings for INDEX PLACES (`obj[key]`) derived from an `if`/`else`
    /// null-test condition (`if m[k] != null then m[k] else …`). `infer_index` consults this
    /// to tighten a matching read's static type (drop `Null`) while the relevant branch is being
    /// checked. Pushed before a branch (`apply_null_narrowing`) and truncated back after it
    /// (`infer_if`). Sound because re-reading `obj[key]` with `obj`/`key` unchanged yields the
    /// same value — the narrowing only tightens the type, never widens. Any assignment to `obj`
    /// (or `key`) within the branch invalidates the matching entries (`clear_index_narrowings_for`).
    pub(crate) index_narrowings: Vec<crate::checker::expr::IndexNarrow>,
    /// The index facts as the last `match` guard left them.
    pub(crate) guard_facts: Vec<crate::checker::expr::IndexNarrow>,
    /// For each `&&`/`||` (by span), the places tested by its left operand that running the right one
    /// may have changed.
    pub(crate) condition_lost: std::collections::HashMap<lin_common::Span, Vec<(crate::checker::expr::NarrowPlace, bool)>>,
    /// Set while checking the left operand of `??`: a field read through a sum identifier narrowed to one variant
    /// is then typed as the unnarrowed (nullable) read.
    pub(crate) plain_sum_field_reads: bool,
    /// The index read about to be inferred is the left of a `??`.
    pub(crate) coalesced_read: bool,
    /// Raw AST type bodies for every top-level `type` declaration in the current module,
    /// keyed by name. Populated during `forward_declare_types` so error messages can show
    /// the source-level shape of a Named type even before `check_stmt` has resolved it.
    pub(crate) raw_type_decls: std::collections::HashMap<String, lin_parse::ast::TypeExpr>,
    /// Expressions `check_again` could not type.
    failed_checks: std::collections::HashSet<(u32, u32, u32)>,
    /// Set while the branches of an `if` or `match` are each checked against a list type.
    push_lists: bool,
    /// Lambdas whose body did not type towards the result their caller fixes.
    failed_result_types: std::collections::HashSet<(u32, u32, u32)>,
    /// Expected RESULT type for the IMMEDIATELY-NEXT generic call/dot-call inference (ADR-017).
    /// Set by `check_expr` just before it falls through to `infer_expr` for a `Call`/`DotCall`
    /// whose context supplies an expected type; CONSUMED (taken) at the top of `infer_call`/
    /// `infer_dot_call` so it never leaks into nested argument inference. Drives expected-result-
    /// type-directed generic inference: the call unifies this against the function's declared
    /// return to pre-seed its type-parameter substitutions (and, for a dot-call, derives an
    /// expected type for the receiver call, propagating through method chains). When `None` (or it
    /// fails to determine a param), inference falls back to today's bottom-up, argument-driven path.
    expected_call_result: Option<Type>,
    /// Field values written beside a spread that did not check as the expected field type.
    failed_written_fields: Vec<((Span, Span), Type)>,
    written_field_depth: u32,
    /// The last call error that a retry under its `is`-proven arguments did not clear, with the
    /// slots that were narrowed. An enclosing call that would narrow no others need not retry it,
    /// which would otherwise double the work at every level of nesting.
    failed_narrowed_retry: Option<(Span, String, Vec<usize>)>,
    /// Set while a callback is typed with an expected-result hint that may be withdrawn.
    seed_hint_only: bool,
    /// Set while a callback is typed again to find why its result does not fit: its body is then
    /// checked against the expected return.
    check_callback_body: bool,
    /// Set while a call's arguments are typed: an expected type there may be a guess at a type
    /// parameter rather than a declaration.
    guessed_expectation: bool,
    /// The type a callback's literal-bound result was widened to, by the callback's span, so a
    /// call typed again (inside an enclosing callback) does not rediscover it at every level.
    widened_literal_callbacks: std::collections::HashMap<(u32, u32), Type>,
    /// The tuple-shaped result expected of the calls at these positions (see `pair_shape`).
    call_shapes: std::collections::HashMap<(u32, u32), Type>,
    /// The unknowns standing in hints, which must not reach a type the program is given.
    shape_vars: std::collections::HashSet<u32>,
    /// The same for the callbacks at these positions, and whether the arguments at these positions
    /// need a hint.
    callback_shapes: std::collections::HashMap<(u32, u32), Type>,
    shaped_args: std::collections::HashMap<(u32, u32), bool>,
    /// The initialisers of unannotated `val`s holding lists of lists, by slot.
    list_vals: std::collections::HashMap<usize, lin_parse::ast::Expr>,
    /// What `explain_fold_mismatch` answered for an error, by its span and message.
    fold_explanations: std::collections::HashMap<(u32, u32, String), Diagnostic>,
    /// Set while an expression is inferred under an expected type that mentions a function type: a bare generic
    /// function in a branch or array element there is instantiated at that type, so it is not reported.
    pub(crate) function_typed_context: bool,
    /// Spans already reported as shadowing errors (keyed by `(file_id, start, end)`).
    /// Prevents duplicate diagnostics when a speculative type-check re-visits a binding site.
    reported_shadow_spans: std::collections::HashSet<(u32, u32, u32)>,
    /// Slot of the CURRENT function being compiled — set when `infer_function` is entered for a
    /// forward-declared function (one that already has a slot in the env). Used by `infer_ident`
    /// to suppress self-capture: a locally-defined function references itself in its own body
    /// (e.g. for TCO), but the closure env cannot hold a pointer to the closure being built (the
    /// env is constructed BEFORE the closure value exists). The self-reference is resolved
    /// directly via the function's LLVM symbol, not through the env. Stack of Option<usize> to
    /// handle nested function definitions.
    /// Each entry also carries that function's OWN quantified type-parameter ids, which a
    /// polymorphically recursive call may re-instantiate (#525).
    current_fn_self_slots: Vec<(usize, Vec<u32>)>,
}

impl Default for Checker {
    fn default() -> Self {
        Self::new()
    }
}

impl Checker {
    /// Set the module's identity tag and give its quantified type parameters their own id range
    /// (#508 review), with no other module's range to avoid (the LSP's single-buffer check).
    pub fn set_module_tag(&mut self, tag: impl Into<String>) {
        self.set_module_tag_avoiding(tag, std::iter::empty())
    }

    /// Set the module's identity tag and give its quantified type parameters an id range disjoint
    /// from every range in `taken` (the modules it can see: its imports, SCC peers). Every module
    /// used to number them from 9001, so an imported generic's leftover parameter (`E` of an
    /// imported `ok`) had the same id as the importer's own rigid parameter and was mistaken for it.
    /// The range is picked from a hash of the tag and, on a collision, the next free one, so it
    /// depends only on the tag and the ranges it must avoid (cache-stable: those are fixed by the
    /// imports, which are part of the cache key). Ranges are 65536 ids wide in buckets 1..=64999;
    /// bucket 0 (from 9001) is left to the checker's hard-coded intrinsic ids, and the top stays
    /// below the `AnyVal` wildcard `u32::MAX` (#525 re-review).
    pub fn set_module_tag_avoiding(&mut self, tag: impl Into<String>, taken: impl IntoIterator<Item = u32>) {
        self.module_tag = tag.into();
        let taken: std::collections::HashSet<u32> = taken.into_iter().collect();
        self.generic_tv_base = Self::pick_generic_tv_base(&self.module_tag, &taken);
        if self.generic_tv_base != 0 {
            self.next_generic_tv = self.generic_tv_base;
        }
    }

    /// A fresh quantified type-parameter id from this module's range. A module's range holds 65536
    /// ids; running past it would alias the next module's range, so it is a hard error.
    /// the hidden type-parameter names for parameters annotated with an inline record.
    /// `declared` lists the parameters, by function start and index, that keep their declared type.
    pub(crate) fn record_param_names(&mut self, type_params: &[String], params: &[lin_parse::ast::Param], declared: &std::collections::HashSet<(u32, usize)>, fn_start: u32) -> Vec<(usize, String)> {
        // Whether the annotation names a type parameter: a short upper-case name that no `type` declares.
        fn mentions_name(t: &lin_parse::ast::TypeExpr, is_param: &dyn Fn(&str) -> bool) -> bool {
            use lin_parse::ast::TypeExpr as T;
            let go = |t: &T| mentions_name(t, is_param);
            match t {
                T::Named(n, _) => n.len() <= 2 && n.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && is_param(n),
                T::Generic(_, a, _) => a.iter().any(go),
                T::Array(i, _) => go(i),
                T::FixedArray(v, _) | T::Union(v, _) | T::Intersection(v, _) | T::TaggedUnion(v, _) => v.iter().any(go),
                T::Function(p, r, _) => p.iter().any(go) || go(r),
                T::Object(f, _) => f.iter().any(|(_, t)| go(t)),
                T::IndexSig(k, v, _) => go(k) || go(v),
                _ => false,
            }
        }
        let mut out = Vec::new();
        for (i, p) in params.iter().enumerate() {
            let Some(ann) = p.type_ann.as_ref() else { continue };
            let env = &self.env;
            let is_param = |n: &str| type_params.iter().any(|t| t == n) || env.lookup_type(n).is_none_or(|d| matches!(d.body, Type::TypeVar(_)));
            if (mentions_name(ann, &is_param) && !matches!(ann, lin_parse::ast::TypeExpr::Object(..))) || declared.contains(&(fn_start, i)) {
                continue;
            }
            let mut leaf = ann;
            while let lin_parse::ast::TypeExpr::Array(inner, _) | lin_parse::ast::TypeExpr::IndexSig(_, inner, _) = leaf {
                leaf = inner;
            }
            let hidden = match leaf {
                lin_parse::ast::TypeExpr::Object(f, _) => !f.is_empty(),
                lin_parse::ast::TypeExpr::Intersection(..) => true,
                lin_parse::ast::TypeExpr::Generic(..) => {
                    matches!(self.resolve_type_with_number(leaf), Ok(Type::Object { sealed: false, ref fields, .. }) if !fields.is_empty())
                }
                _ => false,
            };
            if hidden {
                out.push((i, format!("$rec{}", i)));
            }
        }
        out
    }

    pub(crate) fn fresh_generic_tv(&mut self) -> u32 {
        let id = self.next_generic_tv;
        if self.generic_tv_base != 0 {
            assert!(
                id < self.generic_tv_base + 20000,
                "module `{}` declares more than 20000 generic type parameters",
                self.module_tag
            );
        }
        self.next_generic_tv += 1;
        crate::compat::clear_record_bound(id);
        id
    }

    /// The range base `set_module_tag_avoiding` picks for `tag` (0: tag-less, the legacy 9001 range).
    pub fn pick_generic_tv_base(tag: &str, taken: &std::collections::HashSet<u32>) -> u32 {
        const BUCKETS: u32 = 64_999;
        if tag.is_empty() {
            return 0;
        }
        let mut h: u32 = 0x811c_9dc5;
        for b in tag.bytes() {
            h = (h ^ b as u32).wrapping_mul(0x0100_0193);
        }
        let mut bucket = 1 + h % BUCKETS;
        for _ in 0..BUCKETS {
            let base = 9001 + bucket * 65536;
            if !taken.contains(&base) {
                return base;
            }
            bucket = bucket % BUCKETS + 1;
        }
        9001 + (1 + h % BUCKETS) * 65536
    }

    pub fn new() -> Self {
        Self {
            env: TypeEnv::new(),
            diagnostics: Vec::new(),
            current_function: None,
            in_tail_position: false,
            literal_trials: std::collections::HashMap::new(),
            literal_trial_depth: 0,
            in_has_pattern: false,
            dynamic_literal: false,
            intrinsic_slots: std::collections::HashMap::new(),
            declared_anyval_slots: std::collections::HashSet::new(),
            forward_declared: std::collections::HashSet::new(),
            trailing_stmts: Vec::new(),
            capture_stack: Vec::new(),
            function_scope_depths: Vec::new(),
            fn_starts: Vec::new(),
            frame_assigned: Vec::new(),
            assign_positions: std::collections::HashMap::new(),
            closure_assigned: Default::default(),
            escaped_assigned: std::collections::HashSet::new(),
            closure_log: Vec::new(),
            span_type_map: Vec::new(),
            record_expr_types: false,
            expr_type_records: Vec::new(),
            expr_types: Vec::new(),
            expr_types_raw: Vec::new(),
            import_types: std::collections::HashMap::new(),
            import_overloads: std::collections::HashMap::new(),
            import_value_exports: std::collections::HashSet::new(),
            import_aliases: std::collections::HashMap::new(),
            import_shared_state: std::collections::HashSet::new(),
            shared_state_exports: std::collections::BTreeSet::new(),
            thread_bound_imports: std::collections::BTreeSet::new(),
            thread_reads: Vec::new(),
            agg_reach: std::collections::BTreeMap::new(),
            stdlib_export_index: std::collections::HashMap::new(),
            import_type_decls: std::collections::HashMap::new(),
            fully_resolved_import_paths: std::collections::HashSet::new(),
            solved_type_vars: std::collections::HashMap::new(),
            solved_type_var_log: Vec::new(),
            protected_type_vars: std::collections::HashSet::new(),
            mutable_global_slots: std::collections::HashMap::new(),
            callback_declared_concrete: None,
            callback_known_params: None,
            consumed_streams: std::collections::HashSet::new(),
            lenient_json: false,
            allow_intrinsics: false,
            generic_fn_params: std::collections::HashMap::new(),
            // Start above the intrinsic generic slot (9000) so quantified generics never
            // collide with `lin_map`/`lin_iter` et al.
            next_generic_tv: 9001,
            numeric_tvs: std::collections::HashSet::new(),
            rec_keep: std::collections::HashSet::new(),
            callee_starts: std::collections::HashSet::new(),
            split_sources: Vec::new(),
            array_alloc_elem_hint: None,
            import_origins: std::collections::HashMap::new(),
            source_dir: None,
            std_async_slots: std::collections::HashMap::new(),
            object_map_reader_slots: std::collections::HashSet::new(),
            sort_key_slots: std::collections::HashMap::new(),
            std_push_slots: std::collections::HashSet::new(),
            replacements: Vec::new(),
            own_sum_aliases: Vec::new(),
            own_record_bounds: Vec::new(),
            import_sigs: std::collections::HashMap::new(),
            call_names: std::collections::HashMap::new(),
            std_imports: std::collections::HashMap::new(),
            probing_swap: false,
            local_mix: Vec::new(),
            alias_written: false,
            bound_returns: std::collections::HashMap::new(),
            statement_call: false,
            spread_as_tested: false,
            discarded_results: Vec::new(),
            suffixed_literals: Default::default(),
            read_early: std::collections::HashSet::new(),
            module_tag: String::new(),
            generic_tv_base: 0,
            import_module_tags: std::collections::HashMap::new(),
            own_decls: Vec::new(),
            narrow_copied: Vec::new(),
            stream_only_calls: Vec::new(),
            bound_arguments: Vec::new(),
            ret_frames: Vec::new(),
            discard_tail: false,
            legacy_block_tail: false,
            survivor_kills: std::collections::HashSet::new(),
            survivor_events: Vec::new(),
            index_events: Vec::new(),
            last_branch_events: Vec::new(),
            dropped_reads: Vec::new(),
            tested_places: Vec::new(),
            reads_after_test: Vec::new(),
            anyval_ended: std::collections::HashMap::new(),
            same_record_views: Vec::new(),
            write_free_slots: Default::default(),
            function_writes: Default::default(),
            condition_operands: 0,
            std_import_slots: std::collections::HashMap::new(),
            mocked_exports: std::collections::HashSet::new(),
            param_def_span_types: Vec::new(),
            inferred_params: std::collections::HashMap::new(),
            inferred_by_span: std::collections::HashMap::new(),
            inferred_slots: std::collections::HashMap::new(),
            inferred_first_use: std::collections::HashMap::new(),
            param_seeds: std::collections::HashMap::new(),
            rechecking: false,
            poisoned_slots: std::collections::HashSet::new(),
            poisoned_uses: Vec::new(),
            failed_types: std::collections::HashSet::new(),
            cyclic_generics: std::collections::HashSet::new(),
            inferred_of_function: std::collections::HashMap::new(),
            declared_inferred_params: std::collections::HashSet::new(),
            handle_calls: Vec::new(),
            binding_def_span_types: Vec::new(),
            next_lambda_id: 1,
            index_narrowings: Vec::new(),
            guard_facts: Vec::new(),
            condition_lost: Default::default(),
            plain_sum_field_reads: false,
            coalesced_read: false,
            raw_type_decls: std::collections::HashMap::new(),
            failed_result_types: Default::default(),
            failed_checks: Default::default(),
            push_lists: false,
            expected_call_result: None,
            failed_written_fields: Vec::new(),
            written_field_depth: 0,
            failed_narrowed_retry: None,
            seed_hint_only: false,
            check_callback_body: false,
            guessed_expectation: false,
            widened_literal_callbacks: Default::default(),
            call_shapes: Default::default(),
            shape_vars: Default::default(),
            callback_shapes: Default::default(),
            shaped_args: Default::default(),
            list_vals: Default::default(),
            fold_explanations: Default::default(),
            function_typed_context: false,
            reported_shadow_spans: std::collections::HashSet::new(),
            current_fn_self_slots: Vec::new(),
        }
    }

    /// Emit a hard-error diagnostic when `name` at `span` shadows a binding in an ENCLOSING scope.
    ///
    /// Rules:
    /// - Same-scope redefinition (overloads, forward-declared functions, destructuring temps) is NOT
    ///   flagged — only inner-shadows-outer.
    /// - Synthetic compiler-internal names are skipped: `_`, `__destr_*`, `__param_*`, `$*`,
    ///   `lin_*`, and the empty string.
    /// - Duplicate reporting at the same span (from speculative re-checks) is suppressed.
    pub(crate) fn check_shadowing(&mut self, name: &str, span: Span) {
        // Skip synthetic / wildcard names.
        if name.is_empty()
            || name == "_"
            || name.starts_with("__destr_")
            || name.starts_with("__param_")
            || name.starts_with('$')
            || name.starts_with("lin_")
        {
            return;
        }

        // Dedup: don't re-report the same physical binding site.
        let key = (span.file_id, span.start, span.end);
        if self.reported_shadow_spans.contains(&key) {
            return;
        }

        let current_depth = self.env.scope_depth(); // number of scopes = len
        let current_innermost = current_depth.saturating_sub(1); // 0-based index of innermost

        if let Some((def_depth, info)) = self.env.lookup_with_depth(name) {
            // Only flag if it lives in a STRICTLY outer scope (not the current innermost scope).
            if def_depth < current_innermost {
                // If it's a forward-declared (pending) binding, don't flag — the val is completing
                // its own pre-scan slot in the same block.
                if !self.forward_declared.contains(&info.slot) {
                    self.reported_shadow_spans.insert(key);
                    let mut diag = Diagnostic::error(
                        span,
                        format!("`{}` shadows a binding from an enclosing scope", name),
                    )
                    .with_help(format!(
                        "rename this binding; Lin does not allow an inner scope to reuse the outer name `{}`",
                        name
                    ));
                    if let Some(prev_span) = info.def_span {
                        diag = diag.with_note(prev_span, format!("`{}` is already bound here", name));
                    }
                    self.diagnostics.push(diag);
                }
            }
        }
    }

    /// An error whose span covers a read of an index place that had lost its narrowing gets a note
    /// naming the write or function literal that dropped it, and the way to keep the value.
    fn explain_dropped_reads(&mut self) {
        if self.dropped_reads.is_empty() {
            return;
        }
        for d in self.diagnostics.iter_mut() {
            if d.severity != lin_common::Severity::Error {
                continue;
            }
            let cause = self.dropped_reads.iter().find(|(read, _)| {
                read.file_id == d.span.file_id && d.span.start <= read.start && read.end <= d.span.end
            });
            let Some((_, cause)) = cause else { continue };
            d.notes.push((cause.span, Self::drop_reason(cause.kind).to_string()));
            let advice = "read the value once and check that: `val o = a[\"o\"]`, then `if o != null then ...`";
            d.help = Some(match d.help.take() {
                Some(h) => format!("{h}; {advice}"),
                None => advice.to_string(),
            });
        }
    }

    /// A type mismatch at a read of an index place that an earlier test looked at gets the way to make
    /// the test count: the test narrowed what it read, not what a later read finds.
    fn explain_reads_after_test(&mut self) {
        for d in self.diagnostics.iter_mut() {
            let within = |read: &Span| read.file_id == d.span.file_id && d.span.start <= read.start && read.end <= d.span.end;
            if d.severity == lin_common::Severity::Error
                && d.message.starts_with("Expected type")
                && d.message.contains(" | ")
                && d.notes.is_empty()
                && self.reads_after_test.iter().any(within)
            {
                let advice = "testing a field, element or map read does not narrow a later read of it: \
                              read it into a `val` before testing it, or use `match`";
                d.help = Some(match d.help.take() {
                    Some(h) => format!("{h}; {advice}"),
                    None => advice.to_string(),
                });
            }
        }
    }

    /// Mint a fresh syntactic-lambda identity (Path-11 lambda sets). Ids start at 1; 0 is reserved
    /// for "unassigned" (cache-default / synthesized functions), which `ty()` maps to `Top`.
    pub(crate) fn next_lambda_id(&mut self) -> u32 {
        let id = self.next_lambda_id;
        self.next_lambda_id += 1;
        id
    }

    /// Whether the function bound to `slot` is one of the library's, which runs user code only
    /// through what it is handed.
    pub(crate) fn is_library(&self, slot: usize) -> bool {
        self.intrinsic_slots.contains_key(&slot)
            || self.std_import_slots.get(&slot).is_some_and(|(path, name)| !self.mocked_exports.contains(&(path.clone(), name.clone())))
    }

    fn check_module_pass(&mut self, module: &Module) -> Result<TypedModule, Vec<Diagnostic>> {
        self.diagnostics.extend(module.warnings.iter().cloned());
        self.diagnostics.extend(lin_parse::return_check::check_return_placement(module));
        self.mocked_exports.extend(same_record::replaced_exports(module));
        crate::compat::reset_type_param_names();
        self.register_intrinsics();
        self.assign_positions.clear();
        helpers::collect_module_assignments(&module.statements, &mut self.assign_positions);
        self.closure_assigned = stale::assigned_in_functions(module);

        // Pre-scan: register any imported `type` decls into the type env, so that a name
        // brought in by `import { Foo } from "m"` resolves in type annotations below. Must
        // run before forward_declare_* (whose signatures may annotate with imported types).
        self.register_imported_types(module);

        // Pre-scan: forward-declare all top-level type aliases as Named placeholders
        // so that recursive types (type Tree = { ..., children: Tree[] }) can be resolved.
        self.forward_declare_types(module);

        self.import_sigs.clear();
        for stmt in &module.statements {
            let Stmt::Import { bindings, path, .. } = stmt else { continue };
            for b in bindings {
                let key = (path.clone(), b.name.clone());
                let sigs: Vec<Type> = match self.import_overloads.get(&key) {
                    Some(members) => members.iter().map(|(t, _)| t.clone()).collect(),
                    None => self.import_types.get(&key).cloned().into_iter().collect(),
                };
                self.import_sigs.insert(b.alias.clone().unwrap_or_else(|| b.name.clone()), (path.clone(), sigs));
            }
        }

        // Pre-scan: forward-declare all top-level val bindings whose RHS is a
        // function literal so mutual recursion works (mirrors ADR-024).
        self.forward_declare_functions(module);
        self.record_call_names(module);

        let imported_widened = crate::compat::widened_params();
        let mut stmts = Vec::new();
        // Hoist all type declarations to the front so that types defined anywhere in the
        // module are resolved before any function body is checked. This mirrors how
        // forward_declare_functions hoists val bindings: a type used before its textual
        // declaration should not be an error. TypeDecl statements produce no runtime code,
        // so reordering them is always safe.
        let type_decls = self.type_decls_in_order(module);
        let other_stmts = module.statements.iter().filter(|s| !matches!(s, Stmt::TypeDecl { .. }));
        // Module-level transient state to restore after each statement. A statement whose check
        // fails (e.g. a function body that `?`-returned mid-check) can leak the scopes/frames it
        // pushed before erroring; left in place, that leak poisons later statements — in particular
        // the shadowing check would see a failed sibling function's parameters as an enclosing
        // scope and report a spurious shadow. Restoring (truncate-only, never grows) is a no-op on
        // the success path and does NOT touch `self.diagnostics`, so the real error is preserved.
        let module_scope_depth = self.env.scope_depth();
        let module_fsd = self.function_scope_depths.len();
        let module_cap = self.capture_stack.len();
        let n_type_decls = type_decls.len();
        let mut aliases_registered = false;
        for (i, stmt) in type_decls.into_iter().chain(other_stmts).enumerate() {
            if i == n_type_decls {
                self.register_module_sum_aliases(module);
                aliases_registered = true;
                if let Some(diagnostics) = self.stop_at_oversized_type(module) {
                    return Err(diagnostics);
                }
                self.expand_record_bounds();
            }
            if self.env.budget.oversized.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let uses = self.poisoned_uses.len();
            let failed = self.check_stmt_into(stmt, &mut stmts).map_err(|diag| self.diagnostics.push(diag)).is_err();
            self.env.truncate_scopes(module_scope_depth);
            if failed {
                self.bind_failed_declaration(stmt);
            } else {
                self.inherit_poison(stmt, self.poisoned_uses.len() > uses);
            }
            self.function_scope_depths.truncate(module_fsd);
            self.capture_stack.truncate(module_cap);
            self.ret_frames.clear();
            self.discard_tail = false;
        }
        if !aliases_registered {
            // Only type decls (or none): register after them.
            self.register_module_sum_aliases(module);
        }
        if let Some(diagnostics) = self.stop_at_oversized_type(module) {
            return Err(diagnostics);
        }

        // ADR-042: a function that runs on another thread must not reach shared mutable module state.
        let thread_bound = self.check_thread_global_access(&stmts);
        if !thread_bound.is_empty() {
            for s in &mut stmts {
                for_each_child_stmt_mut(s, &mut |e| mark_thread_bound(e, &thread_bound));
            }
        }

        self.check_widened_arguments();

        // #89: a `replace` of a stream-redirected combinator cannot reach a Stream-receiver call.
        let mut seen_spans = std::collections::HashSet::new();
        for (export, span) in std::mem::take(&mut self.stream_only_calls) {
            let mocked = self
                .replacements
                .iter()
                .any(|r| r.module_path == "std/iter" && r.binding_name == export);
            if mocked && seen_spans.insert((span.start, span.end)) {
                self.diagnostics.push(Diagnostic::error(
                    span,
                    format!(
                        "`{0}` is mocked in this test, but calls on a Stream use the built-in lazy version; the mock would be ignored (ADR-036).",
                        export
                    ),
                ));
            }
        }

        // Render the recorded expression types (LSP only) with the FINAL solved substitutions, so
        // a type var solved after the expression was inferred renders concretely. Done before the
        // error check: a file with errors still reports the types of what did check.
        for (span, full_span, ty) in std::mem::take(&mut self.expr_type_records) {
            let zonked = crate::zonk::zonk_type(&ty, &self.solved_type_vars);
            self.expr_types.push((span, full_span, zonked.to_string()));
            self.expr_types_raw.push((span, full_span, zonked));
        }

        self.report_uninferred_handle_calls();

        self.explain_dropped_reads();
        self.explain_reads_after_test();
        self.drop_follow_on_errors();
        self.add_type_name_help();

        // No internal type-variable id (`?T900014889`) reaches the user: name type parameters,
        // render unsolved inference variables as `_`.
        for d in self.diagnostics.iter_mut() {
            crate::compat::render_diagnostic_type_vars(d);
        }
        self.add_source_help(module);

        if self.diagnostics.iter().any(|d| d.severity == lin_common::Severity::Error) {
            Err(self.diagnostics.clone())
        } else {
            // Collect exported `type` decls as module metadata so dependents can use them in
            // type position. Resolve each from the env (forward-declared + body-resolved by now);
            // self-referential/recursive types keep their `Named(name)` cycle points.
            let mut exported_types = std::collections::HashMap::new();
            for stmt in &module.statements {
                if let lin_parse::ast::Stmt::TypeDecl { name, params, body, exported: true, .. } = stmt {
                    // Re-expand the body against the now-complete env so that forward references to
                    // siblings declared LATER in the file are resolved (the first pass left them as
                    // `Named(sibling)` via the cycle guard when the sibling was still a placeholder).
                    //
                    // For non-generic types we expand the ALREADY-RESOLVED env body (not the original
                    // TypeExpr) and pre-seed this type's own name into `visiting`. This ensures that
                    // self-recursive `Named(self)` references in the body — including ones that appear
                    // inside the bodies of OTHER types referenced by this one — are treated as cycle
                    // terminators and left as `Named(self)` opaque references rather than being
                    // expanded one extra level. Without this, `type Ast = Num | BinOp` (where BinOp
                    // contains `"left": Ast`) exports a body where BinOp's "left" field is the full
                    // expanded `Num | BinOp{...Ast...}` union instead of the opaque `Named("Ast")`.
                    // That extra expansion makes the exported type one structural level deeper than the
                    // same-file body, which causes exponential blowup in `is_compatible_env` when a
                    // consumer uses the imported type recursively (the fast-path `value == target` no
                    // longer fires because the two sides differ by one expansion level).
                    let resolved = if params.is_empty() {
                        // Non-generic: expand the already-resolved env body with self pre-seeded.
                        self.env.lookup_type(name).and_then(|decl| {
                            let mut visiting = std::collections::HashSet::new();
                            visiting.insert(name.clone());
                            visiting.insert(self.env.canonical_type_key(name));
                            crate::resolve::expand_declaration(&decl.body.clone(), &self.env, &mut visiting).ok()
                        })
                    } else {
                        // Generic: fall back to the TypeExpr re-resolution path (generic params must
                        // be bound into a scratch env, which `resolve_type_decl_body` handles).
                        self.resolve_type_decl_body(name, params, body).ok()
                    };
                    if let Some(resolved) = resolved {
                        exported_types.insert(name.clone(), (params.clone(), resolved));
                    }
                }
            }
            let mut typed_module = TypedModule {
                thread_visible: Vec::new(),
                statements: stmts,
                span: module.span,
                intrinsics: self.intrinsic_slots.clone(),
                exported_types,
                replacements: self.replacements.clone(),
                literal_call_types: std::collections::HashMap::new(),
                spec_origins: std::collections::HashMap::new(),
                sum_aliases: std::mem::take(&mut self.own_sum_aliases),
                module_tag: self.module_tag.clone(),
                shared_state_exports: std::mem::take(&mut self.shared_state_exports),
                thread_bound_imports: std::mem::take(&mut self.thread_bound_imports),
                thread_reads: std::mem::take(&mut self.thread_reads),
                agg_reach: std::mem::take(&mut self.agg_reach),
                generic_tv_base: self.generic_tv_base,
                decls: self.collect_own_decls(module),
                lenient_json: self.lenient_json,
                record_bounds: std::mem::take(&mut self.own_record_bounds),
                any_widened: crate::compat::widened_params().difference(&imported_widened).copied().collect(),
            };
            // Zonking pass: replace solved TypeVar nodes with their concrete types.
            let mut subs = self.solved_type_vars.clone();
            // A declared function's parameter that no use solved is dynamic, so an importer never sees an
            // unsolved type. A callback's is left to the monomorphizer.
            for id in &self.declared_inferred_params {
                subs.entry(*id).or_insert(Type::TypeVar(u32::MAX));
            }
            crate::zonk::zonk_module(&mut typed_module, &subs);
            let stale = unannotated::stale_operators(&typed_module.statements, &self.inferred_slots, &self.inferred_params, &self.inferred_by_span);
            if !stale.is_empty() {
                return Err(stale);
            }
            if !self.lenient_json {
                self.diagnostics.extend(json_float::warnings(&typed_module.statements));
                self.diagnostics.extend(self.stored_copy_warnings(&typed_module.statements));
            }
            // Append a definition-site entry to `span_type_map` for every function/lambda
            // parameter, using the FINAL zonked type (so a parameter whose type was inferred from
            // its call context resolves to the concrete type, not an unsolved `?T`). The use-span
            // IS the def-span (the param's name span), making the parameter's inferred type
            // recoverable directly at its name span for LSP inlay hints — including UNUSED
            // unannotated params, which `infer_ident` never records (only USES populate the map).
            // Purely additive metadata: it never affects `typed_module`, inferred types, or
            // diagnostics. See `param_def_span_types`.
            for (name_span, ty) in std::mem::take(&mut self.param_def_span_types) {
                let resolved = crate::zonk::zonk_type(&ty, &subs);
                self.span_type_map.push((name_span, resolved.to_string(), Some(name_span)));
            }
            // Append definition-site entries for simple val/var bindings so the LSP can colour
            // the binding name correctly (e.g. `function` when the RHS is a lambda).
            for (name_span, ty) in std::mem::take(&mut self.binding_def_span_types) {
                let resolved = crate::zonk::zonk_type(&ty, &subs);
                self.span_type_map.push((name_span, resolved.to_string(), Some(name_span)));
            }
            Ok(typed_module)
        }
    }

    /// Record a call whose result is a parameterised opaque handle with a type-variable argument
    /// (see `handle_calls`), together with the type variables of the callee's own declared result
    /// type. Only in user code: the trusted stdlib wraps `worker` generically.
    pub(crate) fn note_handle_call(&mut self, call: &TypedExpr) {
        let TypedExpr::Call { func, args, result_type, span, .. } = call else { return };
        if self.lenient_json || !matches!(result_type, Type::Opaque(_, args) if args.iter().any(Type::contains_type_var)) {
            return;
        }
        let Type::Function { params, ret, .. } = func.ty() else { return };
        let mut callee_tvs = Vec::new();
        collect_type_var_ids(&ret, &mut callee_tvs);
        callee_tvs.retain(|id| *id != u32::MAX);
        if !callee_tvs.is_empty() {
            self.handle_calls.push(HandleCall {
                span: *span,
                result: result_type.clone(),
                callee_tvs,
                params,
                args: args.iter().map(|a| a.ty()).collect(),
            });
        }
    }

    /// Report each `handle_calls` entry whose handle, once the module is checked, still carries
    /// one of the CALLEE's own quantified type parameters: nothing at the call bound it (an
    /// unannotated handler such as `worker(n => n + 1, ...)` leaves `Reply` unbound), and a
    /// quantified parameter is never solved later, so no `request`/`message`/`close` on the handle
    /// could be specialised. Saying so here points at the `worker(...)` call instead of a later
    /// use. (A fresh inference variable left in the handle is fine: each use's own arguments pin it.)
    fn report_uninferred_handle_calls(&mut self) {
        let mut seen = std::collections::HashSet::new();
        for HandleCall { span, result, callee_tvs, params, args: arg_tys } in std::mem::take(&mut self.handle_calls) {
            if !seen.insert((span.start, span.end)) {
                continue;
            }
            let zonked = crate::zonk::zonk_type(&result, &self.solved_type_vars);
            let Type::Opaque(id, args) = &zonked else { continue };
            let mut left = Vec::new();
            args.iter().for_each(|a| collect_type_var_ids(a, &mut left));
            left.retain(|tv| callee_tvs.contains(tv));
            if left.is_empty() {
                continue;
            }
            // The monomorphizer re-binds the callee's parameters from the final argument types
            // (a handler whose reply type the checker left open may still have a concrete typed
            // body). Only a parameter that binds to nothing concrete even then is uninferable.
            let mut subs = std::collections::HashMap::new();
            for (p, a) in params.iter().zip(arg_tys.iter()) {
                collect_type_subs(p, &crate::zonk::zonk_type(a, &self.solved_type_vars), &mut subs);
            }
            let pinned = |tv: &u32| {
                subs.get(tv).is_some_and(|t| {
                    let mut ids = Vec::new();
                    collect_type_var_ids(t, &mut ids);
                    !ids.iter().any(|i| callee_tvs.contains(i))
                        && !matches!(t, Type::TypeVar(i) if *i != u32::MAX)
                })
            };
            if left.iter().all(pinned) {
                continue;
            }
            let name = Type::decl_display_name(id);
            let hint = if name == "Worker" {
                "annotate the handler's parameter (`worker((n: Int32): Int32 => n + 1, ...)`) or the binding (`val w: Worker<Int32, Int32> = worker(n => n + 1, ...)`)".to_string()
            } else {
                format!("annotate the callback's parameters, or the binding with its full `{name}<...>` type")
            };
            self.diagnostics.push(
                Diagnostic::error(span, format!("cannot infer the type arguments of this `{name}` handle from its arguments"))
                    .with_help(hint),
            );
        }
    }

    /// Declarations made by other modules (`TypedModule.decls`), made reachable by id.
    pub fn seed_foreign_decls<'a>(&mut self, decls: impl IntoIterator<Item = &'a (String, Vec<String>, Type)>) {
        for (id, params, body) in decls {
            self.env.define_foreign_decl(id, params, body);
        }
    }

    /// `(id, params, resolved body)` of every `type` declaration of `module`, read from the final
    /// env, so a cache hit can re-register them (`TypedModule.decls`). Empty for a tag-less checker.
    fn collect_own_decls(&self, module: &Module) -> Vec<(String, Vec<String>, Type)> {
        if self.module_tag.is_empty() {
            return Vec::new();
        }
        module
            .statements
            .iter()
            .filter_map(|s| match s {
                Stmt::TypeDecl { name, .. } => {
                    let id = Type::decl_id(name, &self.module_tag);
                    self.env.lookup_type(name).map(|d| (id, d.params.clone(), d.body.clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// Register every non-generic top-level sum alias of `module` in the sum-alias registry
    /// (`Type::register_sum_alias`) once all type decls are resolved, so the sum gate sees them
    /// before any value is checked or lowered — not only once an annotation names the alias.
    /// The expansion mirrors the resolver's (`visiting` pre-seeded with the alias' own name).
    fn register_module_sum_aliases(&mut self, module: &Module) {
        // PERFORMANCE.md § Nullable record fields in sums: sealed RECORD aliases first — a sum whose variant record refers to its own
        // alias (`B | Null`) is only eligible once `B` is known to be a record.
        // Registry entries are keyed by the declaration's module-qualified id (stage 3).
        self.register_boxed_records(module);
        for stmt in &module.statements {
            if let Stmt::TypeDecl { name, params, .. } = stmt {
                if !params.is_empty() {
                    continue;
                }
                let id = Type::decl_id(name, &self.module_tag);
                if let Some(decl) = self.env.lookup_type(name) {
                    let mut visiting = std::collections::HashSet::new();
                    visiting.insert(name.clone());
                    visiting.insert(id.clone());
                    if let Ok(expanded) = crate::resolve::expand_declaration(&decl.body.clone(), &self.env, &mut visiting) {
                        if Type::register_record_alias(&id, &expanded)
                            && !self.own_sum_aliases.iter().any(|(n, _)| *n == id)
                        {
                            self.own_sum_aliases.push((id.clone(), expanded));
                        }
                    }
                }
            }
        }
        for stmt in &module.statements {
            if let Stmt::TypeDecl { name, params, .. } = stmt {
                if !params.is_empty() {
                    continue;
                }
                let id = Type::decl_id(name, &self.module_tag);
                if let Some(decl) = self.env.lookup_type(name) {
                    let mut visiting = std::collections::HashSet::new();
                    visiting.insert(name.clone());
                    visiting.insert(id.clone());
                    if let Ok(expanded) = crate::resolve::expand_declaration(&decl.body.clone(), &self.env, &mut visiting) {
                        if Type::mentions_named(&expanded, &id) {
                            Type::register_alias_body(&id, &expanded);
                            let key = format!("{}{}", crate::types::ALIAS_BODY_PREFIX, id);
                            if !self.own_sum_aliases.iter().any(|(n, _)| *n == key) {
                                self.own_sum_aliases.push((key, expanded.clone()));
                            }
                        }
                        if Type::register_sum_alias(&id, &expanded) {
                            if !self.own_sum_aliases.iter().any(|(n, _)| *n == id) {
                                self.own_sum_aliases.push((id.clone(), expanded));
                            }
                        } else if Type::register_union_alias(&id, &expanded) {
                            // #224: a union that is NOT an eligible sum still makes `Named(id) | Null` a
                            // union slot (not a sealed-record pointer); persist it for cached loads.
                            let key = format!("{}{}", crate::types::UNION_ALIAS_PREFIX, id);
                            if !self.own_sum_aliases.iter().any(|(n, _)| *n == key) {
                                self.own_sum_aliases.push((key, expanded));
                            }
                        }
                    }
                }
            }
        }
    }

    /// Finds the record types that cannot be sealed, before any record layout is registered: a
    /// `Named(n) | Null` field is otherwise taken to be a record pointer, whatever `n` turns out to
    /// hold and whichever of the two is declared first. Repeats until no type changes, since one
    /// such record makes every record that points to it unsealable.
    fn register_boxed_records(&mut self, module: &Module) {
        let records: Vec<(String, Type)> = module
            .statements
            .iter()
            .filter_map(|stmt| {
                let Stmt::TypeDecl { name, params, .. } = stmt else { return None };
                if !params.is_empty() {
                    return None;
                }
                let id = Type::decl_id(name, &self.module_tag);
                let decl = self.env.lookup_type(name)?;
                let mut visiting = std::collections::HashSet::new();
                visiting.insert(name.clone());
                visiting.insert(id.clone());
                let expanded = crate::resolve::expand_declaration(&decl.body.clone(), &self.env, &mut visiting).ok()?;
                matches!(expanded, Type::Object { .. }).then_some((id, expanded))
            })
            .collect();
        for stmt in &module.statements {
            let Stmt::TypeDecl { name, params, .. } = stmt else { continue };
            if !params.is_empty() {
                continue;
            }
            let id = Type::decl_id(name, &self.module_tag);
            let Some(decl) = self.env.lookup_type(name) else { continue };
            let mut visiting = std::collections::HashSet::new();
            visiting.insert(name.clone());
            visiting.insert(id.clone());
            let Ok(expanded) = crate::resolve::expand_declaration(&decl.body.clone(), &self.env, &mut visiting) else { continue };
            if Type::register_member_union(&id, &expanded) {
                let key = format!("{}{}", crate::types::MEMBER_UNION_PREFIX, id);
                self.own_sum_aliases.push((key, expanded));
            }
        }
        for (id, expanded) in &records {
            if Type::register_record_name(id) {
                let key = format!("{}{}", crate::types::RECORD_NAME_PREFIX, id);
                self.own_sum_aliases.push((key, expanded.clone()));
            }
        }
        for (id, expanded) in Type::register_boxed_records_by_map_rules(&records) {
            let key = format!("{}{}", crate::types::MAP_BOXED_RECORD_PREFIX, id);
            self.own_sum_aliases.push((key, expanded));
        }
        let mut changed = true;
        while changed {
            changed = false;
            for (id, expanded) in &records {
                if Type::sealed_fields(expanded).is_none() && Type::register_boxed_record(id) {
                    let key = format!("{}{}", crate::types::BOXED_RECORD_PREFIX, id);
                    self.own_sum_aliases.push((key, expanded.clone()));
                    changed = true;
                }
            }
        }
    }

    /// Once a type has passed the size limit nothing about the module can be trusted: the diagnostics to stop
    /// with. An expansion whose error was not reported gets one at the first declaration.
    fn stop_at_oversized_type(&mut self, module: &Module) -> Option<Vec<Diagnostic>> {
        if !self.env.budget.oversized.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        if !self.diagnostics.iter().any(|d| d.message == crate::resolve::TYPE_TOO_LARGE) {
            let span = module.statements.iter().find_map(|s| match s {
                Stmt::TypeDecl { span, .. } => Some(*span),
                _ => None,
            });
            self.diagnostics.push(Diagnostic::error(span.unwrap_or(module.span), crate::resolve::TYPE_TOO_LARGE.to_string()));
        }
        for diagnostic in self.diagnostics.iter_mut().filter(|d| d.message == crate::resolve::TYPE_TOO_LARGE) {
            diagnostic.help = Some(crate::resolve::TYPE_TOO_LARGE_HELP.to_string());
        }
        Some(std::mem::take(&mut self.diagnostics))
    }

    /// Resolve this module's EXPORTED `type` aliases against the current import-type seeding, WITHOUT
    /// type-checking any value/function bodies. Used by the cyclic-SCC fixpoint in `lin-compile`
    /// (ADR-033) to harvest a member's type aliases even when its bodies don't yet type-check — e.g.
    /// a param annotated with a peer alias that is still a placeholder TypeVar produces a spurious
    /// body error in the first sweep, which `check_module` would surface as `Err`, dropping the
    /// (perfectly resolvable) alias map. Mirrors `check_module`'s type-namespace prescans
    /// (`register_imported_types` + `forward_declare_types`) and its export re-resolution, so a
    /// self-contained alias (`type ST = { String: UInt32 }`) resolves fully and an alias that
    /// references a peer's alias resolves once that peer's decl has been seeded (driving the fixpoint).
    pub fn collect_exported_type_decls(
        &mut self,
        module: &Module,
    ) -> std::collections::HashMap<String, (Vec<String>, Type)> {
        self.register_intrinsics();
        self.register_imported_types(module);
        self.forward_declare_types(module);
        // Resolve every top-level type decl into the env (in hoisted order, like `check_module`), so
        // sibling references within the module resolve. Resolution errors are swallowed — this is a
        // best-effort harvest; a genuinely-undefined alias simply won't appear in the result.
        for stmt in self.type_decls_in_order(module) {
            if let Stmt::TypeDecl { name, params, body, .. } = stmt {
                if let Ok(resolved) = self.resolve_type_decl_body(name, params, body) {
                    let id = Type::decl_id(name, &self.module_tag);
                    self.env.define_type_with_id(name.clone(), id, params.clone(), resolved);
                }
            }
        }
        // Re-expand exported aliases against the now-complete env (expands forward references to
        // later-declared siblings inline, matching `check_module`'s export-collection pass).
        // Use the same self-pre-seeded expand_named_body strategy as check_module to avoid
        // exporting one-level-deeper bodies for recursive types.
        let mut exported_types = std::collections::HashMap::new();
        for stmt in &module.statements {
            if let Stmt::TypeDecl { name, params, body, exported: true, .. } = stmt {
                let resolved = if params.is_empty() {
                    self.env.lookup_type(name).and_then(|decl| {
                        let mut visiting = std::collections::HashSet::new();
                        visiting.insert(name.clone());
                            visiting.insert(self.env.canonical_type_key(name));
                        crate::resolve::expand_declaration(&decl.body.clone(), &self.env, &mut visiting).ok()
                    })
                } else {
                    self.resolve_type_decl_body(name, params, body).ok()
                };
                if let Some(resolved) = resolved {
                    exported_types.insert(name.clone(), (params.clone(), resolved));
                }
            }
        }
        exported_types
    }

    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Snapshot the transient nesting state that a nested `infer_function` may grow. Paired with
    /// `restore_checker_state` to roll back a DISCARDED speculative type-check (a callback checked
    /// against an incomplete hint that fails and is re-inferred hint-free). A failed `infer_function`
    /// can `?`-out between its pushes and matching pops, leaking an unbalanced frame; restoring the
    /// lengths prevents an unrelated enclosing function from later popping it and inheriting a
    /// phantom capture set (which would give a top-level function a spurious closure env and break
    /// its call ABI). Restore only ever TRUNCATES (never grows) — a clean attempt leaves the lengths
    /// unchanged, so this is a no-op on the success path.
    pub(crate) fn checker_state_snapshot(&self) -> CheckerSnapshot {
        CheckerSnapshot {
            function_scope_depths: self.function_scope_depths.len(),
            // The capture KEYS of every open frame: a discarded attempt can record captures into
            // enclosing frames (an inner function reading an outer local), which must not outlive it.
            capture_frames: self.capture_stack.iter().map(|f| f.keys().copied().collect()).collect(),
            scope_depth: self.env.scope_depth(),
            current_function: self.current_function.clone(),
            in_tail_position: self.in_tail_position,
            // Drop param def-site entries pushed by the discarded attempt, so a failed hint can't
            // leave a wrongly-typed parameter entry — only the kept attempt's params are recorded.
            param_def_span_types: self.param_def_span_types.len(),
            handle_calls: self.handle_calls.len(),
            // Drop shadow-error diagnostics pushed by a discarded check. `reported_shadow_spans` is
            // intentionally NOT rolled back: keeping a site marked reported prevents a double report.
            diagnostics: self.diagnostics.len(),
            // Drop expression-type / span-type records from the discarded attempt (LSP metadata).
            expr_type_records: self.expr_type_records.len(),
            span_type_map: self.span_type_map.len(),
            // Type-variable bindings made by a discarded generic attempt (insert-only log).
            solved_log: self.solved_type_var_log.len(),
            // A discarded attempt may have CONSUMED a Stream; the retry re-infers the same argument,
            // so the consumption must be rolled back or a single use is counted twice.
            consumed_streams: self.consumed_streams.clone(),
            // An attempt containing a call CLEARS the caller's index-place narrowings
            // (`clear_index_narrowings_after_call`); restore them so the retry sees `m[k]` narrowed.
            index_narrowings: self.index_narrowings.clone(),
            function_typed_context: self.function_typed_context,
            ret_frames: self.ret_frames.clone(),
            discard_tail: self.discard_tail,
        }
    }

    pub(crate) fn restore_checker_state(&mut self, snap: CheckerSnapshot) {
        self.function_scope_depths.truncate(snap.function_scope_depths);
        self.fn_starts.truncate(snap.function_scope_depths);
        self.frame_assigned.truncate(snap.function_scope_depths);
        self.capture_stack.truncate(snap.capture_frames.len());
        for (frame, keep) in self.capture_stack.iter_mut().zip(&snap.capture_frames) {
            frame.retain(|k, _| keep.contains(k));
        }
        self.env.truncate_scopes(snap.scope_depth);
        self.current_function = snap.current_function;
        self.in_tail_position = snap.in_tail_position;
        self.param_def_span_types.truncate(snap.param_def_span_types);
        self.handle_calls.truncate(snap.handle_calls);
        self.diagnostics.truncate(snap.diagnostics);
        self.expr_type_records.truncate(snap.expr_type_records);
        self.span_type_map.truncate(snap.span_type_map);
        while self.solved_type_var_log.len() > snap.solved_log {
            if let Some(id) = self.solved_type_var_log.pop() {
                self.solved_type_vars.remove(&id);
            }
        }
        self.consumed_streams = snap.consumed_streams;
        self.index_narrowings = snap.index_narrowings;
        self.function_typed_context = snap.function_typed_context;
        self.ret_frames = snap.ret_frames;
        self.discard_tail = snap.discard_tail;
    }

    /// Bind type variable `id` (first binding wins) and log it so a discarded speculative attempt
    /// can undo it.
    pub(crate) fn record_solved(&mut self, id: u32, ty: Type) {
        // An empty array says nothing about what a parameter holds; a later use does.
        if self.inferred_params.contains_key(&id) && unannotated::says_nothing(&ty) {
            return;
        }
        if let std::collections::hash_map::Entry::Vacant(e) = self.solved_type_vars.entry(id) {
            e.insert(ty);
            self.solved_type_var_log.push(id);
        }
    }

    pub(crate) fn is_numeric_tv(&self, id: u32) -> bool {
        self.numeric_tvs.contains(&id) || crate::widen::is_derived_tv(id)
    }

    pub(crate) fn types_compatible(&self, value: &Type, target: &Type) -> bool {
        is_compatible_env(value, target, Some(&self.env), self.lenient_json, &mut 0)
    }

    /// `types_compatible` for the value of EXPRESSION `expr`: a record literal without a spread is
    /// exact, so a field it omits may fill an optional target field (ADR-021). A spread copies an
    /// arbitrary, possibly widened, value's fields, so a spreading literal is not exact.
    pub(crate) fn expr_types_compatible(&self, expr: &Expr, value: &Type, target: &Type) -> bool {
        if self.function_value_crosses_anyval(expr, value, target) {
            return false;
        }
        if Self::is_exact_record_literal(expr) {
            crate::compat::is_compatible_record_literal(value, target, Some(&self.env), self.lenient_json)
        } else {
            self.types_compatible(value, target)
        }
    }

    /// A NAMED function value (not a lambda, whose signature is still being inferred from its context) used where
    /// a function type with an `AnyVal` crossing in its signature is expected (#552). Trusted stdlib code
    /// declares its own dynamic signatures and is exempt.
    pub(crate) fn function_value_crosses_anyval(&self, expr: &Expr, value: &Type, target: &Type) -> bool {
        if self.lenient_json {
            return false;
        }
        if crate::compat::function_signature_anyval_crossing(value, target, Some(&self.env)) {
            return true;
        }
        Self::is_literal_container(expr)
            && crate::compat::nested_function_anyval_crossing(value, target, Some(&self.env), 0)
    }

    /// An array / record literal, or an `if` / `match` / block that yields one: function values inside it are
    /// built here and so are checked against the slot they land in.
    fn is_literal_container(expr: &Expr) -> bool {
        matches!(
            expr,
            Expr::Array(..) | Expr::Object(..) | Expr::If { .. } | Expr::Match { .. } | Expr::Block(..)
        )
    }

    /// A record literal with no `...spread` field: every field it has is written out.
    pub(crate) fn is_exact_record_literal(expr: &Expr) -> bool {
        matches!(expr, Expr::Object(fs, _, _) if !fs.iter().any(|f| matches!(f, lin_parse::ast::ObjectField::Spread(_))))
    }

    /// Argument compatibility for a (non-dot) function call. Identical to `types_compatible`
    /// except it additionally accepts an `Iterator<T>` argument where an `Array<U>` parameter
    /// is expected (elements compatible). The standard iterator functions (`map`/`filter`/
    /// `reduce`/…) are specified to accept "an array or an `Iterator<T>`" (spec §17.6), and the
    /// dot form `it.map(f)` already does — its arg-binding path never runs the strict array
    /// check. This makes the equivalent free-call form `map(it, f)` accept the same arguments,
    /// so `f(x, y)` and `x.f(y)` agree (the lowering handles either iterable identically). The
    /// leniency is confined to call arguments — plain assignment (`val a: T[] = someIterator`)
    /// still rejects, since an iterator is not indexable.
    /// `arg_compatible` for an argument EXPRESSION: a fresh, non-empty array / map literal is
    /// never aliased, so the invariance of mutable containers (ADR-020) does not apply to its
    /// top-level element type (`[1, 2].map((x: Int64) => ...)` binds `T = Int64`).
    pub(crate) fn fresh_arg_compatible(&self, expr: &Expr, value: &Type, target: &Type) -> bool {
        self.fresh_arg_compatible_in(expr, value, target, true)
    }

    /// `fresh_arg_compatible`, with the function-value `AnyVal` check optional: a trusted stdlib callee
    /// declares dynamic function signatures itself (`serve`'s handler) and takes any function.
    pub(crate) fn fresh_arg_compatible_in(&self, expr: &Expr, value: &Type, target: &Type, check_function_values: bool) -> bool {
        if check_function_values && self.function_value_crosses_anyval(expr, value, target) {
            return false;
        }
        match (expr, value, target) {
            (Expr::Array(els, _, _), Type::Array(a), Type::Array(b)) if !els.is_empty() => {
                self.types_compatible(a, b)
            }
            (Expr::Object(fs, _, _), Type::Map { key: k1, value: v1, .. }, Type::Map { key: k2, value: v2, .. })
                if !fs.is_empty() && k1 == k2 =>
            {
                self.types_compatible(v1, v2)
            }
            // A record literal (empty or not) is exact, so an omitted field is absent (ADR-021).
            (Expr::Object(fs, _, _), Type::Object { fields: vf, .. }, Type::Object { fields: tf, .. })
                if !fs.iter().any(|f| matches!(f, lin_parse::ast::ObjectField::Spread(_))) =>
            {
                // A fresh record literal is never aliased, so record-field numeric invariance
                // (ADR-020) does not apply to its own numeric fields (nor to nested fresh literals);
                // each field is otherwise checked as usual.
                tf.iter().all(|(k, tt)| match vf.get(k) {
                    Some(vt) if vt.is_numeric() && tt.is_numeric() => true,
                    Some(vt) => {
                        let sub = fs.iter().find_map(|f| match f {
                            lin_parse::ast::ObjectField::Pair(Expr::StringLit(n, _), v) if n == k => Some(v),
                            _ => None,
                        });
                        match sub {
                            Some(e) if matches!(e, Expr::Object(..)) => self.fresh_arg_compatible_in(e, vt, tt, check_function_values),
                            _ => self.types_compatible(vt, tt),
                        }
                    }
                    None => self.types_compatible(&Type::Null, tt),
                })
            }
            (Expr::Array(..) | Expr::Object(..), _, Type::Union(vs)) => {
                let whole = if Self::is_exact_record_literal(expr) {
                    crate::compat::is_compatible_record_literal(value, target, Some(&self.env), self.lenient_json)
                } else {
                    self.arg_compatible(value, target)
                };
                whole || vs.iter().any(|v| self.fresh_arg_compatible_in(expr, value, v, check_function_values))
            }
            _ => self.arg_compatible(value, target),
        }
    }

    pub(crate) fn arg_compatible(&self, value: &Type, target: &Type) -> bool {
        crate::compat::arg_compatible_env(value, target, Some(&self.env), self.lenient_json)
    }

    /// The help for a mismatch whose value is (or holds) a rigid type parameter of the generic
    /// function being checked (#508, ADR-022): it may be any type, so it cannot stand in for a
    /// concrete one. `None` for any other mismatch.
    pub(crate) fn rigid_type_param_help(&self, value: &Type) -> Option<String> {
        let id = Self::find_rigid(value)?;
        let name = crate::compat::rigid_type_param_name(id)?;
        Some(format!(
            "`{name}` is a type parameter of this generic function, so it can be any type and cannot be used where a concrete type is expected. Make the target generic too (a type parameter, or a `{name}`-typed parameter), bound it (`Number` permits arithmetic), or take a concrete type instead of `{name}`"
        ))
    }

    /// The first rigid type parameter (#508) mentioned in `t`.
    fn find_rigid(t: &Type) -> Option<u32> {
        match t {
            Type::TypeVar(id) if crate::compat::is_rigid_type_param(*id) => Some(*id),
            Type::Array(e) | Type::Iterator(e) | Type::Shared(e) | Type::Stream(e) | Type::Promise(e) => Self::find_rigid(e),
            Type::FixedArray(es) | Type::Union(es) => es.iter().find_map(Self::find_rigid),
            Type::Map { key, value, .. } => Self::find_rigid(key).or_else(|| Self::find_rigid(value)),
            Type::Object { fields, .. } => fields.values().find_map(Self::find_rigid),
            Type::Function { params, ret, .. } => params.iter().find_map(Self::find_rigid).or_else(|| Self::find_rigid(ret)),
            _ => None,
        }
    }

    /// A mismatch whose two types print the same (one side is an inline record parameter's own type, which
    /// prints as the record it is bounded by) says what the difference is instead of repeating the type.
    fn same_type_twice(message: &str) -> Option<String> {
        let first = message.lines().next()?;
        let (a, b) = match (first.strip_prefix("Expected type "), first.strip_prefix("Function body has type ")) {
            (Some(rest), _) => rest.split_once(", got ").map(|(e, g)| (g, e))?,
            (_, Some(rest)) => rest.split_once(", declared return type is ")?,
            _ => return None,
        };
        (a == b).then(|| {
            format!(
                "a value of type {a} cannot be used here: the position holds the record the caller passed in for an inline record parameter, which may have fields beyond {a}, and a record of exactly {a} is not that record"
            )
        })
    }

    /// Attach `rigid_type_param_help` to a mismatch diagnostic of `value` into `target` when it
    /// applies, and show rigid type parameters by their source names rather than `?T` ids.
    pub(crate) fn with_rigid_type_param_help(&self, mut diag: Diagnostic, value: &Type, target: &Type) -> Diagnostic {
        diag.message = crate::compat::name_rigid_type_params(&diag.message);
        if let Some(rewritten) = Self::same_type_twice(&diag.message) {
            diag.message = rewritten;
        }
        if let Some(b) = crate::compat::record_bound_of(target) {
            return diag.with_help(format!(
                "this is the record the caller passed in, which may have fields beyond {b}; a different record cannot be put in its place. Copy the fields you need into a new record, or annotate the variable with a record type to take a copy"
            ));
        }
        if crate::compat::record_bound_of(value).is_some() {
            return diag;
        }
        if let Some(h) = self.rigid_type_param_help(value) {
            return diag.with_help(h);
        }
        match Self::find_rigid(target).and_then(crate::compat::rigid_type_param_name) {
            Some(name) => diag.with_help(format!(
                "`{name}` is a type parameter of this generic function: each caller chooses it, so a value of one concrete type cannot stand in for it. Use a `{name}`-typed value here, or declare the target with a concrete type"
            )),
            None => diag,
        }
    }

    /// Render a drill-down breakdown of why `value` is not assignable to `target`, as an indented
    /// tree to append to a mismatch diagnostic message. Returns None when there is no useful
    /// structural breakdown (caller appends nothing).
    pub(crate) fn explain_mismatch(&self, value: &Type, target: &Type) -> Option<String> {
        self.explain_mismatch_from(value, target, false)
    }

    /// `explain_mismatch`, for a value that may be a record literal (`exact_literal`, ADR-021).
    pub(crate) fn explain_mismatch_from(&self, value: &Type, target: &Type, exact_literal: bool) -> Option<String> {
        let reasons = crate::compat::explain_incompatibility(
            value,
            target,
            Some(&self.env),
            self.lenient_json,
            exact_literal,
        );
        if reasons.is_empty() {
            return None;
        }
        let mut out = String::new();
        for (depth, r) in reasons.iter().enumerate() {
            out.push('\n');
            for _ in 0..(depth + 1) {
                out.push_str("  ");
            }
            out.push_str("\u{21b3} ");
            out.push_str(r);
        }
        Some(out)
    }

    /// Collect all TypeVar IDs recursively from a type into `out`.
    fn collect_typevar_ids(ty: &Type, out: &mut std::collections::HashSet<u32>) {
        match ty {
            Type::TypeVar(id) => { out.insert(*id); }
            Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Stream(t) | Type::Promise(t) => Self::collect_typevar_ids(t, out),
            Type::FixedArray(ts) | Type::Opaque(_, ts) => { for t in ts { Self::collect_typevar_ids(t, out); } }
            Type::Union(ts) => { for t in ts { Self::collect_typevar_ids(t, out); } }
            Type::Function { params, ret, .. } => {
                for p in params { Self::collect_typevar_ids(p, out); }
                Self::collect_typevar_ids(ret, out);
            }
            Type::Object { fields, .. } => { for v in fields.values() { Self::collect_typevar_ids(v, out); } }
            _ => {}
        }
    }

    /// Register TypeVar IDs from all import types as protected so they won't be
    /// solved/zonked based on call-site argument types in this module.
    pub fn protect_import_typevars(&mut self) {
        let types: Vec<Type> = self.import_types.values().cloned().collect();
        for ty in &types {
            Self::collect_typevar_ids(ty, &mut self.protected_type_vars);
        }
    }

    /// The type environment (named `type` decls), for compat queries against recorded types.
    /// Moves the type declarations out of the env (leaving it without any), so a caller that
    /// only needs them afterwards avoids cloning the whole env.
    pub fn take_type_decls(&mut self) -> indexmap::IndexMap<String, crate::env::TypeDecl> {
        std::mem::take(&mut self.env.type_decls)
    }

    pub fn type_env(&self) -> &TypeEnv {
        &self.env
    }

    pub(crate) fn define_intrinsic(&mut self, name: &str, ty: Type) {
        let slot = self.env.define(name.to_string(), ty, false);
        self.intrinsic_slots.insert(slot, name.to_string());
    }

    /// Register imported `type` decls into the type env. For each `import { Name } from "m"`
    /// binding whose `(m, Name)` is a known exported type decl, define it under its local name
    /// (honouring `as` aliases) so that `Name` resolves when used in a type annotation. Value
    /// imports are unaffected — a name can be both (rare); both registrations are harmless.
    fn register_imported_types(&mut self, module: &Module) {
        for stmt in &module.statements {
            if let Stmt::Import { bindings, path, .. } = stmt {
                for binding in bindings {
                    let key = (path.clone(), binding.name.clone());
                    if let Some((params, body)) = self.import_type_decls.get(&key).cloned() {
                        let local_name = binding.alias.as_ref().unwrap_or(&binding.name);
                        // The declaring module's id for this type, so `Named` references inside the
                        // imported body resolve to THAT declaration, never to a same-named local one.
                        match self.import_module_tags.get(path) {
                            Some(tag) if !tag.is_empty() => {
                                let id = Type::decl_id(&binding.name, tag);
                                self.env.define_type_with_id(local_name.clone(), id, params, body);
                            }
                            _ => self.env.define_type(local_name.clone(), params, body),
                        }
                    } else if !self.fully_resolved_import_paths.contains(path) {
                        // Cyclic-import Phase 1 (PERFORMANCE.md § RC follows representation): the peer module that exports this name is
                        // still mid-resolution, so its `type` decls are not seeded yet. If this name
                        // turns out to be an imported TYPE alias, leaving it undefined makes any
                        // type-position use ("(t: T)") fail with "Unknown type 'T'", which aborts
                        // Phase 1 before we can extract the peer's signature. Register a permissive
                        // placeholder (a fresh TypeVar) so the body still checks; Phase 2 re-runs with
                        // the peer's real `type` decl seeded into `import_type_decls` (the branch
                        // above), which overrides this placeholder. A genuinely-undefined type from a
                        // FULLY-RESOLVED module is excluded by the guard and still errors as before.
                        // Registering a phantom alias for a name that is actually a VALUE import is
                        // harmless: it lives in the type namespace and is never consulted unless the
                        // name is used in type position.
                        let local_name = binding.alias.as_ref().unwrap_or(&binding.name).clone();
                        let placeholder = self.env.fresh_type_var();
                        self.env.define_type(local_name, Vec::new(), placeholder);
                    }
                }
            }
        }
    }

    /// Resolve a single type-declaration body against the current type env. For a generic alias
    /// (`type Box<T> = …`) each declared param is bound into a scratch env as a self-referential
    /// `Named(param)` so it survives resolution (and `substitute` replaces it at each use-site).
    /// Shared by the in-order `check_stmt` resolution pass and the export-collection re-resolution
    /// (`check_module`) that repairs forward references to later-declared sibling types.
    fn resolve_type_decl_body(
        &self,
        name: &str,
        params: &[String],
        body: &lin_parse::ast::TypeExpr,
    ) -> Result<Type, Diagnostic> {
        // `type Name = opaque` declares a NOMINAL OPAQUE HANDLE type (ADR-040): a distinct
        // runtime-backed type whose only operations are the stdlib functions that take or return
        // it. Only the trusted stdlib may declare one (it is how `std/async` names its `Worker` /
        // `ThreadPool`, `std/event` its `Emitter`); identity is the declaration id, so two modules
        // declaring the same name stay distinct.
        if let lin_parse::ast::TypeExpr::Named(n, span) = body {
            // A type actually named `opaque` that is in scope wins (it is an ordinary alias).
            if n == "opaque" && self.env.lookup_type("opaque").is_none() {
                if !self.allow_intrinsics {
                    return Err(Diagnostic::error(
                        *span,
                        "`opaque` types can only be declared by the standard library".to_string(),
                    ));
                }
                let id = Type::decl_id(name, &self.module_tag);
                Type::register_opaque_id(&id);
                // A parameterised handle (`type Worker<Msg, Reply> = opaque`) keeps each declared param as
                // a `Named(param)` argument; `substitute` replaces them at each use-site (ADR-040).
                let args = params.iter().map(|p| Type::Named(p.clone())).collect();
                return Ok(Type::Opaque(id, args));
            }
        }
        let map_resolve_err = |(s, e, help): (Span, String, Option<String>)| {
            let d = Diagnostic::error(s, e);
            if let Some(h) = help { d.with_help(h) } else { d }
        };
        if !params.is_empty() && self.cyclic_generics.contains(name) {
            // A union written without a leading `|` carries no span of its own.
            let at = match body {
                lin_parse::ast::TypeExpr::Union(members, _) => members.first().map_or(body.span(), lin_parse::ast::TypeExpr::span),
                _ => body.span(),
            };
            return Err(Diagnostic::error(
                at,
                format!("a generic type can't refer to itself, and '{name}' does"),
            )
            .with_help("declare a type that isn't generic for the element type you need".to_string()));
        }
        if params.is_empty() {
            resolve_type_spanned(body, &self.env).map_err(map_resolve_err)
        } else {
            let mut scratch = self.env.clone();
            for param in params {
                scratch.define_type(param.clone(), Vec::new(), Type::Named(param.clone()));
            }
            resolve_type_spanned(body, &scratch).map_err(map_resolve_err)
        }
    }

    /// Pre-register all top-level type aliases as Named(name) placeholders.
    /// This allows recursive types to be resolved: when `type Tree = { ..., children: Tree[] }`
    /// is resolved, the occurrence of `Tree` in the body will be already in the env.
    fn forward_declare_types(&mut self, module: &Module) {
        for stmt in &module.statements {
            if let Stmt::TypeDecl { name, params, body, .. } = stmt {
                // Register a placeholder body of Named(name) for now; the real body
                // will be resolved when check_stmt processes TypeDecl.
                // Using Named(name) as the placeholder means self-references in the body
                // will be detected by the cycle guard in resolve.rs and left as Named(name).
                let id = Type::decl_id(name, &self.module_tag);
                self.env.define_type_with_id(
                    name.clone(),
                    id.clone(),
                    params.clone(),
                    Type::Named(id),
                );
                // Store the raw AST body so error messages can show the source-level shape
                // of this type before check_stmt has had a chance to resolve it.
                self.raw_type_decls.insert(name.clone(), body.clone());
            }
        }
    }

    /// Record in `read_early` the functions of `stmts` with a written return type whose name is read
    /// no later than their definition, in one walk over the block.
    fn note_early_reads(&mut self, stmts: &[lin_parse::ast::Stmt]) {
        use std::collections::HashSet;
        use lin_parse::ast::{Pattern, Stmt};
        fn declared(stmt: &Stmt) -> Option<(&str, u32)> {
            match stmt {
                Stmt::Val { pattern: Pattern::Ident(name, _), value: Expr::Function { return_type: Some(_), span, .. }, .. } => {
                    Some((name, span.start))
                }
                _ => None,
            }
        }
        fn walk<'a>(e: &Expr, names: &HashSet<&'a str>, read: &mut HashSet<&'a str>) {
            if let Expr::Ident(n, _) | Expr::DotCall { method: n, .. } = e {
                if let Some(&name) = names.get(n.as_str()) {
                    read.insert(name);
                }
            }
            lin_parse::return_check::for_each_child(e, &mut |c| walk(c, names, read));
        }
        let names: HashSet<&str> = stmts.iter().filter_map(declared).map(|(name, _)| name).collect();
        if names.is_empty() {
            return;
        }
        let mut read = HashSet::new();
        for stmt in stmts {
            match stmt {
                Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => walk(value, &names, &mut read),
                Stmt::Expr(e) => walk(e, &names, &mut read),
                _ => {}
            }
            if let Some((name, start)) = declared(stmt) {
                if read.contains(name) {
                    self.read_early.insert(start);
                }
            }
        }
    }

    /// Forward-declare `val name = (...) => ...` functions in `stmts` so that
    /// they can call each other (mutual recursion, ADR-024 equivalent).
    /// Called for module-level statements and for every block body, enabling
    /// hoisting of inner function literals within a closure or function body.
    pub(crate) fn forward_declare_functions_in(&mut self, stmts: &[lin_parse::ast::Stmt]) {
        let plan = self.plan_record_params(stmts);
        self.bound_returns.extend(plan.bound_returns.iter().map(|(k, v)| (*k, v.clone())));
        self.note_early_reads(stmts);
        for stmt in stmts {
            if let Stmt::Val { pattern, value, type_ann, .. } = stmt {
                if let Expr::Function { type_params, params, return_type, span: fn_span, .. } = value {
                    let name_and_span = match pattern {
                        lin_parse::ast::Pattern::Ident(n, sp) => Some((n.clone(), *sp)),
                        _ => None,
                    };
                    if let Some((name, name_span)) = name_and_span {
                        let rec_tps = self.record_param_names(type_params, params, &plan.declared, fn_span.start);
                        let type_params_ext: Vec<String> = type_params.iter().cloned().chain(rec_tps.iter().map(|(_, n)| n.clone())).collect();
                        let type_params = &type_params_ext;
                        let (env_for_resolve, param_assign) = if type_params.is_empty() {
                            (self.env.clone(), Vec::new())
                        } else {
                            let mut assign = Vec::new();
                            let mut scratch = self.env.clone();
                            for tp in type_params {
                                let id = self.fresh_generic_tv();
                                assign.push((tp.clone(), id));
                                scratch.define_type(tp.clone(), Vec::new(), Type::TypeVar(id));
                            }
                            (scratch, assign)
                        };
                        let param_assign_copy = param_assign.clone();
                        if !param_assign.is_empty() {
                            // Re-declaring the same literal (a block checked again) replaces its
                            // entry rather than piling up duplicates.
                            let decls = self.generic_fn_params.entry(name.clone()).or_default();
                            match decls.iter_mut().find(|(sp, _)| sp == fn_span) {
                                Some(entry) => entry.1 = param_assign,
                                None => decls.push((*fn_span, param_assign)),
                            }
                        }
                        let mut param_types: Vec<Type> = Vec::with_capacity(params.len());
                        for (pi, p) in params.iter().enumerate() {
                            let ty = match &p.type_ann {
                                Some(t) if rec_tps.iter().any(|(i, _)| *i == pi) => {
                                    let tpn = &rec_tps.iter().find(|(i, _)| *i == pi).unwrap().1;
                                    let id = param_assign_copy.iter().find(|(n, _)| n == tpn).unwrap().1;
                                    match self.resolve_type_with_number_in(t, &env_for_resolve) {
                                        Ok(resolved) => match crate::compat::hidden_leaf_fields(&resolved) {
                                            Some(fields) => {
                                                crate::compat::set_record_bound(id, fields.clone());
                                                self.own_record_bounds.push((id, fields));
                                                crate::compat::rewrap_hidden(&resolved, id)
                                            }
                                            None => Type::TypeVar(id),
                                        },
                                        Err(_) => Type::TypeVar(id),
                                    }
                                }
                                Some(t) => self
                                    .resolve_type_with_number_in(t, &env_for_resolve)
                                    .map(Type::open_param)
                                    .unwrap_or(Type::TypeVar(self.env.next_slot() as u32)),
                                None => {
                                    let ty = self.inferred_param_type(&p.pattern);
                                    if let Type::TypeVar(id) = ty {
                                        self.declared_inferred_params.insert(id);
                                        self.inferred_of_function.entry(name_span).or_default().push((pi, id));
                                    }
                                    ty
                                }
                            };
                            param_types.push(ty);
                        }
                        let ret_type = match return_type {
                            Some(t) if !Self::is_bare_number(t) => crate::compat::hidden_return(
                                self.resolve_type_with_number_in(t, &env_for_resolve)
                                    .unwrap_or(Type::TypeVar(self.env.next_slot() as u32)),
                                &param_types,
                                plan.bound_returns.get(&fn_span.start),
                            ),
                            _ => Type::TypeVar(self.env.next_slot() as u32),
                        };
                        let required = params.iter().filter(|p| p.default.is_none()).count();
                        let mut fn_type = Type::Function {
                            params: param_types,
                            ret: Box::new(ret_type),
                            required,
                            lset: crate::types::LambdaSet::Top,
                            opaque: false,
                        };
                        // ADR-018: a `val` binding annotated with a (non-opaque) function type is
                        // typed by that ANNOTATION everywhere — callers, self-recursive calls inside
                        // the body, exports — so the forward-declared signature is the annotation,
                        // not the literal's own parameter list. The literal is then checked against
                        // it in `check_stmt` (`infer_function`'s `expected_sig`).
                        if type_params.is_empty() {
                            if let Some(ann) = type_ann {
                                if let Ok(Type::Function { params: ap, ret: ar, required: areq, .. }) =
                                    resolve_type_spanned(ann, &env_for_resolve)
                                {
                                    if !fn_annotation_is_opaque(ann, &ap, &ar) {
                                        fn_type = Type::Function {
                                            params: ap,
                                            ret: ar,
                                            required: areq,
                                            lset: crate::types::LambdaSet::Top,
                                            opaque: false,
                                        };
                                    }
                                }
                            }
                        }
                        // ADR-014: register as a function overload. A name with several function
                        // definitions in this scope forms an overload set; resolution at the call
                        // site selects by argument types. The first definition is the primary.
                        let (slot, dup) =
                            self.env.define_fn_overload(name.clone(), fn_type, Some(name_span));
                        if dup {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    name_span,
                                    format!(
                                        "duplicate definition: an overload of `{}` with these \
                                         parameter types already exists",
                                        name
                                    ),
                                )
                                .with_help(
                                    "function overloads must differ in their parameter types — \
                                     the return type alone cannot distinguish them (spec §14.6)"
                                        .to_string(),
                                ),
                            );
                        }
                        self.forward_declared.insert(slot);
                    }
                }
            }
        }
    }

    /// Forward-declare top-level `val name = (...) => ...` functions so that
    /// they can call each other (mutual recursion, ADR-024 equivalent).
    /// The hidden record parameters of module functions are declared before any `type` is resolved, so
    /// a field naming one still holds its placeholder.
    fn expand_record_bounds(&mut self) {
        for i in 0..self.own_record_bounds.len() {
            let (id, mut fields) = self.own_record_bounds[i].clone();
            for ty in fields.values_mut() {
                if let Ok(expanded) = crate::resolve::expand_declaration(ty, &self.env, &mut Default::default()) {
                    *ty = expanded;
                }
            }
            crate::compat::set_record_bound(id, fields.clone());
            self.own_record_bounds[i].1 = fields;
        }
    }

    fn forward_declare_functions(&mut self, module: &Module) {
        self.forward_declare_functions_in(&module.statements);
    }
}

/// True when a `val` annotation denotes the opaque `Function` type. Decided from SYNTAX, not the
/// resolved shape: only the bare name `Function`. A written function type — and an alias of one,
/// even `type Handler = (AnyVal) => AnyVal`, which resolves to the same shape — has a definite
/// arity and calling convention and is checked against like any other signature.
pub(crate) fn fn_annotation_is_opaque(ann: &lin_parse::ast::TypeExpr, params: &[Type], ret: &Type) -> bool {
    matches!(ann, lin_parse::ast::TypeExpr::Named(n, _) if n == "Function")
        && params.len() == 1
        && matches!(params[0], Type::TypeVar(n) if n == u32::MAX)
        && matches!(ret, Type::TypeVar(n) if *n == u32::MAX)
}

/// A call whose result is a parameterised opaque handle, recorded for `report_uninferred_handle_calls`.
#[derive(Clone)]
struct HandleCall {
    span: Span,
    result: Type,
    /// Type variables of the callee's declared result type (its quantified parameters).
    callee_tvs: Vec<u32>,
    /// The callee's declared parameter types and the call's argument types, to re-bind them.
    params: Vec<Type>,
    args: Vec<Type>,
}

/// Every `TypeVar` id inside `ty` (the AnyVal marker included; callers compare against known ids).
pub(crate) fn collect_type_var_ids(ty: &Type, out: &mut Vec<u32>) {
    match ty {
        Type::TypeVar(id) => out.push(*id),
        Type::Array(t) | Type::Iterator(t) | Type::Stream(t) | Type::Shared(t) | Type::Promise(t) => collect_type_var_ids(t, out),
        Type::FixedArray(ts) | Type::Union(ts) | Type::Opaque(_, ts) => ts.iter().for_each(|t| collect_type_var_ids(t, out)),
        Type::Object { fields, .. } => fields.values().for_each(|t| collect_type_var_ids(t, out)),
        Type::Map { key, value, .. } => {
            collect_type_var_ids(key, out);
            collect_type_var_ids(value, out);
        }
        Type::Function { params, ret, .. } => {
            params.iter().for_each(|t| collect_type_var_ids(t, out));
            collect_type_var_ids(ret, out);
        }
        _ => {}
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use crate::checker::expr::{IndexKey, IndexNarrow, PlacePath};
    use crate::typed_ir::Capture;

    /// A discarded speculative attempt must leave NO trace: the caller's index-place narrowings
    /// (cleared by any call inside the attempt), type-variable bindings, span-type records,
    /// captures added to enclosing frames, and consumed streams are all rolled back.
    #[test]
    fn restore_rolls_back_all_speculative_state() {
        let mut c = Checker::new();
        let path = PlacePath::Index(Box::new(PlacePath::Root("m".into())), IndexKey::StrLit("a".into()));
        c.index_narrowings.push(IndexNarrow { path, ty: Type::Int32, dropped: None, group: None, assigned: false, unsure: false });
        c.capture_stack.push(std::collections::HashMap::new());
        c.record_solved(1, Type::Int32);
        c.span_type_map.push((Span::new(0, 0, 0), "T".into(), None));
        c.consumed_streams.insert(7);

        let snap = c.checker_state_snapshot();

        // The discarded attempt.
        c.index_narrowings.clear();
        c.record_solved(2, Type::Bool);
        c.record_solved(1, Type::Bool); // already bound: first binding wins, not logged
        c.span_type_map.push((Span::new(0, 0, 0), "U".into(), None));
        c.consumed_streams.insert(8);
        c.capture_stack[0].insert(
            3,
            Capture { name: "x".into(), outer_slot: 3, is_mutable: false, ty: Type::Int32 },
        );

        c.restore_checker_state(snap);

        assert_eq!(c.index_narrowings.len(), 1, "index narrowing restored");
        assert_eq!(c.solved_type_vars.get(&1), Some(&Type::Int32));
        assert!(!c.solved_type_vars.contains_key(&2), "discarded binding removed");
        assert_eq!(c.span_type_map.len(), 1);
        assert!(c.capture_stack[0].is_empty(), "capture added by the discarded attempt dropped");
        assert!(c.consumed_streams.contains(&7) && !c.consumed_streams.contains(&8));
    }
}


#[cfg(test)]
mod generic_tv_base_tests {
    use super::Checker;
    use std::collections::HashSet;

    /// #525 re-review: a module's type-parameter range never overlaps the intrinsic ids (bucket 0,
    /// from 9001) or a range it has to avoid, and stays below the `AnyVal` wildcard.
    #[test]
    fn picked_ranges_avoid_taken_ones_and_the_intrinsic_range() {
        let mut taken = HashSet::new();
        for i in 0..5000 {
            let base = Checker::pick_generic_tv_base(&format!("tag{i}"), &taken);
            assert!(base >= 9001 + 65536, "bucket 0 is the intrinsics' range");
            assert!(base.checked_add(65536).is_some_and(|end| end < u32::MAX));
            assert!(taken.insert(base), "range of tag{i} collides with an earlier one");
        }
        assert_eq!(Checker::pick_generic_tv_base("", &taken), 0);
        // Deterministic: the same tag and taken set give the same range.
        let t = HashSet::new();
        assert_eq!(Checker::pick_generic_tv_base("m", &t), Checker::pick_generic_tv_base("m", &t));
    }
}

fn mark_thread_bound(e: &mut TypedExpr, ids: &std::collections::HashSet<u32>) {
    if let TypedExpr::Function { lambda_id, thread_bound, .. } = e {
        *thread_bound = ids.contains(lambda_id);
    }
    for_each_child_mut(e, &mut |c| mark_thread_bound(c, ids));
}
