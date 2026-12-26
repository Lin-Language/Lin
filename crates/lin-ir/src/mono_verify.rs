//! Post-monomorphization soundness backstop (#508 review, ADR-022).
//!
//! The checker type-checks a generic body ONCE, with its type parameters rigid. That rule catches the
//! common misuses early, but it cannot be made complete cheaply (every place a `TypeVar` is treated
//! permissively is a potential hole). A hole used to surface as an LLVM verifier failure, a codegen
//! panic or a silently wrong value. This pass re-validates each native specialisation's body after
//! its type parameters have been substituted, at the few places where a concrete type mismatch turns
//! into a representation mismatch:
//!
//! - a call argument against the callee's parameter type, and a call of a non-function;
//! - a function body against its declared return type;
//! - an annotated `val`/`var`, a reassignment, and array / record literal entries;
//! - `if` / `match` branches against the expression's result type;
//! - arithmetic, bitwise and shift operands, `!`/`~`, an `if` condition, and orderings, but only
//!   where the operand was a type variable before substitution: an operator the checker typed
//!   between concrete operands passed the checker's own (looser) rules and stays accepted, and
//!   `&&`/`||` take any operand (truthiness) so are never checked;
//!
//! Only FULLY concrete pairs are checked (no type variable, incl. `AnyVal`, on either side), so the
//! pass never second-guesses dynamic code. A failure is a type error reported at the instantiating
//! call with the specialisation it produced (`g` with `T = String`) and what went wrong inside it.

use lin_check::env::TypeEnv;
use lin_check::typed_ir::{TypedExpr, TypedStmt, TypedStringPart};
use lin_check::types::Type;
use lin_parse::ast::{BinOp, UnaryOp};
use lin_common::Span;

/// One problem found in a specialised body: where it is, and what it is.
pub(crate) struct Violation {
    pub span: Span,
    pub message: String,
    /// A fix specific to this kind of violation (an explicit cast for a numeric narrowing); the
    /// diagnostic falls back to the general generic-body help when `None`.
    pub help: Option<String>,
}

struct Verifier<'a> {
    env: &'a TypeEnv,
    lenient: bool,
    found: Option<Violation>,
    /// Operator spans / `if`-condition spans whose operand was a type variable before
    /// substitution: the only sites the operand checks apply to (`collect_generic_operand_sites`).
    generic_sites: &'a std::collections::HashSet<(u32, u32, u32)>,
    /// Nesting of `Function` nodes: 0 while in the specialised function itself, so a mismatch in
    /// a nested lambda is worded as the lambda's, not "the function body".
    fn_depth: usize,
    /// Slots of every specialisation of the generic being verified: a call to one of them is a recursive call.
    same_generic_slots: &'a std::collections::HashSet<usize>,
    /// The specialised function's return type was written concretely, so its body is checked against it.
    ret_declared: bool,
}

fn concrete(t: &Type) -> bool {
    !t.contains_type_var() && !matches!(t, Type::Never)
}

