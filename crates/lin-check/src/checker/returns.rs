//! `return` (spec §14.3).
//!
//! A function body that is an indented block (or an inline multi-statement body) yields a value
//! only through `return`. Each such function has a [`RetFrame`] collecting the types its `return`s
//! produce. A `return` in tail position (the last statement, or the tail of an `if`/`match` that
//! is the last statement) is simply its value, so the usual tail shapes check, infer and lower
//! exactly like an expression body. Any other `return` becomes a [`TypedExpr::Return`] of type
//! `Never`: it drops out of the `if`/`match` joins around it, and lowering turns it into a jump
//! to the function's single exit.

use lin_common::{Diagnostic, Span};
use lin_parse::ast::{Expr, MatchArm, Stmt};

use super::expr::{place_path_mentions, NarrowPlace, NarrowTest};
use super::Checker;
use crate::typed_ir::*;
use crate::types::Type;

#[derive(Clone)]
pub(crate) struct RetFrame {
    /// The written (or annotation-fixed) return type: every `return` is checked against it.
    pub declared: Option<Type>,
    /// A concrete return type the calling context expects, used as the check target when nothing is
    /// declared.
    pub hint: Option<Type>,
    /// Types of the `return`s that are not in tail position.
    pub returned: Vec<Type>,
    /// A body of more than one statement: anything in tail position that is not a `return` is
    /// discarded.
    pub block_body: bool,
    /// Where a "missing `return`" error is reported.
    pub end_span: Span,
    /// The function was checked against an expected function type (a callback argument or an
    /// annotated binding).
    pub in_context: bool,
    pub literals: Option<super::literal_tails::LiteralTails>,
    /// The result type a lambda's caller fixes, for [`Checker::widen_literal_result`].
    pub result_numbers: Option<Type>,
}

impl Checker {
    /// True when the innermost function reads its final expression as a discarded statement.
    fn in_discarding_tail(&self) -> bool {
        self.in_tail_position && self.discard_tail
    }

    /// Forms that decide for themselves how a tail position is used: `return`, and the control
    /// forms whose branches are tail positions in turn.
    fn is_tail_container(expr: &Expr) -> bool {
        matches!(expr, Expr::Return(..) | Expr::If { .. } | Expr::Match { .. } | Expr::Block(..))
    }

    /// The body's last statement: where code that falls off the end is reported.
    pub(crate) fn body_end_span(body: &Expr) -> Span {
        if let Expr::Block(stmts, tail, block_span, _) = body {
            if matches!(**tail, Expr::NullLit(s) if s == *block_span) {
                if let Some(last) = stmts.last() {
                    return last.span();
                }
            }
            return tail.span();
        }
        body.span()
    }

    /// Whether `body` has more than one statement: its value then comes only from `return`. A body
    /// that is a single expression, however it is laid out, yields that expression's value.
    pub(crate) fn is_block_body(&self, body: &Expr) -> bool {
        let Expr::Block(stmts, tail, block_span, _) = body else { return false };
        let single_expression = stmts.is_empty() && !matches!(**tail, Expr::NullLit(s) if s == *block_span);
        !single_expression && !(self.legacy_block_tail && !lin_parse::return_check::stmt_ret(body))
    }

    /// Materialise the empty arrays of every value that leaves the function (each `return` value
    /// and each tail leaf) in the function's result type, as an `if`/`match` join does for its
    /// branches.
    pub(crate) fn adopt_result_values(&self, body: &mut TypedExpr, result: &Type) -> Result<(), Diagnostic> {
        let mut err = None;
        let mut adopt = |v: &mut TypedExpr| {
            if err.is_some() {
                return;
            }
            let taken = std::mem::replace(v, TypedExpr::NullLit(v.span()));
            match self.adopt_joined_type(taken.clone(), result) {
                Ok(t) => *v = t,
                Err(e) => {
                    *v = taken;
                    err = Some(e);
                }
            }
        };
        crate::typed_ir::for_each_return_mut(body, &mut |v| adopt(v));
        fn leaves(e: &mut TypedExpr, f: &mut dyn FnMut(&mut TypedExpr)) {
            match e {
                TypedExpr::Return { .. } => {}
                TypedExpr::Block { expr, .. } => leaves(expr, f),
                TypedExpr::If { then_br, else_br, .. } => {
                    leaves(then_br, f);
                    leaves(else_br, f);
                }
                TypedExpr::Match { arms, .. } => arms.iter_mut().for_each(|a| leaves(&mut a.body, f)),
                other => f(other),
            }
        }
        leaves(body, &mut adopt);
        err.map_or(Ok(()), Err)
    }

