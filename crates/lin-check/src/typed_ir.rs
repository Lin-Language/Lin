use std::borrow::Cow;
use std::collections::HashMap;
use lin_common::Span;
use lin_parse::ast::{BinOp, UnaryOp};
use crate::types::Type;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TypedModule {
    pub statements: Vec<TypedStmt>,
    pub span: Span,
    /// Maps slot index to intrinsic name (e.g. 0 => "print").
    /// Populated by the checker when it registers intrinsics.
    pub intrinsics: HashMap<usize, String>,
    /// Exported `type` declarations (`export type Foo = ...`), as name → (params, resolved body).
    /// Type decls produce no runtime code, so they are recorded here as module metadata (like
    /// `intrinsics`) rather than as `TypedStmt`s — lowering/codegen ignore this field. A dependent
    /// module's checker re-registers these into its type env so `import { Foo }` can be used in
    /// type position (the value-import mechanism via `ModuleSignature::exports` is the analogue).
    #[serde(default)]
    pub exported_types: HashMap<String, (Vec<String>, Type)>,
    /// Test-only mock overrides (`replace <name> = <expr>`, ADR-036). Each entry records the
    /// imported export's CANONICAL mangled symbol (`{module_key}_{name}` for functions, the same
    /// base for vals — the `__val` suffix is added at lowering) and the type-checked replacement
    /// body. Lowering emits each body under that symbol and suppresses the original module's
    /// emission of it, so every reference — however the import path is spelled — resolves to the
    /// mock (it's one LLVM symbol). Only ever non-empty in a `.test.lin` (a hard error otherwise).
    /// Side-channel metadata like `intrinsics`/`exported_types`; statement lowering ignores it.
    #[serde(default)]
    pub replacements: Vec<Replacement>,
    /// The types a call passes before literal-union erasure (`lit_erase`), by call span, where
    /// erasure changes one or a type parameter is passed on.
    #[serde(skip)]
    pub literal_call_types: HashMap<Span, Vec<Type>>,
    /// Coverage attribution for CROSS-MODULE monomorphized specializations (`name$Int32`): maps the
    /// specialization's top-level `val` slot → the origin module path its generic body was cloned
    /// from. Populated by the monomorphizer (`spec.origin.is_some()`). Lowering uses it to set each
    /// specialization `LinFunction.coverage_origin`, so codegen attributes the spec's coverage
    /// regions to the origin source file (the generic definition's lines) instead of the importing
    /// module — otherwise a generic exported from another module reports 0% coverage even when its
    /// monomorphized instances are exercised by tests. Side-channel metadata; lowering of the
    /// statement values themselves ignores it.
    #[serde(default)]
    pub spec_origins: HashMap<usize, String>,
    /// The sum-type aliases THIS module's own top-level `type` decls registered (name, expanded
    /// union). A cache hit re-registers them (`Type::restore_sum_aliases`) so the sum gate — which
    /// consults the registry to admit nullable sum children (PERFORMANCE.md § Nullable sum children) — decides exactly as a fresh
    /// check did. Aliases registered by other modules are restored from THEIR entries, never
    /// copied here (a warm build must not see aliases a cold one would not). Side-channel metadata.
    #[serde(default)]
    pub sum_aliases: Vec<(String, Type)>,
    /// This module's identity tag (hash of its source): the `@<tag>` of every declaration id it
    /// made (`Type::decl_id`). Empty for tag-less checks (unit tests, the LSP).
    #[serde(default)]
    pub module_tag: String,
    /// Top-level names that, used from another thread, touch this module's shared mutable state
    /// (a module-level `var`), directly or through this
    /// module's functions or the shared-state exports of the modules it imports (ADR-042). Importers
    /// reject a spawned thunk that names one.
    #[serde(default)]
    pub shared_state_exports: std::collections::BTreeSet<String>,
    /// Slots of imported functions that reach shared state, so their values stay on their thread.
    #[serde(default)]
    pub thread_bound_imports: std::collections::BTreeSet<usize>,
    /// Module-level aggregates that thread-spawned code of this module reaches. Each is judged by
    /// the whole-program pass (`program_check`): reading one from a thread is allowed only when
    /// nothing in the program can mutate it (ADR-042).
    #[serde(default)]
    pub thread_reads: Vec<ThreadRead>,
    /// Slots of this module's top-level values that another thread reads, filled by the
    /// whole-program pass before lowering.
    #[serde(skip)]
    pub thread_visible: Vec<usize>,
    /// For each top-level function: the module-level aggregates it reaches (its own module's, and
    /// other modules' through imports). A thread that calls the function reaches all of them.
    #[serde(default)]
    pub agg_reach: std::collections::BTreeMap<String, Vec<ThreadRoot>>,
    /// The first id of this module's quantified type-parameter range (`Checker::set_module_tag_avoiding`),
    /// so a dependent picks a range disjoint from it. 0 for tag-less checks.
    #[serde(default)]
    pub generic_tv_base: u32,
    /// `(id, params, resolved body)` of EVERY `type` declaration this module made (exported or
    /// not), so a cache hit can re-register them: a `Named(id)` reference may reach another module
    /// through a re-export or an imported function's signature (stage 3).
    #[serde(default)]
    pub decls: Vec<(String, Vec<String>, Type)>,
    /// Whether the checker ran in the trusted-stdlib `lenient_json` mode. The monomorphizer merges
    /// generic argument bindings with the checker's compatibility rule (`compat::keep_established_binding`)
    /// and must evaluate it under the same flag.
    #[serde(default)]
    pub lenient_json: bool,
    /// The declared fields bounding each hidden type parameter of an inline record parameter
    /// (`compat::record_bound`), keyed by the parameter's id. A cache hit re-registers them: the
    /// function types in the signature mention the ids but not the bounds.
    #[serde(default)]
    pub record_bounds: Vec<(u32, indexmap::IndexMap<String, Type>)>,
    /// This module's type parameters whose values are converted to `AnyVal` (`compat::note_widened`).
    #[serde(default)]
    pub any_widened: Vec<u32>,
}