impl Verifier<'_> {
    fn fail(&mut self, span: Span, message: String) {
        self.fail_with(span, message, None)
    }

    fn fail_with(&mut self, span: Span, message: String, help: Option<String>) {
        if self.found.is_none() {
            self.found = Some(Violation { span, message, help });
        }
    }

    /// A literal written where a type parameter's type is expected has to fit the type it is
    /// instantiated at, as in the concrete program.
    fn literal_out_of_range(&mut self, e: &TypedExpr, target: &Type) {
        match e {
            TypedExpr::IntLit(v, _, span) => {
                let by_parameter = self.generic_sites.contains(&(span.file_id, span.start, span.end));
                if by_parameter && target.is_integer() && !int_literal_fits(*v, target) {
                    self.fail(*span, format!("literal {v} is out of range for type {target}"));
                }
            }
            TypedExpr::Block { expr, .. } => self.literal_out_of_range(expr, target),
            TypedExpr::If { then_br, else_br, .. } => {
                self.literal_out_of_range(then_br, target);
                self.literal_out_of_range(else_br, target);
            }
            TypedExpr::Match { arms, .. } => arms.iter().for_each(|a| self.literal_out_of_range(&a.body, target)),
            _ => {}
        }
    }

    fn flows(&mut self, value: &Type, target: &Type, span: Span, what: &str) {
        self.flows_from(None, value, target, span, what)
    }

    /// `flows`, for a value produced by `e`: a record literal without a spread is exact (ADR-021),
    /// as the checker treated it.
    fn flows_from(&mut self, e: Option<&TypedExpr>, value: &Type, target: &Type, span: Span, what: &str) {
        if self.found.is_some() || !concrete(value) || !concrete(target) {
            return;
        }
        if let Some(e) = e {
            self.literal_out_of_range(e, target);
        }
        // A block's value is its tail: look through it, so a literal returned from a block body is
        // checked entry by entry like a bare one.
        if let Some(TypedExpr::Block { expr, .. }) = e {
            let tail_ty = expr.ty();
            return self.flows_from(Some(expr), &tail_ty, target, span, what);
        }
        // An array literal's recorded element type can be stale the same way (`[x - y, 0]` against
        // `Int64[]`, below): check its elements against the target's.
        if let (Some(TypedExpr::MakeArray { elements, spreads, .. }), Type::Array(te)) = (e, target) {
            if spreads.is_empty() {
                for el in elements {
                    self.flows_from(Some(el), &el.ty(), te, el.span(), "an array element");
                }
                return;
            }
        }
        // A record literal's recorded field types can be stale after substitution re-widened a
        // field value (ADR-019: `{ "d": x - y }` against `{ "d": Int64 }`); use the values' own.
        if let (Some(TypedExpr::MakeObject { fields, spreads, ty: Type::Object { fields: ft, sealed, name }, .. }), Type::Object { fields: tf, .. }) = (e, target) {
            if spreads.is_empty() {
                for (k, v) in fields {
                    if let Some(t) = tf.get(k) {
                        self.flows_from(Some(v), &v.ty(), t, v.span(), &format!("field `{k}`"));
                    }
                }
                let mut ft = ft.clone();
                for (k, v) in fields {
                    if let (Some(slot), Some(t)) = (ft.get_mut(k), tf.get(k)) {
                        // Checked above; match the target so the whole-record check is about shape.
                        if concrete(&v.ty()) {
                            *slot = t.clone();
                        }
                    }
                }
                let rebuilt = Type::Object { fields: ft, sealed: *sealed, name: name.clone() };
                if self.found.is_none()
                    && !lin_check::compat::is_compatible_record_literal(&rebuilt, target, Some(self.env), self.lenient)
                {
                    self.fail(span, format!("{what} has type {value}, expected {target}"));
                }
                return;
            }
        }
        // Numbers convert only by the lossless widenings of spec §21 (`compat::is_numeric_compatible`,
        // the rule non-generic code is checked by): implicit narrowing is a compile error, so
        // `(x: Number): Int32 => x` at `Int64`, `UInt64` from `Int32`, `Float64` into `Float32` and
        // any float into an integer are rejected (#525). Arithmetic at the operands' own width still
        // wraps (ADR-019); only the flow of its result into a narrower slot is checked. An integer
        // literal whose value fits the target is fine (a literal took the instantiated type).
        // A number whose type an unsuffixed integer literal chose (`acc + 1`, `if c then 0 else
        // n`) is typed by the generic body's literal rules, which can differ from the concrete
        // program's; that is a separate question (literal typing), so it is not a #508 violation
        // and keeps the generic body's meaning.
        // The result of an `if`/`match` joined with a literal that is wider than a default integer literal (`Int32`)
        // is the instantiated type variable's own value, not the literal's: narrowing it into the slot is a real
        // narrowing (`Int64` into `Int32`). (Arithmetic with a literal can widen an unsigned operand to `Int64`
        // itself, and stays lenient.)
        let wider_than_a_literal = matches!(e, Some(TypedExpr::If { .. } | TypedExpr::Match { .. }))
            && value.is_integer()
            && target.is_integer()
            && value.bit_width() > Some(32)
            && value.bit_width() > target.bit_width();
        if numeric_or_union(value) && numeric_or_union(target) && !(value.is_float() && target.is_integer()) && !wider_than_a_literal && e.is_some_and(int_literal_typed) {
            return;
        }
        if value.is_numeric() && target.is_numeric() {
            let literal_fits = match e {
                Some(TypedExpr::IntLit(v, _, _)) => target.is_float() || int_literal_fits(*v, target),
                Some(TypedExpr::FloatLit(..)) => target.is_float(),
                _ => false,
            };
            if !literal_fits && !lin_check::compat::is_numeric_compatible(value, target) {
                self.fail_with(
                    span,
                    format!("{what} has type {value}, expected {target}, an implicit narrowing"),
                    Some(narrowing_help(value, target)),
                );
            }
            return;
        }
        let exact = matches!(e, Some(TypedExpr::MakeObject { spreads, .. }) if spreads.is_empty());
        if exact && lin_check::compat::is_compatible_record_literal(value, target, Some(self.env), self.lenient) {
            return;
        }
        if !lin_check::compat::arg_compatible_env(value, target, Some(self.env), self.lenient) {
            self.fail(span, format!("{what} has type {value}, expected {target}"));
        }
    }

    /// An `if` / `match` branch against the expression's result type (`if x > 0 then 1.5 else x`
    /// at `Number = Int32`).
    fn branch(&mut self, b: &TypedExpr, result: &Type, siblings_literal: bool) {
        if matches!(result, Type::Null) {
            return;
        }
        // A numeric result type a literal branch chose (`if n > 0 then n else 300` is `Int32` in
        // the generic body, `if x > 0 then 1.5 else x` the parameter's type): see `literal_typed`.
        if siblings_literal && numeric_or_union(result) && b.ty().is_numeric() {
            return;
        }
        // Arithmetic in an arm re-widens after substitution (`n + f(n - 1)` at `Int8` is `Int32`) while the `if`
        // keeps the type its arms were checked with; the phi converts it, as it always has.
        if numeric_or_union(result) && b.ty().is_numeric() && matches!(b, TypedExpr::BinaryOp { op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod, .. }) {
            return;
        }
        self.flows_from(Some(b), &b.ty(), result, b.span(), "a branch");
    }

    /// Whether `t` supports `<` etc. (spec §28.10): numbers and strings, through aliases; a union
    /// is accepted when some member is ordered (its values are compared by runtime tag), so only a
    /// type that can never be ordered is rejected.
    fn ordered(&self, t: &Type) -> bool {
        self.ordered_depth(t, 0)
    }

    fn ordered_depth(&self, t: &Type, depth: usize) -> bool {
        if depth > 16 {
            return true;
        }
        match t {
            _ if t.is_numeric() => true,
            Type::Str | Type::StrLit(_) => true,
            Type::Union(ms) => ms.iter().any(|m| self.ordered_depth(m, depth + 1)),
            Type::Named(n) => match self.env.lookup_type(n) {
                Some(decl) if decl.params.is_empty() => self.ordered_depth(&decl.body, depth + 1),
                // An unknown or generic alias: do not second-guess what we cannot see.
                _ => true,
            },
            Type::Null
            | Type::Bool
            | Type::Array(_)
            | Type::FixedArray(_)
            | Type::Object { .. }
            | Type::Map { .. }
            | Type::Function { .. } => false,
            _ => true,
        }
    }

    fn generic_site(&self, span: Span) -> bool {
        self.generic_sites.contains(&(span.file_id, span.start, span.end))
    }

    fn operand(&mut self, ty: &Type, ok: fn(&Type) -> bool, span: Span, what: &str) {
        if self.found.is_none() && self.generic_site(span) && concrete(ty) && !ok(ty) {
            self.fail(span, format!("{what} is applied to a {ty}"));
        }
    }

    fn stmt(&mut self, s: &TypedStmt) {
        match s {
            TypedStmt::Val { value, ty, annotated, span, .. } | TypedStmt::Var { value, ty, annotated, span, .. } => {
                self.expr(value);
                if *annotated {
                    self.flows_from(Some(value), &value.ty(), ty, *span, "the bound value");
                }
            }
            TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => self.expr(value),
            TypedStmt::Expr(e) => self.expr(e),
            TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
        }
    }

    fn expr(&mut self, e: &TypedExpr) {
        if self.found.is_some() {
            return;
        }
        match e {
            TypedExpr::IntLit(..)
            | TypedExpr::FloatLit(..)
            | TypedExpr::StringLit(..)
            | TypedExpr::BoolLit(..)
            | TypedExpr::NullLit(_)
            | TypedExpr::Fault { .. }
            | TypedExpr::LocalGet { .. } => {}
            TypedExpr::LocalSet { value, ty, span, .. } => {
                self.expr(value);
                self.flows_from(Some(value), &value.ty(), ty, *span, "the assigned value");
            }
            TypedExpr::BinaryOp { left, op, right, span, .. } => {
                self.expr(left);
                self.expr(right);
                let sym = binop_symbol(*op);
                let check: Option<fn(&Type) -> bool> = match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => Some(|t: &Type| t.is_numeric()),
                    BinOp::BAnd | BinOp::BOr | BinOp::BXor | BinOp::Shl | BinOp::Shr => Some(|t: &Type| t.is_integer()),
                    // `&&`/`||` take any operand and test its truthiness (the checker's rule), so
                    // they are not checked here (#525 re-review).
                    _ => None,
                };
                if let Some(ok) = check {
                    let what = format!("operator `{sym}`");
                    // The concrete checker leaves the result of a recursive call open (dynamic) while the function is
                    // being checked, and arithmetic on it is accepted (`n + f(n - 1)` with a literal arm). The
                    // specialisation's return is the joined union by now, so mirror the concrete rule: the operand
                    // of a recursive call is not checked.
                    let slots = self.same_generic_slots;
                    let recursive = |e: &TypedExpr| {
                        matches!(e, TypedExpr::Call { func, .. } if matches!(func.as_ref(), TypedExpr::LocalGet { slot, .. } if slots.contains(slot)))
                    };
                    if !recursive(left) {
                        self.operand(&left.ty(), ok, *span, &what);
                    }
                    if !recursive(right) {
                        self.operand(&right.ty(), ok, *span, &what);
                    }
                }
                // An ordering is defined on numbers and strings only (spec §28.10). The checker lets
                // two values of one type parameter be ordered (`sort`/`min` over `T[]`), so an
                // instantiation at a record, array, boolean … would compare meaninglessly (#525).
                if matches!(op, BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq)
                    && self.generic_site(*span)
                {
                    for t in [left.ty(), right.ty()] {
                        if self.found.is_none() && concrete(&t) && !self.ordered(&t) {
                            self.fail_with(
                                *span,
                                format!("operator `{sym}` is applied to a value of type {t}, which has no ordering (only numbers and strings are ordered)"),
                                Some("compare a number or string key instead (`sortBy(x => x[\"name\"])`, or a comparator that orders by a field)".to_string()),
                            );
                        }
                    }
                }
            }
            TypedExpr::UnaryOp { op, operand, span, .. } => {
                self.expr(operand);
                match op {
                    UnaryOp::Not => self.operand(&operand.ty(), |t| matches!(t, Type::Bool), *span, "operator `!`"),
                    UnaryOp::BNot => self.operand(&operand.ty(), |t| t.is_integer(), *span, "operator `~`"),
                    UnaryOp::Neg => {}
                }
            }
            TypedExpr::Retag { expr, .. } => self.expr(expr),
            TypedExpr::Coerce { expr, from, to, span } => {
                self.expr(expr);
                // A numeric conversion the checker inserted for a type parameter (`(x: Number):
                // Int32 => x`) must still be a widening at the concrete types: `Float64 -> Int32`
                // would reinterpret the bits.
                if concrete(from) && concrete(to) && from.is_numeric() && to.is_numeric() {
                    self.flows(from, to, *span, "the value");
                }
            }
            TypedExpr::Call { func, args, span, partial, .. } => {
                self.expr(func);
                for a in args {
                    self.expr(a);
                }
                match func.ty() {
                    Type::Function { params, opaque: false, .. } => {
                        if !*partial {
                            // A callee that is still generic here (an imported generic called through
                            // its boxed symbol) is checked at the bindings its concrete arguments
                            // imply, as the checker inferred them: non-literal, non-function
                            // arguments first, then callbacks for what is still unbound. Bindings
                            // merge across arguments with the monomorphizer's (and checker's) rule,
                            // `merge_arg_subs`: an established binding survives a later argument
                            // assignable to it, so `T` is not simply the last argument's type.
                            let mut subs = std::collections::HashMap::new();
                            if params.iter().any(|p| p.contains_type_var()) {
                                for (a, p) in args.iter().zip(params.iter()) {
                                    let at = a.ty();
                                    if !matches!(a, TypedExpr::IntLit(..) | TypedExpr::FloatLit(..))
                                        && !matches!(at, Type::Function { .. })
                                        && concrete(&at)
                                    {
                                        crate::monomorphize::merge_arg_subs(p, &at, &mut subs, self.env, self.lenient);
                                    }
                                }
                                for (a, p) in args.iter().zip(params.iter()) {
                                    let at = a.ty();
                                    if matches!(at, Type::Function { .. }) && concrete(&at) {
                                        let mut more = std::collections::HashMap::new();
                                        crate::monomorphize::collect_subs(p, &at, &mut more);
                                        for (k, v) in more {
                                            subs.entry(k).or_insert(v);
                                        }
                                    }
                                }
                            }
                            for (i, (a, p)) in args.iter().zip(params.iter()).enumerate() {
                                let p = crate::monomorphize::subst_type(p, &subs);
                                self.flows_from(Some(a), &a.ty(), &p, a.span(), &format!("argument {}", i + 1));
                            }
                        }
                    }
                    Type::Function { .. } => {}
                    t if concrete(&t) => self.fail(*span, format!("a value of type {t} is called")),
                    _ => {}
                }
            }
            TypedExpr::If { cond, then_br, else_br, result_type, .. } => {
                self.expr(cond);
                self.operand(&cond.ty(), |t| matches!(t, Type::Bool), cond.span(), "an `if` condition");
                self.expr(then_br);
                self.expr(else_br);
                let lit = literal_typed(then_br) || literal_typed(else_br);
                self.branch(then_br, result_type, lit);
                self.branch(else_br, result_type, lit);
            }
            TypedExpr::FromJson { value, .. } => self.expr(value),
            TypedExpr::Match { scrutinee, arms, result_type, .. } => {
                self.expr(scrutinee);
                let lit = arms.iter().any(|a| literal_typed(&a.body));
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.expr(g);
                    }
                    self.expr(&arm.body);
                    self.branch(&arm.body, result_type, lit);
                }
            }
            TypedExpr::Block { stmts, expr, .. } => {
                for s in stmts {
                    self.stmt(s);
                }
                self.expr(expr);
            }
            TypedExpr::Function { params, body, ret_type, span, .. } => {
                // A parameter default is not checked against the specialised parameter type: a
                // call that supplies the argument never evaluates it, and one that omits it binds
                // the parameter from the default (`default: D = null` in `at`).
                for p in params {
                    if let Some(d) = &p.default {
                        self.expr(d);
                    }
                }
                self.fn_depth += 1;
                self.expr(body);
                self.fn_depth -= 1;
                // A numeric (or numeric-array) body returned where the return type was not written down: the return
                // follows the generic body's own arithmetic (`m + 1` at `Float32` is `Float64`, also for the
                // elements of a returned array literal) and is converted where the call result is typed, as in
                // the concrete program; a `Number` return that was concretely declared is checked by
                // `verify_specialisation` against what was written.
                let numeric_shape = |t: &Type| t.is_numeric() || matches!(t, Type::Array(e) if e.is_numeric());
                let numeric_return = self.fn_depth == 0 && !self.ret_declared && numeric_shape(&body.ty()) && numeric_shape(ret_type);
                if !matches!(ret_type, Type::Null) && !numeric_return {
                    let what = if self.fn_depth == 0 { "the function body" } else { "the lambda's body" };
                    self.flows_from(Some(body), &body.ty(), ret_type, *span, what);
                    lin_check::typed_ir::for_each_return(body, &mut |v| {
                        if !numeric_shape(&v.ty()) || !numeric_shape(ret_type) {
                            self.flows_from(Some(v), &v.ty(), ret_type, v.span(), "a returned value");
                        }
                    });
                }
            }
            TypedExpr::MakeObject { fields, spreads, computed_fields, ty, .. } => {
                for s in spreads {
                    self.expr(s);
                }
                for (k, v) in computed_fields {
                    self.expr(k);
                    self.expr(v);
                }
                let field_tys = match ty {
                    Type::Object { fields: ft, .. } => Some(ft.clone()),
                    _ => None,
                };
                for (name, v) in fields {
                    self.expr(v);
                    if let Some(t) = field_tys.as_ref().and_then(|ft| ft.get(name)) {
                        // A numeric entry against the literal's own recorded type is not checked
                        // here: re-widening (ADR-019) makes that type stale (`{ "d": x - y }` in an
                        // `Int64` slot records `UInt8`), and the slot the literal flows into checks
                        // each entry against the real target (`flows_from` descends literals).
                        if !(v.ty().is_numeric() && t.is_numeric()) {
                            self.flows_from(Some(v), &v.ty(), t, v.span(), &format!("field `{name}`"));
                        }
                    }
                }
            }
            TypedExpr::MakeArray { elements, spreads, ty, .. } => {
                for (_, s) in spreads {
                    self.expr(s);
                }
                for el in elements {
                    self.expr(el);
                    if let Type::Array(et) = ty {
                        // Numeric entries: see `MakeObject` above.
                        if !(el.ty().is_numeric() && et.is_numeric()) {
                            self.flows_from(Some(el), &el.ty(), et, el.span(), "an array element");
                        }
                    }
                }
            }
            TypedExpr::Index { object, key, .. } => {
                self.expr(object);
                self.expr(key);
            }
            TypedExpr::FieldGet { object, .. } => self.expr(object),
            TypedExpr::IndexSet { object, key, value, .. } => {
                self.expr(object);
                self.expr(key);
                self.expr(value);
            }
            TypedExpr::StringInterp { parts, .. } => {
                for p in parts {
                    if let TypedStringPart::Expr(e) = p {
                        self.expr(e);
                    }
                }
            }
            TypedExpr::Is { expr, .. } => self.expr(expr),
            TypedExpr::Return { value, .. } => self.expr(value),
        }
    }
}