    /// Record the function's result type on its body, so a body lowered inline (without its
    /// `Function` node) knows what its `return`s produce.
    pub(crate) fn set_body_ty(body: &mut TypedExpr, ty: &Type) {
        if let TypedExpr::Block { ty: block_ty, .. } = body {
            *block_ty = ty.clone();
            return;
        }
        let span = body.span();
        let inner = std::mem::replace(body, TypedExpr::NullLit(span));
        *body = TypedExpr::Block { stmts: Vec::new(), expr: Box::new(inner), ty: ty.clone(), span };
    }

    pub(crate) fn push_ret_frame(&mut self, declared: Option<Type>, hint: Option<Type>, block_body: bool, end_span: Span, in_context: bool) {
        self.ret_frames.push(RetFrame { declared, hint, returned: Vec::new(), block_body, end_span, in_context, literals: None, result_numbers: None });
    }

    pub(crate) fn pop_ret_frame(&mut self) -> Option<RetFrame> {
        self.ret_frames.pop()
    }

    /// A tail leaf of a block body that is not a `return`: its value is discarded and the body
    /// falls off its end with `Null`. `None` when `expr` is not such a leaf.
    pub(crate) fn discard_tail_leaf(&mut self, expr: &Expr) -> Option<Result<TypedExpr, Diagnostic>> {
        if !self.in_discarding_tail() || Self::is_tail_container(expr) {
            return None;
        }
        Some(self.discarded_leaf(expr))
    }

    fn discarded_leaf(&mut self, expr: &Expr) -> Result<TypedExpr, Diagnostic> {
        let span = expr.span();
        if let Some(missing) = self.missing_return() {
            return Err(missing);
        }
        if let Expr::NullLit(s) = expr {
            return Ok(TypedExpr::NullLit(*s));
        }
        let saved = self.in_tail_position;
        self.in_tail_position = false;
        self.statement_call = matches!(expr, Expr::Call { .. } | Expr::DotCall { .. });
        let typed = self.infer_expr(expr);
        self.in_tail_position = saved;
        let typed = typed?;
        if let Some(frame) = self.ret_frames.last().filter(|f| f.declared.is_none()) {
            let in_context = frame.in_context;
            if Self::probably_forgotten_return(expr, &typed.ty(), in_context) {
                self.diagnostics.push(Self::discarded_value_warning(span, &typed.ty()));
            } else if in_context && Self::probably_forgotten_return(expr, &typed.ty(), false) {
                // A callback's last call: whether its value was wanted is for the caller to say.
                self.discarded_results.push((span, typed.ty()));
            }
        }
        Ok(TypedExpr::Block {
            stmts: vec![TypedStmt::Expr(typed)],
            expr: Box::new(TypedExpr::NullLit(Span::new(span.file_id, span.end, span.end))),
            ty: Type::Null,
            span,
        })
    }

    fn discarded_value_warning(span: Span, ty: &Type) -> Diagnostic {
        Diagnostic::warning(span, format!("this value of type `{ty}` is discarded: the function falls off its end and returns `Null`"))
            .with_help("a body of several statements returns only through `return`; add `return` in front of it if the value is the result")
    }

    /// Settle the callbacks' discarded final calls recorded since `from`, now that the call taking
    /// them is typed. A list or map of nothing but `Null` that is put to use shows their values were
    /// wanted.
    pub(crate) fn settle_discarded_results(&mut self, from: usize, result: &Type, is_statement: bool) {
        if self.discarded_results.len() <= from {
            return;
        }
        let nulls = matches!(result, Type::Array(t) | Type::Map { value: t, .. } if **t == Type::Null);
        for (span, ty) in self.discarded_results.split_off(from) {
            if nulls && !is_statement && !self.diagnostics.iter().any(|d| d.span == span) {
                self.diagnostics.push(Self::discarded_value_warning(span, &ty));
            }
        }
    }

