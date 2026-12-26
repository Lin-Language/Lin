//! Return aliasing of Lin functions, and the shell frees it lets the lowerer's guards drop.
//!
//! THE CONVENTION, AS A CHECKED FACT. A Lin function returns an owned union unless something it returns may be
//! (an alias of) a union parameter: the lowerer `CloneBox`es a returned parameter itself, but a call that forwards
//! its union argument (a runtime symbol or intrinsic that is not known to allocate) can still hand the caller's
//! shell back. [`ret_may_alias_param`] decides this per function. A callee reached through a closure value is any
//! Lin function of the program, so an indirect call's result is fresh only when NO function of the program (this
//! module's, and every import's: [`ANY_ALIAS_KEY`]) may return an alias; otherwise the guard stays.
//!
//! A caller that boxes a concrete value into a union / `AnyVal` parameter owns the 16-byte shell: the callee
//! only borrows it. The lowerer frees that shell with `FreeBoxShellIfDistinct { val: shell, other: result }`
//! because a callee that returns its borrowed parameter could hand back the very same shell, which the
//! caller then owns as the result. Lin callees already return an OWNED value (a returned union parameter is
//! `CloneBox`ed), so for most callees the guard is dead weight and hides the real convention.
//!
//! This pass computes, per function, whether any `Return` operand may be (an alias of) one of its
//! parameters ([`ret_may_alias_param`]), to a fixpoint over the module's direct calls, and rewrites the
//! guarded free into a plain `FreeBoxShell` when the result is that of a direct call to a function that
//! provably does not. It is the callee-owned-return convention made checkable: an unresolved callee (an
//! import, an indirect call) keeps the guard.

use std::collections::{HashMap, HashSet};

use crate::ir::*;
use crate::repr::Repr;

/// Key in the exported / imported facts map: true when some function of that module (or of one of its imports) may
/// return an alias of a union parameter. An indirect call can reach any function, so it needs the whole program.
pub const ANY_ALIAS_KEY: &str = "\0any-alias";

/// Prefix of the facts, in the same map, that say whether a function of the program (any module) may mutate or free heap
/// memory a borrowed view could point into (`true`), or provably cannot (`false`). Only functions some module defines have
/// a fact; a runtime or foreign symbol has none and is a mutator unless audited (`rc_insert::leaf_runtime_call`). See
/// [`heap_mutator_facts`].
pub const HEAP_FACT_PREFIX: &str = "\0heap:";

/// Intrinsics whose result is a NEW box (or a new heap value), never one of their arguments. `Own` in the
/// convention table only says the caller receives a +1, not that the pointer is distinct (a retaining forward of
/// an argument is also +1), so this is an explicit allowlist.
pub(crate) fn allocates_fresh_result(i: &Intrinsic) -> bool {
    use Intrinsic::*;
    matches!(
        i,
        BoxNull | BoxBool | BoxInt32 | BoxInt64 | BoxFloat64 | BoxStr | BoxObject | BoxArray | BoxFunction | ToJson | Keys | ValueKey | ArrayAlloc | BoxSum
            | ArrayAllocate | ArrayAllocateFilled | FlatArrayAlloc(_) | ObjectAlloc | Alloc | ToString | TaggedToString | IntToString | FloatToString
            | BoolToString | NullToString | StringConcat | StringBuildN | Concat | ArrayConcat | ListCopy | ListWindows | MapOmit | ListReversed
            | ListJoined { .. } | ListView { .. }
            // concurrency family, read against `async_rt.rs` / `shared.rs`: a promise is boxed into a new shell
            // (`box_promise`); `lin_await_promise` copies or moves the settled value out; `lin_shared_new` boxes a
            // private deep copy; `lin_shared_get` / `lin_shared_with_lock` return a `lin_transfer_clone` (a new
            // `alloc_tagged`, except that a CACHED scalar box -- a small int or bool, an immutable static no one
            // frees -- comes back as the same static pointer, which is still safe to treat as fresh: nothing
            // ever frees or mutates it); `lin_worker_request` returns the worker thread's own reply value (a
            // plain scalar reply is the handler's owned box passed through uncopied, otherwise a deep copy)
            | Async | AsyncLast | Await | AwaitLast | Timeout | DeepClone | ShallowClone | SharedNew | SharedGet | SharedWithLock | Request | RequestLast
            // stream family, read against `stream.rs`: every adapter / sink builds a `StreamBox::new_boxed`; the
            // terminals return `alloc_tagged` data, `make_error_tagged` or null; `lin_tar_header` builds a new metadata object (never the entry it reads)
            | StreamRead | StreamTake | StreamDrop | StreamMap | StreamFilter | StreamTakeWhile | StreamDropWhile
            | StreamFlatMap | StreamFlatten | StreamConcat | StreamChunks | StreamLines | StreamManifest | StreamFiles
            | StreamGunzip | StreamGzip | StreamInflate | StreamDeflate | StreamWrite | StreamWriteLines | StreamDrain
            | StreamCollect | StreamReadText | StreamPromise | StreamFor | StreamUntar | StreamTarEntries | TarBody | TarHeader
            | StreamSliding | StreamPairwise | StreamIntersperse | StreamDedup | StreamZipWith | StreamCount | StreamClose
            // a found item is moved out of the source, a verdict is a new box, a reduction is the consumed accumulator
            // or the reducer's owned result
            | StreamReduce | StreamFind | StreamSome | StreamEvery | StreamWhile
            // `lin_from_json` (decode.rs): a rebuilt value, `lin_tagged_clone` of the input (a new `alloc_tagged` box, or a
            // cached static scalar box nothing frees) or a new decode `Error`; never the input box itself
    ) || matches!(i, FromJson { .. } | Narrow { boxed: true, .. } | ConvertContainer { .. })
}

