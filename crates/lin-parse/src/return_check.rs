//! Placement rules for `return` (spec §14.3) and the AST walkers `lin migrate-return` uses.
//!
//! `return` is an expression node, but it is only meaningful as a *statement* of a function's
//! block body, or as the body of an `if`/`match` branch that is itself such a statement. The
//! checker gives it meaning; this module only rejects the placements that have none.

use crate::ast::*;
use lin_common::Diagnostic;

/// Report every `return` that is outside a function, used as an operand, or inside a
/// single-expression function body.
pub fn check_return_placement(module: &Module) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for stmt in &module.statements {
        match stmt {
            Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => {
                visit(value, Pos::module_level(true), &mut out)
            }
            Stmt::Expr(e) => visit(e, Pos::module_level(true), &mut out),
            _ => {}
        }
    }
    out
}

#[derive(Clone, Copy)]
struct Pos {
    in_function: bool,
    block_body: bool,
    statement: bool,
}

impl Pos {
    fn module_level(statement: bool) -> Self {
        Pos { in_function: false, block_body: false, statement }
    }
    fn operand(self) -> Self {
        Pos { statement: false, ..self }
    }
}

fn visit(e: &Expr, pos: Pos, out: &mut Vec<Diagnostic>) {
    match e {
        Expr::Return(value, span) => {
            let diag = if !pos.in_function {
                Some(
                    Diagnostic::error(*span, "`return` outside a function")
                        .with_help("`return` leaves the enclosing function; there is none at module level"),
                )
            } else if !pos.block_body {
                Some(
                    Diagnostic::error(*span, "`return` is not allowed in a single-expression function body")
                        .with_help(
                            "a body that is a single expression returns its value implicitly; \
                             put the body on its own indented lines to use `return`",
                        ),
                )
            } else if !pos.statement {
                Some(
                    Diagnostic::error(*span, "`return` is only allowed as a statement of a function body")
                        .with_help(
                            "use it as its own statement, or as the body of an `if`/`match` branch \
                             that is itself a statement; it cannot be an operand or call argument",
                        ),
                )
            } else {
                None
            };
            out.extend(diag);
            if let Some(v) = value {
                visit(v, pos.operand(), out);
            }
        }
        Expr::Function { params, body, .. } => {
            let operand = Pos { in_function: true, block_body: false, statement: false };
            for p in params {
                if let Some(d) = &p.default {
                    visit(d, operand, out);
                }
            }
            let block = matches!(**body, Expr::Block(..));
            visit(body, Pos { in_function: true, block_body: block, statement: block }, out);
        }
        Expr::Block(stmts, tail, _, _) => {
            for s in stmts {
                match s {
                    Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => {
                        visit(value, pos, out)
                    }
                    Stmt::Expr(x) => visit(x, pos, out),
                    _ => {}
                }
            }
            visit(tail, pos, out);
        }
        Expr::If { condition, then_branch, else_branch, .. } => {
            visit(condition, pos.operand(), out);
            visit(then_branch, pos, out);
            visit(else_branch, pos, out);
        }
        Expr::Match { scrutinee, arms, .. } => {
            visit(scrutinee, pos.operand(), out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    visit(g, pos.operand(), out);
                }
                visit(&arm.body, pos, out);
            }
        }
        other => {
            for_each_child(other, &mut |c| visit(c, pos.operand(), out));
        }
    }
}


/// True if `e` holds a `return` in statement position: itself, or inside the branches of an
/// `if`/`match`, or among the statements of a block. Does not look inside function literals
/// (a `return` there belongs to that function) nor into value positions such as call arguments.
pub fn stmt_ret(e: &Expr) -> bool {
    match e {
        Expr::Return(..) => true,
        Expr::If { then_branch, else_branch, .. } => stmt_ret(then_branch) || stmt_ret(else_branch),
        Expr::Match { arms, .. } => arms.iter().any(|a| stmt_ret(&a.body)),
        Expr::Block(stmts, tail, _, _) => {
            stmts.iter().any(|s| match s {
                Stmt::Expr(e) => stmt_ret(e),
                Stmt::Val { value, .. } | Stmt::Var { value, .. } => stmt_ret(value),
                _ => false,
            }) || stmt_ret(tail)
        }
        _ => false,
    }
}

pub fn walk_module_mut(module: &mut Module, f: &mut dyn FnMut(&mut Expr)) {
    for stmt in &mut module.statements {
        walk_stmt(stmt, f);
    }
}

fn walk_stmt(stmt: &mut Stmt, f: &mut dyn FnMut(&mut Expr)) {
    match stmt {
        Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => walk_expr(value, f),
        Stmt::Expr(e) => walk_expr(e, f),
        _ => {}
    }
}

/// Post-order traversal: children are visited before `f` sees their parent.
fn walk_expr(e: &mut Expr, f: &mut dyn FnMut(&mut Expr)) {
    for_each_child_mut(e, &mut |c| walk_expr(c, f));
    f(e);
}