    /// A discarded final expression that computes a value, or calls something and ignores its
    /// result. Assignments are evaluated for their effect, so a body that ends in one is ordinary.
    fn probably_forgotten_return(expr: &Expr, ty: &Type, in_context: bool) -> bool {
        if matches!(ty, Type::Null | Type::Never) {
            return false;
        }
        match expr {
            Expr::Assign { .. } | Expr::IndexAssign { .. } => false,
            // A callback argument may end in a call made for its effect (`.for(x => …; log(x))`); a
            // function bound to a name has no such caller to ignore its result.
            Expr::Call { .. } | Expr::DotCall { .. } => !in_context,
            Expr::BinaryOp { .. }
            | Expr::UnaryOp { .. }
            | Expr::Coalesce { .. }
            | Expr::Ident(..)
            | Expr::IntLit(..)
            | Expr::FloatLit(..)
            | Expr::StringLit(..)
            | Expr::StringInterp(..)
            | Expr::BoolLit(..)
            | Expr::Array(..)
            | Expr::Object(..)
            | Expr::Index { .. }
            | Expr::Function { .. } => true,
            _ => false,
        }
    }

    /// The error for a function with a declared return type that excludes `Null` when its end can
    /// be reached.
    fn missing_return(&self) -> Option<Diagnostic> {
        let frame = self.ret_frames.last()?;
        let declared = frame.declared.as_ref()?;
        if self.types_compatible(&Type::Null, declared) {
            return None;
        }
        Some(
            Diagnostic::error(
                frame.end_span,
                format!("missing `return`: this function can reach the end of its body without returning a `{declared}`"),
            )
            .with_help(
                "a body of several statements returns only through `return`; falling off the end yields `Null`. \
                 Add `return <value>`, e.g. put `return` in front of the last expression",
            ),
        )
    }

    /// `return [value]`. In tail position it is the value itself; elsewhere a `Never`-typed
    /// [`TypedExpr::Return`] whose value type is recorded for the function's result type.
    pub(crate) fn check_return(
        &mut self,
        value: Option<&Expr>,
        span: Span,
        expected: Option<&Type>,
    ) -> Result<TypedExpr, Diagnostic> {
        let Some(frame) = self.ret_frames.last() else {
            return Err(Diagnostic::error(span, "`return` is not valid here"));
        };
        let discards = matches!(frame.declared, Some(Type::Null));
        let frame_declared = frame.declared.clone();
        let tail = self.in_discarding_tail() || (self.in_tail_position && !frame.block_body);
        // Outside the function's tail the expectation belongs to the enclosing initialiser or
        // operand, not to the value this `return` hands to the function.
        let expected = if tail { expected } else { None };
        let target = if discards {
            None
        } else {
            expected.cloned().or_else(|| frame.declared.clone()).or_else(|| frame.hint.clone())
        };
        let saved_discard = std::mem::replace(&mut self.discard_tail, false);
        let saved_tail = self.in_tail_position;
        // After a `return` nothing else runs in this frame, so a self call in its value is a tail call.
        self.in_tail_position = self.current_function.is_some() || tail;
        // A target that is only the caller's hint (no written return type) is advisory: a value
        // that does not fit it is inferred bottom-up, as a lambda's tail is.
        let advisory = expected.is_none() && !discards && self.ret_frames.last().is_some_and(|f| f.declared.is_none());
        let outer_guess = self.guessed_expectation;
        self.guessed_expectation &= expected.is_some() || frame_declared.is_none();
        let typed = match (value, &target) {
            (None, Some(t)) => self.check_expr(&Expr::NullLit(span), t),
            (None, None) => Ok(TypedExpr::NullLit(span)),
            (Some(v), Some(t)) if advisory => {
                let snap = self.checker_state_snapshot();
                match self.check_expr(v, t) {
                    Ok(t) => Ok(t),
                    Err(_) => {
                        self.restore_checker_state(snap);
                        self.infer_expr(v)
                    }
                }
            }
            (Some(v), Some(t)) => self.check_expr(v, t),
            (Some(v), None) => self.infer_expr(v),
        };
        // Before the tail flags are restored: a second typing of the value must not discard it.
        let typed = typed.map(|typed| match self.ret_frames.last().and_then(|f| f.result_numbers.clone()) {
            Some(expected) => {
                let typed = self.widen_to_expected(typed, &expected);
                match value {
                    Some(value) => self.check_result_of_other_literals(typed, value, &expected, value.span()),
                    None => typed,
                }
            }
            None => typed,
        });
        self.guessed_expectation = outer_guess;
        self.in_tail_position = saved_tail;
        self.discard_tail = saved_discard;
        let mut typed = typed?;
        if discards && value.is_some() && !matches!(typed.ty(), Type::Null | Type::Never) {
            // A `: Null` function's result is unit: the returned value is evaluated and dropped.
            let at = Span::new(span.file_id, span.end, span.end);
            typed = TypedExpr::Block {
                stmts: vec![TypedStmt::Expr(typed)],
                expr: Box::new(TypedExpr::NullLit(at)),
                ty: Type::Null,
                span,
            };
        }
        if let Some(declared) = self.ret_frames.last().and_then(|f| f.declared.as_ref()) {
            if crate::compat::hidden_leaf_id(declared).is_some() && (crate::compat::mentions_hidden_join(&typed.ty()) || typed.ty().is_any_val()) {
                return Err(Diagnostic::error(typed.span(), "cannot return a dynamically typed or newly built container as the caller's record container"));
            }
        }
        if let (Some(value), Some(declared)) = (value, self.ret_frames.last().and_then(|f| f.declared.clone())) {
            self.note_generic_tails(value, &declared);
        }
        if tail {
            return Ok(typed);
        }
        let typed = match self.ret_frames.last().and_then(|f| f.declared.clone().or_else(|| f.hint.clone())) {
            Some(d) => self.widen_to_expected(typed, &d),
            _ => typed,
        };
        let ty = typed.ty();
        if let Some(frame) = self.ret_frames.last_mut() {
            frame.returned.push(ty);
        }
        Ok(TypedExpr::Return { value: Box::new(typed), span })
    }