/// A number, or a union of numbers (and `Null`): the result type a literal branch can choose
/// (`match n is 0 => 300 else => n` at `UInt8` is `Int32 | UInt8`).
fn numeric_or_union(t: &Type) -> bool {
    match t {
        Type::Union(ms) => ms.iter().all(|m| m.is_numeric() || matches!(m, Type::Null)) && ms.iter().any(|m| m.is_numeric()),
        _ => t.is_numeric(),
    }
}

/// Whether `e`'s numeric type can have been chosen by an unsuffixed integer literal: the literal
/// itself, or an `if`/`match`, block tail, negation, conversion or arithmetic over one. The generic
/// body types such literals once, before instantiation (`if n > 0 then n else 300` is `Int32`,
/// `acc + 1` at `UInt8` widens), which can differ from the concrete program; mismatches that come
/// only from that are left to the generic body's rules (master behaviour, a known follow-up)
/// rather than reported as #508 violations.
fn int_literal_typed(e: &TypedExpr) -> bool {
    match e {
        TypedExpr::IntLit(..) => true,
        TypedExpr::UnaryOp { op: UnaryOp::Neg, operand, .. } => int_literal_typed(operand),
        TypedExpr::Coerce { expr, .. } => int_literal_typed(expr),
        TypedExpr::Block { expr, .. } => int_literal_typed(expr),
        TypedExpr::If { then_br, else_br, .. } => int_literal_typed(then_br) || int_literal_typed(else_br),
        TypedExpr::Match { arms, .. } => arms.iter().any(|a| int_literal_typed(&a.body)),
        TypedExpr::BinaryOp { left, op, right, .. } => {
            matches!(
                op,
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::BAnd | BinOp::BOr | BinOp::BXor | BinOp::Shl | BinOp::Shr
            ) && (int_literal_typed(left) || int_literal_typed(right))
        }
        _ => false,
    }
}