/// Apply `f` to each direct child expression of `e`, including the statements of a block.
fn for_each_child_mut(e: &mut Expr, f: &mut dyn FnMut(&mut Expr)) {
    match e {
        Expr::IntLit(..)
        | Expr::FloatLit(..)
        | Expr::StringLit(..)
        | Expr::BoolLit(..)
        | Expr::NullLit(..)
        | Expr::Ident(..)
        | Expr::TypeRef(..) => {}
        Expr::StringInterp(parts, _) => {
            for p in parts {
                if let StringPart::Expr(x) = p {
                    f(x);
                }
            }
        }
        Expr::BinaryOp { left, right, .. } | Expr::Coalesce { left, right, .. } => {
            f(left);
            f(right);
        }
        Expr::UnaryOp { operand, .. } => f(operand),
        Expr::Call { func, args, .. } => {
            f(func);
            args.iter_mut().for_each(f);
        }
        Expr::DotCall { receiver, args, .. } => {
            f(receiver);
            if let Some(args) = args {
                args.iter_mut().for_each(f);
            }
        }
        Expr::Index { object, key, .. } => {
            f(object);
            f(key);
        }
        Expr::If { condition, then_branch, else_branch, .. } => {
            f(condition);
            f(then_branch);
            f(else_branch);
        }
        Expr::Match { scrutinee, arms, .. } => {
            f(scrutinee);
            for arm in arms {
                if let Some(g) = &mut arm.guard {
                    f(g);
                }
                f(&mut arm.body);
            }
        }
        Expr::Block(stmts, tail, _, _) => {
            for s in stmts {
                match s {
                    Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => f(value),
                    Stmt::Expr(x) => f(x),
                    _ => {}
                }
            }
            f(tail);
        }
        Expr::Function { params, body, .. } => {
            for p in params {
                if let Some(d) = &mut p.default {
                    f(d);
                }
            }
            f(body);
        }
        Expr::Object(fields, _, _) => {
            for field in fields {
                match field {
                    ObjectField::Pair(k, v) => {
                        f(k);
                        f(v);
                    }
                    ObjectField::Spread(x) => f(x),
                }
            }
        }
        Expr::Array(items, _, _) => {
            for it in items {
                match it {
                    ArrayElement::Expr(x) | ArrayElement::Spread(x) => f(x),
                }
            }
        }
        Expr::Assign { value, .. } => f(value),
        Expr::IndexAssign { object, key, value, .. } => {
            f(object);
            f(key);
            f(value);
        }
        Expr::Is { expr, .. } | Expr::Has { expr, .. } => f(expr),
        Expr::TupleArgs(items, _) => items.iter_mut().for_each(f),
        Expr::Return(value, _) => {
            if let Some(v) = value {
                f(v);
            }
        }
    }
}

/// Apply `f` to each direct child expression of `e`, including the statements of a block.
pub fn for_each_child(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    match e {
        Expr::IntLit(..)
        | Expr::FloatLit(..)
        | Expr::StringLit(..)
        | Expr::BoolLit(..)
        | Expr::NullLit(..)
        | Expr::Ident(..)
        | Expr::TypeRef(..) => {}
        Expr::StringInterp(parts, _) => {
            for p in parts {
                if let StringPart::Expr(x) = p {
                    f(x);
                }
            }
        }
        Expr::BinaryOp { left, right, .. } | Expr::Coalesce { left, right, .. } => {
            f(left);
            f(right);
        }
        Expr::UnaryOp { operand, .. } => f(operand),
        Expr::Call { func, args, .. } => {
            f(func);
            args.iter().for_each(f);
        }
        Expr::DotCall { receiver, args, .. } => {
            f(receiver);
            if let Some(args) = args {
                args.iter().for_each(f);
            }
        }
        Expr::Index { object, key, .. } => {
            f(object);
            f(key);
        }
        Expr::If { condition, then_branch, else_branch, .. } => {
            f(condition);
            f(then_branch);
            f(else_branch);
        }
        Expr::Match { scrutinee, arms, .. } => {
            f(scrutinee);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    f(g);
                }
                f(&arm.body);
            }
        }
        Expr::Block(stmts, tail, _, _) => {
            for s in stmts {
                match s {
                    Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => f(value),
                    Stmt::Expr(x) => f(x),
                    _ => {}
                }
            }
            f(tail);
        }
        Expr::Function { params, body, .. } => {
            for p in params {
                if let Some(d) = &p.default {
                    f(d);
                }
            }
            f(body);
        }
        Expr::Object(fields, _, _) => {
            for field in fields {
                match field {
                    ObjectField::Pair(k, v) => {
                        f(k);
                        f(v);
                    }
                    ObjectField::Spread(x) => f(x),
                }
            }
        }
        Expr::Array(items, _, _) => {
            for it in items {
                match it {
                    ArrayElement::Expr(x) | ArrayElement::Spread(x) => f(x),
                }
            }
        }
        Expr::Assign { value, .. } => f(value),
        Expr::IndexAssign { object, key, value, .. } => {
            f(object);
            f(key);
            f(value);
        }
        Expr::Is { expr, .. } | Expr::Has { expr, .. } => f(expr),
        Expr::TupleArgs(items, _) => items.iter().for_each(f),
        Expr::Return(value, _) => {
            if let Some(v) = value {
                f(v);
            }
        }
    }
}
