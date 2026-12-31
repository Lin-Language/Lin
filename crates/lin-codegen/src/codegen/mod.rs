use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::passes::PassBuilderOptions;
use inkwell::targets::{
    CodeModel, FileType, InitializationConfig, RelocMode, Target, TargetMachine,
};
use inkwell::types::{BasicMetadataTypeEnum, BasicType};
use inkwell::values::{
    BasicMetadataValueEnum, BasicValue, BasicValueEnum, FunctionValue, MetadataValue, PointerValue,
};
use inkwell::attributes::AttributeLoc;
use inkwell::{AddressSpace, OptimizationLevel};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::ffi::CString;

use lin_check::typed_ir::*;
use lin_check::types::Type;
use lin_ir::ir as lir;
use crate::coverage::{self, CoverageEmitter};
use runtime::RuntimeFns;
use spread_reuse::RecordTarget;
use builder_ext::BuilderExt;

mod builder_ext;
mod bignum;
mod conversion;
mod string_index;
mod reloaded_bounds;
mod split_emit;
mod runtime;
mod types;
mod flat_box;
mod copy;
mod boxing;
mod literals;
mod math;
mod arith;
mod call;
mod data;
use data::{SliceCheck, UpsertKey, UpsertSlot};
mod intrinsics;
mod hint_chain;
mod kept_headers;
mod spread_reuse;
mod string_append;
mod shape;
mod typed_layout;
mod rc;
use rc::{UnwindItem, UnwindPad};
mod r#match;
mod arg_extreme;
mod debug_info;

use debug_info::DebugInfoState;

/// Pre-built TBAA metadata nodes for flat-array accesses.
///
/// TBAA lets LLVM's LICM prove that length-field loads (`arr+8`) don't alias
/// data-element stores (`*(arr+24) + i*stride`). Without TBAA, LLVM is conservative
/// and reloads the length on every iteration; with it, LICM hoists the load out of the
/// TCO loop body, giving IRCE a loop-invariant length to reason against the index bound.
///
/// Two distinct type hierarchies under a common root:
/// - `hdr`  : accesses to the LinArray struct header (rc, elem_tag, len, cap, data_ptr).
/// - one node per `ElemClass`: accesses THROUGH the data pointer to element bytes.
/// The header node and every element node are separate siblings under the same root, so LLVM
/// knows a store to a data element can never modify the header len/data fields, and vice-versa.
///
/// Element nodes are keyed by storage class (width and int-vs-float), not by language type:
/// `Int32` and `UInt32` share one node because they are the same bytes. Distinct language types
/// never view one buffer through different classes (a widening/narrowing array coercion
/// materialises a fresh buffer, `flat_array_widen`), so the classes below are pairwise disjoint.
struct TbaaNodes<'ctx> {
    /// LLVM metadata kind ID for "tbaa" (always 1 in LLVM).
    kind_id: u32,
    /// TBAA access tag for header-field reads/writes (len, cap, data_ptr).
    hdr: MetadataValue<'ctx>,
    /// TBAA access tags for element reads/writes through the data pointer, indexed by `ElemClass`.
    elem: [MetadataValue<'ctx>; ElemClass::COUNT],
    /// TBAA access tag for a read of a tagged list's 16-byte slot. Only reads carry it: every write
    /// that can reach a slot (the inline `Boolean[]` store, list literals, copies, the runtime) is
    /// left untagged, so it aliases them.
    slot: MetadataValue<'ctx>,
    /// TBAA access tag for a read of a sealed record's field. Only reads carry it: every write of a
    /// record is left untagged, so it aliases them. A record is never inside a list's buffer of
    /// numbers, so a store of an element cannot change a field.
    field: MetadataValue<'ctx>,
}

/// Storage class of a flat array element, the unit of TBAA disjointness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ElemClass {
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
    Bool,
}

impl ElemClass {
    const COUNT: usize = 7;
    const ALL: [ElemClass; ElemClass::COUNT] = [
        ElemClass::I8, ElemClass::I16, ElemClass::I32, ElemClass::I64,
        ElemClass::F32, ElemClass::F64, ElemClass::Bool,
    ];

    fn name(self) -> &'static str {
        match self {
            ElemClass::I8 => "linarray_i8",
            ElemClass::I16 => "linarray_i16",
            ElemClass::I32 => "linarray_i32",
            ElemClass::I64 => "linarray_i64",
            ElemClass::F32 => "linarray_f32",
            ElemClass::F64 => "linarray_f64",
            ElemClass::Bool => "linarray_bool",
        }
    }

    /// The class of a flat scalar element type, `None` for every type stored boxed or packed
    /// some other way. Every type `is_flat_scalar` accepts must be listed here (a unit test and a
    /// debug assertion in `tbaa_elem_tag` enforce it).
    pub(crate) fn of(ty: &lin_check::types::Type) -> Option<ElemClass> {
        use lin_check::types::Type;
        match ty {
            Type::Int8 | Type::UInt8 => Some(ElemClass::I8),
            Type::Int16 | Type::UInt16 => Some(ElemClass::I16),
            Type::Int32 | Type::UInt32 => Some(ElemClass::I32),
            Type::Int64 | Type::UInt64 => Some(ElemClass::I64),
            Type::Float32 => Some(ElemClass::F32),
            Type::Float64 => Some(ElemClass::F64),
            Type::Bool => Some(ElemClass::Bool),
            _ => None,
        }
    }
}

/// The shortest list whose elements' pointer fields are fetched ahead. Higher than the records' own
/// hint: this one costs a call for each element, which shorter lists do not earn back.
const PREFETCH_FIELDS_MIN_LEN: u64 = 512 * 1024;

impl<'ctx> TbaaNodes<'ctx> {
    fn new(context: &'ctx Context) -> Self {
        let i64_ty = context.i64_type();
        let zero = i64_ty.const_zero();
        // Root node: MDNode { MDString("lin-lang") }
        let root_str = context.metadata_string("lin-lang");
        let root = context.metadata_node(&[root_str.into()]);
        // Type node: MDNode { MDString(name), root_node, i64(0) }
        let mk_type = |name: &str| {
            let s = context.metadata_string(name);
            context.metadata_node(&[s.into(), root.into(), zero.into()])
        };
        // Access tags: MDNode { base_type, access_type, offset }
        let mk_tag = |ty: MetadataValue<'ctx>| {
            context.metadata_node(&[ty.into(), ty.into(), zero.into()])
        };
        let kind_id = context.get_kind_id("tbaa");
        TbaaNodes {
            kind_id,
            hdr: mk_tag(mk_type("linarray_hdr")),
            elem: ElemClass::ALL.map(|c| mk_tag(mk_type(c.name()))),
            slot: mk_tag(mk_type("linarray_slot")),
            field: mk_tag(mk_type("linrecord_field")),
        }
    }
}

/// LLVM's `preserve_mostcc`.
pub(crate) const PRESERVE_MOST: u32 = 14;

pub struct Codegen<'ctx> {
    context: &'ctx Context,
    module: Module<'ctx>,
    builder: Builder<'ctx>,
    /// Process-wide `lin-runtime` C-ABI function declarations (see `runtime.rs`).
    rt: RuntimeFns<'ctx>,
    // Cached LLVM types
    string_ptr_type: inkwell::types::PointerType<'ctx>,
    array_ptr_type: inkwell::types::PointerType<'ctx>,
    // Named functions (for call resolution and TCO detection)
    named_fns: HashMap<String, FunctionValue<'ctx>>,
    /// Symbols of Lin functions declared by a call or closure before their module defined them.
    forward_syms: std::collections::HashSet<String>,
    /// Sealed record bodies by alias name, harvested from every temp type of every compiled module.
    /// A `Named(n) | Null` field (the cycle-breaking self/outer/mutual reference, PERFORMANCE.md § Nullable records) hides
    /// record `n`'s fields from the type it appears in and codegen has no type environment, so a
    /// projection that must rebuild such a child looks `n` up here (issue #105).
    named_records: HashMap<String, indexmap::IndexMap<String, Type>>,
    // Intrinsic slot -> name map from type checker
    intrinsic_slots: HashMap<usize, String>,
    // Global function slots: slot -> FunctionValue (top-level named functions)
    // Counter for anonymous closures
    closure_count: usize,
    /// The coercion being emitted converts an `AnyVal` that `lin_anyval_check` has passed.
    coercing_checked_anyval: bool,
    // Map from (module_path, export_name) -> FunctionValue for compiled imports
    imported_fns: HashMap<(String, String), FunctionValue<'ctx>>,
    // Map from (module_path, export_name) -> FunctionValue for non-function exported vals.
    // Each wrapper is a zero-arg function that computes and returns the val's value.
    imported_val_wrappers: HashMap<(String, String), FunctionValue<'ctx>>,
    /// Paths to foreign libraries collected from ForeignImport statements (for the linker).
    pub foreign_lib_paths: Vec<String>,
    /// Global val slots: slot -> LLVM GlobalValue (for non-function top-level vals).
    /// Closures without explicit captures access these via load instructions.
    /// Module-level slot map active while compiling a module. Closures compiled inside
    /// imported module bodies use this to resolve sibling function calls.
    /// Symbol prefix for anonymous (`__lin_fn_<id>`) functions emitted by
    /// `compile_module_from_ir`. Empty for the main module; set to a per-module key (e.g.
    /// `std_test_`) while compiling an imported module on the IR path, so anonymous-function
    /// symbols don't collide across modules (each module's lowering numbers FuncIds from 0).
    ir_anon_prefix: String,
    /// Coverage emitter: Some if compiling with coverage instrumentation.
    pub coverage: Option<CoverageEmitter<'ctx>>,
    /// The source file currently being compiled, used to map IR block spans to
    /// coverage regions: (file index into the coverage emitter, source text). `None`
    /// when coverage is off or the current module's source isn't tracked (suppresses
    /// instrumentation, e.g. for stdlib imports).
    current_source: Option<(u32, std::rc::Rc<str>)>,
    /// Display path + text of the module being compiled, used to turn an instruction span into the
    /// static `path:line:col` location a runtime fault reports. `None` for modules whose source is
    /// not tracked (stdlib imports), whose faults stay unlocated.
    fault_source: Option<(String, std::rc::Rc<str>)>,
    /// Source of each imported module, by import path, for the functions copied out of it.
    import_fault_sources: HashMap<String, (String, std::rc::Rc<str>)>,
    /// `closure_spec::Origins` of each module, by its anonymous-function prefix.
    copied_functions: HashMap<String, lin_ir::closure_spec::Origins>,
    /// Copies of self-recursive functions in the module being compiled, which are always inlined.
    unrolled: std::collections::HashSet<lir::FuncId>,
    /// Span of the instruction currently being compiled, if it maps to `fault_source`.
    /// Only honoured while the insert point is still in that LLVM function, so a shared helper
    /// emitted lazily mid-instruction never embeds the location of whichever site first triggered it.
    fault_span: Option<(FunctionValue<'ctx>, lin_common::Span)>,
    /// Coverage: import module path (as the IR/monomorphizer names it, e.g. `./gen`) → its source
    /// file index in the coverage emitter. Populated when an instrumented import is compiled. Used
    /// to attribute a cross-module monomorphized specialization's regions (whose block spans index
    /// into the generic-definition source) to that origin file via `LinFunction.coverage_origin`.
    cov_import_file_idx: HashMap<String, u32>,
    /// Default-argument descriptor global per real FuncId, for the module currently being
    /// compiled. A closure value created from a default-bearing function points at this
    /// descriptor (closure offset 32) so an indirect under-arity call dispatches to the
    /// correct default-fill adapter. Repopulated per `compile_module_from_ir`.
    cls_descriptors: HashMap<lir::FuncId, inkwell::values::PointerValue<'ctx>>,
    /// Typed-closure-entry signature ids for signatures outside the nibble-encodable set, interned
    /// program-wide (one `Codegen` compiles every module) so equal signatures share an id.
    closure_sig_intern: HashMap<String, u32>,
    /// Out-of-line boxed closure calls, by the types of the call.
    boxed_closure_calls: HashMap<String, FunctionValue<'ctx>>,
    /// True if the whole program may spawn an async boundary (it references any of the
    /// concurrency intrinsics). When set, user-emitted Lin functions are NOT marked
    /// `nounwind`: a runtime fault inside an async thunk unwinds through Lin frames to the
    /// thread boundary's `catch_unwind` (spec §24.2.2), so `nounwind` would be unsound on
    /// any function reachable from a thunk — and any function can be (ADR-041, doc §2.4.3
    /// option a). Conservatively program-wide; the non-async hot path keeps `nounwind`.
    uses_async: bool,
    /// Emit unwind cleanup blocks: the program really calls an intrinsic that spawns an async boundary.
    unwind_pads: bool,
    /// The references the instruction being emitted holds, and the cleanup blocks of its call sites that hold more.
    unwind_items: Vec<UnwindItem<'ctx>>,
    /// The references the current instruction is about to consume (an element store's value): released only by a
    /// fault that comes before the consumption, i.e. the checks ahead of the store.
    unwind_before_consume: Vec<UnwindItem<'ctx>>,
    /// The current function's list element reads that may use stack storage (`elem_scratch_temps`).
    scratch_candidates: std::collections::HashSet<lin_ir::ir::Temp>,
    /// Those of them that were read that way: their releases drop the payload and free no box.
    scratch_temps: std::collections::HashSet<lin_ir::ir::Temp>,
    /// The current function's never-retained record shells (`dps::exclusive_shells`).
    exclusive_shells: std::collections::HashSet<lin_ir::ir::Temp>,
    /// Set while emitting the `Index` of a candidate, taken by the union element read.
    scratch_request: bool,
    /// The symbols of the functions that return a union of heap types as a box (`LinFunction::boxed_return`).
    pub boxed_returns: std::collections::HashSet<String>,
    /// The candidates that need no reference of their own (`borrowed_elem_temps`).
    scratch_borrowed: std::collections::HashSet<lin_ir::ir::Temp>,
    /// The current function's element reads asked only for their tag (`tag_only_elem_temps`).
    tag_only_reads: std::collections::HashSet<lin_ir::ir::Temp>,
    tag_only_request: bool,
    /// The boxes of records built in the current function, with each record's type.
    built_records: std::collections::HashMap<lin_ir::ir::Temp, Type>,
    /// The identity of the element type of the list being stored into, where the value stored is a
    /// record just built as one of that union's members.
    stored_member: Option<u64>,
    /// Set while emitting the read of one of them.
    borrow_read: bool,
    /// The current function's record reads that need no reference (`borrowed_record_reads`).
    borrowed_records: std::collections::HashSet<lin_ir::ir::Temp>,
    /// Set while emitting the read of one of them; the read answers with what it owns after all.
    borrow_record: bool,
    record_owner: Option<BasicValueEnum<'ctx>>,
    /// What each such read owns: the record when the read built it, null when the list still holds it. Its
    /// releases are of this.
    record_owners: std::collections::HashMap<lin_ir::ir::Temp, BasicValueEnum<'ctx>>,
    extra_unwind_pads: Vec<UnwindPad<'ctx>>,
    /// Set while the cleanup blocks are filled: a release there is one call, not the inline sequence.
    outline_releases: bool,
    /// The function a cleanup block calls to release a value of each type and representation; `None` when
    /// there is nothing to release.
    pad_releases: std::collections::HashMap<String, Option<FunctionValue<'ctx>>>,
    /// The lowered function whose instructions are being emitted: the only one cleanup blocks are filled for.
    unwind_owner: Option<FunctionValue<'ctx>>,
    /// The program can run Lin code on other threads, so every top-level `val` it defines is sealed
    /// immortal as it is stored (see `GlobalValSet`).
    seal_globals: bool,
    /// `--debug`: emit DWARF line tables for source-level debugging. When false (the default) no
    /// debug metadata is produced and codegen output is byte-identical to a normal build.
    debug: bool,
    /// DWARF state for the module being compiled. `Some` only in `--debug` builds, once the main
    /// module's source path is known (`init_debug_info`). Owns the `DebugInfoBuilder`/`DICompileUnit`
    /// and the per-function `DISubprogram` scopes used to attach `DILocation`s.
    debug_info: Option<DebugInfoState<'ctx>>,
    /// The `DILocation` last installed on the builder via `set_dbg_loc`/`unset_dbg_loc` (None when
    /// cleared). Tracked here because inkwell 0.9's `Builder::get_current_debug_location` wraps the
    /// wrong LLVM object (a `MetadataAsValue`), yielding an invalid `!{}` location when re-set.
    current_dbg_loc: std::cell::Cell<Option<inkwell::debug_info::DILocation<'ctx>>>,
    /// Set around one `compile_ir_index`: by-value storage the read may copy the element into
    /// instead of returning a counted reference. The read takes it when it does.
    index_copy_into: Option<(lin_ir::repr::Layout, PointerValue<'ctx>)>,
    /// The element read being compiled is of a sum array known to hold only packed nodes
    /// (`lin_ir::array_form`): it needs no form check.
    index_trusted_form: bool,
    /// Set while the body of a cycle-safe deep re-projection worker is emitted (#501): see
    /// `NrrpCtx` in `match.rs`.
    nrrp_ctx: Option<r#match::NrrpCtx<'ctx>>,
    /// Content-keyed cache of compile-time-constant `LinString` globals (one immortal `LinString`
    /// in rodata per distinct literal). A string literal becomes a POINTER to its global — no
    /// per-occurrence runtime work. RAPTOR
    /// evaluated ~457M string literals/run (constant object keys in hot scan loops); this turns
    /// each into a constant pointer the optimiser can hoist and CSE. See `compile_string_lit`.
    str_literal_globals: std::cell::RefCell<HashMap<String, inkwell::values::PointerValue<'ctx>>>,
    /// Immortal constant array globals keyed by (element tag, element bytes); see `const_array_global`.
    const_array_globals: std::cell::RefCell<HashMap<(u8, Vec<u8>), inkwell::values::PointerValue<'ctx>>>,
    /// The entry module's static numeric arrays (`lin_ir::static_array`); see `static_array_storage`.
    static_arrays: lin_ir::static_array::StaticArrays,
    static_array_headers: std::cell::RefCell<HashMap<usize, (inkwell::values::PointerValue<'ctx>, inkwell::values::PointerValue<'ctx>)>>,
    /// Functions of the module being compiled that are inlined and fully unrolled
    /// (`lin_ir::unroll_hint`).
    unroll_hint: std::collections::HashSet<lir::FuncId>,
    /// Constant-trip `range` loops of the module being compiled
    /// (`lin_ir::unroll_hint::constant_trip_range_loops`).
    range_loops: lin_ir::unroll_hint::RangeLoops,
    /// Scan loops of the module being compiled whose back edge is partially unrolled
    /// (`lin_ir::unroll_hint::scan_tail_loops`).
    scan_loops: std::collections::HashSet<lir::FuncId>,
    /// Position searches of the module being compiled (`lin_ir::arg_extreme`).
    arg_extremes: HashMap<lir::FuncId, Vec<lin_ir::arg_extreme::ArgExtreme>>,
    /// Whether any module compiled so far carried an unroll hint (decides the diagnostic handler).
    unroll_hint_used: bool,
    /// Some loop is marked short, so IRCE runs apart from the pipeline.
    short_loops_used: bool,
    /// The guards to inline ahead of the main pipeline (`lin_ir::guard_inline`), by symbol.
    guards: Vec<String>,
    /// Reverse of `str_literal_globals`: literal global pointer -> its bytes, so `==` can inline a
    /// compare against a constant operand.
    str_literal_contents: std::cell::RefCell<HashMap<inkwell::values::PointerValue<'ctx>, String>>,
    /// Immortal constant record globals (`static_record`), keyed by layout + field values.
    static_record_globals: std::cell::RefCell<HashMap<String, inkwell::values::PointerValue<'ctx>>>,
    /// The pointers in `static_record_globals`, so a record literal nested in another can recognise them.
    static_record_ptrs: std::cell::RefCell<std::collections::HashSet<inkwell::values::PointerValue<'ctx>>>,
    /// Immortal payload-less sum-node globals (`static_sum_node`), keyed by layout + variant.
    static_sum_nodes: std::cell::RefCell<HashMap<String, inkwell::values::PointerValue<'ctx>>>,
    /// Generated equality functions by canonical layout key (`data/eq.rs`).
    eq_fns: std::cell::RefCell<HashMap<String, FunctionValue<'ctx>>>,
    /// VA.1 CPR return-flattening: the set of IR functions that return a simple scalar nullable
    /// union (`T | Null` where T is a scalar) via a flat `{ i1 is_null, i64 value }` LLVM struct
    /// instead of a heap-allocated `TaggedVal*`. Direct call sites unpack the struct in registers;
    /// the boxed-ABI wrapper boxes the struct result for indirect/closure callers.
    flat_union_return_fns: HashSet<lir::FuncId>,
    /// Pre-built TBAA metadata nodes for flat-array accesses. Attached to header-field loads
    /// and data-element stores so LLVM's LICM can hoist the length load out of inner loops.
    tbaa: TbaaNodes<'ctx>,
    /// Accumulated parameter-convention map for all compiled import modules, keyed by mangled
    /// symbol name (e.g. `_timetable_departureTime`). Built incrementally by
    /// `compile_import_from_ir` after `infer_conventions` runs on each import's IR. Passed to
    /// `elide_rc` for the main module so Named calls to imported functions are recognized as
    /// non-interference when all touched parameters have Borrow/Inout convention.
    pub import_named_convs: HashMap<String, Vec<lin_ir::ir::Convention>>,
    /// Whether imports run `json_source_fuse` (`PassSet::json_source_fuse`).
    pub json_source_fuse: bool,
    /// Whether `bignum_fuse` rewrites `std/bignum` calls (not where a test replaces one of them).
    pub bignum_fuse: bool,
    /// Per exported symbol of the already-compiled import modules: may its result alias one of its arguments?
    /// (`lin_ir::box_shell`). Absent means unknown.
    pub import_ret_alias: HashMap<String, bool>,
    /// Ownership classes `rc_insert` left unmodelled in the imports finished so far (`Stats::untaken`): the driver
    /// fails the compilation on any (`lin_ir::rc_insert::untaken_error`).
    pub rc_untaken: Vec<String>,
    /// `LIN_VERIFY_IMMUT`: the keys (`lin_ir::immut`) of the layouts inferred immutable. `Some` only in
    /// that mode, where every record field write checks the written object's layout against it.
    pub verify_immut: Option<std::sync::Arc<std::collections::HashSet<String>>>,
    copied_records: lin_ir::ir::CopiedRecords,
    /// [`Codegen::counted_writes`] of the function being compiled, once asked for.
    counted_writes: Option<std::rc::Rc<std::collections::HashSet<(lir::Temp, lir::Temp)>>>,
    /// Set while the write being compiled is one of those.
    counted_write: bool,
    /// Set while the write being compiled is to a list already found to take writes
    /// (`lin_ir::range_copy`).
    checked_write: bool,
    /// Set while the value being written to can never be frozen (`lin_ir::frozen_flow`).
    never_frozen: bool,
    /// `LIN_VERIFY_FROZEN=1`: trap where a write without a check finds a frozen value.
    verify_frozen: bool,
    /// The functions of the module being compiled which write no list header.
    keeping_headers: std::collections::HashSet<lir::FuncId>,
    /// The parameters of emitted functions that only read a converted copy, by symbol and position.
    reading_params: std::collections::HashSet<(String, usize)>,
    /// Set while a record is converted for a parameter that only reads it, which needs no mark.
    converting_for_reader: bool,
    conversion_helpers: indexmap::IndexMap<(String, bool), FunctionValue<'ctx>>,
    marks_record_copies: bool,
}

/// Errors LLVM reported through the diagnostic handler while the optimisation pipeline ran.
static PASS_ERRORS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Diagnostic handler installed around the optimisation pipeline of a program that carries an
/// `llvm.loop.unroll.full` hint. A hinted function inlined where its start is a runtime value cannot be
/// unrolled, which LLVM reports as a "loop not unrolled" warning; that one is dropped. A handler replaces
/// LLVM's default (which exits on an error), so errors are recorded here and fail the compile.
extern "C" fn pass_diagnostic_handler(info: llvm_sys::prelude::LLVMDiagnosticInfoRef, _: *mut std::ffi::c_void) {
    unsafe {
        let msg = llvm_sys::core::LLVMGetDiagInfoDescription(info);
        if msg.is_null() {
            return;
        }
        let text = std::ffi::CStr::from_ptr(msg).to_string_lossy().into_owned();
        llvm_sys::core::LLVMDisposeMessage(msg);
        match llvm_sys::core::LLVMGetDiagInfoSeverity(info) {
            llvm_sys::LLVMDiagnosticSeverity::LLVMDSError => PASS_ERRORS.lock().unwrap_or_else(|e| e.into_inner()).push(text),
            llvm_sys::LLVMDiagnosticSeverity::LLVMDSWarning if !text.contains("loop not unrolled") => eprintln!("warning: {text}"),
            _ => {}
        }
    }
}

/// The CPU the object code is tuned for: the host's, or `x86-64-v3` (AVX2) under `LIN_NO_AVX512=1`, so a
/// binary can run under valgrind, which cannot decode AVX-512.
fn target_cpu(host: &str) -> String {
    if std::env::var_os("LIN_NO_AVX512").is_some_and(|v| v == "1") { "x86-64-v3".to_string() } else { host.to_string() }
}

/// The CPU feature string: the host's, minus every AVX-512 feature under `LIN_NO_AVX512=1`.
fn target_features(host: &str) -> String {
    if std::env::var_os("LIN_NO_AVX512").is_some_and(|v| v == "1") {
        strip_avx512(host)
    } else {
        host.to_string()
    }
}

/// `features` (a comma-separated LLVM feature list, each entry `+name` / `-name`) without any AVX-512 entry.
fn strip_avx512(features: &str) -> String {
    // The later AVX extensions too: valgrind cannot decode them either.
    let beyond_avx2 = |f: &str| {
        ["avx512", "evex", "gfni", "vaes", "vpclmulqdq", "avxvnni", "avxifma"].iter().any(|name| f.contains(name))
    };
    features.split(',').filter(|f| !beyond_avx2(f)).collect::<Vec<_>>().join(",")
}

#[cfg(test)]
mod target_feature_tests {
    use super::strip_avx512;

    #[test]
    fn avx512_entries_are_removed_and_the_rest_kept() {
        let host = "+sse4.2,+avx,+avx2,+avx512f,+avx512bw,+avx512vl,+bmi2,-avx512er,+fma";
        assert_eq!(strip_avx512(host), "+sse4.2,+avx,+avx2,+bmi2,+fma");
        assert_eq!(strip_avx512("+avx2,+bmi2"), "+avx2,+bmi2");
        assert_eq!(strip_avx512("+avx2,+gfni,+vaes,+vpclmulqdq,+avxvnni,+aes"), "+avx2,+aes");
        assert_eq!(strip_avx512(""), "");
    }
}

impl<'ctx> Codegen<'ctx> {
    pub fn new(context: &'ctx Context, module_name: &str, coverage_enabled: bool, debug: bool) -> Self {
        let module = context.create_module(module_name);
        let builder = context.create_builder();

        // Opaque pointer for string (ptr to LinString struct in runtime)
        let string_ptr_type = context.ptr_type(AddressSpace::default());
        let array_ptr_type = context.ptr_type(AddressSpace::default());

        // Declare runtime functions (C ABI, defined in lin-runtime).
        let rt = RuntimeFns::new(context, &module);

        Self {
            context,
            module,
            builder,
            rt,
            string_ptr_type,
            array_ptr_type,
            named_fns: HashMap::new(),
            forward_syms: std::collections::HashSet::new(),
            named_records: HashMap::new(),
            intrinsic_slots: HashMap::new(),
            closure_count: 0,
            coercing_checked_anyval: false,
            imported_fns: HashMap::new(),
            imported_val_wrappers: HashMap::new(),
            foreign_lib_paths: Vec::new(),
            ir_anon_prefix: String::new(),
            uses_async: false,
            unwind_pads: false,
            unwind_items: Vec::new(),
            unwind_before_consume: Vec::new(),
            scratch_candidates: Default::default(),
            scratch_temps: Default::default(),
            exclusive_shells: Default::default(),
            scratch_request: false,
            boxed_returns: Default::default(),
            scratch_borrowed: Default::default(),
            tag_only_reads: Default::default(),
            tag_only_request: false,
            built_records: Default::default(),
            stored_member: None,
            borrow_read: false,
            borrowed_records: Default::default(),
            borrow_record: false,
            record_owner: None,
            record_owners: Default::default(),
            extra_unwind_pads: Vec::new(),
            outline_releases: false,
            pad_releases: std::collections::HashMap::new(),
            unwind_owner: None,
            seal_globals: false,
            coverage: if coverage_enabled {
                // Source path is set by set_main_source; start with empty path.
                Some(CoverageEmitter::new(String::new()))
            } else {
                None
            },
            current_source: None,
            fault_source: None,
            import_fault_sources: Default::default(),
            copied_functions: Default::default(),
            unrolled: Default::default(),
            fault_span: None,
            cls_descriptors: HashMap::new(),
            closure_sig_intern: HashMap::new(),
            boxed_closure_calls: HashMap::new(),
            cov_import_file_idx: HashMap::new(),
            debug,
            debug_info: None,
            current_dbg_loc: std::cell::Cell::new(None),
            index_copy_into: None,
            index_trusted_form: false,
            nrrp_ctx: None,
            str_literal_globals: std::cell::RefCell::new(HashMap::new()),
            const_array_globals: std::cell::RefCell::new(HashMap::new()),
            static_arrays: Default::default(),
            static_array_headers: std::cell::RefCell::new(HashMap::new()),
            unroll_hint: Default::default(),
            range_loops: Default::default(),
            scan_loops: Default::default(),
            arg_extremes: Default::default(),
            unroll_hint_used: false,
            short_loops_used: false,
            guards: Vec::new(),
            str_literal_contents: std::cell::RefCell::new(HashMap::new()),
            static_record_globals: std::cell::RefCell::new(HashMap::new()),
            static_record_ptrs: std::cell::RefCell::new(std::collections::HashSet::new()),
            static_sum_nodes: std::cell::RefCell::new(HashMap::new()),
            eq_fns: std::cell::RefCell::new(HashMap::new()),
            flat_union_return_fns: HashSet::new(),
            tbaa: TbaaNodes::new(context),
            import_named_convs: HashMap::new(),
            json_source_fuse: true,
            bignum_fuse: true,
            import_ret_alias: HashMap::new(),
            rc_untaken: Vec::new(),
            verify_immut: None,
            copied_records: Default::default(),
            counted_writes: None,
            counted_write: false,
            checked_write: false,
            never_frozen: false,
            verify_frozen: std::env::var_os("LIN_VERIFY_FROZEN").is_some(),
            keeping_headers: Default::default(),
            reading_params: Default::default(),
            converting_for_reader: false,
            conversion_helpers: Default::default(),
            marks_record_copies: false,
        }
    }

    /// Attach the TBAA header-field access tag to a load or store instruction value.
    /// Use on: length load (`arr+8`), cap load (`arr+16`), data-ptr load (`arr+24`).
    pub(crate) fn tbaa_tag_hdr(&self, instr: BasicValueEnum<'ctx>) {
        if let Some(iv) = instr.as_instruction_value() {
            let _ = iv.set_metadata(self.tbaa.hdr, self.tbaa.kind_id);
        }
    }

    /// The TBAA tag for an element of `elem_ty`, `None` for a type with no flat element class.
    fn tbaa_elem_tag(&self, elem_ty: &lin_check::types::Type) -> Option<MetadataValue<'ctx>> {
        let class = ElemClass::of(elem_ty);
        debug_assert!(
            class.is_some() || !Self::is_flat_scalar(elem_ty),
            "flat scalar {elem_ty:?} has no TBAA element class"
        );
        class.map(|c| self.tbaa.elem[c as usize])
    }

    /// Whether a call of `symbol` from `module` writes no list header: the function which the name
    /// resolves to is marked so, or is one of the runtime's integer conversions.
    fn symbol_keeps_headers(&self, symbol: &str, module: &lir::LinModule) -> bool {
        const CONVERSIONS: [&str; 8] = [
            "lin_narrow_int8",
            "lin_narrow_int16",
            "lin_narrow_int32",
            "lin_narrow_int64",
            "lin_narrow_uint8",
            "lin_narrow_uint16",
            "lin_narrow_uint32",
            "lin_narrow_uint64",
        ];
        let found = self.module.get_function(symbol);
        let marked = found.is_some_and(|f| {
            f.get_string_attribute(inkwell::attributes::AttributeLoc::Function, kept_headers::KEEPS_HEADERS).is_some()
        });
        marked
            || (CONVERSIONS.contains(&symbol)
                && found.is_none_or(|f| f.count_basic_blocks() == 0)
                && !module.functions.iter().any(|f| f.name.as_deref() == Some(symbol)))
    }

    /// The scope list naming list headers, for `!alias.scope` and `!noalias`.
    fn header_scope(&self) -> MetadataValue<'ctx> {
        let domain = self.context.metadata_node(&[self.context.metadata_string("lin.lists").into()]);
        let scope = self.context.metadata_node(&[self.context.metadata_string("lin.list.header").into(), domain.into()]);
        self.context.metadata_node(&[scope.into()])
    }

    /// Mark the load of a list's length or data pointer as one of a header.
    pub(crate) fn mark_header_load(&self, load: BasicValueEnum<'ctx>) {
        if let Some(iv) = load.as_instruction_value() {
            let _ = iv.set_metadata(self.header_scope(), self.context.get_kind_id("alias.scope"));
        }
    }

    /// Attach the TBAA element access tag to a load or store instruction value.
    /// Use on: element loads/stores through the data pointer (`flat_data + i*stride`).
    pub(crate) fn tbaa_tag_elem(&self, instr: BasicValueEnum<'ctx>, elem_ty: &lin_check::types::Type) {
        if let (Some(tag), Some(iv)) = (self.tbaa_elem_tag(elem_ty), instr.as_instruction_value()) {
            let _ = iv.set_metadata(tag, self.tbaa.kind_id);
        }
    }

    /// Attach the TBAA field tag to a load of a sealed record's field.
    pub(crate) fn tbaa_tag_field(&self, instr: BasicValueEnum<'ctx>) {
        if let Some(iv) = instr.as_instruction_value() {
            let _ = iv.set_metadata(self.tbaa.field, self.tbaa.kind_id);
        }
    }

    /// Attach the TBAA slot tag to a load from a slot of a tagged list.
    pub(crate) fn tbaa_tag_slot(&self, instr: BasicValueEnum<'ctx>) {
        if let Some(iv) = instr.as_instruction_value() {
            let _ = iv.set_metadata(self.tbaa.slot, self.tbaa.kind_id);
        }
    }

    /// Attach TBAA header tag to an `InstructionValue` store (for `fset_len_store` in push).
    pub(crate) fn tbaa_tag_hdr_instr(&self, iv: inkwell::values::InstructionValue<'ctx>) {
        let _ = iv.set_metadata(self.tbaa.hdr, self.tbaa.kind_id);
    }

    /// Attach TBAA element tag to an `InstructionValue` store (for `flat_array_set`).
    pub(crate) fn tbaa_tag_elem_instr(&self, iv: inkwell::values::InstructionValue<'ctx>, elem_ty: &lin_check::types::Type) {
        if let Some(tag) = self.tbaa_elem_tag(elem_ty) {
            let _ = iv.set_metadata(tag, self.tbaa.kind_id);
        }
    }

    /// Initialise DWARF debug info for the main module (no-op unless `--debug`). Must be called
    /// before any function is compiled so subprograms can be declared. `abs_path` should be the
    /// canonical absolute path of the `.lin` file and `text` its source (for line mapping).
    pub fn init_debug_info(&mut self, abs_path: &str, text: &str) {
        if self.debug {
            self.debug_info = Some(DebugInfoState::new(self.context, &self.module, abs_path, text));
        }
    }

    /// Finalise DWARF metadata (no-op unless `--debug`). Call after all modules are compiled and
    /// before object emission.
    pub fn finalize_debug_info(&mut self) {
        if let Some(di) = &self.debug_info {
            di.finalize();
        }
    }

    /// Attach a set of named enum function-level attributes to `fn_value`.
    ///
    /// Only attributes that are sound for *user-emitted Lin functions* should be
    /// passed here. Lin uses value-based error handling, so user functions never
    /// unwind — `nounwind` is safe. We deliberately do NOT mark runtime (`lin_*`)
    /// `extern "C"` declarations `nounwind`, because the Rust runtime is built with
    /// the default `panic = "unwind"`; a panic crossing a `nounwind` boundary is UB.
    pub(crate) fn add_fn_attrs(&self, fn_value: FunctionValue<'ctx>, names: &[&str]) {
        for name in names {
            let kind_id = inkwell::attributes::Attribute::get_named_enum_kind_id(name);
            // get_named_enum_kind_id returns 0 for an unknown attribute name; skip those
            // rather than create an invalid (string-less) attribute.
            if kind_id == 0 {
                continue;
            }
            let attr = self.context.create_enum_attribute(kind_id, 0);
            fn_value.add_attribute(AttributeLoc::Function, attr);
        }
    }

    /// Mark `f` `nounwind` UNLESS the program uses async. When async is in play a runtime
    /// fault inside a thunk unwinds through Lin frames to the thread boundary (spec §24.2.2),
    /// so `nounwind` would be unsound on any reachable function — and we can't cheaply prove a
    /// given function is unreachable from a thunk, so we conservatively drop it program-wide.
    /// The common non-async program keeps the attribute (and its optimisation value).
    /// Under `--debug`, make `func_id`'s fallback `DILocation` (its subprogram line) the current
    /// location, or clear it when the function has no subprogram.
    fn set_fallback_debug_location(&self, func_id: lir::FuncId) {
        if let Some(di) = &self.debug_info {
            match di.fallback_location(self.context, func_id) {
                Some(loc) => self.set_dbg_loc(loc),
                None => self.unset_dbg_loc(),
            }
        }
    }

    fn set_dbg_loc(&self, loc: inkwell::debug_info::DILocation<'ctx>) {
        self.builder.set_current_debug_location(loc);
        self.current_dbg_loc.set(Some(loc));
    }

    fn unset_dbg_loc(&self) {
        self.builder.unset_current_debug_location();
        self.current_dbg_loc.set(None);
    }

    /// Entering a helper/wrapper/adapter function body emitted on demand while another function is
    /// being compiled: save and clear the current `DILocation` so the helper (which has no
    /// subprogram of its own) doesn't inherit the caller's subprogram. Pair with
    /// `leave_helper_fn_dbg` once the builder is back in the caller.
    pub(crate) fn enter_helper_fn_dbg(&self) -> Option<inkwell::debug_info::DILocation<'ctx>> {
        if self.debug_info.is_none() {
            return None;
        }
        let saved = self.current_dbg_loc.get();
        self.unset_dbg_loc();
        saved
    }

    pub(crate) fn leave_helper_fn_dbg(&self, saved: Option<inkwell::debug_info::DILocation<'ctx>>) {
        if let Some(loc) = saved {
            self.set_dbg_loc(loc);
        }
    }

    pub(crate) fn mark_user_fn_nounwind(&self, f: FunctionValue<'ctx>) {
        if !self.uses_async {
            self.add_fn_attrs(f, &["nounwind"]);
        } else {
            // Async program: a thunk fault unwinds through Lin frames to the thread boundary.
            // The frame must therefore emit an unwind table (`uwtable`) so the unwinder can
            // walk through it; without it a plain `call` to a faulting runtime fn that unwinds
            // is treated as a non-unwinding panic and aborts the process.
            self.add_fn_attrs(f, &["uwtable"]);
        }
    }

    /// Maximum LinIR instruction count for a leaf user function to be `alwaysinline`. Tuned so the
    /// RAPTOR-shape one-line helpers (borrowed-array field read + a mask/arith, ~13 instructions)
    /// qualify, while keeping the threshold small enough to avoid code bloat from larger bodies.
    const ALWAYSINLINE_MAX_INSTRS: usize = 24;

    /// Mark a *small, leaf* top-level user `val` function `alwaysinline` so LLVM's cost-based
    /// inliner cannot veto it (these tiny helpers — e.g. `arrivalTime = (st, i) => st[i]["a"] & MASK`
    /// — lower to ~13-instruction leaves but were left as real `call`s in hot loops at -O2).
    ///
    /// SOUNDNESS: `alwaysinline` on a function that participates in a (direct/tail) recursion cycle
    /// is an LLVM HARD ERROR. We make cycles impossible by construction by restricting to LEAF
    /// functions — a body with NO `Call` instruction (intrinsic/runtime `CallIntrinsic` is fine) and
    /// NO self-recursive `TailCall` terminator cannot be self- or mutually-recursive. We also exclude
    /// `main` (the C entry point) and closures/anonymous functions. When in doubt, do nothing.
    pub(crate) fn maybe_mark_alwaysinline(&self, func: &lir::LinFunction, f: FunctionValue<'ctx>) {
        // Top-level named user function only: must have a name, not be `main`, not be a closure.
        match &func.name {
            Some(n) if n != "main" => {}
            _ => return,
        }
        if func.is_closure {
            return;
        }
        let mut n_instrs: usize = 0;
        for block in &func.blocks {
            // A self-recursive tail call is a 1-node cycle — never `alwaysinline`.
            if matches!(block.terminator, lir::Terminator::TailCall { .. }) {
                return;
            }
            for instr in &block.instructions {
                // Any direct/named/indirect call to another function disqualifies (leaf only).
                // Intrinsic/runtime calls (`CallIntrinsic`) are fine — they are not user functions
                // and cannot form a Lin-level recursion cycle with this body.
                if matches!(instr, lir::Instruction::Call { .. }) {
                    return;
                }
                n_instrs += 1;
            }
        }
        if n_instrs <= Self::ALWAYSINLINE_MAX_INSTRS {
            self.add_fn_attrs(f, &["alwaysinline"]);
        }
    }

    /// Set by the driver before the entry module is compiled: the static numeric arrays chosen by
    /// `lin_ir::static_array::analyze`.
    pub fn set_static_arrays(&mut self, s: lin_ir::static_array::StaticArrays) {
        self.static_arrays = s;
    }

    /// Set by the driver before any module is compiled. See `seal_globals`.
    pub fn set_seal_globals(&mut self, v: bool) {
        self.seal_globals = v;
    }

    /// Set by the driver before any module is compiled, when the program reads a value through
    /// `lin_view_as`, so a map it writes may be a read-only copy.
    pub fn set_checked_map_writes(&mut self) {
        self.rt.check_map_writes(&self.module);
    }

    /// Set by the driver before any module is compiled, when a union shares a record although a member
    /// reads it as a map, so that map copy is made read-only.
    pub fn set_marked_record_copies(&mut self) {
        if !self.marks_record_copies {
            self.marks_record_copies = true;
            self.set_checked_map_writes();
        }
    }

    /// Set by the driver before any module is compiled: the records whose stores must look for a
    /// read-only copy.
    pub fn set_copied_records(&mut self, copied: lin_ir::ir::CopiedRecords) {
        self.copied_records = copied;
    }

    /// Whether the program calls `frozen`, whose walk writes a mark into constants it reaches.
    pub(crate) fn program_freezes(&self) -> bool {
        self.copied_records.freezes()
    }

    /// Set by the driver before any module is compiled, once it has scanned the whole program
    /// (main + all imports) for any concurrency intrinsic. See `uses_async`.
    pub fn set_unwind_pads(&mut self, v: bool) {
        self.unwind_pads = v;
    }

    pub fn set_uses_async(&mut self, v: bool) {
        self.uses_async = v;
    }

    /// Set the main module's display path + text so runtime faults can report `path:line:col`.
    pub fn set_fault_source(&mut self, path: &str, text: &str) {
        self.fault_source = Some((path.to_string(), std::rc::Rc::from(text)));
    }

    /// Set the main module's source path + text for coverage. Index 0 of the coverage
    /// emitter's source list is reserved for the main module.
    pub fn set_main_source(&mut self, path: &str, text: &str) {
        if let Some(cov) = &mut self.coverage {
            cov.source_files[0] = path.to_string();
            cov.source_texts[0] = text.to_string();
            self.current_source = Some((0, std::rc::Rc::from(text)));
        }
    }

    /// Emit the module-level coverage globals (covmap, covfun records, prf names). Call
    /// once, after every module (main + imports) has been compiled. No-op without coverage.
    pub fn finalize_coverage(&mut self) {
        if let Some(cov) = self.coverage.take() {
            cov.finalize(self.context, &self.module);
        }
    }

    /// IR-pipeline equivalent of `register_import`: lower the imported module to a LinModule
    /// (named functions + `__val` wrappers, no `main`), run RC elision, emit it via the same
    /// `compile_module_from_ir` codegen used for the main module, then register the emitted
    /// LLVM functions in `imported_fns` / `imported_val_wrappers` so the importing module's
    /// IR resolves them by mangled symbol name. This removes the IR path's dependency on the
    /// AST `compile_function_body` / `compile_expr` for imports.
    pub fn lower_import_ir(
        &mut self,
        path: &str,
        module: &TypedModule,
        imports: &std::collections::BTreeMap<String, TypedModule>,
        // ADR-036: export names of THIS module that a test `replace` overrides. Their bodies are
        // not emitted here; the main module supplies the canonical symbol instead.
        replaced_exports: &std::collections::HashSet<String>,
        all_replaced: &HashMap<String, std::collections::HashSet<String>>,
        // Specialisable functions of the modules lowered so far; this module's are added.
        callbacks: &mut lin_ir::closure_spec::Library,
        effects: &lin_ir::SharedEffects,
    ) -> lir::LinModule {
        // Merge the imported module's intrinsic slot map (same as register_import) so the
        // importer's lowering still recognises re-exported intrinsics.
        for (slot, name) in &module.intrinsics {
            self.intrinsic_slots.insert(*slot, name.clone());
        }

        let module_key = lin_ir::mangle_module_key(path);
        // Pass the program's imports so this module's OWN cross-module generic calls (e.g.
        // `examples/report` → `std/array.reduce`) are specialized here, not left as a boxed
        // type-erased call that crashes a concrete use site.
        let mut ir_module =
            lin_ir::lower_import_module_with_imports(
                module,
                &module_key,
                imports,
                replaced_exports,
                all_replaced,
                self.specialises_functions(),
                effects,
            );
        if std::env::var_os("LIN_CONV_TRACE").is_some() {
            for line in lin_ir::conv_coerce_report(&ir_module) {
                eprintln!("{line}");
            }
        }
        // Ownership conventions (Path-10/11 Leg 1) — SHADOW MODE for imported/stdlib modules too,
        // so the corpus run covers std/* and example imports. Inference is pure data; the verifier
        // (gated by LIN_OWNERSHIP_SHADOW) is report-only. Neither changes codegen output.
        if self.specialises_functions() {
            lin_ir::closure_spec::export(&ir_module, path, callbacks);
            let copied = lin_ir::closure_spec::run(&mut ir_module, callbacks, &format!("{module_key}_"));
            self.copied_functions.insert(format!("{module_key}_"), copied);
        }
        ir_module
    }

    /// The passes over an import's lowered IR that need nothing from the modules lowered after it. They
    /// run once the functions nothing reaches have been removed.
    pub fn prepare_import_ir(&mut self, path: &str, mut ir_module: lir::LinModule) -> lir::LinModule {
        let module_key = lin_ir::mangle_module_key(path);
        lin_ir::union_roundtrip::run(&mut ir_module);
        lin_ir::dead_union_result::run(&mut ir_module);
        lin_ir::ownership_verify::infer_conventions(&mut ir_module);
        // Collect name→convention map for this import's exported functions and merge into the
        // accumulator so the main module's elide_rc can treat Named calls to these functions
        // as non-interference when their parameters are all Borrow/Inout.
        let named_convs = lin_ir::rc_elide::extract_named_conventions(&ir_module);
        self.import_named_convs.extend(named_convs);
        if std::env::var("LIN_OWNERSHIP_SHADOW").is_ok() {
            for v in lin_ir::ownership_verify::verify_module(&ir_module) {
                if v.kind == lin_ir::ownership_verify::ViolationKind::UnauditedIntrinsic {
                    eprintln!("[ownership-shadow]   GAP unaudited-intrinsic {} (import {} fn {})", v.detail, module_key, v.func);
                } else {
                    eprintln!("[ownership-shadow]   {} import={} fn={} block={}: {}", v.kind.label(), module_key, v.func, v.block, v.detail);
                }
            }
        }
        // Representation-inference pass (repr.rs) — STAGE 3; runs before rc_elide on the same IR
        // shape as the main module. Stores the per-temp repr table on each `func.repr` for codegen
        // to consume at DECIDE / ASSUME sites, and (debug builds) asserts the oracle + verifier.
        lin_ir::repr::run(&mut ir_module);
        // representation before ownership: the flat `Scalar | Null` temps are fixed here (see the main module)
        lin_ir::repr::mark_flat_nullable(&mut ir_module);
        ir_module
    }

    pub fn set_copied_functions(&mut self, copied: lin_ir::closure_spec::Origins) {
        self.copied_functions.insert(self.ir_anon_prefix.clone(), copied);
    }

    /// Unrolls the small self-recursive functions of a module whose passes have all run.
    pub fn unroll_self_recursion(&mut self, module: &mut lir::LinModule) {
        if self.specialises_functions() {
            self.unrolled = lin_ir::self_unroll::run(module);
        }
    }

    /// Coverage counts each source region once and a debugger steps through it once, so neither build clones
    /// functions.
    pub fn specialises_functions(&self) -> bool {
        self.coverage.is_none() && !self.debug
    }

    /// The rest of an import's pipeline (shell-free resolution, ownership insertion, RC elision, escape analysis,
    /// codegen), run once EVERY module of the program is lowered and `self.import_ret_alias` has been set to the whole
    /// program's return-alias facts (`box_shell::whole_program_alias_facts`); the passes therefore run with
    /// `closed_world = true`.
    pub fn finish_import_from_ir(
        &mut self,
        path: &str,
        mut ir_module: lir::LinModule,
        module: &TypedModule,
        src: Option<&(String, String)>,
        replaced_exports: &std::collections::HashSet<String>,
    ) {
        let module_key = lin_ir::mangle_module_key(path);
        let rc = lin_ir::pipeline::run(&mut ir_module, &self.import_ret_alias, &self.import_named_convs, lin_ir::pipeline::PassSet { json_source_fuse: self.json_source_fuse, ..lin_ir::pipeline::PassSet::IMPORTED });
        self.rc_untaken.extend(rc.untaken);
        lin_ir::rc_insert::dump_final_if_requested(&ir_module);
        // Static RC-balance verifier (Cluster 2) — VERIFICATION ONLY, gated on `LIN_VERIFY_RC=1`,
        // OFF by default. Runs over each IMPORTED module's final lowered IR too (so the corpus run
        // covers std/* + example imports). Never mutates the IR.
        lin_ir::rc_verify::verify_if_enabled(&ir_module, &format!("import {module_key}"));
        self.unroll_self_recursion(&mut ir_module);
        // Prefix this module's anonymous functions so `__lin_fn_<id>` symbols don't collide
        // with the main module's or other imports' (each module numbers FuncIds from 0).
        let saved_prefix = std::mem::replace(&mut self.ir_anon_prefix, format!("{}_", module_key));
        if let Some((p, text)) = src {
            self.import_fault_sources.insert(path.to_string(), (p.clone(), std::rc::Rc::from(text.as_str())));
        }
        // Point coverage at this import's source (if any). Stdlib imports pass `None`, which
        // suppresses instrumentation for them (the compile pre-resolver only tracks
        // non-stdlib import sources).
        let saved_source = self.current_source.take();
        let saved_fault_source = std::mem::replace(
            &mut self.fault_source,
            src.map(|(p, text)| (p.clone(), std::rc::Rc::from(text.as_str()))),
        );
        if self.coverage.is_some() {
            self.current_source = match src {
                Some((p, text)) => {
                    let idx = self.coverage.as_mut().unwrap().add_source_file(p, text);
                    // Record import-path → file index so a later cross-module specialization of THIS
                    // module's generics (compiled in the importer's context) can attribute its
                    // coverage regions back to this source file.
                    self.cov_import_file_idx.insert(path.to_string(), idx);
                    Some((idx, std::rc::Rc::from(text.as_str())))
                }
                None => None,
            };
        }
        self.compile_module_from_ir(&ir_module);
        self.ir_anon_prefix = saved_prefix;
        self.current_source = saved_source;
        self.fault_source = saved_fault_source;

        // Register each exported binding's emitted LLVM symbol so importers resolve it.
        // Function exports → `imported_fns[(path, name)]`; non-function vals → the
        // `imported_val_wrappers[(path, name)]` zero-arg wrapper.
        for stmt in &module.statements {
            if let TypedStmt::Val { value, name: Some(name), .. } = stmt {
                // ADR-036: a replaced export's symbol is defined by the main module, not here;
                // it's registered when the main module compiles. Skip it.
                if replaced_exports.contains(name) {
                    continue;
                }
                if matches!(value, TypedExpr::Function { .. }) {
                    let sym = format!("{}_{}", module_key, name);
                    if let Some(f) = self.module.get_function(&sym) {
                        self.imported_fns.insert((path.to_string(), name.clone()), f);
                        self.named_fns.insert(name.clone(), f);
                    }
                } else {
                    let sym = format!("{}_{}__val", module_key, name);
                    if let Some(f) = self.module.get_function(&sym) {
                        self.imported_val_wrappers.insert((path.to_string(), name.clone()), f);
                    }
                }
            }
        }
    }


    /// `LIN_SANITIZE=address`: mark every function DEFINED in the module `sanitize_address` so the
    /// generated code is instrumented (the attribute is what the ASan pass keys on; clang would not
    /// add it to a pre-existing `.ll`). Call before the optimisation pipeline so inlining preserves it.
    pub fn mark_sanitize_address(&self) {
        let ctx = self.module.get_context();
        let kind = inkwell::attributes::Attribute::get_named_enum_kind_id("sanitize_address");
        let attr = ctx.create_enum_attribute(kind, 0);
        for f in self.module.get_functions() {
            if f.count_basic_blocks() > 0 {
                f.add_attribute(AttributeLoc::Function, attr);
            }
        }
    }

    /// Run LLVM's AddressSanitizer instrumentation pass over the (already optimised) module. Only
    /// functions carrying `sanitize_address` (see `mark_sanitize_address`) are instrumented.
    pub fn run_asan_pass(&self) -> Result<(), String> {
        Target::initialize_all(&InitializationConfig::default());
        let triple = TargetMachine::get_default_triple();
        let target = Target::from_triple(&triple).map_err(|e| e.to_string())?;
        let machine = target
            .create_target_machine(
                &triple,
                &target_cpu(TargetMachine::get_host_cpu_name().to_str().unwrap_or("generic")),
                &target_features(TargetMachine::get_host_cpu_features().to_str().unwrap_or("")),
                OptimizationLevel::Aggressive,
                RelocMode::PIC,
                CodeModel::Default,
            )
            .ok_or("Failed to create target machine")?;
        // The ASan pass picks its shadow mapping from the module's target triple; without it the
        // generic (non-Linux) mapping is used and the instrumented code faults at startup.
        self.module.set_triple(&triple);
        self.module.set_data_layout(&machine.get_target_data().get_data_layout());
        self.module
            .run_passes("asan", &machine, PassBuilderOptions::create())
            .map_err(|e| e.to_string())
    }

    /// Call the runtime function `target` on a path that is rarely taken, through a stub that preserves
    /// the registers: a function or loop around it is compiled without saving values for the call.
    pub(crate) fn call_cold(&mut self, target: FunctionValue<'ctx>, args: &[inkwell::values::BasicMetadataValueEnum<'ctx>]) {
        let name = format!("__{}.cold", target.get_name().to_string_lossy());
        let params = target.get_type().get_param_types();
        self.call_cold_stub(&name, &params, args, |cg, forwarded| {
            cg.builder.call(target, forwarded, "");
        });
    }

    /// Call the stub `name`, whose body `body` builds on first use.
    pub(crate) fn call_cold_stub(
        &mut self,
        name: &str,
        params: &[inkwell::types::BasicMetadataTypeEnum<'ctx>],
        args: &[inkwell::values::BasicMetadataValueEnum<'ctx>],
        body: impl FnOnce(&mut Self, &[inkwell::values::BasicMetadataValueEnum<'ctx>]),
    ) {
        let stub = match self.module.get_function(name) {
            Some(stub) => stub,
            None => {
                let fn_ty = self.context.void_type().fn_type(params, false);
                let stub = self.module.add_function(name, fn_ty, Some(inkwell::module::Linkage::Internal));
                stub.set_call_conventions(PRESERVE_MOST);
                self.mark_user_fn_nounwind(stub);
                self.add_fn_attrs(stub, &["cold", "noinline"]);
                let saved_bb = self.builder.get_insert_block();
                let saved_dbg = self.enter_helper_fn_dbg();
                let entry = self.context.append_basic_block(stub, "entry");
                self.builder.position_at_end(entry);
                let forwarded: Vec<inkwell::values::BasicMetadataValueEnum<'ctx>> =
                    stub.get_params().into_iter().map(Into::into).collect();
                body(self, &forwarded);
                self.builder.r#return(None);
                if let Some(bb) = saved_bb {
                    self.builder.position_at_end(bb);
                }
                self.leave_helper_fn_dbg(saved_dbg);
                stub
            }
        };
        self.builder.call(stub, args, "").set_call_convention(PRESERVE_MOST);
    }

    /// A freshly allocated flat array is non-null, 8-aligned and has a full 32-byte header (`len` at +8,
    /// `data` at +24). Said on the call that produced the value, `dereferenceable` is true wherever the
    /// array is accessed: it stays live (a module-level `val` is pinned by `lin_global_root`, a local is
    /// released only after its last use), so a header load in a conditional arm of a loop is safe to
    /// speculate. LICM then hoists the `len` and `data` loads out of any loop that cannot write the
    /// header (a resize is a call that may write memory, which blocks the hoist through ordinary alias
    /// analysis), which in turn lets IRCE drop the per-iteration bounds checks and the loop vectorise.
    /// It is a call-site fact, not an attribute of the allocator, which would also cover arrays that
    /// arrive from elsewhere.
    pub(crate) fn mark_flat_array_alloc_call(&self, arr: BasicValueEnum<'ctx>) {
        use inkwell::values::CallSiteValue;
        let Some(inst) = arr.as_instruction_value() else { return };
        let Ok(call) = CallSiteValue::try_from(inst) else { return };
        for (name, v) in [("nonnull", 0u64), ("dereferenceable", 32), ("align", 8)] {
            let id = inkwell::attributes::Attribute::get_named_enum_kind_id(name);
            if id != 0 {
                call.add_attribute(AttributeLoc::Return, self.context.create_enum_attribute(id, v));
            }
        }
    }

    /// Whether `key` is looked up in a map before anything a program can see happens, so that its
    /// check can wait for the lookup. A write without a read first is not such a lookup: the value
    /// it stores is worked out in between.
    fn read_at_once(rest: &[lir::Instruction], key: lir::Temp) -> bool {
        use lir::Instruction as I;
        for instruction in rest {
            match instruction {
                I::Index { key: k, .. } => return *k == key,
                I::Const { .. } | I::Copy { .. } | I::Bind { .. } | I::GlobalValGet { .. } | I::CellGet { .. }
                | I::EnvCapture { .. } | I::Retain { .. } | I::Release { .. } | I::DebugDeclare { .. } => {}
                _ => return false,
            }
        }
        false
    }

    /// Raise `lin_string_byte_slice`'s errors for a fused key whose lookup found nothing (`found` is
    /// null), or which is empty: an empty slice inside a character finds the key "".
    pub(crate) fn check_slice_unless_found(&mut self, check: SliceCheck<'ctx>, found: PointerValue<'ctx>, key_len: inkwell::values::IntValue<'ctx>) {
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let look = self.context.append_basic_block(llvm_fn, "kf_look");
        let done = self.context.append_basic_block(llvm_fn, "kf_done");
        let missed = self.builder.build_is_null(found, "kf_missed").unwrap();
        let empty = self.builder.int_compare(inkwell::IntPredicate::EQ, key_len, key_len.get_type().const_zero(), "kf_empty");
        let either = self.builder.or(missed, empty, "kf_unproven");
        self.builder.conditional_branch(either, look, done);
        self.builder.position_at_end(look);
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let fn_ty = self.context.void_type().fn_type(&[ptr_ty.into(), i32_ty.into(), i32_ty.into()], false);
        let checker = self.get_or_declare_fn("lin_string_check_slice", fn_ty);
        self.builder.call(checker, &[check.string.into(), check.asked[0].into(), check.asked[1].into()], "");
        self.builder.unconditional_branch(done);
        self.builder.position_at_end(done);
    }

    /// Raise `lin_string_byte_slice`'s error unless both offsets of a fused key fall between characters.
    fn emit_offsets_on_characters(&mut self, check: SliceCheck<'ctx>) {
        let SliceCheck { string, len, at, asked } = check;
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let both = self.context.append_basic_block(llvm_fn, "kf_both");
        let at_end = self.context.append_basic_block(llvm_fn, "kf_at_end");
        let start_only = self.context.append_basic_block(llvm_fn, "kf_start_only");
        let fault = self.context.append_basic_block(llvm_fn, "kf_inside");
        let go_on = self.context.append_basic_block(llvm_fn, "kf_between");
        let [start, end] = at;
        // Whether the byte at `offset < len` is a UTF-8 continuation byte, 0b10xxxxxx: below -64 as signed.
        let inside = |s: &mut Self, offset: inkwell::values::IntValue<'ctx>| {
            let offset = s.builder.int_s_extend_or_bit_cast(offset, i64_ty, "kf_at64");
            let data = unsafe { s.builder.gep(i8_ty, string, &[i64_ty.const_int(16, false)], "kf_data") };
            let byte_p = unsafe { s.builder.in_bounds_gep(i8_ty, data, &[offset], "kf_bytep") };
            let byte = s.builder.load(i8_ty, byte_p, "kf_byte").into_int_value();
            s.builder.int_compare(inkwell::IntPredicate::SLT, byte, i8_ty.const_int(-64i64 as u64, true), "kf_cont")
        };
        let end_within = self.builder.int_compare(inkwell::IntPredicate::SLT, end, len, "kf_end_within");
        self.builder.conditional_branch(end_within, both, at_end);
        self.builder.position_at_end(both);
        // A branch each, weighted: merged into one test they cost more instructions.
        let next = self.context.append_basic_block(llvm_fn, "kf_second");
        let first = inside(self, start);
        let br = self.builder.conditional_branch(first, fault, next);
        self.set_branch_weights(br, 1, 2000);
        self.builder.position_at_end(next);
        let second = inside(self, end);
        let br = self.builder.conditional_branch(second, fault, go_on);
        self.set_branch_weights(br, 1, 2000);
        self.builder.position_at_end(at_end);
        let start_within = self.builder.int_compare(inkwell::IntPredicate::SLT, start, len, "kf_start_within");
        self.builder.conditional_branch(start_within, start_only, go_on);
        self.builder.position_at_end(start_only);
        let first = inside(self, start);
        self.builder.conditional_branch(first, fault, go_on);
        self.builder.position_at_end(fault);
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let slice = self.get_or_declare_fn("lin_string_byte_slice", ptr_ty.fn_type(&[ptr_ty.into(), i32_ty.into(), i32_ty.into()], false));
        self.builder.call(slice, &[string.into(), asked[0].into(), asked[1].into()], "");
        self.builder.unreachable();
        self.builder.position_at_end(go_on);
    }

    /// Make every function the program defines local, `main` apart. The object holds the whole
    /// program and nothing outside it names one of them (the runtime and foreign code are given
    /// pointers), so this lets the optimiser drop an unused helper and inline a function whose one
    /// call is direct. A module emitted in parts shares its local symbols again afterwards.
    fn internalise_functions(&self) {
        use inkwell::module::Linkage;
        for function in self.module.get_functions() {
            if function.count_basic_blocks() > 0
                && function.get_linkage() == Linkage::External
                && function.get_name().to_bytes() != b"main"
            {
                function.set_linkage(Linkage::Internal);
            }
        }
    }

    /// Inlines each guard that has more than one caller, before the main pipeline's bottom-up inliner
    /// can put its worker inside it. A guard with one caller is inlined there with its worker anyway.
    /// The other `alwaysinline` functions are left to that pipeline.
    fn inline_guards(&self, machine: &TargetMachine) -> Result<(), String> {
        let never = inkwell::attributes::Attribute::get_named_enum_kind_id("noinline");
        let guards: Vec<(&String, FunctionValue<'ctx>)> = self
            .guards
            .iter()
            .filter_map(|name| Some((name, self.module.get_function(name)?)))
            .filter(|(_, guard)| guard.get_enum_attribute(AttributeLoc::Function, never).is_none() && call_sites(*guard) > 1)
            .collect();
        if guards.is_empty() {
            return Ok(());
        }
        let always = inkwell::attributes::Attribute::get_named_enum_kind_id("alwaysinline");
        let aside: Vec<FunctionValue<'ctx>> = self
            .module
            .get_functions()
            .filter(|f| f.get_enum_attribute(AttributeLoc::Function, always).is_some())
            .collect();
        for f in &aside {
            f.remove_enum_attribute(AttributeLoc::Function, always);
        }
        for (_, guard) in &guards {
            self.add_fn_attrs(*guard, &["alwaysinline"]);
        }
        let result = self.module.run_passes("always-inline", machine, PassBuilderOptions::create()).map_err(|e| e.to_string());
        for f in aside {
            self.add_fn_attrs(f, &["alwaysinline"]);
        }
        // A guard also used as a value outlives the pass; the rest are gone.
        for (name, _) in guards {
            if let Some(guard) = self.module.get_function(name) {
                guard.remove_enum_attribute(AttributeLoc::Function, always);
            }
        }
        result
    }

    /// A register which the platform lets a call clobber is not restored for a landing pad, so an
    /// `invoke` cannot use `preserve_mostcc`. Such calls, which inlining and the unwind pads make,
    /// go through a wrapper of the ordinary convention. To be run once, after every pass which inlines.
    pub fn call_preserving_stubs_normally_where_unwound(&self) {
        use inkwell::values::{AsValueRef, FunctionValue};
        use llvm_sys::core::*;
        let mut sites = Vec::new();
        for function in self.module.get_functions() {
            for block in function.get_basic_blocks() {
                let Some(terminator) = block.get_terminator() else { continue };
                let inst = terminator.as_value_ref();
                unsafe {
                    if LLVMIsAInvokeInst(inst).is_null() || LLVMGetInstructionCallConv(inst) != PRESERVE_MOST {
                        continue;
                    }
                    if let Some(stub) = FunctionValue::new(LLVMGetCalledValue(inst)) {
                        sites.push((inst, stub));
                    }
                }
            }
        }
        for (inst, stub) in sites {
            let name = format!("{}.unwound", stub.get_name().to_string_lossy());
            let wrapper = self.module.get_function(&name).unwrap_or_else(|| {
                let wrapper = self.module.add_function(&name, stub.get_type(), Some(inkwell::module::Linkage::Internal));
                self.add_fn_attrs(wrapper, &["cold", "noinline", "uwtable"]);
                let entry = self.context.append_basic_block(wrapper, "entry");
                self.builder.position_at_end(entry);
                self.unset_dbg_loc();
                let args: Vec<inkwell::values::BasicMetadataValueEnum<'ctx>> = wrapper.get_params().into_iter().map(Into::into).collect();
                self.builder.build_call(stub, &args, "").unwrap().set_call_convention(PRESERVE_MOST);
                self.builder.build_return(None).unwrap();
                wrapper
            });
            unsafe {
                // The callee is the last operand.
                LLVMSetOperand(inst, LLVMGetNumOperands(inst) as u32 - 1, wrapper.as_value_ref());
                LLVMSetInstructionCallConv(inst, 0);
            }
        }
    }

    /// Leaves out of the inliner's estimate of a function the calls on its rare paths: a call that does
    /// not return (a fault) and a call of a stub for a cold path. Without this the fault calls of its
    /// bounds checks are most of what a small function reading lists is charged.
    fn discount_cold_calls(&self) {
        use llvm_sys::core::*;
        use inkwell::values::AsValueRef;
        use llvm_sys::LLVMOpcode::{LLVMCall, LLVMInvoke, LLVMUnreachable};
        let (name, value) = ("call-inline-cost", "0");
        let attribute = self.context.create_string_attribute(name, value);
        for function in self.module.get_functions() {
            for block in function.get_basic_blocks() {
                let mut next = block.get_first_instruction();
                while let Some(instruction) = next {
                    next = instruction.get_next_instruction();
                    let raw = instruction.as_value_ref();
                    // SAFETY: `raw` is an instruction of a module nothing is changing, and each
                    // accessor is used only on the opcodes it is defined for.
                    unsafe {
                        let returns_into = match LLVMGetInstructionOpcode(raw) {
                            LLVMCall => LLVMGetNextInstruction(raw),
                            LLVMInvoke => LLVMGetFirstInstruction(LLVMGetNormalDest(raw)),
                            _ => continue,
                        };
                        let never_returns = !returns_into.is_null() && LLVMGetInstructionOpcode(returns_into) == LLVMUnreachable;
                        let stub = never_returns || {
                            let callee = LLVMIsAFunction(LLVMGetCalledValue(raw));
                            !callee.is_null() && LLVMGetFunctionCallConv(callee) == PRESERVE_MOST
                        };
                        if stub {
                            LLVMAddCallSiteAttribute(raw, llvm_sys::LLVMAttributeFunctionIndex, attribute.as_mut_ptr());
                        }
                    }
                }
            }
        }
    }

    pub fn run_optimization_passes(&self, pgo: &crate::PgoMode) -> Result<(), String> {
        Target::initialize_all(&InitializationConfig::default());
        let triple = TargetMachine::get_default_triple();
        let target = Target::from_triple(&triple).map_err(|e| e.to_string())?;
        let cpu = TargetMachine::get_host_cpu_name();
        let features = TargetMachine::get_host_cpu_features();
        let machine = target
            .create_target_machine(
                &triple,
                &target_cpu(cpu.to_str().unwrap_or("generic")),
                &target_features(features.to_str().unwrap_or("")),
                OptimizationLevel::Aggressive,
                RelocMode::PIC,
                CodeModel::Default,
            )
            .ok_or("Failed to create target machine for optimization")?;

        self.internalise_functions();
        self.inline_guards(&machine)?;
        self.discount_cold_calls();

        // CK.1b: append IRCE (Inductive Range Check Elimination, experimental — not in default<O2>)
        // + an extra LICM round after the standard O2 pipeline. IRCE recognises the canonical
        // `0 <= i < len` unsigned UGE check emitted by the nonneg flat_array_get path (CK.1a)
        // as dominated by the outer range-for loop bound and deletes the per-iteration branch.
        // `function(loop-mssa(licm))` re-hoists invariants IRCE exposes; loop-mssa provides the
        // MemorySSA analysis LICM requires in LLVM 22.
        const IRCE_SUFFIX: &str = ",irce,function(loop-mssa(licm))";
        let pipeline = match pgo {
            crate::PgoMode::None => format!("default<O2>{IRCE_SUFFIX}"),
            // pgo-instr-gen inserts llvm.instrprof.increment intrinsics; instrprof lowers them to
            // counter globals before the main optimisation pipeline runs on the instrumented IR.
            crate::PgoMode::Generate => format!("pgo-instr-gen,instrprof,default<O2>{IRCE_SUFFIX}"),
            // pgo-instr-use annotates branch weights from the merged profile, then optimises.
            // The profile path is communicated to the LLVM pass via the global LLVM cl option
            // `--pgo-test-profile-file` (the only stable mechanism exposed by the C API).
            crate::PgoMode::Use { path } => {
                // LLVMParseCommandLineOptions sets global LLVM cl:: options. We own the strings
                // for the lifetime of the call; they are only read inside the C function.
                let argv0 = CString::new("lin").unwrap();
                let flag = CString::new(format!("--pgo-test-profile-file={}", path)).unwrap();
                let argv: [*const std::os::raw::c_char; 2] = [argv0.as_ptr(), flag.as_ptr()];
                {
                    let _guard = LLVM_OPTIONS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    unsafe {
                        llvm_sys::support::LLVMParseCommandLineOptions(
                            2,
                            argv.as_ptr(),
                            std::ptr::null(),
                        );
                    }
                }
                format!("pgo-instr-use,default<O2>{IRCE_SUFFIX}")
            }
        };

        set_llvm_options();
        let options = PassBuilderOptions::create();
        use inkwell::context::AsContextRef;
        let ctx = self.module.get_context().as_ctx_ref();
        let previous = unsafe { (llvm_sys::core::LLVMContextGetDiagnosticHandler(ctx), llvm_sys::core::LLVMContextGetDiagnosticContext(ctx)) };
        if self.unroll_hint_used {
            PASS_ERRORS.lock().unwrap_or_else(|e| e.into_inner()).clear();
            unsafe { llvm_sys::core::LLVMContextSetDiagnosticHandler(ctx, Some(pass_diagnostic_handler), std::ptr::null_mut()) };
        }
        let run = |passes: &str| self.module.run_passes(passes, &machine, PassBuilderOptions::create()).map_err(|e| e.to_string());
        let result = if self.short_loops_used {
            run(pipeline.trim_end_matches(IRCE_SUFFIX)).and_then(|()| {
                self.exempt_short_loops_from_irce();
                run(&IRCE_SUFFIX[1..])
            })
        } else {
            self.module.run_passes(&pipeline, &machine, options).map_err(|e| e.to_string())
        };
        if self.unroll_hint_used {
            unsafe { llvm_sys::core::LLVMContextSetDiagnosticHandler(ctx, previous.0, previous.1) };
            let errors = std::mem::take(&mut *PASS_ERRORS.lock().unwrap_or_else(|e| e.into_inner()));
            if !errors.is_empty() {
                return Err(errors.join("\n"));
            }
        }
        result?;
        kept_headers::hoist_past_calls(&self.module, &machine, self.header_scope())?;
        reloaded_bounds::rewrite(self.module.get_context(), &self.module);
        Ok(())
    }

    pub fn emit_object_file(&self, output_path: &Path) -> Result<(), String> {
        prepare_emission();
        write_object(&self.module, output_path)
    }

    pub fn emit_llvm_ir(&self, output_path: &Path) -> Result<(), String> {
        self.module
            .print_to_file(output_path)
            .map_err(|e| e.to_string())
    }

    pub fn verify(&self) -> Result<(), String> {
        self.module.verify().map_err(|e| e.to_string())
    }

    /// Merge runtime bitcode into the user module so the O2 inliner can see
    /// runtime function bodies (BL.1). After linking, all runtime functions
    /// that still have definitions are demoted to `AvailableExternally` so they
    /// are never emitted into the object file — the linker step resolves them
    /// from `liblin_runtime.a` as usual. The inliner can still inline them;
    /// any surviving (non-inlined) call simply falls through to the archive copy.
    pub fn merge_runtime_bitcode(&self, bc_bytes: &[u8]) -> Result<(), String> {
        use inkwell::module::{Linkage, Module};

        // Build a MemoryBuffer that owns a copy of the bitcode.
        // We go via llvm_sys directly because inkwell's MemoryBuffer helpers
        // require the input to already end with a '\0' byte. The raw
        // LLVMCreateMemoryBufferWithMemoryRangeCopy takes the length explicitly
        // and appends its own null terminator — no caller-side null needed.
        let buf = unsafe {
            use llvm_sys::core::LLVMCreateMemoryBufferWithMemoryRangeCopy;
            use inkwell::memory_buffer::MemoryBuffer;
            use std::ffi::CString;

            let name = CString::new("lin_runtime_bc").unwrap();
            let raw = LLVMCreateMemoryBufferWithMemoryRangeCopy(
                bc_bytes.as_ptr() as *const libc::c_char,
                bc_bytes.len(),
                name.as_ptr(),
            );
            if raw.is_null() {
                return Err("LLVMCreateMemoryBufferWithMemoryRangeCopy failed".to_string());
            }
            // SAFETY: raw is a freshly-created, non-null buffer.
            MemoryBuffer::new(raw)
        };

        // Use LLVMParseBitcodeInContext2 (the non-deprecated API) instead of
        // inkwell's parse_bitcode_from_buffer which calls the deprecated
        // LLVMParseBitcodeInContext and may fail on newer LLVM builds.
        let rt_module = unsafe {
            use llvm_sys::bit_reader::LLVMParseBitcodeInContext2;
            use std::mem::MaybeUninit;

            // The parsed module must share the same context as self.module so
            // link_in_module can merge without a cross-context assertion.
            let ctx_raw = llvm_sys::core::LLVMGetModuleContext(self.module.as_mut_ptr());

            let mut out_module = MaybeUninit::uninit();
            let ok = LLVMParseBitcodeInContext2(
                ctx_raw,
                buf.as_mut_ptr(),
                out_module.as_mut_ptr(),
            );
            if ok != 0 {
                return Err("LLVMParseBitcodeInContext2 failed: bitcode may be from a different LLVM version than this build".to_string());
            }
            // SAFETY: ok == 0 means out_module is initialised.
            Module::new(out_module.assume_init())
        };

        // Strip debug info from the runtime module. We use it purely for
        // inlining — debug metadata for a declaration (after body-stripping)
        // causes a verifier error: "function declaration may only have a unique
        // !dbg attachment". Stripping the whole module is safe because the
        // archive's own debug info is still available for debuggers.
        unsafe {
            use llvm_sys::debuginfo::LLVMStripModuleDebugInfo;
            LLVMStripModuleDebugInfo(rt_module.as_mut_ptr());
        }

        // Classify each symbol in the runtime module for safe inlining:
        //
        // A `#[no_mangle]` public API function is safe to offer as
        // `AvailableExternally` (inline-eligible, not emitted in our .o) only if
        // its body contains NO Rust-stdlib or Rust-mangled callees. Functions
        // that call into `alloc::*`, `core::*`, or other Rust-stdlib symbols
        // would produce undefined references at C-link time if inlined, so we
        // leave those as declarations (External with no body).
        //
        // Rust-internal helpers (mangled names, Internal/Private linkage) are
        // set to `Internal` so they ARE emitted into our .o and are reachable by
        // any inlined callee that needs them. They are safe to duplicate: the
        // archive's copies are scoped `internal` per archive-object and don't
        // collide with ours.
        //
        // For globals, same rule: public exported globals → AvailableExternally;
        // Rust-internal statics → Internal.

        // Returns true if the name is a `#[no_mangle]` C-ABI symbol: plain
        // C identifier with no Rust name-mangling.
        let is_runtime_api_name = |name: &str| -> bool {
            !name.contains('$') && !name.starts_with("_ZN") && !name.starts_with("_R")
                && !name.starts_with("alloc_") // Rust alloc-internal constants
        };

        // Returns true if the function body contains any call/invoke to a
        // Rust-stdlib symbol (mangled or alloc_* names) that would be undefined
        // in a C-link context.
        let body_has_rust_stdlib_callee = |fv: inkwell::values::FunctionValue<'_>| -> bool {
            unsafe {
                use llvm_sys::core::*;
                use inkwell::values::AsValueRef;

                let mut bb = LLVMGetFirstBasicBlock(fv.as_value_ref());
                while !bb.is_null() {
                    let mut inst = LLVMGetFirstInstruction(bb);
                    while !inst.is_null() {
                        // Check call and invoke instructions.
                        let opcode = LLVMGetInstructionOpcode(inst);
                        // LLVMCall = 55, LLVMInvoke = 57 in LLVM 22
                        if opcode == llvm_sys::LLVMOpcode::LLVMCall
                            || opcode == llvm_sys::LLVMOpcode::LLVMInvoke
                        {
                            let callee = LLVMGetCalledValue(inst);
                            if !callee.is_null() {
                                let mut len = 0usize;
                                let ptr = LLVMGetValueName2(callee, &mut len as *mut usize);
                                if !ptr.is_null() && len > 0 {
                                    let bytes = std::slice::from_raw_parts(ptr as *const u8, len);
                                    if let Ok(s) = std::str::from_utf8(bytes) {
                                        // Rust stdlib: mangled names or alloc_* constants
                                        if s.starts_with("_ZN") || s.starts_with("_R")
                                            || s.starts_with("alloc_")
                                        {
                                            return true;
                                        }
                                    }
                                }
                            }
                        }
                        inst = LLVMGetNextInstruction(inst);
                    }
                    bb = LLVMGetNextBasicBlock(bb);
                }
                false
            }
        };

        // Strip a function down to a declaration by removing all its basic blocks.
        // LLVMRemoveBasicBlockFromParent detaches each BB from the function
        // without deleting it; the orphaned blocks live in the module allocator
        // and are freed when rt_module is consumed by link_in_module.
        // After stripping, count_basic_blocks()==0 → LLVM treats it as an
        // external declaration, which is safe to merge with the user module.
        let strip_body = |fv: inkwell::values::FunctionValue<'_>| {
            unsafe {
                use llvm_sys::core::*;
                use inkwell::values::AsValueRef;
                let mut bb = LLVMGetFirstBasicBlock(fv.as_value_ref());
                while !bb.is_null() {
                    let next = LLVMGetNextBasicBlock(bb);
                    LLVMRemoveBasicBlockFromParent(bb);
                    bb = next;
                }
            }
        };

        for f in rt_module.get_functions() {
            if f.count_basic_blocks() == 0 {
                continue; // already a declaration — leave as-is
            }
            let name = f.get_name().to_string_lossy().into_owned();
            if is_runtime_api_name(&name) && !body_has_rust_stdlib_callee(f) {
                // Clean public #[no_mangle] API: expose body for inlining.
                // AvailableExternally = body visible to the inliner, NOT emitted
                // in our .o (the canonical definition stays in liblin_runtime.a).
                f.set_linkage(Linkage::AvailableExternally);
            } else {
                // Dirty API (calls Rust stdlib) OR Rust-internal mangled helper:
                // strip body to a pure declaration. The body would either cause
                // a duplicate-symbol conflict (External-with-body) or reference
                // unresolvable Rust-stdlib symbols (Internal). As a declaration
                // the function is simply provided by the archive at link time.
                strip_body(f);
            }
        }
        for g in rt_module.get_globals() {
            if g.is_declaration() {
                continue;
            }
            let name = g.get_name().to_string_lossy().into_owned();
            if is_runtime_api_name(&name) {
                // Exported public global: fold/use for optimisation, not emitted.
                g.set_linkage(Linkage::AvailableExternally);
            } else {
                // Rust-internal static (e.g. `BOOL_CACHE`, `INT32_CACHE`):
                // set Internal so it IS emitted in our .o. Inlined API functions
                // reference these statics — they're `internal` in the archive
                // (not exported by name), so we must provide our own copy.
                // Duplicate-symbol conflicts can't occur because `internal`
                // globals are scoped per translation unit.
                g.set_linkage(Linkage::Internal);
            }
        }

        self.module.link_in_module(rt_module).map_err(|e| e.to_string())
    }

    // -------------------------------------------------------------------------
    // LLVM type mapping
    // -------------------------------------------------------------------------


















    // -------------------------------------------------------------------------
    // Function declaration (without body — used for forward refs)
    // -------------------------------------------------------------------------


    // -------------------------------------------------------------------------
    // Function body compilation
    // -------------------------------------------------------------------------



    // -------------------------------------------------------------------------
    // Statement compilation
    // -------------------------------------------------------------------------


    // -------------------------------------------------------------------------
    // Expression compilation
    // -------------------------------------------------------------------------


    // -------------------------------------------------------------------------
    // Literals
    // -------------------------------------------------------------------------




    // -------------------------------------------------------------------------
    // Variables
    // -------------------------------------------------------------------------



    // -------------------------------------------------------------------------
    // Binary operators
    // -------------------------------------------------------------------------









    // -------------------------------------------------------------------------
    // Numeric coercions (widening / narrowing)
    // -------------------------------------------------------------------------


    // -------------------------------------------------------------------------
    // Function calls
    // -------------------------------------------------------------------------













    // -------------------------------------------------------------------------
    // Intrinsic calls (runtime functions with known ABI)
    // -------------------------------------------------------------------------




    pub(crate) fn get_or_declare_fn(&self, name: &str, fn_type: inkwell::types::FunctionType<'ctx>) -> FunctionValue<'ctx> {
        if let Some(f) = self.module.get_function(name) {
            f
        } else {
            self.module.add_function(name, fn_type, None)
        }
    }

    // -------------------------------------------------------------------------
    // If / else
    // -------------------------------------------------------------------------


    // -------------------------------------------------------------------------
    // Closures
    // -------------------------------------------------------------------------


    // -------------------------------------------------------------------------
    // String interpolation
    // -------------------------------------------------------------------------







    // -------------------------------------------------------------------------
    // Arrays
    // -------------------------------------------------------------------------










    // -------------------------------------------------------------------------
    // Iteration
    // -------------------------------------------------------------------------













    // -------------------------------------------------------------------------
    // Index assignment (obj[key] = val, arr[i] = val)
    // -------------------------------------------------------------------------


    // -------------------------------------------------------------------------
    // Objects
    // -------------------------------------------------------------------------





    // -------------------------------------------------------------------------
    // Match / pattern matching
    // -------------------------------------------------------------------------





    // =========================================================================
    // LinIR-consuming codegen (Phase 3)
    // =========================================================================

    /// Create the `_ir_gv_{slot}` LLVM global backing a top-level `val`/`var` slot.
    ///
    /// These globals are inherently translation-unit-local: nothing references them by name
    /// across modules. Cross-module reads of an exported `val` go through a `__valref` wrapper
    /// FUNCTION (lower.rs), and an imported `var` is only read inside its own module's exported
    /// functions — never by the importer directly. Even though all modules share one LLVM module
    /// (and `_ir_gv_{slot}` names aren't module-prefixed, so two modules can both define slot N),
    /// each `compile_module_from_ir` call keeps its OWN `ir_global_vals` handle map and accesses
    /// the global by handle; LLVM auto-disambiguates the colliding names. So the slots are private
    /// to the defining TU regardless of linkage.
    ///
    /// `immutable` applies to the main module's top-level `val`s only: a lazily initialised global
    /// (an imported module's `val`/`var`, or an entry module an importer reads) is written inside its
    /// once-guarded init function and is never marked immutable. An imported `val` bound to a literal
    /// has no global at all (its wrappers return the constant, which LLVM folds into importers).
    ///
    /// `immutable` (a top-level `val`, single-store) → `Internal` linkage. Internal linkage lets
    /// LLVM GlobalOpt prove a single-store-of-a-constant global is itself constant and propagate
    /// it into readers (e.g. a literal divisor `val MOD = 2147483647i64` folds from a per-iteration
    /// `idiv` to a magic multiply-shift). A non-`immutable` top-level `var` keeps the previous
    /// (external/default) linkage: it is genuine mutable shared state, GlobalOpt would not fold a
    /// multi-store global anyway, and (crucially) the once-guarded var-init flag must NOT be folded
    /// to a constant or initialisers would never run. We therefore intern ONLY immutable vals.
    fn add_module_global(
        module: &inkwell::module::Module<'ctx>,
        llvm_ty: inkwell::types::BasicTypeEnum<'ctx>,
        slot: usize,
        immutable: bool,
        debug: bool,
    ) -> inkwell::values::GlobalValue<'ctx> {
        let g = module.add_global(llvm_ty, None, &format!("_ir_gv_{}", slot));
        g.set_initializer(&llvm_ty.const_zero());
        // In `--debug` builds keep `val` globals at DEFAULT (external) linkage so they remain named,
        // unfolded symbols the debugger can resolve and inspect. The Internal-linkage perf win
        // (constant-folding a single-store immutable global) would otherwise erase the symbol.
        if (immutable || !Self::is_init_flag_slot(slot)) && !debug {
            g.set_linkage(inkwell::module::Linkage::Internal);
        }
        g
    }

    /// Compile a `LinModule` (produced by `lin_ir::lower_module` + `elide_rc`) to LLVM IR.
    /// This is the sole compilation backend (the legacy TypedAST path has been removed).
    /// The reserved global slots of once-init "done" flags (`usize::MAX - 1 - statement index`, one per
    /// guarded top-level definition of any module). Real slots are small indices. The flag is stored
    /// with release and loaded with acquire ordering.
    fn is_init_flag_slot(slot: usize) -> bool {
        slot > usize::MAX - (1 << 24)
    }

    pub fn compile_module_from_ir(&mut self, module: &lir::LinModule) {
        use lir::{Instruction, Const, CallTarget, Terminator, HintMap};
        use data::index::{HintedMap, HintedMapValue};
        debug_assert!(
            {
                let mut seen = std::collections::HashSet::new();
                module.functions.iter().flat_map(|f| f.blocks.iter()).flat_map(|b| b.instructions.iter()).all(|i| match i {
                    Instruction::GlobalValSet { slot, immutable: true, .. } => seen.insert(*slot),
                    _ => true,
                })
            },
            "an immutable global slot is stored by more than one GlobalValSet"
        );
        self.keeping_headers = lin_ir::list_headers::keeping_functions(module, &|symbol| self.symbol_keeps_headers(symbol, module));
        for f in &module.functions {
            // Two records may share a name; the first registered is the one kept.
            let mut temps: Vec<_> = f.temp_types.iter().collect();
            temps.sort_unstable_by_key(|(t, _)| t.0);
            for (_, t) in temps {
                self.register_named_records(t, 0);
            }
        }
        use std::collections::HashMap as StdMap;

        // An async boundary catches a fault that unwound through this frame: the cleanup of each instruction that
        // can fault releases the references the frame still holds there.
        let unwind_sets = if self.uses_async && self.unwind_pads { Some(lin_ir::rc_exact::unwind_cleanup_sets(module)) } else { None };
        let trusted_sum_reads = lin_ir::array_form::trusted_sum_reads(module);
        self.unroll_hint = if self.ir_anon_prefix.is_empty() { lin_ir::unroll_hint::constant_trip_tail_loops(module) } else { Default::default() };
        self.range_loops = if self.ir_anon_prefix.is_empty() { lin_ir::unroll_hint::constant_trip_range_loops(module) } else { Default::default() };
        self.unroll_hint_used |= !self.unroll_hint.is_empty() || !self.range_loops.latches.is_empty();
        self.scan_loops = if self.ir_anon_prefix.is_empty() { lin_ir::unroll_hint::scan_tail_loops(module) } else { Default::default() };
        let guards = lin_ir::guard_inline::guards(module);
        // The search skips the loop's blocks, which coverage counts and a debugger steps through.
        self.arg_extremes = if self.coverage.is_none() && !self.debug { lin_ir::arg_extreme::find(module) } else { Default::default() };

        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let void_ty = self.context.void_type();

        // ---- Pass 1: pre-declare all LLVM functions (so cross-calls work) ----
        let mut ir_fn_to_llvm: StdMap<lir::FuncId, FunctionValue<'ctx>> = StdMap::new();
        // Exact emitted symbol name per FuncId, used by coverage to name its globals.
        let mut ir_fn_symbol: StdMap<lir::FuncId, String> = StdMap::new();
        let mut seen_fn_names: std::collections::HashSet<String> = std::collections::HashSet::new();
        for func in &module.functions {
            // Build LLVM function type from params/ret.
            let ret_ty = &func.ret_ty;
            let mut param_types: Vec<BasicMetadataTypeEnum> = Vec::new();
            for (_, ty) in &func.params {
                param_types.push(self.llvm_param_type(ty));
            }
            // The C entry point takes the command line.
            if func.id == lir::FuncId(0) && self.ir_anon_prefix.is_empty() {
                param_types = vec![i32_ty.into(), ptr_ty.into()];
            }
            let name = if func.name.as_deref() == Some("main") || func.name.is_none() {
                if func.id == lir::FuncId(0) && self.ir_anon_prefix.is_empty() { "main".to_string() }
                // Prefix anonymous functions with the module key when compiling an import, so
                // `__lin_fn_<id>` symbols don't collide with the main module's (or another
                // import's) identically-numbered anonymous functions.
                else { format!("{}__lin_fn_{}", self.ir_anon_prefix, func.id.0) }
            } else {
                func.name.clone().unwrap()
            };
            // Local closures are named after their binding, so two top-level functions that each
            // bind a local `k` collide on the symbol and the second silently reuses the first's
            // body (and boxed-ABI wrapper, which is named after the symbol). Keep them distinct.
            // Every module is compiled into one LLVM module, so a name another function already
            // has is only this function's if it was declared for it.
            let taken = self.module.get_function(&name).is_some_and(|f| {
                f.count_basic_blocks() > 0 || !self.forward_syms.contains(&name)
            });
            // An import's own symbols carry its prefix. A bare name is a local's binding, whose text can
            // be another module's symbol, one not yet declared here. The main module is compiled last
            // and defines the mocks of replaced exports under their symbols.
            let prefix = self.ir_anon_prefix.as_str();
            let squats = !prefix.is_empty()
                && func.name.as_deref().is_some_and(|n| !n.starts_with(prefix) && may_be_module_symbol(n));
            let name = if func.name.is_some() && (!seen_fn_names.insert(name.clone()) || taken || squats) {
                format!("{}{}__lin_dup_{}", self.ir_anon_prefix, name, func.id.0)
            } else {
                name
            };

            self.reading_params.extend(module.reading_params.iter().filter(|(f, _)| *f == func.id).map(|(_, i)| (name.clone(), *i)));

            let llvm_fn = if matches!(ret_ty, Type::Null | Type::Never) {
                let fn_ty = void_ty.fn_type(&param_types, false);
                if let Some(existing) = self.module.get_function(&name) { existing }
                else {
                    let f = self.module.add_function(&name, fn_ty, None);
                    // User-emitted Lin functions use value-based errors and never
                    // unwind, so `nounwind` is sound — EXCEPT when the program uses async,
                    // where a thunk fault unwinds through Lin frames (see
                    // `mark_user_fn_nounwind`). (Runtime `lin_*` decls are not marked — the
                    // Rust runtime is `panic = "unwind"`.)
                    self.mark_user_fn_nounwind(f);
                    // INT (E0.2): internal linkage lets the O2 inliner delete absorbed bodies
                    // and allows globaldce to remove dead functions. `main` must stay external
                    // (C runtime entry point). All other user functions are single-module and
                    // have no cross-object-file callers.
                    if name != "main" {
                        f.set_linkage(inkwell::module::Linkage::Internal);
                    }
                    f
                }
            } else if Self::returns_pair(ret_ty) && !func.boxed_return {
                let fn_ty = self.fb_struct_type().fn_type(&param_types, false);
                if let Some(existing) = self.module.get_function(&name) { existing }
                else {
                    let f = self.module.add_function(&name, fn_ty, None);
                    self.mark_user_fn_nounwind(f);
                    if name != "main" {
                        f.set_linkage(inkwell::module::Linkage::Internal);
                    }
                    f
                }
            } else if Self::flat_union_scalar_type(ret_ty).is_some() {
                // VA.1 CPR: scalar-nullable union return → flat `{ i1, i64 }` struct ABI.
                // No heap allocation at the return site; callers unpack in registers.
                let flat_ty = self.flat_union_struct_type();
                let fn_ty = flat_ty.fn_type(&param_types, false);
                self.flat_union_return_fns.insert(func.id);
                if let Some(existing) = self.module.get_function(&name) { existing }
                else {
                    let f = self.module.add_function(&name, fn_ty, None);
                    self.mark_user_fn_nounwind(f);
                    if name != "main" {
                        f.set_linkage(inkwell::module::Linkage::Internal);
                    }
                    f
                }
            } else {
                let ret_llvm = self.llvm_type(ret_ty);
                let fn_ty = ret_llvm.fn_type(&param_types, false);
                if let Some(existing) = self.module.get_function(&name) { existing }
                else {
                    let f = self.module.add_function(&name, fn_ty, None);
                    self.mark_user_fn_nounwind(f);
                    if name != "main" {
                        f.set_linkage(inkwell::module::Linkage::Internal);
                    }
                    f
                }
            };
            // PERF: mark small leaf user helpers `alwaysinline` so the O2 inliner cannot veto them
            // (sound only for leaves — see `maybe_mark_alwaysinline`).
            // Inlined, the parts of a long literal would be one long function again.
            if name.contains(lin_ir::split_literals::PART_PREFIX) {
                self.add_fn_attrs(llvm_fn, &["noinline", "optnone"]);
            } else if name.ends_with(lin_ir::lower::ONCE_SUFFIX) {
                self.add_fn_attrs(llvm_fn, &["noinline"]);
            } else {
                self.maybe_mark_alwaysinline(func, llvm_fn);
            }
            if self.unroll_hint.contains(&func.id)
                || self.unrolled.contains(&func.id)
                || self.range_loops.inline.contains(&func.id)
            {
                self.add_fn_attrs(llvm_fn, &["alwaysinline"]);
            }
            // A worker that is always inlined would follow its guard into every caller.
            if guards.get(&func.id).is_some_and(|worker| {
                !self.unroll_hint.contains(worker) && !self.unrolled.contains(worker) && !self.range_loops.inline.contains(worker)
            }) {
                self.guards.push(llvm_fn.get_name().to_string_lossy().into_owned());
            }
            // The check in front of a searched loop must not cost the function its place in its callers.
            if self.arg_extremes.get(&func.id).is_some_and(|v| v.iter().any(|s| matches!(s.site, lin_ir::arg_extreme::Site::Entry { .. }))) {
                self.add_fn_attrs(llvm_fn, &["inlinehint"]);
            }
            self.named_fns.insert(name.clone(), llvm_fn);
            // Nothing calls the C entry point, so LLVM may localise a module global that only `main` touches.
            if name == "main" {
                self.add_fn_attrs(llvm_fn, &["norecurse"]);
            }
            ir_fn_to_llvm.insert(func.id, llvm_fn);
            if self.keeping_headers.contains(&func.id) {
                let keeps = self.context.create_string_attribute(kept_headers::KEEPS_HEADERS, "");
                llvm_fn.add_attribute(inkwell::attributes::AttributeLoc::Function, keeps);
            }
            ir_fn_symbol.insert(func.id, name.clone());

            // DWARF (--debug): declare a DISubprogram for this function and attach it. Only for the
            // MAIN module (empty anon prefix) — that is the source registered in `debug_info`. The
            // function's declaration offset is the entry block's source span start (set by the
            // lowerer), else the first span-carrying instruction, else 0.
            if self.ir_anon_prefix.is_empty() {
                if let Some(di) = &mut self.debug_info {
                    let def_offset = func
                        .blocks
                        .first()
                        .and_then(|b| b.span.map(|s| s.start))
                        .or_else(|| {
                            func.blocks
                                .iter()
                                .flat_map(|b| b.instr_spans.iter())
                                .find_map(|s| s.map(|sp| sp.start))
                        })
                        .unwrap_or(0);
                    di.declare_function(self.context, func.id, llvm_fn, &name, def_offset);
                }
            }
        }

        // ---- Pass 1b: build default-argument descriptor globals ----
        // For each function with optional parameters, emit a static descriptor
        //   { i32 total, i32 required, [ptr; n] entries }
        // whose entries are boxed-ABI wrappers (env_ptr, args...) -> ptr of each arity's
        // entry function (adapters + the real fn). A closure value made from this function
        // points at the descriptor (closure offset 32) so an indirect under-arity call
        // dispatches to the right adapter. Cleared per module.
        self.cls_descriptors.clear();
        {
            let mut descriptors: Vec<_> = module.default_descriptors.iter().collect();
            descriptors.sort_by_key(|(fid, _)| fid.0);
            for (real_fid, desc) in descriptors {
                // The real function's declared Lin return type — used so each entry wrapper
                // boxes a raw Str/Array/Object return (otherwise the indirect caller unboxes a
                // raw pointer). All entries share the real function's return type.
                let real_ret_ty = module.function(*real_fid).map(|f| f.ret_ty.clone());
                let entry_ptrs: Vec<inkwell::values::BasicValueEnum<'ctx>> = desc.entries
                    .iter()
                    .filter_map(|fid| ir_fn_to_llvm.get(fid).copied().map(|f| (*fid, f)))
                    .map(|(fid, f)| {
                        // Each entry has its own arity/param types (the default-fill adapters take
                        // fewer params than the real fn). The boxed closure ABI passes every arg
                        // boxed, so the wrapper must unbox each to that entry's concrete param type.
                        // A local function with captures takes its env first, as do its adapters.
                        let is_closure = module.function(fid).is_some_and(|ef| ef.is_closure);
                        let entry_param_tys: Option<Vec<Type>> = module
                            .function(fid)
                            .map(|ef| ef.user_params().iter().map(|(_, t)| t.clone()).collect());
                        self.boxed_abi_wrapper_full(f, real_ret_ty.as_ref(), entry_param_tys.as_deref(), is_closure)
                            .as_global_value().as_pointer_value().into()
                    })
                    .collect();
                if entry_ptrs.len() != desc.entries.len() { continue; }
                let entries: Vec<PointerValue<'ctx>> = entry_ptrs.iter().map(|v| v.into_pointer_value()).collect();
                let name = format!("{}__lin_desc_{}", self.ir_anon_prefix, real_fid.0);
                let descriptor = self.default_descriptor(&name, desc.total, desc.required, &entries);
                self.cls_descriptors.insert(*real_fid, descriptor);
            }
        }

        // Module globals backing top-level non-function vals (GlobalValSet/Get), shared
        // across all functions so closures can read module-level vals.
        let mut ir_global_vals: StdMap<usize, inkwell::values::GlobalValue<'ctx>> = StdMap::new();

        // ---- Pass 2: compile each function body ----
        let copied = self.copied_functions.remove(&self.ir_anon_prefix).unwrap_or_default();
        let own_fault_source = self.fault_source.clone();
        let heap_effects = std::cell::OnceCell::new();
        for func in &module.functions {
            let llvm_fn = ir_fn_to_llvm[&func.id];
            self.fault_source = match copied.get(&func.id) {
                Some(origin) => self.import_fault_sources.get(origin).cloned(),
                None => own_fault_source.clone(),
            };
            // Rather than leave it unset, install a function-level fallback location (the
            // subprogram's line) before ANY instruction of this function is emitted (incl. the TCO
            // entry allocas): calls to the inlinable `alwaysinline` `lin_get_tag`/`lin_unbox_*`
            // definitions must carry a `!dbg` when the caller has a subprogram.
            self.set_fallback_debug_location(func.id);
            // VA.1 CPR: true when this function was declared with a flat `{ i1, i64 }` return type.
            let is_flat_union_fn = self.flat_union_return_fns.contains(&func.id);

            // Map BlockId → LLVM BasicBlock
            let ir_block_index: StdMap<lir::BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
            let mut tag_chain_interior: std::collections::HashSet<lir::BlockId> = std::collections::HashSet::new();
            let mut ir_block_to_llvm: StdMap<lir::BlockId, inkwell::basic_block::BasicBlock<'ctx>> = StdMap::new();
            for block in &func.blocks {
                let label = block.label.as_deref().unwrap_or("bb");
                let bb = self.context.append_basic_block(llvm_fn, label);
                ir_block_to_llvm.insert(block.id, bb);
            }

            // Map Temp → LLVM value (populated as we emit instructions)
            let mut temp_map: StdMap<lir::Temp, BasicValueEnum<'ctx>> = StdMap::new();
            let checked_anyval: std::collections::HashSet<lir::Temp> = func
                .blocks
                .iter()
                .flat_map(|blk| &blk.instructions)
                .filter_map(|ins| match ins {
                    Instruction::CallIntrinsic { intrinsic: lir::Intrinsic::CheckShape { .. }, args, .. } => args.first().copied(),
                    _ => None,
                })
                .collect();
            // Plain-`SumNode` temps defined by a `Coerce` that BUILDS a fresh node (its source is not
            // already a sum node: a record/map projected into the sum) versus an identity `Coerce` (the
            // source is a sum node / nullable sum node, so the result is the SAME pointer). Only the
            // former carries a +1 of its own that a `FreeBoxShell` of the temp may drop (#426).
            let mut fresh_sum_coerce: std::collections::HashSet<lir::Temp> = std::collections::HashSet::new();
            let mut identity_sum_coerce: std::collections::HashSet<lir::Temp> = std::collections::HashSet::new();
            for blk in &func.blocks {
                for ins in &blk.instructions {
                    if let Instruction::Coerce { dst, src, .. } = ins {
                        if func.repr_of(*dst).sumnode_sum_ty().is_some() {
                            if func.repr_of(*src).sumnode_sum_ty().is_some() || func.repr_of(*src).nullable_sumnode_sum_ty().is_some() {
                                identity_sum_coerce.insert(*dst);
                            } else {
                                fresh_sum_coerce.insert(*dst);
                            }
                        }
                    }
                }
            }
            // A packed sum node coerced to its own boxed sum type solely to be an element of an array
            // literal of that sum type is stored keep-packed (`TAG_SUMNODE`) instead of materialised to a
            // `LinMap`: the box is consumed only by the `MakeArray` move and its shell free.
            let kp_array_elem_coerce = lin_ir::array_form::keep_packed_literal_elems(func);
            let const_lists = Self::const_list_temps(module, func);
            // A string literal boxed only to be compared (`Coerce` of a literal to a union whose sole
            // uses are `==`/`!=` operands and `FreeBoxShell`) is never materialised: the compare is
            // done inline against the literal (`emit_tagged_eq_str_literal`) and the shell free is a
            // no-op (`temp_map` has no entry for it). Only temps whose EVERY compare partner is a
            // plain boxed union qualify; any other use keeps the box built once at its `Coerce`.
            // Maps boxed temp -> (literal temp, bytes).
            let mut lit_box_cmp: StdMap<lir::Temp, (lir::Temp, String)> = StdMap::new();
            let mut str_consts: StdMap<lir::Temp, String> = StdMap::new();
            {
                let mut cands: StdMap<lir::Temp, (lir::Temp, String)> = StdMap::new();
                for blk in &func.blocks {
                    for ins in &blk.instructions {
                        match ins {
                            Instruction::Const { dst, val: Const::Str(s) } => { str_consts.insert(*dst, s.clone()); }
                            Instruction::Coerce { dst, src, from_ty, to_ty } if from_ty.is_string_ish() && Self::is_union_type(to_ty) => {
                                if let Some(bytes) = str_consts.get(src) {
                                    cands.insert(*dst, (*src, bytes.clone()));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if !cands.is_empty() {
                    for blk in &func.blocks {
                        for ins in &blk.instructions {
                            if matches!(ins, Instruction::FreeBoxShell { .. }) {
                                continue;
                            }
                            if let Instruction::Binary { op: lin_parse::ast::BinOp::Eq | lin_parse::ast::BinOp::NotEq, lhs, rhs, .. } = ins {
                                match (cands.contains_key(lhs), cands.contains_key(rhs)) {
                                    (true, true) => {
                                        cands.remove(lhs);
                                        cands.remove(rhs);
                                    }
                                    (true, false) if !Self::plain_boxed_union_operand(func, *rhs) => { cands.remove(lhs); }
                                    (false, true) if !Self::plain_boxed_union_operand(func, *lhs) => { cands.remove(rhs); }
                                    _ => {}
                                }
                                continue;
                            }
                            let (uses, _) = lin_ir::liveness::instr_use_def(ins);
                            for u in uses {
                                cands.remove(&u);
                            }
                        }
                        for u in lin_ir::liveness::terminator_uses(&blk.terminator) {
                            cands.remove(&u);
                        }
                    }
                    lit_box_cmp = cands;
                }
            }
            // Substring-key fusion (substr_map_fuse pass): for each fused slice temp, store
            // the (data_ptr, key_len_i32) LLVM values produced inline from the source string,
            // skipping the actual lin_string_byte_slice heap allocation.
            let mut slice_byte_map: StdMap<lir::Temp, (BasicValueEnum<'ctx>, inkwell::values::IntValue<'ctx>)> = StdMap::new();
            let mut slice_checks: StdMap<lir::Temp, SliceCheck<'ctx>> = StdMap::new();
            let interp_scalar = intrinsics::interp_scalar_parts(func);
            let string_appends = string_append::plans(func, &interp_scalar);
            let appended: std::collections::HashSet<lir::Temp> =
                string_appends.values().flat_map(|p| p.members.iter().copied()).collect();
            let spread_reuses = spread_reuse::plans(func);
            let fresh = Self::fresh_containers(func);
            let record_reuses = spread_reuse::record_plans(func);
            // Temps rebound to a moved string for the rest of its block, with their old values.
            let mut moved_strings: Vec<(lir::Temp, BasicValueEnum<'ctx>)> = Vec::new();
            // Get-set fusion (getset_map_fuse pass): for each fused Index, stores the raw slot
            // pointer and `is_new` alloca produced by the upsert call at Index-emit time.
            // Used at IndexSet-emit time to write the new value directly into the already-located slot.
            // Key = Index.key temp, Value = (Index.dst, slot_ptr, is_new_alloca).
            // Cross-block case: Index.object and IndexSet.object may be different temps (two loads
            // of one global slot or cell); the IR pass has already validated soundness, so
            // matching on key_temp alone is sufficient.
            let mut upsert_slot_map: StdMap<lir::Temp, UpsertSlot<'ctx>> = StdMap::new();

            // Self-tail-call (TCO) support: if any block ends in TailCall, route params
            // through stack allocas so a tail call can update them and branch back to the
            // function's first IR block (the loop header) instead of recursing on the stack.
            let has_tail_call = func.blocks.iter().any(|b| matches!(b.terminator, Terminator::TailCall { .. }));
            let mut param_allocs: Vec<PointerValue<'ctx>> = Vec::new();
            // Per parameter slot the ownership pass drives (`func.tco_exact_slots`, PERFORMANCE.md § Ownership insertion): a bool slot that is
            // true exactly when the CURRENT value in `param_allocs[i]` is owned by the TCO loop, i.e. a back edge
            // stored a `fresh` argument (its own +1) into it. Parameters are borrowed, so the entry value is never
            // released here; nor is a parameter passed straight through. Every other slot holds a value nothing
            // reference-counts (a scalar, a non-class temp) and gets no flag. There are no alias guards: the pass
            // gives every consumed argument its own reference, so a loop-owned value is released unconditionally
            // (stage 9 item 9 deleted the pointer-comparison heuristic that guessed this for the lowerer's RC).
            let mut tco_owns: Vec<Option<PointerValue<'ctx>>> = Vec::new();
            let tco_env_offset = if func.is_closure { 1 } else { 0 };
            if has_tail_call {
                // Emit allocas + initial stores in a dedicated entry block that branches to
                // the first IR block (which becomes the loop header).
                let tco_entry = self.context.append_basic_block(llvm_fn, "tco_entry");
                // Move the new entry before the first IR block so it is the function entry.
                if let Some(first_ir_bb) = func.blocks.first().and_then(|b| ir_block_to_llvm.get(&b.id)) {
                    tco_entry.move_before(*first_ir_bb).ok();
                }
                self.builder.position_at_end(tco_entry);
                let bool_ty = self.context.bool_type();
                for (i, (_temp, ty)) in func.params.iter().enumerate() {
                    let llvm_ty = self.slot_type(ty);
                    let slot = self.builder.alloca(llvm_ty, "tco_param");
                    if let Some(pv) = llvm_fn.get_nth_param(i as u32) {
                        self.builder.store(slot, pv);
                    }
                    param_allocs.push(slot);
                    let exact = i.checked_sub(tco_env_offset).is_some_and(|u| func.tco_exact_slots.contains(&u));
                    if exact && (Self::tco_param_needs_release(ty) || Self::tco_slot_holds_heap_scalar_record(func, i - tco_env_offset, ty)) {
                        let owns = self.builder.alloca(bool_ty, "tco_owns");
                        self.builder.store(owns, bool_ty.const_zero());
                        tco_owns.push(Some(owns));
                    } else {
                        tco_owns.push(None);
                    }
                }
                for spec in self.arg_extremes.get(&func.id).cloned().unwrap_or_default() {
                    let lin_ir::arg_extreme::Site::Entry { counter, best } = spec.site else { continue };
                    let int_ty = |i: usize| self.slot_type(&func.params[i].1).into_int_type();
                    let (counter_ty, best_ty) = (int_ty(counter), int_ty(best));
                    let c0 = self.builder.load(counter_ty, param_allocs[counter], "arg_c0").into_int_value();
                    let b0 = self.builder.load(best_ty, param_allocs[best], "arg_b0").into_int_value();
                    let param = |cg: &mut Self, source: &lin_ir::arg_extreme::Source| -> BasicValueEnum<'ctx> {
                        let lin_ir::arg_extreme::Source::Param(k) = source else {
                            unreachable!("a tail-recursive loop's invariant is a parameter or a global: {source:?}")
                        };
                        cg.builder.load(cg.slot_type(&func.params[*k].1), param_allocs[*k], "arg_param")
                    };
                    let (c, b) = self.emit_arg_extreme_guard(&spec, c0, b0, &param, &mut ir_global_vals);
                    for (slot, ty, v) in [(counter, counter_ty, c), (best, best_ty, b)] {
                        let v = self.builder.build_int_truncate_or_bit_cast(v, ty, "arg_state").unwrap();
                        self.builder.store(param_allocs[slot], v);
                    }
                }
                if let Some(first_ir_bb) = func.blocks.first().and_then(|b| ir_block_to_llvm.get(&b.id)) {
                    self.builder.unconditional_branch(*first_ir_bb);
                }
            }

            // Pre-load params into temp_map. With TCO, params are loaded from their allocas
            // at the top of the loop-header block so each iteration sees the updated values.
            if has_tail_call {
                if let Some(first_ir_bb) = func.blocks.first().and_then(|b| ir_block_to_llvm.get(&b.id)) {
                    self.builder.position_at_end(*first_ir_bb);
                    for (i, (temp, ty)) in func.params.iter().enumerate() {
                        let llvm_ty = self.slot_type(ty);
                        let loaded = self.builder.load(llvm_ty, param_allocs[i], "tco_pload");
                        temp_map.insert(*temp, loaded);
                    }
                }
            } else {
                for (i, (temp, _ty)) in func.params.iter().enumerate() {
                    if let Some(param_val) = llvm_fn.get_nth_param(i as u32) {
                        temp_map.insert(*temp, param_val);
                    }
                }
            }

            // Pending phi nodes to backpatch after all blocks are compiled, so that
            // back-edge incoming values (e.g. a loop's `i+1`, defined in a block emitted
            // after the header) are available in temp_map when we wire up the edges.
            let mut pending_phis: Vec<(inkwell::values::PhiValue<'ctx>, Vec<(lir::Temp, lir::BlockId)>)> = Vec::new();
            // Incoming values that replace a loop header phi's own: `(phi temp, predecessor, value)`.
            let mut arg_extreme_incomings: Vec<(lir::Temp, lir::BlockId, BasicValueEnum<'ctx>)> = Vec::new();
            // A pair-typed IR phi, split into its tag and payload phis (`flat_nullable`: the `{ i1, i64 }` pair).
            let mut pending_pair_phis: Vec<(inkwell::values::PhiValue<'ctx>, inkwell::values::PhiValue<'ctx>, bool, Vec<(lir::Temp, lir::BlockId)>)> = Vec::new();

            // The LLVM block an IR block's control flow actually EXITS from. Some
            // instructions (HasPattern, ArrayLenCheck) emit internal branches and leave the
            // builder in a fresh block; the IR block's terminator and any phi that names this
            // IR block as a predecessor must use that exit block, not the entry block.
            let mut ir_block_exit: StdMap<lir::BlockId, inkwell::basic_block::BasicBlock<'ctx>> = StdMap::new();
            let mut hint_lists = hint_chain::HintLists::default();

            // ---- Coverage: assign one profile counter per span-carrying block ----
            // `block_counter` maps each instrumented block to its counter index; `profc` is
            // the `[n x i64]` counter array global (None when this function has no regions
            // or coverage is off). Only the main module + tracked (non-stdlib) imports are
            // instrumented (`current_source` is None otherwise).
            let mut block_counter: StdMap<lir::BlockId, u32> = StdMap::new();
            let mut profc: Option<inkwell::values::GlobalValue<'ctx>> = None;
            if self.coverage.is_some() {
                // A kept GENERIC ORIGINAL (`<T>(x:T):T`, signature still mentions a TypeVar) is a
                // type-erased shadow of the same source lines its monomorphized specializations
                // cover, and in the fully-specialized common case it is never called. Emitting its
                // (always-zero) regions would double-count the generic definition's lines and force
                // them to 0%. Skip it; the specialization (attributed via `coverage_origin`) carries
                // the real, executed coverage for those lines.
                let is_generic_original = func.coverage_origin.is_none()
                    && (type_mentions_typevar(&func.ret_ty)
                        || func.params.iter().any(|(_, t)| type_mentions_typevar(t)));
                // A cross-module specialization's block spans index into its ORIGIN module's source,
                // not the module currently being compiled. Attribute its regions to that file.
                let origin_file_idx = func
                    .coverage_origin
                    .as_ref()
                    .and_then(|p| self.cov_import_file_idx.get(p).copied());
                let region_file = origin_file_idx.or_else(|| self.current_source.as_ref().map(|(i, _)| *i));
                if let (false, Some(file_idx)) = (is_generic_original, region_file) {
                    let mut regions: Vec<coverage::Region> = Vec::new();
                    let mut next_counter = 0u32;
                    for block in &func.blocks {
                        if let Some(span) = block.span {
                            let counter = next_counter;
                            next_counter += 1;
                            block_counter.insert(block.id, counter);
                            let cov = self.coverage.as_ref().unwrap();
                            let (start_line, start_col) =
                                cov.offset_to_line_col_in(file_idx as usize, span.start);
                            let (end_line, end_col) =
                                cov.offset_to_line_col_in(file_idx as usize, span.end);
                            regions.push(coverage::Region {
                                counter,
                                start_line,
                                start_col,
                                end_line,
                                end_col,
                            });
                        }
                    }
                    if !regions.is_empty() {
                        let name = ir_fn_symbol[&func.id].clone();
                        let info = coverage::FnCovInfo { name, file_idx, regions };
                        // GlobalValue is Copy; collect into a local so we don't hold a
                        // &mut self.coverage borrow across the self.builder calls below.
                        profc = self.coverage.as_mut().unwrap().emit_function_globals(
                            self.context,
                            &self.module,
                            info,
                        );
                    }
                }
            }

            // Compile each block
            // Re-apply the fallback: a prologue path above may have cleared the location, and the
            // first block's calls to the inlinable helpers need a `!dbg`.
            self.set_fallback_debug_location(func.id);
            let tested = anyval_tested_in_block(func);
            self.scratch_candidates = lin_ir::elem_scratch::elem_scratch_temps(func);
            self.scratch_borrowed = if self.scratch_candidates.is_empty() {
                Default::default()
            } else {
                let effects = heap_effects.get_or_init(|| lin_ir::elem_scratch::HeapEffects::of(module));
                lin_ir::elem_scratch::borrowed_elem_temps(func, &self.scratch_candidates, effects)
            };
            self.tag_only_reads = lin_ir::elem_scratch::tag_only_elem_temps(func, &self.scratch_candidates);
            self.built_records = built_records(func);
            // Its release has nothing to drop.
            self.scratch_borrowed.extend(self.tag_only_reads.iter().copied());
            self.record_owners.clear();
            self.borrowed_records = if func.blocks.iter().any(|b| b.instructions.iter().any(|i| matches!(i, Instruction::Index { obj_ty: Type::Array(_), result_ty: Type::Object { .. }, .. }))) {
                let effects = heap_effects.get_or_init(|| lin_ir::elem_scratch::HeapEffects::of(module));
                lin_ir::elem_scratch::borrowed_record_reads(func, effects)
            } else {
                Default::default()
            };
            // A join's values are stack-held or not as a whole, known before any of them is emitted.
            self.scratch_temps = lin_ir::elem_scratch::join_scratch_temps(func);
            self.scratch_candidates.extend(self.scratch_temps.iter().copied());
            self.exclusive_shells = lin_ir::dps::exclusive_shells(func);
            let statically_typed = boxed_temps_of_static_type(func);
            let mut unwind_pads: Vec<UnwindPad<'ctx>> = Vec::new();
            self.unwind_owner = Some(llvm_fn);
            // A tail call that stores a fresh argument makes its parameter slot own a reference that only the
            // function's exits and cleanup blocks release.
            let tco_slot_may_own = func.blocks.iter().any(|b| {
                matches!(&b.terminator, Terminator::TailCall { fresh, .. } if fresh.iter().any(|i| tco_owns.get(*i + tco_env_offset).copied().flatten().is_some()))
            });
            // A phi of by-value temps (`Repr::Copy`) is a copy through staging storage: each predecessor
            // writes its incoming value there before it branches, and the phi copies it into its own
            // storage. Staging is read only on arrival, so a write on an edge not taken is harmless and
            // phis that read each other cannot clobber one another.
            let mut copy_phi_edges: StdMap<lir::BlockId, Vec<(lir::Temp, lir::Temp)>> = StdMap::new();
            for blk in &func.blocks {
                for ins in &blk.instructions {
                    if let Instruction::Phi { dst, incomings, .. } = ins {
                        if func.is_copy_temp(*dst) {
                            for (t, pred) in incomings {
                                copy_phi_edges.entry(*pred).or_default().push((*dst, *t));
                            }
                        }
                    }
                }
            }
            let mut copy_stage: StdMap<lir::Temp, PointerValue<'ctx>> = StdMap::new();
            let mut copy_phis_pending: Vec<lir::Temp> = Vec::new();
            let mut tco_copy_in: StdMap<usize, PointerValue<'ctx>> = StdMap::new();
            let mut copy_skip = 0usize;
            let copy_use_counts: StdMap<lir::Temp, usize> = if func.repr.iter().any(|r| r.is_copy()) { Self::temp_use_counts(func) } else { StdMap::new() };
            let bignum = if self.bignum_fuse { lin_ir::bignum_fuse::plan(func) } else { Default::default() };
            self.counted_writes = None;
            for block in &func.blocks {
                let bb = ir_block_to_llvm[&block.id];
                self.builder.position_at_end(bb);
                temp_map.extend(moved_strings.drain(..));

                if func.id == lir::FuncId(0) && self.ir_anon_prefix.is_empty() && block.id == func.blocks[0].id {
                    let init = self.get_or_declare_fn("lin_args_init", void_ty.fn_type(&[i32_ty.into(), ptr_ty.into()], false));
                    let params: Vec<_> = llvm_fn.get_params().into_iter().map(|p| p.into()).collect();
                    self.builder.build_call(init, &params, "").unwrap();
                }

                if self.seal_globals
                    && func.id == lir::FuncId(0)
                    && self.ir_anon_prefix.is_empty()
                    && block.id == func.blocks[0].id
                {
                    let enable_fn = self.get_or_declare_fn("lin_enable_store_sealing", void_ty.fn_type(&[], false));
                    self.builder.build_call(enable_fn, &[], "").unwrap();
                }

                // Coverage: increment this block's counter on entry.
                if let (Some(profc), Some(&k)) = (profc, block_counter.get(&block.id)) {
                    let counter_arr_ty = i64_ty.array_type(block_counter.len() as u32);
                    let gep = unsafe {
                        self.builder.in_bounds_gep(
                            counter_arr_ty,
                            profc.as_pointer_value(),
                            &[i64_ty.const_zero(), i64_ty.const_int(k as u64, false)],
                            "covctr_ptr",
                        )
                    };
                    let cur = self.builder.load(i64_ty, gep, "covctr").into_int_value();
                    let inc = self.builder.int_add(cur, i64_ty.const_int(1, false), "covctr_inc");
                    self.builder.store(gep, inc);
                }

                for (instr_idx, instr) in block.instructions.iter().enumerate() {
                    builder_ext::set_unwind_site(None);
                    self.unwind_items.clear();
                    self.unwind_before_consume.clear();
                    // A tail-call slot the loop owns is released by every cleanup block, so an instruction of such a
                    // function has one even when it holds nothing else.
                    let no_releases = Vec::new();
                    let held = unwind_sets.as_ref().and_then(|m| m.get(&(func.id, block.id, instr_idx)).or_else(|| tco_slot_may_own.then_some(&no_releases)));
                    if let Some(releases) = held {
                        let items: Vec<UnwindItem<'ctx>> = releases
                            .iter()
                            .filter_map(|r| {
                                let v = *self.record_owners.get(&r.temp).or_else(|| temp_map.get(&r.temp))?;
                                let repr = func.repr_of(r.temp).clone();
                                let owned = v.is_pointer_value()
                                    && !v.into_pointer_value().is_const()
                                    && !slice_byte_map.contains_key(&r.temp)
                                    && (!r.shell || matches!(repr, lin_ir::repr::Repr::Boxed(_) | lin_ir::repr::Repr::Unknown));
                                let release_fn = r.strbuf.then(|| self.get_or_declare_fn("lin_strbuf_free", self.context.void_type().fn_type(&[ptr_ty.into()], false)));
                                let scratch = self.scratch_temps.contains(&r.temp);
                                let release_fn = match (scratch, self.scratch_borrowed.contains(&r.temp)) {
                                    (true, true) => Some(self.tagged_drop_borrowed_fn()),
                                    (true, false) => Some(self.tagged_drop_payload_fn()),
                                    (false, _) => release_fn,
                                };
                                (owned && !(scratch && r.shell)).then(|| (r.before_consume, UnwindItem { val: v, release_fn, ty: r.ty.clone(), repr, count: r.count, shell: r.shell, cell: r.cell }))
                            })
                            .collect::<Vec<_>>()
                            .into_iter()
                            .filter_map(|(before, item)| if before { self.unwind_before_consume.push(item); None } else { Some(item) })
                            .collect();
                        if !items.is_empty() || tco_slot_may_own {
                            let key: Vec<(usize, u32, bool, Option<bool>)> = items.iter().map(|i| (inkwell::values::AsValueRef::as_value_ref(&i.val) as usize, i.count, i.shell, i.cell)).collect();
                            let at = match unwind_pads.iter().position(|p| p.key == key) {
                                Some(i) => i,
                                None => {
                                    let block = self.context.append_basic_block(llvm_fn, "unwind");
                                    unwind_pads.push(UnwindPad { key, block, used: std::rc::Rc::new(std::cell::Cell::new(false)), items });
                                    unwind_pads.len() - 1
                                }
                            };
                            let pad = &unwind_pads[at];
                            builder_ext::set_unwind_site(Some((pad.block, llvm_fn, pad.used.clone())));
                            self.unwind_items = pad.items.clone();
                        }
                    }
                    // DWARF (--debug): attach this instruction's source line. The lowerer stamped a
                    // span per instruction in `instr_spans` (parallel to `instructions`); convert it
                    // to a DILocation scoped to this function's subprogram and set it as current so
                    // the machine instructions emitted below map back to the `.lin` line. No-op for
                    // non-debug builds (debug_info is None) or instructions without a span.
                    self.fault_span = match block.instr_spans.get(instr_idx) {
                        Some(Some(span)) if func.coverage_origin.is_none() => Some((llvm_fn, *span)),
                        _ => None,
                    };
                    if let Some(di) = &self.debug_info {
                        if let Some(Some(span)) = block.instr_spans.get(instr_idx) {
                            if let Some(loc) = di.location_for(self.context, func.id, span.start) {
                                self.set_dbg_loc(loc);
                            }
                        }
                    }
                    if copy_skip > 0 {
                        copy_skip -= 1;
                        continue;
                    }
                    if !copy_phis_pending.is_empty() && !matches!(instr, Instruction::Phi { .. }) {
                        self.copy_phis_arrive(func, &mut copy_phis_pending, &copy_stage, &temp_map);
                    }
                    if bignum.skip.contains(&(block.id, instr_idx)) {
                        continue;
                    }
                    if let Some(rewrite) = bignum.rewrite.get(&(block.id, instr_idx)) {
                        let Instruction::Call { dst, .. } = instr else { unreachable!("bignum_fuse rewrites calls") };
                        let result = self.compile_bignum_rewrite(rewrite, &temp_map);
                        temp_map.insert(*dst, result);
                        continue;
                    }
                    self.stamp_dynamic_stores(instr, &fresh, &func.temp_types, &temp_map);
                    match instr {
                        Instruction::Const { dst, val } => {
                            let llvm_val = match val {
                                Const::Int(v, ty) => self.compile_int_lit(*v, ty),
                                Const::Float(v, ty) => self.compile_float_lit(*v, ty),
                                Const::Bool(b) => self.context.bool_type().const_int(*b as u64, false).into(),
                                Const::Null => {
                                    if func.repr_of(*dst).is_flat_nullable() {
                                        self.flat_union_null_value().into()
                                    } else {
                                        ptr_ty.const_null().into()
                                    }
                                }
                                Const::Str(s) => self.compile_string_lit(s),
                            };
                            temp_map.insert(*dst, llvm_val);
                        }
                        Instruction::Copy { dst, src } => {
                            if let Some(&v) = temp_map.get(src) {
                                temp_map.insert(*dst, v);
                            }
                        }
                        Instruction::Phi { dst, .. } if func.is_copy_temp(*dst) => {
                            let layout = func.repr_of(*dst).copy_layout().cloned().unwrap();
                            let storage = self.copy_storage(&layout, llvm_fn);
                            temp_map.insert(*dst, storage.into());
                            if !copy_stage.contains_key(dst) {
                                let stage = self.copy_storage(&layout, llvm_fn);
                                copy_stage.insert(*dst, stage);
                            }
                            copy_phis_pending.push(*dst);
                        }
                        Instruction::CopyInto { dest, src, .. } => {
                            let layout = func.repr_of(*dest).copy_layout().cloned().expect("CopyInto a temp that is not by-value");
                            let from = temp_map.get(src).unwrap_or_else(|| panic!("CopyInto: undefined source temp {src:?}")).into_pointer_value();
                            let to = temp_map.get(dest).unwrap_or_else(|| panic!("CopyInto: undefined destination temp {dest:?}")).into_pointer_value();
                            let payload = self.copy_load(&layout, from);
                            self.copy_store(&layout, to, &payload);
                        }
                        Instruction::CopyOut { dst, src, .. } => {
                            let layout = func.repr_of(*dst).copy_layout().cloned().expect("CopyOut into a temp that is not by-value");
                            let from = temp_map.get(src).unwrap_or_else(|| panic!("CopyOut: undefined source temp {src:?}")).into_pointer_value();
                            let payload = self.copy_load(&layout, from);
                            let storage = self.copy_storage(&layout, llvm_fn);
                            self.copy_store(&layout, storage, &payload);
                            temp_map.insert(*dst, storage.into());
                        }
                        Instruction::Phi { dst, ty, incomings } => {
                            // Create the phi now so its result is available to later
                            // instructions, but defer wiring the incoming edges until all
                            // blocks are compiled (a back-edge value may be defined later).
                            let phi_ty: inkwell::types::BasicTypeEnum<'ctx> =
                                if func.repr_of(*dst).is_flat_box() {
                                    self.fb_struct_type().into()
                                } else if func.repr_of(*dst).is_flat_nullable() {
                                    self.flat_union_struct_type().into()
                                } else {
                                    self.llvm_type(ty)
                                };
                            // Phis stay grouped at the head of the block: a pair's fields are
                            // rebuilt into its struct right after them.
                            let bb = self.builder.get_insert_block().unwrap();
                            let mut after_phis = bb.get_first_instruction();
                            while let Some(i) = after_phis {
                                if i.get_opcode() != inkwell::values::InstructionOpcode::Phi {
                                    break;
                                }
                                after_phis = i.get_next_instruction();
                            }
                            if let Some(i) = after_phis {
                                self.builder.position_before(&i);
                            }
                            if let inkwell::types::BasicTypeEnum::StructType(pair_ty) = phi_ty {
                                // A pair merges as two scalar phis. LLVM does not if-convert a
                                // branch whose join is a first-class aggregate phi.
                                let tag = self.builder.phi(pair_ty.get_field_type_at_index(0).unwrap(), "ir_phi_tag");
                                let payload = self.builder.phi(pair_ty.get_field_type_at_index(1).unwrap(), "ir_phi_payload");
                                self.builder.position_at_end(bb);
                                let s0 = self.builder.insert_value(pair_ty.get_undef(), tag.as_basic_value(), 0, "ir_phi_p0").into_struct_value();
                                let pair = self.builder.insert_value(s0, payload.as_basic_value(), 1, "ir_phi_pair").into_struct_value();
                                temp_map.insert(*dst, pair.into());
                                pending_pair_phis.push((tag, payload, func.repr_of(*dst).is_flat_nullable(), incomings.clone()));
                            } else {
                                let phi = self.builder.phi(phi_ty, "ir_phi");
                                self.builder.position_at_end(bb);
                                temp_map.insert(*dst, phi.as_basic_value());
                                pending_phis.push((phi, incomings.clone()));
                            }
                        }
                        Instruction::Binary { dst, op, lhs, rhs, operand_ty, ty } => {
                            if matches!(op, lin_parse::ast::BinOp::Eq | lin_parse::ast::BinOp::NotEq) {
                                let lit = lit_box_cmp.get(rhs).map(|l| (*lhs, l)).or_else(|| lit_box_cmp.get(lhs).map(|l| (*rhs, l)));
                                if let Some((other, (lit_t, bytes))) = lit {
                                    let ov = *temp_map.get(&other).unwrap_or_else(|| panic!("Binary: undefined operand temp {other:?}"));
                                    let lit_v = *temp_map.get(lit_t).unwrap_or_else(|| panic!("Binary: undefined literal temp {lit_t:?}"));
                                    assert!(ov.is_pointer_value() && lit_v.is_pointer_value(), "literal compare candidate with a non-pointer operand");
                                    let eq = self.emit_tagged_eq_str_literal(ov.into_pointer_value(), lit_v.into_pointer_value(), bytes.as_bytes());
                                    let res = if matches!(op, lin_parse::ast::BinOp::NotEq) { self.builder.not(eq, "ir_tlne") } else { eq };
                                    temp_map.insert(*dst, res.into());
                                    continue;
                                }
                            }
                            let mut lv = *temp_map.get(lhs).unwrap_or_else(|| panic!("Binary: undefined lhs temp {lhs:?}"));
                            let mut rv = *temp_map.get(rhs).unwrap_or_else(|| panic!("Binary: undefined rhs temp {rhs:?}"));
                            // A flat `Scalar | Null` operand is only proven flat when compared with
                            // `null`: the answer is its `is_null` field.
                            if matches!(op, lin_parse::ast::BinOp::Eq | lin_parse::ast::BinOp::NotEq) {
                                let l_null = matches!(func.temp_types.get(lhs), Some(Type::Null));
                                let r_null = matches!(func.temp_types.get(rhs), Some(Type::Null));
                                let flat_operand = if lv.is_struct_value() && r_null { Some(lv) }
                                    else if rv.is_struct_value() && l_null { Some(rv) } else { None };
                                if let Some(fv) = flat_operand {
                                    let is_null = self.builder.extract_value(fv.into_struct_value(), 0, "fu_eqnull").into_int_value();
                                    let res = if matches!(op, lin_parse::ast::BinOp::NotEq) { self.builder.not(is_null, "fu_nenull") } else { is_null };
                                    temp_map.insert(*dst, res.into());
                                    continue;
                                }
                            }
                            debug_assert!(!lv.is_struct_value() && !rv.is_struct_value(), "flat nullable operand reached a Binary that is not a null comparison");
                            let rty = func.temp_types.get(rhs).cloned().unwrap_or(Type::Null);
                            // UNBOXED SUM TYPE (unboxed-sumtype Stage 1): `==`/`!=` over SumNode
                            // operands MATERIALIZES each to a boxed `LinObject` (order-independent
                            // structural object equality via `lin_tagged_eq`), matching the boxed
                            // golden semantics. A raw SumNode-pointer compare would test identity, not
                            // value. Other ops never apply to a whole sum value (checker-rejected).
                            if matches!(op, lin_parse::ast::BinOp::Eq | lin_parse::ast::BinOp::NotEq) {
                                let lrepr = func.repr_of(*lhs);
                                let rrepr = func.repr_of(*rhs);
                                // PERFORMANCE.md § Nullable sums NullableSumNode operand (a raw `*SumNode` or null). Against
                                // `null` the answer is a pointer-null test; otherwise box each sum-ish
                                // side to a fresh +1 TaggedVal (null box / materialized map), compare
                                // with `lin_tagged_eq`, and release the fresh boxes.
                                let l_ns = lrepr.nullable_sumnode_sum_ty().cloned();
                                let r_ns = rrepr.nullable_sumnode_sum_ty().cloned();
                                // A plain SumNode operand takes the same path (its materialized box is a
                                // fresh +1 released after the compare — the generic union arm below
                                // leaked it, one tree per `==`).
                                let l_sn = lrepr.sumnode_sum_ty().is_some() && lv.is_pointer_value();
                                let r_sn = rrepr.sumnode_sum_ty().is_some() && rv.is_pointer_value();
                                // Both operands the SAME sum type: compare the nodes in place with the
                                // generated per-type equality function (no materialised maps).
                                {
                                    let l_sum = l_ns.clone().or_else(|| lrepr.sumnode_sum_ty().cloned());
                                    let r_sum = r_ns.clone().or_else(|| rrepr.sumnode_sum_ty().cloned());
                                    if let (Some(ls), Some(rs)) = (l_sum, r_sum) {
                                        if ls.layout_eq(&rs) && lv.is_pointer_value() && rv.is_pointer_value() && Self::sum_eq_supported(&ls) {
                                            let eq = if l_ns.is_some() || r_ns.is_some() {
                                                self.emit_nullable_sum_eq_call(&ls, lv, rv)
                                            } else {
                                                self.emit_sum_eq_call(&ls, lv, rv)
                                            };
                                            let res = if matches!(op, lin_parse::ast::BinOp::NotEq) {
                                                self.builder.not(eq, "sum_ne")
                                            } else { eq };
                                            temp_map.insert(*dst, res.into());
                                            continue;
                                        }
                                    }
                                }
                                if (l_ns.is_some() && lv.is_pointer_value()) || (r_ns.is_some() && rv.is_pointer_value()) || l_sn || r_sn {
                                    let lhs_null_ty = matches!(func.temp_types.get(lhs), Some(Type::Null));
                                    let rhs_null_ty = matches!(&rty, Type::Null);
                                    let null_side = if l_ns.is_some() && rhs_null_ty { Some(lv) }
                                        else if r_ns.is_some() && lhs_null_ty { Some(rv) } else { None };
                                    if let Some(pv) = null_side.filter(|v| v.is_pointer_value()) {
                                        let pi = self.builder.ptr_to_int(pv.into_pointer_value(), i64_ty, "ns_eq_p2i");
                                        let is_null = self.builder.int_compare(
                                            inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "ns_eq_isnull");
                                        let res = if matches!(op, lin_parse::ast::BinOp::NotEq) {
                                            self.builder.not(is_null, "ns_ne")
                                        } else { is_null };
                                        temp_map.insert(*dst, res.into());
                                        continue;
                                    }
                                    // Box one side: returns (box, fully_owned, shell_only).
                                    let box_side = |this: &mut Self, v: BasicValueEnum<'ctx>, ns: &Option<Type>, r: &lin_ir::repr::Repr, ty: &Type| -> (BasicValueEnum<'ctx>, bool, bool) {
                                        if let (Some(s), true) = (ns, v.is_pointer_value()) {
                                            return (this.box_nullable_sumnode(v.into_pointer_value(), s, llvm_fn), true, false);
                                        }
                                        if let (Some(s), true) = (r.sumnode_sum_ty(), v.is_pointer_value()) {
                                            let s = s.clone();
                                            let obj = this.sumnode_materialize_to_object(v, &s, llvm_fn);
                                            return (this.box_map_of(obj), true, false);
                                        }
                                        if r.nullable_record_fields().is_some() && v.is_pointer_value() {
                                            return (this.box_nullable_record(v.into_pointer_value(), llvm_fn), true, false);
                                        }
                                        if Self::is_union_type(ty) {
                                            return (v, false, false);
                                        }
                                        // A sealed record side (`e == n`, `n: Num`) is MATERIALIZED to a
                                        // fresh map box: release it fully, not just the shell.
                                        if Self::box_value_yields_fresh_owned(ty) {
                                            return (this.box_value(v, ty), true, false);
                                        }
                                        (this.box_value(v, ty), false, true)
                                    };
                                    let (lb, l_own, l_shell) = box_side(self, lv, &l_ns, &lrepr, operand_ty);
                                    let (rb, r_own, r_shell) = box_side(self, rv, &r_ns, &rrepr, &rty);
                                    let i8_ty = self.context.i8_type();
                                    let eq_fn = self.get_or_declare_fn("lin_tagged_eq",
                                        i8_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                                    let eq_u8 = self.builder.call(eq_fn, &[lb.into(), rb.into()], "ns_teq")
                                        .try_as_basic_value().unwrap_basic().into_int_value();
                                    let eq = self.builder.int_truncate(eq_u8, self.context.bool_type(), "ns_teq_b");
                                    let free_shell = self.get_or_declare_fn("lin_tagged_free_box",
                                        self.context.void_type().fn_type(&[ptr_ty.into()], false));
                                    for (b, own, shell) in [(lb, l_own, l_shell), (rb, r_own, r_shell)] {
                                        if !b.is_pointer_value() { continue; }
                                        if own { self.builder.call(self.rt.tagged_release, &[b.into()], ""); }
                                        else if shell { self.builder.call(free_shell, &[b.into()], ""); }
                                    }
                                    let res = if matches!(op, lin_parse::ast::BinOp::NotEq) {
                                        self.builder.not(eq, "ns_tne")
                                    } else { eq };
                                    temp_map.insert(*dst, res.into());
                                    continue;
                                }
                                if let Some(sum_ty) = lrepr.sumnode_sum_ty() {
                                    let sum_ty = sum_ty.clone();
                                    let obj = self.sumnode_materialize_to_object(lv, &sum_ty, llvm_fn);
                                    lv = self.box_map_of(obj);
                                }
                                if let Some(sum_ty) = rrepr.sumnode_sum_ty() {
                                    let sum_ty = sum_ty.clone();
                                    let obj = self.sumnode_materialize_to_object(rv, &sum_ty, llvm_fn);
                                    rv = self.box_map_of(obj);
                                }
                                // NullableRecord vs `Null` (`T | Null` whose repr is a raw sealed-struct
                                // pointer or null — e.g. `getTrip`'s `Trip | Null` result compared with
                                // `null`): a raw struct pointer is NOT a boxed `TaggedVal`, so feeding it
                                // to `lin_tagged_eq` (the union arm in `compile_binary_op_values`) reads
                                // its offset-0 word as the tag. For a FROZEN record that word is the low
                                // byte of `IMMORTAL_RC` (0x80000000) = 0x00 = TAG_NULL, so `t == null`
                                // wrongly returns true / `t != null` wrongly returns false — the RAPTOR
                                // `frozen()` scan-corruption bug (the scan never boards a frozen trip).
                                // The presence test is a pure pointer-null check (matching the `IsType`
                                // NullableRecord arm), independent of the record's refcount.
                                // A PackedStruct operand whose STATIC type is a nullable-record union
                                // (`val tn: T | Null = t` reuses the struct temp) is the same raw sealed
                                // pointer as a NullableRecord (PERFORMANCE.md § Nullable records). Its counterpart (a bare
                                // PackedStruct / NullableRecord) is boxed the same way below.
                                let nr_ty = |t: &Type| Self::nullable_sealed_record_type(t).is_some() || Self::is_named_nullable_union(t);
                                let raw_sealed = |r: &lin_ir::repr::Repr| r.nullable_record_fields().is_some() || r.packed_struct_fields().is_some();
                                let l_is_nr = lrepr.nullable_record_fields().is_some() || (lrepr.packed_struct_fields().is_some() && nr_ty(operand_ty));
                                let r_is_nr = rrepr.nullable_record_fields().is_some() || (rrepr.packed_struct_fields().is_some() && nr_ty(&func.temp_types.get(rhs).cloned().unwrap_or(Type::Null)));
                                let l_nr = raw_sealed(&lrepr) && lv.is_pointer_value() && (l_is_nr || r_is_nr);
                                let r_nr = raw_sealed(&rrepr) && rv.is_pointer_value() && (l_is_nr || r_is_nr);
                                // Detect the `null` literal operand by its static type being `Null`.
                                let lhs_null_ty = matches!(func.temp_types.get(lhs), Some(Type::Null));
                                let rhs_null_ty = matches!(&rty, Type::Null);
                                if l_nr && rhs_null_ty {
                                    let pi = self.builder.ptr_to_int(lv.into_pointer_value(), i64_ty, "nr_eq_p2i");
                                    let is_null = self.builder.int_compare(
                                        inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "nr_eq_isnull");
                                    let res = if matches!(op, lin_parse::ast::BinOp::NotEq) {
                                        self.builder.not(is_null, "nr_ne")
                                    } else { is_null };
                                    temp_map.insert(*dst, res.into());
                                    continue;
                                }
                                if r_nr && lhs_null_ty {
                                    let pi = self.builder.ptr_to_int(rv.into_pointer_value(), i64_ty, "nr_eq_p2i");
                                    let is_null = self.builder.int_compare(
                                        inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "nr_eq_isnull");
                                    let res = if matches!(op, lin_parse::ast::BinOp::NotEq) {
                                        self.builder.not(is_null, "nr_ne")
                                    } else { is_null };
                                    temp_map.insert(*dst, res.into());
                                    continue;
                                }
                                // NullableRecord vs a concrete record / another NullableRecord: box each
                                // null-guarded into a proper TaggedVal so the tagged compare reads the
                                // correct tag rather than the struct's refcount byte, compare, then
                                // release the fresh boxes (box_record's +1 on the struct + the shell;
                                // net-zero on a mortal struct, no-op on a frozen one).
                                if l_nr || r_nr {
                                    let lb = if l_nr { self.box_nullable_record(lv.into_pointer_value(), llvm_fn) } else { self.box_value(lv, operand_ty) };
                                    let rb = if r_nr { self.box_nullable_record(rv.into_pointer_value(), llvm_fn) } else { self.box_value(rv, &rty) };
                                    // Ownership of each operand box: a NullableRecord side is a FRESH +1 box
                                    // over a retained struct (full release). The other side went through
                                    // `box_value`: a union operand is returned UNCHANGED (owned elsewhere —
                                    // must not be released), a concrete one is a fresh SHELL over a borrowed
                                    // payload (free the shell only).
                                    let l_is_union = !l_nr && Self::is_union_type(operand_ty);
                                    let r_is_union = !r_nr && Self::is_union_type(&rty);
                                    let i8_ty = self.context.i8_type();
                                    let eq_fn = self.get_or_declare_fn("lin_tagged_eq",
                                        i8_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                                    let eq_u8 = self.builder.call(eq_fn, &[lb.into(), rb.into()], "nr_teq")
                                        .try_as_basic_value().unwrap_basic().into_int_value();
                                    let eq = self.builder.int_truncate(eq_u8, self.context.bool_type(), "nr_teq_b");
                                    let free_shell = self.get_or_declare_fn("lin_tagged_free_box",
                                        self.context.void_type().fn_type(&[ptr_ty.into()], false));
                                    if lb.is_pointer_value() {
                                        if l_nr { self.builder.call(self.rt.tagged_release, &[lb.into()], ""); }
                                        else if !l_is_union { self.builder.call(free_shell, &[lb.into()], ""); }
                                    }
                                    if rb.is_pointer_value() {
                                        if r_nr { self.builder.call(self.rt.tagged_release, &[rb.into()], ""); }
                                        else if !r_is_union { self.builder.call(free_shell, &[rb.into()], ""); }
                                    }
                                    let res = if matches!(op, lin_parse::ast::BinOp::NotEq) {
                                        self.builder.not(eq, "nr_tne")
                                    } else { eq };
                                    temp_map.insert(*dst, res.into());
                                    continue;
                                }
                            }
                            let result = self.compile_binary_op_values(lv, rv, op, operand_ty, &rty, ty);
                            temp_map.insert(*dst, result);
                        }
                        Instruction::Retain { val, ty } => {
                            // Substring-key fusion: the fused temp is a null placeholder — never retain it.
                            if slice_byte_map.contains_key(val) { continue; }
                            if let Some(&v) = temp_map.get(val) {
                                if let (lin_ir::repr::Repr::FlatBox { scalar }, true) = (func.repr_of(*val), v.is_struct_value()) {
                                    self.fb_retain(v.into_struct_value(), scalar.as_ref());
                                    continue;
                                }
                                // VA.1 CPR: a flat-union struct `{ i1, i64 }` has no heap allocation — no-op.
                                if v.is_struct_value() { continue; }
                                if v.is_pointer_value() {
                                    // UNBOXED SUM TYPE: a SumNode's refcount is the offset-0 u32
                                    // (lin_rc_retain) — NOT a tagged inner-payload retain (which would
                                    // corrupt the header). Read the proven repr.
                                    if func.repr_of(*val).is_packed_pointer() {
                                        // ANY packed repr (PackedStruct / PackedSealedArray /
                                        // SumNode / NullableRecord) is a RAW heap
                                        // pointer whose offset-0 u32 is its own refcount — bump it
                                        // inline (null-guarded). This MUST take priority over the
                                        // `is_union_type(ty)` arm below: a packed value (e.g. a
                                        // `Trip` PackedStruct) can carry a union STATIC type when it
                                        // flows into a `Trip | Null` slot (shared raw-pointer repr, no
                                        // Coerce). Routing it to lin_tagged_retain would read offset 0
                                        // as a TAG byte and offset 8 as an inner payload pointer —
                                        // type-confusion + UAF (PERFORMANCE.md § RC follows representation).
                                        self.emit_rc_retain_inline(v.into_pointer_value());
                                    } else if Self::is_union_type(ty) {
                                        // A boxed TaggedVal*: bump the INNER payload's rc
                                        // (tag-aware). The inline retain would hit the tag byte at
                                        // offset 0 and corrupt it.
                                        let retain_fn = self.get_or_declare_fn("lin_tagged_retain",
                                            self.context.void_type().fn_type(&[ptr_ty.into()], false));
                                        self.builder.call(retain_fn, &[v.into()], "");
                                    } else {
                                        self.emit_rc_retain_inline(v.into_pointer_value());
                                    }
                                }
                            }
                        }
                        Instruction::Release { val, ty } => {
                            // Substring-key fusion: the fused temp was never heap-allocated,
                            // so there is no string to release. Skip entirely.
                            if slice_byte_map.contains_key(val) { /* no-op */ }
                            else if let Some(&owned) = self.record_owners.get(val) {
                                self.emit_release_repr(owned, ty, &func.repr_of(*val));
                            }
                            else if self.scratch_temps.contains(val) {
                                let slot = temp_map[val].into_pointer_value();
                                if self.scratch_borrowed.contains(val) {
                                    self.drop_borrowed_elem(slot);
                                } else {
                                    self.drop_stack_elem(slot);
                                }
                            }
                            else if let Some(&v) = temp_map.get(val) {
                                // PART C: release shape from the pass-proven representation, not Type.
                                let repr = func.repr_of(*val).clone();
                                if appended.contains(val) && matches!(ty, Type::Str | Type::StrLit(_)) && v.is_pointer_value() {
                                    self.release_appended_string(v.into_pointer_value(), ty, &repr);
                                } else if !(self.exclusive_shells.contains(val) && self.release_shell_fields(v, ty)) {
                                    self.emit_release_repr(v, ty, &repr);
                                }
                            }
                        }
                        Instruction::CloneBox { dst, src, ty } => {
                            if let Some(&v) = temp_map.get(src) {
                                if let lin_ir::repr::Repr::FlatBox { scalar } = func.repr_of(*dst) {
                                    let pair = if v.is_struct_value() {
                                        let p = v.into_struct_value();
                                        self.fb_retain(p, scalar.as_ref());
                                        p
                                    } else {
                                        self.fb_from_box_clone(v.into_pointer_value(), scalar.as_ref())
                                    };
                                    temp_map.insert(*dst, pair.into());
                                    continue;
                                }
                                if let (lin_ir::repr::Repr::FlatBox { scalar }, true) = (func.repr_of(*src), v.is_struct_value()) {
                                    let p = v.into_struct_value();
                                    self.fb_retain(p, scalar.as_ref());
                                    temp_map.insert(*dst, self.fb_to_box(p).into());
                                    continue;
                                }
                                // A flat `{ i1, i64 }` source has no heap allocation: cloning it is a
                                // register copy. The classifier keeps the destination flat too.
                                if v.is_struct_value() {
                                    debug_assert!(func.repr_of(*dst).is_flat_nullable());
                                    temp_map.insert(*dst, v);
                                    continue;
                                }
                                // A boxed source into a flat destination: the flat value is a copy of the box's tag
                                // and scalar payload, so no clone is needed (and nothing is owned).
                                if let (lin_ir::repr::Repr::FlatNullable { scalar }, true) = (func.repr_of(*dst), v.is_pointer_value()) {
                                    let flat = self.borrowed_tagged_to_flat_union(v.into_pointer_value(), &scalar);
                                    temp_map.insert(*dst, flat);
                                    continue;
                                }
                                // UNBOXED SUM TYPE: a SumNode value (repr Packed(SumNode)) is NOT a
                                // boxed TaggedVal — an "owning read" of one bumps the SumNode's own
                                // refcount (offset-0 u32, via lin_rc_retain) and keeps the SAME
                                // pointer. `lin_tagged_clone` would read offset 0 as a tag byte and
                                // corrupt it (the recursive sum-param crash).
                                if func.repr_of(*src).sumnode_sum_ty().is_some() && v.is_pointer_value() {
                                    self.emit_rc_retain_inline(v.into_pointer_value());
                                    temp_map.insert(*dst, v);
                                    continue;
                                }
                                // Stage 3 NullableRecord: a nullable sealed struct pointer. Retain
                                // if non-null (null stays null — no tag word to clone). Forward same ptr.
                                if func.repr_of(*src).nullable_record_fields().is_some() && v.is_pointer_value() {
                                    let p = v.into_pointer_value();
                                    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                                    let pi = self.builder.ptr_to_int(p, i64_ty, "nr_clone_p2i");
                                    let is_null = self.builder.int_compare(
                                        inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "nr_clone_isnull");
                                    let ret_bb = self.context.append_basic_block(llvm_fn, "nr_clone_ret");
                                    let nonnull_bb = self.context.append_basic_block(llvm_fn, "nr_clone_nn");
                                    let merge_bb = self.context.append_basic_block(llvm_fn, "nr_clone_m");
                                    self.builder.conditional_branch(is_null, ret_bb, nonnull_bb);
                                    self.builder.position_at_end(ret_bb);
                                    let null_pred = self.builder.get_insert_block().unwrap();
                                    self.builder.unconditional_branch(merge_bb);
                                    self.builder.position_at_end(nonnull_bb);
                                    self.emit_rc_retain_inline(p);
                                    let nn_pred = self.builder.get_insert_block().unwrap();
                                    self.builder.unconditional_branch(merge_bb);
                                    self.builder.position_at_end(merge_bb);
                                    let phi = self.builder.phi(ptr_ty, "nr_clone_phi");
                                    phi.add_incoming(&[(&p, null_pred), (&p, nn_pred)]);
                                    temp_map.insert(*dst, phi.as_basic_value());
                                    continue;
                                }
                                // ANY OTHER packed repr (PackedStruct / PackedSealedArray)
                                // is a NON-NULL raw heap pointer with an offset-0
                                // refcount: an owning read is a plain lin_rc_retain forwarding the
                                // SAME pointer. Must precede the `is_union_type(ty)` arm — a packed
                                // value carrying a union STATIC type (e.g. a `Trip` PackedStruct
                                // stored into a `Trip | Null` slot) would otherwise be handed to
                                // lin_tagged_clone, which reads offset 0 as a tag byte → UAF (PERFORMANCE.md § RC follows representation).
                                if func.repr_of(*src).is_packed_pointer() && v.is_pointer_value() {
                                    self.emit_rc_retain_inline(v.into_pointer_value());
                                    temp_map.insert(*dst, v);
                                    continue;
                                }
                                let cloned = if Self::is_union_type(ty) && v.is_pointer_value() {
                                    // Allocate a fresh, independently-owned box copying the
                                    // tag+payload and retaining the inner heap payload. The
                                    // cell/global (or reader) then owns its own box; releasing
                                    // it never frees a borrowed caller's box.
                                    let clone_fn = self.get_or_declare_fn(
                                        "lin_tagged_clone",
                                        ptr_ty.fn_type(&[ptr_ty.into()], false),
                                    );
                                    let cloned_ptr = self.builder
                                        .call(clone_fn, &[v.into()], "ir_tagged_clone")
                                        .try_as_basic_value()
                                        .unwrap_basic();
                                    // A flat destination takes the clone's tag and payload, then
                                    // releases the clone.
                                    match func.repr_of(*dst) {
                                        lin_ir::repr::Repr::FlatNullable { scalar } => self.build_ptr_to_flat_union(
                                            cloned_ptr.into_pointer_value(), &scalar, llvm_fn),
                                        _ => cloned_ptr,
                                    }
                                } else {
                                    // Non-union (concrete rc): a plain retain, value unchanged.
                                    if v.is_pointer_value() {
                                        self.emit_rc_retain_inline(v.into_pointer_value());
                                    }
                                    v
                                };
                                temp_map.insert(*dst, cloned);
                            }
                        }
                        Instruction::FreeBoxShell { val } => {
                            if kp_array_elem_coerce.contains(val) || self.scratch_temps.contains(val) {
                                continue;
                            }
                            if let Some(&v) = temp_map.get(val) {
                                if v.is_pointer_value() {
                                    // Stage 3 NullableRecord: no box shell (value is the raw sealed ptr,
                                    // not a TaggedVal wrapper) — FreeBoxShell is a no-op.
                                    if func.repr_of(*val).nullable_record_fields().is_some()
                                        || func.repr_of(*val).nullable_sumnode_sum_ty().is_some()
                                    {
                                        continue;
                                    }
                                    // A plain unboxed `*SumNode` has no shell either: the node IS the
                                    // value (`lin_tagged_free_box` would dealloc it as a 16-byte
                                    // TaggedVal while a CloneBox of it, sharing the pointer, still
                                    // holds it — #426). The shell-free's "I am done with this temp"
                                    // is the temp's own +1 reference, which only exists when a `Coerce`
                                    // projected a FRESH node; an identity coerce (same pointer as its
                                    // sum source) owns nothing, so the free is a no-op there.
                                    if let Some(sum_ty) = func.repr_of(*val).sumnode_sum_ty().cloned() {
                                        debug_assert!(
                                            fresh_sum_coerce.contains(val) || identity_sum_coerce.contains(val),
                                            "FreeBoxShell of a SumNode temp t{} not defined by a Coerce", val.0
                                        );
                                        if fresh_sum_coerce.contains(val) {
                                            self.emit_sumnode_release_inline(v.into_pointer_value(), &sum_ty);
                                        }
                                        continue;
                                    }
                                    let free_fn = self.get_or_declare_fn(
                                        "lin_tagged_free_box",
                                        self.context.void_type().fn_type(&[ptr_ty.into()], false),
                                    );
                                    self.builder.call(free_fn, &[v.into()], "");
                                }
                            }
                        }
                        Instruction::FreeBoxShellIfDistinct { val, other } => {
                            if let Some(&v) = temp_map.get(val) {
                                if v.is_pointer_value() {
                                    // Not boxed: a nullable record / nullable sum has no shell (no-op), and
                                    // a plain `*SumNode` is released (the temp's own +1) only when it is a
                                    // fresh projection AND distinct from `other` (a callee may hand the
                                    // very node back) — never freed as a 16-byte TaggedVal (#426).
                                    if func.repr_of(*val).nullable_record_fields().is_some()
                                        || func.repr_of(*val).nullable_sumnode_sum_ty().is_some()
                                    {
                                        continue;
                                    }
                                    if let Some(sum_ty) = func.repr_of(*val).sumnode_sum_ty().cloned() {
                                        debug_assert!(
                                            fresh_sum_coerce.contains(val) || identity_sum_coerce.contains(val),
                                            "FreeBoxShellIfDistinct of a SumNode temp t{} not defined by a Coerce", val.0
                                        );
                                        if fresh_sum_coerce.contains(val) {
                                            match temp_map.get(other) {
                                                Some(&o) if o.is_pointer_value() => {
                                                    let pa = self.builder.ptr_to_int(v.into_pointer_value(), i64_ty, "sn_sh_a");
                                                    let pb = self.builder.ptr_to_int(o.into_pointer_value(), i64_ty, "sn_sh_b");
                                                    let distinct = self.builder.int_compare(inkwell::IntPredicate::NE, pa, pb, "sn_sh_ne");
                                                    let rel_bb = self.context.append_basic_block(llvm_fn, "sn_sh_rel");
                                                    let cont_bb = self.context.append_basic_block(llvm_fn, "sn_sh_cont");
                                                    self.builder.conditional_branch(distinct, rel_bb, cont_bb);
                                                    self.builder.position_at_end(rel_bb);
                                                    self.emit_sumnode_release_inline(v.into_pointer_value(), &sum_ty);
                                                    self.builder.unconditional_branch(cont_bb);
                                                    self.builder.position_at_end(cont_bb);
                                                }
                                                _ => {
                                                    self.emit_sumnode_release_inline(v.into_pointer_value(), &sum_ty);
                                                }
                                            }
                                        }
                                        continue;
                                    }
                                    match temp_map.get(other) {
                                        // `other` is also a pointer: the call result may ALIAS this
                                        // shell (a callee returning its borrowed AnyVal param), so guard.
                                        Some(&o) if o.is_pointer_value() => {
                                            let free_fn = self.get_or_declare_fn(
                                                "lin_tagged_free_box_if_distinct",
                                                self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false),
                                            );
                                            self.builder.call(free_fn, &[v.into(), o.into()], "");
                                        }
                                        // `other` (the call result) is a SCALAR/Null/non-pointer: it
                                        // can never alias the box shell, so free unconditionally.
                                        // (Previously this silently skipped the free → shell leak when
                                        // a fresh heap literal was boxed into an AnyVal param of a function
                                        // returning a scalar — e.g. `f([1,2,3]): Int32`.)
                                        _ => {
                                            let free_fn = self.get_or_declare_fn(
                                                "lin_tagged_free_box",
                                                self.context.void_type().fn_type(&[ptr_ty.into()], false),
                                            );
                                            self.builder.call(free_fn, &[v.into()], "");
                                        }
                                    }
                                }
                            }
                        }
                        Instruction::ReleaseIfDistinct { val, other } => {
                            if let Some(&v) = temp_map.get(val) {
                                debug_assert_eq!(
                                    v.is_pointer_value(),
                                    !lin_ir::repr::held_as_non_pointer(&func.repr_of(*val), &func.temp_types.get(val).cloned().unwrap_or(Type::Null)),
                                    "rc_insert and codegen disagree on whether t{} is a pointer", val.0
                                );
                                if v.is_pointer_value() {
                                    // `other` is the loop's discarded callback-return box. When it is
                                    // also a pointer the element box MAY alias it (a body returning the
                                    // element verbatim), so guard the full release. When `other` is a
                                    // scalar/Null (a Bool predicate, a void-ish body) it can never alias,
                                    // so release unconditionally.
                                    let o = match temp_map.get(other) {
                                        Some(&o) if o.is_pointer_value() => o,
                                        _ => ptr_ty.const_null().into(),
                                    };
                                    let rel_fn = self.get_or_declare_fn(
                                        "lin_tagged_release_if_distinct",
                                        self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false),
                                    );
                                    self.builder.call(rel_fn, &[v.into(), o.into()], "");
                                }
                            }
                        }
                        Instruction::ReleaseRawIfDistinct { val, other, ty } => {
                            // Heap-accumulator reduce inline: release `val` (a raw non-tagged heap
                            // pointer, e.g. LinMap*) only when it is a different address from `other`.
                            // Emits an inline pointer comparison + conditional branch, then dispatches
                            // `emit_release(val, ty)` on the taken branch. This is the type-aware
                            // counterpart of ReleaseIfDistinct which uses lin_tagged_release_if_distinct.
                            if let (Some(&v), Some(&o)) = (temp_map.get(val), temp_map.get(other)) {
                                if v.is_pointer_value() && o.is_pointer_value() {
                                    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                                    let rel_bb = self.context.append_basic_block(llvm_fn, "rridcont");
                                    let skip_bb = self.context.append_basic_block(llvm_fn, "rridskip");
                                    let vp = v.into_pointer_value();
                                    let op = o.into_pointer_value();
                                    let vi = self.builder.ptr_to_int(vp, i64_ty, "rrid_vi");
                                    let oi = self.builder.ptr_to_int(op, i64_ty, "rrid_oi");
                                    let same = self.builder.int_compare(
                                        inkwell::IntPredicate::EQ, vi, oi, "rrid_same");
                                    self.builder.conditional_branch(same, skip_bb, rel_bb);
                                    self.builder.position_at_end(rel_bb);
                                    self.emit_release(v, ty);
                                    self.builder.unconditional_branch(skip_bb);
                                    self.builder.position_at_end(skip_bb);
                                }
                            }
                        }
                        Instruction::Call { dst, callee, args, ret_ty } => {
                            // Substring-key fusion: when this call is `lin_string_byte_slice` and the
                            // dst temp is a fused key (only used as map key operands), skip the
                            // heap allocation — compute (data_ptr, len) inline from the source
                            // string and store them in `slice_byte_map[dst]`. The real LLVM result
                            // placeholder is a null ptr (the temp is never used directly).
                            if let CallTarget::Named(name) = callee {
                                if let Some(reader) = lin_ir::elem_scratch::in_registers(name).filter(|_| self.scratch_candidates.contains(dst)) {
                                    let container = temp_map[&args[0]];
                                    let at = temp_map[&args[1]].into_int_value();
                                    self.borrow_read = self.scratch_borrowed.contains(dst);
                                    let slot = self.read_into_stack(reader, container, at);
                                    self.scratch_temps.insert(*dst);
                                    temp_map.insert(*dst, slot.into());
                                    continue;
                                }
                                if (name == "lin_string_byte_slice"
                                    || name == "std_string_substringBytes")
                                    && args.len() == 3
                                    && func.substr_fuse.contains_key(dst)
                                {
                                    let i8_ty = self.context.i8_type();
                                    let i32_ty = self.context.i32_type();
                                    let i64_ty = self.context.i64_type();
                                    // args: [src_str_ptr, start_i32, end_i32]
                                    let src_val = args[0];
                                    let start_val = args[1];
                                    let end_val = args[2];
                                    if let (Some(&src), Some(&start), Some(&end)) = (
                                        temp_map.get(&src_val),
                                        temp_map.get(&start_val),
                                        temp_map.get(&end_val),
                                    ) {
                                        // Compute (clamped) data_ptr = src->data + start.
                                        // LinString layout: rc@0(u32), len@4(u32), hash@8(u64), data@16([u8]).
                                        let sp = src.into_pointer_value();
                                        let len_p = unsafe { self.builder.gep(i8_ty, sp, &[i64_ty.const_int(4, false)], "kf_slen_p") };
                                        let str_len = self.builder.load(i32_ty, len_p, "kf_slen").into_int_value();
                                        // Clamp start/end to [0, str_len] — mirrors lin_string_byte_slice.
                                        let start_i32 = if start.is_int_value() {
                                            start.into_int_value()
                                        } else if start.is_pointer_value() {
                                            self.builder.call(self.rt.unbox_int32, &[start.into()], "kf_s_unbox").try_as_basic_value().unwrap_basic().into_int_value()
                                        } else { i32_ty.const_zero() };
                                        let end_i32 = if end.is_int_value() {
                                            end.into_int_value()
                                        } else if end.is_pointer_value() {
                                            self.builder.call(self.rt.unbox_int32, &[end.into()], "kf_e_unbox").try_as_basic_value().unwrap_basic().into_int_value()
                                        } else { str_len };
                                        // A negative offset counts from the end; then clamp to [0, str_len].
                                        let zero_i32 = i32_ty.const_zero();
                                        let clamp = |s: &mut Self, at: inkwell::values::IntValue<'ctx>| {
                                            let neg = s.builder.int_compare(inkwell::IntPredicate::SGT, zero_i32, at, "kf_neg");
                                            let from_end = s.builder.int_add(at, str_len, "kf_from_end");
                                            let at = s.builder.select(neg, from_end, at, "kf_resolved").into_int_value();
                                            let under = s.builder.int_compare(inkwell::IntPredicate::SGT, zero_i32, at, "kf_under");
                                            let at = s.builder.select(under, zero_i32, at, "kf_floor").into_int_value();
                                            let over = s.builder.int_compare(inkwell::IntPredicate::SGT, at, str_len, "kf_over");
                                            s.builder.select(over, str_len, at, "kf_clamped").into_int_value()
                                        };
                                        let s_clamped2 = clamp(self, start_i32);
                                        let e_clamped2 = clamp(self, end_i32);
                                        let e_final = {
                                            let lt = self.builder.int_compare(inkwell::IntPredicate::SLT, e_clamped2, s_clamped2, "kf_elt_s");
                                            self.builder.select(lt, s_clamped2, e_clamped2, "kf_ef").into_int_value()
                                        };
                                        let check = SliceCheck { string: sp, len: str_len, at: [s_clamped2, e_final], asked: [start_i32, end_i32] };
                                        if Self::read_at_once(&block.instructions[instr_idx + 1..], *dst) {
                                            slice_checks.insert(*dst, check);
                                        } else {
                                            self.emit_offsets_on_characters(check);
                                        }
                                        // slice length = e_final - s_clamped2
                                        let slice_len = self.builder.int_sub(e_final, s_clamped2, "kf_sllen");
                                        // data_ptr = src->data + s_clamped2  (data is at byte offset 16)
                                        let data_base = unsafe { self.builder.gep(i8_ty, sp, &[i64_ty.const_int(16, false)], "kf_dbase") };
                                        let s_ext = self.builder.int_s_extend_or_bit_cast(s_clamped2, i64_ty, "kf_s64");
                                        let data_ptr = unsafe { self.builder.in_bounds_gep(i8_ty, data_base, &[s_ext], "kf_dptr") };
                                        slice_byte_map.insert(*dst, (data_ptr.into(), slice_len));
                                    }
                                    // Store a null placeholder so any accidental use has a value.
                                    temp_map.insert(*dst, ptr_ty.const_null().into());
                                    continue;
                                }
                            }
                            // VA.1 CPR: if any argument is a flat-union struct `{ i1, i64 }`,
                            // materialize it to a `TaggedVal*` before the call — the callee (for a
                            // non-flat-union Direct or any Named/Indirect call) expects a boxed ptr.
                            // Flat-union functions have concrete-typed params (not union), so they are
                            // not affected here.
                            // the temps whose value exists, in step with `arg_vals` (a missing temp must not shift the
                            // temp / type / repr looked up for every later argument)
                            let arg_temps: Vec<lin_ir::Temp> = args.iter().copied().filter(|a| temp_map.contains_key(a)).collect();
                            let mut arg_vals: Vec<BasicMetadataValueEnum> = args
                                .iter()
                                .filter_map(|a| temp_map.get(a).copied())
                                .inspect(|v| debug_assert!(!v.is_struct_value() || v.get_type() == self.fb_struct_type().into(), "flat nullable temp passed as a call argument"))
                                .map(|v| v.into())
                                .collect();
                            // A pair meets a boxed parameter (or a box meets a pair parameter) at a call whose
                            // callee the pair analysis could not see into: convert by the callee's convention.
                            let mut fb_shells: Vec<PointerValue<'ctx>> = Vec::new();
                            // Declared here rather than from its first call's arguments, which may be a pair.
                            if matches!(callee, CallTarget::Named(name) if name == "lin_value_field_settled") {
                                let ptr_ty = self.context.ptr_type(AddressSpace::default());
                                let signature = self.context.bool_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false);
                                self.get_or_declare_fn("lin_value_field_settled", signature);
                            }
                            {
                                // Every parameter is borrowed (PERFORMANCE.md § Ownership insertion): the caller keeps its reference across the call.
                                let (callee_llvm, _convs): (Option<FunctionValue<'ctx>>, Vec<lir::Convention>) = match callee {
                                    CallTarget::Direct(fid) => (
                                        ir_fn_to_llvm.get(fid).copied(),
                                        module.functions.iter().find(|f| f.id == *fid).map(|f| f.param_conventions.clone()).unwrap_or_default(),
                                    ),
                                    CallTarget::Named(name) => (
                                        self.module.get_function(name),
                                        self.import_named_convs.get(name).cloned().unwrap_or_default(),
                                    ),
                                    CallTarget::Indirect(_) => (None, Vec::new()),
                                };
                                if let Some(cf) = callee_llvm {
                                    let pair_ty: inkwell::types::BasicTypeEnum<'ctx> = self.fb_struct_type().into();
                                    for (i, av) in arg_vals.iter_mut().enumerate() {
                                        let Some(pt) = cf.get_nth_param(i as u32).map(|p| p.get_type()) else { continue };
                                        let own = false;
                                        match *av {
                                            BasicMetadataValueEnum::StructValue(sv) if pt != pair_ty && sv.get_type() == self.fb_struct_type() => {
                                                let b = self.fb_to_box(sv);
                                                if !own {
                                                    fb_shells.push(b);
                                                }
                                                *av = b.into();
                                            }
                                            BasicMetadataValueEnum::PointerValue(pv) if pt == pair_ty => {
                                                let arg_s = arg_temps.get(i).and_then(|t| func.temp_types.get(t)).and_then(|t| Self::flat_box_scalar_type(t));
                                                let pair = if own { self.fb_from_box_consume(pv, arg_s.as_ref()) } else { self.fb_from_box_view(pv, arg_s.as_ref()) };
                                                *av = pair.into();
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                            // Detect under-application: fewer args than the callee's arity
                            // and a Function result type ⇒ build a partial-application closure.
                            let partial_app = |s: &mut Self, callee_fn: FunctionValue<'ctx>| -> Option<BasicValueEnum<'ctx>> {
                                if (arg_vals.len() as u32) < callee_fn.count_params() {
                                    if let Type::Function { params: remaining, ret: final_ret, .. } = ret_ty {
                                        let vals: Vec<BasicValueEnum> = arg_vals.iter().map(|a| match a {
                                            BasicMetadataValueEnum::IntValue(v) => (*v).into(),
                                            BasicMetadataValueEnum::FloatValue(v) => (*v).into(),
                                            BasicMetadataValueEnum::PointerValue(v) => (*v).into(),
                                            _ => s.context.ptr_type(AddressSpace::default()).const_null().into(),
                                        }).collect();
                                        // the partial closure owns the arguments it was given
                                        let (vals, kinds): (Vec<BasicValueEnum>, Vec<u8>) = vals
                                            .into_iter()
                                            .zip(arg_temps.iter())
                                            .map(|(v, a)| {
                                                let aty = func.temp_types.get(a).cloned().unwrap_or(Type::Null);
                                                s.own_partial_arg(v, &aty, &func.repr_of(*a).clone())
                                            })
                                            .unzip();
                                        return Some(s.build_partial_application_values(callee_fn, &vals, &kinds, remaining, final_ret));
                                    }
                                }
                                None
                            };
                            let result = match callee {
                                CallTarget::Direct(fid) => {
                                    let callee_fn = ir_fn_to_llvm[fid];
                                    if let Some(p) = partial_app(self, callee_fn) { p }
                                    else {
                                        let call = self.builder.call(callee_fn, &arg_vals, "call");
                                        if matches!(ret_ty, Type::Null | Type::Never) { ptr_ty.const_null().into() }
                                        else { call.try_as_basic_value().unwrap_basic() }
                                    }
                                }
                                CallTarget::Named(name)
                                    if (name == "lin_string_starts_with" || name == "lin_string_ends_with")
                                        && arg_vals.len() == 2
                                        && arg_vals.iter().all(|v| v.is_pointer_value()) =>
                                {
                                    let at_end = name == "lin_string_ends_with";
                                    self.emit_string_affix_test(arg_vals[0].into_pointer_value(), arg_vals[1].into_pointer_value(), at_end).into()
                                }
                                CallTarget::Named(name) if name == "lin_list_swap" && arg_vals.len() == 3 => {
                                    self.emit_list_swap(&arg_vals);
                                    ptr_ty.const_null().into()
                                }
                                CallTarget::Named(name) if name == "lin_string_byte_length" && arg_vals.len() == 1 && arg_vals[0].is_pointer_value() => {
                                    let i64_ty = self.context.i64_type();
                                    let at = [i64_ty.const_int(4, false)];
                                    let len_p = unsafe { self.builder.gep(self.context.i8_type(), arg_vals[0].into_pointer_value(), &at, "sbl_len_p") };
                                    self.builder.load(self.context.i32_type(), len_p, "sbl_len")
                                }
                                CallTarget::Named(name) if name == "lin_string_byte_at" && arg_vals.len() == 2 => {
                                    // INLINE the O(1) byte accessor (mirrors flat_array_get, PERFORMANCE.md § Combinator inlining and fusion):
                                    // lin_string_byte_at is a hot per-byte call in Lin-side string
                                    // scanning. The runtime fn is a non-inlinable staticlib call; emit
                                    // the bounds-checked indexed load inline so LLVM keeps the string
                                    // pointer in a register and hoists the length load out of the loop.
                                    // LinString layout: refcount@0 (u32), len@4 (u32), hash@8 (u64), data@16 ([u8]).
                                    let s = arg_vals[0];
                                    let idx = arg_vals[1];
                                    if s.is_pointer_value() && idx.is_int_value() {
                                        let i8_ty = self.context.i8_type();
                                        let i32_ty = self.context.i32_type();
                                        let i64_ty = self.context.i64_type();
                                        let sp = s.into_pointer_value();
                                        let index = idx.into_int_value();
                                        // len = *(u32*)(s + 4)
                                        let len_p = unsafe { self.builder.gep(i8_ty, sp, &[i64_ty.const_int(4, false)], "sba_len_p") };
                                        let len = self.builder.load(i32_ty, len_p, "sba_len").into_int_value();
                                        // OOB (index < 0 || index >= len) via one unsigned compare on i32.
                                        let oob = self.builder.int_compare(inkwell::IntPredicate::UGE, index, len, "sba_oob");
                                        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                                        let oob_b = self.context.append_basic_block(llvm_fn, "sba_oob");
                                        let ok_b = self.context.append_basic_block(llvm_fn, "sba_ok");
                                        let mrg = self.context.append_basic_block(llvm_fn, "sba_mrg");
                                        self.builder.conditional_branch(oob, oob_b, ok_b);
                                        // OOB → -1
                                        self.builder.position_at_end(oob_b);
                                        self.builder.unconditional_branch(mrg);
                                        // OK → zero-extend the byte at data+index to i32. data@16.
                                        self.builder.position_at_end(ok_b);
                                        let idx64 = self.builder.int_z_extend_or_bit_cast(index, i64_ty, "sba_i64");
                                        let data_p = unsafe { self.builder.gep(i8_ty, sp, &[i64_ty.const_int(16, false)], "sba_data") };
                                        let byte_p = unsafe { self.builder.in_bounds_gep(i8_ty, data_p, &[idx64], "sba_byte_p") };
                                        let byte = self.builder.load(i8_ty, byte_p, "sba_byte").into_int_value();
                                        let byte_i32 = self.builder.int_z_extend(byte, i32_ty, "sba_zext");
                                        let ok_exit = self.builder.get_insert_block().unwrap();
                                        self.builder.unconditional_branch(mrg);
                                        self.builder.position_at_end(mrg);
                                        let phi = self.builder.phi(i32_ty, "sba_phi");
                                        let neg1 = i32_ty.const_int((-1i32) as u64, true);
                                        phi.add_incoming(&[(&neg1, oob_b), (&byte_i32, ok_exit)]);
                                        phi.as_basic_value()
                                    } else {
                                        // Fallback: emit the normal call (shouldn't happen — typed Str,Int32).
                                        let f = self.get_or_declare_fn("lin_string_byte_at",
                                            self.context.i32_type().fn_type(&[ptr_ty.into(), self.context.i32_type().into()], false));
                                        self.builder.call(f, &arg_vals, "call_n").try_as_basic_value().unwrap_basic()
                                    }
                                }
                                CallTarget::Named(name)
                                    if string_index::CharRead::unchecked(name).is_some()
                                        && string_index::CharRead::accepts(&arg_vals) =>
                                {
                                    let read = string_index::CharRead::unchecked(name).expect("guarded");
                                    self.emit_ascii_read(read, &arg_vals)
                                }
                                CallTarget::Named(name)
                                    if string_index::CharRead::of(name).is_some()
                                        && string_index::CharRead::accepts(&arg_vals) =>
                                {
                                    let read = string_index::CharRead::of(name).expect("guarded");
                                    self.emit_char_read(read, &arg_vals)
                                }
                                CallTarget::Named(name)
                                    if arg_vals.len() == 1
                                        && conversion::Conversion::of(name).is_some_and(|c| {
                                            BasicValueEnum::try_from(arg_vals[0]).is_ok_and(|v| c.accepts(v))
                                        }) =>
                                {
                                    let cast = conversion::Conversion::of(name).expect("guarded");
                                    let value = BasicValueEnum::try_from(arg_vals[0]).expect("guarded");
                                    self.emit_number_conversion(cast, value)
                                }
                                CallTarget::Named(name)
                                    if math::float_op(name, arg_vals.len()).is_some()
                                        && arg_vals.iter().all(|a| {
                                            BasicValueEnum::try_from(*a).is_ok_and(|v| v.is_float_value())
                                        }) =>
                                {
                                    let op = math::float_op(name, arg_vals.len()).expect("guarded");
                                    let args: Vec<_> = arg_vals
                                        .iter()
                                        .map(|a| BasicValueEnum::try_from(*a).expect("guarded"))
                                        .collect();
                                    self.emit_float_op(op, &args)
                                }
                                CallTarget::Named(name) if self.located_parse(name).is_some() => {
                                    let symbol = self.located_parse(name).unwrap_or_default();
                                    let loc = self.fault_loc_arg();
                                    let callee_fn = self.module.get_function(&symbol).unwrap_or_else(|| {
                                        let mut params: Vec<BasicMetadataTypeEnum> = args
                                            .iter()
                                            .map(|a| self.llvm_param_type(func.temp_types.get(a).unwrap_or(&Type::Null)))
                                            .collect();
                                        params.push(ptr_ty.into());
                                        self.module.add_function(&symbol, self.llvm_type(ret_ty).fn_type(&params, false), None)
                                    });
                                    let mut located = arg_vals.clone();
                                    located.push(loc.into());
                                    self.builder.call(callee_fn, &located, "parsed").try_as_basic_value().unwrap_basic()
                                }
                                CallTarget::Named(name) => {
                                    // Resolve the callee; if it's an undeclared runtime symbol
                                    // (e.g. lin_array_slice_tagged), declare it from the actual
                                    // argument LLVM types + return type so the call links.
                                    let callee_fn = match self.module.get_function(name) {
                                        Some(f) => f,
                                        None => {
                                            let param_types: Vec<BasicMetadataTypeEnum> = args.iter()
                                                .map(|a| {
                                                    let ty = func.temp_types.get(a).cloned().unwrap_or(Type::Null);
                                                    self.llvm_param_type(&ty)
                                                })
                                                .collect();
                                            // Mirror Pass-1's signature logic for LIN functions: a
                                            // scalar-nullable union return uses the flat `{ i1, i64 }`
                                            // ABI (VA.1 CPR). Without this, a cross-module call site
                                            // that forward-declares a not-yet-defined flat-union Lin
                                            // callee (e.g. a cyclic import where the caller compiles
                                            // first) would declare it `ptr`-returning; the later
                                            // definition reuses that decl via `get_function` but emits
                                            // a `{ i1, i64 }` body → "return type does not match".
                                            // `has_pair_abi` leaves out the other runtime symbols,
                                            // which return a union as a boxed `ptr`.
                                            let fn_ty = if matches!(ret_ty, Type::Null | Type::Never) {
                                                void_ty.fn_type(&param_types, false)
                                            } else if Self::returns_pair(ret_ty)
                                                && lin_ir::repr::has_pair_abi(name)
                                                && !self.boxed_returns.contains(name)
                                            {
                                                self.fb_struct_type().fn_type(&param_types, false)
                                            } else if Self::flat_union_scalar_type(ret_ty).is_some()
                                                && lin_ir::repr::has_pair_abi(name)
                                            {
                                                self.flat_union_struct_type().fn_type(&param_types, false)
                                            } else {
                                                self.llvm_type(ret_ty).fn_type(&param_types, false)
                                            };
                                            self.forward_syms.insert(name.clone());
                                            self.module.add_function(name, fn_ty, None)
                                        }
                                    };
                                    if let Some(p) = partial_app(self, callee_fn) { p }
                                    else {
                                        let call = self.builder.call(callee_fn, &arg_vals, "call_n");
                                        if matches!(ret_ty, Type::Null | Type::Never) { ptr_ty.const_null().into() }
                                        else { call.try_as_basic_value().unwrap_basic() }
                                    }
                                }
                                CallTarget::Indirect(fn_temp) => {
                                    if let Some(&cls_ptr) = temp_map.get(fn_temp) {
                                        if cls_ptr.is_pointer_value() {
                                            // A callee retrieved as AnyVal (e.g. from `arr[0]`) is a
                                            // TaggedVal* wrapping the closure pointer — unbox it to
                                            // the closure struct first.
                                            let callee_ty = func.temp_types.get(fn_temp).cloned().unwrap_or(Type::Null);
                                            // A value read from a `T` need not be a function, and a record
                                            // without the field reads as `Null`.
                                            if matches!(func.temp_types.get(fn_temp), Some(Type::TypeVar(_) | Type::Null)) {
                                                self.emit_anyval_expect(cls_ptr, &Type::opaque_function());
                                            }
                                            let cls_ptr = if Self::is_union_type(&callee_ty) {
                                                self.builder.call(self.rt.unbox_ptr, &[cls_ptr.into()], "ir_fn_unbox").try_as_basic_value().unwrap_basic()
                                            } else { cls_ptr };
                                            // Under-application of a closure value: FEWER args than
                                            // the callee's declared arity are supplied AND the result
                                            // is still a Function — bundle the inner closure + the
                                            // supplied args into a partial-application closure over
                                            // the remaining params. A CURRIED callee (full arity, but
                                            // it RETURNS a function — e.g. a `map` callback
                                            // `i => () => i`) is NOT under-application: it must be
                                            // CALLED. Disambiguated by arg-count vs callee arity
                                            // (`ret is Function` alone is ambiguous between the two).
                                            let callee_arity = match &callee_ty {
                                                Type::Function { params, .. } => params.len(),
                                                _ => args.len(),
                                            };
                                            let is_under_application = args.len() < callee_arity;
                                            // A call that fills defaults has the callee's own result type, which may
                                            // itself be a function.
                                            let fills_defaults = matches!(&callee_ty, Type::Function { ret, .. } if **ret == *ret_ty);
                                            if let Type::Function { params: remaining, .. } = ret_ty {
                                              if is_under_application && !fills_defaults {
                                                // Box each supplied partial into a TaggedVal* (ptr)
                                                // so the partial-application wrapper forwards it to
                                                // the inner closure under the uniform all-ptr boxed
                                                // ABI (the inner closure's stored fn_ptr is itself a
                                                // boxed-ABI wrapper expecting boxed args).
                                                let (partials, partial_kinds): (Vec<BasicValueEnum>, Vec<u8>) = arg_vals
                                                    .iter()
                                                    .zip(arg_temps.iter())
                                                    .enumerate()
                                                    .map(|(ai, (a, a_temp))| {
                                                        let arg_ty = func.temp_types.get(a_temp).cloned().unwrap_or(Type::Null);
                                                        let repr = func.repr_of(*a_temp).clone();
                                                        let ptr_ty = self.context.ptr_type(AddressSpace::default());
                                                        // a union held as a RAW packed pointer (a sum node, a nullable record / sum) is
                                                        // not a `TaggedVal*`: own it as it is, by its representation
                                                        if matches!(repr, lin_ir::repr::Repr::Packed(_)) && Self::is_union_type(&arg_ty) {
                                                            let v: BasicValueEnum = match *a {
                                                                BasicMetadataValueEnum::PointerValue(v) => v.into(),
                                                                BasicMetadataValueEnum::IntValue(v) => v.into(),
                                                                BasicMetadataValueEnum::FloatValue(v) => v.into(),
                                                                _ => ptr_ty.const_null().into(),
                                                            };
                                                            return self.own_partial_arg(v, &arg_ty, &repr);
                                                        }
                                                        let boxed = self.box_arg_for_closure_abi(*a, &arg_ty, Self::closure_param_ty(&callee_ty, ai));
                                                        if !boxed.is_pointer_value() {
                                                            return (boxed, 0);
                                                        }
                                                        if Self::is_union_type(&arg_ty) {
                                                            // a borrowed union box: the closure owns its own copy
                                                            // (`lin_tagged_clone`: a new shell and a retained payload)
                                                            let clone_fn = self.get_or_declare_fn("lin_tagged_clone", ptr_ty.fn_type(&[ptr_ty.into()], false));
                                                            let c = self.builder.call(clone_fn, &[boxed.into()], "papp_own").try_as_basic_value().unwrap_basic();
                                                            return (c, 5);
                                                        }
                                                        // `box_arg_for_closure_abi` made a FRESH shell, stored as it is. Boxing a string /
                                                        // array / map / closure / unsealed record takes no reference to the payload, so
                                                        // take the one the closure releases with the box.
                                                        let borrows_payload = matches!(&arg_ty, Type::Str | Type::StrLit(_) | Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) | Type::Map { .. } | Type::Function { .. })
                                                            || (matches!(&arg_ty, Type::Object { .. }) && Self::sealed_scalar_fields(&arg_ty).is_none());
                                                        if borrows_payload {
                                                            let retain_fn = self.get_or_declare_fn("lin_tagged_retain", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                                                            self.builder.call(retain_fn, &[boxed.into()], "");
                                                        }
                                                        (boxed, 5)
                                                    })
                                                    .unzip();
                                                let required = match &callee_ty {
                                                    Type::Function { required, .. } => *required,
                                                    _ => callee_arity,
                                                };
                                                let r = self.build_closure_partial_application_values(
                                                    cls_ptr.into_pointer_value(), &partials, &partial_kinds, remaining, required);
                                                temp_map.insert(*dst, r);
                                                continue;
                                              }
                                            }
                                            let cls_ty = self.closure_struct_type();
                                            let cls_ptr_v = cls_ptr.into_pointer_value();
                                            // Build closure call: load fn_ptr from offset 2 of closure struct.
                                            let fn_gep = self.builder.struct_gep(cls_ty, cls_ptr_v, 2, "ir_fp");
                                            let mut fn_ptr = self.builder.load(ptr_ty, fn_gep, "ir_fnp").into_pointer_value();
                                            // A value may take more arguments than a call supplies: one with
                                            // defaults, held at its own type or at the bare `Function`.
                                            let may_omit = match &callee_ty {
                                                Type::Function { params, opaque, .. } => *opaque || args.len() < params.len(),
                                                _ => false,
                                            };
                                            if may_omit {
                                                fn_ptr = self.default_fill_entry(cls_ptr_v, args.len(), fn_ptr);
                                            }
                                            let env_gep = self.builder.struct_gep(cls_ty, cls_ptr_v, 3, "ir_ep");
                                            let env_ptr = self.builder.load(ptr_ty, env_gep, "ir_envp");

                                            // Typed entry: when the callee's static type is concrete over the v1 set,
                                            // call `(env, T...) -> R` directly if the closure carries the matching
                                            // signature id; any other closure takes the boxed path below.
                                            let arg_tys: Vec<Type> = args
                                                .iter()
                                                .map(|a| func.temp_types.get(a).cloned().unwrap_or(Type::Null))
                                                .collect();
                                            let typed_arm = {
                                                let sig = self.typed_call_sig(&callee_ty, &arg_tys, ret_ty).filter(|_| {
                                                    // Every argument must already have the LLVM type the typed entry takes.
                                                    let Type::Function { params: cp, ret: cr, .. } = &callee_ty else { return false };
                                                    let want = self.typed_closure_fn_type(cp, cr).get_param_types();
                                                    arg_vals.len() == args.len()
                                                        && want.len() == arg_vals.len() + 1
                                                        && arg_vals.iter().zip(want.iter().skip(1)).all(|(a, w)| {
                                                            let w: Option<inkwell::types::BasicTypeEnum> = inkwell::types::BasicTypeEnum::try_from(*w).ok();
                                                            Self::metadata_value_type(a).is_some() && Self::metadata_value_type(a) == w
                                                        })
                                                });
                                                match sig {
                                                    Some(k) => {
                                                        let sig_gep = unsafe { self.builder.gep(
                                                            self.context.i8_type(), cls_ptr_v, &[i64_ty.const_int(4, false)], "ir_sig_p") };
                                                        let sig = self.builder.load(self.context.i32_type(), sig_gep, "ir_sig").into_int_value();
                                                        let is_typed = self.builder.int_compare(
                                                            inkwell::IntPredicate::EQ, sig, self.context.i32_type().const_int(k as u64, false), "ir_sig_eq");
                                                        let typed_bb = self.context.append_basic_block(llvm_fn, "cls_typed");
                                                        let boxed_bb = self.context.append_basic_block(llvm_fn, "cls_boxed");
                                                        let merge_bb = self.context.append_basic_block(llvm_fn, "cls_merge");
                                                        self.builder.conditional_branch(is_typed, typed_bb, boxed_bb);
                                                        self.builder.position_at_end(typed_bb);
                                                        let tf_gep = unsafe { self.builder.gep(
                                                            self.context.i8_type(), cls_ptr_v, &[i64_ty.const_int(48, false)], "ir_typed_p") };
                                                        let tf = self.builder.load(ptr_ty, tf_gep, "ir_typed").into_pointer_value();
                                                        let Type::Function { params: cparams, ret: cret, .. } = &callee_ty else { unreachable!() };
                                                        let typed_fn_ty = self.typed_closure_fn_type(cparams, cret);
                                                        let mut targs: Vec<BasicMetadataValueEnum> = vec![env_ptr.into()];
                                                        targs.extend(arg_vals.iter().cloned());
                                                        let tcall = self.builder.indirect_call(typed_fn_ty, tf, &targs, "ir_typed_call");
                                                        let tres = tcall.try_as_basic_value().basic()
                                                            .unwrap_or_else(|| ptr_ty.const_null().into());
                                                        let typed_pred = self.builder.get_insert_block().unwrap();
                                                        self.builder.unconditional_branch(merge_bb);
                                                        self.builder.position_at_end(boxed_bb);
                                                        Some((merge_bb, tres, typed_pred))
                                                    }
                                                    _ => None,
                                                }
                                            };

                                            // With a typed arm the boxed path is the rare one, and inline it
                                            // costs the typed call registers. A program with unwind cleanup keeps
                                            // it here, under this frame's cleanup.
                                            let outline = typed_arm.is_some()
                                                && !(self.uses_async && self.unwind_pads)
                                                && self.debug_info.is_none()
                                                && self.coverage.is_none();
                                            let boxed_result = if outline {
                                                self.outlined_boxed_closure_call(cls_ptr_v, &arg_vals, &arg_tys, &callee_ty, ret_ty)
                                            } else {
                                                self.boxed_closure_call(fn_ptr, env_ptr, &arg_vals, &arg_tys, &callee_ty, ret_ty)
                                            };
                                            match typed_arm {
                                                Some((merge_bb, tres, typed_pred)) => {
                                                    let boxed_pred = self.builder.get_insert_block().unwrap();
                                                    self.builder.unconditional_branch(merge_bb);
                                                    self.builder.position_at_end(merge_bb);
                                                    let phi = self.builder.phi(tres.get_type(), "ir_cls_res");
                                                    phi.add_incoming(&[(&tres, typed_pred), (&boxed_result, boxed_pred)]);
                                                    phi.as_basic_value()
                                                }
                                                None => boxed_result,
                                            }
                                        } else { ptr_ty.const_null().into() }
                                    } else { ptr_ty.const_null().into() }
                                }
                            };
                            for b in fb_shells {
                                let f = self.get_or_declare_fn(
                                    "lin_tagged_free_box",
                                    self.context.void_type().fn_type(&[ptr_ty.into()], false),
                                );
                                self.builder.call(f, &[b.into()], "");
                            }
                            let result = match func.repr_of(*dst) {
                                lin_ir::repr::Repr::FlatBox { scalar } if result.is_pointer_value() => {
                                    self.fb_from_box_consume(result.into_pointer_value(), scalar.as_ref()).into()
                                }
                                lin_ir::repr::Repr::FlatBox { .. } => result,
                                _ if result.is_struct_value() && Self::returns_pair(ret_ty) => {
                                    self.fb_to_box(result.into_struct_value()).into()
                                }
                                lin_ir::repr::Repr::FlatNullable { scalar } if result.is_pointer_value() => {
                                    self.build_ptr_to_flat_union(result.into_pointer_value(), &scalar, llvm_fn)
                                }
                                lin_ir::repr::Repr::FlatNullable { .. } => result,
                                _ if result.is_struct_value() => {
                                    self.materialize_flat_union_if_needed(result, ret_ty, llvm_fn)
                                }
                                _ => result,
                            };
                            temp_map.insert(*dst, result);
                        }
                        Instruction::CallIntrinsic { dst, intrinsic, args, ret_ty } => {
                            if matches!(intrinsic, lir::Intrinsic::ToString) && interp_scalar.contains_key(dst) {
                                continue;
                            }
                            if let lir::Intrinsic::ListJoined { first, .. } = intrinsic {
                                if spread_reuse::is_one_range(intrinsic) {
                                    let cut = self.compile_list_range(
                                        func, *first, args, ret_ty, spread_reuses.get(dst), &mut temp_map,
                                        &mut ir_global_vals, (&param_allocs, &tco_owns, tco_env_offset),
                                    );
                                    if let Some(cut) = cut {
                                        temp_map.insert(*dst, cut);
                                    }
                                    continue;
                                }
                            }
                            if matches!(intrinsic, lir::Intrinsic::MapOmit) {
                                let omitted = self.compile_map_omit(
                                    func, args, spread_reuses.get(dst), &mut temp_map, &mut ir_global_vals,
                                    (&param_allocs, &tco_owns, tco_env_offset),
                                );
                                if let Some(omitted) = omitted {
                                    temp_map.insert(*dst, omitted);
                                }
                                continue;
                            }
                            if matches!(intrinsic, lir::Intrinsic::ArrayAppend | lir::Intrinsic::ArrayPrepend | lir::Intrinsic::ArrayConcat) {
                                let joined = self.compile_list_join(
                                    func, intrinsic, args, spread_reuses.get(dst), &mut temp_map, &mut ir_global_vals,
                                    (&param_allocs, &tco_owns, tco_env_offset), ir_fn_to_llvm[&func.id],
                                );
                                if let Some(joined) = joined {
                                    temp_map.insert(*dst, joined);
                                }
                                continue;
                            }
                            if let Some(plan) = string_appends.get(dst) {
                                let parts: Option<Vec<(BasicValueEnum<'ctx>, Option<&Type>)>> = args
                                    .iter()
                                    .map(|a| match interp_scalar.get(a) {
                                        Some(src) => temp_map.get(src).map(|v| (*v, func.temp_types.get(src))),
                                        None => temp_map.get(a).map(|v| (*v, None)),
                                    })
                                    .collect();
                                let i32_ty = self.context.i32_type();
                                let with_slot = i32_ty.const_int(plan.releases as u64 + 1, false);
                                let null = ptr_ty.const_null();
                                let pointer = |t: &lir::Temp| temp_map.get(t).filter(|v| v.is_pointer_value()).map(|v| v.into_pointer_value());
                                let target = match &plan.slot {
                                    None => Some((null, i32_ty.const_int(plan.releases as u64, false))),
                                    Some(string_append::Slot::Cell(cell)) => pointer(cell).map(|p| (p, with_slot)),
                                    // (only a record is stored into a list this way)
                                    Some(string_append::Slot::Element { .. }) => None,
                                    Some(string_append::Slot::BoxCell(cell)) => pointer(cell).map(|p| {
                                        let boxed = self.builder.load(ptr_ty, p, "append_box").into_pointer_value();
                                        self.found_string_slot("lin_tagged_string_slot", &[boxed.into()], with_slot)
                                    }),
                                    Some(string_append::Slot::BoxGlobal(slot)) => {
                                        let debug = self.debug;
                                        let glob = *ir_global_vals.entry(*slot).or_insert_with(|| {
                                            Self::add_module_global(&self.module, ptr_ty.into(), *slot, false, debug)
                                        });
                                        let boxed = self.builder.load(ptr_ty, glob.as_pointer_value(), "append_box").into_pointer_value();
                                        Some(self.found_string_slot("lin_tagged_string_slot", &[boxed.into()], with_slot))
                                    }
                                    Some(string_append::Slot::MapEntry { map, key }) => {
                                        let held = self.holder_value(*map, &temp_map, &mut ir_global_vals);
                                        held.zip(pointer(key)).map(|((map, _), key)| {
                                            self.found_string_slot("lin_map_string_slot", &[map.into(), key.into()], with_slot)
                                        })
                                    }
                                    Some(string_append::Slot::Global(slot)) => {
                                        let debug = self.debug;
                                        let glob = *ir_global_vals.entry(*slot).or_insert_with(|| {
                                            Self::add_module_global(&self.module, ptr_ty.into(), *slot, false, debug)
                                        });
                                        Some((glob.as_pointer_value(), with_slot))
                                    }
                                    Some(string_append::Slot::Field { object, field }) => {
                                        let held = self.holder_value(*object, &temp_map, &mut ir_global_vals);
                                        held.and_then(|(base, at)| {
                                            let ty = func.temp_types.get(&at)?;
                                            self.pointer_field_ptr(base, field, ty, &func.repr_of(at), |t| matches!(t, Type::Str | Type::StrLit(_))).map(|p| (p, with_slot))
                                        })
                                    }
                                    // The parameter's slot holds a reference of its own only once a tail call gave it one.
                                    Some(string_append::Slot::TailParam(i)) => {
                                        let i = *i + tco_env_offset;
                                        match (param_allocs.get(i), tco_owns.get(i).copied().flatten()) {
                                            (Some(&alloc), Some(owns)) => {
                                                let owns = self.builder.load(self.context.bool_type(), owns, "append_owns").into_int_value();
                                                let expected = self
                                                    .builder
                                                    .build_select(owns, with_slot, i32_ty.const_zero(), "append_expected")
                                                    .unwrap()
                                                    .into_int_value();
                                                Some((alloc, expected))
                                            }
                                            _ => None,
                                        }
                                    }
                                };
                                if let (Some(parts), Some((slot, expected))) = (parts, target) {
                                    let (result, moved) = self.compile_inline_append(&parts, slot, expected);
                                    for m in &plan.members {
                                        if let Some(old) = temp_map.get_mut(m) {
                                            moved_strings.push((*m, *old));
                                            *old = moved;
                                        }
                                    }
                                    temp_map.insert(*dst, result);
                                    continue;
                                }
                            }
                            if matches!(intrinsic, lir::Intrinsic::StringBuildN) {
                                let parts: Option<Vec<(BasicValueEnum<'ctx>, Option<&Type>)>> = args
                                    .iter()
                                    .map(|a| match interp_scalar.get(a) {
                                        Some(src) => temp_map.get(src).map(|v| (*v, func.temp_types.get(src))),
                                        None => temp_map.get(a).map(|v| (*v, None)),
                                    })
                                    .collect();
                                if let Some(parts) = parts {
                                    let result = self.compile_direct_build(&parts).or_else(|| {
                                        args.iter()
                                            .any(|a| interp_scalar.contains_key(a))
                                            .then(|| self.compile_string_build_typed(&parts))
                                    });
                                    if let Some(result) = result {
                                        temp_map.insert(*dst, result);
                                        continue;
                                    }
                                }
                            }
                            // Recover each argument's static type so intrinsics can
                            // dispatch correctly (e.g. ToString of Str vs tagged ptr).
                            let arg_tys: Vec<Type> = args
                                .iter()
                                .map(|a| func.temp_types.get(a).cloned().unwrap_or(Type::Null))
                                .collect();
                            let arg_vals: Vec<BasicValueEnum> = args
                                .iter()
                                .filter_map(|a| temp_map.get(a).copied())
                                .inspect(|v| debug_assert!(!v.is_struct_value(), "flat nullable temp passed to an intrinsic"))
                                .collect();
                            // STAGE 3: the per-operand physical representation (from `func.repr`) so
                            // repr-deciding intrinsics (Push) dispatch on the proven repr instead of
                            // re-deriving from the static type.
                            let arg_reprs: Vec<lin_ir::repr::Repr> =
                                args.iter().map(|a| func.repr_of(*a)).collect();
                            // Whether the ownership pass took each operand's class: it then owns the operand's
                            // reference accounting, so an intrinsic that consumes an operand must really drop it.
                            let arg_taken: Vec<bool> = args.iter().map(|a| func.rc_taken.contains(a)).collect();
                            let result = self.compile_ir_intrinsic(intrinsic, &arg_vals, &arg_tys, &arg_reprs, &arg_taken, ret_ty);
                            temp_map.insert(*dst, result);
                        }
                        Instruction::MakeObject { dst, fields, spreads, computed_fields, order, ty, stack } => {
                            // Entries in SOURCE order (ADR-027): a later entry — explicit, computed or
                            // spread — overrides an earlier one. A synthesized literal with no recorded
                            // order uses the legacy spreads → fields → computed order.
                            let entry_order: Vec<lin_check::typed_ir::ObjEntry> = if order.is_empty() {
                                lin_check::typed_ir::default_obj_entry_order(fields.len(), spreads.len(), computed_fields.len())
                            } else {
                                order.clone()
                            };
                            // Typed index-signature map `{ K: V }` (ADR-026 + numeric-key): allocate
                            // a hashed `LinMap` and insert each entry. For String-keyed maps a static
                            // key is an interned LinString; for Int-keyed maps a static key is a raw
                            // i64 constant (encoded as its decimal string in the IR field name, parsed
                            // back here). Spreads merge a map-typed source; computed keys `[expr]:`
                            // insert a runtime key.
                            if let Type::Map { key: map_key_ty, value: elem_ty, .. } = ty {
                                let cap = i32_ty.const_int((fields.len() + computed_fields.len()).max(1) as u64, false);
                                let key_kind_val = i32_ty.const_int(
                                    (if **map_key_ty == Type::Int32 && **elem_ty == Type::Int32 { 3 }
                                    else if map_key_ty.is_dense_int_key() { 2 }
                                    else if map_key_ty.is_int_map_key() { 1 }
                                    else { 0 })
                                    // KEY_FLAG_UNSIGNED (0x100): the runtime formats an unsigned key as u64.
                                    | (if map_key_ty.is_unsigned_map_key() { 0x100 } else { 0 }),
                                    false,
                                );
                                let map_alloc = |this: &mut Self| {
                                    this.builder
                                        .call(this.rt.map_alloc, &[cap.into(), key_kind_val.into()], "ir_map")
                                        .try_as_basic_value().unwrap_basic()
                                };
                                let mut pins = Vec::new();
                                let mut first_entry = 0;
                                let mut reused = None;
                                if let (Some(plan), Some(ObjEntry::Spread(i))) = (spread_reuses.get(dst), entry_order.first()) {
                                    let src = temp_map.get(&spreads[*i]).copied().filter(|v| v.is_pointer_value());
                                    let target = self.overwritten_slot(func, plan, ty, &temp_map, &mut ir_global_vals, (&param_allocs, &tco_owns, tco_env_offset));
                                    if let (Some(src), Some((slot, expected))) = (src, target) {
                                        let later: Vec<lir::Temp> = fields.iter().map(|(_, t)| *t)
                                            .chain(spreads.iter().enumerate().filter(|(j, _)| j != i).map(|(_, t)| *t))
                                            .chain(computed_fields.iter().flat_map(|(k, v)| [*k, *v]))
                                            .collect();
                                        pins = self.pin_operands(func, &later, &mut temp_map);
                                        let take = self.get_or_declare_fn("lin_map_take",
                                            ptr_ty.fn_type(&[ptr_ty.into(), i32_ty.into(), ptr_ty.into()], false));
                                        let taken = self.builder.call(take, &[src.into(), expected.into(), slot.into()], "ir_map_take")
                                            .try_as_basic_value().unwrap_basic();
                                        let merge_fn = self.get_or_declare_fn("lin_map_merge",
                                            void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                                        let s_ty = func.temp_types.get(&spreads[*i]).cloned().unwrap_or(Type::Null);
                                        let cur_fn = ir_fn_to_llvm[&func.id];
                                        reused = Some(self.take_or_copy(taken, cur_fn, |this| {
                                            let map = map_alloc(this);
                                            this.emit_spread_merge(merge_fn, map.into_pointer_value(), src, &s_ty, cur_fn);
                                            map
                                        }));
                                        first_entry = 1;
                                    }
                                }
                                let map_ptr = reused.unwrap_or_else(|| map_alloc(self)).into_pointer_value();
                                for entry in &entry_order[first_entry..] {
                                    match *entry {
                                        lin_check::typed_ir::ObjEntry::Spread(i) => {
                                            // Merge a map-typed spread source (e.g. `{ ...acc, [k]: v }`).
                                            let s = &spreads[i];
                                            if let Some(&sv) = temp_map.get(s) {
                                                if sv.is_pointer_value() {
                                                    let merge_fn = self.get_or_declare_fn("lin_map_merge",
                                                        void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                                                    let s_ty = func.temp_types.get(s).cloned().unwrap_or(Type::Null);
                                                    let cur_fn = ir_fn_to_llvm[&func.id];
                                                    self.emit_spread_merge(merge_fn, map_ptr, sv, &s_ty, cur_fn);
                                                }
                                            }
                                        }
                                        lin_check::typed_ir::ObjEntry::Field(i) => {
                                            let (key, val_temp) = &fields[i];
                                            let Some(&val) = temp_map.get(val_temp) else { continue };
                                            let val_ty = func.temp_types.get(val_temp).cloned().unwrap_or(Type::Null);
                                            let cur_fn = ir_fn_to_llvm[&func.id];
                                            let (tagged, release_after) = self.map_literal_value_tagged_repr(val, &val_ty, elem_ty, &func.repr_of(*val_temp), cur_fn);
                                            if map_key_ty.is_int_map_key() {
                                                // Key was stored as its decimal string representation in
                                                // the IR; parse it back to an i64 constant for map_set_int.
                                                let key_i64: i64 = key.parse().expect("int-map IR key must be a decimal i64");
                                                let key_val = i64_ty.const_int(key_i64 as u64, true);
                                                self.builder.call(self.rt.map_set_int, &[map_ptr.into(), key_val.into(), tagged.into()], "");
                                            } else {
                                                let key_str = self.compile_string_lit(key).into_pointer_value();
                                                self.builder.call(self.rt.map_set, &[map_ptr.into(), key_str.into(), tagged.into()], "");
                                            }
                                            if release_after {
                                                self.builder.call(self.rt.tagged_release, &[tagged.into()], "");
                                            }
                                        }
                                        lin_check::typed_ir::ObjEntry::Computed(i) => {
                                            // Computed (runtime-expression) key: `lin_map_set_int` for
                                            // integer-keyed maps, else `lin_map_set`.
                                            let (key_temp, val_temp) = &computed_fields[i];
                                            let (Some(&key_val), Some(&val)) = (temp_map.get(key_temp), temp_map.get(val_temp)) else { continue };
                                            let val_ty = func.temp_types.get(val_temp).cloned().unwrap_or(Type::Null);
                                            let key_ty = func.temp_types.get(key_temp).cloned().unwrap_or(Type::Str);
                                            let cur_fn = ir_fn_to_llvm[&func.id];
                                            let (tagged, release_after) = self.map_literal_value_tagged_repr(val, &val_ty, elem_ty, &func.repr_of(*val_temp), cur_fn);
                                            if map_key_ty.is_int_map_key() {
                                                // Same widening as `m[k] = v` / `m[k]` (zero-extends an
                                                // unsigned key), so the inserted key reads back.
                                                let i64_key = self.int_map_key_to_i64(key_val, &key_ty);
                                                self.builder.call(self.rt.map_set_int, &[map_ptr.into(), i64_key.into(), tagged.into()], "");
                                            } else {
                                                // key_val is a LinString* (the evaluated key expression); a
                                                // boxed (union-typed) key is unboxed to its LinString* first.
                                                // lin_map_set retains value inner; key is not consumed here.
                                                let key_ptr = if Self::is_union_type(&key_ty) && key_val.is_pointer_value() {
                                                    self.builder.call(self.rt.unbox_ptr, &[key_val.into()], "ir_ckey_unbox").try_as_basic_value().unwrap_basic().into_pointer_value()
                                                } else if key_val.is_pointer_value() {
                                                    key_val.into_pointer_value()
                                                } else {
                                                    self.compile_ir_coerce(key_val, &key_ty, &Type::Str).into_pointer_value()
                                                };
                                                self.builder.call(self.rt.map_set, &[map_ptr.into(), key_ptr.into(), tagged.into()], "");
                                            }
                                            if release_after {
                                                self.builder.call(self.rt.tagged_release, &[tagged.into()], "");
                                            }
                                        }
                                    }
                                }
                                self.unpin_operands(func, pins, &mut temp_map);
                                temp_map.insert(*dst, map_ptr.into());
                                continue;
                            }
                            // Sealed record (Stages 1–2): allocate the packed struct and store each
                            // field by offset — no string keys, no per-field box. Only a no-spread
                            // literal whose field set EXACTLY matches the type qualifies (a spread
                            // would add unknown fields → keep boxed; the checker only produces a
                            // sealed literal type when the fields line up). If a field value is
                            // missing (shouldn't happen for a well-typed sealed literal), fall
                            // through to the boxed path for safety.
                            //
                            // Each field's lowered temp is BORROWED (owned by a lowerer temp that is
                            // released at scope exit), so `already_owned = false`: `sealed_construct`
                            // retains heap fields it stores verbatim, and folds in any
                            // representation-changing coerce (e.g. an unsealed `{x,y}` literal into a
                            // nested sealed `Pt` field) as fresh-owned automatically.
                            // STAGE 3: the packed-vs-boxed decision is read from `func.repr` (the
                            // representation-inference pass already folded in the `sealed_scalar_fields`
                            // gate AND the no-spread/all-present check via `make_object_repr`). When the
                            // pass labelled this temp `Packed(PackedStruct)`, construct the packed struct;
                            // otherwise fall through to the boxed `LinObject` path. (Oracle-proven byte
                            // identical to the former `sealed_scalar_fields(ty) && all_present` gate.)
                            let repr = func.repr_of(*dst);
                            // By-value storage a `$copy` entry fills in.
                            if let (Some(layout), true) = (repr.copy_layout(), fields.is_empty() && spreads.is_empty() && computed_fields.is_empty()) {
                                let storage = self.copy_storage(layout, llvm_fn);
                                temp_map.insert(*dst, storage.into());
                                continue;
                            }
                            if let Some(layout @ lin_ir::repr::Layout::SumNode { sum_ty }) = repr.copy_layout() {
                                // `lin_ir::copy` only leaves a literal that names its variant to be built in place.
                                if let Some(disc_val) = lin_ir::copy::sum_literal_variant(func, sum_ty, fields) {
                                    let field_vals: Vec<(String, BasicValueEnum<'ctx>, Type)> = fields
                                        .iter()
                                        .filter_map(|(k, t)| temp_map.get(t).map(|v| (k.clone(), *v, func.temp_types.get(t).cloned().unwrap_or(Type::Null))))
                                        .collect();
                                    let node = self.sumnode_construct_copy(layout, &disc_val, &field_vals, llvm_fn);
                                    temp_map.insert(*dst, node.into());
                                    continue;
                                }
                            }
                            // UNBOXED SUM TYPE (unboxed-sumtype Stage 1): when the pass labelled this
                            // temp `Packed(SumNode)`, construct a `SumNode` directly — store the
                            // inline variant tag + each scalar payload field by offset (no string keys,
                            // no box). The variant is identified by the literal's discriminant value,
                            // which is the `StrLit` static type of the discriminant field's temp.
                            if let Some(sum_ty) = repr.sumnode_sum_ty() {
                                let sum_ty = sum_ty.clone();
                                if let Some(disc_key) = Self::sum_type_discriminant(&sum_ty) {
                                    // Find the discriminant value from the literal field's StrLit type.
                                    let disc_val = fields.iter().find_map(|(k, t)| {
                                        if k == &disc_key {
                                            match func.temp_types.get(t) {
                                                Some(Type::StrLit(s)) => Some(s.clone()),
                                                _ => None,
                                            }
                                        } else {
                                            None
                                        }
                                    });
                                    if let Some(disc_val) = disc_val {
                                        let all_disc = fields.iter().all(|(k, _)| k == &disc_key);
                                        if all_disc && module.immutable_value(&sum_ty) {
                                            if let Some(node) = self.static_sum_node(&sum_ty, &disc_val) {
                                                temp_map.insert(*dst, node);
                                                continue;
                                            }
                                        }
                                        let field_vals: Vec<(String, BasicValueEnum<'ctx>, Type, Option<lin_ir::repr::Repr>)> = fields
                                            .iter()
                                            .filter_map(|(k, t)| {
                                                temp_map.get(t).map(|v| {
                                                    let vty = func.temp_types.get(t).cloned().unwrap_or(Type::Null);
                                                    (k.clone(), *v, vty, Some(func.repr_of(*t).clone()))
                                                })
                                            })
                                            .collect();
                                        let node = self.sumnode_construct(&sum_ty, &disc_val, &field_vals);
                                        temp_map.insert(*dst, node);
                                        continue;
                                    }
                                }
                                // Fall through to the boxed path if the discriminant could not be
                                // resolved statically (fail-safe — should not happen for a sum literal).
                            }
                            if let Some(sf) = repr.packed_struct_fields() {
                                {
                                    let field_vals: Vec<(String, BasicValueEnum<'ctx>, Type, bool)> = fields.iter().enumerate().filter_map(|(fi, (k, t))| {
                                        // A key written twice keeps its last value (the earlier operand stays
                                        // owned by the pass and is never stored).
                                        if fields[fi + 1..].iter().any(|(k2, _)| k2 == k) {
                                            return None;
                                        }
                                        if temp_map.get(t).is_none() {
                                            debug_assert!(
                                                !lin_ir::rc_insert::record_literal_field_moves(func, *dst, fields, fi),
                                                "a record literal field the pass treats as moved has no value to store"
                                            );
                                        }
                                        temp_map.get(t).map(|v| {
                                            let vty = func.temp_types.get(t).cloned().unwrap_or(Type::Null);
                                            // Stage 7 / D2: a RAW nullable sealed record bound for a tagged slot
                                            // is boxed fresh here (its repr is only known at this site); the
                                            // owned box is then released after the slot copied it.
                                            let tagged_slot = sf.get(k).is_some_and(|t| Self::field_slot(t).is_tagged());
                                            if tagged_slot
                                                && v.is_pointer_value()
                                                && Self::nullable_sealed_record_type(&vty).is_some()
                                                && func.repr_of(*t).nullable_record_fields().is_some()
                                            {
                                                let boxed = self.box_value_repr(*v, &vty, true);
                                                return (k.clone(), boxed, sf.get(k).cloned().unwrap_or(Type::TypeVar(u32::MAX)), true);
                                            }
                                            let moved = lin_ir::rc_insert::record_literal_field_moves(func, *dst, fields, fi);
                                            (k.clone(), *v, vty, moved)
                                        })
                                    }).collect();
                                    // Sealed-records Stage 4: the escape analysis proved this
                                    // construction non-escaping → stack-allocate (reused entry-block
                                    // alloca, immortal refcount, no heap, no per-iteration growth).
                                    // Extra defensive gate: only when ALL fields are unboxed scalars
                                    // (no heap field needs RC) — the escape pass only sets `stack`
                                    // for all-scalar records, but re-check here so a heap-field record
                                    // can never reach the alloca path.
                                    let static_obj = if !*stack && !repr.is_copy() && module.immutable_value(ty) {
                                        self.static_record(sf, &field_vals)
                                    } else {
                                        None
                                    };
                                    let obj = if let Some(p) = static_obj {
                                        p
                                    } else if (*stack || repr.is_copy()) && sf.values().all(Self::is_sealed_scalar_field) {
                                        self.sealed_construct_stack(sf, &field_vals, llvm_fn)
                                    } else if *stack && fields.is_empty() {
                                        // Destination-passing shell: stack storage a `$dps` call fills in.
                                        self.sealed_shell_stack(sf, llvm_fn)
                                    } else if *stack {
                                        // Inside a `$dps` entry: the returned record is built into the caller's
                                        // destination, its leading parameter.
                                        debug_assert!(func.name.as_deref().is_some_and(lin_ir::dps::is_dps_name));
                                        let dest = llvm_fn.get_nth_param(0).expect("a $dps entry has a destination").into_pointer_value();
                                        self.sealed_construct_into(dest, sf, &field_vals)
                                    } else {
                                        let reuse = record_reuses.get(dst).and_then(|plan| {
                                            let record = match plan.source {
                                                Some(x) => Some(temp_map.get(&x).filter(|v| v.is_pointer_value())?.into_pointer_value()),
                                                None => None,
                                            };
                                            let (slot, expected) = self.overwritten_slot(func, &plan.reuse, ty, &temp_map, &mut ir_global_vals, (&param_allocs, &tco_owns, tco_env_offset))?;
                                            let old = record.unwrap_or_else(|| self.record_in_slot(slot));
                                            Some((RecordTarget { old, slot, expected }, plan))
                                        });
                                        match reuse {
                                            Some((target, plan)) => self.record_reuse_or_build(target, sf, &field_vals, &plan.unchanged, llvm_fn),
                                            None => self.sealed_construct(sf, &field_vals),
                                        }
                                    };
                                    temp_map.insert(*dst, obj);
                                    continue;
                                }
                            }
                            // Right-size the capacity. For a plain (no-spread) literal the final
                            // size is exactly the field count (after de-duplicating literal keys,
                            // below). With spreads the final size is unknown (spread sources add
                            // fields), so keep some headroom and let the buffer grow on demand.
                            let cap_hint = if spreads.is_empty() {
                                fields.len()
                            } else {
                                fields.len() + 4
                            };
                            let cap = i32_ty.const_int(cap_hint as u64, false);
                            // Phase 2: open (non-sealed) objects use LinMap* (TAG_MAP) as the
                            // backing store. KEY_KIND_STRING = 0.
                            let i32_zero = i32_ty.const_int(0, false);
                            let obj_ptr = self.builder.call(self.rt.map_alloc, &[cap.into(), i32_zero.into()], "ir_map").try_as_basic_value().unwrap_basic().into_pointer_value();
                            // Phase 2: all fields go through lin_map_set via build_tagged_val_alloca.
                            // The inline GEP path is dropped (it was LinObject-layout-specific).
                            // De-duplicate: for a no-spread literal keep only the LAST occurrence of
                            // each key (last-wins semantics). With spreads use lin_map_set always.
                            let use_fresh = spreads.is_empty();
                            let last_idx: std::collections::HashMap<&String, usize> = if use_fresh {
                                let mut m = std::collections::HashMap::new();
                                for (i, (key, _)) in fields.iter().enumerate() {
                                    m.insert(key, i);
                                }
                                m
                            } else {
                                std::collections::HashMap::new()
                            };

                            // Fields and spreads in SOURCE order (ADR-027): a later spread overrides
                            // an earlier explicit field and vice versa (spec §3.3).
                            for entry in &entry_order {
                                let idx = match *entry {
                                    lin_check::typed_ir::ObjEntry::Field(i) => i,
                                    lin_check::typed_ir::ObjEntry::Computed(_) => continue,
                                    lin_check::typed_ir::ObjEntry::Spread(i) => {
                                        // A spread source typed AnyVal/union arrives boxed (a
                                        // TaggedVal*) — unbox to the raw LinMap* before merging.
                                        let s = &spreads[i];
                                        if let Some(&sv) = temp_map.get(s) {
                                            if sv.is_pointer_value() {
                                                let merge_fn = self.get_or_declare_fn("lin_map_merge",
                                                    void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                                                let s_ty = func.temp_types.get(s).cloned().unwrap_or(Type::Null);
                                                let cur_fn = ir_fn_to_llvm[&func.id];
                                                self.emit_spread_merge(merge_fn, obj_ptr, sv, &s_ty, cur_fn);
                                            }
                                        }
                                        continue;
                                    }
                                };
                                let (key, val_temp) = &fields[idx];
                                // Skip earlier duplicates in the no-spread fast path so only the
                                // last write for a key is materialised (last-wins).
                                if use_fresh && last_idx.get(key) != Some(&idx) {
                                    continue;
                                }
                                if let Some(&val) = temp_map.get(val_temp) {
                                    let key_str = self.compile_string_lit(key).into_pointer_value();
                                    let val_ty = func.temp_types.get(val_temp).cloned().unwrap_or(Type::Null);
                                    // UNBOXED SUM TYPE: a sum-typed field value is a `*SumNode`.
                                    // Wrap still-packed by-pointer in a TAG_SUMNODE box (O(1)).
                                    if Self::is_sum_type(&val_ty)
                                        || Self::nullable_sum_type(&val_ty).is_some()
                                    {
                                        let keep_packed = val.is_pointer_value();
                                        let stored = if keep_packed {
                                            self.compile_ir_box_keep_sumnode(val)
                                        } else {
                                            self.box_value(val, &val_ty)
                                        };
                                        // PERFORMANCE.md § Nullable sums: a null `S | Null` value stores as Null (the null
                                        // box), not a TAG_SUMNODE box around a null node.
                                        let set_val: BasicValueEnum<'ctx> = if keep_packed && Self::nullable_sum_type(&val_ty).is_some() {
                                            let pi = self.builder.ptr_to_int(val.into_pointer_value(), i64_ty, "ns_fld_p2i");
                                            let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "ns_fld_isnull");
                                            self.builder.select(is_null, ptr_ty.const_null(), stored.into_pointer_value(), "ns_fld_val").into()
                                        } else {
                                            stored
                                        };
                                        self.builder.call(self.rt.map_set, &[obj_ptr.into(), key_str.into(), set_val.into()], "");
                                        if stored.is_pointer_value() {
                                            if keep_packed {
                                                let free_shell = self.get_or_declare_fn(
                                                    "lin_tagged_free_box",
                                                    self.context.void_type().fn_type(&[ptr_ty.into()], false),
                                                );
                                                self.builder.call(free_shell, &[stored.into()], "");
                                            } else {
                                                self.builder.call(self.rt.tagged_release, &[stored.into()], "");
                                            }
                                        }
                                        continue;
                                    }
                                    // (#130) A RAW nullable sealed record (`{…} | Null`, repr
                                    // Packed(NullableRecord)) is a bare struct pointer, NOT a TaggedVal*
                                    // — the union-typed pass-through below would store the struct's
                                    // refcount word as a tag. Box it (fresh +1; map_set retains, so
                                    // release ours).
                                    if func.repr_of(*val_temp).nullable_record_fields().is_some()
                                        && val.is_pointer_value()
                                        && Self::nullable_sealed_record_type(&val_ty).is_some()
                                    {
                                        let boxed = self.box_value_repr(val, &val_ty, true);
                                        self.builder.call(self.rt.map_set, &[obj_ptr.into(), key_str.into(), boxed.into()], "");
                                        self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                                        continue;
                                    }
                                    // All other fields: build a stack TaggedVal and call lin_map_set.
                                    // A union/AnyVal-typed value is already a boxed TaggedVal* — pass
                                    // it directly. A concrete value is wrapped in a stack TaggedVal.
                                    let tagged = if Self::is_union_type(&val_ty) && val.is_pointer_value() {
                                        val.into_pointer_value()
                                    } else {
                                        self.build_tagged_val_alloca(&val, &val_ty)
                                    };
                                    self.builder.call(self.rt.map_set, &[obj_ptr.into(), key_str.into(), tagged.into()], "");
                                    // lin_map_set copies the TaggedVal and retains the inner; the
                                    // stack alloca is reclaimed automatically — no release needed.
                                }
                            }
                            let _ = ty;
                            temp_map.insert(*dst, obj_ptr.into());
                        }
                        Instruction::MakeArray { dst, elements, elem_ty, .. } if self.static_arrays.inits.contains_key(&(func.id, *dst)) => {
                            let slot = self.static_arrays.inits[&(func.id, *dst)];
                            let (hdr, data) = self.static_array_storage(slot);
                            let llvm_elem_ty = self.llvm_type(elem_ty);
                            for (i, e_temp) in elements.iter().enumerate() {
                                if let Some(&ev) = temp_map.get(e_temp) {
                                    let p = unsafe { self.builder.in_bounds_gep(llvm_elem_ty, data, &[i64_ty.const_int(i as u64, false)], "sarr_elem_p") };
                                    let st = self.builder.store(p, ev);
                                    self.tbaa_tag_elem_instr(st, elem_ty);
                                }
                            }
                            temp_map.insert(*dst, hdr.into());
                        }
                        Instruction::MakeArray { dst, elements, spreads, elem_ty } => {
                            if let Some(list) = const_lists.shared.get(dst) {
                                temp_map.insert(*dst, self.const_list_global(list).into());
                                continue;
                            }
                            if let Some(list) = const_lists.copied.get(dst) {
                                let copy = self.copy_const_list(list);
                                temp_map.insert(*dst, copy);
                                continue;
                            }
                            if const_lists.inside_copied.contains(dst) {
                                continue;
                            }
                            let cap = i64_ty.const_int(elements.len().max(4) as u64, false);
                            // Sealed-record array: always 0xFD POINTER-BACKED --
                            //   lin_sealed_ptr_array_alloc_d(cap, named_desc, heap_desc); each slot is an 8-byte
                            //   struct pointer and lin_sealed_ptr_array_push retains the struct (+1).
                            //   Array and temp are independent owners; mutations to the original temp
                            //   are visible through arr[i] (reference semantics). (The runtime may
                            //   later repack such an array to a contiguous 0xFE buffer, but only
                            //   inside `frozen()`.)
                            //
                            // The packed-sealed-array decision comes from `func.repr` (the pass's
                            // `make_array_repr` already applied the `sealed_array_elem` gate: sealed
                            // element with all-packable fields). The flat-scalar-vs-boxed split below
                            // is the ORTHOGONAL pre-existing flat-array path (assume sites dispatch
                            // on the array TYPE), which repr does not own, so it stays type-driven.
                            let arr_repr = func.repr_of(*dst);
                            let llvm_fn_here = ir_fn_to_llvm[&func.id];
                            // The first part, its count when unshared and the variable being overwritten.
                            let reuse = spread_reuses.get(dst).and_then(|plan| {
                                let src = temp_map.get(&spreads[0].1).copied().filter(|v| v.is_pointer_value())?;
                                let (slot, expected) = self.overwritten_slot(func, plan, func.temp_types.get(dst)?, &temp_map, &mut ir_global_vals, (&param_allocs, &tco_owns, tco_env_offset))?;
                                Some((src, slot, expected))
                            });
                            let first_spread = usize::from(reuse.is_some());
                            let cap = match reuse {
                                None => self.literal_capacity(func, spreads, elements.len(), &temp_map).unwrap_or(cap),
                                Some(_) => cap,
                            };
                            let mut pins = Vec::new();
                            if reuse.is_some() {
                                // A keep-packed element is a raw node with a reference of its own, not a box.
                                let later: Vec<lir::Temp> = spreads[1..]
                                    .iter()
                                    .map(|(_, t)| *t)
                                    .chain(elements.iter().copied().filter(|e| !kp_array_elem_coerce.contains(e)))
                                    .collect();
                                pins = self.pin_operands(func, &later, &mut temp_map);
                            }
                            let arr = if let Some(fields) = arr_repr.packed_sealed_array_layout() {
                                let fields = fields.clone();
                                let arr_v = match reuse {
                                    Some((src, slot, expected)) => {
                                        let desc = self.sealed_named_descriptor(&fields);
                                        let taken = self.array_take(src, slot, expected, 0xFD, desc);
                                        self.take_or_copy(taken, llvm_fn_here, |this| {
                                            let cap = this.spread_capacity(src, elements.len());
                                            let arr = this.sealed_ptr_array_alloc(cap, &fields, "ir_sptrr");
                                            let spread_fn = this.get_or_declare_fn(
                                                "lin_sealed_ptr_array_spread_into",
                                                void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                                            this.builder.call(spread_fn, &[arr.into(), src.into()], "");
                                            arr
                                        })
                                    }
                                    None => self.sealed_ptr_array_alloc(cap, &fields, "ir_sptrr"),
                                };
                                let push_fn = self.get_or_declare_fn(
                                    "lin_sealed_ptr_array_push",
                                    self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                                let spread_fn = if !spreads.is_empty() {
                                    Some(self.get_or_declare_fn(
                                        "lin_sealed_ptr_array_spread_into",
                                        void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false)))
                                } else { None };
                                let mut spread_idx = first_spread;
                                let mut spread_here = |this: &mut Self, upto: usize, spread_idx: &mut usize| {
                                    while *spread_idx < spreads.len() && spreads[*spread_idx].0 <= upto {
                                        let (_, s_temp) = &spreads[*spread_idx];
                                        if let Some(&sv) = temp_map.get(s_temp) {
                                            let s_ty = func.temp_types.get(s_temp).cloned().unwrap_or(Type::Null);
                                            let src = if Self::is_union_type(&s_ty) {
                                                this.builder.call(this.rt.unbox_ptr, &[sv.into()], "ir_spread_unbox").try_as_basic_value().unwrap_basic()
                                            } else { sv };
                                            this.builder.call(spread_fn.unwrap(), &[arr_v.into(), src.into()], "");
                                        }
                                        *spread_idx += 1;
                                    }
                                };
                                for (elem_idx, e_temp) in elements.iter().enumerate() {
                                    spread_here(self, elem_idx, &mut spread_idx);
                                    if let Some(&ev) = temp_map.get(e_temp) {
                                        self.builder.call(push_fn, &[arr_v.into(), ev.into()], "");
                                    }
                                }
                                spread_here(self, usize::MAX, &mut spread_idx);
                                arr_v
                            } else if Self::is_flat_scalar(elem_ty) || matches!(elem_ty, Type::Bool) {
                                let suffix = Self::flat_suffix(elem_ty);
                                let alloc_fn = self.get_or_declare_fn(
                                    &format!("lin_flat_array_alloc_{}", suffix),
                                    ptr_ty.fn_type(&[i64_ty.into()], false));
                                let arr_v = match reuse {
                                    Some((src, slot, expected)) => {
                                        let tag = self.flat_elem_tag(elem_ty);
                                        let taken = self.array_take(src, slot, expected, tag, ptr_ty.const_null());
                                        self.take_or_copy(taken, llvm_fn_here, |this| {
                                            let cap = this.spread_capacity(src, elements.len());
                                            let arr = this.builder.call(alloc_fn, &[cap.into()], "ir_farr").try_as_basic_value().unwrap_basic();
                                            let concat = this.get_or_declare_fn(
                                                &format!("lin_flat_array_concat_into_{}", suffix),
                                                void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                                            this.builder.call(concat, &[arr.into(), src.into()], "");
                                            arr
                                        })
                                    }
                                    None => {
                                        let arr = self.builder.call(alloc_fn, &[cap.into()], "ir_farr").try_as_basic_value().unwrap_basic();
                                        self.mark_flat_array_alloc_call(arr);
                                        arr
                                    }
                                };
                                let flat_concat_fn = if !spreads.is_empty() {
                                    Some(self.get_or_declare_fn(
                                        &format!("lin_flat_array_concat_into_{}", suffix),
                                        void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false)))
                                } else { None };
                                let mut spread_idx = first_spread;
                                for (elem_idx, e_temp) in elements.iter().enumerate() {
                                    while spread_idx < spreads.len() && spreads[spread_idx].0 <= elem_idx {
                                        let (_, s_temp) = &spreads[spread_idx];
                                        if let Some(&sv) = temp_map.get(s_temp) {
                                            self.builder.call(flat_concat_fn.unwrap(), &[arr_v.into(), sv.into()], "");
                                        }
                                        spread_idx += 1;
                                    }
                                    if let Some(&ev) = temp_map.get(e_temp) {
                                        self.flat_array_push(arr_v, ev, elem_ty);
                                    }
                                }
                                while spread_idx < spreads.len() {
                                    let (_, s_temp) = &spreads[spread_idx];
                                    if let Some(&sv) = temp_map.get(s_temp) {
                                        self.builder.call(flat_concat_fn.unwrap(), &[arr_v.into(), sv.into()], "");
                                    }
                                    spread_idx += 1;
                                }
                                arr_v
                            } else {
                                let tagged_alloc = |this: &mut Self, cap: inkwell::values::IntValue<'ctx>| match func.temp_types.get(dst) {
                                    Some(arr_ty) => this.tagged_array_alloc(cap, arr_ty, "ir_arr"),
                                    None => this.builder.call(this.rt.array_alloc, &[cap.into()], "ir_arr").try_as_basic_value().unwrap_basic(),
                                };
                                let arr_v = match reuse {
                                    Some((src, slot, expected)) => {
                                        let taken = self.array_take(src, slot, expected, 0xFF, ptr_ty.const_null());
                                        self.take_or_copy(taken, llvm_fn_here, |this| {
                                            let cap = this.spread_capacity(src, elements.len());
                                            let arr = tagged_alloc(this, cap);
                                            let spread_fn = this.get_or_declare_fn(
                                                "lin_array_spread_into",
                                                void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                                            this.builder.call(spread_fn, &[arr.into(), src.into()], "");
                                            arr
                                        })
                                    }
                                    None => tagged_alloc(self, cap),
                                };
                                let packed_sum_arr_elem: Option<Type> = match func.temp_types.get(dst) {
                                    Some(Type::Array(e)) if Self::is_sum_type(e) => Some((**e).clone()),
                                    _ => None,
                                };
                                let spread_fn = if !spreads.is_empty() {
                                    Some(self.get_or_declare_fn(
                                        "lin_array_spread_into",
                                        void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false)))
                                } else { None };
                                let mut spread_idx = first_spread;
                                let mut boxed_nr_shells: Vec<lin_ir::ir::Temp> = Vec::new();
                                for (elem_idx, e_temp) in elements.iter().enumerate() {
                                    while spread_idx < spreads.len() && spreads[spread_idx].0 <= elem_idx {
                                        let (_, s_temp) = &spreads[spread_idx];
                                        if let Some(&sv) = temp_map.get(s_temp) {
                                            let s_ty = func.temp_types.get(s_temp).cloned().unwrap_or(Type::Null);
                                            let src = if Self::is_union_type(&s_ty) {
                                                self.builder.call(self.rt.unbox_ptr, &[sv.into()], "ir_spread_unbox").try_as_basic_value().unwrap_basic()
                                            } else { sv };
                                            self.builder.call(spread_fn.unwrap(), &[arr_v.into(), src.into()], "");
                                        }
                                        spread_idx += 1;
                                    }
                                    if let Some(&ev) = temp_map.get(e_temp) {
                                        let er = func.repr_of(*e_temp);
                                        if ev.is_pointer_value() && kp_array_elem_coerce.contains(e_temp) {
                                            self.sum_array_push_owned_inline(arr_v, ev.into_pointer_value());
                                        } else if ev.is_pointer_value()
                                            && Self::is_union_type(elem_ty)
                                            && (er.nullable_record_fields().is_some() || er.packed_struct_fields().is_some())
                                        {
                                            // Raw sealed pointer (or null) into a union-typed slot (PERFORMANCE.md § Nullable records).
                                            self.push_raw_nullable_record(arr_v, ev.into_pointer_value());
                                        } else if let Some(sum_ty) = packed_sum_arr_elem.as_ref().filter(|_| {
                                            ev.is_pointer_value()
                                                && !kp_array_elem_coerce.contains(e_temp)
                                                && er.sumnode_sum_ty().is_none()
                                                && er.nullable_sumnode_sum_ty().is_none()
                                        }) {
                                            // A boxed element of a sum-typed array literal (a materialised
                                            // map from an object literal, or a node already boxed): project
                                            // it to a node ONCE here and store it keep-packed, so every later
                                            // element read is a zero-copy unwrap instead of a re-projection.
                                            // The array takes over the box's payload reference, so that
                                            // reference is dropped once the node owns its own; the shell is
                                            // still freed by the IR's `FreeBoxShell`.
                                            let node = self.sumnode_project_from_boxed(ev, sum_ty, sum_ty, llvm_fn);
                                            let kp_box = self.compile_ir_box_keep_sumnode(node);
                                            self.push_tagged_val(arr_v, kp_box, elem_ty);
                                            let free_box = self.get_or_declare_fn("lin_tagged_free_box",
                                                void_ty.fn_type(&[ptr_ty.into()], false));
                                            self.builder.call(free_box, &[kp_box.into()], "");
                                            let rel_payload = self.get_or_declare_fn("lin_tagged_release_payload",
                                                void_ty.fn_type(&[ptr_ty.into()], false));
                                            self.builder.call(rel_payload, &[ev.into()], "");
                                        } else {
                                            self.tagged_array_push_value(arr_v, ev, elem_ty);
                                            // A boxed element whose static type is a raw nullable record (an element read
                                            // out of a boxed `T[] | Null`): the slot copies the box's payload reference and
                                            // the shell is left over. The ownership model counts no shell for that type, so
                                            // free it here, once per box, after every slot has copied it (#613). Only when
                                            // nothing else uses the box (its other uses are the retains that pin it for these
                                            // slots): a later read or release of it would touch the freed shell.
                                            let ety = func.temp_types.get(e_temp);
                                            let only_stored_here = || {
                                                func.blocks.iter().all(|b| {
                                                    !matches!(&b.terminator, lin_ir::ir::Terminator::Return(Some(t)) if t == e_temp)
                                                        && !matches!(&b.terminator, lin_ir::ir::Terminator::TailCall { args, .. } if args.contains(e_temp))
                                                        && b.instructions.iter().all(|i| {
                                                            std::ptr::eq(i, instr)
                                                                || matches!(i, Instruction::Retain { val, .. } if val == e_temp)
                                                                || !lin_ir::liveness::instr_use_def(i).0.contains(e_temp)
                                                        })
                                                })
                                            };
                                            if ev.is_pointer_value()
                                                && matches!(er, lin_ir::repr::Repr::Boxed(_))
                                                && ety.is_some_and(|t| Self::nullable_sealed_record_type(t).is_some() || Self::is_named_nullable_union(t))
                                                && !boxed_nr_shells.contains(e_temp)
                                                && only_stored_here()
                                            {
                                                boxed_nr_shells.push(*e_temp);
                                            }
                                        }
                                    }
                                }
                                // The shells freed below are the elements' own, not the copies pinned for an in-place build.
                                self.unpin_operands(func, std::mem::take(&mut pins), &mut temp_map);
                                for t in &boxed_nr_shells {
                                    if let Some(&ev) = temp_map.get(t) {
                                        let free_fn = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                                        self.builder.call(free_fn, &[ev.into()], "");
                                    }
                                }
                                while spread_idx < spreads.len() {
                                    let (_, s_temp) = &spreads[spread_idx];
                                    if let Some(&sv) = temp_map.get(s_temp) {
                                        let s_ty = func.temp_types.get(s_temp).cloned().unwrap_or(Type::Null);
                                        let src = if Self::is_union_type(&s_ty) {
                                            self.builder.call(self.rt.unbox_ptr, &[sv.into()], "ir_spread_unbox").try_as_basic_value().unwrap_basic()
                                        } else { sv };
                                        self.builder.call(spread_fn.unwrap(), &[arr_v.into(), src.into()], "");
                                    }
                                    spread_idx += 1;
                                }
                                arr_v
                            };
                            self.unpin_operands(func, pins, &mut temp_map);
                            // In place, `[x, ...xs]` was built as `[...xs, x]`.
                            if let (Some(_), Some(&(front @ 1.., _))) = (reuse, spreads.first()) {
                                let rotate = self.get_or_declare_fn("lin_list_rotate_front",
                                    void_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
                                self.builder.call(rotate, &[arr.into(), i64_ty.const_int(front as u64, false).into()], "");
                            }
                            if matches!(func.temp_types.get(dst), Some(Type::FixedArray(_))) {
                                self.fix_list_length(arr, elements.len());
                            }
                            temp_map.insert(*dst, arr);
                        }
                        Instruction::MakeClosure { dst, func: fid, captures, capture_kinds, ret_ty: closure_ty, thread_bound } => {
                            if let Some(&callee_fn) = ir_fn_to_llvm.get(fid) {
                                // If this function has default arguments, attach its descriptor
                                // so an indirect under-arity call fills the omitted defaults.
                                let descriptor = match self.cls_descriptors.get(fid).copied() {
                                    Some(d) => Some(d),
                                    None => module.function(*fid).map(|f| self.plain_descriptor(f.user_params().len())),
                                };
                                let cls = if captures.is_empty() {
                                    // The target was lowered as a non-closure (no env param 0),
                                    // but closure call sites invoke fn_ptr(env, args...) -> ptr.
                                    // Wrap it in an env-ignoring stub that also boxes the return,
                                    // matching the uniform boxed closure ABI. Pass the function's
                                    // real Lin return type so a raw Str/Array/Object return is
                                    // boxed (the indirect caller always unboxes).
                                    let ret = module.function(*fid).map(|f| f.ret_ty.clone());
                                    // The wrapper is called through the uniform boxed closure ABI
                                    // (every arg a boxed ptr), so it must unbox each arg to the
                                    // named fn's concrete Lin param type. Thread those types so a
                                    // scalar/Str/Array param isn't reinterpreted from a boxed ptr
                                    // (the wrapper-ABI bug).
                                    let param_tys: Option<Vec<Type>> = module
                                        .function(*fid)
                                        .map(|f| f.params.iter().map(|(_, t)| t.clone()).collect());
                                    let typed = module.function(*fid).and_then(|body| {
                                        let (ptys, declared_ret): (Vec<Type>, Type) = match closure_ty {
                                            Type::Function { params, ret, .. } => (params.clone(), (**ret).clone()),
                                            _ => (body.params.clone().into_iter().map(|(_, t)| t).collect(), body.ret_ty.clone()),
                                        };
                                        let body_params: Vec<Type> = body.params.iter().map(|(_, t)| t.clone()).collect();
                                        self.typed_closure_entry(callee_fn, false, &ptys, &declared_ret, &body_params, &body.ret_ty)
                                    });
                                    self.wrap_named_fn_as_static_closure(
                                        callee_fn, descriptor, ret.as_ref(), param_tys.as_deref(), typed, *thread_bound)
                                } else {
                                    // Captures present ⇒ the closure body has an env param 0.
                                    // Its real args are still compiled with CONCRETE param types,
                                    // but every INDIRECT call uses the uniform boxed ABI (env +
                                    // boxed ptr args -> ptr). Store a boxed-ABI wrapper that
                                    // forwards the env, unboxes each arg to the body's concrete
                                    // param type, and boxes the return — exactly like the
                                    // capture-less path — so a capturing closure is callable
                                    // through an opaque `Function` value too (the wrapper-ABI bug
                                    // otherwise reinterprets a boxed ptr arg as the concrete type).
                                    let body = module.function(*fid);
                                    let ret = body.map(|f| f.ret_ty.clone());
                                    // params[0] is the env; the real arg types are params[1..].
                                    let arg_tys: Option<Vec<Type>> = body.map(|f| {
                                        f.params.iter().skip(1).map(|(_, t)| t.clone()).collect()
                                    });
                                    let wrapper_fn = self.boxed_abi_wrapper_full(
                                        callee_fn, ret.as_ref(), arg_tys.as_deref(), true);
                                    let fn_ptr = wrapper_fn.as_global_value().as_pointer_value();
                                    // Keep each capture paired with ITS release kind: a capture whose temp
                                    // was never materialised is dropped together with its kind, so the
                                    // env slots and the descriptor can never go out of step (a shifted
                                    // kind would `lin_cell_retain` a non-cell).
                                    debug_assert_eq!(captures.len(), capture_kinds.len());
                                    let (capture_vals, kinds): (Vec<BasicValueEnum>, Vec<u8>) = captures
                                        .iter()
                                        .zip(capture_kinds.iter())
                                        .filter_map(|(c, k)| temp_map.get(c).copied().map(|v| (v, k.code())))
                                        .unzip();
                                    // Per-capture release kinds (PERFORMANCE.md § Closure captures owning captures). The env
                                    // OWNS one reference per owning capture, so the capture
                                    // descriptor is ALWAYS emitted: `lin_closure_release` walks it
                                    // to release heap captures on free, and the async transfer path
                                    // reuses the same encoding (CaptureRelease::code). The lowerer
                                    // already computed these in lockstep with the retain/CloneBox it
                                    // emitted, so codegen does not re-derive from temp types.
                                    self.make_closure_struct_desc_caps(
                                        fn_ptr.into(), &capture_vals, descriptor,
                                        Some(&kinds), *thread_bound,
                                    )
                                };
                                if let (Some(body), true) = (module.function(*fid), cls.is_pointer_value() && !captures.is_empty()) {
                                    let skip = if captures.is_empty() { 0 } else { 1 };
                                    let (ptys, declared_ret): (Vec<Type>, Type) = match closure_ty {
                                        Type::Function { params, ret, .. } => (params.clone(), (**ret).clone()),
                                        _ => (body.params.iter().skip(skip).map(|(_, t)| t.clone()).collect(), body.ret_ty.clone()),
                                    };
                                    if let Some((id, entry)) = self.typed_closure_entry(callee_fn, !captures.is_empty(), &ptys, &declared_ret, &body.params.iter().skip(skip).map(|(_, t)| t.clone()).collect::<Vec<_>>(), &body.ret_ty) {
                                        self.set_closure_typed_entry(cls.into_pointer_value(), id, entry);
                                    }
                                }
                                temp_map.insert(*dst, cls);
                            }
                        }
                        Instruction::MakeNamedClosure { dst, sym, ty, thread_bound } => {
                            // Materialize an imported/FFI function symbol as a capture-less closure
                            // value (see the import_fn_slots branch in lower.rs LocalGet). Resolve
                            // the external symbol at its CONCRETE Lin signature — the same signature
                            // the import was compiled with — then wrap it in the uniform boxed-ABI
                            // stub exactly as a local named function value is.
                            let (param_tys, ret_ty): (Vec<Type>, Type) = match ty {
                                Type::Function { params, ret, .. } => (params.clone(), (**ret).clone()),
                                _ => (vec![], Type::Null),
                            };
                            let named_fn = match self.module.get_function(sym) {
                                Some(f) => f,
                                None => {
                                    let llvm_params: Vec<BasicMetadataTypeEnum> = param_tys
                                        .iter()
                                        .map(|t| self.llvm_param_type(t))
                                        .collect();
                                    let fn_ty = if matches!(ret_ty, Type::Null | Type::Never) {
                                        void_ty.fn_type(&llvm_params, false)
                                    } else {
                                        self.llvm_type(&ret_ty).fn_type(&llvm_params, false)
                                    };
                                    self.forward_syms.insert(sym.clone());
                                    self.module.add_function(sym, fn_ty, None)
                                }
                            };
                            let descriptor = self.named_default_descriptor(sym, ty);
                            let cls = self.wrap_named_fn_as_static_closure(
                                named_fn, descriptor, Some(&ret_ty), Some(&param_tys), None, *thread_bound);
                            temp_map.insert(*dst, cls);
                        }
                        Instruction::Index { dst, object, key, obj_ty, key_ty, result_ty, nonneg: _, proven_inbounds } => {
                            self.read_later_array_headers(func, &block.instructions, instr_idx, &temp_map);
                            if let Some(&obj_v) = temp_map.get(object) {
                                let mut result = None;
                                // Get-set fusion: if this Index is part of a get-set pair, emit
                                // lin_map_upsert_slot_bytes now and defer the actual value read;
                                // the IndexSet emitter will write the new value to the slot directly.
                                let may_fault = func.getset_fuse.get(dst).copied();
                                let upsert_key = if may_fault.is_some() {
                                    if let Some(&(data_ptr, key_len)) = slice_byte_map.get(key) {
                                        Some(UpsertKey::Bytes(data_ptr, key_len, slice_checks.remove(key)))
                                    } else if key_ty.is_integer() {
                                        temp_map.get(key).map(|&k| UpsertKey::Int(self.int_map_key_to_i64(k, key_ty)))
                                    } else {
                                        temp_map.get(key).map(|&k| UpsertKey::Str(k))
                                    }
                                } else {
                                    None
                                };
                                if let Some(upsert_key) = upsert_key {
                                    result = Some(self.emit_upsert_index(
                                        obj_v, upsert_key, obj_ty, result_ty,
                                        *key, &mut upsert_slot_map, may_fault == Some(true),
                                    ));
                                }
                                // Substring-key fusion (non-getset): if key is a fused slice temp, use the
                                // byte-keyed map get (lin_map_get_bytes_into) instead of the normal string path.
                                else if let Some(&(data_ptr, key_len)) = slice_byte_map.get(key) {
                                    result = Some(self.emit_map_get_bytes_fused(obj_v, data_ptr, key_len, obj_ty, result_ty, slice_checks.remove(key)));
                                } else if let Some(&key_v) = temp_map.get(key) {
                                    let obj_repr = func.repr_of(*object);
                                    // An element read whose only use is the snapshot into a by-value temp (then its
                                    // release) is offered that temp's storage: an array read that can copy in place
                                    // takes it (no reference taken, nothing to release) and the two instructions are
                                    // skipped.
                                    let fused = match (block.instructions.get(instr_idx + 1), block.instructions.get(instr_idx + 2)) {
                                        (Some(Instruction::CopyOut { dst: by_value, src, .. }), Some(Instruction::Release { val, .. }))
                                            if src == dst && val == dst && copy_use_counts.get(dst) == Some(&2) =>
                                        {
                                            let layout = func.repr_of(*by_value).copy_layout().cloned().expect("CopyOut into a temp that is not by-value");
                                            let storage = self.copy_storage(&layout, llvm_fn);
                                            self.index_copy_into = Some((layout, storage));
                                            Some((*by_value, storage))
                                        }
                                        _ => None,
                                    };
                                    self.index_trusted_form = trusted_sum_reads.contains(&(func.id, *dst));
                                    self.scratch_request = self.scratch_candidates.contains(dst);
                                    self.borrow_read = self.scratch_borrowed.contains(dst);
                                    self.tag_only_request = self.tag_only_reads.contains(dst);
                                    self.borrow_record = self.borrowed_records.contains(dst);
                                    let field = str_consts.get(key).filter(|_| obj_v.is_pointer_value() && obj_repr.nullable_sumnode_sum_ty().is_none());
                                    let by_layout = field.and_then(|k| Some((k, self.union_field_layouts(obj_ty, k, result_ty)?)));
                                    result = Some(if func.borrows_record(*object, key_ty, result_ty) {
                                        self.record_pointer_elem(obj_v, key_v.into_int_value(), *proven_inbounds)
                                    } else if let Some((field, layouts)) = by_layout {
                                        self.union_field_read(obj_v.into_pointer_value(), field, result_ty, &layouts, |cg| {
                                            cg.compile_ir_index(obj_v, key_v, obj_ty, key_ty, result_ty, &obj_repr, *proven_inbounds)
                                        })
                                    } else {
                                        self.compile_ir_index(obj_v, key_v, obj_ty, key_ty, result_ty, &obj_repr, *proven_inbounds)
                                    });
                                    self.borrow_record = false;
                                    if let Some(owned) = self.record_owner.take() {
                                        self.record_owners.insert(*dst, owned);
                                    }
                                    // A request still pending was not taken: that read owns a box.
                                    if !std::mem::take(&mut self.scratch_request) && self.scratch_candidates.contains(dst) {
                                        self.scratch_temps.insert(*dst);
                                    }
                                    self.index_trusted_form = false;
                                    if let Some((by_value, storage)) = fused {
                                        if self.index_copy_into.take().is_none() {
                                            temp_map.insert(by_value, storage.into());
                                            copy_skip = 2;
                                            continue;
                                        }
                                    }
                                }
                                if let Some(mut result) = result {
                                    // Map reads yield a borrowed `TaggedVal*`: a flat destination reads
                                    // tag and payload from it directly, so nothing is boxed or freed.
                                    if let lin_ir::repr::Repr::FlatNullable { scalar } = func.repr_of(*dst) {
                                        debug_assert!(result.is_pointer_value());
                                        result = self.borrowed_tagged_to_flat_union(result.into_pointer_value(), &scalar);
                                    }
                                    temp_map.insert(*dst, result);
                                }
                            }
                        }
                        Instruction::IndexSet { object, key, value, obj_ty, key_ty, val_ty, nonneg, proven_inbounds } => {
                            self.read_later_array_headers(func, &block.instructions, instr_idx, &temp_map);
                            self.never_frozen = func.never_frozen.contains(object);
                            self.checked_write = func.checked_writes.contains(&(*object, *key));
                            self.counted_write = !self.checked_write
                                && self.checks_flat_list_writes()
                                && self.counted_writes(func).contains(&(*object, *key));
                            if let (Some(&obj_v), Some(&val_v)) =
                                (temp_map.get(object), temp_map.get(value))
                            {
                                // A record with no packed layout is a map, and `R | Null` of one is a box, not
                                // the map itself: the store dispatches on the box's tag.
                                let dynamic = Type::TypeVar(u32::MAX);
                                let obj_ty = if matches!(obj_ty, Type::Object { .. })
                                    && Type::sealed_fields(obj_ty).is_none()
                                    && matches!(func.temp_types.get(object), Some(Type::Union(_)))
                                {
                                    &dynamic
                                } else {
                                    obj_ty
                                };
                                debug_assert!(
                                    !(lin_ir::repr::map_store_borrows_boxed_union(obj_ty, &func.repr_of(*value)) && Self::is_union_type(val_ty)) || val_v.is_pointer_value(),
                                    "a boxed union stored into a map must reach emit_map_set as a box it passes through"
                                );
                                // Get-set fusion: if a prior Index on the same key emitted
                                // a upsert_slot, write the new value directly to the slot.
                                // upsert_slot_map is keyed by key_temp (the Index's key temp).
                                if let Some(&slot) = upsert_slot_map.get(key) {
                                    let slot_ptr = slot.ptr;
                                    let val_repr = func.repr_of(*value);
                                    // The slot is null when the runtime declined it at the read: plain set.
                                    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                                    let fused_b = self.context.append_basic_block(llvm_fn, "gs_setf");
                                    let plain_b = self.context.append_basic_block(llvm_fn, "gs_setp");
                                    let done_b = self.context.append_basic_block(llvm_fn, "gs_setd");
                                    let i64_ty = self.context.i64_type();
                                    let slot_i = self.builder.ptr_to_int(slot_ptr, i64_ty, "gs_set_slot_i");
                                    let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, slot_i, i64_ty.const_zero(), "gs_set_null");
                                    self.builder.conditional_branch(is_null, plain_b, fused_b);
                                    self.builder.position_at_end(fused_b);
                                    self.emit_upsert_index_set(slot, val_v, obj_ty, val_ty, &val_repr);
                                    self.builder.unconditional_branch(done_b);
                                    self.builder.position_at_end(plain_b);
                                    if let Some(&(data_ptr, key_len)) = slice_byte_map.get(key) {
                                        self.emit_map_set_bytes_fused(obj_v, data_ptr, key_len, val_v, obj_ty, val_ty, &val_repr);
                                    } else if let Some(&key_v) = temp_map.get(key) {
                                        self.compile_ir_index_set(obj_v, key_v, val_v, obj_ty, key_ty, val_ty, &val_repr, *nonneg, *proven_inbounds);
                                    }
                                    self.builder.unconditional_branch(done_b);
                                    self.builder.position_at_end(done_b);
                                }
                                // Substring-key fusion (non-getset): if key is a fused slice temp, use
                                // lin_map_set_bytes to avoid a per-iteration string allocation.
                                else if let Some(&(data_ptr, key_len)) = slice_byte_map.get(key) {
                                    let val_repr = func.repr_of(*value);
                                    self.emit_map_set_bytes_fused(obj_v, data_ptr, key_len, val_v, obj_ty, val_ty, &val_repr);
                                } else if let Some(&key_v) = temp_map.get(key) {
                                    let val_repr = func.repr_of(*value);
                                    self.stored_member = self.built_member(value, obj_ty);
                                    self.compile_ir_index_set(obj_v, key_v, val_v, obj_ty, key_ty, val_ty, &val_repr, *nonneg, *proven_inbounds);
                                    self.stored_member = None;
                                }
                            }
                            self.never_frozen = false;
                        }
                        Instruction::FieldGet { dst, object, field, obj_ty, result_ty } => {
                            if let Some(&obj_v) = temp_map.get(object) {
                                let obj_repr = func.repr_of(*object);
                                let obj_v = if obj_repr.is_flat_box() && obj_v.is_struct_value() {
                                    self.fb_view(obj_v.into_struct_value()).into()
                                } else {
                                    obj_v
                                };
                                let result = self.compile_ir_field_get(obj_v, field, obj_ty, result_ty, &obj_repr);
                                temp_map.insert(*dst, result);
                            }
                        }
                        Instruction::FieldSet { object, field, value, obj_ty, val_ty } => {
                            self.never_frozen = func.never_frozen.contains(object);
                            if let (Some(&obj_v), Some(&val_v)) = (temp_map.get(object), temp_map.get(value)) {
                                let obj_repr = func.repr_of(*object);
                                let val_repr = func.repr_of(*value);
                                self.compile_ir_field_set(obj_v, field, val_v, obj_ty, val_ty, &obj_repr, &val_repr);
                            }
                            self.never_frozen = false;
                        }
                        Instruction::SealedElemBase { dst, array, index, arr_ty } => {
                            if let (Some(&arr_v), Some(&idx_v)) = (temp_map.get(array), temp_map.get(index)) {
                                let idx_v = match func.temp_types.get(index) {
                                    Some(t) if t.is_unsigned() && idx_v.is_int_value() => self.array_index_to_i64(idx_v, t).into(),
                                    _ => idx_v,
                                };
                                let result = self.compile_ir_sealed_elem_base(arr_v, idx_v, arr_ty);
                                temp_map.insert(*dst, result);
                            }
                        }
                        Instruction::SealedArrayFieldGet { dst, array, index, field, arr_ty, result_ty, base } => {
                            if let (Some(&arr_v), Some(&idx_v)) = (temp_map.get(array), temp_map.get(index)) {
                                // Unsigned index → zero-extend (the helper's own widening is signed).
                                let idx_v = match func.temp_types.get(index) {
                                    Some(t) if t.is_unsigned() && idx_v.is_int_value() => self.array_index_to_i64(idx_v, t).into(),
                                    _ => idx_v,
                                };
                                let arr_repr = func.repr_of(*array);
                                let base = base.and_then(|b| temp_map.get(&b).copied());
                                let result = self.compile_ir_sealed_array_field_get(arr_v, idx_v, field, arr_ty, result_ty, &arr_repr, base);
                                temp_map.insert(*dst, result);
                            }
                        }
                        Instruction::RangeInBounds { dst, list, elem_ty: _, first, bound, add, sub, write } => {
                            self.never_frozen = func.never_frozen.contains(list);
                            let int = |t: &lir::Temp| {
                                let unsigned = matches!(func.temp_types.get(t), Some(Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64));
                                (temp_map[t].into_int_value(), unsigned)
                            };
                            let (first, bound) = (int(first), int(bound));
                            let add: Vec<_> = add.iter().map(int).collect();
                            let sub: Vec<_> = sub.iter().map(int).collect();
                            let ok = self.emit_range_in_bounds(temp_map[list], first, bound, &add, &sub, *write);
                            temp_map.insert(*dst, ok.into());
                            self.never_frozen = false;
                        }
                        Instruction::PrefetchElem { array, index, arr_ty, fields, lookups } => {
                            if let (Some(&arr_v), Some(&idx_v)) = (temp_map.get(array), temp_map.get(index)) {
                                let ptr_ty = self.context.ptr_type(AddressSpace::default());
                                let maps: Vec<HintedMap> = lookups
                                    .iter()
                                    .filter_map(|hint| {
                                        let map = match hint.map {
                                            HintMap::Temp(t) => HintedMapValue::Value(*temp_map.get(&t)?),
                                            HintMap::Global(slot) => {
                                                let debug = self.debug;
                                                let glob = *ir_global_vals.entry(slot).or_insert_with(|| {
                                                    Self::add_module_global(&self.module, ptr_ty.into(), slot, true, debug)
                                                });
                                                HintedMapValue::Global(glob.as_pointer_value())
                                            }
                                        };
                                        Some(HintedMap { map, hint })
                                    })
                                    .collect();
                                self.compile_ir_prefetch_elem(arr_v, idx_v, arr_ty, &func.repr_of(*array), fields, &maps);
                            }
                        }
                        Instruction::PrefetchChain { nodes, list, index, entry, body } => {
                            // The block the loop is entered from, when it is complete and no turn of
                            // the loop can move or replace any list's storage.
                            let before = entry
                                .filter(|_| {
                                    let symbol_keeps = |symbol: &str| self.symbol_keeps_headers(symbol, module);
                                    lin_ir::list_headers::blocks_keep(func, body, &self.keeping_headers, &symbol_keeps)
                                })
                                .and_then(|entry| ir_block_exit.get(&entry))
                                .and_then(|bb| bb.get_terminator())
                                .zip(*entry)
                                .map(|(end, block)| (block, end));
                            let debug = self.debug;
                            let value = |t: lir::Temp| temp_map.get(&t).copied();
                            let mut global = |s: &mut Self, slot: usize, ty: &Type| {
                                if s.static_arrays.slots.contains_key(&slot) {
                                    return s.static_array_storage(slot).0.into();
                                }
                                let llvm_ty = s.llvm_type(ty);
                                let glob = *ir_global_vals
                                    .entry(slot)
                                    .or_insert_with(|| Self::add_module_global(&s.module, llvm_ty, slot, true, debug));
                                s.builder.load(llvm_ty, glob.as_pointer_value(), "hint_global")
                            };
                            self.compile_ir_prefetch_chain(nodes, *list, *index, func, before, &mut hint_lists, &value, &mut global);
                        }
                        Instruction::BoxedArrayFieldGet { dst, array, index, field, arr_ty, result_ty } => {
                            if let (Some(&arr_v), Some(&idx_v)) = (temp_map.get(array), temp_map.get(index)) {
                                // Unsigned index → zero-extend (the helper's own widening is signed).
                                let idx_v = match func.temp_types.get(index) {
                                    Some(t) if t.is_unsigned() && idx_v.is_int_value() => self.array_index_to_i64(idx_v, t).into(),
                                    _ => idx_v,
                                };
                                let result = self.compile_ir_boxed_array_field_get(arr_v, idx_v, field, arr_ty, result_ty);
                                temp_map.insert(*dst, result);
                            }
                        }
                        Instruction::ObjectRest { dst, src, src_ty, exclude } => {
                            if let Some(&src_v) = temp_map.get(src) {
                                // Unbox a boxed AnyVal/union object to the raw LinMap*.
                                // A PACKED record source is a sealed struct, not a LinMap: materialize it to a
                                // transient map first (released after the copy) — `lin_map_copy_except` would
                                // otherwise read the struct as a map header.
                                let packed_fields = Self::sealed_fields(src_ty).cloned();
                                let mat_src = match (&packed_fields, src_v.is_pointer_value()) {
                                    (Some(f), true) => Some(self.sealed_materialize_to_map(src_v, f)),
                                    _ => None,
                                };
                                // A boxed source may hold a packed `TAG_RECORD` (stage 7 / D2): force a +1 map.
                                let forced_src = Self::is_union_type(src_ty) && src_v.is_pointer_value() && mat_src.is_none();
                                let src_obj = if let Some(m) = mat_src {
                                    m
                                } else if forced_src {
                                    self.builder.call(self.rt.map_force, &[src_v.into()], "orest_force").try_as_basic_value().unwrap_basic()
                                } else { src_v };
                                // Phase 2: open objects are LinMap* now.
                                let i32_zero_rest = i32_ty.const_int(0, false);
                                let rest_obj = self.builder.call(self.rt.map_alloc,
                                    &[i32_ty.const_int(4, false).into(), i32_zero_rest.into()], "orest_map").try_as_basic_value().unwrap_basic().into_pointer_value();
                                let exclude_fn = self.get_or_declare_fn("lin_map_copy_except",
                                    void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into(), i32_ty.into()], false));
                                let n_exc = exclude.len() as u32;
                                let arr_ty = ptr_ty.array_type(n_exc.max(1));
                                // Hoist to entry block: `n_exc` is statically known (compile-time
                                // constant), so one entry-block slot is reused safely every call.
                                let keys_arr = self.entry_block_alloca(arr_ty, "orest_keys");
                                for (i, key) in exclude.iter().enumerate() {
                                    let key_str = self.compile_string_lit(key);
                                    let gep = unsafe { self.builder.gep(arr_ty, keys_arr,
                                        &[i32_ty.const_zero(), i32_ty.const_int(i as u64, false)], "orest_kp") };
                                    self.builder.store(gep, key_str);
                                }
                                let keys_ptr = self.builder.pointer_cast(keys_arr, ptr_ty, "orest_kps");
                                self.builder.call(exclude_fn,
                                    &[rest_obj.into(), src_obj.into(), keys_ptr.into(), i32_ty.const_int(n_exc as u64, false).into()], "");
                                if mat_src.is_some() || forced_src {
                                    self.builder.call(self.rt.map_release, &[src_obj.into()], "");
                                }
                                let boxed = self.builder.call(self.rt.box_map, &[rest_obj.into()], "orest_boxed_map").try_as_basic_value().unwrap_basic();
                                temp_map.insert(*dst, boxed);
                            }
                        }
                        Instruction::ArrayLenCheck { dst, val, n, at_least } => {
                            if let Some(&v) = temp_map.get(val) {
                                let result = if v.is_pointer_value() {
                                    // BRANCHLESS via runtime helper (tag check + length test),
                                    // so this stays in one basic block (SSA dominance).
                                    let i8t = self.context.i8_type();
                                    let check_fn = self.get_or_declare_fn("lin_value_array_len_check",
                                        i8t.fn_type(&[ptr_ty.into(), i64_ty.into(), i8t.into()], false));
                                    let n_v = i64_ty.const_int(*n, false);
                                    let at_v = i8t.const_int(*at_least as u64, false);
                                    let r = self.builder.call(check_fn, &[v.into(), n_v.into(), at_v.into()], "alc").try_as_basic_value().unwrap_basic().into_int_value();
                                    self.builder.int_truncate_or_bit_cast(r, self.context.bool_type(), "alc_b").into()
                                } else {
                                    self.context.bool_type().const_zero().into()
                                };
                                temp_map.insert(*dst, result);
                            }
                        }
                        Instruction::GlobalValSet { slot, value, ty: _, immutable: _ }
                            if Self::is_init_flag_slot(*slot) && temp_map.contains_key(value) =>
                        {
                            // A once-init "done" flag (entry module / lazy import init, #298): a release
                            // store, so a thread that observes it set also observes the definition's
                            // stores (arm64 does not order them otherwise). Stored as an i8.
                            let v = temp_map[value].into_int_value();
                            let i8t = self.context.i8_type();
                            let glob = *ir_global_vals.entry(*slot).or_insert_with(|| {
                                Self::add_module_global(&self.module, i8t.into(), *slot, false, self.debug)
                            });
                            let ext = self.builder.build_int_z_extend(v, i8t, "flag_ext").unwrap();
                            let st = self.builder.build_store(glob.as_pointer_value(), ext).unwrap();
                            st.set_atomic_ordering(inkwell::AtomicOrdering::Release).unwrap();
                            st.set_alignment(1).unwrap();
                        }
                        Instruction::GlobalValGet { dst, slot, ty: _, immutable: _ } if Self::is_init_flag_slot(*slot) => {
                            // Acquire load of the once-init "done" flag (pairs with the release store).
                            let i8t = self.context.i8_type();
                            let glob = *ir_global_vals.entry(*slot).or_insert_with(|| {
                                Self::add_module_global(&self.module, i8t.into(), *slot, false, self.debug)
                            });
                            let ld = self.builder.build_load(i8t, glob.as_pointer_value(), "flag_ld").unwrap();
                            let ldi = ld.as_instruction_value().expect("load is an instruction");
                            ldi.set_atomic_ordering(inkwell::AtomicOrdering::Acquire).unwrap();
                            ldi.set_alignment(1).unwrap();
                            let b = self.builder.build_int_truncate(ld.into_int_value(), self.context.bool_type(), "flag_b").unwrap();
                            temp_map.insert(*dst, b.into());
                        }
                        Instruction::GlobalValSet { slot, .. } if self.static_arrays.slots.contains_key(slot) => {}
                        Instruction::GlobalValGet { dst, slot, .. } if self.static_arrays.slots.contains_key(slot) => {
                            let (hdr, _) = self.static_array_storage(*slot);
                            temp_map.insert(*dst, hdr.into());
                        }
                        Instruction::GlobalValSet { slot, value, ty, immutable } => {
                            if let Some(&v) = temp_map.get(value) {
                                let llvm_ty = self.llvm_type(ty);
                                let debug = self.debug;
                                let glob = *ir_global_vals.entry(*slot).or_insert_with(|| {
                                    Self::add_module_global(&self.module, llvm_ty, *slot, *immutable, debug)
                                });
                                // A top-level `var` global owns one reference to its current
                                // value. On reassignment its previous reference must be dropped,
                                // otherwise every reassignment leaks the old value. The lowerer
                                // pairs this with a Retain of the new value so the global holds
                                // an independent reference. Applies to concrete reference-counted
                                // types AND boxed AnyVal/union globals: the lowerer now uses the
                                // SAME owning model (clone on store, clone+release on read,
                                // release-old here) for unions, so `emit_release` dispatches the
                                // tag-aware `lin_tagged_release` (null-safe: the global's zero
                                // initial value is a no-op release).
                                // The store that initialises an immutable `val` finds its slot still zero: there is no
                                // previous reference to drop. Emitting the load anyway keeps the global opaque to
                                // LLVM, hiding the allocator's non-null / dereferenceable result from its readers.
                                let first_store = *immutable && !(v.is_pointer_value() && v.into_pointer_value().is_null());
                                if !first_store && (Self::ty_is_concrete_rc(ty) || Self::is_union_type(ty)) {
                                    let old = self.builder
                                        .load(llvm_ty, glob.as_pointer_value(), "ir_gv_old");
                                    self.release_overwritten(old, ty, string_appends.contains_key(value), &func.repr_of(*value));
                                }
                                // Globals hold the uniform boxed representation; the classifier
                                // boxes flat temps stored here at their definition.
                                debug_assert!(!v.is_struct_value(), "flat nullable temp stored to a global");
                                let v = self.slot_value_for_raw_nullable_record(v, &func.repr_of(*value), ty);
                                self.builder.store(glob.as_pointer_value(), v);
                                // With no old-value load the global may be folded away entirely; record the value in
                                // the runtime so it stays reachable for the program's lifetime.
                                if first_store && v.is_pointer_value() && matches!(ty, Type::Array(e) if Self::is_flat_scalar(e)) {
                                    self.mark_flat_array_alloc_call(v);
                                }
                                if first_store && v.is_pointer_value() && (Self::ty_is_concrete_rc(ty) || Self::is_union_type(ty)) {
                                    let root_fn = self.get_or_declare_fn("lin_global_root", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                                    self.builder.call(root_fn, &[v.into()], "");
                                }
                                // In a program that can spawn threads, a top-level `val` is a program-lifetime
                                // global every thread can read: seal its graph so concurrent reads never touch
                                // a mortal, non-atomic count. A once-guarded module's initialiser seals the
                                // same value right after this store, which is then a no-op.
                                if *immutable && self.seal_globals && v.is_pointer_value() {
                                    let kind = lin_ir::lower::cell_content_kind(ty).code();
                                    if kind != 0 && kind != 6 {
                                        let imm_fn = self.get_or_declare_fn(
                                            "lin_immortalize",
                                            self.context.void_type().fn_type(&[ptr_ty.into(), self.context.i8_type().into()], false),
                                        );
                                        let kind_v = self.context.i8_type().const_int(kind as u64, false);
                                        self.builder.build_call(imm_fn, &[v.into(), kind_v.into()], "").unwrap();
                                    }
                                }
                            }
                        }
                        Instruction::GlobalValGet { dst, slot, ty, immutable } => {
                            let llvm_ty = self.llvm_type(ty);
                            let debug = self.debug;
                            let glob = *ir_global_vals.entry(*slot).or_insert_with(|| {
                                Self::add_module_global(&self.module, llvm_ty, *slot, *immutable, debug)
                            });
                            let v = self.builder.load(llvm_ty, glob.as_pointer_value(), "ir_gvget");
                            temp_map.insert(*dst, v);
                        }
                        Instruction::MakeCell { dst, init, ty, stack } => {
                            if let Some(&v) = temp_map.get(init) {
                                debug_assert!(!v.is_struct_value(), "flat nullable temp stored to a cell");
                                let llvm_ty = self.llvm_type(ty);
                                let cell = if *stack {
                                    // Non-escaping cell (escape::analyze_cells proved it never leaves
                                    // this frame): use an ENTRY-BLOCK alloca instead of a heap
                                    // `lin_alloc`. The alloca holds the SAME boxed-ptr/scalar the heap
                                    // cell did, so CellGet/CellSet are unchanged (load/store through
                                    // the pointer). Placing it in the entry block (the standard LLVM
                                    // idiom) allocates it ONCE per call — never per loop iteration —
                                    // and lets mem2reg/SROA promote it to an SSA register so LICM and
                                    // bounds_elide are no longer defeated by the opaque heap pointer.
                                    let saved = self.builder.get_insert_block();
                                    let entry = llvm_fn.get_first_basic_block()
                                        .expect("function has an entry block");
                                    match entry.get_first_instruction() {
                                        Some(first) => self.builder.position_before(&first),
                                        None => self.builder.position_at_end(entry),
                                    }
                                    let slot = self.builder.alloca(llvm_ty, "ir_cell_stack");
                                    if let Some(bb) = saved {
                                        self.builder.position_at_end(bb);
                                    }
                                    slot
                                } else {
                                    // Refcounted heap cell (`lin_cell_alloc`): rc 1 for the
                                    // creator, content kind in the header for the last owner.
                                    let size = llvm_ty.size_of().unwrap();
                                    let size_i64 = self.builder.int_z_extend_or_bit_cast(size, i64_ty, "cell_sz");
                                    // The content kind is the SAME `lin_ir::cell_content_kind` the closure
                                    // capture descriptor records: the runtime releases the value on the
                                    // last drop, and deep-copies it for a worker, off this one byte.
                                    let kind = lin_ir::lower::cell_content_kind(ty).code();
                                    let kind_v = i64_ty.const_int(kind as u64, false);
                                    let alloc_fn = self.get_or_declare_fn(
                                        "lin_cell_alloc",
                                        ptr_ty.fn_type(&[i64_ty.into(), i64_ty.into()], false),
                                    );
                                    self.builder.call(alloc_fn, &[size_i64.into(), kind_v.into()], "ir_cell").try_as_basic_value().unwrap_basic().into_pointer_value()
                                };
                                self.builder.store(cell, v);
                                temp_map.insert(*dst, cell.into());
                            }
                        }
                        Instruction::CellGet { dst, cell, ty } => {
                            if let Some(&c) = temp_map.get(cell) {
                                if c.is_pointer_value() {
                                    let llvm_ty = self.llvm_type(ty);
                                    let v = self.builder.load(llvm_ty, c.into_pointer_value(), "ir_cellget");
                                    temp_map.insert(*dst, v);
                                } else {
                                    temp_map.insert(*dst, self.llvm_type(ty).const_zero());
                                }
                            }
                        }
                        Instruction::CellSet { cell, value, ty } => {
                            if let (Some(&c), Some(&v)) = (temp_map.get(cell), temp_map.get(value)) {
                                if c.is_pointer_value() {
                                    // A captured `var` cell owns one reference to its current
                                    // value. On reassignment its previous reference must be
                                    // dropped, otherwise every reassignment leaks the old value.
                                    // The lowerer pairs this with a Retain of the new value so
                                    // the cell holds an independent reference. Applies to concrete
                                    // reference-counted types AND boxed AnyVal/union cells: the
                                    // lowerer uses the SAME owning model for unions (clone on
                                    // store, clone+release on read), so `emit_release` here
                                    // dispatches the tag-aware `lin_tagged_release`. The release
                                    // fns null-check the cell's initial zero.
                                    if (Self::ty_is_concrete_rc(ty) || Self::is_union_type(ty)) && !bignum.store_only.contains(&(block.id, instr_idx)) {
                                        let llvm_ty = self.llvm_type(ty);
                                        let old = self.builder
                                            .load(llvm_ty, c.into_pointer_value(), "ir_cell_old");
                                        self.release_overwritten(old, ty, string_appends.contains_key(value), &func.repr_of(*value));
                                    }
                                    debug_assert!(!v.is_struct_value(), "flat nullable temp stored to a cell");
                                    let v = self.slot_value_for_raw_nullable_record(v, &func.repr_of(*value), ty);
                                    self.builder.store(c.into_pointer_value(), v);
                                }
                            }
                        }
                        Instruction::FreeCell { cell, ty, stack } => {
                            if let Some(&c) = temp_map.get(cell) {
                                if c.is_pointer_value() {
                                    if *stack {
                                        // A stack (alloca) cell is unshared: release its current
                                        // value (the cell owned one reference to it); the alloca
                                        // itself is reclaimed with the frame.
                                        let llvm_ty = self.llvm_type(ty);
                                        if Self::ty_is_concrete_rc(ty) || Self::is_union_type(ty) {
                                            let old = self.builder
                                                .load(llvm_ty, c.into_pointer_value(), "ir_cell_final");
                                            self.emit_release(old, ty);
                                        }
                                    } else {
                                        // Heap cells are refcounted: drop the creating function's
                                        // reference. The last owner (this function, or a closure
                                        // env that captured the cell) runs the value's drop glue
                                        // and frees the allocation.
                                        let rel_fn = self.get_or_declare_fn(
                                            "lin_cell_release",
                                            self.context.void_type().fn_type(&[ptr_ty.into()], false),
                                        );
                                        self.builder.call(rel_fn, &[c.into_pointer_value().into()], "");
                                    }
                                }
                            }
                        }
                        Instruction::EnvCapture { dst, env, index, ty } => {
                            if let Some(&env_v) = temp_map.get(env) {
                                if env_v.is_pointer_value() {
                                    // Captures live at byte offset 8 + index*8 in the env
                                    // allocation (offset 0 is the size header), matching
                                    // make_closure_struct's layout.
                                    let i8_ty = self.context.i8_type();
                                    let offset = i64_ty.const_int(8 + (*index as u64) * 8, false);
                                    let gep = unsafe {
                                        self.builder.gep(i8_ty, env_v.into_pointer_value(), &[offset], "ir_capgep")
                                    };
                                    let load_ty = self.llvm_type(ty);
                                    let loaded = self.builder.load(load_ty, gep, "ir_cap");
                                    temp_map.insert(*dst, loaded);
                                } else {
                                    temp_map.insert(*dst, self.llvm_type(ty).const_zero());
                                }
                            }
                        }
                        Instruction::IsType { dst, val, ty } => {
                            if let Some(&v) = temp_map.get(val) {
                                let v = if func.repr_of(*val).is_flat_box() && v.is_struct_value() { self.fb_view(v.into_struct_value()).into() } else { v };
                                let result = if v.is_struct_value() {
                                    // VA.1 CPR: flat-union struct `{ i1 is_null, i64 value }`.
                                    // `is Null` → extract field 0 (is_null=1 means null).
                                    // `is T`    → extract field 0, then NOT it (is_null=0 means non-null = T).
                                    let is_null = self.builder.extract_value(
                                        v.into_struct_value(), 0, "fu_isnull").into_int_value();
                                    if matches!(ty, lin_check::types::Type::Null) {
                                        is_null
                                    } else {
                                        self.builder.not(is_null, "fu_isval")
                                    }
                                } else if (func.repr_of(*val).nullable_record_fields().is_some()
                                    || func.repr_of(*val).nullable_sumnode_sum_ty().is_some_and(|s| {
                                        matches!(ty, Type::Null) || Type::same_sum_tags(s, ty)
                                    }))
                                    && v.is_pointer_value()
                                {
                                    // A nullable record or sum is a raw pointer or null.
                                    // `is T` (the sealed record type) = non-null; `is Null` = null.
                                    let pi = self.builder.ptr_to_int(
                                        v.into_pointer_value(), i64_ty, "nr_is_p2i");
                                    let is_null = self.builder.int_compare(
                                        inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "nr_is_null");
                                    if matches!(ty, lin_check::types::Type::Null) {
                                        is_null
                                    } else {
                                        // is <sealed T>: non-null ⟺ the ptr is the T branch
                                        self.builder.not(is_null, "nr_is_nonnull")
                                    }
                                } else if v.is_pointer_value() && func.repr_of(*val).packed_struct_fields().is_some() {
                                    self.compile_ir_is_type_of_packed_record(v, ty)
                                } else {
                                    self.compile_ir_is_type(v, ty)
                                };
                                temp_map.insert(*dst, result.into());
                            }
                        }
                        Instruction::SumTagEq { dst, val, sum_ty, disc_value } => {
                            if let Some(&v) = temp_map.get(val) {
                                // The O(1) sum dispatch: load the inline tag and compare to the
                                // variant's static tag. Read the proven repr — only emit the tag
                                // compare when `val` is genuinely a SumNode (the lowerer guarantees
                                // it, but fall back to a materialize+disc-string compare otherwise so
                                // a mis-seeded boxed value can never read garbage).
                                let result = if func.repr_of(*val).nullable_sumnode_sum_ty().is_some() && v.is_pointer_value() {
                                    // PERFORMANCE.md § Nullable sums: a nullable `*SumNode` — null never matches a variant.
                                    let want = Self::sumnode_variant_tag(sum_ty, disc_value)
                                        .expect("SumTagEq: unknown variant");
                                    let pv = v.into_pointer_value();
                                    let pi = self.builder.ptr_to_int(pv, i64_ty, "ns_tag_p2i");
                                    let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "ns_tag_isnull");
                                    let null_bb = self.context.append_basic_block(llvm_fn, "ns_tag_null");
                                    let nn_bb = self.context.append_basic_block(llvm_fn, "ns_tag_nn");
                                    let merge_bb = self.context.append_basic_block(llvm_fn, "ns_tag_merge");
                                    self.builder.conditional_branch(is_null, null_bb, nn_bb);
                                    self.builder.position_at_end(null_bb);
                                    let null_pred = self.builder.get_insert_block().unwrap();
                                    self.builder.unconditional_branch(merge_bb);
                                    self.builder.position_at_end(nn_bb);
                                    let tag = self.sumnode_tag_load(v);
                                    let eq = self.builder.int_compare(
                                        inkwell::IntPredicate::EQ,
                                        tag,
                                        self.context.i32_type().const_int(want as u64, false),
                                        "sumtag_eq",
                                    );
                                    let nn_pred = self.builder.get_insert_block().unwrap();
                                    self.builder.unconditional_branch(merge_bb);
                                    self.builder.position_at_end(merge_bb);
                                    let phi = self.builder.phi(self.context.bool_type(), "ns_tag_phi");
                                    phi.add_incoming(&[(&self.context.bool_type().const_zero(), null_pred), (&eq, nn_pred)]);
                                    phi.as_basic_value().into_int_value()
                                } else if func.repr_of(*val).sumnode_sum_ty().is_some() {
                                    let tag = self.sumnode_tag_load(v);
                                    let want = Self::sumnode_variant_tag(sum_ty, disc_value)
                                        .expect("SumTagEq: unknown variant");
                                    self.builder.int_compare(
                                        inkwell::IntPredicate::EQ,
                                        tag,
                                        self.context.i32_type().const_int(want as u64, false),
                                        "sumtag_eq",
                                    )
                                } else {
                                    // Defensive fallback: materialize to LinMap* + map_get disc-string compare.
                                    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                                    let map = self.sumnode_materialize_to_map(v, sum_ty, llvm_fn);
                                    let disc_key = Self::sum_type_discriminant(sum_ty).unwrap_or_default();
                                    let kp = self.compile_string_lit(&disc_key).into_pointer_value();
                                    // Phase 2: map is a raw LinMap* — map_get directly.
                                    let got = self.emit_map_get(map, kp, "sumtag_mget").try_as_basic_value().unwrap_basic();
                                    let litr = self.compile_string_lit(disc_value);
                                    let lit = self.box_value(litr, &Type::Str);
                                    let eqfn = self.get_or_declare_fn("lin_tagged_eq", self.context.i8_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                                    let e = self.builder.call(eqfn, &[got.into(), lit.into()], "").try_as_basic_value().unwrap_basic().into_int_value();
                                    let result_i1 = self.builder.int_truncate_or_bit_cast(e, self.context.bool_type(), "");
                                    // Release the transient LinMap* (Phase 2: was box+tagged_release).
                                    self.builder.call(self.rt.map_release, &[map.into()], "");
                                    result_i1
                                };
                                temp_map.insert(*dst, result.into());
                            }
                        }
                        Instruction::HasPattern { dst, val, pattern } => {
                            if let Some(&v) = temp_map.get(val) {
                                let pair = (func.repr_of(*val).is_flat_box() && v.is_struct_value()).then(|| v.into_struct_value());
                                let packed_record = v.is_pointer_value() && func.repr_of(*val).packed_struct_fields().is_some();
                                let result = if packed_record && pattern.by_type {
                                    self.context.bool_type().const_int(1, false)
                                } else if pattern.by_type && !r#match::verify_static_is() {
                                    match pair {
                                        Some(p) => { let tag = self.fb_tag(p); self.is_object_tag(tag) }
                                        None => self.compile_ir_object_tag_test(v),
                                    }
                                } else if packed_record {
                                    // A raw packed record has no tag word: probe a box of it, which owns its own reference.
                                    let boxed = self.builder.call(self.rt.box_record, &[v.into()], "has_boxrec").try_as_basic_value().unwrap_basic();
                                    let probed = self.compile_ir_has_pattern(boxed, pattern);
                                    self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                                    probed
                                } else {
                                    let v = match pair { Some(p) => self.fb_view(p).into(), None => v };
                                    let probed = self.compile_ir_has_pattern(v, pattern);
                                    if pattern.by_type {
                                        let by_tag = self.compile_ir_object_tag_test(v);
                                        self.emit_static_is_check(probed, by_tag);
                                    }
                                    probed
                                };
                                temp_map.insert(*dst, result.into());
                            }
                        }
                        Instruction::MatchesSchema { dst, val, target, named_defs, deferred } => {
                            if let Some(&v) = temp_map.get(val) {
                                let v = if func.repr_of(*val).is_flat_box() && v.is_struct_value() { self.fb_view(v.into_struct_value()).into() } else { v };
                                let result = self.compile_ir_matches_schema(v, target, named_defs, *deferred);
                                temp_map.insert(*dst, result.into());
                            }
                        }
                        Instruction::Coerce { dst, .. } if lit_box_cmp.contains_key(dst) => {}
                        Instruction::Coerce { dst, src, from_ty, to_ty } => {
                            self.coercing_checked_anyval = checked_anyval.contains(src);
                            if let Some(&sv) = temp_map.get(src) {
                                // Between two by-value temps the pass only leaves an identity coerce.
                                if func.is_copy_temp(*dst) && func.is_copy_temp(*src) {
                                    temp_map.insert(*dst, sv);
                                    continue;
                                }
                                // Only a value entering a union is boxed; one already in a union keeps its box.
                                if self.scratch_temps.contains(dst) && !matches!(from_ty, Type::Null | Type::Union(_)) && !from_ty.is_any_val() {
                                    let boxed = self.build_tagged_val_alloca(&sv, from_ty).into();
                                    if Self::is_union_type(to_ty) {
                                        self.emit_shape_stamp(boxed, from_ty);
                                    }
                                    temp_map.insert(*dst, boxed);
                                    continue;
                                }
                                let mut sv = sv;
                                if let lin_ir::repr::Repr::FlatBox { scalar } = func.repr_of(*dst) {
                                    let out = if sv.is_struct_value() {
                                        sv
                                    } else if lin_ir::flat_box::record_enters_pair_directly(func, *src, from_ty, to_ty) {
                                        self.fb_from_record(sv.into_pointer_value()).into()
                                    } else if lin_ir::flat_box::record_enters_pair_as_map(func, *src, from_ty, to_ty) {
                                        self.fb_from_record_as_map(from_ty, sv.into_pointer_value()).into()
                                    } else if lin_ir::flat_box::heap_enters_pair_directly(from_ty, to_ty) {
                                        self.fb_from_heap(from_ty, sv).into()
                                    } else {
                                        self.fb_from_scalar(sv, &scalar.expect("only a scalar enters a pair by value")).into()
                                    };
                                    temp_map.insert(*dst, out);
                                    continue;
                                }
                                if let (lin_ir::repr::Repr::FlatBox { scalar }, true) = (func.repr_of(*src), sv.is_struct_value()) {
                                    if let Some(scalar) = scalar.filter(|s| s == to_ty) {
                                        let r = self.fb_scalar_value(sv.into_struct_value(), &scalar);
                                        temp_map.insert(*dst, r);
                                        continue;
                                    }
                                    sv = self.fb_view(sv.into_struct_value()).into();
                                }
                                // VA.1 CPR: intercept coercions involving flat-union values.
                                // (A) scalar → flat-union: wrap in `{ i1=0, i64=bits }` without boxing.
                                // (B) Null → flat-union: produce `{ i1=1, i64=0 }` without boxing.
                                // (C) flat-union struct → scalar (match-arm narrowing): extract field 1.
                                // (D) flat-union struct → Null: produce null ptr.
                                // A, B apply when the destination is proven flat; C, D whenever the
                                // source is a flat struct.
                                if func.repr_of(*dst).is_flat_nullable() {
                                    if let Some(scalar_ty) = Self::flat_union_scalar_type(to_ty) {
                                        // (A) scalar → flat-union
                                        if Self::is_flat_union_scalar(from_ty) && !sv.is_struct_value() {
                                            let result = self.flat_union_scalar_value(sv, &scalar_ty);
                                            temp_map.insert(*dst, result.into());
                                            continue;
                                        }
                                        // (B) Null → flat-union
                                        if matches!(from_ty, lin_check::types::Type::Null) {
                                            temp_map.insert(*dst, self.flat_union_null_value().into());
                                            continue;
                                        }
                                    }
                                }
                                // (C) & (D): handle flat-union struct ESCAPING from ANY function
                                // (the caller is not necessarily a flat-union fn itself).
                                if sv.is_struct_value() {
                                    // (C) flat-union struct → scalar
                                    if let Some(scalar_ty) = Self::flat_union_scalar_type(from_ty) {
                                        if Self::is_flat_union_scalar(to_ty) {
                                            let result = self.flat_union_extract_scalar(sv.into_struct_value(), &scalar_ty);
                                            temp_map.insert(*dst, result);
                                            continue;
                                        }
                                    }
                                    // (D) flat-union struct → Null (match narrowing to the Null arm)
                                    if matches!(to_ty, lin_check::types::Type::Null) {
                                        temp_map.insert(*dst, ptr_ty.const_null().into());
                                        continue;
                                    }
                                }
                                if kp_array_elem_coerce.contains(dst) && sv.is_pointer_value() {
                                    // The literal stores the node itself; this retain is the reference the
                                    // array slot takes over.
                                    self.emit_rc_retain_inline(sv.into_pointer_value());
                                    temp_map.insert(*dst, sv);
                                    continue;
                                }
                                // The SOURCE operand's repr decides the sum-type coercion direction:
                                // a SumNode source materializes/projects via the `sumnode_*` helpers,
                                // not the boxed `sealed_project_from`/`box` path (which would read a
                                // SumNode pointer as a TaggedVal → UAF). Threaded for the call ABI.
                                // The conversion table (lin_ir::conv) decides WHAT this crossing is. The
                                // pure scalar kinds are executed straight from it; every other kind still
                                // runs the repr-aware cascade below (migrated kind by kind).
                                let conv = lin_ir::conv_convert(from_ty, to_ty);
                                if let Some(p) = conv {
                                    if matches!(p.kind, lin_ir::ConvKind::NumCast | lin_ir::ConvKind::IntResize) {
                                        let result = self.compile_numeric_convert(sv, from_ty, to_ty);
                                        temp_map.insert(*dst, result);
                                        continue;
                                    }
                                }
                                if from_ty.is_any_val_or_whole_number() {
                                    let result = self.emit_anyval_whole_int(sv, to_ty);
                                    temp_map.insert(*dst, result);
                                    continue;
                                }
                                let src_repr = func.repr_of(*src);
                                // ADR-009 (#536): an `AnyVal` box (or an unresolved type variable, which
                                // after monomorphisation is a dynamic box too) crossing into a concrete slot is a
                                // CHECKED unbox: a value of the wrong kind is a runtime fault, never a
                                // reinterpretation of its payload.
                                if Self::is_dynamic_source(from_ty)
                                    && !from_ty.is_unchecked_any_val()
                                    && matches!(src_repr, lin_ir::repr::Repr::Boxed(_) | lin_ir::repr::Repr::Unknown)
                                    && !tested.get(&(block.id, *src)).is_some_and(|ts| ts.contains(to_ty))
                                    && statically_typed.get(src) != Some(to_ty)
                                {
                                    self.emit_anyval_expect(sv, to_ty);
                                }
                                let result = self.compile_ir_coerce_with_repr(sv, from_ty, to_ty, &src_repr, llvm_fn);
                                // Checker: a crossing the table calls the identity must not change the
                                // value. `LIN_CONV_TRACE=1` lists the cases where the cascade does more
                                // than the table says (hidden conversions the table does not name yet).
                                // (`Named -> sealed record` is exempt: whether codegen projects a fresh struct
                                // or forwards the raw pointer depends on the source temp's repr, which a
                                // type-only table cannot state.)
                                let repr_dependent = matches!(from_ty, lin_check::types::Type::Named(_))
                                    && Self::sealed_scalar_fields(to_ty).is_some();
                                if conv.is_none() && result != sv && !repr_dependent {
                                    if std::env::var_os("LIN_CONV_DRIFT").is_some() {
                                        panic!("LIN_CONV_DRIFT: codegen converted {from_ty:?} -> {to_ty:?}, which the conversion table calls an identity");
                                    }
                                    if std::env::var_os("LIN_CONV_TRACE").is_some() {
                                        eprintln!("LIN_CONV_CG identity-but-changed {:?} -> {:?}", from_ty, to_ty);
                                    }
                                }
                                // `Named` -> sealed record: the lowerer registers `dst` OWNED (a boxed
                                // source is PROJECTED into a fresh +1 struct). When the source was
                                // already the raw sealed pointer (a `T | Null` slot's NullableRecord
                                // repr) the coerce is the IDENTITY, so take the +1 here to keep the
                                // owned registration balanced instead of over-releasing the parent's
                                // child.
                                if matches!(from_ty, lin_check::types::Type::Named(_))
                                    && Self::sealed_scalar_fields(to_ty).is_some()
                                    && result.is_pointer_value()
                                    && sv.is_pointer_value()
                                    && result.into_pointer_value() == sv.into_pointer_value()
                                {
                                    self.emit_rc_retain_inline(result.into_pointer_value());
                                }
                                // A typed container becoming a dynamic value, or a dynamic value
                                // taken as a typed container, takes the shape of its static type.
                                match (Self::is_union_type(from_ty), Self::is_union_type(to_ty)) {
                                    (false, true) => {
                                        self.emit_shape_stamp(result, from_ty);
                                        if to_ty.is_any_val() {
                                            self.emit_record_stamp(result, from_ty);
                                        }
                                    }
                                    // A tuple taken from a dynamic value is a copy: its source keeps
                                    // whatever its owner declared.
                                    (true, false) if Self::is_dynamic_source(from_ty) && !matches!(to_ty, Type::FixedArray(_)) => {
                                        self.emit_shape_stamp(sv, to_ty)
                                    }
                                    _ => {}
                                }
                                temp_map.insert(*dst, result);
                            }
                        }
                        Instruction::Bind { dst, src, .. } => {
                            if let Some(&sv) = temp_map.get(src) {
                                temp_map.insert(*dst, sv);
                            }
                        }
                        Instruction::Panic { msg } => {
                            if let Some(&msg_v) = temp_map.get(msg) {
                                if msg_v.is_pointer_value() {
                                    let loc = self.fault_loc_arg();
                                    self.builder.call(self.rt.panic, &[msg_v.into(), loc.into()], "");
                                }
                            }
                            // Note: no terminator here — the block's IR Terminator (an
                            // Unreachable) is emitted after the instruction loop. Emitting
                            // build_unreachable here would double-terminate the block.
                        }
                        Instruction::Box { dst, val, ty } => {
                            if let Some(&v) = temp_map.get(val) {
                                let result = self.compile_ir_box(v, ty);
                                if !Self::is_union_type(ty) {
                                    self.emit_shape_stamp(result, ty);
                                }
                                temp_map.insert(*dst, result);
                            }
                        }
                        Instruction::Unbox { dst, val, result_ty } => {
                            if let Some(&v) = temp_map.get(val) {
                                let result = self.compile_ir_unbox(v, result_ty);
                                temp_map.insert(*dst, result);
                            }
                        }
                        Instruction::Unary { dst, op, operand, ty } => {
                            if let Some(&v) = temp_map.get(operand) {
                                let result = self.compile_ir_unary(v, op, ty);
                                temp_map.insert(*dst, result);
                            }
                        }
                        Instruction::DebugDeclare { temp, name, ty, param_no, span } => {
                            // DEBUG-ONLY (Phase 3): give this Lin binding a named DWARF local. NO-OP
                            // unless this is a `--debug` build (`debug_info` is None otherwise). The
                            // binding's value lives in an SSA register (`temp_map`); `llvm.dbg.declare`
                            // needs a stable memory address, so we materialise a per-variable stack
                            // "home" alloca, store the value into it once, and declare the variable
                            // over that home. O0 (forced by `--debug`) keeps the home, so the value
                            // shows reliably in `frame variable` / the Variables panel, rendered by the
                            // Phase 2 lldb formatters via the home's pointer-to-runtime-struct DIType.
                            // Read the enclosing function's DISubprogram from the physical LLVM
                            // function (set in Pass 1) — this is the scope the variable MUST use so
                            // it matches the function its alloca lives in. Skip if absent (e.g. a
                            // function with no registered subprogram).
                            if self.debug_info.is_some() {
                                if let (Some(&v), Some(subprogram)) =
                                    (temp_map.get(temp), llvm_fn.get_subprogram())
                                {
                                    let cur_block = self.builder.get_insert_block().unwrap();
                                    // The alloca/store are pure storage plumbing — clear the current
                                    // debug location so they don't inherit a stale `!dbg` scoped to a
                                    // prior instruction (which the LLVM verifier rejects as pointing at
                                    // the wrong subprogram). The dbg.declare carries its own location.
                                    let saved_loc = self.current_dbg_loc.get();
                                    self.unset_dbg_loc();
                                    // Place the home alloca at the TOP of the function entry block (not
                                    // in the current — possibly loop — block), so it is allocated once.
                                    let entry_bb = llvm_fn.get_first_basic_block().unwrap();
                                    match entry_bb.get_first_instruction() {
                                        Some(first) => self.builder.position_before(&first),
                                        None => self.builder.position_at_end(entry_bb),
                                    }
                                    let home = self.builder.alloca(v.get_type(), name);
                                    // Store the binding's value into the home, in the binding block.
                                    self.builder.position_at_end(cur_block);
                                    self.builder.store(home, v);
                                    if let Some(loc) = saved_loc {
                                        self.set_dbg_loc(loc);
                                    }
                                    self.debug_info.as_mut().unwrap().declare_local(
                                        self.context,
                                        subprogram,
                                        name,
                                        ty,
                                        *param_no,
                                        span.start,
                                        home,
                                        cur_block,
                                    );
                                }
                            }
                        }
                    }
                }

                builder_ext::set_unwind_site(None);
                self.unwind_items.clear();
                if !copy_phis_pending.is_empty() {
                    self.copy_phis_arrive(func, &mut copy_phis_pending, &copy_stage, &temp_map);
                }
                for (phi, incoming) in copy_phi_edges.get(&block.id).map(|v| v.as_slice()).unwrap_or(&[]) {
                    let layout = func.repr_of(*phi).copy_layout().cloned().unwrap();
                    let from = temp_map.get(incoming).unwrap_or_else(|| panic!("by-value phi: undefined incoming temp {incoming:?}")).into_pointer_value();
                    let payload = self.copy_load(&layout, from);
                    let stage = match copy_stage.get(phi) {
                        Some(s) => *s,
                        None => {
                            let s = self.copy_storage(&layout, llvm_fn);
                            copy_stage.insert(*phi, s);
                            s
                        }
                    };
                    self.copy_store(&layout, stage, &payload);
                }
                // Record the block's actual exit LLVM block (may differ from its entry if
                // an instruction emitted internal branches). The terminator below is emitted
                // here, at the current position.
                ir_block_exit.insert(block.id, self.builder.get_insert_block().unwrap());

                // Emit terminator
                match &block.terminator {
                    Terminator::Return(Some(t)) => {
                        let ret_val = temp_map.get(t).copied();
                        // TCO LOOP-EXIT release: a slot whose flag is set holds a value a back edge stored with its own
                        // reference, which nothing else releases. Done BEFORE the `ret`.
                        self.emit_tco_release_exit(func, llvm_fn, &tco_owns, &param_allocs);
                        if let Some(v) = ret_val {
                            // VA.1 CPR: a flat-union function must return a `{ i1, i64 }` struct.
                            // If the value is already a struct (from Coerce/Phi intercepts above),
                            // return it directly. If it is still a ptr (e.g. from a `lin_map_get_into`
                            // borrow+clone path), convert at the return boundary: probe the tag,
                            // branch null vs non-null, and build the flat struct. The owned box is
                            // released after the unbox (HARD RC RULE: worker owns → releases before ret).
                            let return_val: BasicValueEnum<'ctx> = if is_flat_union_fn && v.is_pointer_value() {
                                // Only do the ptr→struct conversion when the ret_ty qualifies.
                                if let Some(scalar_ty) = Self::flat_union_scalar_type(&func.ret_ty.clone()) {
                                    self.build_ptr_to_flat_union(v.into_pointer_value(), &scalar_ty, llvm_fn)
                                } else { v }
                            } else { v };
                            let return_val = if Self::returns_pair(&func.ret_ty) && !func.boxed_return && return_val.is_pointer_value() {
                                self.fb_from_box_consume(return_val.into_pointer_value(), Self::flat_box_scalar_type(&func.ret_ty).as_ref()).into()
                            } else {
                                return_val
                            };
                            self.builder.r#return(Some(&return_val));
                        } else {
                            self.builder.r#return(None);
                        }
                    }
                    Terminator::Return(None) => {
                        // TCO LOOP-EXIT release: see Return(Some) above.
                        self.emit_tco_release_exit(func, llvm_fn, &tco_owns, &param_allocs);
                        self.builder.r#return(None);
                    }
                    Terminator::Jump(target) => {
                        let target_bb = ir_block_to_llvm[target];
                        for spec in self.arg_extremes.get(&func.id).cloned().unwrap_or_default() {
                            let lin_ir::arg_extreme::Site::Preheader { pred, header, counter_phi, best_phi, counter_init, best_init } = spec.site else { continue };
                            if pred != block.id || header != *target {
                                continue;
                            }
                            let value = |t: lir::Temp| *temp_map.get(&t).unwrap_or_else(|| panic!("arg_extreme: undefined temp {t:?}"));
                            let (c0, b0) = (value(counter_init).into_int_value(), value(best_init).into_int_value());
                            let outside = |_: &mut Self, source: &lin_ir::arg_extreme::Source| -> BasicValueEnum<'ctx> {
                                let lin_ir::arg_extreme::Source::Temp(t) = source else {
                                    unreachable!("an inline loop's invariant is a temp or a global: {source:?}")
                                };
                                value(*t)
                            };
                            let (c, b) = self.emit_arg_extreme_guard(&spec, c0, b0, &outside, &mut ir_global_vals);
                            // The phis' LLVM types are those of their initial values.
                            for (phi, ty, v) in [(counter_phi, c0.get_type(), c), (best_phi, b0.get_type(), b)] {
                                let v = self.builder.build_int_truncate_or_bit_cast(v, ty, "arg_state").unwrap();
                                arg_extreme_incomings.push((phi, block.id, v.into()));
                            }
                            ir_block_exit.insert(block.id, self.builder.get_insert_block().unwrap());
                        }
                        let br = self.builder.unconditional_branch(target_bb);
                        // A jump to a header from a block made after it is a back edge.
                        let short = block.id.0 > target.0
                            && func.blocks.iter().any(|b| b.id == *target && b.label.as_deref() == Some(lin_ir::lower::ROW_LOOP_HEADER));
                        if self.range_loops.latches.get(&func.id).is_some_and(|latches| latches.contains(&block.id)) {
                            self.mark_loop_unroll_full(br);
                        } else if func.interleaved_loops.contains(&block.id) {
                            self.mark_loop_interleave(br, 2);
                        } else if short {
                            self.mark_loop_short(br);
                            self.short_loops_used = true;
                        }
                    }
                    Terminator::CondJump { cond, then_block, else_block } => {
                        // A missing condition temp means malformed IR — the old `const_zero`
                        // fallback silently took the else branch unconditionally. Fail loudly.
                        let cond_val = *temp_map.get(cond).unwrap_or_else(|| panic!("CondJump: undefined cond temp {cond:?}"));
                        let cond_i1 = if cond_val.get_type() == self.context.bool_type().into() {
                            cond_val.into_int_value()
                        } else {
                            self.context.bool_type().const_zero()
                        };
                        let then_bb = ir_block_to_llvm[then_block];
                        let else_bb = ir_block_to_llvm[else_block];
                        let tag_switch = block.instructions.last().and_then(|last| match last {
                            Instruction::SumTagEq { dst, val, sum_ty, disc_value }
                                if dst == cond
                                    && !tag_chain_interior.contains(&block.id)
                                    && func.repr_of(*val).sumnode_sum_ty().is_some()
                                    && func.repr_of(*val).nullable_sumnode_sum_ty().is_none() =>
                            {
                                temp_map.get(val).copied().and_then(|v| {
                                    Self::sum_tag_dispatch_chain(func, &ir_block_index, *val, sum_ty, disc_value, *then_block, *else_block)
                                        .map(|(cases, visited)| {
                                            tag_chain_interior.extend(visited);
                                            (v, cases)
                                        })
                                })
                            }
                            _ => None,
                        });
                        if let Some((node, cases)) = tag_switch {
                            // An exhaustive match over a sum node is a chain of tag tests ending in an
                            // unreachable fall-off. LLVM folds that chain into a switch whose last case becomes
                            // its default, which keeps a range check in front of the jump table. Emit the switch
                            // directly, with an unreachable default, so the table is indexed by the tag itself.
                            let tag = self.sumnode_tag_load(node);
                            let dead = self.context.append_basic_block(llvm_fn, "sumtag_unreachable");
                            let i32_ty = self.context.i32_type();
                            let llvm_cases: Vec<_> = cases
                                .iter()
                                .map(|(t, b)| (i32_ty.const_int(*t as u64, false), ir_block_to_llvm[b]))
                                .collect();
                            self.builder.switch(tag, dead, &llvm_cases);
                            self.builder.position_at_end(dead);
                            if r#match::verifier_mode() {
                                let trap = self.get_or_declare_fn("llvm.trap", self.context.void_type().fn_type(&[], false));
                                self.add_fn_attrs(trap, &["noreturn"]);
                                self.builder.call(trap, &[], "");
                            }
                            self.builder.unreachable();
                        } else {
                            self.builder.conditional_branch(cond_i1, then_bb, else_bb);
                        }
                    }
                    Terminator::TailCall { args, fresh } => {
                        // TCO: store the new argument values into the param allocas and branch back to the loop
                        // header (the function's first IR block). The protocol is the ownership pass's (PERFORMANCE.md § Ownership insertion,
                        // `tco_exact_slots`): an argument that is the slot's own parameter temp is passed through
                        // (the slot keeps what it has); every other argument of a driven slot is stored over the old
                        // value, which is released first when the loop owns it; the slot then owns the new value
                        // exactly when it is `fresh` (it carries its own +1; anything else is an immortal literal).
                        // CLOSURE ENV OFFSET: a closure's physical param 0 is the implicit env pointer, so user arg
                        // `i` lines up with physical slot `i + env_offset`; the env slot is loop-invariant.
                        let env_offset = tco_env_offset;
                        let mut new_vals: Vec<Option<BasicValueEnum<'ctx>>> =
                            args.iter().map(|t| temp_map.get(t).copied()).collect();
                        // A boxed argument for a pair slot becomes a pair (numeric tag normalised); a fresh one
                        // hands its reference to the slot and frees its shell.
                        for (i, nv) in new_vals.iter_mut().enumerate() {
                            let Some((_, pty)) = func.params.get(i + env_offset) else { continue };
                            let Some(sc) = Self::flat_box_scalar_type(pty) else { continue };
                            if let Some(v) = nv.filter(|v| v.is_pointer_value()) {
                                let p = v.into_pointer_value();
                                let pair = if fresh.contains(&i) { self.fb_from_box_consume(p, Some(&sc)) } else { self.fb_from_box_view(p, Some(&sc)) };
                                *nv = Some(pair.into());
                            }
                        }
                        // A by-value argument is snapshotted into storage owned by its slot, every argument read
                        // before any is written: an argument may be another slot's current value.
                        let copy_args: Vec<(usize, lin_ir::repr::Layout, Vec<BasicValueEnum<'ctx>>)> = args
                            .iter()
                            .enumerate()
                            .filter_map(|(i, a)| {
                                if func.params.get(i + env_offset).is_some_and(|(p, _)| p == a) {
                                    return None;
                                }
                                let layout = func.repr_of(*a).copy_layout().cloned()?;
                                let from = new_vals[i]?.into_pointer_value();
                                Some((i, layout.clone(), self.copy_load(&layout, from)))
                            })
                            .collect();
                        for (i, layout, payload) in &copy_args {
                            let slot = match tco_copy_in.get(i) {
                                Some(s) => *s,
                                None => {
                                    let s = self.copy_storage(layout, llvm_fn);
                                    tco_copy_in.insert(*i, s);
                                    s
                                }
                            };
                            self.copy_store(layout, slot, payload);
                            new_vals[*i] = Some(slot.into());
                        }
                        let pass_through = |i: usize| func.tco_exact_slots.contains(&i) && args[i] == func.params[i + env_offset].0;
                        // Load every old value before storing any new one, so a later store cannot clobber a load.
                        let mut old_vals: Vec<Option<BasicValueEnum<'ctx>>> = Vec::with_capacity(new_vals.len());
                        for i in 0..new_vals.len() {
                            let pi = i + env_offset;
                            if tco_owns.get(pi).copied().flatten().is_some() && param_allocs.get(pi).is_some() && !pass_through(i) {
                                let (_t, ty) = &func.params[pi];
                                let llvm_ty = self.slot_type(ty);
                                old_vals.push(Some(self.builder.load(llvm_ty, param_allocs[pi], "tco_old")));
                            } else {
                                old_vals.push(None);
                            }
                        }
                        for i in 0..new_vals.len() {
                            let pi = i + env_offset;
                            if let (Some(old), Some(Some(owns))) = (old_vals[i], tco_owns.get(pi)) {
                                if old.is_pointer_value() || old.is_struct_value() {
                                    let (t, ty) = &func.params[pi];
                                    let repr = func.repr_of(*t).clone();
                                    self.emit_tco_release_owned(llvm_fn, *owns, old, ty, &repr, "tco_rel");
                                }
                            }
                        }
                        let bool_ty = self.context.bool_type();
                        for (i, &v) in new_vals.iter().enumerate() {
                            let pi = i + env_offset;
                            if pass_through(i) {
                                continue;
                            }
                            if let (Some(v), Some(slot)) = (v, param_allocs.get(pi)) {
                                self.builder.store(*slot, v);
                            }
                            if let Some(Some(owns)) = tco_owns.get(pi) {
                                self.builder.store(*owns, bool_ty.const_int(fresh.contains(&i) as u64, false));
                            }
                        }
                        if let Some(first_ir_bb) = func.blocks.first().and_then(|b| ir_block_to_llvm.get(&b.id)) {
                            let br = self.builder.unconditional_branch(*first_ir_bb);
                            if self.unroll_hint.contains(&func.id) {
                                self.mark_loop_unroll_full(br);
                            } else if self.scan_loops.contains(&func.id) {
                                self.mark_loop_unroll_count(br, lin_ir::unroll_hint::SCAN_UNROLL);
                            }
                        } else {
                            self.builder.unreachable();
                        }
                    }
                    Terminator::Switch { val, cases, default } => {
                        if let Some(&v) = temp_map.get(val) {
                            if v.is_int_value() {
                                let int_v = v.into_int_value();
                                let def_bb = ir_block_to_llvm[default];
                                let case_bbs: Vec<(inkwell::values::IntValue, inkwell::basic_block::BasicBlock)> = cases
                                    .iter()
                                    .filter_map(|(tag, bid)| {
                                        ir_block_to_llvm.get(bid).map(|bb| (self.context.i8_type().const_int(*tag as u64, false), *bb))
                                    })
                                    .collect();
                                self.builder.switch(int_v, def_bb, &case_bbs);
                            } else {
                                let def_bb = ir_block_to_llvm[default];
                                self.builder.unconditional_branch(def_bb);
                            }
                        } else {
                            self.builder.unreachable();
                        }
                    }
                    Terminator::Unreachable => {
                        self.builder.unreachable();
                    }
                }
            }

            temp_map.extend(moved_strings.drain(..));

            // Backpatch phi incoming edges now that every block (including back-edge
            // sources) has been compiled and all temps are in temp_map.
            for (phi, incomings) in &pending_phis {
                for (val_temp, pred_block) in incomings {
                    // Use the predecessor's EXIT block (where its branch to the merge was
                    // actually emitted), not its entry block.
                    let pred_bb = ir_block_exit.get(pred_block).or_else(|| ir_block_to_llvm.get(pred_block));
                    let replaced = arg_extreme_incomings
                        .iter()
                        .find(|(dst, pred, _)| pred == pred_block && temp_map.get(dst) == Some(&phi.as_basic_value()))
                        .map(|(_, _, v)| *v);
                    if let (Some(v), Some(&pred_bb)) = (replaced.or_else(|| temp_map.get(val_temp).copied()), pred_bb) {
                        phi.add_incoming(&[(&v, pred_bb)]);
                    }
                }
            }
            for (tag_phi, payload_phi, flat_nullable, incomings) in &pending_pair_phis {
                for (val_temp, pred_block) in incomings {
                    let pred_bb = ir_block_exit.get(pred_block).or_else(|| ir_block_to_llvm.get(pred_block));
                    let (Some(&v), Some(&pred_bb)) = (temp_map.get(val_temp), pred_bb) else { continue };
                    // A `null` that reaches a `Scalar | Null` merge with no Coerce of its own is
                    // still the null pointer: it enters as the null pair.
                    let v: BasicValueEnum<'ctx> = if *flat_nullable
                        && v.is_pointer_value()
                        && matches!(func.temp_types.get(val_temp), Some(Type::Null) | None)
                    {
                        self.flat_union_null_value().into()
                    } else {
                        v
                    };
                    let pair = v.into_struct_value();
                    // The fields are read where the edge leaves its predecessor.
                    self.builder.position_before(&pred_bb.get_terminator().expect("phi predecessor has no terminator"));
                    let tag = self.builder.extract_value(pair, 0, "ir_phi_in_tag");
                    let payload = self.builder.extract_value(pair, 1, "ir_phi_in_payload");
                    tag_phi.add_incoming(&[(&tag, pred_bb)]);
                    payload_phi.add_incoming(&[(&payload, pred_bb)]);
                }
            }
            unwind_pads.append(&mut self.extra_unwind_pads);
            self.unwind_owner = None;
            self.emit_unwind_pads(llvm_fn, func, unwind_pads, &tco_owns, &param_allocs);
        }
        self.fault_source = own_fault_source;
        // Don't leak the last function's `DILocation` into whatever the builder emits next.
        if self.debug_info.is_some() {
            self.unset_dbg_loc();
        }
    }
}

/// Whether a type mentions an unresolved generic `TypeVar` anywhere in its structure. Used by
/// coverage to recognise a kept GENERIC ORIGINAL function (whose params/return still name a
/// quantified type variable) and skip emitting its always-zero regions — its monomorphized
/// specializations carry the real coverage for the same source lines (attributed via
/// `LinFunction.coverage_origin`).
fn type_mentions_typevar(ty: &Type) -> bool {
    match ty {
        // The AnyVal wildcard `TypeVar(u32::MAX)` is a concrete dynamic type, NOT a quantified
        // generic param — a function returning/taking AnyVal is a real, callable function.
        Type::TypeVar(id) => *id != u32::MAX,
        Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Stream(t) | Type::Promise(t) => {
            type_mentions_typevar(t)
        }
        Type::Map { key, value, .. } => type_mentions_typevar(key) || type_mentions_typevar(value),
        Type::FixedArray(ts) | Type::Union(ts) => ts.iter().any(type_mentions_typevar),
        Type::Function { params, ret, .. } => {
            params.iter().any(type_mentions_typevar) || type_mentions_typevar(ret)
        }
        Type::Object { fields, .. } => fields.values().any(type_mentions_typevar),
        _ => false,
    }
}

/// The process-wide setup object emission needs, before any thread emits.
fn prepare_emission() {
    Target::initialize_all(&InitializationConfig::default());
    set_llvm_options();
}

fn target_machine() -> Result<TargetMachine, String> {
    let triple = TargetMachine::get_default_triple();
    let target = Target::from_triple(&triple).map_err(|e| e.to_string())?;
    let cpu = TargetMachine::get_host_cpu_name();
    let features = TargetMachine::get_host_cpu_features();

    target
        .create_target_machine(
            &triple,
            &target_cpu(cpu.to_str().unwrap_or("generic")),
            &target_features(features.to_str().unwrap_or("")),
            OptimizationLevel::Aggressive,
            RelocMode::PIC,
            CodeModel::Default,
        )
        .ok_or_else(|| "Failed to create target machine".to_string())
}

fn write_object(module: &Module, output_path: &Path) -> Result<(), String> {
    target_machine()?
        .write_to_file(module, FileType::Object, output_path)
        .map_err(|e| e.to_string())
}

/// The number of calls of `f`, not counting uses of it as a value.
fn call_sites(f: FunctionValue) -> usize {
    use inkwell::values::AsValueRef;
    let callee = f.as_global_value().as_pointer_value();
    let mut sites = 0;
    let mut next = callee.get_first_use();
    while let Some(used) = next {
        let user = used.get_user().as_value_ref();
        let calls_it = unsafe {
            (!llvm_sys::core::LLVMIsACallInst(user).is_null() || !llvm_sys::core::LLVMIsAInvokeInst(user).is_null())
                && llvm_sys::core::LLVMGetCalledValue(user) == callee.as_value_ref()
        };
        sites += usize::from(calls_it);
        next = used.get_next_use();
    }
    sites
}

/// Align every emitted function to 64 bytes (and raise the `.text` section alignment to match) so
/// the program's performance does not depend on where the linker places its code relative to the
/// runtime archive (issue #321). Without it a hot inner loop lands at an arbitrary 16-byte offset
/// inside a 64-byte fetch line, and ANY change to code laid out before it (a runtime edit, an
/// unrelated function) moves it: `compare/dijkstra` swung 0.17 s to 0.24 s on identical generated
/// code. `--align-loops` does not help here (the loop was already fall-through-aligned inside
/// the function); function alignment pins the whole function's position. `--align-all-nofallthru-blocks=6` additionally puts blocks reached only by a jump (loop headers after a `jmp`) on a 64-byte line, so a loop's position no longer depends on how much code precedes it inside its function (dijkstra `step`, #346 investigation). Override or disable with
/// `LIN_LAYOUT_FLAGS` (whitespace-separated LLVM options, e.g. `--align-all-functions=4`).
fn layout_options() -> Vec<String> {
    let default = "--align-all-functions=6 --align-all-nofallthru-blocks=6";
    let raw = std::env::var("LIN_LAYOUT_FLAGS").unwrap_or_else(|_| default.to_string());
    // Only codegen options are supported. `-help`/`-version`/`-print-*` make LLVM's option
    // parser call exit(0), so refuse them (and fall back to the default).
    let bad = |t: &str| {
        let n = t.trim_start_matches('-');
        n.starts_with("help") || n.starts_with("version") || n.starts_with("print-")
    };
    let raw = if raw.split_whitespace().any(bad) {
        eprintln!("warning: LIN_LAYOUT_FLAGS ignored: help/version/print-* options are not supported");
        default.to_string()
    } else {
        raw
    };
    raw.split_whitespace().map(str::to_string).collect()
}

/// Register width the SLP vectoriser is told it has, which bounds its store chains (LLVM does not
/// apply it to every other kind of SLP tree). Wider straight-line stores cost more in lane shuffles
/// and store-forwarding stalls than they save. The loop vectoriser is not affected.
/// `LIN_SLP_MAX_BITS=<n>` changes the cap; `0` leaves LLVM's default.
fn slp_option() -> Option<String> {
    let bits = match std::env::var("LIN_SLP_MAX_BITS") {
        Ok(v) => v.trim().parse::<u32>().unwrap_or_else(|_| {
            eprintln!("warning: LIN_SLP_MAX_BITS ignored: expected a number of bits");
            128
        }),
        Err(_) => 128,
    };
    (bits != 0).then(|| format!("-slp-max-reg-size={bits}"))
}

/// Apply the process-wide LLVM options. Must run before the optimisation pipeline, which reads the
/// vectoriser's, as well as before object emission, which reads the layout ones.
fn set_llvm_options() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let mut options = layout_options();
        // LLVM exits on an option given twice, so one named in `LIN_LAYOUT_FLAGS` takes precedence.
        if !options.iter().any(|o| o.trim_start_matches('-').starts_with("slp-max-reg-size")) {
            options.extend(slp_option());
        }
        let argv0 = CString::new("lin").unwrap();
        let args: Vec<CString> = options.into_iter().map(|s| CString::new(s).unwrap()).collect();
        let mut argv: Vec<*const std::os::raw::c_char> = vec![argv0.as_ptr()];
        argv.extend(args.iter().map(|a| a.as_ptr()));
        let _guard = LLVM_OPTIONS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            llvm_sys::support::LLVMParseCommandLineOptions(
                argv.len() as i32,
                argv.as_ptr(),
                std::ptr::null(),
            );
        }
    });
}

/// LLVM's `cl::ParseCommandLineOptions` mutates process-global state and is not thread-safe;
/// every caller (PGO-use, `set_llvm_options`) takes this lock.
static LLVM_OPTIONS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The temps of `func` that box a record written out as a literal, with the record's type.
fn built_records(func: &lir::LinFunction) -> std::collections::HashMap<lir::Temp, Type> {
    let mut records = std::collections::HashMap::new();
    let mut boxes = std::collections::HashMap::new();
    for instr in func.blocks.iter().flat_map(|b| &b.instructions) {
        match instr {
            lir::Instruction::MakeObject { dst, fields, spreads, ty, .. } if spreads.is_empty() => {
                if Codegen::sealed_fields(ty).is_some_and(|declared| declared.len() == fields.len()) {
                    records.insert(*dst, ty.clone());
                }
            }
            lir::Instruction::Coerce { dst, src, .. } => {
                if let Some(ty) = records.get(src) {
                    boxes.insert(*dst, ty.clone());
                }
            }
            _ => {}
        }
    }
    boxes
}

/// `(block, temp) -> types` where `block` is entered only through the TRUE edge of a
/// `temp is type` test: the single-predecessor `then_block` of a `CondJump` on an `IsType` /
/// `MatchesSchema` result (the arm of `match v is T => ...`). A checked `AnyVal` unbox of `temp` to
/// `type` there (ADR-009) is already proven by the test, so it is not repeated.
fn anyval_tested_in_block(func: &lir::LinFunction) -> std::collections::HashMap<(lir::BlockId, lir::Temp), Vec<lin_check::types::Type>> {
    use lir::{Instruction, Terminator};
    let mut preds: std::collections::HashMap<lir::BlockId, usize> = std::collections::HashMap::new();
    for b in &func.blocks {
        let succs: Vec<lir::BlockId> = match &b.terminator {
            Terminator::Jump(t) => vec![*t],
            Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
            Terminator::Switch { cases, default, .. } => cases.iter().map(|(_, t)| *t).chain(std::iter::once(*default)).collect(),
            // A TCO back-edge re-enters the loop header, never an arm block.
            Terminator::Return(_) | Terminator::TailCall { .. } | Terminator::Unreachable => vec![],
        };
        for succ in succs {
            *preds.entry(succ).or_default() += 1;
        }
    }
    let mut out: std::collections::HashMap<(lir::BlockId, lir::Temp), Vec<lin_check::types::Type>> = std::collections::HashMap::new();
    for b in &func.blocks {
        let Terminator::CondJump { cond, then_block, .. } = &b.terminator else { continue };
        if preds.get(then_block).copied() != Some(1) {
            continue;
        }
        for ins in &b.instructions {
            match ins {
                Instruction::IsType { dst, val, ty } if dst == cond => {
                    out.entry((*then_block, *val)).or_default().push(ty.clone());
                }
                Instruction::MatchesSchema { dst, val, target, .. } if dst == cond => {
                    out.entry((*then_block, *val)).or_default().push(target.clone());
                }
                _ => {}
            }
        }
    }
    out
}

/// Boxed temps whose static type is known although the IR types them as the dynamic box
/// (`TypeVar(MAX)`), mapped to that type. A checked `AnyVal` unbox (ADR-009) of one into exactly that
/// type is not a dynamic crossing, so it is not checked:
/// - an element read off a concretely typed array (`Index` over `E[]` whose result the lowerer boxes,
///   as the `for` lowering does), which is an `E`;
/// - the result of an indirect call through a closure typed `(..) => R` with a concrete `R`, which the
///   lowerer takes boxed and re-types as `R` (the closure-record bridge in `lower/call.rs`).
fn boxed_temps_of_static_type(func: &lir::LinFunction) -> std::collections::HashMap<lir::Temp, lin_check::types::Type> {
    use lin_check::types::Type;
    use lir::{CallTarget, Instruction};
    let concrete = |t: &Type| !Codegen::is_dynamic_source(t);
    let mut out = std::collections::HashMap::new();
    for b in &func.blocks {
        for ins in &b.instructions {
            match ins {
                Instruction::Index { dst, obj_ty: Type::Array(elem), result_ty, .. }
                    if Codegen::is_dynamic_source(result_ty) && concrete(elem) =>
                {
                    out.insert(*dst, (**elem).clone());
                }
                Instruction::Call { dst, callee: CallTarget::Indirect(f), ret_ty, .. } if Codegen::is_dynamic_source(ret_ty) => {
                    if let Some(Type::Function { ret, .. }) = func.temp_types.get(f) {
                        if concrete(ret) {
                            out.insert(*dst, (**ret).clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

impl<'ctx> Codegen<'ctx> {
    /// [`lin_ir::counted_writes::counted_writes`] of `func`.
    fn counted_writes(&mut self, func: &lir::LinFunction) -> std::rc::Rc<std::collections::HashSet<(lir::Temp, lir::Temp)>> {
        self.counted_writes
            .get_or_insert_with(|| std::rc::Rc::new(lin_ir::counted_writes::counted_writes(func)))
            .clone()
    }

    /// At the first index of a flat array in a block, read the headers of the other flat arrays the
    /// block goes on to index (`read_array_header_early`), and the read-only marks of those a loop
    /// writes (`read_list_mark_early`), whose own reads are behind those checks too.
    fn read_later_array_headers(&mut self, func: &lir::LinFunction, instructions: &[lir::Instruction], at: usize, temp_map: &std::collections::HashMap<lir::Temp, BasicValueEnum<'ctx>>) {
        // A `T[]` of a fixed-width `T` is the list itself, never a box around it.
        let flat_object = |instr: &lir::Instruction| match instr {
            lir::Instruction::Index { object, obj_ty: Type::Array(elem), .. }
            | lir::Instruction::IndexSet { object, obj_ty: Type::Array(elem), .. }
                if Self::is_flat_scalar(elem) =>
            {
                Some(*object)
            }
            _ => None,
        };
        let Some(first) = flat_object(&instructions[at]) else { return };
        if instructions[..at].iter().any(|i| flat_object(i).is_some()) {
            return;
        }
        let mut read = vec![first];
        for object in instructions[at + 1..].iter().filter_map(flat_object) {
            if read.contains(&object) {
                continue;
            }
            read.push(object);
            if let Some(BasicValueEnum::PointerValue(arr)) = temp_map.get(&object) {
                self.read_array_header_early(arr.to_owned());
            }
        }
        if !self.checks_flat_list_writes() {
            return;
        }
        let never = !self.copied_records.may_copy_flat_lists();
        let counted = self.counted_writes(func);
        for object in read.into_iter().filter(|object| counted.iter().any(|(list, _)| list == object) && !(never && func.never_frozen.contains(object))) {
            if let Some(BasicValueEnum::PointerValue(arr)) = temp_map.get(&object) {
                self.read_list_mark_early(arr.to_owned());
            }
        }
    }

    /// The tag-test chain that starts with `SumTagEq(val, disc_value)` branching to `then_block`: each
    /// else target holds exactly one more `SumTagEq` on the same node and ends in a `CondJump`, and the
    /// chain ends at a block that is only `Unreachable` (the fall-off of an exhaustive match). Returns the
    /// `(tag, target)` of every test, first occurrence of a tag winning, or `None` when the chain is
    /// anything else (an `else` arm, a guard's fall-through, a target that starts with a phi).
    fn sum_tag_dispatch_chain(
        func: &lir::LinFunction,
        block_index: &std::collections::HashMap<lir::BlockId, usize>,
        val: lir::Temp,
        sum_ty: &lin_check::types::Type,
        disc_value: &str,
        then_block: lir::BlockId,
        else_block: lir::BlockId,
    ) -> Option<(Vec<(u32, lir::BlockId)>, Vec<lir::BlockId>)> {
        use lir::{Instruction, Terminator};
        let by_id = |id: lir::BlockId| block_index.get(&id).map(|&i| &func.blocks[i]);
        let mut visited: Vec<lir::BlockId> = Vec::new();
        let starts_with_phi = |id: lir::BlockId| by_id(id).is_none_or(|b| matches!(b.instructions.first(), Some(Instruction::Phi { .. })));
        let mut cases: Vec<(u32, lir::BlockId)> = Vec::new();
        let push = |disc: &str, target: lir::BlockId, cases: &mut Vec<(u32, lir::BlockId)>| -> Option<()> {
            if starts_with_phi(target) {
                return None;
            }
            let tag = Self::sumnode_variant_tag(sum_ty, disc)?;
            if !cases.iter().any(|(t, _)| *t == tag) {
                cases.push((tag, target));
            }
            Some(())
        };
        push(disc_value, then_block, &mut cases)?;
        let mut cur = else_block;
        let mut hops = 0;
        loop {
            let b = by_id(cur)?;
            visited.push(cur);
            match (b.instructions.as_slice(), &b.terminator) {
                ([], Terminator::Unreachable) => break,
                ([Instruction::SumTagEq { dst, val: v, sum_ty: st, disc_value: d }], Terminator::CondJump { cond, then_block: t, else_block: e })
                    if dst == cond && *v == val && st == sum_ty =>
                {
                    push(d, *t, &mut cases)?;
                    cur = *e;
                }
                _ => return None,
            }
            hops += 1;
            if hops > 4096 {
                return None;
            }
        }
        (cases.len() >= 3).then_some((cases, visited))
    }
}

#[cfg(test)]
mod tbaa_tests {
    use super::*;
    use lin_check::types::Type;

    #[test]
    fn every_flat_scalar_has_an_element_class() {
        for ty in [
            Type::Int8, Type::UInt8, Type::Int16, Type::UInt16, Type::Int32, Type::UInt32,
            Type::Int64, Type::UInt64, Type::Float32, Type::Float64,
        ] {
            assert!(Codegen::is_flat_scalar(&ty));
            assert!(ElemClass::of(&ty).is_some(), "{ty:?} has no TBAA element class");
        }
    }

    #[test]
    fn element_classes_follow_storage_width_and_kind() {
        assert_eq!(ElemClass::of(&Type::Int32), ElemClass::of(&Type::UInt32));
        assert_ne!(ElemClass::of(&Type::Int32), ElemClass::of(&Type::Float32));
        assert_ne!(ElemClass::of(&Type::Int64), ElemClass::of(&Type::Float64));
        assert_eq!(ElemClass::of(&Type::Str), None);
    }
}

/// Whether `name` has the form of a standard-library, runtime or imported-module symbol.
fn may_be_module_symbol(name: &str) -> bool {
    name.starts_with("std_")
        || name.starts_with("lin_")
        || name.match_indices("_h").any(|(i, _)| {
            let rest = &name.as_bytes()[i + 2..];
            rest.len() > 16 && rest[16] == b'_' && rest[..16].iter().all(u8::is_ascii_hexdigit)
        })
}