/// `int_literal_typed`, or a float literal (or a branch, block tail or negation of one): a branch
/// whose type can have chosen an `if`/`match` result type in the generic body.
fn literal_typed(e: &TypedExpr) -> bool {
    match e {
        TypedExpr::FloatLit(..) => true,
        TypedExpr::UnaryOp { op: UnaryOp::Neg, operand, .. } => literal_typed(operand),
        TypedExpr::Coerce { expr, .. } | TypedExpr::Block { expr, .. } => literal_typed(expr),
        TypedExpr::If { then_br, else_br, .. } => literal_typed(then_br) || literal_typed(else_br),
        TypedExpr::Match { arms, .. } => arms.iter().any(|a| literal_typed(&a.body)),
        _ => int_literal_typed(e),
    }
}

/// True when integer literal `v` is representable in numeric type `t`.
fn int_literal_fits(v: i64, t: &Type) -> bool {
    let (Some(w), true) = (t.bit_width(), t.is_integer()) else { return false };
    if t.is_signed() {
        w >= 64 || (v >= -(1i64 << (w - 1)) && v < (1i64 << (w - 1)))
    } else {
        v >= 0 && (w >= 64 || v < (1i64 << w))
    }
}

/// The help for a numeric value of `value` flowing into a narrower `target` slot (spec §21).
fn narrowing_help(value: &Type, target: &Type) -> String {
    let cast = format!("to{target}");
    if value.is_float() && target.is_integer() && !matches!(target, Type::Int32) {
        format!(
            "a {value} has no implicit conversion to {target}; convert it explicitly (`toInt32(...)` from std/number truncates a float, then `{cast}(...)`), or declare a concrete parameter type instead of `Number`"
        )
    } else {
        format!(
            "implicit narrowing is a compile error (spec §21); convert explicitly with `{cast}(...)` from std/number, or declare a concrete parameter type instead of `Number`"
        )
    }
}

