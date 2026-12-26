use lin_common::{Diagnostic, Span};
use lin_parse::ast::{BinOp, Expr, UnaryOp};

use super::Checker;
use super::helpers::integer_range;
use crate::typed_ir::*;
use crate::types::Type;
use crate::widen::widen_numeric;

impl Checker {
    /// If `cand` is a *suffixless* integer literal and `other` has a concrete integer type T,
    /// re-type `cand` to T (spec §21). Errors if the literal value doesn't fit T's range.
    /// `op_span` is used for the error location. No-op when `cand` isn't an `IntLit`, was
    /// explicitly suffixed (`cand_suffixed`), or `other` isn't a concrete integer type.
    ///
    /// The suffix guard is load-bearing. A literal whose width was chosen EXPLICITLY (e.g.
    /// `1000003i64`) must NOT be re-typed to match the other operand — otherwise `x * 1000003i64`
    /// with `x: Int32` re-types the `i64` literal DOWN to Int32, the multiply overflows at Int32,
    /// and only the result is widened to Int64 (a silent overflow). A suffixless literal still
    /// adopts the operand's (possibly narrower) width, e.g. `a + 5` with `a: UInt8` (spec §21).
    pub(crate) fn retype_literal_operand(
        &mut self,
        cand: &mut TypedExpr,
        other: &TypedExpr,
        cand_suffixed: bool,
        other_suffixed: bool,
        op_span: Span,
    ) -> Result<(), Diagnostic> {
        if cand_suffixed {
            return Ok(());
        }
        if let TypedExpr::IntLit(v, _cur_ty, lit_span) = cand {
            let target = other.ty();
            // Against a `Number` type parameter the literal takes the parameter's type, so each
            // instantiation types it as the concrete program would (`n + 1` wraps at `UInt8`).
            if matches!(target, Type::TypeVar(id) if self.numeric_tvs.contains(&id)) {
                *cand = TypedExpr::IntLit(*v, target, *lit_span);
                return Ok(());
            }
            // Only re-type against a concrete integer width (not Int32-default unless the
            // other side genuinely is Int32; widening to the same width is harmless).
            if let Some((lo, hi)) = integer_range(&target) {
                let (v, lit_span) = (*v, *lit_span);
                if (v as i128) < lo || (v as i128) > hi {
                    // Literal-vs-literal (`5000000000 + 1`): the other side is just a default-typed
                    // literal, not a genuine width constraint. Keep this literal at its own (wider)
                    // inferred type; the OTHER literal then adopts it (and ADR-019 widens to the
                    // expected type). Only a non-literal operand of a too-narrow type is an error.
                    if !other_suffixed && matches!(other, TypedExpr::IntLit(..)) {
                        return Ok(());
                    }
                    let _ = op_span;
                    return Err(Diagnostic::error(
                        lit_span,
                        format!("literal {} is out of range for type {} ({} to {})", v, target, lo, hi),
                    ));
                }
                *cand = TypedExpr::IntLit(v, target, lit_span);
            }
        }
        Ok(())
    }

    /// Contextual integer widening (ADR-019, spec §21). `typed` is being checked against the integer
    /// `target`. Every integer arithmetic node (`+ - * / %`, incl. the `0 - x` unary-negation form)
    /// whose result type is narrower than `target` (or unsigned where `target` is signed) is
    /// recomputed IN `target`: its operands are widened first. The rewrite recurses through nested
    /// arithmetic (also below a node that already has the target type, e.g. `153 * month + day`
    /// with `day: Int64`), through block tails, `if` branches and `match` arm bodies, and through a
    /// `Coerce` the checker already wrapped around a narrow subtree. A narrow target type keeps
    /// wraparound (`val c: UInt8 = a - b`); a node whose operands do not all widen losslessly into
    /// `target` is left untouched.
    pub fn widen_arith_to(typed: TypedExpr, target: &Type) -> TypedExpr {
        if !target.is_integer() {
            return typed;
        }
        Self::widen_go(typed, target)
    }

    /// Lossless integer widening `from` -> `to` (same signedness and no narrower, or unsigned into a
    /// strictly wider signed type).
    fn int_widens_into(from: &Type, to: &Type) -> bool {
        let (Some(fw), Some(tw)) = (from.bit_width(), to.bit_width()) else { return false };
        from.is_integer()
            && to.is_integer()
            && if from.is_signed() == to.is_signed() { fw <= tw } else { !from.is_signed() && fw < tw }
    }

