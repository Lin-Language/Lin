//! Flow facts about `var` narrowing: what a conditionally-run region, a call or a closure does to
//! the narrowings that are in force around it.
//!
//! A narrowing is a shadow binding (`TypeEnv::define_narrowed`). Anything that may change the
//! variable widens the shadows back to the declared type in place (`TypeEnv::widen_slot`), and the
//! undo log lets a region that runs only sometimes (`in_branch`) leave its siblings the facts they
//! started with while handing the join the variables it changed.

use std::collections::HashSet;

use lin_common::Span;
use lin_parse::ast::Expr;

use super::expr::{type_mentions_null, DropCause, DropKind};
use super::Checker;
use crate::types::Type;

/// Library functions that only run the callbacks they are given, to completion, and keep nothing
/// they were passed: a function literal handed to one is unreachable once the call returns. Any
/// other callee (`push`, `set`, `concat`, `iter`, `append`, user functions, ...) may retain it, as
/// may a call whose arguments hold a `Stream` (which builds a lazy pipeline) or whose result holds
/// a function.
const NON_RETAINING: &[(&str, &[&str])] = &[
    (
        "std/iter",
        &[
            "for", "while", "map", "filter", "reduce", "find", "some", "every", "findMap", "flatMap", "takeWhile",
            "dropWhile", "zipWith",
        ],
    ),
    (
        "std/array",
        &[
            "partition", "sort", "sortBy", "lowerBound", "upperBound", "bisectLeft", "bisectRight", "binarySearch",
            "searchBy", "countInRange", "minBy", "maxBy", "scan", "groupBy", "countBy", "findIndex", "findLast",
            "findLastIndex", "dedupBy",
        ],
    ),
    ("std/object", &["entries", "mapValues"]),
];

/// Library functions that store a function argument without running it.
const STORE_ONLY: &[(&str, &[&str])] = &[("std/array", &["push", "set", "append", "insertAt"])];

fn listed(table: &[(&str, &[&str])], module: &str, name: &str) -> bool {
    table.iter().any(|(m, names)| *m == module && names.contains(&name))
}

/// What the arms of a `match` leave for its join: the narrowings they widened, the index facts they
/// invalidated, and the streams they consumed. An arm that diverges contributes nothing.
pub(crate) struct ArmFlow {
    consumed_before: HashSet<usize>,
    consumed: HashSet<usize>,
    kills: HashSet<usize>,
    touched: HashSet<usize>,
    events: Vec<Option<String>>,
}

impl Checker {
    /// Start merging the arms of a `match` whose scrutinee has just been checked.
    pub(crate) fn begin_arms(&self) -> ArmFlow {
        ArmFlow {
            consumed_before: self.consumed_streams.clone(),
            consumed: self.consumed_streams.clone(),
            kills: HashSet::new(),
            touched: HashSet::new(),
            events: Vec::new(),
        }
    }

    /// Check one arm from the state after the scrutinee, then fold it into `flow` unless it diverges.
    pub(crate) fn run_arm<T>(
        &mut self,
        flow: &mut ArmFlow,
        diverges: impl FnOnce(&T) -> bool,
        f: impl FnOnce(&mut Self) -> Result<T, lin_common::Diagnostic>,
    ) -> Result<T, lin_common::Diagnostic> {
        self.consumed_streams = flow.consumed_before.clone();
        let mut arm_kills = HashSet::new();
        let typed = self.in_branch(&mut arm_kills, f)?;
        if !diverges(&typed) {
            flow.kills.extend(arm_kills);
            flow.touched.extend(self.env.last_branch_touched.iter().copied());
            flow.events.extend(std::mem::take(&mut self.last_branch_events));
            flow.consumed.extend(self.consumed_streams.iter().copied());
        }
        Ok(typed)
    }

    /// Join the arms: widen what the surviving ones changed and mark a stream consumed if any of
    /// them consumed it.
    pub(crate) fn finish_arms(&mut self, flow: ArmFlow) {
        self.join_branches(&flow.kills);
        self.survivor_kills = flow.touched;
        self.survivor_events = flow.events;
        self.consumed_streams = flow.consumed;
    }

    /// Check a conditionally-run region with `f`. Whatever it widens is undone for the next
    /// sibling and added to `kills`; the caller widens `kills` once every sibling is checked.
    pub(crate) fn in_branch<R>(&mut self, kills: &mut HashSet<usize>, f: impl FnOnce(&mut Self) -> R) -> R {
        let mark = self.env.flow_mark();
        let depth = self.env.scope_depth();
        let events = self.index_events.len();
        let r = f(self);
        kills.extend(self.env.end_branch(mark, depth));
        self.last_branch_events = self.index_events[events..].to_vec();
        r
    }

    /// Join point after the sibling regions of an `if`/`match`: widen what any of them changed.
    pub(crate) fn join_branches(&mut self, kills: &HashSet<usize>) {
        self.env.widen_slots(kills.iter());
    }

