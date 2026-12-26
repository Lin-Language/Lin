//! Advice on a refused module that needs the source around the error: what a value was written as,
//! and which call it was written in. Changes only what is reported.

use std::collections::HashMap;

use lin_common::{Diagnostic, Severity, Span};
use lin_parse::ast::{ArrayElement, Expr, Module, ObjectField, Pattern, Stmt};
use lin_parse::return_check::for_each_child;

use super::Checker;

/// A call by the name it was made with, the receiver of a dot call being its first argument.
struct Call<'a> {
    name: &'a str,
    args: Vec<&'a Expr>,
}

#[derive(Default)]
struct Source<'a> {
    calls: Vec<Call<'a>>,
    exprs: Vec<&'a Expr>,
    /// Each name's bindings: the value of a `val` or `var` written without a type, else nothing.
    bindings: HashMap<&'a str, Vec<Option<&'a Expr>>>,
}

impl<'a> Source<'a> {
    fn stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Val { pattern: Pattern::Ident(name, _), type_ann, value, .. } => {
                self.bindings.entry(name).or_default().push(type_ann.is_none().then_some(value));
                self.expr(value);
            }
            Stmt::Var { name, type_ann, value, .. } => {
                self.bindings.entry(name).or_default().push(type_ann.is_none().then_some(value));
                self.expr(value);
            }
            Stmt::Val { value, .. } | Stmt::Replace { value, .. } => self.expr(value),
            Stmt::Expr(value) => self.expr(value),
            _ => {}
        }
    }

    fn expr(&mut self, expr: &'a Expr) {
        self.exprs.push(expr);
        match expr {
            Expr::Call { func, args, .. } => {
                if let Expr::Ident(name, _) = func.as_ref() {
                    self.calls.push(Call { name, args: args.iter().collect() });
                }
                self.expr(func);
                args.iter().for_each(|a| self.expr(a));
            }
            Expr::DotCall { receiver, method, args, .. } => {
                let args = args.iter().flatten();
                self.calls.push(Call { name: method, args: std::iter::once(receiver.as_ref()).chain(args.clone()).collect() });
                self.expr(receiver);
                args.for_each(|a| self.expr(a));
            }
            Expr::Block(stmts, tail, ..) => {
                stmts.iter().for_each(|s| self.stmt(s));
                self.expr(tail);
            }
            Expr::Function { body, .. } => self.expr(body),
            _ => {
                let mut children = Vec::new();
                for_each_child(expr, &mut |child| children.push(child as *const Expr));
                // SAFETY: every child is borrowed from `expr`, which lives for `'a`.
                children.into_iter().for_each(|child| self.expr(unsafe { &*child }));
            }
        }
    }

    /// Whether `name` at `span` is a function's parameter.
    fn is_parameter(&self, name: &str, span: Span) -> bool {
        self.exprs.iter().any(|e| {
            matches!(e, Expr::Function { params, body, .. }
                if params.iter().any(|p| matches!(&p.pattern, Pattern::Ident(n, _) if n == name)) && contains(body, span))
        })
    }

    /// The only `val` or `var` of this name, when it is written without a type.
    fn unannotated(&self, name: &str) -> Option<&'a Expr> {
        match self.bindings.get(name)?.as_slice() {
            [value] => *value,
            _ => None,
        }
    }
}

/// Whether the value of `expr` is made of text written in it.
fn gives_text(expr: &Expr) -> bool {
    match expr {
        Expr::StringLit(..) => true,
        Expr::Array(elements, ..) => elements.iter().any(|e| matches!(e, ArrayElement::Expr(v) if gives_text(v))),
        Expr::Object(fields, ..) => fields.iter().any(|f| matches!(f, ObjectField::Pair(_, v) if gives_text(v))),
        Expr::If { then_branch, else_branch, .. } => gives_text(then_branch) || gives_text(else_branch),
        Expr::Match { arms, .. } => arms.iter().any(|a| gives_text(&a.body)),
        Expr::Block(_, tail, ..) => gives_text(tail),
        Expr::Function { body, .. } => gives_text(body),
        Expr::Return(Some(value), _) => gives_text(value),
        Expr::DotCall { method, args: Some(args), .. } if matches!(method.as_str(), "map" | "reduce") => {
            args.first().is_some_and(gives_text)
        }
        _ => false,
    }
}

/// `expr` as written, where it is made of literals alone.
pub(super) fn literal_text(expr: &Expr) -> Option<String> {
    Some(match expr {
        Expr::IntLit(n, None, _) => n.to_string(),
        Expr::StringLit(s, _) => format!("{s:?}"),
        Expr::BoolLit(b, _) => b.to_string(),
        Expr::NullLit(_) => "null".to_string(),
        Expr::Array(elements, ..) => {
            let items: Option<Vec<String>> = elements
                .iter()
                .map(|e| match e {
                    ArrayElement::Expr(e) => literal_text(e),
                    _ => None,
                })
                .collect();
            format!("[{}]", items?.join(", "))
        }
        Expr::Object(fields, ..) if fields.is_empty() => "{}".to_string(),
        Expr::Object(fields, ..) => {
            let items: Option<Vec<String>> = fields
                .iter()
                .map(|f| match f {
                    ObjectField::Pair(key, value) => Some(format!("{}: {}", literal_text(key)?, literal_text(value)?)),
                    ObjectField::Spread(_) => None,
                })
                .collect();
            format!("{{ {} }}", items?.join(", "))
        }
        _ => return None,
    })
}