/// Runtime symbols audited in `lin-runtime` to return a FRESH value on every path (a new `alloc_tagged` box, a
/// new array or stream), never one of their arguments. Everything else named `lin_*` is unknown. Each entry was
/// read against its definition; add a symbol only after doing the same.
pub(crate) const RUNTIME_FRESH_RESULT: &[&str] = &[
    "lin_array_slice_dyn",
    "lin_array_concat_dyn",
    "lin_array_append_dyn",
    "lin_array_prepend_dyn",
    "lin_array_unique",
    "lin_stream_cycle",
    "lin_stream_repeat",
    "lin_keys_any",
    // `alloc_tagged` of a new string, or `make_error_tagged`, on every path
    "lin_string_from_utf8",
    // each read against its definition: a new `StreamBox`, an `alloc_tagged` / `json_to_tagged` value, a
    // `make_error_tagged` error or null, a `DecimalBox` / `BigInt` box, never an argument
    "lin_stream_for",
    // the thunk's own owned result, or a new `make_error_tagged` error
    "lin_test_guard",
    "lin_stream_csv_rows",
    "lin_stream_csv_records",
    "lin_stream_csv_records_projected",
    "lin_fs_write_json",
    "lin_fs_write_json_compact",
    "lin_fs_write_lines",
    "lin_fs_write_file_bytes",
    "lin_jq_query",
    "lin_regex_find",
    // a new array of new `Match` objects, on every path
    "lin_regex_find_all",
    // `alloc_tagged` of a retained key / value (or of null), on every path
    "lin_map_raw_key_at",
    "lin_map_raw_value_at",
    "lin_array_at",
    // the box `lin_array_at` builds, holding the list's reference
    "lin_list_take",
    // `make_exec_result` / `lin_box_int64` / `lin_box_int32` of a new value, or `make_error_tagged`
    "lin_process_exec",
    "lin_process_shell",
    "lin_pair_process_spawn",
    "lin_pair_process_read_stdout",
    "lin_http_fetch_with",
    "lin_template_render",
    "lin_template_render_path",
    "lin_box_sumnode",
    "lin_pair_udp_send_to",
    "lin_udp_recv",
    "lin_udp_recv_from",
    "lin_pair_tcp_send",
    "lin_tcp_recv",
    "lin_decimal_add",
    "lin_decimal_sub",
    "lin_decimal_mul",
    "lin_decimal_div",
    "lin_decimal_pow",
    "lin_decimal_neg",
    "lin_decimal_abs",
    "lin_decimal_round",
    "lin_decimal_set_scale",
    "lin_pair_decimal_to_int64",
    "lin_bignum_add",
    "lin_bignum_sub",
    "lin_bignum_mul",
    "lin_bignum_div",
    "lin_bignum_mod",
    "lin_bignum_pow",
    "lin_bignum_modpow",
    "lin_bignum_neg",
    "lin_bignum_abs",
    "lin_pair_bignum_to_int64",
];

/// Can a value of this type BE a `TaggedVal` shell? Only a boxed union / `AnyVal` can; a string, array, record or
/// scalar result is never the caller's argument shell, whatever the callee does.
fn can_be_shell(ty: &lin_check::types::Type) -> bool {
    // Everything but a scalar or a plain heap pointer: a boxed union / `AnyVal`, a sum, a named nullable
    // (`Named | Null` is a boxed `TaggedVal*`), and the raw nullable forms (physically boxed in places).
    use lin_check::classify::{classify, TypeClass};
    !matches!(classify(ty), TypeClass::Scalar | TypeClass::Heap(_))
}

/// Whether converting a box from `from` to `to` may yield the same box. Retagging a number makes a new one.
fn hands_on_shell(from: &lin_check::types::Type, to: &lin_check::types::Type) -> bool {
    can_be_shell(from) && can_be_shell(to) && lin_check::compat::number_retags(from, to) == 0
}

/// What `Intrinsic::Freeze` hands back, by the argument it is given (codegen, `intrinsics.rs`): an argument that is a boxed
/// `TaggedVal` union / `AnyVal` is frozen in place and an INDEPENDENT clone of the box is returned (#281); a sum node (a raw
/// `*SumNode`, also when nullable), a raw nullable record, a packed record and every concrete heap value come back as the SAME
/// pointer. So the result is a new box only when the argument is a boxed union held in a boxed representation; anything else may
/// hand back its argument (for a sum type that is physically boxed, the caller's shell).
fn freeze_clones_box(f: &LinFunction, args: &[Temp]) -> bool {
    use lin_check::classify::{classify, TypeClass};
    args.first().is_some_and(|a| f.temp_types.get(a).is_some_and(|ty| matches!(classify(ty), TypeClass::Boxed(_))) && is_tagged_box(f, *a))
}

/// What `freeze(v)` hands back, read off codegen's `Intrinsic::Freeze` (same branch order):
/// - a raw `*SumNode` / nullable sum node, or a raw nullable record: the graph is sealed in place and the SAME
///   pointer comes back, now immortal (`Immortal`);
/// - a boxed union / `AnyVal`: sealed in place, then a NEW box over the immortal payload (`lin_tagged_clone`, `FreshBox`);
/// - a closure: not sealed, the same pointer with its own retain (`Retained`, an owned +1);
/// - any other heap value (a packed record, a string, an array, a map): sealed in place, the same pointer (`Immortal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreezeResult {
    Immortal,
    FreshBox,
    Retained,
}

pub fn freeze_result(ty: &lin_check::types::Type, repr: &Repr) -> FreezeResult {
    use crate::repr::Layout;
    if crate::repr::sum_type_eligible(ty) || crate::repr::nullable_sum(ty).is_some() || matches!(repr, Repr::Packed(Layout::NullableRecord { .. })) {
        FreezeResult::Immortal
    } else if lin_check::classify::classify(ty).is_boxed_union_codegen() {
        FreezeResult::FreshBox
    } else if matches!(ty, lin_check::types::Type::Function { .. }) {
        FreezeResult::Retained
    } else {
        FreezeResult::Immortal
    }
}