    fn is_arith(t: &TypedExpr) -> bool {
        matches!(t, TypedExpr::BinaryOp { op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod, result_type, .. } if result_type.is_integer())
    }

    fn coerce_to(t: TypedExpr, target: &Type) -> TypedExpr {
        let from = t.ty();
        if &from == target {
            t
        } else {
            TypedExpr::Coerce { span: t.span(), from, to: target.clone(), expr: Box::new(t) }
        }
    }

    fn rewrite_operand(t: TypedExpr, target: &Type) -> TypedExpr {
        match t {
            TypedExpr::IntLit(v, _, s) => TypedExpr::IntLit(v, target.clone(), s),
            other => Self::coerce_to(other, target),
        }
    }

    fn widen_go(t: TypedExpr, target: &Type) -> TypedExpr {
        match t {
            TypedExpr::Block { stmts, expr, span, ty } => {
                let e = Self::widen_go(*expr, target);
                let ty = if matches!(ty, Type::Never) { ty } else { e.ty() };
                TypedExpr::Block { stmts, ty, expr: Box::new(e), span }
            }
            TypedExpr::Coerce { expr, from, to, span } => {
                // A narrow subtree the checker already coerced: compute it in `target` when the
                // coercion's own target widens losslessly into it, else in the coercion's target
                // (and drop the now-redundant coercion). Unchanged when nothing was rewritten.
                if to.is_integer() && from.is_integer() && Self::is_arith(&expr) {
                    let tgt = if &to == target || Self::int_widens_into(&to, target) { target } else { &to };
                    let e = Self::widen_go((*expr).clone(), tgt);
                    if &e.ty() == tgt {
                        return e;
                    }
                }
                TypedExpr::Coerce { expr, from, to, span }
            }
            // `If` / `Match` / arithmetic: build the rewrite from CLONES and only commit it when it
            // is fully consistent; on fall-through the ORIGINAL node is returned untouched (never
            // rewritten children under the old `result_type`).
            TypedExpr::If { cond, then_br, else_br, result_type, span } => {
                if result_type.is_integer() {
                    let (tb, eb) = (Self::widen_go((*then_br).clone(), target), Self::widen_go((*else_br).clone(), target));
                    let ok = |e: &TypedExpr| e.ty().is_integer() && (&e.ty() == target || Self::int_widens_into(&e.ty(), target));
                    if ok(&tb) && ok(&eb) {
                        return TypedExpr::If {
                            cond,
                            then_br: Box::new(Self::coerce_to(tb, target)),
                            else_br: Box::new(Self::coerce_to(eb, target)),
                            result_type: target.clone(),
                            span,
                        };
                    }
                }
                TypedExpr::If { cond, then_br, else_br, result_type, span }
            }
            TypedExpr::Match { scrutinee, arms, result_type, span } => {
                if result_type.is_integer() {
                    let ok = |e: &TypedExpr| e.ty().is_integer() && (&e.ty() == target || Self::int_widens_into(&e.ty(), target));
                    let widened: Vec<TypedExpr> = arms.iter().map(|a| Self::widen_go(a.body.clone(), target)).collect();
                    if widened.iter().all(|b| ok(b)) {
                        let new_arms: Vec<TypedMatchArm> = arms
                            .iter()
                            .zip(widened)
                            .map(|(a, b)| TypedMatchArm {
                                pattern: a.pattern.clone(),
                                guard: a.guard.clone(),
                                body: Self::coerce_to(b, target),
                                span: a.span,
                            })
                            .collect();
                        return TypedExpr::Match { scrutinee, arms: new_arms, result_type: target.clone(), span };
                    }
                }
                TypedExpr::Match { scrutinee, arms, result_type, span }
            }
            TypedExpr::BinaryOp { left, op, right, result_type, span }
                if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod)
                    && result_type.is_integer() =>
            {
                // Widen the operands first (recursively), then, if every operand now fits the
                // target, compute the node IN the target. A root whose own type is already the
                // target (or even wider, from mixed-signedness folding, e.g. `Int32 + UInt8` ->
                // Int64) still propagates the target down to narrow arithmetic children.
                let (l, r) = (Self::widen_go((*left).clone(), target), Self::widen_go((*right).clone(), target));
                let fits = |e: &TypedExpr| {
                    let ty = e.ty();
                    ty.is_integer() && (&ty == target || Self::int_widens_into(&ty, target))
                };
                if fits(&l) && fits(&r) {
                    return TypedExpr::BinaryOp {
                        left: Box::new(Self::rewrite_operand(l, target)),
                        op,
                        right: Box::new(Self::rewrite_operand(r, target)),
                        result_type: target.clone(),
                        span,
                    };
                }
                TypedExpr::BinaryOp { left, op, right, result_type, span }
            }
            other => other,
        }
    }

    pub(crate) fn infer_binary_op(
        &mut self,
        left: &Expr,
        op: BinOp,
        right: &Expr,
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        // Binary operands are never in tail position.
        let prev_tail = std::mem::replace(&mut self.in_tail_position, false);
        let typed_left = self.infer_expr(left)?;
        // Flow-narrowing across short-circuit operators:
        //   `a && b`: right is only reached when `a` is TRUTHY — apply `a`'s "then" narrowing.
        //   `a || b`: right is only reached when `a` is FALSY  — apply `a`'s "else" narrowing.
        // Both mirror `infer_if`'s branch narrowing. `x != null && f(x)` and `x == null || f(x)`
        // must both type-check with `x` narrowed to non-Null inside the right operand.
        let typed_right = if matches!(op, BinOp::And | BinOp::Or) {
            // What holds along the whole `&&`/`||` chain before `right`, not only from the test just before.
            let chain = self.compound_condition_narrowings(left);
            let entering_then = matches!(op, BinOp::And);
            let mut kills = std::collections::HashSet::new();
            let before = self.index_narrowings.clone();
            let mut lost = Vec::new();
            let (r, right_facts) = self.on_path(&before, |this| this.in_branch(&mut kills, |this| {
                this.env.push_scope();
                this.apply_narrowings_list(&chain, entering_then);
                let held = this.held_facts(&chain, entering_then);
                let mark = this.env.flow_mark();
                this.condition_operands += 1;
                let r = this.infer_expr(right);
                this.condition_operands -= 1;
                if let Ok(typed) = &r {
                    lost = this.facts_lost(held, mark, typed);
                }
                this.env.pop_scope();
                r
            }));
            let r = r?;
            if lost.is_empty() {
                self.condition_lost.remove(&span);
            } else {
                self.condition_lost.insert(span, lost);
            }
            self.join_branches(&kills);
            // The right operand may not run.
            self.join_facts(before.clone(), &[before, right_facts]);
            r
        } else {
            self.infer_expr(right)?
        };
        self.in_tail_position = prev_tail;

        if matches!(op, BinOp::And | BinOp::Or) {
            let op_text = if matches!(op, BinOp::And) { "&&" } else { "||" };
            for (operand, ty) in [(left, typed_left.ty()), (right, typed_right.ty())] {
                if !is_logical_operand(&ty) {
                    return Err(Diagnostic::error(
                        operand.span(),
                        format!(
                            "`{op_text}` needs a `Boolean` (or `Boolean | Null`) operand, got `{ty}`. Lin has no truthiness for other types: test the value explicitly (`s != \"\"`, `n != 0`, `is String`)."
                        ),
                    ));
                }
            }
        }

        // An integer-literal type (a variable narrowed by `is 0`, or a `0 | 1` union) is usable wherever
        // its base integer type is: ordering, arithmetic and bitwise operands read at that base type.
        let (typed_left, typed_right) = if matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::And | BinOp::Or) {
            (typed_left, typed_right)
        } else {
            let widen = |t: TypedExpr| match t.ty().int_lit_storage() {
                Some(base) => Self::coerce_to(t, &base),
                None => t,
            };
            (widen(typed_left), widen(typed_right))
        };

        // Spec §21: a suffixless integer literal takes its context type. When one operand of
        // an arithmetic/bitwise op is a bare integer literal (typed Int32 by default) and the
        // OTHER operand has a concrete integer type T, re-type the literal at width T so both
        // sides share a width. This avoids a width mismatch between the checker's result type
        // and the value codegen produces. For shifts, only the LEFT operand drives the result
        // type, so we only re-type a literal LEFT against a concrete-int RIGHT.
        // An explicit numeric suffix (e.g. `1000003i64`) PINS the literal's type; such a
        // literal must never be re-typed to match the other operand (which could narrow it and
        // overflow). A suffixless literal still adopts the operand's width.
        let left_suffixed = matches!(left, Expr::IntLit(_, Some(_), _));
        let right_suffixed = matches!(right, Expr::IntLit(_, Some(_), _));
        let (mut typed_left, mut typed_right) = (typed_left, typed_right);
        match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod
            | BinOp::BAnd | BinOp::BOr | BinOp::BXor => {
                self.retype_literal_operand(&mut typed_left, &typed_right, left_suffixed, right_suffixed, span)?;
                self.retype_literal_operand(&mut typed_right, &typed_left, right_suffixed, left_suffixed, span)?;
            }
            BinOp::Shl | BinOp::Shr => {
                // Only the left operand's type matters for the result; retype a literal LEFT
                // against a concrete-int RIGHT. A literal RIGHT (shift count) stays Int32.
                self.retype_literal_operand(&mut typed_left, &typed_right, left_suffixed, right_suffixed, span)?;
            }
            _ => {}
        }

        let left_ty = typed_left.ty();
        let right_ty = typed_right.ty();

        // A `Number`-bounded generic TypeVar operand (ADR-008, reversed) drives an arithmetic op's
        // result type so it FLOWS THROUGH monomorphization: `x % 2` where `x: <T:numeric>` must yield
        // `T`, not the literal's Int32 — so the `$Float64` specialization lowers the op to a native
        // `frem`. The OTHER (literal) operand stays its own type; codegen widens an `Int32` literal
        // to the float family at the op (mixed int/float arith, incl. Mod). Comparisons yield Bool.
        let left_num_tv = matches!(left_ty, Type::TypeVar(id) if self.is_numeric_tv(id));
        let right_num_tv = matches!(right_ty, Type::TypeVar(id) if self.is_numeric_tv(id));

        // An UNBOUNDED type parameter of the generic body being checked (#508) supports no
        // arithmetic, bitwise or shift operator: the body must be valid for EVERY instantiation,
        // and `x + 1` is not valid for `T = String`. A `Number` bound (`numeric_tvs`) is what
        // licenses arithmetic. `==`/`!=` and the orderings (`<` …, which the stdlib's generic
        // `sort` relies on) are defined over every runtime value. `&&`/`||` are rejected too: they
        // need Boolean operands, and a `T` is not one for every instantiation.
        if !matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq) {
            for ty in [&left_ty, &right_ty] {
                if self.is_unbounded_rigid(ty) {
                    return Err(Self::unbounded_operand_error(op, ty, span));
                }
            }
        } else if matches!(op, BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq) {
            // An ordering is defined between two values of one type parameter (the stdlib's
            // generic `sort`), not between a `T` and some other type (`x < 1` for `T = String`).
            // `T` against `T | Null` (a map lookup `x < m["k"]`) is allowed, as the concrete
            // `Int32 < Int32 | Null` is: the Null member is the only other runtime kind.
            for (ty, other) in [(&left_ty, &right_ty), (&right_ty, &left_ty)] {
                if self.is_unbounded_rigid(ty)
                    && ty != other
                    && other.without_null().as_ref() != Some(ty)
                    && !other.is_any_val()
                {
                    return Err(Self::unbounded_operand_error(op, ty, span));
                }
            }
        }

        if matches!(op, BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq) {
            // §28.10: only numbers and strings are ordered, and the two operands must be of one of those kinds.
            let l = self.order_kind(&left_ty);
            let r = self.order_kind(&right_ty);
            let bad = |k: Option<OrderKind>| k.is_none();
            let mixed = matches!((l, r), (Some(OrderKind::Num), Some(OrderKind::Str)) | (Some(OrderKind::Str), Some(OrderKind::Num)));
            if bad(l) || bad(r) || mixed {
                let msg = if mixed {
                    format!("Cannot order {} against {}: `{:?}` compares two numbers or two strings (spec §28.10)", left_ty, right_ty, op)
                } else {
                    format!(
                        "Cannot apply operator {:?} to {} and {}: only numbers and strings are ordered (spec §28.10)",
                        op, left_ty, right_ty
                    )
                };
                return Err(Diagnostic::error(span, msg).with_help(
                    "compare a field of the value (`a[\"n\"] < b[\"n\"]`), or sort with `std/array`'s `sortBy`".to_string(),
                ));
            }
        }

        let result_type = match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                // A union with an `AnyVal` member (`AnyVal | Int32`, an `unwrapOr` over an `AnyVal`
                // receiver) is as dynamic as `AnyVal` itself (ADR-009).
                let has_any = |t: &Type| matches!(t, Type::TypeVar(_))
                    || matches!(t, Type::Union(ms) if ms.iter().any(|m| m.is_any_val()));
                let left_is_any = has_any(&left_ty);
                let right_is_any = has_any(&right_ty);
                if op == BinOp::Add && (left_ty.is_string_ish() || right_ty.is_string_ish()) {
                    return Err(Diagnostic::error(
                        span,
                        "String concatenation with + is not supported; use interpolation: \"${a}${b}\"".to_string(),
                    ));
                } else if left_num_tv || right_num_tv {
                    if left_num_tv { left_ty.clone() } else { right_ty.clone() }
                } else if left_ty.is_numeric() && right_ty.is_numeric() {
                    widen_numeric(&left_ty, &right_ty).unwrap_or(Type::Int32)
                } else if left_is_any || right_is_any {
                    // A DYNAMIC operand — an `AnyVal` wildcard or an unresolved/index-derived TypeVar
                    // (e.g. `obj["k"]`, whose runtime value may be Int, Float, or a missing-key
                    // Null). The result is dynamic `AnyVal`, NOT the concrete side: the runtime
                    // numeric family is unknown, and a missing-key Null must FAULT (not crash) at
                    // the op. Typing it `AnyVal` keeps the value boxed so IR lowering routes the op
                    // through the null-safe `lin_tagged_arith` runtime path (RAPTOR #5). (The
                    // genuine `Number`-bounded numeric TypeVar is handled by the `*_num_tv` arm
                    // above and stays native.)
                    Type::TypeVar(u32::MAX)
                } else {
                    let mut error = Diagnostic::error(
                        span,
                        format!(
                            "Cannot apply operator {:?} to {} and {}",
                            op, left_ty, right_ty
                        ),
                    );
                    error.help = self.operand_help([(left, &left_ty), (right, &right_ty)], op == BinOp::Add);
                    return Err(error);
                }
            }
            BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq => {
                Type::Bool
            }
            BinOp::And | BinOp::Or => Type::Bool,
            // Bitwise and/or/xor (§27.2): both operands must be integer; result is the
            // widened integer type. A float operand is a compile-time error.
            BinOp::BAnd | BinOp::BOr | BinOp::BXor => {
                let left_is_any = matches!(left_ty, Type::TypeVar(_));
                let right_is_any = matches!(right_ty, Type::TypeVar(_));
                if left_ty.is_float() {
                    return Err(Diagnostic::error(
                        span,
                        format!("bitwise operator {:?} requires integer operands, got {}", op, left_ty),
                    ));
                }
                if right_ty.is_float() {
                    return Err(Diagnostic::error(
                        span,
                        format!("bitwise operator {:?} requires integer operands, got {}", op, right_ty),
                    ));
                }
                if left_ty.is_integer() && right_ty.is_integer() {
                    widen_numeric(&left_ty, &right_ty).unwrap_or(Type::Int32)
                } else if left_is_any && right_is_any {
                    Type::Int32
                } else if left_is_any {
                    right_ty.clone()
                } else if right_is_any {
                    left_ty.clone()
                } else {
                    return Err(Diagnostic::error(
                        span,
                        format!(
                            "bitwise operator {:?} requires integer operands, got {} and {}",
                            op, left_ty, right_ty
                        ),
                    ));
                }
            }
            // Shifts (§27.2): left operand integer, right operand any integer; result is
            // the type of the left operand.
            BinOp::Shl | BinOp::Shr => {
                let left_is_any = matches!(left_ty, Type::TypeVar(_));
                let right_is_any = matches!(right_ty, Type::TypeVar(_));
                if left_ty.is_float() {
                    return Err(Diagnostic::error(
                        span,
                        format!("bitwise operator {:?} requires integer operands, got {}", op, left_ty),
                    ));
                }
                if right_ty.is_float() {
                    return Err(Diagnostic::error(
                        span,
                        format!("bitwise operator {:?} requires integer operands, got {}", op, right_ty),
                    ));
                }
                if !right_is_any && !right_ty.is_integer() {
                    return Err(Diagnostic::error(
                        span,
                        format!("bitwise operator {:?} requires integer operands, got {}", op, right_ty),
                    ));
                }
                if left_ty.is_integer() {
                    left_ty.clone()
                } else if left_is_any {
                    Type::Int32
                } else {
                    return Err(Diagnostic::error(
                        span,
                        format!("bitwise operator {:?} requires integer operands, got {}", op, left_ty),
                    ));
                }
            }
        };

        // A dynamic operand of a bitwise or shift operator is converted to the integer type the operation
        // computes in: the checked unbox faults on a non-integer instead of reading the box's bits.
        if matches!(
            op,
            BinOp::BAnd | BinOp::BOr | BinOp::BXor | BinOp::Shl | BinOp::Shr
        ) {
            if typed_left.ty().is_any_val() {
                typed_left = Self::coerce_to(typed_left, &result_type);
            }
            if typed_right.ty().is_any_val() {
                let target = if matches!(op, BinOp::Shl | BinOp::Shr) {
                    Type::Int32
                } else {
                    result_type.clone()
                };
                typed_right = Self::coerce_to(typed_right, &target);
            }
        }

        // Record the WHOLE binary expression's result type, spanning both operands. Only identifier
        // uses, method names and binder definition sites were recorded before, so a compound
        // expression had no type at any offset — which left the LSP unable to type a parenthesised
        // dot receiver like `(xs.length() / 2).`, since parentheses are transparent in the AST and
        // the only span that could carry the type is the operation's own. `span` itself covers just
        // the operator token (it is the diagnostic anchor), hence the reconstruction from the
        // operands. `tightest_span` prefers the narrowest match, so nested identifiers still win for
        // hover; the `None` def-span keeps these entries out of the references/rename lookups,
        // which require one.
        let full_span = Span::new(span.file_id, left.span().start, right.span().end);
        if full_span.end > full_span.start {
            self.span_type_map.push((full_span, result_type.to_string(), None));
        }

        Ok(TypedExpr::BinaryOp {
            left: Box::new(typed_left),
            op,
            right: Box::new(typed_right),
            result_type,
            span,
        })
    }

    /// True for a quantified type parameter of the generic function whose body is being checked
    /// that carries no `Number` bound (#508).
    fn is_unbounded_rigid(&self, ty: &Type) -> bool {
        matches!(ty, Type::TypeVar(id)
            if crate::compat::is_rigid_type_param(*id) && !self.numeric_tvs.contains(id))
    }

    fn unbounded_operand_error(op: BinOp, ty: &Type, span: Span) -> Diagnostic {
        let sym = match op {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Mod => "%",
            BinOp::BAnd => "&",
            BinOp::BOr => "|",
            BinOp::BXor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
            BinOp::Lt => "<",
            BinOp::LtEq => "<=",
            BinOp::Gt => ">",
            BinOp::GtEq => ">=",
            BinOp::And => "&&",
            BinOp::Or => "||",
            BinOp::Eq => "==",
            BinOp::NotEq => "!=",
        };
        Self::unbounded_operand_diag(sym, ty, span)
    }

    fn unbounded_operand_diag(op: &str, ty: &Type, span: Span) -> Diagnostic {
        let name = match ty {
            Type::TypeVar(id) => crate::compat::rigid_type_param_name(*id).unwrap_or_else(|| ty.to_string()),
            _ => ty.to_string(),
        };
        Diagnostic::error(
            span,
            format!("Cannot apply operator {op} to `{name}`, a type parameter of this generic function that can be any type"),
        )
        .with_help(format!(
            "a generic body must type-check for every instantiation; bound it (`Number` permits arithmetic: `(x: Number)`) or take a concrete type instead of `{name}`"
        ))
    }

    /// The ordering kind of an operand of `<`/`<=`/`>`/`>=` (§28.10): `Num`, `Str`, `Dyn` (a type the checker cannot
    /// resolve: a type variable, `AnyVal`, `Never`), looking through `Null` members (an absent value compares as the
    /// concrete type does). `None` when the type is not ordered (a Boolean, array, record, function, ...).
    fn order_kind(&self, ty: &Type) -> Option<OrderKind> {
        match ty {
            _ if ty.is_numeric() => Some(OrderKind::Num),
            Type::IntLit(_) => Some(OrderKind::Num),
            Type::Str | Type::StrLit(_) => Some(OrderKind::Str),
            Type::TypeVar(_) | Type::Never | Type::Null => Some(OrderKind::Dyn),
            Type::Union(ms) => {
                let mut kind = OrderKind::Dyn;
                for m in ms {
                    match self.order_kind(m)? {
                        OrderKind::Dyn => {}
                        k if kind == OrderKind::Dyn => kind = k,
                        k if k == kind => {}
                        _ => return None,
                    }
                }
                Some(kind)
            }
            Type::Named(..) => {
                let expanded = self.expand_named_aliases(ty);
                if &expanded == ty { Some(OrderKind::Dyn) } else { self.order_kind(&expanded) }
            }
            _ => None,
        }
    }

    // Unary `~` (bitwise not, §27.2): operand must be integer; result is the operand's type.
    pub(crate) fn infer_unary_op(
        &mut self,
        op: UnaryOp,
        operand: &Expr,
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        if op == UnaryOp::Neg {
            // A decimal above `i64::MAX` lexes as a `UInt64` bit pattern; negated, only `2^63` is an `Int64`.
            if let Expr::IntLit(v, Some(lin_common::NumSuffix::U64), _) = operand {
                if *v == i64::MIN {
                    return Ok(TypedExpr::IntLit(i64::MIN, Type::Int64, span));
                }
                if *v < 0 {
                    return Err(Diagnostic::error(span, format!("integer literal `-{}` does not fit in `Int64`", *v as u64)));
                }
            }
            // `-5u8` with the minus folded in is refused by the lexer; so is this unfolded form.
            if let Expr::IntLit(v, Some(suffix), _) = operand {
                if let Some((name, 0, hi)) = suffix.int_range() {
                    if *v != 0 {
                        return Err(Diagnostic::error(span, format!("literal -{v} is out of range for type {name} (0 to {hi})")));
                    }
                }
            }
            return self.infer_binary_op(&Expr::IntLit(0, None, span), BinOp::Sub, operand, span);
        }
        let prev_tail = std::mem::replace(&mut self.in_tail_position, false);
        let typed_operand = self.infer_expr(operand)?;
        self.in_tail_position = prev_tail;
        let operand_ty = typed_operand.ty();
        if self.is_unbounded_rigid(&operand_ty) {
            let sym = if op == UnaryOp::Not { "!" } else { "~" };
            return Err(Self::unbounded_operand_diag(sym, &operand_ty, span));
        }

        let result_type = match op {
            UnaryOp::BNot => {
                if operand_ty.is_float() {
                    return Err(Diagnostic::error(
                        span,
                        format!("bitwise operator ~ requires an integer operand, got {}", operand_ty),
                    ));
                }
                if operand_ty.is_integer() {
                    operand_ty.clone()
                } else if operand_ty.is_any_val() {
                    Type::Int32
                } else if matches!(operand_ty, Type::TypeVar(_)) {
                    // The result tracks the operand, so a specialisation at `Int64` / `UInt8` computes in that width.
                    operand_ty.clone()
                } else {
                    return Err(Diagnostic::error(
                        span,
                        format!("bitwise operator ~ requires an integer operand, got {}", operand_ty),
                    ));
                }
            }
            UnaryOp::Neg => unreachable!("handled above"),
            UnaryOp::Not => {
                if matches!(operand_ty, Type::Bool) {
                    Type::Bool
                } else if matches!(operand_ty, Type::TypeVar(_)) {
                    Type::Bool
                } else {
                    return Err(Diagnostic::error(
                        span,
                        format!("logical operator ! requires a boolean operand, got {}", operand_ty),
                    ));
                }
            }
        };

        let typed_operand = if op == UnaryOp::BNot && operand_ty.is_any_val() {
            Self::coerce_to(typed_operand, &Type::Int32)
        } else {
            typed_operand
        };
        Ok(TypedExpr::UnaryOp {
            op,
            operand: Box::new(typed_operand),
            result_type,
            span,
        })
    }
}

/// An operand of `&&` / `||`: a `Boolean`, a `Boolean | Null` (an absent flag), or a type the checker
/// cannot resolve statically (a type variable, `AnyVal`, `Never`).
fn is_logical_operand(ty: &Type) -> bool {
    match ty {
        Type::Bool | Type::Never | Type::TypeVar(_) => true,
        Type::Union(members) => members.iter().all(|m| matches!(m, Type::Bool | Type::Null | Type::Never | Type::TypeVar(_))),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OrderKind {
    Num,
    Str,
    Dyn,
}
