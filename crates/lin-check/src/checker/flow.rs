//! Flow facts about `var` narrowing: what a conditionally-run region, a call or a closure does to
//! the narrowings that are in force around it.
//!
//! A narrowing is a shadow binding (`TypeEnv::define_narrowed`). Anything that may change the
//! variable widens the shadows back to the declared type in place (`TypeEnv::widen_slot`), and the
//! undo log lets a region that runs only sometimes (`in_branch`) leave its siblings the facts they
//! started with while handing the join the variables it changed.

use std::collections::HashSet;

use lin_parse::ast::Expr;

use super::Checker;
use crate::types::Type;

/// Modules whose functions run a callback to completion before returning (for a `Stream`
/// receiver they build a lazy pipeline instead, which `call_retains_callbacks` accounts for).
const SYNC_CALLBACK_MODULES: &[&str] = &["std/iter", "std/array", "std/object", "std/string", "std/number", "std/io"];

impl Checker {
    /// Check a conditionally-run region with `f`. Whatever it widens is undone for the next
    /// sibling and added to `kills`; the caller widens `kills` once every sibling is checked.
    pub(crate) fn in_branch<R>(&mut self, kills: &mut HashSet<usize>, f: impl FnOnce(&mut Self) -> R) -> R {
        let mark = self.env.flow_mark();
        let depth = self.env.scope_depth();
        let r = f(self);
        kills.extend(self.env.end_branch(mark, depth));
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
    pub(crate) fn enter_closure(&mut self, start: u32) -> usize {
        let mark = self.env.flow_mark();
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
        mark
    }

    /// Restore the narrowings the closure body widened, and log the variables running it may assign.
    pub(crate) fn leave_closure(&mut self, mark: usize, assigned: HashSet<usize>) {
        self.env.undo_to(mark);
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
    pub(crate) fn note_call(&mut self, callee: Option<&str>, args: &[Type], log_mark: usize) {
        let passed: Vec<HashSet<usize>> = self.closure_log.drain(log_mark..).collect();
        let sync = callee.is_some_and(|c| {
            self.import_origins.get(c).is_some_and(|(m, _)| SYNC_CALLBACK_MODULES.contains(&m.as_str()))
        });
        let retains = !sync || args.iter().any(|t| self.mentions_stream(t));
        let mut kill: HashSet<usize> = HashSet::new();
        for set in passed {
            kill.extend(set.iter().copied());
            if retains {
                self.escaped_assigned.extend(set);
            }
        }
        let runs_escaped = !sync || args.iter().any(|t| self.mentions_function(t, 4));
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
        let arg_tys: Vec<Type> = match result {
            Ok(crate::typed_ir::TypedExpr::Call { args, .. }) => args.iter().map(|a| a.ty()).collect(),
            _ => Vec::new(),
        };
        self.note_call(callee, &arg_tys, log_mark);
    }

    fn mentions_stream(&self, ty: &Type) -> bool {
        matches!(ty, Type::Stream(_)) || matches!(ty, Type::Union(ms) if ms.iter().any(|m| self.mentions_stream(m)))
    }

    /// Whether a value of `ty` can hold a function (so passing it may hand over a closure).
    fn mentions_function(&self, ty: &Type, fuel: u8) -> bool {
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