/// Is `t` held as a `TaggedVal*` box according to the representation table? Anything not proven boxed (a packed
/// record, a sum node, a nullable record, a flat nullable, or no table at all) is not: `CloneBox` of such a
/// source retains and forwards the same pointer.
fn is_tagged_box(f: &LinFunction, t: Temp) -> bool {
    matches!(f.repr.get(t.0 as usize), Some(Repr::Boxed(_)))
}

/// Per function: may a `Return` operand alias one of its parameters (or the result of a call that may hand
/// one back)? Conservative: anything unknown says yes.
pub fn ret_may_alias_param(module: &LinModule, imported: &HashMap<String, bool>, closed_world: bool) -> HashMap<FuncId, bool> {
    let by_name: HashMap<&str, FuncId> = module.functions.iter().filter_map(|f| f.name.as_deref().map(|n| (n, f.id))).collect();
    let mut ret: HashMap<FuncId, bool> = module.functions.iter().map(|f| (f.id, false)).collect();
    loop {
        let mut changed = false;
        for f in &module.functions {
            if ret[&f.id] {
                continue;
            }
            let indirect_may_alias = !closed_world || imported.get(ANY_ALIAS_KEY).copied().unwrap_or(false) || ret.values().any(|v| *v);
            if returns_alias(f, &ret, &by_name, imported, indirect_may_alias) {
                ret.insert(f.id, true);
                changed = true;
            }
        }
        if !changed {
            if std::env::var_os("LIN_ALIAS_WHY").is_some() {
                for f in &module.functions {
                    if ret[&f.id] {
                        eprintln!("[alias-why] {}", f.name.as_deref().unwrap_or("?"));
                    }
                }
            }
            return ret;
        }
    }
}

fn returns_alias(f: &LinFunction, ret: &HashMap<FuncId, bool>, by_name: &HashMap<&str, FuncId>, imported: &HashMap<String, bool>, indirect_may_alias: bool) -> bool {
    if !can_be_shell(&f.ret_ty) {
        return false;
    }
    // only a parameter that can BE a caller's shell: a string / array / scalar parameter, or a packed one (a sum node, a
    // nullable record), is never the TaggedVal box a callee hands back
    let mut set: HashSet<Temp> = f.params.iter().filter(|(t, ty)| can_be_shell(ty) && !matches!(f.repr.get(t.0 as usize), Some(Repr::Packed(_) | Repr::FlatScalar(_) | Repr::FlatNullable { .. } | Repr::Bottom))).map(|(t, _)| *t).collect();
    loop {
        let before = set.len();
        for i in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
            match i {
                Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => {
                    if set.contains(src) {
                        set.insert(*dst);
                    }
                }
                // (relies on `can_be_shell`: a value of a scalar or plain heap type is never physically a `TaggedVal`, so converting
                // out of or into one cannot be the caller's shell)
                // a conversion keeps the caller's shell only between two shell-typed values: out of a shell (a payload pointer: a
                // record, a string) and into one from a concrete value (`lin_box_*` makes a NEW shell) it cannot hand back the argument
                Instruction::Coerce { dst, src, from_ty, to_ty } => {
                    if set.contains(src) && hands_on_shell(from_ty, to_ty) {
                        set.insert(*dst);
                    }
                }
                Instruction::Phi { dst, incomings, .. } => {
                    if incomings.iter().any(|(t, _)| set.contains(t)) {
                        set.insert(*dst);
                    }
                }
                Instruction::Call { dst, callee, args, ret_ty } => {
                    let known_fresh = !can_be_shell(ret_ty) || match callee {
                        CallTarget::Direct(g) => !ret.get(g).copied().unwrap_or(true),
                        CallTarget::Named(n) => match by_name.get(n.as_str()) {
                            Some(g) => !ret.get(g).copied().unwrap_or(true),
                            None => RUNTIME_FRESH_RESULT.contains(&n.as_str()) || imported.get(n.as_str()).is_some_and(|r| !*r),
                        },
                        // a closure is a Lin function of this program: fresh when no function of the program may return an
                        // alias (`any_alias`, below)
                        CallTarget::Indirect(_) => !indirect_may_alias,
                    };
                    if !known_fresh && args.iter().any(|a| set.contains(a)) {
                        if std::env::var_os("LIN_ALIAS_WHY").is_some() && !set.contains(dst) {
                            eprintln!("[alias-via] {} <- {:?}", f.name.as_deref().unwrap_or("?"), callee);
                        }
                        set.insert(*dst);
                    }
                }
                Instruction::CallIntrinsic { dst, intrinsic, args, .. } => {
                    if !allocates_fresh_result(intrinsic) && !(matches!(intrinsic, Intrinsic::Freeze) && freeze_clones_box(f, args)) && args.iter().any(|a| set.contains(a)) {
                        if std::env::var_os("LIN_ALIAS_WHY").is_some() && !set.contains(dst) {
                            eprintln!("[alias-via] {} <- intrinsic {:?}", f.name.as_deref().unwrap_or("?"), intrinsic);
                        }
                        set.insert(*dst);
                    }
                }
                // a clone of a tagged box is a new box; of a packed / sum / nullable source it is the same pointer
                Instruction::CloneBox { dst, src, .. } => {
                    if set.contains(src) && !is_tagged_box(f, *src) {
                        set.insert(*dst);
                    }
                }
                _ => {}
            }
        }
        if set.len() == before {
            break;
        }
    }
    // What `rc_insert` (the only source of RC) does at a `Return`: it consumes the returned class, and a class the function
    // does not own (a parameter and its aliases) is `CloneBox`ed first, as is every non-owned incoming of a phi. So a
    // parameter, or a phi of one, comes back as a NEW box; the caller's shell can only come back through a call or
    // intrinsic that forwards its argument (`via_call`: such a result and its `Copy` / `Bind` / shell-to-shell `Coerce`
    // aliases, phis over it and same-pointer clones of it).
    let mut via_call: HashSet<Temp> = HashSet::new();
    loop {
        let before = via_call.len();
        for i in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
            match i {
                Instruction::Call { dst, .. } | Instruction::CallIntrinsic { dst, .. } if set.contains(dst) => {
                    via_call.insert(*dst);
                }
                Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } if via_call.contains(src) => {
                    via_call.insert(*dst);
                }
                Instruction::Coerce { dst, src, from_ty, to_ty } if via_call.contains(src) && hands_on_shell(from_ty, to_ty) => {
                    via_call.insert(*dst);
                }
                // a phi of a forwarded result (`if c then ext(p) else fresh()`), and a clone that forwards the same pointer
                Instruction::Phi { dst, incomings, .. } if incomings.iter().any(|(t, _)| via_call.contains(t)) => {
                    via_call.insert(*dst);
                }
                Instruction::CloneBox { dst, src, .. } if via_call.contains(src) && !is_tagged_box(f, *src) => {
                    via_call.insert(*dst);
                }
                _ => {}
            }
        }
        if via_call.len() == before {
            break;
        }
    }
    f.blocks.iter().any(|b| matches!(&b.terminator, Terminator::Return(Some(t)) if via_call.contains(t)))
}

