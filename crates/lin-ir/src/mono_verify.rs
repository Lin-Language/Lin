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
        let exact = matches!(e, Some(TypedExpr::MakeObject { spreads, .. }) if spreads.is_empty());
        if exact && lin_check::compat::is_compatible_record_literal(value, target, Some(self.env), self.lenient) {
            return;
        }
        if !lin_check::compat::arg_compatible_env(value, target, Some(self.env), self.lenient) {
            self.fail(span, format!("{what} has type {value}, expected {target}"));
        }
    }

    /// An `if` / `match` branch against the expression's result type (`if x > 0 then 1000 else x`
    /// at `Number = Int8`). An integer literal is converted to any numeric result it fits.
    fn branch(&mut self, b: &TypedExpr, result: &Type) {
        if matches!(result, Type::Null) {
            return;
        }
        if let TypedExpr::IntLit(v, _, _) = b {
            if result.is_float() || int_fits(*v, result) == Some(true) {
                return;
            }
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
                            for (i, (a, p)) in args.iter().zip(params.iter()).enumerate() {
                                self.flows_from(Some(a), &a.ty(), p, a.span(), &format!("argument {}", i + 1));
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

/// Whether integer literal `v` fits integer type `t` (`None` when `t` is not an integer type).
fn int_fits(v: i64, t: &Type) -> Option<bool> {
    let (lo, hi): (i128, i128) = match t {
        Type::Int8 => (i8::MIN as i128, i8::MAX as i128),
        Type::Int16 => (i16::MIN as i128, i16::MAX as i128),
        Type::Int32 => (i32::MIN as i128, i32::MAX as i128),
        Type::Int64 => (i64::MIN as i128, i64::MAX as i128),
        Type::UInt8 => (0, u8::MAX as i128),
        Type::UInt16 => (0, u16::MAX as i128),
        Type::UInt32 => (0, u32::MAX as i128),
        Type::UInt64 => (0, u64::MAX as i128),
        _ => return None,
    };
    Some((lo..=hi).contains(&(v as i128)))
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

/// Validate one specialised function (`func`, already substituted). `None` when it is sound.
pub(crate) fn verify_specialisation(func: &TypedExpr, env: &TypeEnv, lenient: bool) -> Option<Violation> {
    let mut v = Verifier { env, lenient, found: None };
    v.expr(func);
    v.found
}
