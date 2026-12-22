//! Warn when parsed JSON (or YAML) is tested with `is` against a type holding a float. `is` converts
//! nothing, and the document writes `1.0` and `1` alike, so the answer depends on the data.

use std::collections::{HashMap, HashSet};

use lin_common::{Diagnostic, Span};

use crate::typed_ir::*;
use crate::types::Type;

use super::thread_globals::{for_each_child, strip_coerce};

/// The stdlib functions that return a freshly parsed document as `AnyVal`.
const PARSERS: &[(&str, &str)] = &[
    ("std/fs", "readJson"),
    ("std/http", "fetchJson"),
    ("std/http", "parseBody"),
    ("std/jq", "jq"),
    ("std/jq", "jqFirst"),
    ("std/yaml", "parse"),
    ("std/yaml", "parseAll"),
];

#[derive(Default)]
struct Walk {
    /// Slots the parsers are imported at.
    parsers: HashSet<usize>,
    /// `val`s bound directly to a parser call.
    parsed: HashSet<usize>,
    warnings: Vec<Diagnostic>,
}

pub(crate) fn warnings(statements: &[TypedStmt]) -> Vec<Diagnostic> {
    let mut walk = Walk::default();
    for stmt in statements {
        if let TypedStmt::Import { path, bindings, .. } = stmt {
            let parsers = bindings.iter().filter(|b| PARSERS.contains(&(path.as_str(), b.name.as_str())));
            walk.parsers.extend(parsers.map(|b| b.slot));
        }
    }
    if !walk.parsers.is_empty() {
        for stmt in statements {
            walk.stmt(stmt);
        }
    }
    walk.warnings
}

impl Walk {
    fn is_parser_call(&self, e: &TypedExpr) -> bool {
        matches!(strip_coerce(e), TypedExpr::Call { func, .. }
            if matches!(strip_coerce(func), TypedExpr::LocalGet { slot, .. } if self.parsers.contains(slot)))
    }

    fn is_parsed(&self, e: &TypedExpr) -> bool {
        self.is_parser_call(e)
            || matches!(strip_coerce(e), TypedExpr::LocalGet { slot, .. } if self.parsed.contains(slot))
    }

    /// Record a `val` of a parser's result. A `var` can be reassigned, so it is not followed.
    fn bind(&mut self, stmt: &TypedStmt) {
        if let TypedStmt::Val { slot, value, .. } = stmt {
            if self.is_parser_call(value) {
                self.parsed.insert(*slot);
            }
        }
    }

    fn stmt(&mut self, stmt: &TypedStmt) {
        self.bind(stmt);
        match stmt {
            TypedStmt::Val { value, .. }
            | TypedStmt::Var { value, .. }
            | TypedStmt::Destructure { value, .. }
            | TypedStmt::ArrayDestructure { value, .. } => self.expr(value),
            TypedStmt::Expr(e) => self.expr(e),
            _ => {}
        }
    }

    fn expr(&mut self, e: &TypedExpr) {
        match e {
            TypedExpr::Block { stmts, .. } => {
                for s in stmts {
                    self.bind(s);
                }
            }
            TypedExpr::Is { expr, pattern, span } if self.is_parsed(expr) => self.test(pattern, *span),
            TypedExpr::Match { scrutinee, arms, .. } if self.is_parsed(scrutinee) => {
                for arm in arms {
                    if let TypedMatchPattern::Is(pattern) = &arm.pattern {
                        self.test(pattern, arm.span);
                    }
                }
            }
            _ => {}
        }
        for_each_child(e, &mut |c| self.expr(c));
    }

    fn test(&mut self, pattern: &TypedPattern, span: Span) {
        let Some(target) = float_test(pattern) else { return };
        let what = match &target {
            Some(ty) => format!("`is {ty}`"),
            None => "this `is` pattern".to_string(),
        };
        let name = target
            .map(|ty| ty.to_string())
            .filter(|n| n.chars().all(char::is_alphanumeric))
            .unwrap_or_else(|| "T".to_string());
        self.warnings.push(
            Diagnostic::warning(
                span,
                format!("{what} fails on parsed data that writes a float as a whole number, such as `1` for `1.0`"),
            )
            .with_help(format!("`is` does not convert numbers; use `{name}.fromJson(value)`, which does")),
        );
    }
}

/// `Some` when `pattern` tests for a float somewhere, with the tested type when it names one.
fn float_test(pattern: &TypedPattern) -> Option<Option<Type>> {
    match pattern {
        TypedPattern::TypeCheck(ty, _) => wants_float(ty, &HashMap::new(), &mut HashSet::new()).then(|| Some(ty.clone())),
        TypedPattern::TypeCheckDeep(ty, named_defs, _) => {
            let defs = named_defs.iter().map(|(n, t)| (n.as_str(), t)).collect();
            wants_float(ty, &defs, &mut HashSet::new()).then(|| Some(ty.clone()))
        }
        TypedPattern::Object { fields, .. } => {
            fields.iter().any(|f| f.type_test.as_deref().and_then(float_test).is_some()).then_some(None)
        }
        TypedPattern::Array { elements, .. } => elements.iter().any(|p| float_test(p).is_some()).then_some(None),
        _ => None,
    }
}

/// Whether a value of `ty` needs a float somewhere an integer is not also accepted.
fn wants_float<'a>(ty: &'a Type, defs: &HashMap<&str, &'a Type>, seen: &mut HashSet<String>) -> bool {
    match ty {
        Type::Float32 | Type::Float64 => true,
        Type::Array(elem) => wants_float(elem, defs, seen),
        Type::Map { value, .. } => wants_float(value, defs, seen),
        Type::FixedArray(elems) => elems.iter().any(|t| wants_float(t, defs, seen)),
        Type::Object { fields, .. } => fields.values().any(|t| wants_float(t, defs, seen)),
        Type::Union(members) => {
            !members.iter().any(|m| m.is_numeric() && !matches!(m, Type::Float32 | Type::Float64))
                && members.iter().any(|m| wants_float(m, defs, seen))
        }
        Type::Named(n) => {
            seen.insert(n.clone()) && defs.get(n.as_str()).is_some_and(|body| wants_float(body, defs, seen))
        }
        _ => false,
    }
}