/// The return-alias facts of a WHOLE program (every module, imports and entry), by symbol name, with
/// [`ANY_ALIAS_KEY`]. An indirect call can reach a closure of any module, including one compiled after the caller, so
/// the fact is only known once every module is lowered: modules are swept in order assuming no function aliases; if
/// some function does, the sweep is redone with every indirect call assumed to alias (the fact only ever goes from
/// false to true, so at most one redo). The result is valid for every module as a closed world.
pub fn whole_program_alias_facts(modules: &[&LinModule]) -> HashMap<String, bool> {
    let mut any = false;
    loop {
        let mut facts: HashMap<String, bool> = HashMap::new();
        facts.insert(ANY_ALIAS_KEY.to_string(), any);
        let mut found = false;
        for m in modules {
            let ret = ret_may_alias_param(m, &facts, true);
            found |= ret.values().any(|v| *v);
            for f in &m.functions {
                if let Some(n) = &f.name {
                    facts.insert(n.clone(), ret[&f.id]);
                }
            }
        }
        if any || !found {
            facts.insert(ANY_ALIAS_KEY.to_string(), any || found);
            facts.extend(heap_mutator_facts(modules));
            facts.extend(crate::dps::fresh_facts(modules));
            return facts;
        }
        any = true;
    }
}