    /// The result type of a function whose body has type `tail_ty` and whose non-tail `return`s
    /// produced `returned`.
    pub(crate) fn join_returned(&self, tail_ty: Type, returned: &[Type], span: Span) -> Result<Type, Diagnostic> {
        let mut all: Vec<Type> = returned.to_vec();
        if !matches!(tail_ty, Type::Never) {
            all.push(tail_ty.clone());
        }
        self.reject_function_branch_crossing(&all, span)?;
        let mut acc = tail_ty;
        for t in returned {
            acc = self.join_branch_types(acc, t.clone());
        }
        Ok(acc)
    }

    /// Whether control can never continue past `expr`: it is a `return`, or every path through it is.
    pub(crate) fn diverges(expr: &TypedExpr) -> bool {
        match expr {
            TypedExpr::Return { .. } => true,
            TypedExpr::If { then_br, else_br, .. } => Self::diverges(then_br) && Self::diverges(else_br),
            TypedExpr::Match { arms, .. } => !arms.is_empty() && arms.iter().all(|a| Self::diverges(&a.body)),
            TypedExpr::Block { stmts, expr, .. } => {
                stmts.iter().any(|s| matches!(s, TypedStmt::Expr(e) if Self::diverges(e))) || Self::diverges(expr)
            }
            _ => false,
        }
    }

    /// After checking `stmt` (now `typed`, the last entry of the block), apply what a diverging
    /// branch teaches about the rest of the block: `if c then return …` leaves `c` false, so the
    /// narrowing of the else side holds from here on.
    pub(crate) fn narrow_after_diverging(&mut self, stmt: &Stmt, typed: &TypedStmt) {
        let (Stmt::Expr(ast), TypedStmt::Expr(t)) = (stmt, typed) else { return };
        match (ast, t) {
            (Expr::If { condition, then_branch, else_branch, .. }, TypedExpr::If { then_br, else_br, .. }) => {
                let (then_div, else_div) = (Self::diverges(then_br), Self::diverges(else_br));
                if then_div == else_div {
                    return;
                }
                                let facts = self.compound_condition_narrowings(condition);
                let facts: Vec<_> = facts.into_iter().filter(|f| !self.fact_invalidated_by(f)).collect();
                self.apply_narrowings_list(&facts, else_div);
            }
            (Expr::Match { scrutinee, arms, .. }, TypedExpr::Match { scrutinee: ts, arms: typed_arms, .. }) => {
                self.narrow_after_diverging_match(scrutinee, arms, &ts.ty(), typed_arms);
            }
            _ => {}
        }
    }

