use super::builder_ext::BuilderExt;
use inkwell::types::{BasicMetadataTypeEnum, BasicType, BasicTypeEnum};
use inkwell::values::{
    BasicMetadataValueEnum, BasicValueEnum, FunctionValue, PointerValue,
};
use inkwell::AddressSpace;

use lin_check::types::Type;
use super::Codegen;

impl<'ctx> Codegen<'ctx> {
    /// Byte size of every closure struct. Layout: rc@0, signature id@4 (u32, 0 = no typed entry),
    /// fn_ptr@8 (boxed entry), env_ptr@16, env_size@24, default-arg descriptor@32, capture
    /// descriptor@40 (PERFORMANCE.md § Closure captures), typed entry@48 (`(env, T...) -> R`, valid when the signature id is
    /// non-zero). All closures
    /// are this fixed size so `lin_closure_release` frees them with one layout. MUST match the
    /// `CLOSURE_SIZE`/free size in `lin-runtime/src/memory.rs`.
    pub(crate) const CLOSURE_SIZE: u64 = 56;

    /// Wrap a named (top-level) LLVM function in a closure struct with a thin adapter.
    /// Named functions have signature `(T1, T2, ...) -> R` (no env_ptr).
    /// The closure ABI expects `(ptr env, T1, T2, ...) -> R`.
    /// We generate a wrapper `__cls_wrap_N(ptr _env, T1, T2, ...) -> R` that forwards the call.
    /// IR-path variant of `wrap_named_fn_as_closure`: the wrapper returns a boxed
    /// TaggedVal* (ptr), matching the uniform closure ABI the IR indirect-call path uses
    /// (where every closure returns AnyVal and the caller unboxes). The wrapped function's
    /// concrete scalar/pointer return is boxed before returning.
    /// Build (or reuse) a boxed-ABI wrapper `__cls_wrapb_<fn>(ptr env, args...) -> ptr` that
    /// ignores the env, forwards `args` to `named_fn`, and boxes the concrete return into a
    /// TaggedVal*. This is the uniform calling convention every indirect/closure call uses.
    /// Shared by closure construction and default-argument descriptor entries.
    ///
    /// `lin_ret_ty` gives the wrapped function's true Lin return type when known. This
    /// disambiguates a raw pointer return (Str/Array/Object — must be boxed) from an
    /// already-boxed AnyVal/union return (passed through). Without it, only the LLVM return kind
    /// is available and every pointer is assumed already-boxed, which crashes the indirect
    /// caller when it unboxes a raw String*. Pass `None` for closures that already use the
    /// uniform boxed (AnyVal) return ABI.
    pub(crate) fn boxed_abi_wrapper_ret(
        &mut self,
        named_fn: FunctionValue<'ctx>,
        lin_ret_ty: Option<&Type>,
        lin_param_tys: Option<&[Type]>,
    ) -> FunctionValue<'ctx> {
        self.boxed_abi_wrapper_full(named_fn, lin_ret_ty, lin_param_tys, false)
    }

    /// Core boxed-ABI wrapper builder. `body_is_closure` ⇒ the wrapped function's param 0 is an
    /// implicit env pointer (a capturing closure body); the wrapper forwards its own env param
    /// straight through and unboxes only the real arguments. For a non-closure named function
    /// the wrapper passes a null env to nothing (there is no env param) and unboxes every arg.
    ///
    /// Either way the wrapper is `(ptr env, ptr boxedArg...) -> ptr`: the single uniform ABI
    /// every INDIRECT closure call uses. Args arrive as boxed `TaggedVal*` and are unboxed to
    /// the body's concrete param types; the concrete return is boxed back. (Previously the
    /// wrapper copied the body's CONCRETE param types, so a boxed `ptr` arg landing in an `i32`
    /// slot reinterpreted the pointer bits → garbage / misaligned deref — the wrapper-ABI bug.)
    pub(crate) fn boxed_abi_wrapper_full(
        &mut self,
        named_fn: FunctionValue<'ctx>,
        lin_ret_ty: Option<&Type>,
        lin_param_tys: Option<&[Type]>,
        body_is_closure: bool,
    ) -> FunctionValue<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let named_ret_ty = named_fn.get_type().get_return_type();
        // Real argument params of the body = total params minus the leading env param (if any).
        let total_body_params = named_fn.count_params() as usize;
        let n_args = if body_is_closure { total_body_params.saturating_sub(1) } else { total_body_params };
        // Wrapper signature: (ptr env, ptr boxedArg...) -> ptr.
        let mut wrapper_param_types: Vec<BasicMetadataTypeEnum> = vec![ptr_ty.into()];
        for _ in 0..n_args {
            wrapper_param_types.push(ptr_ty.into());
        }
        let wrapper_fn_ty = ptr_ty.fn_type(&wrapper_param_types, false);
        let wrapper_name = format!("__cls_wrapb_{}", named_fn.get_name().to_str().unwrap_or("fn"));
        if let Some(existing) = self.module.get_function(&wrapper_name) {
            return existing;
        }
        let wf = self.module.add_function(&wrapper_name, wrapper_fn_ty, None);
        // User-emitted Lin functions never unwind (value-based errors), and this wrapper
        // only forwards + boxes — mark it nounwind like other emitted functions.
        // alwaysinline: the wrapper is a thin unbox→call→box shim (≤ ~10 instructions); once
        // inlined, LLVM's instcombine can cancel the box/unbox pair and SROA can promote the
        // scratch TaggedVal alloca to registers — neither fires across an opaque call boundary.
        self.mark_user_fn_nounwind(wf);
        self.add_fn_attrs(wf, &["alwaysinline"]);
        let saved_block = self.builder.get_insert_block();
        let saved_dbg = self.enter_helper_fn_dbg();
        let entry = self.context.append_basic_block(wf, "entry");
        self.builder.position_at_end(entry);
        // Forwarded args to the concrete body. For a closure body, pass the env (wrapper param 0)
        // as the body's first arg; then unbox each real arg to the body's concrete param type.
        let mut fwd_args: Vec<BasicMetadataValueEnum> = Vec::with_capacity(total_body_params);
        if body_is_closure {
            fwd_args.push(wf.get_nth_param(0).unwrap().into());
        }
        let mut projected_sum_args: Vec<(BasicValueEnum<'ctx>, Type)> = Vec::new();
        // A sealed-record arg is likewise projected into a FRESH +1 packed struct the wrapper owns
        // (`unbox_value` → `sealed_project_from_hint`); the body only borrows it, so release after.
        let mut projected_sealed_args: Vec<(BasicValueEnum<'ctx>, indexmap::IndexMap<String, Type>)> = Vec::new();
        let mut projected_nr_args: Vec<(BasicValueEnum<'ctx>, indexmap::IndexMap<String, Type>)> = Vec::new();
        let mut forced_map_args: Vec<BasicValueEnum<'ctx>> = Vec::new();
        let symbol = named_fn.get_name().to_string_lossy().into_owned();
        for i in 0..n_args {
            self.converting_for_reader = self.reading_params.contains(&(symbol.clone(), i));
            let boxed_arg = wf.get_nth_param((i + 1) as u32).unwrap();
            // Concrete param type for the body's nth real argument. Prefer the true Lin type;
            // otherwise infer from the body's concrete LLVM param type (skipping the env slot).
            let llvm_param_index = if body_is_closure { i + 1 } else { i };
            let lin_ty: Type = match lin_param_tys.and_then(|tys| tys.get(i)) {
                Some(t) => t.clone(),
                None => {
                    let pt = named_fn.get_nth_param(llvm_param_index as u32).unwrap().get_type();
                    if pt.is_int_type() {
                        match pt.into_int_type().get_bit_width() {
                            1 => Type::Bool,
                            8 => Type::Int8,
                            16 => Type::Int16,
                            64 => Type::Int64,
                            _ => Type::Int32,
                        }
                    } else if pt.is_float_type() {
                        if pt.into_float_type() == self.context.f32_type() { Type::Float32 } else { Type::Float64 }
                    } else {
                        // A pointer param of unknown Lin type — assume already-boxed AnyVal.
                        Type::TypeVar(u32::MAX)
                    }
                }
            };
            if named_fn.get_nth_param(llvm_param_index as u32).unwrap().get_type() == self.fb_struct_type().into() {
                let view = self.fb_from_box_view(boxed_arg.into_pointer_value(), Self::flat_box_scalar_type(&lin_ty).as_ref());
                fwd_args.push(view.into());
                continue;
            }
            // Union/AnyVal params are already a boxed `ptr` — pass through (unbox_value returns the
            // pointer unchanged for these). Concrete types are unboxed to their scalar/raw
            // pointer representation matching the body's declared param type.
            // A `T | Null` (sealed record `T`) param is a RAW nullable struct pointer in the body
            // (PERFORMANCE.md § Nullable records), but the indirect caller hands it a boxed `TaggedVal*`: PROJECT it (fresh +1
            // struct, or null) and release it after the call — the body only borrows it (#191).
            if let Some(fields) = Self::nr_like_fields(&lin_ty) {
                let proj = self.project_nr_from_box(boxed_arg.into(), &fields);
                self.mark_wrapper_call_copy(proj, boxed_arg, &fields);
                projected_nr_args.push((proj, fields));
                fwd_args.push(proj.into());
                continue;
            }
            // A `Never`-typed param (e.g. the element param of a callback over an empty `[]`
            // literal, whose element type has no binding) is lowered as an `i8` placeholder
            // (types.rs), but `unbox_value` passes the boxed `ptr` through for `Never` — an invalid
            // `ptr`-for-`i8` call that only an optimising build happens to erase (#350). A `Never`
            // value can never exist, so this wrapper is unreachable in a correct program: make the
            // whole wrapper body an abort with a message rather than forwarding a made-up value.
            if matches!(lin_ty, Type::Never) {
                let msg = self.compile_string_lit("internal error: callback invoked with a value of type Never (its element type was never inferred)");
                let no_loc = self.context.ptr_type(inkwell::AddressSpace::default()).const_null();
                self.builder.call(self.rt.panic, &[msg.into(), no_loc.into()], "");
                self.builder.unreachable();
                if let Some(sb) = saved_block {
                    self.builder.position_at_end(sb);
                }
                self.converting_for_reader = false;
                self.leave_helper_fn_dbg(saved_dbg);
                return wf;
            }
            // An open-record param is a map in the body, but the box may hold a packed record (a
            // callback over a sealed array): normalise it to a fresh +1 map the wrapper releases.
            if matches!(lin_ty, Type::Object { sealed: false, .. }) && Self::sealed_scalar_fields(&lin_ty).is_none() {
                let m = self.builder.call(self.rt.map_force, &[boxed_arg.into()], "wmap")
                    .try_as_basic_value().unwrap_basic();
                forced_map_args.push(m);
                fwd_args.push(m.into());
                continue;
            }
            let unboxed = self.unbox_value(boxed_arg, &lin_ty);
            // A sum-typed arg is projected into a FRESH `*SumNode` the wrapper owns; the body only
            // borrows it, so the wrapper releases it after the call.
            // (PERFORMANCE.md § Nullable sums: likewise a `S | Null` arg — a fresh +1 node or null; the release is null-safe.)
            if unboxed.is_pointer_value() && (Self::is_sum_type(&lin_ty) || Self::nullable_sum_type(&lin_ty).is_some()) {
                self.mark_wrapper_sum_copy(unboxed, boxed_arg);
            }
            if unboxed.is_pointer_value() && Self::is_sum_type(&lin_ty) {
                projected_sum_args.push((unboxed, lin_ty.clone()));
            } else if unboxed.is_pointer_value() {
                if let Some(sum_ty) = Self::nullable_sum_type(&lin_ty) {
                    projected_sum_args.push((unboxed, sum_ty));
                }
            }
            if unboxed.is_pointer_value() {
                if let Some(f) = Self::sealed_scalar_fields(&lin_ty) {
                    self.mark_wrapper_call_copy(unboxed, boxed_arg, f);
                    projected_sealed_args.push((unboxed, f.clone()));
                }
            }
            fwd_args.push(unboxed.into());
        }
        self.converting_for_reader = false;
        let release_projected = |cg: &mut Self| {
            for (node, fields) in &projected_sealed_args {
                cg.emit_sealed_release(*node, fields);
            }
            for m in &forced_map_args {
                cg.builder.call(cg.rt.map_release, &[(*m).into()], "");
            }
            for (p, fields) in &projected_nr_args {
                cg.emit_raw_nullable_record_release(p.into_pointer_value(), fields);
            }
            for (node, sum_ty) in &projected_sum_args {
                cg.emit_sumnode_release_inline(node.into_pointer_value(), sum_ty);
            }
        };
        // The wrapper owns what it projected, so a fault in the body releases it here too.
        let owns = !(projected_sealed_args.is_empty() && forced_map_args.is_empty() && projected_nr_args.is_empty() && projected_sum_args.is_empty());
        let call = if owns {
            self.with_unwind_cleanup(wf, &release_projected, |cg| cg.builder.call(named_fn, &fwd_args, "wfwd"))
        } else {
            self.builder.call(named_fn, &fwd_args, "wfwd")
        };
        release_projected(self);
        // Box the concrete return to a TaggedVal*. Prefer the true Lin return type; fall back
        // to inferring from the LLVM return kind (scalars only — a bare pointer of unknown Lin
        // type is assumed already-boxed AnyVal).
        let boxed: BasicValueEnum<'ctx> = match named_ret_ty {
            Some(rt) => {
                let rv = call.try_as_basic_value().basic().unwrap();
                let lin_ty = match lin_ret_ty {
                    // Known Lin return type: box exactly per that type (Str/Array/Object are raw
                    // pointers that MUST be boxed; union/AnyVal values are already boxed).
                    Some(t) => t.clone(),
                    None if rt.is_int_type() => {
                        match rt.into_int_type().get_bit_width() { 1 => Type::Bool, 8 => Type::Int8, 16 => Type::Int16, 64 => Type::Int64, _ => Type::Int32 }
                    }
                    None if rt.is_float_type() => {
                        if rt.into_float_type() == self.context.f32_type() { Type::Float32 } else { Type::Float64 }
                    }
                    // Already a pointer of unknown Lin type — assume boxed AnyVal (TypeVar).
                    None => Type::TypeVar(u32::MAX),
                };
                self.box_direct_return(rv, &lin_ty)
            }
            None => ptr_ty.const_null().into(),
        };
        self.builder.r#return(Some(&boxed));
        if let Some(sb) = saved_block {
            self.builder.position_at_end(sb);
        }
        self.leave_helper_fn_dbg(saved_dbg);
        wf
    }

    /// Box the value a direct-ABI function returned into the uniform `TaggedVal*` closure return, dropping
    /// the callee's +1 wherever boxing copies instead of adopting (a raw nullable record, a `*SumNode`,
    /// `S | Null`, a sealed record). Union/AnyVal/Named values already arrive boxed and pass through.
    fn box_direct_return(&mut self, rv: BasicValueEnum<'ctx>, lin_ty: &Type) -> BasicValueEnum<'ctx> {
        if rv.is_struct_value() && rv.get_type() == self.fb_struct_type().into() {
            return self.fb_to_box(rv.into_struct_value()).into();
        }
        if rv.is_struct_value() {
            // A scalar-nullable union (`Int32 | Null`) comes back as the flat `{ i1 is_null, i64 }`
            // struct: unpack it into a null box or the boxed scalar so the wrapper can return a `ptr`.
            let flat = rv.into_struct_value();
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let scalar_ty = Self::flat_union_scalar_type(lin_ty).unwrap_or(Type::Int64);
            let is_null = self.builder.extract_value(flat, 0, "wu_isnull").into_int_value();
            let null_bb = self.context.append_basic_block(llvm_fn, "wu_null");
            let val_bb = self.context.append_basic_block(llvm_fn, "wu_val");
            let mrg_bb = self.context.append_basic_block(llvm_fn, "wu_mrg");
            self.builder.conditional_branch(is_null, null_bb, val_bb);
            self.builder.position_at_end(null_bb);
            let null_box = self.builder.call(self.rt.box_null, &[], "wu_boxnull").try_as_basic_value().unwrap_basic();
            let null_pred = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(mrg_bb);
            self.builder.position_at_end(val_bb);
            let scalar_val = self.flat_union_extract_scalar(flat, &scalar_ty);
            let scalar_box = self.box_value(scalar_val, &scalar_ty);
            let val_pred = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(mrg_bb);
            self.builder.position_at_end(mrg_bb);
            let phi = self.builder.phi(self.context.ptr_type(AddressSpace::default()), "wu_box");
            phi.add_incoming(&[(&null_box, null_pred), (&scalar_box, val_pred)]);
            return phi.as_basic_value();
        }
        if let (Some(fields), true) = (Self::nr_like_fields(lin_ty), rv.is_pointer_value()) {
            // A `T | Null` return is a RAW owned struct pointer (or null): box it
            // (TAG_RECORD retains the struct / TAG_NULL) and drop the body's +1 (#192).
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let b = self.box_nullable_record(rv.into_pointer_value(), llvm_fn);
            self.emit_raw_nullable_record_release(rv.into_pointer_value(), &fields);
            b
        } else if Self::is_sum_type(&lin_ty) && rv.is_pointer_value() {
            // A sum-typed return is an owned `*SumNode`, NOT a `TaggedVal*`: materialize it
            // to a boxed map for the boxed-ABI caller and drop the body's +1 on the node.
            // (Passing the raw node through as "already boxed" only worked while the body
            // happened to return a box, #302.)
            let b = self.box_sumnode_retained(rv);
            self.emit_sumnode_release_inline(rv.into_pointer_value(), &lin_ty);
            b
        } else if let (Some(sum_ty), true) = (Self::nullable_sum_type(&lin_ty), rv.is_pointer_value()) {
            // PERFORMANCE.md § Nullable sums: an `S | Null` return is an owned raw nullable `*SumNode`: box it (a
            // fresh materialised map, or a null box) and drop the body's +1 on the node. The
            // generic `box_value` path below only borrows it, which leaked the node per call
            // (#407). `lin_sumnode_release` is null-safe.
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let b = self.box_nullable_sumnode(rv.into_pointer_value(), &sum_ty, llvm_fn);
            self.emit_sumnode_release_inline(rv.into_pointer_value(), &sum_ty);
            b
        } else if Self::is_union_type(&lin_ty) {
            rv
        } else if let (Some(f), true) = (Self::sealed_scalar_fields(&lin_ty), rv.is_pointer_value()) {
            // A SEALED-record return is an owned +1 packed struct. Box it by pointer (`TAG_RECORD`
            // retains the struct) and drop the body's +1, so the box holds the one reference; the
            // caller reads it back through the same-descriptor alias and releases the box.
            let f = f.clone();
            let boxed_rv = self.builder.call(self.rt.box_record, &[rv.into()], "box_ret_rec").try_as_basic_value().unwrap_basic();
            self.emit_sealed_release(rv, &f);
            boxed_rv
        } else {
            self.box_value(rv, &lin_ty)
        }
    }

    /// Capture-less function value as an immortal constant closure: one read-only global per
    /// (wrapper, descriptor), so building the value allocates nothing and retain/release are
    /// no-ops (rc >= IMMORTAL_RC). `typed` is the signature id and typed entry of
    /// `typed_closure_entry`, or `None` for sig 0.
    pub(crate) fn wrap_named_fn_as_static_closure(
        &mut self,
        named_fn: FunctionValue<'ctx>,
        descriptor: Option<PointerValue<'ctx>>,
        lin_ret_ty: Option<&Type>,
        lin_param_tys: Option<&[Type]>,
        typed: Option<(u32, PointerValue<'ctx>)>,
        thread_bound: bool,
    ) -> BasicValueEnum<'ctx> {
        let wrapper_fn = self.boxed_abi_wrapper_ret(named_fn, lin_ret_ty, lin_param_tys);
        let descriptor = descriptor.unwrap_or_else(|| self.plain_descriptor(wrapper_fn.count_params() as usize - 1));
        let desc_name = descriptor.get_name().to_string_lossy().into_owned();
        let bound = if thread_bound { "_tb" } else { "" };
        let key = format!("__scls_{}_{}_{}{bound}", wrapper_fn.get_name().to_string_lossy(), desc_name, typed.map_or(0, |t| t.0));
        if let Some(g) = self.module.get_global(&key) {
            return g.as_pointer_value().into();
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let (sig, typed_fn) = typed.unwrap_or((0, ptr_ty.const_null()));
        let fields: [inkwell::values::BasicValueEnum<'ctx>; 8] = [
            i32_ty.const_int(Self::SEALED_IMMORTAL_RC as u64, false).into(),
            i32_ty.const_int(sig as u64, false).into(),
            wrapper_fn.as_global_value().as_pointer_value().into(),
            ptr_ty.const_null().into(),
            i64_ty.const_zero().into(),
            descriptor.into(),
            if thread_bound { self.emit_capture_descriptor(&[], true) } else { ptr_ty.const_null() }.into(),
            typed_fn.into(),
        ];
        let tys: Vec<BasicTypeEnum<'ctx>> = fields.iter().map(|f| f.get_type()).collect();
        let st = self.context.struct_type(&tys, false);
        let g = self.module.add_global(st, None, &key);
        g.set_initializer(&self.context.const_struct(&fields, false));
        g.set_constant(true);
        g.set_linkage(inkwell::module::Linkage::Internal);
        g.as_pointer_value().into()
    }

    /// Value-input port of `build_partial_application` for the LinIR path: the partial
    /// arguments arrive as already-compiled LLVM values rather than TypedExprs. Builds a
    /// closure {wrapper_fn, env} capturing the partials; the wrapper loads them and calls
    /// `llvm_fn` with partials ++ remaining params.
    /// A partial application's closure OWNS the arguments it was given: they must outlive the call that built it
    /// (the caller releases its own references after the call, and the callee only borrows). Takes the closure's
    /// reference to `v` (a retain, or a fresh box for a union) and returns the value to store with the capture-release
    /// kind (`CaptureRelease::code`) `lin_closure_release` uses to drop it. A scalar needs neither.
    pub(crate) fn own_partial_arg(&mut self, v: BasicValueEnum<'ctx>, ty: &Type, repr: &lin_ir::repr::Repr) -> (BasicValueEnum<'ctx>, u8) {
        use lin_ir::repr::{Layout, Repr};
        if !v.is_pointer_value() {
            return (v, 0);
        }
        let ptr = v.into_pointer_value();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        if let Repr::Packed(layout) = repr {
            let kind = match layout {
                Layout::SumNode { .. } | Layout::NullableSumNode { .. } => 8,
                Layout::PackedStruct { .. } | Layout::NullableRecord { .. } => 7,
                _ => 2,
            };
            self.emit_rc_retain_inline(ptr);
            return (v, kind);
        }
        if Self::is_union_type(ty) {
            let clone_fn = self.get_or_declare_fn("lin_tagged_clone", ptr_ty.fn_type(&[ptr_ty.into()], false));
            let c = self.builder.call(clone_fn, &[ptr.into()], "papp_own").try_as_basic_value().unwrap_basic();
            return (c, 5);
        }
        let kind = match ty {
            Type::Str | Type::StrLit(_) => 1,
            Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) => 2,
            Type::Map { .. } | Type::Object { .. } => 3,
            Type::Function { .. } => 4,
            _ => 0,
        };
        if kind != 0 {
            self.emit_rc_retain_inline(ptr);
        }
        (v, kind)
    }

    /// Widen a captured value to an 8-byte env slot (`lin_closure_release` addresses capture `i` at env offset
    /// `8 + 8 * i`): a pointer or an `i64`.
    fn to_env_slot(&mut self, v: BasicValueEnum<'ctx>) -> BasicValueEnum<'ctx> {
        let i64_ty = self.context.i64_type();
        match v {
            BasicValueEnum::PointerValue(_) => v,
            BasicValueEnum::IntValue(iv) => self.builder.int_z_extend_or_bit_cast(iv, i64_ty, "papp_slot").into(),
            BasicValueEnum::FloatValue(fv) => {
                let bits = if fv.get_type() == self.context.f32_type() {
                    let b = self.builder.bit_cast(fv, self.context.i32_type(), "papp_f32").into_int_value();
                    self.builder.int_z_extend_or_bit_cast(b, i64_ty, "papp_slot")
                } else {
                    self.builder.bit_cast(fv, i64_ty, "papp_f64").into_int_value()
                };
                bits.into()
            }
            _ => self.context.ptr_type(AddressSpace::default()).const_null().into(),
        }
    }

    /// Inverse of [`to_env_slot`]: `slot` (a pointer or an `i64`) back to the captured value's type `ty`.
    fn from_env_slot(&mut self, slot: BasicValueEnum<'ctx>, ty: BasicTypeEnum<'ctx>) -> BasicValueEnum<'ctx> {
        match (slot, ty) {
            (BasicValueEnum::IntValue(iv), BasicTypeEnum::IntType(t)) => self.builder.int_truncate_or_bit_cast(iv, t, "papp_unslot").into(),
            (BasicValueEnum::IntValue(iv), BasicTypeEnum::FloatType(t)) => {
                if t == self.context.f32_type() {
                    let b = self.builder.int_truncate_or_bit_cast(iv, self.context.i32_type(), "papp_unslot");
                    self.builder.bit_cast(b, t, "papp_unf32")
                } else {
                    self.builder.bit_cast(iv, t, "papp_unf64")
                }
            }
            _ => slot,
        }
    }

    pub(crate) fn build_partial_application_values(
        &mut self,
        llvm_fn: FunctionValue<'ctx>,
        compiled_partials: &[BasicValueEnum<'ctx>],
        kinds: &[u8],
        remaining_params: &[Type],
        final_ret: &Type,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();

        // Env `{ u64 size, slot0, slot1, ... }`, every slot 8 bytes: the closure owns its captures and
        // `lin_closure_release` walks them at offset `8 + 8 * i` (the layout of every other closure env).
        let partial_types: Vec<BasicTypeEnum> = compiled_partials.iter().map(|v| v.get_type()).collect();
        let slots: Vec<BasicValueEnum> = compiled_partials.iter().map(|v| self.to_env_slot(*v)).collect();
        let mut env_field_types: Vec<BasicTypeEnum> = vec![i64_ty.into()];
        env_field_types.extend(slots.iter().map(|v| v.get_type()));
        let env_struct_ty = self.context.struct_type(&env_field_types, false);
        let env_size_i64 = i64_ty.const_int(8 + 8 * slots.len() as u64, false);
        let env_ptr = self.builder.call(self.rt.alloc, &[env_size_i64.into()], "papp_env").try_as_basic_value().unwrap_basic().into_pointer_value();
        let hdr = self.builder.struct_gep(env_struct_ty, env_ptr, 0, "papp_hdr");
        self.builder.store(hdr, env_size_i64);
        for (i, val) in slots.iter().enumerate() {
            let field = self.builder.struct_gep(env_struct_ty, env_ptr, (i + 1) as u32, "papp_f");
            self.builder.store(field, *val);
        }

        let wrapper_name = format!("__papp_ir_{}", self.closure_count);
        self.closure_count += 1;
        // Uniform closure ABI: each remaining argument arrives as a boxed TaggedVal* (ptr) and
        // the wrapper returns a boxed TaggedVal* (ptr), so a partial application is callable
        // through an opaque `Function` value like any other closure. The wrapper unboxes each
        // remaining arg to its concrete type before forwarding to `llvm_fn`.
        let mut wrapper_param_tys: Vec<BasicMetadataTypeEnum> = vec![ptr_ty.into()];
        for _ in remaining_params {
            wrapper_param_tys.push(ptr_ty.into());
        }
        let wrapper_fn_ty = ptr_ty.fn_type(&wrapper_param_tys, false);
        let wrapper_fn = self.module.add_function(&wrapper_name, wrapper_fn_ty, None);
        self.mark_user_fn_nounwind(wrapper_fn);
        // alwaysinline: thin env-load + unbox-args → direct call → box result shim.
        self.add_fn_attrs(wrapper_fn, &["alwaysinline"]);

        let cls_struct_ty = self.closure_struct_type();
        // CLOSURE_SIZE bytes: header (32) + env_size@24 + default-arg descriptor@32 + capture descriptor@40.
        // All closures are one fixed size.
        let cls_ptr = self.alloc_closure();
        let rc_field = self.builder.struct_gep(cls_struct_ty, cls_ptr, 0, "papp_cls_rc");
        self.builder.store(rc_field, self.context.i32_type().const_int(1, false));
        let fn_field = self.builder.struct_gep(cls_struct_ty, cls_ptr, 2, "papp_cls_fn");
        self.builder.store(fn_field, wrapper_fn.as_global_value().as_pointer_value());
        let env_field = self.builder.struct_gep(cls_struct_ty, cls_ptr, 3, "papp_cls_env");
        self.builder.store(env_field, env_ptr);
        // env_size at offset 24 so lin_closure_release frees the env with the right layout
        // (lin_alloc does NOT zero, so this MUST be written explicitly).
        let env_sz_gep = unsafe { self.builder.gep(
            self.context.i8_type(), cls_ptr, &[self.context.i64_type().const_int(24, false)], "papp_env_sz_f"
        ) };
        self.builder.store(env_sz_gep, env_size_i64);
        // A function with parameters left to default is applied through its value instead (`lower_call`).
        let descriptor = self.plain_descriptor(remaining_params.len());
        let desc_gep = unsafe { self.builder.gep(
            self.context.i8_type(), cls_ptr, &[self.context.i64_type().const_int(32, false)], "papp_desc_f"
        ) };
        self.builder.store(desc_gep, descriptor);
        let capdesc = if kinds.is_empty() { ptr_ty.const_null() } else { self.emit_capture_descriptor(kinds, false) };
        self.store_capture_descriptor(cls_ptr, capdesc);

        let current_block = self.builder.get_insert_block().unwrap();
        let saved_dbg = self.enter_helper_fn_dbg();
        {
            let entry = self.context.append_basic_block(wrapper_fn, "entry");
            self.builder.position_at_end(entry);
            let env_arg = wrapper_fn.get_nth_param(0).unwrap().into_pointer_value();
            let mut call_args: Vec<BasicMetadataValueEnum> = Vec::new();
            for (i, field_ty) in partial_types.iter().enumerate() {
                let fp = self.builder.struct_gep(env_struct_ty, env_arg, (i + 1) as u32, "papp_load_f");
                let slot_ty = env_field_types[i + 1];
                let slot = self.builder.load(slot_ty, fp, "papp_slot_v");
                let v = self.from_env_slot(slot, *field_ty);
                call_args.push(v.into());
            }
            for (i, rp) in remaining_params.iter().enumerate() {
                // Each remaining arg arrives boxed (ptr); unbox to its concrete type before
                // forwarding to the direct-ABI `llvm_fn` (union/AnyVal params pass through).
                let p = wrapper_fn.get_nth_param(1 + i as u32).unwrap();
                let unboxed = self.unbox_value(p, rp);
                if let Some(fields) = Self::sealed_scalar_fields(rp) {
                    self.mark_wrapper_call_copy(unboxed, p, fields);
                }
                call_args.push(unboxed.into());
            }
            // A sum / PERFORMANCE.md § Nullable sums `S | Null` param is PROJECTED from its box into a fresh +1 node the
            // body only borrows: release it after the call (null-safe).
            let projected: Vec<(BasicValueEnum<'ctx>, Type)> = remaining_params
                .iter()
                .enumerate()
                .filter_map(|(i, rp)| {
                    let sum_ty = if Self::is_sum_type(rp) { Some(rp.clone()) } else { Self::nullable_sum_type(rp) }?;
                    let v = call_args.get(partial_types.len() + i)?;
                    let bv: BasicValueEnum<'ctx> = (*v).try_into().ok()?;
                    bv.is_pointer_value().then_some((bv, sum_ty))
                })
                .collect();
            // A sealed-record remaining param is likewise projected (`unbox_value` ->
            // `sealed_project_from_hint`) into a FRESH +1 packed struct the body only borrows (#214).
            let projected_sealed: Vec<(BasicValueEnum<'ctx>, indexmap::IndexMap<String, Type>)> = remaining_params
                .iter()
                .enumerate()
                .filter_map(|(i, rp)| {
                    let f = Self::sealed_scalar_fields(rp)?;
                    let v = call_args.get(partial_types.len() + i)?;
                    let bv: BasicValueEnum<'ctx> = (*v).try_into().ok()?;
                    bv.is_pointer_value().then(|| (bv, f.clone()))
                })
                .collect();
            let release_projected = |cg: &mut Self| {
                for (node, fields) in &projected_sealed {
                    cg.emit_sealed_release(*node, fields);
                }
                for (node, sum_ty) in &projected {
                    cg.emit_sumnode_release_inline(node.into_pointer_value(), sum_ty);
                }
            };
            // The wrapper owns what it projected, so a fault in the body releases it here too.
            let call = if projected.is_empty() && projected_sealed.is_empty() {
                self.builder.call(llvm_fn, &call_args, "papp_call")
            } else {
                self.with_unwind_cleanup(wrapper_fn, &release_projected, |cg| cg.builder.call(llvm_fn, &call_args, "papp_call"))
            };
            release_projected(self);
            // Box the concrete result to a TaggedVal* (uniform closure return ABI).
            match call.try_as_basic_value().basic() {
                Some(v) => {
                    let boxed = self.box_direct_return(v, final_ret);
                    self.builder.r#return(Some(&boxed));
                }
                None => { self.builder.r#return(Some(&ptr_ty.const_null())); }
            }
        }
        self.builder.position_at_end(current_block);
        self.leave_helper_fn_dbg(saved_dbg);
        cls_ptr.into()
    }

    /// A default-argument descriptor `{ i32 total, i32 required, [ptr; total - required + 1] }`: entry `i` is the
    /// boxed-ABI function taking `required + i` arguments.
    pub(crate) fn default_descriptor(&mut self, name: &str, total: usize, required: usize, entries: &[PointerValue<'ctx>]) -> PointerValue<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let init = self.context.const_struct(
            &[
                i32_ty.const_int(total as u64, false).into(),
                i32_ty.const_int(required as u64, false).into(),
                ptr_ty.const_array(entries).into(),
            ],
            false,
        );
        let g = self.module.add_global(init.get_type(), None, name);
        g.set_linkage(inkwell::module::Linkage::Internal);
        g.set_constant(true);
        g.set_initializer(&init);
        g.as_pointer_value()
    }

    /// The descriptor of an imported function held as a value: its defining module exports `{sym}$default{k}` for
    /// each arity that omits a default.
    pub(crate) fn named_default_descriptor(&mut self, sym: &str, ty: &Type) -> Option<PointerValue<'ctx>> {
        let Type::Function { params, ret, required, .. } = ty else { return None };
        let (total, required) = (params.len(), *required);
        if required >= total {
            return None;
        }
        let name = format!("{sym}$defaults");
        if let Some(g) = self.module.get_global(&name) {
            return Some(g.as_pointer_value());
        }
        let entries: Vec<PointerValue<'ctx>> = (required..=total)
            .map(|arity| {
                let symbol = if arity == total { sym.to_string() } else { format!("{sym}$default{arity}") };
                let entry = self.module.get_function(&symbol).unwrap_or_else(|| {
                    let llvm_params: Vec<BasicMetadataTypeEnum> = params[..arity].iter().map(|t| self.llvm_param_type(t)).collect();
                    let fn_ty = if matches!(ret.as_ref(), Type::Null | Type::Never) {
                        self.context.void_type().fn_type(&llvm_params, false)
                    } else {
                        self.llvm_type(ret).fn_type(&llvm_params, false)
                    };
                    self.forward_syms.insert(symbol.clone());
                    self.module.add_function(&symbol, fn_ty, None)
                });
                self.boxed_abi_wrapper_ret(entry, Some(ret), Some(&params[..arity])).as_global_value().as_pointer_value()
            })
            .collect();
        Some(self.default_descriptor(&name, total, required, &entries))
    }

    /// The descriptor of a function of `arity` parameters none of which may be omitted, shared by all of them.
    pub(crate) fn plain_descriptor(&mut self, arity: usize) -> PointerValue<'ctx> {
        let name = format!("__lin_desc_plain_{arity}");
        match self.module.get_global(&name) {
            Some(g) => g.as_pointer_value(),
            None => self.default_descriptor(&name, arity, arity, &[]),
        }
    }

    /// The boxed-ABI function to call on the closure `cls` with `supplied` arguments, fewer than the type it is held
    /// at may take. How many the VALUE requires is read from its descriptor (offset 32): it faults when that is more
    /// than `supplied`, and takes the default-filling entry when it has one for `supplied`, else `fn_ptr`.
    pub(crate) fn default_fill_entry(&mut self, cls: PointerValue<'ctx>, supplied: usize, fn_ptr: PointerValue<'ctx>) -> PointerValue<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let function = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let described = self.context.append_basic_block(function, "dflt_desc");
        let missing = self.context.append_basic_block(function, "dflt_missing");
        let enough = self.context.append_basic_block(function, "dflt_enough");
        let fill = self.context.append_basic_block(function, "dflt_fill");
        let done = self.context.append_basic_block(function, "dflt_done");

        let slot = unsafe { self.builder.gep(i8_ty, cls, &[i64_ty.const_int(32, false)], "dflt_desc_p") };
        let desc = self.builder.load(ptr_ty, slot, "dflt_descriptor").into_pointer_value();
        let none = self.builder.int_compare(inkwell::IntPredicate::EQ, desc, ptr_ty.const_null(), "dflt_none");
        let start = self.builder.get_insert_block().unwrap();
        self.builder.conditional_branch(none, done, described);

        self.builder.position_at_end(described);
        let total = self.builder.load(i32_ty, desc, "dflt_total").into_int_value();
        let required_p = unsafe { self.builder.gep(i8_ty, desc, &[i64_ty.const_int(4, false)], "dflt_required_p") };
        let required = self.builder.load(i32_ty, required_p, "dflt_required").into_int_value();
        let given = i32_ty.const_int(supplied as u64, false);
        let short = self.builder.int_compare(inkwell::IntPredicate::ULT, given, required, "dflt_too_few");
        self.builder.conditional_branch(short, missing, enough);

        self.builder.position_at_end(missing);
        let message = self.compile_string_lit(&format!(
            "the call does not pass argument {}, and the function has no default for it",
            supplied + 1
        ));
        let loc = self.fault_loc_arg();
        self.builder.call(self.rt.panic, &[message.into(), loc.into()], "");
        self.builder.unreachable();

        self.builder.position_at_end(enough);
        let index = self.builder.int_sub(given, required, "dflt_index");
        let omitted = self.builder.int_sub(total, required, "dflt_omitted");
        let short = self.builder.int_compare(inkwell::IntPredicate::ULT, index, omitted, "dflt_short");
        self.builder.conditional_branch(short, fill, done);

        self.builder.position_at_end(fill);
        let index = self.builder.int_z_extend(index, i64_ty, "dflt_index64");
        let entries = unsafe { self.builder.gep(i8_ty, desc, &[i64_ty.const_int(8, false)], "dflt_entries") };
        let entry_p = unsafe { self.builder.gep(ptr_ty, entries, &[index], "dflt_entry_p") };
        let entry = self.builder.load(ptr_ty, entry_p, "dflt_entry").into_pointer_value();
        self.builder.unconditional_branch(done);

        self.builder.position_at_end(done);
        let phi = self.builder.phi(ptr_ty, "dflt_fn");
        phi.add_incoming(&[(&fn_ptr, start), (&fn_ptr, enough), (&entry, fill)]);
        phi.as_basic_value().into_pointer_value()
    }

    /// Mark the record a function value's wrapper converted out of its boxed argument, where the
    /// program gives such a function value wider records (`Intrinsic::MarkCallCopy`).
    fn mark_wrapper_call_copy(&mut self, copy: BasicValueEnum<'ctx>, boxed: BasicValueEnum<'ctx>, fields: &indexmap::IndexMap<String, Type>) {
        if self.converting_for_reader || !self.copied_records.marks_call_copies(fields.keys()) || !copy.is_pointer_value() || !boxed.is_pointer_value() {
            return;
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let mark = self.get_or_declare_fn(
            "lin_record_mark_boxed_call_copy",
            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false),
        );
        self.builder.call(mark, &[copy.into(), boxed.into()], "");
    }

    /// [`Self::mark_wrapper_call_copy`] for an argument converted to a sum's node.
    fn mark_wrapper_sum_copy(&mut self, node: BasicValueEnum<'ctx>, boxed: BasicValueEnum<'ctx>) {
        if self.converting_for_reader || !self.copied_records.marks_sum_call_copies() || !boxed.is_pointer_value() {
            return;
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let mark = self.get_or_declare_fn(
            "lin_sumnode_mark_boxed_call_copy",
            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false),
        );
        self.builder.call(mark, &[node.into(), boxed.into()], "");
    }

    /// Value-input port of `build_closure_call`'s partial-application branch (LinIR path).
    /// Under-applying a closure *value* (`step1(2)` where `step1: (Int,Int)=>Int`) yields a
    /// new closure capturing the inner closure + the supplied args, taking the remaining
    /// params. The wrapper uses the uniform boxed ABI (returns a TaggedVal*), and completes
    /// the call by invoking the inner closure (also boxed ABI) with stored ++ remaining args.
    pub(crate) fn build_closure_partial_application_values(
        &mut self,
        closure_ptr: PointerValue<'ctx>,
        partial_args: &[BasicValueEnum<'ctx>],
        arg_kinds: &[u8],
        remaining_params: &[Type],
        required: usize,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let arg_types: Vec<BasicTypeEnum> = partial_args.iter().map(|v| v.get_type()).collect();

        // Env struct `{ u64 size, ptr (inner closure), arg0, arg1, ... }`, every slot 8 bytes. The env OWNS the inner
        // closure (retained here) and every supplied argument (each already owned, see the caller), so `lin_closure_release` drops them through the capture descriptor.
        let mut env_field_types: Vec<BasicTypeEnum> = vec![i64_ty.into(), ptr_ty.into()];
        env_field_types.extend_from_slice(&arg_types);
        let env_struct_ty = self.context.struct_type(&env_field_types, false);
        let env_size_i64 = i64_ty.const_int(8 + 8 * (1 + partial_args.len()) as u64, false);
        let env_ptr2 = self.builder.call(self.rt.alloc, &[env_size_i64.into()], "papp_env")
            .try_as_basic_value().unwrap_basic().into_pointer_value();
        let hdr = self.builder.struct_gep(env_struct_ty, env_ptr2, 0, "papp_hdr");
        self.builder.store(hdr, env_size_i64);
        self.emit_rc_retain_inline(closure_ptr);
        let cls_field = self.builder.struct_gep(env_struct_ty, env_ptr2, 1, "papp_cls_f");
        self.builder.store(cls_field, closure_ptr);
        for (i, val) in partial_args.iter().enumerate() {
            let f = self.builder.struct_gep(env_struct_ty, env_ptr2, (i + 2) as u32, "papp_f");
            self.builder.store(f, *val);
        }

        let total = remaining_params.len();
        let stored = partial_args.len();
        let wrapper_fn = self.partial_closure_wrapper(env_struct_ty, &arg_types, total, false);
        // The parameters left that may be omitted: one entry per shorter arity, filling through the inner closure.
        let required = required.saturating_sub(stored);
        let descriptor = if required < total {
            let mut entries: Vec<PointerValue<'ctx>> = (required..total)
                .map(|given| self.partial_closure_wrapper(env_struct_ty, &arg_types, given, true).as_global_value().as_pointer_value())
                .collect();
            entries.push(wrapper_fn.as_global_value().as_pointer_value());
            let name = format!("{}__papp_desc_{}", self.ir_anon_prefix, self.closure_count);
            self.closure_count += 1;
            self.default_descriptor(&name, total, required, &entries)
        } else {
            self.plain_descriptor(total)
        };

        // Build the outer closure struct { rc, sig, fn_ptr, env_ptr, ... } (CLOSURE_SIZE bytes; the
        // offset-40 capture descriptor releases the inner closure and the supplied arguments).
        let cls_struct_ty = self.closure_struct_type();
        let cls_ptr = self.alloc_closure();
        let rc_field = self.builder.struct_gep(cls_struct_ty, cls_ptr, 0, "papp_cls_rc");
        self.builder.store(rc_field, self.context.i32_type().const_int(1, false));
        let fn_field = self.builder.struct_gep(cls_struct_ty, cls_ptr, 2, "papp_cls_fn");
        self.builder.store(fn_field, wrapper_fn.as_global_value().as_pointer_value());
        let env_field = self.builder.struct_gep(cls_struct_ty, cls_ptr, 3, "papp_cls_env");
        self.builder.store(env_field, env_ptr2);
        // env_size at offset 24 (lin_alloc does NOT zero — must write explicitly so
        // lin_closure_release frees the env with the correct layout).
        let env_sz_gep = unsafe { self.builder.gep(
            self.context.i8_type(), cls_ptr, &[self.context.i64_type().const_int(24, false)], "papp_env_sz_f"
        ) };
        self.builder.store(env_sz_gep, env_size_i64);
        let desc_gep = unsafe { self.builder.gep(
            self.context.i8_type(), cls_ptr, &[self.context.i64_type().const_int(32, false)], "papp_desc_f"
        ) };
        self.builder.store(desc_gep, descriptor);
        let mut kinds: Vec<u8> = vec![4]; // the inner closure
        kinds.extend_from_slice(arg_kinds); // per argument: an owned boxed `TaggedVal*`, or an owned raw packed pointer
        let capdesc = self.emit_capture_descriptor(&kinds, false);
        self.store_capture_descriptor(cls_ptr, capdesc);
        cls_ptr.into()
    }

    /// A new function value that calls `inner`, handing it and taking from it the copies `copy` names.
    pub(crate) fn compile_function_copy(&mut self, inner: PointerValue<'ctx>, copy: &lin_ir::map_copy::FunctionCopy) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let given = copy.params.len();
        let env_struct_ty = self.context.struct_type(&[i64_ty.into(), ptr_ty.into()], false);
        let env_size = i64_ty.const_int(16, false);
        let env = self.builder.call(self.rt.alloc, &[env_size.into()], "fnc_env").try_as_basic_value().unwrap_basic().into_pointer_value();
        let header = self.builder.struct_gep(env_struct_ty, env, 0, "fnc_hdr");
        self.builder.store(header, env_size);
        self.emit_rc_retain_inline(inner);
        let held = self.builder.struct_gep(env_struct_ty, env, 1, "fnc_inner_p");
        self.builder.store(held, inner);

        use lin_ir::map_copy::ValueCopy;
        let nodes: Vec<Option<PointerValue<'ctx>>> = copy
            .params
            .iter()
            .map(|c| match c {
                Some(ValueCopy::Records(g)) => Some(self.map_copy_nodes(g)),
                _ => None,
            })
            .collect();
        let ret_node = match &copy.ret {
            Some(ValueCopy::Records(g)) => Some(self.map_copy_nodes(g)),
            _ => None,
        };
        let name = format!("{}__fn_copy_{}", self.ir_anon_prefix, self.closure_count);
        self.closure_count += 1;
        let wrapper = self.module.add_function(&name, ptr_ty.fn_type(&vec![ptr_ty.into(); given + 1], false), None);
        wrapper.set_linkage(inkwell::module::Linkage::Internal);
        let saved_block = self.builder.get_insert_block().unwrap();
        let saved_dbg = self.enter_helper_fn_dbg();
        let entry = self.context.append_basic_block(wrapper, "entry");
        self.builder.position_at_end(entry);
        let held = self.builder.struct_gep(env_struct_ty, wrapper.get_nth_param(0).unwrap().into_pointer_value(), 1, "fnc_inner_p");
        let inner_cls = self.builder.load(ptr_ty, held, "fnc_inner").into_pointer_value();
        let cls_ty = self.closure_struct_type();
        let fn_p = self.builder.struct_gep(cls_ty, inner_cls, 2, "fnc_fn_p");
        let fn_ptr = self.builder.load(ptr_ty, fn_p, "fnc_fn").into_pointer_value();
        let fn_ptr = self.default_fill_entry(inner_cls, given, fn_ptr);
        let env_p = self.builder.struct_gep(cls_ty, inner_cls, 3, "fnc_env_p");
        let inner_env = self.builder.load(ptr_ty, env_p, "fnc_inner_env");

        let copy_fn = self.get_or_declare_fn("lin_record_copy_boxed", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let release = self.get_or_declare_fn("lin_tagged_release", self.context.void_type().fn_type(&[ptr_ty.into()], false));
        let mut args: Vec<BasicMetadataValueEnum<'ctx>> = vec![inner_env.into()];
        let mut made = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            let arg = wrapper.get_nth_param(i as u32 + 1).unwrap();
            match node {
                Some(node) => {
                    let copied = self.builder.call(copy_fn, &[arg.into(), (*node).into()], "fnc_arg").try_as_basic_value().unwrap_basic();
                    made.push(copied);
                    args.push(copied.into());
                }
                None => match &copy.params[i] {
                    Some(ValueCopy::Sum(to)) => {
                        let copied = self.sum_box_copy(arg.into(), to);
                        made.push(copied);
                        args.push(copied.into());
                    }
                    _ => args.push(arg.into()),
                },
            }
        }
        let call_ty = ptr_ty.fn_type(&vec![ptr_ty.into(); given + 1], false);
        let mut result = self.builder.indirect_call(call_ty, fn_ptr, &args, "fnc_call").try_as_basic_value().unwrap_basic();
        if let Some(node) = ret_node {
            let copied = self.builder.call(copy_fn, &[result.into(), node.into()], "fnc_ret").try_as_basic_value().unwrap_basic();
            self.builder.call(release, &[result.into()], "");
            result = copied;
        }
        if let Some(ValueCopy::Sum(to)) = &copy.ret {
            let copied = self.sum_box_copy(result, to);
            self.builder.call(release, &[result.into()], "");
            result = copied;
        }
        for value in made {
            self.builder.call(release, &[value.into()], "");
        }
        self.builder.r#return(Some(&result));
        self.builder.position_at_end(saved_block);
        self.leave_helper_fn_dbg(saved_dbg);

        let cls_ty = self.closure_struct_type();
        let cls = self.alloc_closure();
        let rc = self.builder.struct_gep(cls_ty, cls, 0, "fnc_rc");
        self.builder.store(rc, self.context.i32_type().const_int(1, false));
        let field = self.builder.struct_gep(cls_ty, cls, 2, "fnc_cls_fn");
        self.builder.store(field, wrapper.as_global_value().as_pointer_value());
        let field = self.builder.struct_gep(cls_ty, cls, 3, "fnc_cls_env");
        self.builder.store(field, env);
        let byte = self.context.i8_type();
        let field = unsafe { self.builder.gep(byte, cls, &[i64_ty.const_int(24, false)], "fnc_env_size") };
        self.builder.store(field, env_size);
        let field = unsafe { self.builder.gep(byte, cls, &[i64_ty.const_int(32, false)], "fnc_desc") };
        let descriptor = self.plain_descriptor(given);
        self.builder.store(field, descriptor);
        let captures = self.emit_capture_descriptor(&[4], false);
        self.store_capture_descriptor(cls, captures);
        cls.into()
    }

    /// `(env, a1..a_given) -> ptr` completing a partial application: the inner closure called with the stored
    /// arguments then the `given` ones, filling its defaults when that leaves some out (`fill`).
    fn partial_closure_wrapper(
        &mut self,
        env_struct_ty: inkwell::types::StructType<'ctx>,
        arg_types: &[BasicTypeEnum<'ctx>],
        given: usize,
        fill: bool,
    ) -> FunctionValue<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let wrapper_name = format!("__papp_cls_ir_{}", self.closure_count);
        self.closure_count += 1;
        // Every argument arrives boxed (the uniform closure ABI); the stored partials are boxed ptrs already.
        let wrapper_param_types: Vec<BasicMetadataTypeEnum> = vec![ptr_ty.into(); given + 1];
        let wrapper_fn = self.module.add_function(&wrapper_name, ptr_ty.fn_type(&wrapper_param_types, false), None);
        self.mark_user_fn_nounwind(wrapper_fn);
        // alwaysinline: thin closure-env-load + indirect call → box result shim.
        self.add_fn_attrs(wrapper_fn, &["alwaysinline"]);

        let saved_block = self.builder.get_insert_block().unwrap();
        let saved_dbg = self.enter_helper_fn_dbg();
        let wrapper_entry = self.context.append_basic_block(wrapper_fn, "entry");
        self.builder.position_at_end(wrapper_entry);

        let w_env_ptr = wrapper_fn.get_nth_param(0).unwrap().into_pointer_value();
        let cls_fp = self.builder.struct_gep(env_struct_ty, w_env_ptr, 1, "wcls_p");
        let inner_cls_ptr = self.builder.load(ptr_ty, cls_fp, "inner_cls").into_pointer_value();

        let cls_ty = self.closure_struct_type();
        let inner_fn_gep = self.builder.struct_gep(cls_ty, inner_cls_ptr, 2, "inner_fp");
        let mut inner_fn_ptr = self.builder.load(ptr_ty, inner_fn_gep, "inner_fnp").into_pointer_value();
        if fill {
            inner_fn_ptr = self.default_fill_entry(inner_cls_ptr, arg_types.len() + given, inner_fn_ptr);
        }
        let inner_env_gep = self.builder.struct_gep(cls_ty, inner_cls_ptr, 3, "inner_ep");
        let inner_env_ptr = self.builder.load(ptr_ty, inner_env_gep, "inner_envp");

        let mut call_param_types: Vec<BasicMetadataTypeEnum> = vec![ptr_ty.into()];
        let mut call_args: Vec<BasicMetadataValueEnum> = vec![inner_env_ptr.into()];
        for (i, ty) in arg_types.iter().enumerate() {
            let fp = self.builder.struct_gep(env_struct_ty, w_env_ptr, (i + 2) as u32, "warg_p");
            let v = self.builder.load(*ty, fp, "warg");
            call_param_types.push((*ty).into());
            call_args.push(v.into());
        }
        for i in 0..given {
            let p = wrapper_fn.get_nth_param((i + 1) as u32).unwrap();
            call_param_types.push(ptr_ty.into());
            call_args.push(p.into());
        }
        // Inner closure uses the uniform boxed ABI: returns a TaggedVal* (ptr).
        let inner_fn_ty = ptr_ty.fn_type(&call_param_types, false);
        let inner_call = self.builder.indirect_call(inner_fn_ty, inner_fn_ptr, &call_args, "papp_inner");
        let inner_result = inner_call.try_as_basic_value().unwrap_basic();
        self.builder.r#return(Some(&inner_result));
        self.builder.position_at_end(saved_block);
        self.leave_helper_fn_dbg(saved_dbg);
        wrapper_fn
    }

    /// Allocate one closure struct (`CLOSURE_SIZE` = 56 bytes). Layout: rc@0, sig@4, fn@8,
    /// env@16, env_size@24, default-arg descriptor@32, capture descriptor@40 (PERFORMANCE.md § Closure captures),
    /// typed_fn@48 (initialised null with sig 0; see `set_closure_typed_entry`). The
    /// single allocator for every closure so the size stays in one place.
    pub(crate) fn alloc_closure(&mut self) -> PointerValue<'ctx> {
        self.alloc_closure_with_env(0)
    }

    /// [`alloc_closure`] with `env_bytes` of trailing space for an inline env (one allocation).
    pub(crate) fn alloc_closure_with_env(&mut self, env_bytes: u64) -> PointerValue<'ctx> {
        let size = self.context.i64_type().const_int(Self::CLOSURE_SIZE + env_bytes, false);
        let cls = self.builder.call(self.rt.alloc, &[size.into()], "cls").try_as_basic_value().unwrap_basic().into_pointer_value();
        self.set_closure_typed_entry(cls, 0, self.context.ptr_type(AddressSpace::default()).const_null());
        cls
    }

    /// Store the typed-entry signature id (offset 4) and pointer (offset 48). Id 0 means the closure
    /// has no typed entry and every call goes through the boxed entry at offset 8.
    pub(crate) fn set_closure_typed_entry(&mut self, cls: PointerValue<'ctx>, sig: u32, typed_fn: PointerValue<'ctx>) {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let sig_gep = unsafe { self.builder.gep(i8_ty, cls, &[i64_ty.const_int(4, false)], "cls_sig") };
        self.builder.store(sig_gep, self.context.i32_type().const_int(sig as u64, false));
        let fn_gep = unsafe { self.builder.gep(i8_ty, cls, &[i64_ty.const_int(48, false)], "cls_typed") };
        self.builder.store(fn_gep, typed_fn);
    }

    /// Whether a call through a function value converts a `ty` to or from a box itself (the lowering's
    /// `emit_closure_call`), so the typed entry never takes or returns one.
    fn closure_sig_converted(ty: &Type) -> bool {
        Self::is_sum_type(ty)
            || Self::nr_like_fields(ty).is_some()
            || Self::nullable_sum_type(ty).is_some()
            || Self::flat_box_scalar_type(ty).is_some()
    }

    /// How a direct call holds a value of type `ty`, which is how the typed closure entry passes it:
    /// two types with the same answer may stand for each other in a signature. `None` for a type the
    /// entry does not take.
    fn closure_sig_repr(ty: &Type) -> Option<String> {
        if let Some(code) = Self::closure_sig_code(ty) {
            return Some(code.to_string());
        }
        match ty {
            Type::Never => None,
            Type::TypeVar(n) if *n != u32::MAX => None,
            _ if Self::closure_sig_converted(ty) => None,
            _ if Self::sealed_fields(ty).is_some_and(|f| Type::same_layout(f, f)) => Some(Self::closure_sig_key(ty)),
            _ if Self::sealed_fields(ty).is_some() => None,
            _ => Some(format!("{:?}", ty.erase_lambda_sets())),
        }
    }

    /// Code (1..=15) of the representations that need no more of the type than its class: a scalar,
    /// a string, `Null`, a boxed `TaggedVal*`, a closure.
    fn closure_sig_code(ty: &Type) -> Option<u32> {
        Some(match ty {
            Type::Int8 => 1,
            Type::Int16 => 2,
            Type::Int32 => 3,
            Type::Int64 => 4,
            Type::UInt8 => 5,
            Type::UInt16 => 6,
            Type::UInt32 => 7,
            Type::UInt64 => 8,
            Type::Float32 => 9,
            Type::Float64 => 10,
            Type::Bool => 11,
            Type::Str | Type::StrLit(_) => 12,
            Type::IntLit(_) if ty.int_lit_storage() == Some(Type::Int64) => 4,
            Type::IntLit(_) => 3,
            Type::Null => 13,
            _ if Self::closure_sig_tagged(ty) => 14,
            Type::Function { .. } => 15,
            _ => return None,
        })
    }

    /// Whether a value of type `ty` is a `TaggedVal*`.
    fn closure_sig_tagged(ty: &Type) -> bool {
        let named = matches!(ty, Type::Union(ts) if ts.iter().any(|t| matches!(t, Type::Named(_))));
        matches!(ty, Type::Union(_) | Type::TypeVar(u32::MAX))
            && !named
            && Self::is_union_type(ty)
            && !Self::closure_sig_converted(ty)
    }

    fn closure_sig_key(t: &Type) -> String {
        match Self::sealed_fields(t) {
            Some(f) => format!("{{{}}}", f.iter().map(|(k, ft)| format!("{k}:{}", Self::closure_sig_key(&ft.by_name()))).collect::<Vec<_>>().join(",")),
            None => format!("{:?}", if matches!(t, Type::StrLit(_)) { Type::Str } else { t.clone() }),
        }
    }

    /// Signature id of a closure type admitted to the typed entry, or `None` when any parameter or
    /// the return type falls outside it. A signature of up to six parameters that all have a code gets
    /// a nibble encoding of the return type followed by the parameter types. Any other is interned
    /// program-wide with the top bit set, which keeps the two id spaces apart.
    pub(crate) fn closure_sig_id(&mut self, params: &[Type], ret: &Type) -> Option<u32> {
        // A record is returned as a box, like the converted types.
        if Self::sealed_fields(ret).is_some() {
            return None;
        }
        if params.len() <= 6 {
            let nibble = params.iter().try_fold(Self::closure_sig_code(ret).unwrap_or(0), |id, p| {
                Some((id << 4) | Self::closure_sig_code(p)?)
            });
            if let (Some(id), Some(_)) = (nibble, Self::closure_sig_code(ret)) {
                return Some(id);
            }
        }
        let reprs = params.iter().map(Self::closure_sig_repr).collect::<Option<Vec<_>>>()?;
        let key = format!("{}->{}", reprs.join(";"), Self::closure_sig_repr(ret)?);
        let next = 0x8000_0000 | self.closure_sig_intern.len() as u32;
        Some(*self.closure_sig_intern.entry(key).or_insert(next))
    }

    /// Whether a function returning `ret` returns nothing at the LLVM level.
    fn closure_sig_void(ret: &Type) -> bool {
        matches!(ret, Type::Null | Type::Never)
    }

    pub(crate) fn typed_closure_fn_type(&self, params: &[Type], ret: &Type) -> inkwell::types::FunctionType<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let mut tys: Vec<BasicMetadataTypeEnum<'ctx>> = vec![ptr_ty.into()];
        tys.extend(params.iter().map(|t| self.llvm_param_type(t)));
        if Self::closure_sig_void(ret) {
            self.context.void_type().fn_type(&tys, false)
        } else {
            self.llvm_type(ret).fn_type(&tys, false)
        }
    }

    /// The typed entry `(env, T...) -> R` of a closure whose body is `body_fn`, for the declared
    /// signature `params -> ret`:
    ///   * a capturing closure whose body already has the typed signature: the body itself;
    ///   * a capturing closure whose body returns a boxed `TaggedVal*` (anonymous functions use the
    ///     boxed-return ABI): a thin wrapper that unboxes the result;
    ///   * a capture-less named function: a thin forwarder that drops the env.
    /// `None` when the signature is outside the v1 set or the body's lowered signature is none of
    /// these.
    pub(crate) fn typed_closure_entry(
        &mut self,
        body_fn: FunctionValue<'ctx>,
        has_env: bool,
        params: &[Type],
        ret: &Type,
        body_params: &[Type],
        body_ret: &Type,
    ) -> Option<(u32, PointerValue<'ctx>)> {
        let id = self.closure_sig_id(params, ret)?;
        // Representations, not LLVM types: every pointer lowers alike, and so do `Int32` and `UInt32`.
        let same = |a: &Type, b: &Type| Self::closure_sig_repr(a).is_some_and(|k| Some(k) == Self::closure_sig_repr(b));
        if params.len() != body_params.len() || !params.iter().zip(body_params).all(|(d, b)| same(d, b)) {
            return None;
        }
        let body_returns_boxed = matches!(body_ret, Type::TypeVar(u32::MAX));
        if !body_returns_boxed && !same(body_ret, ret) {
            return None;
        }
        let typed_ty = self.typed_closure_fn_type(params, ret);
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let mut body_tys: Vec<BasicMetadataTypeEnum<'ctx>> = if has_env { vec![ptr_ty.into()] } else { vec![] };
        body_tys.extend(params.iter().map(|t| self.llvm_param_type(t)));
        let body_returns_pair = !body_returns_boxed
            && lin_ir::flat_box::is_heap_union(ret)
            && body_fn.get_type().get_return_type() == Some(self.fb_struct_type().into());
        let body_ty = if body_returns_boxed {
            ptr_ty.fn_type(&body_tys, false)
        } else if body_returns_pair {
            self.fb_struct_type().fn_type(&body_tys, false)
        } else if Self::closure_sig_void(ret) {
            self.context.void_type().fn_type(&body_tys, false)
        } else {
            self.llvm_type(ret).fn_type(&body_tys, false)
        };
        if body_fn.get_type() != body_ty {
            return None;
        }
        if has_env && !body_returns_boxed && !body_returns_pair {
            return Some((id, body_fn.as_global_value().as_pointer_value()));
        }
        let prefix = if body_returns_boxed { "__cls_typedu_" } else { "__cls_typed_" };
        let name = format!("{}{}_{}", prefix, id, body_fn.get_name().to_str().ok()?);
        if let Some(existing) = self.module.get_function(&name) {
            return Some((id, existing.as_global_value().as_pointer_value()));
        }
        let wf = self.module.add_function(&name, typed_ty, Some(inkwell::module::Linkage::Internal));
        self.mark_user_fn_nounwind(wf);
        self.add_fn_attrs(wf, &["alwaysinline"]);
        let saved_block = self.builder.get_insert_block();
        let saved_dbg = self.enter_helper_fn_dbg();
        let entry = self.context.append_basic_block(wf, "entry");
        self.builder.position_at_end(entry);
        let first = if has_env { 0 } else { 1 };
        let fwd: Vec<BasicMetadataValueEnum> = (first..=params.len())
            .map(|i| wf.get_nth_param(i as u32).unwrap().into())
            .collect();
        let call = self.builder.call(body_fn, &fwd, "tfwd");
        let rv = call.try_as_basic_value().basic();
        match rv {
            Some(rv) if Self::closure_sig_void(ret) => {
                // The body hands its caller an owned box that no one reads.
                self.builder.call(self.rt.tagged_release, &[rv.into()], "");
                self.builder.r#return(None);
            }
            Some(rv) if body_returns_boxed => {
                let out = self.unbox_tagged_val_to_type(rv, ret);
                self.free_indirect_ret_shell(rv, ret);
                self.builder.r#return(Some(&out));
            }
            Some(rv) if body_returns_pair => {
                let boxed = self.fb_to_box(rv.into_struct_value());
                self.builder.r#return(Some(&boxed));
            }
            Some(rv) => {
                self.builder.r#return(Some(&rv));
            }
            None => {
                self.builder.r#return(None);
            }
        }
        if let Some(sb) = saved_block {
            self.builder.position_at_end(sb);
        }
        self.leave_helper_fn_dbg(saved_dbg);
        Some((id, wf.as_global_value().as_pointer_value()))
    }

    /// Signature id the call site of a closure value of static type `callee_ty` would expect, when
    /// the call can use the typed entry: every argument already has exactly the declared parameter
    /// type and the result type matches the declared return.
    /// LLVM type of a call argument value.
    pub(crate) fn metadata_value_type(v: &BasicMetadataValueEnum<'ctx>) -> Option<BasicTypeEnum<'ctx>> {
        Some(match v {
            BasicMetadataValueEnum::IntValue(x) => x.get_type().into(),
            BasicMetadataValueEnum::FloatValue(x) => x.get_type().into(),
            BasicMetadataValueEnum::PointerValue(x) => x.get_type().into(),
            _ => return None,
        })
    }

    pub(crate) fn typed_call_sig(&mut self, callee_ty: &Type, arg_tys: &[Type], ret_ty: &Type) -> Option<u32> {
        let Type::Function { params, ret, opaque: false, .. } = callee_ty else { return None };
        if params.len() != arg_tys.len() {
            return None;
        }
        let same = |a: &Type, b: &Type| Self::closure_sig_repr(a).is_some_and(|k| Some(k) == Self::closure_sig_repr(b));
        if !same(ret, ret_ty) || !params.iter().zip(arg_tys).all(|(p, a)| same(p, a)) {
            return None;
        }
        self.closure_sig_id(params, ret)
    }

    /// Call a closure through the boxed ABI, `(env, TaggedVal*...) -> TaggedVal*`, and take the result
    /// as `ret_ty`.
    pub(crate) fn boxed_closure_call(
        &mut self,
        fn_ptr: PointerValue<'ctx>,
        env_ptr: BasicValueEnum<'ctx>,
        arg_vals: &[BasicMetadataValueEnum<'ctx>],
        arg_tys: &[Type],
        callee_ty: &Type,
        ret_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        // Uniform boxed closure-call ABI: env_ptr + one boxed
        // TaggedVal* (ptr) per argument. EVERY function value
        // (capture-less named fn, capturing closure, partial
        // application) is stored as a boxed-ABI wrapper that
        // declares all params `ptr` and unboxes them, so each
        // arg MUST arrive boxed. The IR only boxes args up to
        // the value's *declared* arity (an opaque `Function`
        // declares ONE param), so a multi-arg call through such
        // a value reaches here with later args still concrete —
        // box them so the all-ptr wrapper ABI agrees (otherwise
        // raw bits are reinterpreted as a ptr → garbage /
        // misaligned deref — the wrapper-ABI bug). Already-boxed
        // union/AnyVal args pass through (no double-box).
        let mut fn_param_types: Vec<BasicMetadataTypeEnum> = vec![ptr_ty.into()];
        let mut scalar_arg_shells: Vec<BasicValueEnum> = Vec::new();
        let mut owned_arg_boxes: Vec<BasicValueEnum> = Vec::new();
        let mut call_args: Vec<BasicMetadataValueEnum> = vec![env_ptr.into()];
        for (ai, (av, arg_ty)) in arg_vals.iter().zip(arg_tys).enumerate() {
            let boxed = self.box_arg_for_closure_abi(*av, arg_ty, Self::closure_param_ty(callee_ty, ai));
            if Self::is_scalar_boxed_by_abi(arg_ty) { scalar_arg_shells.push(boxed); }
            else if matches!(arg_ty, Type::Object { .. }) && Self::box_value_yields_fresh_owned(arg_ty) { owned_arg_boxes.push(boxed); }
            fn_param_types.push(ptr_ty.into());
            call_args.push(boxed.into());
        }
        // Closures use the uniform boxed ABI (return ptr,
        // except void). Call with ptr return, then unbox to ret_ty.
        let returns_void = matches!(ret_ty, Type::Null | Type::Never);
        let fn_ty = if returns_void {
            self.context.void_type().fn_type(&fn_param_types, false)
        } else {
            ptr_ty.fn_type(&fn_param_types, false)
        };
        let call = self.with_arg_boxes_unwind(&scalar_arg_shells, &owned_arg_boxes, |cg| cg.builder.indirect_call(fn_ty, fn_ptr, &call_args, "ir_ind"));
        if returns_void {
            self.free_arg_shells_if_distinct(&scalar_arg_shells, ptr_ty.const_null().into());
            self.release_owned_arg_boxes_if_distinct(&owned_arg_boxes, ptr_ty.const_null().into());
            ptr_ty.const_null().into()
        } else {
            let boxed = call.try_as_basic_value().unwrap_basic();
            self.free_arg_shells_if_distinct(&scalar_arg_shells, boxed);
            self.release_owned_arg_boxes_if_distinct(&owned_arg_boxes, boxed);
            if Self::is_union_type(ret_ty) { boxed }
            else {
                let r = self.unbox_tagged_val_to_type(boxed, ret_ty);
                self.free_indirect_ret_shell(boxed, ret_ty);
                r
            }
        }
    }

    /// [`Self::boxed_closure_call`] of the closure at `cls`, as a call of a cold function.
    pub(crate) fn outlined_boxed_closure_call(
        &mut self,
        cls: PointerValue<'ctx>,
        arg_vals: &[BasicMetadataValueEnum<'ctx>],
        arg_tys: &[Type],
        callee_ty: &Type,
        ret_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let key = format!("{callee_ty:?}|{arg_tys:?}|{ret_ty:?}");
        let helper = match self.boxed_closure_calls.get(&key) {
            Some(f) => *f,
            None => {
                let mut tys: Vec<BasicMetadataTypeEnum> = vec![ptr_ty.into()];
                tys.extend(arg_vals.iter().filter_map(|a| Self::metadata_value_type(a)).map(BasicMetadataTypeEnum::from));
                let returns_void = matches!(ret_ty, Type::Null | Type::Never);
                let fn_ty = if returns_void {
                    self.context.void_type().fn_type(&tys, false)
                } else {
                    self.llvm_type(ret_ty).fn_type(&tys, false)
                };
                let name = format!("__cls_boxed_{}", self.boxed_closure_calls.len());
                let f = self.module.add_function(&name, fn_ty, Some(inkwell::module::Linkage::Internal));
                self.mark_user_fn_nounwind(f);
                self.add_fn_attrs(f, &["noinline", "cold"]);
                let saved_block = self.builder.get_insert_block();
                let saved_dbg = self.enter_helper_fn_dbg();
                let entry = self.context.append_basic_block(f, "entry");
                self.builder.position_at_end(entry);
                let cls_ty = self.closure_struct_type();
                let cls_arg = f.get_first_param().unwrap().into_pointer_value();
                let fn_gep = self.builder.struct_gep(cls_ty, cls_arg, 2, "fp");
                let fn_ptr = self.builder.load(ptr_ty, fn_gep, "fnp").into_pointer_value();
                let env_gep = self.builder.struct_gep(cls_ty, cls_arg, 3, "ep");
                let env_ptr = self.builder.load(ptr_ty, env_gep, "envp");
                let params: Vec<BasicMetadataValueEnum> = f.get_param_iter().skip(1).map(Into::into).collect();
                let result = self.boxed_closure_call(fn_ptr, env_ptr, &params, arg_tys, callee_ty, ret_ty);
                if returns_void {
                    self.builder.r#return(None);
                } else {
                    self.builder.r#return(Some(&result));
                }
                if let Some(sb) = saved_block {
                    self.builder.position_at_end(sb);
                }
                self.leave_helper_fn_dbg(saved_dbg);
                self.boxed_closure_calls.insert(key, f);
                f
            }
        };
        let mut args: Vec<BasicMetadataValueEnum> = vec![cls.into()];
        args.extend_from_slice(arg_vals);
        let call = self.builder.call(helper, &args, "boxed_call");
        call.try_as_basic_value().basic().unwrap_or_else(|| ptr_ty.const_null().into())
    }

    /// Store the capture-descriptor pointer at closure offset 40 (`lin_closure_release` reads it
    /// to release owning captures). `desc` is null when the closure has no owning captures.
    pub(crate) fn store_capture_descriptor(&mut self, cls_mem: PointerValue<'ctx>, desc: PointerValue<'ctx>) {
        let gep = unsafe { self.builder.gep(
            self.context.i8_type(), cls_mem, &[self.context.i64_type().const_int(40, false)], "cls_capdesc"
        ) };
        self.builder.store(gep, desc);
    }

    /// Make a closure struct {i32 rc=1, i32 sig, fn_ptr, env_ptr, ...} with optional captured env,
    /// also storing a default-argument descriptor pointer at closure offset 32 (null when
    /// `descriptor` is None). The closure is allocated at `CLOSURE_SIZE` (56) bytes so the descriptor
    /// and typed-entry slots are always present; `lin_closure_release` frees 56 bytes to match.
    pub(crate) fn make_closure_struct_desc(
        &mut self,
        fn_ptr: BasicValueEnum<'ctx>,
        captures: &[BasicValueEnum<'ctx>],
        descriptor: Option<PointerValue<'ctx>>,
    ) -> BasicValueEnum<'ctx> {
        self.make_closure_struct_desc_caps(fn_ptr, captures, descriptor, None, false)
    }

    /// Full closure builder. `capture_kinds`, when present, gives one `transfer::CAP_*` byte per
    /// capture; a static capture descriptor `{u32 count, u8 kinds[count]}` is emitted and its
    /// pointer stored at the env's offset-0 word (otherwise a redundant size, read by no one).
    /// The async spawn path uses that descriptor to deep-copy the env across a thread boundary
    /// (Option C, ADR-041). When `capture_kinds` is None the env offset-0 word stays the size
    /// (legacy behaviour; such a closure simply isn't transferable and the spawn path runs it
    /// inline).
    pub(crate) fn make_closure_struct_desc_caps(
        &mut self,
        fn_ptr: BasicValueEnum<'ctx>,
        captures: &[BasicValueEnum<'ctx>],
        descriptor: Option<PointerValue<'ctx>>,
        capture_kinds: Option<&[u8]>,
        thread_bound: bool,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        // 56-byte closure (CLOSURE_SIZE): 32-byte header + env_size@24 + default-arg
        // descriptor@32 + CAPTURE descriptor@40 (PERFORMANCE.md § Closure captures). The capture descriptor records each
        // owning capture's release kind; `lin_closure_release` walks it to release captures.
        let inline_env_bytes = if captures.is_empty() { 0 } else { 8 + captures.len() as u64 * 8 };
        let cls_mem = self.alloc_closure_with_env(inline_env_bytes);
        let cls_ty = self.closure_struct_type();
        let rc_f = self.builder.struct_gep(cls_ty, cls_mem, 0, "ir_rc");
        self.builder.store(rc_f, self.context.i32_type().const_int(1, false));
        let fp_f = self.builder.struct_gep(cls_ty, cls_mem, 2, "ir_fp");
        self.builder.store(fp_f, fn_ptr);
        // Default-arg descriptor at offset 32 (null if this function has no default args).
        let desc_gep = unsafe { self.builder.gep(
            self.context.i8_type(), cls_mem, &[i64_ty.const_int(32, false)], "ir_desc"
        ) };
        self.builder.store(desc_gep, descriptor.unwrap_or_else(|| ptr_ty.const_null()));
        // Capture descriptor at offset 40: a static `{u32 count, u8 kinds[]}` global, or null
        // when there are no owning captures. Always written so the slot is initialized
        // (lin_alloc does not zero).
        let capdesc: PointerValue<'ctx> = match capture_kinds {
            Some(kinds) if !kinds.is_empty() || thread_bound => self.emit_capture_descriptor(kinds, thread_bound),
            _ => ptr_ty.const_null(),
        };
        self.store_capture_descriptor(cls_mem, capdesc);

        if captures.is_empty() {
            let ep_f = self.builder.struct_gep(cls_ty, cls_mem, 3, "ir_ep");
            self.builder.store(ep_f, ptr_ty.const_null());
        } else {
            // Build an env struct.
            // Layout: {u64 size, cap0, cap1, ...}, placed directly after the closure header in the same
            // allocation. The size header is what `lin_closure_release` uses to size the block; the
            // capture descriptor lives in the CLOSURE at offset 40, not here.
            let n = captures.len();
            let env_size_bytes = 8u64 + (n as u64 * 8); // size header + 8 bytes per capture (ptr/i64)
            let env_size_val = i64_ty.const_int(env_size_bytes, false);
            let env_mem = unsafe { self.builder.gep(
                self.context.i8_type(),
                cls_mem,
                &[i64_ty.const_int(Self::CLOSURE_SIZE, false)],
                "ir_env"
            ) };
            self.builder.store(env_mem, env_size_val);
            // Write captures at offsets 8, 16, ...
            for (i, &cap) in captures.iter().enumerate() {
                let offset = 8u64 + (i as u64 * 8);
                let offset_v = i64_ty.const_int(offset, false);
                let cap_gep = unsafe { self.builder.gep(
                    self.context.i8_type(),
                    env_mem,
                    &[offset_v],
                    &format!("ir_cap{}", i)
                ) };
                self.builder.store(cap_gep, cap);
            }
            // The env owns a reference on every shared `var` cell it captures (kind >= 16 =
            // `CaptureRelease::Cell`); `lin_closure_release` drops it.
            if let Some(kinds) = capture_kinds {
                for (i, &cap) in captures.iter().enumerate() {
                    if kinds.get(i).is_some_and(|&k| k >= 16) {
                        let retain = self.get_or_declare_fn(
                            "lin_cell_retain",
                            self.context.void_type().fn_type(&[ptr_ty.into()], false),
                        );
                        self.builder.call(retain, &[cap.into()], "");
                    }
                }
            }
            let ep_f = self.builder.struct_gep(cls_ty, cls_mem, 3, "ir_ep");
            self.builder.store(ep_f, env_mem);
            // env_size at offset 24.
            let env_size_gep = unsafe { self.builder.gep(
                self.context.i8_type(),
                cls_mem,
                &[i64_ty.const_int(24, false)],
                "ir_env_sz"
            ) };
            // The env shares the closure's allocation: `env_size` stays 0 and release frees one block.
            self.builder.store(env_size_gep, i64_ty.const_zero());
        }
        cls_mem.into()
    }

    /// Emit (and cache) a static read-only capture-descriptor global `{ i32 count, [count x i8]
    /// kinds }` and return a pointer to it. Used by the async spawn path to deep-copy a closure
    /// env across a thread boundary.
    fn emit_capture_descriptor(&mut self, kinds: &[u8], thread_bound: bool) -> PointerValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        // Cache key: the kind sequence in hex, so identical descriptors are shared. Raw kind bytes
        // as characters would produce `@`, which the linker reads as an ELF symbol-version marker.
        let marker = if thread_bound { "tb_" } else { "" };
        let key: String = format!("__capdesc_{marker}{}", kinds.iter().map(|k| format!("{k:02x}")).collect::<String>());
        if let Some(g) = self.module.get_global(&key) {
            return g.as_pointer_value();
        }
        let flag = if thread_bound { u64::from(lin_common::tags::CAPDESC_THREAD_BOUND) } else { 0 };
        let count_const = i32_ty.const_int(kinds.len() as u64 | flag, false);
        let kind_consts: Vec<_> = kinds.iter().map(|&k| i8_ty.const_int(k as u64, false)).collect();
        let kinds_arr = i8_ty.const_array(&kind_consts);
        let desc_ty = self.context.struct_type(&[i32_ty.into(), kinds_arr.get_type().into()], false);
        let desc_val = self.context.const_struct(&[count_const.into(), kinds_arr.into()], false);
        let global = self.module.add_global(desc_ty, None, &key);
        global.set_initializer(&desc_val);
        global.set_constant(true);
        // Match the default-argument descriptor globals (codegen/mod.rs): a plain named constant
        // with default linkage, NO unnamed_addr. Setting unnamed_addr pushes the small descriptor
        // into the mergeable `.rodata.cstN` section, whose entries can't take a 32-bit absolute
        // relocation under PIE (R_X86_64_32S link error). A uniquely-named constant lands in
        // ordinary .rodata and links cleanly under the default reloc model.
        global.as_pointer_value()
    }

}