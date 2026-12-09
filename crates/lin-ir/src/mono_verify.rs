//! Post-monomorphization soundness backstop (#508 review, ADR-141).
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
//! - arithmetic, bitwise, shift and logical operands, `!`/`~`, and an `if` condition.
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
}

struct Verifier<'a> {
    env: &'a TypeEnv,
    lenient: bool,
    found: Option<Violation>,
}

fn concrete(t: &Type) -> bool {
    !t.contains_type_var() && !matches!(t, Type::Never)
}

impl Verifier<'_> {
    fn fail(&mut self, span: Span, message: String) {
        if self.found.is_none() {
            self.found = Some(Violation { span, message });
        }
    }

    fn flows(&mut self, value: &Type, target: &Type, span: Span, what: &str) {
        self.flows_from(None, value, target, span, what)
    }

    /// `flows`, for a value produced by `e`: a record literal without a spread is exact (ADR-138),
    /// as the checker treated it.
    fn flows_from(&mut self, e: Option<&TypedExpr>, value: &Type, target: &Type, span: Span, what: &str) {
        if self.found.is_some() || !concrete(value) || !concrete(target) {
            return;
        }
        // A record literal's recorded field types can be stale after substitution re-widened a
        // field value (ADR-096: `{ "d": x - y }` against `{ "d": Int64 }`); use the values' own.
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
        // Numbers convert: an integer into a wider or narrower integer widens or wraps by design in a
        // generic body (ADR-096: `takes32((x - y) + z)` keeps narrow semantics), and anything into a
        // float converts. Only a float into an integer has no conversion; it would reinterpret.
        if value.is_numeric() && target.is_numeric() {
            if value.is_float() && target.is_integer() {
                self.fail(span, format!("{what} has type {value}, expected {target}"));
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
    fn branch(&mut self, b: &TypedExpr, result: &Type) {
        if matches!(result, Type::Null) {
            return;
        }
        self.flows_from(Some(b), &b.ty(), result, b.span(), "a branch");
    }

    fn operand(&mut self, ty: &Type, ok: fn(&Type) -> bool, span: Span, what: &str) {
        if self.found.is_none() && concrete(ty) && !ok(ty) {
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
                    BinOp::And | BinOp::Or => Some(|t: &Type| matches!(t, Type::Bool)),
                    _ => None,
                };
                if let Some(ok) = check {
                    let what = format!("operator `{sym}`");
                    self.operand(&left.ty(), ok, *span, &what);
                    self.operand(&right.ty(), ok, *span, &what);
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
                            // arguments first, then callbacks for what is still unbound.
                            let mut subs = std::collections::HashMap::new();
                            if params.iter().any(|p| p.contains_type_var()) {
                                for (a, p) in args.iter().zip(params.iter()) {
                                    let at = a.ty();
                                    if !matches!(a, TypedExpr::IntLit(..) | TypedExpr::FloatLit(..))
                                        && !matches!(at, Type::Function { .. })
                                        && concrete(&at)
                                    {
                                        crate::monomorphize::collect_subs(p, &at, &mut subs);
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
                self.branch(then_br, result_type);
                self.branch(else_br, result_type);
            }
            TypedExpr::FromJson { value, .. } => self.expr(value),
            TypedExpr::Match { scrutinee, arms, result_type, .. } => {
                self.expr(scrutinee);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.expr(g);
                    }
                    self.expr(&arm.body);
                    self.branch(&arm.body, result_type);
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
                self.expr(body);
                if !matches!(ret_type, Type::Null) {
                    self.flows_from(Some(body), &body.ty(), ret_type, *span, "the function body");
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
                        self.flows_from(Some(v), &v.ty(), t, v.span(), &format!("field `{name}`"));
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
                        self.flows_from(Some(el), &el.ty(), et, el.span(), "an array element");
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
            TypedExpr::Is { expr, .. } | TypedExpr::Has { expr, .. } => self.expr(expr),
        }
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
/// type (ADR-014), so `(x: Number): Int32 => x` at `Number = Float64` ends up returning `Float64`,
/// which must still fit the declared `Int32`. `None` when it is sound.
pub(crate) fn verify_specialisation(
    func: &TypedExpr,
    declared_ret: Option<&Type>,
    env: &TypeEnv,
    lenient: bool,
) -> Option<Violation> {
    let mut v = Verifier { env, lenient, found: None };
    v.expr(func);
    if let (Some(declared), TypedExpr::Function { ret_type, body, .. }) = (declared_ret, func) {
        if ret_type != declared && !matches!(declared, Type::Null) {
            v.flows(ret_type, declared, body.span(), "the function body");
        }
    }
    v.found
}