    /// True when storing a value of type `assigned` into a variable narrowed to `narrowed` leaves
    /// the narrowed type correct: every possible runtime member of the value is a member of the
    /// narrowed type with the same representation (an `Int32` into an `Int64`, or a wider record
    /// into a narrower one, is not).
    pub(crate) fn assignment_keeps_narrowing(&self, assigned: &Type, narrowed: &Type) -> bool {
        let same = |a: &Type, n: &Type| match (a, n) {
            (Type::StrLit(_), Type::Str) | (Type::Str, Type::StrLit(_)) => true,
            (Type::IntLit(_), Type::Int32) | (Type::Int32, Type::IntLit(_)) => true,
            _ => a == n,
        };
        let narrowed_members = self.flat_union_members(narrowed);
        self.flat_union_members(assigned).iter().all(|a| narrowed_members.iter().any(|n| same(a, n)))
    }

    /// End each narrowing of an `AnyVal` that the write `container[key] = value` may make false: the
    /// container may be another name for the narrowed value.
    pub(crate) fn end_anyval_narrowings_hit_by_write(&mut self, w_ty: &Type, w_key: Option<&str>, v_ty: &Type, span: Span) {
        if !crate::compat::mentions_anyval_or_typevar(w_ty, Some(&self.env)) {
            return;
        }
        let kind = if type_mentions_null(v_ty) { DropKind::WriteNull } else { DropKind::Write };
        for (slot, types) in self.env.anyval_narrowings() {
            if types.iter().any(|t| self.write_may_break(t, w_key, v_ty, &mut HashSet::new())) {
                self.env.widen_slot(slot);
                self.note_assigned_in_frames(slot);
                self.anyval_ended.insert(slot, DropCause { span, kind });
            }
        }
    }

    /// Can writing a `v_ty` under `key` (any key when `None`), somewhere inside a value known to be a
    /// `held`, leave it no longer one?
    fn write_may_break(&self, held: &Type, key: Option<&str>, v_ty: &Type, seen: &mut HashSet<String>) -> bool {
        let breaks = |c: &Checker, slot: &Type| !c.value_fits_fact(v_ty, slot) && !c.types_compatible(v_ty, slot);
        match held {
            Type::Named(n) => {
                seen.insert(n.clone())
                    && self.resolve_named_body(held).is_some_and(|body| self.write_may_break(&body, key, v_ty, seen))
            }
            Type::Object { fields, .. } => fields.iter().any(|(name, field)| {
                (key.is_none_or(|k| k == name) && breaks(self, field)) || self.write_may_break(field, key, v_ty, seen)
            }),
            Type::Array(element) => (key.is_none() && breaks(self, element)) || self.write_may_break(element, key, v_ty, seen),
            Type::FixedArray(elements) => elements
                .iter()
                .any(|e| (key.is_none() && breaks(self, e)) || self.write_may_break(e, key, v_ty, seen)),
            Type::Map { value, .. } => breaks(self, value) || self.write_may_break(value, key, v_ty, seen),
            Type::Union(members) => members.iter().any(|m| self.write_may_break(m, key, v_ty, seen)),
            _ => false,
        }
    }

    /// Record that the variable in `slot` is assigned (or may be, by a call) while checking the
    /// current function and every function around it down to the one declaring the variable.
    pub(crate) fn note_assigned_in_frames(&mut self, slot: usize) {
        let decl_depth = self.env.decl_depth(slot).unwrap_or(0);
        for (i, &entry) in self.function_scope_depths.iter().enumerate() {
            if decl_depth < entry {
                self.frame_assigned[i].insert(slot);
            }
        }
    }

    /// On entering a closure: a variable that is assigned anywhere after the closure (or after the
    /// outermost function between the variable's declaration and the closure), or that a closure
    /// which is still reachable assigns, can change under it, so the closure must not read it as
    /// narrowed from outside. Undone by `leave_closure`.
    pub(crate) fn enter_closure(&mut self, start: u32) -> (usize, usize) {
        let mark = self.env.flow_mark();
        let log_mark = self.closure_log.len();
        for (name, slot) in self.env.narrowed_vars() {
            let decl_depth = self.env.decl_depth(slot).unwrap_or(0);
            let from = self
                .function_scope_depths
                .iter()
                .zip(&self.fn_starts)
                .filter(|(entry, _)| decl_depth < **entry)
                .map(|(_, s)| *s)
                .min()
                .unwrap_or(start)
                .min(start);
            let reassigned = self.assign_positions.get(&name).is_some_and(|ps| ps.iter().any(|p| *p > from));
            if reassigned || self.escaped_assigned.contains(&slot) {
                self.env.widen_slot(slot);
            }
        }
        (mark, log_mark)
    }