    fn narrow_after_diverging_match(&mut self, scrutinee: &Expr, arms: &[MatchArm], scrutinee_ty: &Type, typed: &[TypedMatchArm]) {
        let Expr::Ident(name, _) = scrutinee else { return };
        if self.env.lookup(name).is_some_and(|i| self.survivor_kills.contains(&i.slot)) {
            return;
        }
        let mut narrowed: Option<Type> = None;
        // Types the earlier arms that do not diverge (or may not match, being guarded) let through.
        let mut leaks: Vec<Type> = Vec::new();
        for (arm, t) in arms.iter().zip(typed) {
            let base = narrowed.as_ref().unwrap_or(scrutinee_ty).clone();
            let Some(excluded) = self.arm_excluded_type(arm, &base) else {
                if arm.guard.is_none() && Self::diverges(&t.body) {
                    continue;
                }
                break;
            };
            if arm.guard.is_some() || !Self::diverges(&t.body) {
                leaks.push(excluded);
                continue;
            }
            if leaks.iter().any(|l| self.types_compatible(l, &excluded) || self.types_compatible(&excluded, l)) {
                continue;
            }
            if let Some(next) = base.without_variant(&excluded) {
                narrowed = Some(next);
            }
        }
        let Some(narrowed) = narrowed else { return };
        if let Some(info) = self.env.lookup(name) {
            let (slot, mutable) = (info.slot, info.mutable);
            let declared = info.declared_ty.clone().unwrap_or_else(|| info.ty.clone());
            self.env.define_narrowed(name.clone(), narrowed, slot, mutable, declared);
        }
    }

    /// Whether the surviving branch of a diverging `if` may have changed what `fact` states: a plain
    /// variable when the flow analysis widened it there, a place inside it (an index read) when the
    /// branch wrote to a variable the place's path mentions or made a call.
    fn fact_invalidated_by(&self, fact: &NarrowTest) -> bool {
        match &fact.place {
            NarrowPlace::Ident(_) => {
                self.env.lookup(fact.root_name()).is_some_and(|i| self.survivor_kills.contains(&i.slot))
            }
            NarrowPlace::Index(path) => self.survivor_events.iter().any(|ev| match ev {
                None => true,
                Some(name) => place_path_mentions(path, name),
            }),
        }
    }

    /// Whether any of `exprs` assigns to `name` (or to a place rooted at it), directly or inside a
    /// nested function.
    fn assigned_in<'a>(&self, exprs: impl Iterator<Item = &'a Expr>, name: &str) -> bool {
        fn walk(e: &Expr, name: &str) -> bool {
            let hit = match e {
                Expr::Assign { target, .. } => target == name,
                Expr::IndexAssign { object, .. } => {
                    let mut root = &**object;
                    loop {
                        match root {
                            Expr::Index { object, .. } => root = object,
                            Expr::Ident(n, _) => break n == name,
                            _ => break false,
                        }
                    }
                }
                _ => false,
            };
            if hit {
                return true;
            }
            let mut found = false;
            lin_parse::return_check::for_each_child(e, &mut |c| {
                if !found && walk(c, name) {
                    found = true;
                }
            });
            found
        }
        exprs.into_iter().any(|e| walk(e, name))
    }

    /// Check one statement of a block, then apply what it teaches about the rest: code after a
    /// diverging statement is unreachable (reported once), and a diverging `if`/`match` branch
    /// narrows what follows.
    pub(crate) fn check_stmt_and_flow(
        &mut self,
        stmt: &Stmt,
        out: &mut Vec<TypedStmt>,
        diverged: &mut bool,
    ) -> Result<(), Diagnostic> {
        if *diverged {
            if !matches!(stmt, Stmt::Expr(Expr::NullLit(..))) {
                self.warn_unreachable(stmt.span());
            }
            return self.check_stmt_into(stmt, out);
        }
        let before = out.len();
        self.check_stmt_into(stmt, out)?;
        if let Some(typed) = out.get(before) {
            self.narrow_after_diverging(stmt, typed);
            *diverged = matches!(typed, TypedStmt::Expr(e) if Self::diverges(e));
        }
        Ok(())
    }

    /// Report the final expression of a block as unreachable, unless it is the synthesised
    /// `Null` of a block that ends in a `val`/`var`.
    pub(crate) fn warn_unreachable_tail(&mut self, tail: &Expr) {
        if !matches!(tail, Expr::NullLit(..)) {
            self.warn_unreachable(tail.span());
        }
    }

    pub(crate) fn warn_unreachable(&mut self, span: Span) {
        self.diagnostics.push(
            Diagnostic::warning(span, "unreachable code: control never gets here")
                .with_help("every path before this statement has already returned"),
        );
    }
}