/// Which functions of the whole program may mutate or free heap memory a borrowed view could point into: they contain a
/// field / element / slot / cell store, an intrinsic that is not purely borrowing, an indirect call, or a call of a
/// symbol no module defines (a runtime or foreign symbol), or they call such a function (a least fixed point over the
/// program's call graph). Keyed `HEAP_FACT_PREFIX + name`; a name two functions share is a mutator.
pub fn heap_mutator_facts(modules: &[&LinModule]) -> HashMap<String, bool> {
    let mut count: HashMap<&str, usize> = HashMap::new();
    for m in modules {
        for f in &m.functions {
            if let Some(n) = &f.name {
                *count.entry(n.as_str()).or_default() += 1;
            }
        }
    }
    // per function: (name, is a direct mutator, names it calls)
    let mut info: Vec<(String, bool, Vec<String>)> = Vec::new();
    for m in modules {
        let id_name: HashMap<FuncId, &str> = m.functions.iter().filter_map(|f| f.name.as_deref().map(|n| (f.id, n))).collect();
        for f in &m.functions {
            let Some(name) = &f.name else { continue };
            let mut direct = count[name.as_str()] > 1;
            let mut calls = Vec::new();
            for i in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
                match i {
                    Instruction::FieldSet { .. } | Instruction::IndexSet { .. } | Instruction::GlobalValSet { .. } | Instruction::CellSet { .. } => direct = true,
                    Instruction::CallIntrinsic { .. } if crate::rc_insert::clobbers(&f.temp_types, i) => direct = true,
                    Instruction::Call { .. } if crate::rc_insert::leaf_runtime_call(&f.temp_types, i) => {}
                    Instruction::Call { callee, .. } => match callee {
                        CallTarget::Indirect(_) => direct = true,
                        CallTarget::Direct(id) => match id_name.get(id) {
                            Some(n) => calls.push(n.to_string()),
                            None => direct = true,
                        },
                        CallTarget::Named(n) => {
                            if count.contains_key(n.as_str()) {
                                calls.push(n.clone());
                            } else {
                                direct = true;
                            }
                        }
                    },
                    _ => {}
                }
            }
            info.push((name.clone(), direct, calls));
        }
    }
    let mut mutating: HashSet<String> = info.iter().filter(|(_, d, _)| *d).map(|(n, _, _)| n.clone()).collect();
    loop {
        let mut grew = false;
        for (n, _, calls) in &info {
            if !mutating.contains(n) && calls.iter().any(|c| mutating.contains(c)) {
                mutating.insert(n.clone());
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    info.into_iter().map(|(n, _, _)| { let m = mutating.contains(&n); (format!("{HEAP_FACT_PREFIX}{n}"), m) }).collect()
}

/// Rewrite `FreeBoxShellIfDistinct { val, other }` to `FreeBoxShell { val }` when `other` is the result of a
/// call that cannot return an alias of its arguments and `val` is a real `TaggedVal` shell (the caller-side
/// exclusions: a sum node or nullable record is not boxed, so it never has a shell to free. Codegen treats
/// `FreeBoxShell` and `FreeBoxShellIfDistinct` alike for them: a nullable record / nullable sum is a no-op, and a
/// plain sum node, when it is the fresh projection of a `Coerce`, has its own reference released (only if
/// distinct from `other`, for the guarded form), never freed as a 16-byte box, #426). Must run AFTER `repr::run`. Returns the module's exported return-alias facts, by symbol name,
/// for its importers; they are computed once.
pub fn resolve_guarded_shell_frees(module: &mut LinModule, imported: &HashMap<String, bool>, closed_world: bool) -> HashMap<String, bool> {
    let ret = ret_may_alias_param(module, imported, closed_world);
    // the exported fact is the honest one (this module's functions and its imports'). The REWRITE needs the whole
    // program: an indirect call can reach a closure of any module, so with `closed_world` the caller promises that
    // `imported` holds the facts of EVERY module of the program (`whole_program_alias_facts`); without it every indirect
    // call stays an unknown
    let honest_any = imported.get(ANY_ALIAS_KEY).copied().unwrap_or(false) || ret.values().any(|v| *v);
    let any_alias = !closed_world || honest_any;
    let by_name: HashMap<String, FuncId> = module.functions.iter().filter_map(|f| f.name.clone().map(|n| (n, f.id))).collect();
    for f in &mut module.functions {
        // temps defined exactly once, by a call to a callee that does not return an argument
        let mut def_count: HashMap<Temp, usize> = HashMap::new();
        let mut owned_result: HashSet<Temp> = HashSet::new();
        for i in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
            for d in crate::liveness::instr_use_def(i).1 {
                *def_count.entry(d).or_insert(0) += 1;
            }
            if let Instruction::Call { dst, callee, ret_ty, .. } = i {
                let fresh = !can_be_shell(ret_ty) || match callee {
                    CallTarget::Direct(g) => ret.get(g).is_some_and(|r| !*r),
                    CallTarget::Named(name) => match by_name.get(name) {
                        Some(g) => ret.get(g).is_some_and(|r| !*r),
                        None => RUNTIME_FRESH_RESULT.contains(&name.as_str()) || imported.get(name.as_str()).is_some_and(|r| !*r),
                    },
                    CallTarget::Indirect(_) => !any_alias,
                };
                if fresh {
                    owned_result.insert(*dst);
                }
            }
        }
        let tagged: HashSet<Temp> = f.temp_types.keys().copied().filter(|t| is_tagged_box(f, *t)).collect();
        for b in &mut f.blocks {
            for i in &mut b.instructions {
                match i {
                    Instruction::FreeBoxShellIfDistinct { val, other } => {
                        if owned_result.contains(other) && def_count.get(other) == Some(&1) && tagged.contains(val) {
                            *i = Instruction::FreeBoxShell { val: *val };
                        }
                    }
                    // the full-release twin (a combinator's per-iteration element box against the callback's result)
                    Instruction::ReleaseIfDistinct { val, other } => {
                        if owned_result.contains(other) && def_count.get(other) == Some(&1) && tagged.contains(val) {
                            // without the box's type the release cannot be emitted: keep the guard
                            if let Some(ty) = f.temp_types.get(val).cloned() {
                                *i = Instruction::Release { val: *val, ty };
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if std::env::var_os("LIN_BOX_SHELL_REPORT").is_some() {
        for f in &module.functions {
            if ret.get(&f.id).copied().unwrap_or(true) {
                eprintln!("[box-shell] function may return an alias: {}", f.name.clone().unwrap_or_default());
            }
        }
        // the guards that stay, by what produced the result
        for f in &module.functions {
            let mut defs: HashMap<Temp, String> = HashMap::new();
            for i in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
                let d = match i {
                    Instruction::Call { dst, callee: CallTarget::Named(n), .. } => Some((*dst, format!("call {n}"))),
                    Instruction::Call { dst, callee: CallTarget::Direct(g), .. } => Some((*dst, format!("call direct fn#{} (may return an arg: {})", g.0, ret.get(g).copied().unwrap_or(true)))),
                    Instruction::Call { dst, callee: CallTarget::Indirect(_), .. } => Some((*dst, "call indirect".to_string())),
                    Instruction::CallIntrinsic { dst, intrinsic, .. } => Some((*dst, format!("intrinsic {intrinsic:?}"))),
                    Instruction::Phi { dst, .. } => Some((*dst, "phi".to_string())),
                    Instruction::Index { dst, .. } => Some((*dst, "index".to_string())),
                    Instruction::Coerce { dst, .. } => Some((*dst, "coerce".to_string())),
                    Instruction::CloneBox { dst, .. } => Some((*dst, "clonebox".to_string())),
                    Instruction::Copy { dst, .. } | Instruction::Bind { dst, .. } => Some((*dst, "alias".to_string())),
                    _ => None,
                };
                if let Some((t, d)) = d {
                    defs.insert(t, d);
                }
            }
            for i in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
                let (kind, other) = match i {
                    Instruction::FreeBoxShellIfDistinct { other, .. } => ("shell", other),
                    Instruction::ReleaseIfDistinct { other, .. } => ("release", other),
                    Instruction::ReleaseRawIfDistinct { other, .. } => ("release-raw", other),
                    _ => continue,
                };
                eprintln!("[box-shell] {kind} guard stays: {}", defs.get(other).cloned().unwrap_or_else(|| "param / other".into()));
            }
        }
    }
    let mut out: HashMap<String, bool> = module.functions.iter().filter_map(|f| f.name.clone().map(|n| (n, ret[&f.id]))).collect();
    out.insert(ANY_ALIAS_KEY.to_string(), honest_any);
    for f in &mut module.functions {
        f.ret_may_alias = ret[&f.id];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lin_check::types::Type;

    fn func(id: u32, name: &str, params: Vec<(Temp, Type)>, instrs: Vec<Instruction>, term: Terminator, ret: Type) -> LinFunction {
        let mut temp_types: HashMap<Temp, Type> = params.iter().cloned().collect();
        for t in 0..8u32 {
            temp_types.entry(Temp(t)).or_insert_with(|| ret.clone());
        }
        let len = instrs.len();
        LinFunction {
            id: FuncId(id),
            name: Some(name.into()),
            params,
            is_closure: false,
            ret_ty: ret,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: vec![BasicBlock { id: BlockId(0), label: None, instructions: instrs, terminator: term, span: None, instr_spans: vec![None; len] }],
            temp_types,
            temp_count: 16,
            intrinsic_slots: HashMap::new(),
            repr: vec![Repr::boxed_opaque(); 16],
            coverage_origin: None,
            substr_fuse: HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: HashMap::new(),
            tco_exact_slots: Vec::new(),
            consumed_global_slots: Vec::new(),
            alias_boxes: Default::default(),
            borrowed_record_lists: Default::default(),
            ret_may_alias: false,
            rc_taken: Default::default(),
        }
    }

    fn module(functions: Vec<LinFunction>) -> LinModule {
        LinModule { functions, global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default() }
    }

    fn caller(callee: CallTarget) -> LinFunction {
        let u = Type::TypeVar(u32::MAX);
        func(
            0,
            "caller",
            vec![],
            vec![
                Instruction::Const { dst: Temp(1), val: Const::Int(1, Type::Int32) },
                Instruction::Coerce { dst: Temp(2), src: Temp(1), from_ty: Type::Int32, to_ty: u.clone() },
                Instruction::Call { dst: Temp(3), callee, args: vec![Temp(2)], ret_ty: u.clone() },
                Instruction::FreeBoxShellIfDistinct { val: Temp(2), other: Temp(3) },
            ],
            Terminator::Return(Some(Temp(3))),
            u,
        )
    }

    fn guarded(m: &LinModule) -> usize {
        m.functions[0].blocks[0].instructions.iter().filter(|i| matches!(i, Instruction::FreeBoxShellIfDistinct { .. })).count()
    }

    /// A callee that returns a fresh clone of its union parameter, the parameter itself or a copy of it does not hand the
    /// caller's shell back (`rc_insert` clones a returned class the function does not own, PERFORMANCE.md § Ownership insertion stage 9); one that
    /// returns the result of an unresolved call on it does.
    #[test]
    fn the_guarded_shell_free_is_dropped_only_for_a_callee_that_returns_an_owned_value() {
        let u = Type::TypeVar(u32::MAX);
        let p = vec![(Temp(0), u.clone())];
        let clone = func(1, "clone", p.clone(), vec![Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: u.clone() }], Terminator::Return(Some(Temp(1))), u.clone());
        let ident = func(1, "ident", p.clone(), vec![], Terminator::Return(Some(Temp(0))), u.clone());
        let via_copy = func(1, "via_copy", p.clone(), vec![Instruction::Copy { dst: Temp(1), src: Temp(0) }], Terminator::Return(Some(Temp(1))), u.clone());
        let via_ext = func(
            1,
            "via_ext",
            p.clone(),
            vec![Instruction::Call { dst: Temp(1), callee: CallTarget::Named("ext".into()), args: vec![Temp(0)], ret_ty: u.clone() }],
            Terminator::Return(Some(Temp(1))),
            u.clone(),
        );
        for (callee, kept) in [(clone, 0), (ident, 0), (via_copy, 0), (via_ext, 1)] {
            let name = callee.name.clone().unwrap();
            let mut m = module(vec![caller(CallTarget::Direct(FuncId(1))), callee]);
            resolve_guarded_shell_frees(&mut m, &HashMap::new(), true);
            assert_eq!(guarded(&m), kept, "{name}");
        }
        // an import known not to return an argument resolves the guard; an unknown one does not
        let mut m = module(vec![caller(CallTarget::Named("lib_f".into()))]);
        resolve_guarded_shell_frees(&mut m, &HashMap::new(), true);
        assert_eq!(guarded(&m), 1);
        resolve_guarded_shell_frees(&mut m, &HashMap::from([("lib_f".to_string(), false)]), true);
        assert_eq!(guarded(&m), 0);
    }

    /// Review of #341: `CloneBox` of a source that is not a `TaggedVal` box (a sum node, a packed or nullable
    /// record) retains and forwards the same pointer. Returned, it is an alias of the parameter the function does not
    /// own, which `rc_insert` clones at the return, so neither callee hands back the caller's shell.
    #[test]
    fn a_clone_of_a_non_box_source_is_cloned_again_at_the_return() {
        let u = Type::TypeVar(u32::MAX);
        for (boxed, kept) in [(true, 0), (false, 0)] {
            let mut callee = func(1, "clone", vec![(Temp(0), u.clone())], vec![Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: u.clone() }], Terminator::Return(Some(Temp(1))), u.clone());
            if !boxed {
                // not PROVEN boxed (a packed repr is never a caller's shell, so it would not even be seeded)
                callee.repr[0] = Repr::Unknown;
            }
            let mut m = module(vec![caller(CallTarget::Direct(FuncId(1))), callee]);
            resolve_guarded_shell_frees(&mut m, &HashMap::new(), true);
            assert_eq!(guarded(&m), kept, "boxed={boxed}");
        }
    }

    /// Review of #341: the freed shell itself must be a `TaggedVal` box (the caller-side exclusions: a sum node or
    /// a nullable record has no shell), whatever the callee does.
    #[test]
    fn a_shell_that_is_not_a_box_keeps_its_guard() {
        let u = Type::TypeVar(u32::MAX);
        let callee = func(1, "clone", vec![(Temp(0), u.clone())], vec![Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: u.clone() }], Terminator::Return(Some(Temp(1))), u.clone());
        let mut c = caller(CallTarget::Direct(FuncId(1)));
        c.repr[2] = Repr::Bottom;
        let mut m = module(vec![c, callee]);
        resolve_guarded_shell_frees(&mut m, &HashMap::new(), true);
        assert_eq!(guarded(&m), 1);
    }

    /// Review of #342: a non-sealable `Named | Null` (and a sum, and a union of records) is a boxed `TaggedVal*`
    /// too, so a call returning one keeps its guard; a string, an array or a scalar result does not.
    #[test]
    fn union_shaped_results_can_be_shells_and_plain_heap_values_cannot() {
        use lin_check::types::Type;
        let named_nullable = Type::Union(vec![Type::Named("Thing".into()), Type::Null]);
        let sum = Type::Union(vec![Type::Str, Type::Int32]);
        assert!(can_be_shell(&named_nullable));
        assert!(can_be_shell(&sum));
        assert!(can_be_shell(&Type::TypeVar(u32::MAX)));
        assert!(!can_be_shell(&Type::Str));
        assert!(!can_be_shell(&Type::Int32));
        assert!(!can_be_shell(&Type::Array(Box::new(Type::Int32))));
        // and end to end: the callee forwards the argument through an unaudited symbol, the call result is a named nullable
        let u = Type::TypeVar(u32::MAX);
        let ident = func(
            1,
            "ident",
            vec![(Temp(0), u.clone())],
            vec![Instruction::Call { dst: Temp(1), callee: CallTarget::Named("ext".into()), args: vec![Temp(0)], ret_ty: named_nullable.clone() }],
            Terminator::Return(Some(Temp(1))),
            named_nullable.clone(),
        );
        let mut c = caller(CallTarget::Direct(FuncId(1)));
        if let Instruction::Call { ret_ty, .. } = &mut c.blocks[0].instructions[2] {
            *ret_ty = named_nullable;
        }
        let mut m = module(vec![c, ident]);
        resolve_guarded_shell_frees(&mut m, &HashMap::new(), true);
        assert_eq!(guarded(&m), 1);
    }

    /// Review of #346: an indirect call's guard is resolved only when no function of the program may return an alias
    /// of a union parameter; one that forwards its argument through an unaudited symbol (`via_ext`) keeps every indirect
    /// guard, and the fact is exported for importers under `ANY_ALIAS_KEY`.
    #[test]
    fn indirect_guards_resolve_only_when_no_function_may_return_an_alias() {
        let u = Type::TypeVar(u32::MAX);
        let fn_ty = Type::Function { params: vec![u.clone()], ret: Box::new(u.clone()), required: 1, lset: lin_check::types::LambdaSet::Top, opaque: false };
        let mk = |forwarder: bool| {
            let mut c = caller(CallTarget::Indirect(Temp(7)));
            c.params.push((Temp(7), fn_ty.clone()));
            c.temp_types.insert(Temp(7), fn_ty.clone());
            let other = if forwarder {
                func(1, "via_ext", vec![(Temp(0), u.clone())], vec![Instruction::Call { dst: Temp(1), callee: CallTarget::Named("ext".into()), args: vec![Temp(0)], ret_ty: u.clone() }], Terminator::Return(Some(Temp(1))), u.clone())
            } else {
                func(1, "clone", vec![(Temp(0), u.clone())], vec![Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: u.clone() }], Terminator::Return(Some(Temp(1))), u.clone())
            };
            module(vec![c, other])
        };
        let mut m = mk(false);
        let facts = resolve_guarded_shell_frees(&mut m, &HashMap::new(), true);
        assert_eq!(guarded(&m), 0);
        assert_eq!(facts.get(ANY_ALIAS_KEY), Some(&false));
        let mut m = mk(true);
        let facts = resolve_guarded_shell_frees(&mut m, &HashMap::new(), true);
        assert_eq!(guarded(&m), 1);
        assert_eq!(facts.get(ANY_ALIAS_KEY), Some(&true));
        assert!(m.functions[1].ret_may_alias);
        // an import that reports an aliasing function keeps the guard even if this module has none
        let mut m = mk(false);
        resolve_guarded_shell_frees(&mut m, &HashMap::from([(ANY_ALIAS_KEY.to_string(), true)]), true);
        assert_eq!(guarded(&m), 1);
    }

    /// Review of #346: a String parameter is never the box a callee hands back, so forwarding it through an unaudited
    /// symbol does not make the function an aliaser.
    #[test]
    fn a_non_union_parameter_forwarded_through_a_symbol_is_not_an_alias() {
        let u = Type::TypeVar(u32::MAX);
        let f = func(1, "read", vec![(Temp(0), Type::Str)], vec![Instruction::Call { dst: Temp(1), callee: CallTarget::Named("ext_read".into()), args: vec![Temp(0)], ret_ty: u.clone() }], Terminator::Return(Some(Temp(1))), u);
        let m = module(vec![f]);
        assert_eq!(ret_may_alias_param(&m, &HashMap::new(), true).get(&FuncId(1)), Some(&false));
    }

    /// Narrowing a union parameter to a record and boxing it back (`match p is Failure => p`) builds a NEW shell (`lin_box_record`),
    /// so it is not an alias of the caller's; a union-to-union conversion keeps the shell, so one of a call that may forward the
    /// parameter is. (One of the parameter itself is cloned by `rc_insert` at the return.)
    #[test]
    fn a_record_round_trip_of_a_union_parameter_is_not_an_alias() {
        let u = Type::TypeVar(u32::MAX);
        let rec = Type::Object { fields: indexmap::IndexMap::from([("k".to_string(), Type::StrLit("a".into()))]).into(), sealed: true, name: None };
        let coerce = |from: &Type, to: &Type, dst: u32, src: u32| Instruction::Coerce { dst: Temp(dst), src: Temp(src), from_ty: from.clone(), to_ty: to.clone() };
        let f = func(1, "round", vec![(Temp(0), u.clone())], vec![coerce(&u, &rec, 1, 0), coerce(&rec, &u, 2, 1)], Terminator::Return(Some(Temp(2))), u.clone());
        assert_eq!(ret_may_alias_param(&module(vec![f]), &HashMap::new(), true).get(&FuncId(1)), Some(&false));
        let g = func(1, "same", vec![(Temp(0), u.clone())], vec![coerce(&u, &u, 1, 0)], Terminator::Return(Some(Temp(1))), u.clone());
        assert_eq!(ret_may_alias_param(&module(vec![g]), &HashMap::new(), true).get(&FuncId(1)), Some(&false));
        let ext = Instruction::Call { dst: Temp(2), callee: CallTarget::Named("ext".into()), args: vec![Temp(0)], ret_ty: u.clone() };
        let h = func(1, "same_via_ext", vec![(Temp(0), u.clone())], vec![ext, coerce(&u, &u, 1, 2)], Terminator::Return(Some(Temp(1))), u.clone());
        assert_eq!(ret_may_alias_param(&module(vec![h]), &HashMap::new(), true).get(&FuncId(1)), Some(&true));
    }

    /// The identity rows over a populated representation table: a boxed named union forwarded by a call and returned through a
    /// union-to-union conversion is an alias; the same shape held as a packed nullable record is not (it is never a `TaggedVal`
    /// the caller owns).
    #[test]
    fn an_identity_conversion_aliases_only_a_boxed_parameter() {
        let rec = Type::Object { fields: indexmap::IndexMap::from([("k".to_string(), Type::StrLit("a".into()))]).into(), sealed: true, name: None };
        let nullable = Type::Union(vec![rec.clone(), Type::Null]);
        let mk = |repr: Repr| {
            let mut f = func(
                1,
                "ident",
                vec![(Temp(0), nullable.clone())],
                vec![
                    Instruction::Call { dst: Temp(2), callee: CallTarget::Named("ext".into()), args: vec![Temp(0)], ret_ty: nullable.clone() },
                    Instruction::Coerce { dst: Temp(1), src: Temp(2), from_ty: nullable.clone(), to_ty: nullable.clone() },
                ],
                Terminator::Return(Some(Temp(1))),
                nullable.clone(),
            );
            f.repr[0] = repr;
            ret_may_alias_param(&module(vec![f]), &HashMap::new(), true)[&FuncId(1)]
        };
        assert!(mk(Repr::boxed_opaque()));
        assert!(!mk(Repr::Packed(crate::repr::Layout::NullableRecord { fields: indexmap::IndexMap::from([("k".to_string(), Type::StrLit("a".into()))]) })));
    }

    /// Review of #346: an import is compiled before the modules that import it, so its indirect calls may reach a closure of a
    /// LATER module. Only the last module (closed world) may resolve an indirect guard; an import keeps it even when nothing
    /// known aliases, while its exported fact stays honest.
    #[test]
    fn an_import_keeps_its_indirect_guards_until_the_whole_program_is_known() {
        let u = Type::TypeVar(u32::MAX);
        let fn_ty = Type::Function { params: vec![u.clone()], ret: Box::new(u.clone()), required: 1, lset: lin_check::types::LambdaSet::Top, opaque: false };
        let mk = || {
            let mut c = caller(CallTarget::Indirect(Temp(7)));
            c.params.push((Temp(7), fn_ty.clone()));
            c.temp_types.insert(Temp(7), fn_ty.clone());
            module(vec![c])
        };
        let mut m = mk();
        let facts = resolve_guarded_shell_frees(&mut m, &HashMap::new(), false);
        assert_eq!(guarded(&m), 1, "an import's indirect guard stays");
        assert_eq!(facts.get(ANY_ALIAS_KEY), Some(&false), "the exported fact is honest");
        let mut m = mk();
        resolve_guarded_shell_frees(&mut m, &HashMap::new(), true);
        assert_eq!(guarded(&m), 0, "the entry module resolves it");
    }

    /// Review of #346: `Freeze` returns a fresh clone only for a boxed union held in a boxed representation; for a sum type, a
    /// raw nullable record, a packed or concrete value it returns the SAME pointer (for a sum type that is physically boxed, the
    /// caller's own shell), so such a function may return an alias and its callers keep their guards.
    #[test]
    fn freeze_is_fresh_only_for_a_boxed_union_argument() {
        let u = Type::TypeVar(u32::MAX);
        let sum = Type::Union(vec![
            Type::Object { fields: indexmap::IndexMap::from([("k".to_string(), Type::StrLit("a".into()))]).into(), sealed: true, name: None },
            Type::Object { fields: indexmap::IndexMap::from([("k".to_string(), Type::StrLit("b".into()))]).into(), sealed: true, name: None },
        ]);
        let mk = |arg_ty: Type, repr: Repr| {
            let mut f = func(
                1,
                "fz",
                vec![(Temp(0), arg_ty.clone())],
                vec![Instruction::CallIntrinsic { dst: Temp(1), intrinsic: Intrinsic::Freeze, args: vec![Temp(0)], ret_ty: arg_ty.clone() }],
                Terminator::Return(Some(Temp(1))),
                arg_ty,
            );
            f.repr[0] = repr;
            ret_may_alias_param(&module(vec![f]), &HashMap::new(), true)[&FuncId(1)]
        };
        assert!(!mk(u.clone(), Repr::boxed_opaque()), "AnyVal in a boxed repr: cloned");
        assert!(!mk(Type::Union(vec![Type::Int32, Type::Str]), Repr::boxed_opaque()), "a union in a boxed repr: cloned");
        assert!(mk(u.clone(), Repr::Unknown), "a boxed type whose repr is not proven boxed may come back as is");
        assert!(mk(sum.clone(), Repr::boxed_opaque()), "a sum type: the same pointer, even when physically boxed");
    }
}