fn contains(expr: &Expr, span: Span) -> bool {
    let outer = expr.full_span();
    outer.file_id == span.file_id && outer.start <= span.start && span.end <= outer.end
}

/// The type the first line of a mismatch says was expected.
fn expected_type(message: &str) -> Option<&str> {
    let first = message.lines().next()?;
    match first.strip_prefix("Expected type ") {
        Some(rest) => rest.split_once(", got ").map(|(expected, _)| expected),
        None => first.split_once(", expected ").map(|(_, expected)| expected),
    }
}

impl Checker {
    pub(super) fn add_source_help(&mut self, module: &Module) {
        if !self.diagnostics.iter().any(|d| d.severity == Severity::Error) {
            return;
        }
        let mut source = Source::default();
        module.statements.iter().for_each(|s| source.stmt(s));
        for diagnostic in self.diagnostics.iter_mut().filter(|d| d.severity == Severity::Error) {
            if let Some(replaced) = untyped_start(&source, diagnostic) {
                *diagnostic = replaced;
            } else if diagnostic.help.is_none() {
                diagnostic.help = index_argument_help(&source, diagnostic)
                    .or_else(|| widened_text_help(&source, diagnostic));
            }
        }
    }
}

/// A `[]` or `{}` handed to `reduce` with nothing to say what it holds, where the callback then
/// meets it as `AnyVal`.
fn untyped_start(source: &Source, diagnostic: &Diagnostic) -> Option<Diagnostic> {
    if !diagnostic.message.contains("AnyVal") {
        return None;
    }
    let (start, written, ty) = source.calls.iter().rev().find_map(|call| {
        let [_, start, callback] = call.args[..] else { return None };
        if call.name != "reduce" || !contains(callback, diagnostic.span) {
            return None;
        }
        match start {
            Expr::Array(elements, ..) if elements.is_empty() => Some((start, "[]", "Int32[]")),
            Expr::Object(fields, ..) if fields.is_empty() => Some((start, "{}", "{ String: Int32 }")),
            _ => None,
        }
    })?;
    Some(
        Diagnostic::error(start.span(), format!("the `{written}` that `reduce` starts from needs a type"))
            .with_help(format!("declare it with the type it is to hold and pass that, e.g. `val start: {ty} = {written}`")),
    )
}

/// A function with an optional second parameter passed where the index is the second argument.
fn index_argument_help(source: &Source, diagnostic: &Diagnostic) -> Option<String> {
    if !diagnostic.message.contains("?) => ") {
        return None;
    }
    source.calls.iter().find_map(|call| {
        let [_, function @ Expr::Ident(name, _)] = call.args[..] else { return None };
        if !matches!(call.name, "map" | "filter" | "for") || function.span() != diagnostic.span {
            return None;
        }
        Some(format!(
            "`{}` passes the index as the second argument, which `{name}` would take as its own: write `x => {name}(x)`",
            call.name
        ))
    })
}

/// Text that became `String` because it was bound without a type, where some choice of text is wanted.
fn widened_text_help(source: &Source, diagnostic: &Diagnostic) -> Option<String> {
    let message = &diagnostic.message;
    if !message.contains("`String` is not assignable to any of: `\"") {
        return None;
    }
    let expected = expected_type(message)?;
    if expected.contains("=>") {
        return None;
    }
    let found = source.exprs.iter().find(|e| e.span() == diagnostic.span)?;
    let (name, element) = match found {
        Expr::Ident(name, _) => (name.as_str(), false),
        Expr::Index { object, .. } => match object.as_ref() {
            Expr::Ident(name, _) => (name.as_str(), true),
            _ => return None,
        },
        _ => return None,
    };
    let list_of = |ty: &str| if ty.contains('|') { format!("({ty})[]") } else { format!("{ty}[]") };
    let shown = |value: &Expr| literal_text(value).unwrap_or_else(|| "...".to_string());

    // A parameter of a callback takes its type from the value the call starts from.
    for call in source.calls.iter().rev() {
        let Some(Expr::Function { params, body, .. }) = call.args.last().copied() else { continue };
        let first = params.first().is_some_and(|p| matches!(&p.pattern, Pattern::Ident(n, _) if n == name) && p.type_ann.is_none());
        if !first || !contains(body, diagnostic.span) {
            continue;
        }
        let (start, ty, at) = match (call.name, &call.args[..]) {
            ("reduce", [_, start, _]) => (*start, expected.to_string(), "start"),
            ("for" | "map" | "filter", [list, _]) => (*list, list_of(expected), "items"),
            _ => return None,
        };
        if !matches!(start, Expr::Array(..) | Expr::Object(..)) || !gives_text(start) {
            break;
        }
        return Some(format!(
            "text written without a type is `String`: declare the value first and use that, e.g. `val {at}: {ty} = {}`",
            shown(start)
        ));
    }

    if source.is_parameter(name, diagnostic.span) {
        return None;
    }
    let value = source.unannotated(name).filter(|value| gives_text(value))?;
    let ty = if element { list_of(expected) } else { expected.to_string() };
    Some(format!(
        "`{name}` has no type written, so the text in it became `String` there: write `val {name}: {ty} = {}`",
        shown(value)
    ))
}