    /// Restore the narrowings the closure body widened, and log the variables running it may assign.
    /// Function literals created in the body and not consumed by a call there are returned or
    /// stored by it, so they outlive it.
    pub(crate) fn leave_closure(&mut self, (mark, log_mark): (usize, usize), assigned: HashSet<usize>) {
        self.env.undo_to(mark);
        self.sweep_closure_log(log_mark);
        if let Some(parent) = self.frame_assigned.last_mut() {
            parent.extend(assigned.iter().copied());
        }
        if !assigned.is_empty() {
            self.closure_log.push(assigned);
        }
    }

    /// After a statement: function literals that were neither called nor handed to a call (bound
    /// to a name, stored, returned) stay reachable, so later calls may run them.
    pub(crate) fn sweep_closure_log(&mut self, mark: usize) {
        for set in self.closure_log.drain(mark..).collect::<Vec<_>>() {
            self.escaped_assigned.extend(set);
        }
    }

    /// Effects of a finished call on narrowings. `callee` is the called name when it is a plain
    /// identifier or method name, `args` the typed arguments; `log_mark` is `closure_log.len()`
    /// from before the call's operands were checked.
    pub(crate) fn note_call(&mut self, callee: Option<&str>, args: &[Type], result: &Type, log_mark: usize) {
        let result_holds_function = self.mentions_function(result, 4);
        let passed: Vec<HashSet<usize>> = self.closure_log.drain(log_mark..).collect();
        let sync = callee.is_some_and(|c| {
            self.import_origins.get(c).is_some_and(|(m, n)| listed(NON_RETAINING, m, n))
        });
        let store_only = callee.is_some_and(|c| self.import_origins.get(c).is_some_and(|(m, n)| listed(STORE_ONLY, m, n)));
        let retains = !sync || result_holds_function || args.iter().any(|t| self.mentions_stream(t));
        let mut kill: HashSet<usize> = HashSet::new();
        for set in passed {
            if !store_only {
                kill.extend(set.iter().copied());
            }
            if retains {
                self.escaped_assigned.extend(set);
            }
        }
        let std_without_callbacks = callee.is_some_and(|c| {
            self.import_origins.get(c).is_some_and(|(m, _)| m.starts_with("std/"))
        }) && !args.iter().any(|t| self.mentions_function(t, 4) || self.mentions_stream(t));
        let runs_escaped = !store_only && !std_without_callbacks && (!sync || args.iter().any(|t| self.mentions_function(t, 4)));
        if runs_escaped {
            kill.extend(self.escaped_assigned.iter().copied());
        }
        if !kill.is_empty() {
            self.env.widen_slots(kill.iter());
            for s in kill {
                self.note_assigned_in_frames(s);
            }
        }
    }

    /// `note_call` for the typed result of checking a call expression.
    pub(crate) fn note_typed_call(&mut self, callee: Option<&str>, result: &Result<crate::typed_ir::TypedExpr, lin_common::Diagnostic>, log_mark: usize) {
        // The right operand of `&&`/`||` calling a function that writes nothing assigns no variable.
        if self.condition_operands > 0 && self.closure_log.len() == log_mark {
            if let Ok(crate::typed_ir::TypedExpr::Call { func, .. }) = result {
                if matches!(func.as_ref(), crate::typed_ir::TypedExpr::LocalGet { slot, .. } if self.write_free_slots.contains(slot)) {
                    return;
                }
            }
        }
        let (arg_tys, result_ty): (Vec<Type>, Type) = match result {
            Ok(e @ crate::typed_ir::TypedExpr::Call { args, .. }) => (args.iter().map(|a| a.ty()).collect(), e.ty()),
            _ => (Vec::new(), Type::TypeVar(0)),
        };
        self.note_call(callee, &arg_tys, &result_ty, log_mark);
    }

    pub(crate) fn mentions_stream(&self, ty: &Type) -> bool {
        matches!(ty, Type::Stream(_)) || matches!(ty, Type::Union(ms) if ms.iter().any(|m| self.mentions_stream(m)))
    }

    /// Whether a value of `ty` can hold a function (so passing it may hand over a closure).
    pub(crate) fn mentions_function(&self, ty: &Type, fuel: u8) -> bool {
        if fuel == 0 {
            return true;
        }
        match ty {
            Type::Function { .. } | Type::TypeVar(_) => true,
            Type::Array(t) | Type::Iterator(t) | Type::Stream(t) | Type::Promise(t) | Type::Shared(t) => self.mentions_function(t, fuel - 1),
            Type::FixedArray(ts) | Type::Union(ts) => ts.iter().any(|t| self.mentions_function(t, fuel - 1)),
            Type::Map { value, .. } => self.mentions_function(value, fuel - 1),
            Type::Object { fields, .. } => fields.values().any(|t| self.mentions_function(t, fuel - 1)),
            Type::Named(_) => self.resolve_named_body(ty).is_some_and(|b| self.mentions_function(&b, fuel - 1)),
            _ => false,
        }
    }

    /// The identifier or method name a call goes through, if it is a plain one.
    pub(crate) fn callee_name(func: &Expr) -> Option<&str> {
        match func {
            Expr::Ident(n, _) => Some(n.as_str()),
            _ => None,
        }
    }
}
