//! `return` elimination (spec §8.4, ADR-092).
//!
//! `return` is parsed as an ordinary expression node, but it is only meaningful as a *statement*
//! of a function's block body (or of an `if`/`match` branch reached from one). This pass rewrites
//! every legal `return` into the structured control flow the rest of the pipeline already
//! understands: the statements that would run after a branch that falls through are moved into
//! that branch, so each `return e` becomes the tail value `e` of an `if`/`match` chain.
//!
//! ```text
//! (r) =>                          (r) =>
//!   if r is Error then return r     if r is Error then r
//!   val v = r.value         ==>     else
//!   return v + 1                      val v = r.value
//!                                     v + 1
//! ```
//!
//! Because the output contains no `return`, type narrowing, tail-call detection, RC insertion,
//! destination passing and every later pass see exactly the shapes they handled before.
//!
//! A block body that can reach its end yields `Null`; that implicit value is a `NullLit` whose
//! zero-width span is recorded in [`FallOff`] so the checker can turn a resulting type error into
//! a "missing return" diagnostic.

use crate::ast::*;
use lin_common::{Diagnostic, Span};

/// An implicit end-of-body `Null` introduced for a block body that can fall off its end.
#[derive(Debug, Clone)]
pub struct FallOff {
    /// The zero-width span carried by the synthesised `NullLit`; the key the checker matches on.
    pub key: Span,
    /// The function's opening span (what `Expr::span` returns), the key of function-level errors.
    pub fn_key: Span,
    /// The whole function (params through body), for diagnostics about the function.
    pub fn_span: Span,
    /// The last statement of the body, where the missing `return` most likely belongs.
    pub last_stmt: Option<Span>,
}