/// A module-level binding that thread code reaches, named so the whole-program pass can find it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum ThreadRoot {
    /// A binding of the module that records it, by slot.
    Own { slot: usize, name: String },
    /// A binding another module exports (`path` is the import path as written in the importer).
    Imported { path: String, name: String },
}

/// A thread-spawned function reaching a module-level aggregate (`TypedModule::thread_reads`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ThreadRead {
    /// The thunk argument that runs on the other thread.
    pub span: Span,
    pub root: ThreadRoot,
    /// How the binding is described in the diagnostic, e.g. "module-level `val g` (`Tree[]`)".
    pub what: String,
    /// The functions the thread reached it through, e.g. " (through `work`)".
    pub through: String,
}

/// One `replace <name> = <expr>` override (ADR-036). See `TypedModule::replacements`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Replacement {
    /// The export's canonical mangled symbol base, `{module_key}_{name}` (e.g. `std_fs_readFile`).
    /// Function mocks are emitted under this exact symbol; val mocks under `{sym}__val`.
    pub sym: String,
    /// The export name as seen in the source module (e.g. `readFile`), used to identify which of
    /// an imported module's exports to suppress during that module's lowering.
    pub export_name: String,
    /// The export source name; differs from `export_name` for one member of an overload set, whose
    /// `export_name` is the mangled member symbol.
    pub binding_name: String,
    /// The resolved import path (e.g. `std/fs`), so lowering can match the owning module.
    pub module_path: String,
    /// True when the replacement body is a function (emitted as a named function); false for a
    /// non-function val (emitted as a zero-arg `{sym}__val` wrapper).
    pub is_function: bool,
    /// The type-checked replacement body.
    pub value: TypedExpr,
    /// The export's declared type (the body was checked against this).
    pub ty: Type,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum TypedStmt {
    Val {
        slot: usize,
        name: Option<String>,
        value: TypedExpr,
        ty: Type,
        /// True when the binding carried an explicit type annotation (`val d: Int64 = …`). The
        /// monomorphizer re-applies contextual integer widening (ADR-019) only to annotated
        /// bindings, since an unannotated generic binding's type is re-synced from its body.
        #[serde(default)]
        annotated: bool,
        span: Span,
    },
    Var {
        slot: usize,
        /// Source binding name (for DWARF local-variable emission under `--debug`; Phase 3 of the
        /// debugger). Carried purely as metadata — it does not affect type checking or codegen
        /// semantics. Mirrors `Val.name` (always `Some` for a plain `var x = …`).
        name: Option<String>,
        value: TypedExpr,
        ty: Type,
        /// See `Val.annotated`.
        #[serde(default)]
        annotated: bool,
        span: Span,
    },
    Import {
        path: String,
        bindings: Vec<ImportSlot>,
        span: Span,
    },
    /// FFI: extern functions imported from a compiled library.
    ForeignImport {
        path: String,
        bindings: Vec<ForeignSlot>,
        span: Span,
    },
    /// Object destructuring: evaluate value, store in obj_slot, then extract fields.
    Destructure {
        obj_slot: usize,
        value: TypedExpr,
        obj_ty: Type,
        /// (field_name, binding_slot, field_ty)
        fields: Vec<(String, usize, Type)>,
        /// rest binding slot (captures remaining fields as a new object)
        rest: Option<usize>,
        span: Span,
    },
    /// Array destructuring: evaluate value, store in arr_slot, then extract elements by index.
    ArrayDestructure {
        arr_slot: usize,
        value: TypedExpr,
        elem_ty: Type,
        /// (index, binding_slot, element_ty)
        elements: Vec<(usize, usize, Type)>,
        /// rest binding slot and type, if any
        rest: Option<(usize, Type)>,
        span: Span,
    },
    Expr(TypedExpr),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImportSlot {
    pub name: String,
    pub slot: usize,
    pub ty: Type,
    /// For an imported member of a function overload set (ADR-014), the exact mangled symbol the
    /// exporting module emitted (`base$tokens_slot`). Lowering forms the `Named` call target
    /// `{module_key}_{symbol}` from it instead of from `name`. `None` for ordinary imports.
    #[serde(default)]
    pub symbol: Option<String>,
    /// The export is a value (any top-level `val` that is not a function literal), including one of
    /// function TYPE such as `makeAdder(1)`. Such an export has no `{module_key}_{name}` function
    /// symbol; it is read through the exporter's module global.
    #[serde(default)]
    pub is_value: bool,
    /// Where the export is a value that only names a function (`fn_alias`), the bindings behind it.
    #[serde(default)]
    pub alias: Vec<crate::fn_alias::Hop>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ForeignSlot {
    pub name: String,
    pub slot: usize,
    pub ty: Type,
    /// True if this is a legal FFI type (see spec §26.3).
    pub valid: bool,
}

/// One entry of an object literal, in SOURCE order (ADR-027). Indexes into the corresponding
/// `MakeObject` vector: `Field(i)` → `fields[i]`, `Spread(i)` → `spreads[i]`, `Computed(i)` →
/// `computed_fields[i]`. Entries are evaluated and inserted in this order so a later entry
/// (explicit, computed, or spread) overrides an earlier one (spec §3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ObjEntry {
    Field(usize),
    Spread(usize),
    Computed(usize),
}

/// The legacy (pre-ADR-027) entry order — spreads, then static fields, then computed fields —
/// used when a `MakeObject` carries no explicit `order` (synthesized literals).
pub fn default_obj_entry_order(n_fields: usize, n_spreads: usize, n_computed: usize) -> Vec<ObjEntry> {
    (0..n_spreads).map(ObjEntry::Spread)
        .chain((0..n_fields).map(ObjEntry::Field))
        .chain((0..n_computed).map(ObjEntry::Computed))
        .collect()
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum TypedExpr {
    IntLit(i64, Type, Span),
    FloatLit(f64, Type, Span),
    /// A string literal. The `Type` is normally `Str`, but bidirectional refinement
    /// (ADR-010) may narrow it to a `StrLit` singleton when checked against an expected
    /// literal type. The runtime representation is identical either way.
    StringLit(String, Type, Span),
    BoolLit(bool, Span),
    NullLit(Span),
    LocalGet {
        slot: usize,
        ty: Type,
        span: Span,
    },
    LocalSet {
        slot: usize,
        value: Box<TypedExpr>,
        ty: Type,
        span: Span,
    },
    BinaryOp {
        left: Box<TypedExpr>,
        op: BinOp,
        right: Box<TypedExpr>,
        result_type: Type,
        span: Span,
    },
    UnaryOp {
        op: UnaryOp,
        operand: Box<TypedExpr>,
        result_type: Type,
        span: Span,
    },
    Coerce {
        expr: Box<TypedExpr>,
        from: Type,
        to: Type,
        span: Span,
    },
    /// A value of one union put where another is written that lacks the type of a number it may
    /// hold: that number is converted to the member it widens to (spec §21). No other conversion
    /// between unions changes a number's type.
    Retag {
        expr: Box<TypedExpr>,
        from: Type,
        to: Type,
        span: Span,
    },
    Call {
        func: Box<TypedExpr>,
        args: Vec<TypedExpr>,
        result_type: Type,
        is_tail: bool,
        /// True when this call is an explicit partial application (`f(x,)`).
        /// When false and fewer args than the callee's arity are supplied, the
        /// missing trailing arguments are filled from their defaults.
        partial: bool,
        span: Span,
    },
    If {
        cond: Box<TypedExpr>,
        then_br: Box<TypedExpr>,
        else_br: Box<TypedExpr>,
        result_type: Type,
        span: Span,
    },
    /// `T.fromJson(value)` / `fromJson(T, value)` — type-directed decode (ADR-028).
    /// `target` is the resolved concrete `Type` T (drives the runtime schema descriptor);
    /// `value` is the AnyVal input; `result_type` is `T | Error` and flows to the surrounding
    /// assignment/return check.
    FromJson {
        /// Only check that `value` (an `AnyVal`) has the shape of `target`, faulting if not: the
        /// result is `value` itself, still an `AnyVal`, for the enclosing `Coerce` to convert.
        check: bool,
        /// An `is` test has shown `value` to have the shape of `target`: make the name it narrows,
        /// shared where the value was declared as `target` and a read-only copy otherwise.
        #[serde(default)]
        tested: bool,
        target: Type,
        value: Box<TypedExpr>,
        result_type: Type,
        /// Resolved bodies of every `Named` type reachable from `target`, so codegen can
        /// build the recursive schema descriptor without a type environment. Recursion points
        /// in `target`/these bodies remain `Type::Named(n)` and are looked up here (ADR-004).
        named_defs: Vec<(String, Type)>,
        span: Span,
    },
    /// Stop the program with `message`: the other side of a test lowering cannot prove.
    Fault {
        message: String,
        span: Span,
    },
    Match {
        scrutinee: Box<TypedExpr>,
        arms: Vec<TypedMatchArm>,
        result_type: Type,
        span: Span,
    },
    Block {
        stmts: Vec<TypedStmt>,
        expr: Box<TypedExpr>,
        ty: Type,
        span: Span,
    },
    Function {
        name: Option<String>,
        params: Vec<TypedParam>,
        body: Box<TypedExpr>,
        ret_type: Type,
        captures: Vec<Capture>,
        span: Span,
        /// Path-11 lambda-set identity: a unique id assigned to this syntactic lambda by the
        /// checker (`Checker::next_lambda_id`). The function type produced by `ty()` carries
        /// `LambdaSet::singleton(lambda_id)`. Inert metadata for shadow inference / measurement;
        /// `#[serde(default)]` => `0` for any cached `TypedExpr` written before this field existed
        /// (the cache stamp is bumped, so such entries are rejected, not mis-decoded).
        #[serde(default)]
        lambda_id: u32,
        /// The body reaches a module-level `var`, so the value may not be handed to another thread.
        #[serde(default)]
        thread_bound: bool,
    },
    MakeObject {
        fields: Vec<(String, TypedExpr)>,
        spreads: Vec<TypedExpr>,
        /// Runtime-computed key–value pairs: `[expr]: value`. Only populated when the literal
        /// infers to a `Type::Map`; static-key fields still go into `fields`.
        #[serde(default)]
        computed_fields: Vec<(TypedExpr, TypedExpr)>,
        /// Source order of all entries (ADR-027). Empty ⇒ `default_obj_entry_order`.
        #[serde(default)]
        order: Vec<ObjEntry>,
        /// Per spread: the keys written before it that its static type does not list although the
        /// value may hold them (a record whose type hides fields). The spread must not replace those.
        #[serde(default)]
        spread_shadows: Vec<Vec<String>>,
        ty: Type,
        span: Span,
    },
    MakeArray {
        elements: Vec<TypedExpr>,
        spreads: Vec<(usize, TypedExpr)>,
        ty: Type,
        span: Span,
    },
    Index {
        object: Box<TypedExpr>,
        key: Box<TypedExpr>,
        result_type: Type,
        span: Span,
    },
    FieldGet {
        object: Box<TypedExpr>,
        field: String,
        result_type: Type,
        span: Span,
    },
    IndexSet {
        object: Box<TypedExpr>,
        key: Box<TypedExpr>,
        value: Box<TypedExpr>,
        obj_ty: Type,
        span: Span,
    },
    StringInterp {
        parts: Vec<TypedStringPart>,
        span: Span,
    },
    Is {
        expr: Box<TypedExpr>,
        pattern: TypedPattern,
        span: Span,
    },
    /// `return value` (spec §14.3) in a position that is not the function's final value: leaves
    /// the innermost function with `value` (`NullLit` for a bare `return`). It diverges, so its
    /// type is `Never`. A `return` in tail position never reaches this node: it is just its value.
    Return {
        value: Box<TypedExpr>,
        span: Span,
    },
}

impl TypedExpr {
    /// The function a converting adapter calls (`Checker::adapt_function`): `self` is the block that
    /// binds it and makes the adapter. The spans tell such a block from one the program wrote.
    pub fn adapted_function(&self) -> Option<&TypedExpr> {
        let TypedExpr::Block { stmts, expr, span, .. } = self else { return None };
        let ([TypedStmt::Val { name: Some(name), value, span: bound_at, .. }], TypedExpr::Function { span: at, .. }) =
            (stmts.as_slice(), &**expr)
        else {
            return None;
        };
        (name == "__adapted" && bound_at == span && at == span && value.span() == *span).then_some(value)
    }

    pub fn ty(&self) -> Type {
        self.ty_ref().into_owned()
    }

    /// `ty` without copying a type the expression already holds. A type is an owned tree, so a
    /// caller that only inspects it should not pay for a copy.
    pub fn ty_ref(&self) -> Cow<'_, Type> {
        match self {
            TypedExpr::IntLit(_, t, _) => Cow::Borrowed(t),
            TypedExpr::FloatLit(_, t, _) => Cow::Borrowed(t),
            TypedExpr::StringLit(_, ty, _) => Cow::Borrowed(ty),
            TypedExpr::BoolLit(_, _) => Cow::Owned(Type::Bool),
            TypedExpr::NullLit(_) => Cow::Owned(Type::Null),
            TypedExpr::Fault { .. } => Cow::Owned(Type::Never),
            TypedExpr::LocalGet { ty, .. } => Cow::Borrowed(ty),
            TypedExpr::LocalSet { ty, .. } => Cow::Borrowed(ty),
            TypedExpr::BinaryOp { result_type, .. } => Cow::Borrowed(result_type),
            TypedExpr::UnaryOp { result_type, .. } => Cow::Borrowed(result_type),
            TypedExpr::Coerce { to, .. } | TypedExpr::Retag { to, .. } => Cow::Borrowed(to),
            TypedExpr::Call { result_type, .. } => Cow::Borrowed(result_type),
            TypedExpr::If { result_type, .. } => Cow::Borrowed(result_type),
            TypedExpr::FromJson { result_type, .. } => Cow::Borrowed(result_type),
            TypedExpr::Match { result_type, .. } => Cow::Borrowed(result_type),
            TypedExpr::Block { ty, .. } => Cow::Borrowed(ty),
            TypedExpr::Function {
                params, ret_type, lambda_id, ..
            } => Cow::Owned(Type::Function {
                params: params.iter().map(|p| p.ty.clone()).collect(),
                ret: Box::new(ret_type.clone()),
                required: params.iter().filter(|p| p.default.is_none()).count(),
                // A syntactic lambda is the canonical singleton inhabitant of its own function
                // type. `lambda_id == 0` means "unassigned" (cache-default or a synthesized
                // function the checker never tagged) — fall back to `Top` rather than aliasing
                // every untagged function to the id-0 set.
                lset: if *lambda_id == 0 {
                    crate::types::LambdaSet::Top
                } else {
                    crate::types::LambdaSet::singleton(*lambda_id)
                },
                opaque: false,
            }),
            TypedExpr::MakeObject { ty, .. } => Cow::Borrowed(ty),
            TypedExpr::MakeArray { ty, .. } => Cow::Borrowed(ty),
            TypedExpr::Index { result_type, .. } => Cow::Borrowed(result_type),
            TypedExpr::FieldGet { result_type, .. } => Cow::Borrowed(result_type),
            // An assignment expression evaluates to the assigned value (spec §8 / §27 rule 8),
            // mirroring `LocalSet`. The stored value's type is the result type.
            TypedExpr::IndexSet { value, .. } => value.ty_ref(),
            TypedExpr::StringInterp { .. } => Cow::Owned(Type::Str),
            TypedExpr::Is { .. } => Cow::Owned(Type::Bool),
            TypedExpr::Return { .. } => Cow::Owned(Type::Never),
        }
    }

    pub fn span(&self) -> Span {
        match self {
            TypedExpr::IntLit(_, _, s) => *s,
            TypedExpr::FloatLit(_, _, s) => *s,
            TypedExpr::StringLit(_, _, s) => *s,
            TypedExpr::BoolLit(_, s) => *s,
            TypedExpr::NullLit(s) => *s,
            TypedExpr::Fault { span, .. } => *span,
            TypedExpr::LocalGet { span, .. } => *span,
            TypedExpr::LocalSet { span, .. } => *span,
            TypedExpr::BinaryOp { span, .. } => *span,
            TypedExpr::UnaryOp { span, .. } => *span,
            TypedExpr::Coerce { span, .. } | TypedExpr::Retag { span, .. } => *span,
            TypedExpr::Call { span, .. } => *span,
            TypedExpr::If { span, .. } => *span,
            TypedExpr::FromJson { span, .. } => *span,
            TypedExpr::Match { span, .. } => *span,
            TypedExpr::Block { span, .. } => *span,
            TypedExpr::Function { span, .. } => *span,
            TypedExpr::MakeObject { span, .. } => *span,
            TypedExpr::MakeArray { span, .. } => *span,
            TypedExpr::Index { span, .. } => *span,
            TypedExpr::FieldGet { span, .. } => *span,
            TypedExpr::StringInterp { span, .. } => *span,
            TypedExpr::Is { span, .. } => *span,
            TypedExpr::IndexSet { span, .. } => *span,
            TypedExpr::Return { span, .. } => *span,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TypedParam {
    pub slot: usize,
    pub name: String,
    pub ty: Type,
    /// Default value expression, type-checked against `ty`. Present only for
    /// optional (trailing) parameters. Lowered by the defining module into
    /// per-arity adapter functions.
    pub default: Option<Box<TypedExpr>>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Capture {
    pub name: String,
    pub outer_slot: usize,
    pub is_mutable: bool,
    pub ty: Type,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TypedMatchArm {
    pub pattern: TypedMatchPattern,
    pub guard: Option<TypedExpr>,
    pub body: TypedExpr,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum TypedMatchPattern {
    Is(TypedPattern),
    Has(TypedPattern),
    Else,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum TypedPattern {
    TypeCheck(Type, Span),
    /// `is <Name>` where the resolved type is a non-empty object (ADR-029). Behaves exactly
    /// like `TypeCheck(ty, span)` for narrowing/zonking/exhaustiveness, but lowers to a
    /// `MatchesSchema` deep type-validation instead of a bare tag/presence check. Carries the
    /// resolved bodies of every reachable `Named` type (`named_defs`) so IR lowering — which
    /// has no type environment — can build the recursive schema descriptor (mirrors
    /// `TypedExpr::FromJson`'s payload).
    TypeCheckDeep(Type, Vec<(String, Type)>, Span),
    Literal(Box<TypedExpr>),
    Object {
        fields: Vec<TypedPatternField>,
        rest: Option<usize>,
        span: Span,
    },
    Array {
        elements: Vec<TypedPattern>,
        rest: Option<usize>,
        /// Static type of the `...rest` binding (an array type); `Array(Never)` when no rest.
        rest_ty: Type,
        span: Span,
    },
    Binding(usize, Type, Span),
    Wildcard(Span),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TypedPatternField {
    pub key: String,
    pub binding_slot: Option<usize>,
    pub value_pattern: Option<Box<TypedExpr>>,
    /// Type-name sub-pattern (`{ "c": Int32 }`): the field value must satisfy this `is T` test
    /// (a `TypeCheck`/`TypeCheckDeep`). `None` for bindings and literal constraints.
    #[serde(default)]
    pub type_test: Option<Box<TypedPattern>>,
    pub ty: Type,
    /// The scrutinee's (narrowed) record variant(s) DECLARE this key, so a nullable `ty` is the
    /// declared field type (not a map value / unknown). Only then may an `is` variable or `_`
    /// sub-pattern skip the key-presence test (#235).
    #[serde(default)]
    pub key_declared: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum TypedStringPart {
    Literal(String),
    Expr(TypedExpr),
}

pub use crate::checker::thread_globals::{for_each_child, for_each_result_value, for_each_return};


/// Every direct child expression of `expr`, mutably (statement values and branch bodies included).
pub fn for_each_child_mut(expr: &mut TypedExpr, f: &mut dyn FnMut(&mut TypedExpr)) {
    match expr {
        TypedExpr::BinaryOp { left, right, .. } => { f(left); f(right); }
        TypedExpr::UnaryOp { operand, .. } => f(operand),
        TypedExpr::Coerce { expr, .. } | TypedExpr::Retag { expr, .. } => f(expr),
        TypedExpr::LocalSet { value, .. } => f(value),
        TypedExpr::Call { func, args, .. } => { f(func); for a in args { f(a); } }
        TypedExpr::If { cond, then_br, else_br, .. } => { f(cond); f(then_br); f(else_br); }
        TypedExpr::FromJson { value, .. } => f(value),
        TypedExpr::Match { scrutinee, arms, .. } => {
            f(scrutinee);
            for arm in arms {
                if let Some(g) = arm.guard.as_mut() { f(g); }
                f(&mut arm.body);
            }
        }
        TypedExpr::Block { stmts, expr, .. } => {
            for s in stmts { for_each_child_stmt_mut(s, f); }
            f(expr);
        }
        TypedExpr::Function { params, body, .. } => {
            for p in params.iter_mut() { if let Some(d) = p.default.as_mut() { f(d); } }
            f(body);
        }
        TypedExpr::MakeObject { fields, spreads, computed_fields, .. } => {
            for (_, v) in fields { f(v); }
            for s in spreads { f(s); }
            for (k, v) in computed_fields { f(k); f(v); }
        }
        TypedExpr::MakeArray { elements, spreads, .. } => {
            for e in elements { f(e); }
            for (_, s) in spreads { f(s); }
        }
        TypedExpr::Index { object, key, .. } => { f(object); f(key); }
        TypedExpr::FieldGet { object, .. } => f(object),
        TypedExpr::IndexSet { object, key, value, .. } => { f(object); f(key); f(value); }
        TypedExpr::StringInterp { parts, .. } => {
            for p in parts.iter_mut() { if let TypedStringPart::Expr(e) = p { f(e); } }
        }
        TypedExpr::Is { expr, .. } => f(expr),
        TypedExpr::Return { value, .. } => f(value),
        _ => {}
    }
}

/// The value of every `return` that leaves the function whose body is `e`, anywhere in it; nested
/// functions are not entered.
pub fn for_each_return_mut(e: &mut TypedExpr, f: &mut dyn FnMut(&mut TypedExpr)) {
    match e {
        TypedExpr::Function { .. } => {}
        TypedExpr::Return { value, .. } => {
            f(value);
            for_each_return_mut(value, f);
        }
        other => for_each_child_mut(other, &mut |c| for_each_return_mut(c, f)),
    }
}

pub fn for_each_child_stmt_mut(stmt: &mut TypedStmt, f: &mut dyn FnMut(&mut TypedExpr)) {
    match stmt {
        TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } => f(value),
        TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => f(value),
        TypedStmt::Expr(e) => f(e),
        _ => {}
    }
}