fn binop_symbol(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::Eq => "==",
        BinOp::NotEq => "!=",
        BinOp::Lt => "<",
        BinOp::LtEq => "<=",
        BinOp::Gt => ">",
        BinOp::GtEq => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::BAnd => "&",
        BinOp::BOr => "|",
        BinOp::BXor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
    }
}

/// Validate one specialised function (`func`, already substituted). `declared_ret` is its return
/// type as written, when that was concrete: substitution re-syncs a numeric return to the body's
/// type (ADR-008), so `(x: Number): Int32 => x` at `Number = Float64` ends up returning `Float64`,
/// which must still fit the declared `Int32`. `None` when it is sound.
pub(crate) fn verify_specialisation(
    func: &TypedExpr,
    declared_ret: Option<&Type>,
    env: &TypeEnv,
    lenient: bool,
    generic_sites: &std::collections::HashSet<(u32, u32, u32)>,
    same_generic_slots: &std::collections::HashSet<usize>,
) -> Option<Violation> {
    let mut v = Verifier { env, lenient, found: None, generic_sites, fn_depth: 0, same_generic_slots, ret_declared: declared_ret.is_some() };
    v.expr(func);
    if let (Some(declared), TypedExpr::Function { ret_type, body, .. }) = (declared_ret, func) {
        if ret_type != declared && !matches!(declared, Type::Null) {
            v.flows(ret_type, declared, body.span(), "the function body");
        }
    }
    v.found
}