static LEGACY_BLOCK_TAIL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Make every later [`lower_returns`] treat a block body's final expression as its value, as
/// the language did before `return` existed. Set only by `lin migrate-return`.
pub fn set_legacy_block_tail(on: bool) {
    LEGACY_BLOCK_TAIL.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn legacy_block_tail() -> bool {
    LEGACY_BLOCK_TAIL.load(std::sync::atomic::Ordering::Relaxed)
}

pub struct Lowered {
    pub module: Module,
    pub diagnostics: Vec<Diagnostic>,
    pub fall_offs: Vec<FallOff>,
}

/// Lower every `return` in `module`. With `legacy` set, block bodies keep their pre-`return`
/// meaning (the final expression is the value) unless the body already uses `return` — used only
/// by `lin migrate-return`, which type checks old code (partly migrated, when run repeatedly) to
/// decide where a `return` belongs.
pub fn lower_returns(module: &Module, legacy: bool) -> Lowered {
    let mut module = module.clone();
    let mut cx = Cx { used_fall_offs: Default::default(), duplicated: 0, cur_fn_key: Span::dummy(), legacy, diagnostics: Vec::new(), fall_offs: Vec::new() };
    for stmt in &mut module.statements {
        walk_stmt(stmt, &mut |e| cx.lower_function_in(e));
    }
    scan_leftovers(&mut module, &mut cx.diagnostics);
    let used = cx.used_fall_offs;
    let fall_offs = cx.fall_offs.into_iter().filter(|f| used.contains(&(f.key.file_id, f.key.start, f.key.end))).collect();
    Lowered { module, diagnostics: cx.diagnostics, fall_offs }
}

/// Upper bound on the syntax nodes copied into branches while lowering one module. Copying only
/// repeats when two branches of one statement both fall through, so real code is far below it;
/// a chain of such statements grows exponentially and is reported rather than expanded.
const DUPLICATION_LIMIT: usize = 200_000;

struct Cx {
    used_fall_offs: std::collections::HashSet<(u32, u32, u32)>,
    duplicated: usize,
    cur_fn_key: Span,
    legacy: bool,
    diagnostics: Vec<Diagnostic>,
    fall_offs: Vec<FallOff>,
}

/// How a `val`/`var` whose initialiser contains a `return` rebinds its value once the
/// initialiser's branches are inlined.
#[derive(Clone)]
enum Binder {
    Val { pattern: Pattern, type_ann: Option<TypeExpr>, span: Span },
    Var { name: String, name_span: Span, type_ann: Option<TypeExpr>, span: Span },
}

impl Binder {
    fn bind(&self, value: Expr) -> Stmt {
        match self {
            Binder::Val { pattern, type_ann, span } => Stmt::Val {
                pattern: pattern.clone(),
                type_ann: type_ann.clone(),
                value,
                exported: false,
                span: *span,
            },
            Binder::Var { name, name_span, type_ann, span } => Stmt::Var {
                name: name.clone(),
                name_span: *name_span,
                type_ann: type_ann.clone(),
                value,
                exported: false,
                span: *span,
            },
        }
    }
}

impl Cx {
    /// Called for every expression, children first. Lowers the body of each function literal.
    fn lower_function_in(&mut self, e: &mut Expr) {
        let Expr::Function { body, span, full_span, .. } = e else { return };
        let fn_span = (*span).to(*full_span);
        self.cur_fn_key = *span;
        match &mut **body {
            Expr::Block(..) => {
                if self.legacy && !stmt_ret(body) {
                    return;
                }
                let taken = std::mem::replace(&mut **body, Expr::NullLit(fn_span));
                **body = self.lower_block_body(taken, fn_span);
            }
            Expr::Return(..) => {
                let taken = std::mem::replace(&mut **body, Expr::NullLit(fn_span));
                let end = taken.full_span().end;
                let fo = self.fall_off(fn_span, end, Some(taken.span()));
                **body = self.lower_seq(vec![Stmt::Expr(taken)], &fo);
            }
            other if stmt_ret(other) => {
                self.diagnostics.push(
                    Diagnostic::error(
                        other.span(),
                        "`return` is not allowed in a single-expression function body",
                    )
                    .with_help(
                        "a body that starts on the `=>` line returns its expression implicitly; \
                         put the body on its own indented lines to use `return`",
                    ),
                );
            }
            _ => {}
        }
    }

    fn fall_off(&mut self, fn_span: Span, end: u32, last_stmt: Option<Span>) -> FallOff {
        let key = Span::new(fn_span.file_id, end, end);
        let fo = FallOff { key, fn_key: self.cur_fn_key, fn_span, last_stmt };
        self.fall_offs.push(fo.clone());
        fo
    }

    fn lower_block_body(&mut self, block: Expr, fn_span: Span) -> Expr {
        let Expr::Block(stmts, tail, _, full_span) = block else { unreachable!() };
        let mut items = stmts;
        let last_stmt = match &*tail {
            Expr::NullLit(_) => items.last().map(stmt_extent),
            t => Some(t.full_span()),
        };
        items.push(Stmt::Expr(*tail));
        let fo = self.fall_off(fn_span, full_span.end, last_stmt);
        self.lower_seq(items, &fo)
    }

    /// Lower a statement sequence into one expression whose value is the function result.
    fn lower_seq(&mut self, items: Vec<Stmt>, fo: &FallOff) -> Expr {
        let mut prefix: Vec<Stmt> = Vec::new();
        let mut iter = items.into_iter();
        while let Some(item) = iter.next() {
            match item {
                Stmt::Expr(Expr::Return(value, span)) => {
                    let rest: Vec<Stmt> = iter.collect();
                    if let Some(dead) = rest.iter().find(|s| !is_inert(s)) {
                        self.diagnostics.push(
                            Diagnostic::warning(stmt_extent(dead), "unreachable code after `return`")
                                .with_note(span, "this `return` always leaves the function"),
                        );
                    }
                    let tail = match value {
                        Some(v) => *v,
                        None => Expr::NullLit(span),
                    };
                    return make_block(prefix, tail);
                }
                Stmt::Expr(e) if stmt_ret(&e) => {
                    let rest: Vec<Stmt> = iter.collect();
                    let tail = self.lower_branching(e, None, &rest, fo);
                    return make_block(prefix, tail);
                }
                Stmt::Val { pattern, type_ann, value, exported: false, span } if stmt_ret(&value) => {
                    let rest: Vec<Stmt> = iter.collect();
                    let binder = Binder::Val { pattern, type_ann, span };
                    let tail = self.lower_branching(value, Some(&binder), &rest, fo);
                    return make_block(prefix, tail);
                }
                Stmt::Var { name, name_span, type_ann, value, exported: false, span } if stmt_ret(&value) => {
                    let rest: Vec<Stmt> = iter.collect();
                    let binder = Binder::Var { name, name_span, type_ann, span };
                    let tail = self.lower_branching(value, Some(&binder), &rest, fo);
                    return make_block(prefix, tail);
                }
                s if is_inert(&s) => {}
                s => prefix.push(s),
            }
        }
        self.used_fall_offs.insert((fo.key.file_id, fo.key.start, fo.key.end));
        make_block(prefix, Expr::NullLit(fo.key))
    }

    /// `e` contains a statement-position `return`. Push `rest` (the statements after it) into
    /// every branch that can fall through; a branch that returns drops it.
    fn lower_branching(&mut self, e: Expr, binder: Option<&Binder>, rest: &[Stmt], fo: &FallOff) -> Expr {
        match e {
            Expr::If { condition, then_branch, else_branch, span, full_span } => {
                let then_branch = self.lower_branch(*then_branch, binder, rest, fo);
                let else_branch = self.lower_branch(*else_branch, binder, rest, fo);
                Expr::If {
                    condition,
                    then_branch: Box::new(then_branch),
                    else_branch: Box::new(else_branch),
                    span,
                    full_span,
                }
            }
            Expr::Match { scrutinee, arms, span, full_span } => {
                let arms = arms
                    .into_iter()
                    .map(|arm| {
                        let body = self.lower_branch(arm.body, binder, rest, fo);
                        MatchArm { body, ..arm }
                    })
                    .collect();
                Expr::Match { scrutinee, arms, span, full_span }
            }
            block @ Expr::Block(..) => self.lower_branch(block, binder, rest, fo),
            other => unreachable!("stmt_ret admitted a non-branching expression: {other:?}"),
        }
    }

    fn lower_branch(&mut self, branch: Expr, binder: Option<&Binder>, rest: &[Stmt], fo: &FallOff) -> Expr {
        let mut items = flatten(branch);
        let returns = matches!(items.last(), Some(Stmt::Expr(Expr::Return(..))));
        if let Some(b) = binder {
            if !returns {
                if let Some(Stmt::Expr(value)) = items.pop() {
                    items.push(b.bind(value));
                }
            }
        }
        if !returns {
            let mut copy: Vec<Stmt> = rest.to_vec();
            let nodes = count_nodes(&mut copy);
            if self.duplicated <= DUPLICATION_LIMIT && self.duplicated + nodes > DUPLICATION_LIMIT {
                self.diagnostics.push(
                    Diagnostic::error(
                        fo.fn_span,
                        "this function's early returns would copy too much code into its branches",
                    )
                    .with_help(
                        "several consecutive `if`/`match` statements each have more than one branch that \
                         continues; split the function, or return from the branches that finish early",
                    ),
                );
            }
            self.duplicated += nodes;
            if self.duplicated <= DUPLICATION_LIMIT {
                items.extend(copy);
            }
        }
        self.lower_seq(items, fo)
    }
}

fn count_nodes(stmts: &mut [Stmt]) -> usize {
    fn go(e: &mut Expr, n: &mut usize) {
        *n += 1;
        for_each_child_mut(e, &mut |c| go(c, n));
    }
    let mut n = 0;
    for s in stmts {
        n += 1;
        match s {
            Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => go(value, &mut n),
            Stmt::Expr(e) => go(e, &mut n),
            _ => {}
        }
    }
    n
}

/// Split a branch into its statements, with its tail value as the last `Stmt::Expr`.
fn flatten(branch: Expr) -> Vec<Stmt> {
    match branch {
        Expr::Block(mut stmts, tail, _, _) => {
            stmts.push(Stmt::Expr(*tail));
            stmts
        }
        other => vec![Stmt::Expr(other)],
    }
}

fn make_block(prefix: Vec<Stmt>, tail: Expr) -> Expr {
    if prefix.is_empty() {
        return tail;
    }
    let span = stmt_extent(&prefix[0]);
    let full_span = span.to(tail.full_span());
    Expr::Block(prefix, Box::new(tail), span, full_span)
}

/// A statement with no effect, dropped when it appears in statement position (`null` left behind
/// by a missing `else`, or by a block that ends in a binding).
fn is_inert(s: &Stmt) -> bool {
    matches!(s, Stmt::Expr(Expr::NullLit(_)))
}

fn stmt_extent(s: &Stmt) -> Span {
    match s {
        Stmt::Val { value, span, .. } | Stmt::Var { value, span, .. } => span.to(value.full_span()),
        Stmt::Replace { value, span, .. } => span.to(value.full_span()),
        Stmt::Expr(e) => e.full_span(),
        other => other.span(),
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

/// Report every `return` that survived lowering.
fn scan_leftovers(module: &mut Module, out: &mut Vec<Diagnostic>) {
    fn visit(e: &mut Expr, depth: usize, out: &mut Vec<Diagnostic>) {
        match e {
            Expr::Return(value, span) => {
                let diag = if depth == 0 {
                    Diagnostic::error(*span, "`return` outside a function")
                        .with_help("`return` leaves the enclosing function; there is none at module level")
                } else {
                    Diagnostic::error(*span, "`return` is only allowed as a statement of a function body")
                        .with_help(
                            "use it as its own statement, or as the body of an `if`/`match` branch \
                             that is itself a statement; it cannot be an operand or call argument",
                        )
                };
                out.push(diag);
                if let Some(v) = value {
                    visit(v, depth, out);
                }
            }
            Expr::Function { .. } => {
                for_each_child_mut(e, &mut |c| visit(c, depth + 1, out));
            }
            _ => for_each_child_mut(e, &mut |c| visit(c, depth, out)),
        }
    }
    for stmt in &mut module.statements {
        match stmt {
            Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => {
                visit(value, 0, out)
            }
            Stmt::Expr(e) => visit(e, 0, out),
            _ => {}
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Parser;
    use lin_common::Severity;

    fn lower(src: &str) -> Lowered {
        let tokens = lin_lex::Lexer::new(src, 0).tokenize();
        let mut parser = Parser::new(tokens).with_source(src);
        let module = parser.parse_module();
        assert!(parser.diagnostics.is_empty(), "parse errors: {:?}", parser.diagnostics);
        lower_returns(&module, false)
    }

    fn contains_return(e: &mut Expr) -> bool {
        let mut found = matches!(e, Expr::Return(..));
        for_each_child_mut(e, &mut |c| found |= contains_return(c));
        found
    }

    fn module_has_return(m: &mut Module) -> bool {
        let mut found = false;
        walk_module_mut(m, &mut |e| found |= matches!(e, Expr::Return(..)));
        found
    }

    fn messages(l: &Lowered) -> Vec<String> {
        l.diagnostics.iter().map(|d| d.message.clone()).collect()
    }

    #[test]
    fn legal_returns_are_eliminated() {
        let mut l = lower(
            "val f = (n: Int32): Int32 =>\n  if n < 0 then return 0\n  val m = n + 1\n  match m\n    is 1 => return 7\n    else => print(m)\n  return m\n",
        );
        assert!(l.diagnostics.is_empty(), "{:?}", messages(&l));
        assert!(!module_has_return(&mut l.module));
    }

    #[test]
    fn every_block_body_records_a_fall_off() {
        let l = lower("val f = (n: Int32) =>\n  val m = n\n  m\nval g = (n: Int32) => n\n");
        assert_eq!(l.fall_offs.len(), 1);
    }

    #[test]
    fn return_at_module_level_is_an_error() {
        let l = lower("return 1\n");
        assert!(messages(&l).iter().any(|m| m.contains("outside a function")), "{:?}", messages(&l));
    }

    #[test]
    fn return_as_an_operand_is_an_error() {
        let l = lower("val f = (n: Int32) =>\n  return 1 + return 2\n");
        assert!(messages(&l).iter().any(|m| m.contains("only allowed as a statement")), "{:?}", messages(&l));
    }

    #[test]
    fn return_in_an_expression_body_is_an_error() {
        let l = lower("val f = (n: Int32) => if n > 0 then return 1 else 2\n");
        assert!(messages(&l).iter().any(|m| m.contains("single-expression function body")), "{:?}", messages(&l));
    }

    #[test]
    fn code_after_return_is_an_unreachable_warning() {
        let l = lower("val f = (n: Int32) =>\n  return n\n  print(n)\n");
        let w: Vec<_> = l.diagnostics.iter().filter(|d| d.severity == Severity::Warning).collect();
        assert_eq!(w.len(), 1, "{:?}", messages(&l));
        assert!(w[0].message.contains("unreachable"));
    }

    #[test]
    fn return_in_a_nested_lambda_belongs_to_the_lambda() {
        let mut l = lower("val f = (xs: Int32[]) =>\n  xs.for(x =>\n    if x < 0 then return\n    print(x)\n  )\n  return 1\n");
        assert!(l.diagnostics.is_empty(), "{:?}", messages(&l));
        assert!(!module_has_return(&mut l.module));
        assert_eq!(l.fall_offs.len(), 1, "only the lambda can fall off");
    }

    #[test]
    fn statements_after_a_fall_through_branch_move_into_it() {
        let mut l = lower("val f = (n: Int32) =>\n  if n > 0 then return 1\n  print(n)\n  return 2\n");
        let Stmt::Val { value: Expr::Function { body, .. }, .. } = &mut l.module.statements[0] else { panic!() };
        assert!(!contains_return(body));
        let Expr::If { else_branch, .. } = &**body else { panic!("expected an if, got {body:?}") };
        assert!(matches!(**else_branch, Expr::Block(..)), "the code after the guard belongs to the else branch");
    }

    #[test]
    fn chained_two_way_fall_through_is_bounded() {
        let mut src = String::from("val f = (n: Int32) =>\n");
        for i in 0..40 {
            src.push_str(&format!(
                "  match n\n    is {i} => print({i})\n    else =>\n      if n > {i} then return {i}\n      print(0)\n"
            ));
        }
        src.push_str("  return 0\n");
        let l = lower(&src);
        assert!(messages(&l).iter().any(|m| m.contains("copy too much code")), "{:?}", messages(&l));
    }
}
