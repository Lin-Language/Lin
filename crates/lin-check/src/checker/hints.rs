//! Advice attached to errors. Everything here runs only once an error exists, and says nothing
//! unless the advice is certain to apply.

use lin_common::{Diagnostic, Severity, Span};
use lin_parse::ast::{Expr, Module, Pattern, Stmt, TypeExpr};

use super::Checker;
use crate::stdlib::Export;
use crate::types::Type;

/// Whether `a` is a likely slip for `b`: one edit (a transposition counts as one), or two in a
/// long name.
pub(crate) fn is_typo(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let shorter = a.len().min(b.len());
    if a == b || shorter < 3 {
        return false;
    }
    let mut rows = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let change = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (rows[i - 1][j] + 1).min(rows[i][j - 1] + 1).min(rows[i - 1][j - 1] + change);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(rows[i - 2][j - 2] + 1);
            }
            rows[i][j] = best;
        }
    }
    rows[a.len()][b.len()] <= if shorter >= 7 { 2 } else { 1 }
}

/// Whether a parameter written `param` is one for a receiver of type `receiver`; `None` where
/// that cannot be told from how it is written.
fn takes(param: &TypeExpr, type_params: &[String], receiver: &Type) -> Option<bool> {
    if let Type::Union(members) = receiver {
        let each: Vec<Option<bool>> = members.iter().map(|m| takes(param, type_params, m)).collect();
        return if each.contains(&Some(false)) { Some(false) } else { each.into_iter().try_fold(true, |a, b| Some(a && b?)) };
    }
    if matches!(receiver, Type::TypeVar(_) | Type::Named(_)) {
        return None;
    }
    let scalar = |t: &Type| {
        matches!(t, Type::Str | Type::StrLit(_) | Type::Bool | Type::IntLit(_)) || t.is_numeric()
    };
    Some(match param {
        TypeExpr::Named(name, _) => {
            if type_params.contains(name) || name == "AnyVal" {
                true
            } else {
                match name.as_str() {
                    "String" => matches!(receiver, Type::Str | Type::StrLit(_)),
                    "Boolean" => matches!(receiver, Type::Bool),
                    "Function" => matches!(receiver, Type::Function { .. }),
                    builtin if BUILTIN_TYPES.contains(&builtin) => receiver.to_string() == *builtin,
                    // An alias: only a scalar is certainly not it.
                    _ if scalar(receiver) => return None,
                    other if receiver.to_string() == other => true,
                    _ => return None,
                }
            }
        }
        TypeExpr::Generic(name, _, _) => match name.as_str() {
            "Iterator" => matches!(receiver, Type::Iterator(_)),
            "Stream" => matches!(receiver, Type::Stream(_)),
            "Shared" => matches!(receiver, Type::Shared(_)),
            "Promise" => matches!(receiver, Type::Promise(_)),
            _ => return None,
        },
        TypeExpr::Array(..) | TypeExpr::FixedArray(..) => {
            matches!(receiver, Type::Array(_) | Type::FixedArray(_))
        }
        TypeExpr::Union(members, _) => {
            let each: Vec<Option<bool>> = members.iter().map(|m| takes(m, type_params, receiver)).collect();
            if each.contains(&Some(true)) {
                true
            } else {
                return each.into_iter().try_fold(false, |a, b| Some(a || b?));
            }
        }
        TypeExpr::Function(..) => matches!(receiver, Type::Function { .. }),
        TypeExpr::Object(..) | TypeExpr::IndexSig(..) => {
            matches!(receiver, Type::Object { .. } | Type::Map { .. })
        }
        _ => return None,
    })
}

const BUILTIN_TYPES: &[&str] = &[
    "String", "Boolean", "Null", "AnyVal", "Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16",
    "UInt32", "UInt64", "Float32", "Float64", "Error", "Function", "Iterator", "Stream", "Promise",
];

/// What a type name from another language is called here.
fn foreign_type_name(name: &str) -> Option<&'static [&'static str]> {
    Some(match name.to_ascii_lowercase().as_str() {
        "string" | "str" => &["String"],
        "int" | "integer" => &["Int32"],
        "number" => &["Int32", "Float64"],
        "float" | "double" => &["Float64"],
        "bool" | "boolean" => &["Boolean"],
        "any" | "object" | "anyval" => &["AnyVal"],
        "null" | "nil" | "none" | "void" | "undefined" => &["Null"],
        _ => return None,
    })
}

fn digits(name: &str) -> String {
    name.chars().filter(char::is_ascii_digit).collect()
}

/// The help for the unknown type `name`, given the declared and imported type names.
fn type_name_help(name: &str, declared: &[&str]) -> Option<String> {
    let only = |found: Vec<&str>| match found[..] {
        [one] => Some(format!("did you mean '{one}'?")),
        _ => None,
    };
    let same_but_case: Vec<&str> =
        declared.iter().copied().filter(|d| d.eq_ignore_ascii_case(name)).collect();
    if !same_but_case.is_empty() {
        return only(same_but_case);
    }
    if let Some(known) = foreign_type_name(name) {
        return match known {
            [one] => Some(format!("did you mean '{one}'?")),
            _ => Some(format!("use '{}'", known.join("' or '"))),
        };
    }
    // `UInt` is one edit from `UInt8`, which is no reason to think it was meant.
    only(
        declared
            .iter()
            .chain(BUILTIN_TYPES)
            .copied()
            .filter(|c| digits(c) == digits(name) && is_typo(name, c))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect(),
    )
}

impl Checker {
    /// Record the parameter names of the functions a module can call by name.
    pub(super) fn record_call_names(&mut self, module: &Module) {
        self.call_names.clear();
        self.std_imports.clear();
        for stmt in &module.statements {
            match stmt {
                Stmt::Val { pattern: Pattern::Ident(name, _), value: Expr::Function { params, .. }, .. } => {
                    let names = params.iter().map(|p| match &p.pattern {
                        Pattern::Ident(n, _) => n.clone(),
                        _ => "_".to_string(),
                    });
                    self.call_names.entry(name.clone()).or_default().push(names.collect());
                }
                Stmt::Import { bindings, path, .. } if path.starts_with("std/") => {
                    for binding in bindings {
                        let local = binding.alias.as_ref().unwrap_or(&binding.name);
                        self.std_imports.insert(local.clone(), (path.clone(), binding.name.clone()));
                    }
                }
                _ => {}
            }
        }
    }

    /// The help for the undefined `name`, called on `receiver` where it was called.
    pub(super) fn undefined_name_help(&self, name: &str, receiver: Option<&Type>) -> Option<String> {
        let close = lin_common::closest_match(name, self.env.all_names().into_iter(), 2);
        let exports: Vec<&Export> = crate::stdlib::exports(name).iter().collect();
        let meant = |s: &str| format!("did you mean '{s}'?");
        if exports.is_empty() {
            return close.map(meant);
        }
        let verdicts: Vec<Option<bool>> = exports
            .iter()
            .map(|e| {
                let first = e.params.first()?.1.as_ref()?;
                takes(first, &e.type_params, receiver?)
            })
            .collect();
        let fitting = verdicts.contains(&Some(true));
        // No export of the name is for this receiver: an import would not help.
        if verdicts.iter().all(|v| *v == Some(false)) {
            return close.map(meant);
        }
        let mut modules: Vec<&str> = exports
            .iter()
            .zip(&verdicts)
            .filter(|(_, v)| !fitting || **v == Some(true))
            .map(|(e, _)| e.module)
            .collect();
        modules.dedup();
        let import = match modules[..] {
            [module] if self.import_sigs.values().any(|(path, _)| path == module) => {
                format!("`{name}` is exported by {module}: add `{name}` to the import from \"{module}\"")
            }
            [module] => {
                format!("`{name}` is exported by {module}: add `import {{ {name} }} from \"{module}\"`")
            }
            _ => format!("`{name}` is exported by {}: import it from the one you mean", modules.join(", ")),
        };
        Some(match close.filter(|c| is_typo(name, c)) {
            Some(close) => format!("{} Otherwise, {import}", meant(close)),
            None => import,
        })
    }

    /// Redo the help of an "undefined function" error knowing what the function was called on.
    pub(super) fn add_receiver_help(&mut self, func: &Expr, args: &[Expr], error: &mut Diagnostic) {
        let Expr::Ident(name, _) = func else { return };
        if error.message != format!("Undefined variable '{name}'") {
            return;
        }
        let Some(receiver) = args.first().and_then(|a| self.type_of_aside(a)) else { return };
        error.help = self.undefined_name_help(name, Some(&receiver));
    }

    /// `p.name` where `p` has the field `name` and nothing else is called `name`.
    pub(super) fn add_field_read_help(&mut self, receiver: &Expr, field: &str, error: &mut Diagnostic) {
        if error.message != format!("Undefined variable '{field}'") {
            return;
        }
        let Some(ty) = self.type_of_aside(receiver) else { return };
        let has_field = |t: &Type| {
            matches!(self.resolve_named_body(t).as_ref().unwrap_or(t), Type::Object { fields, .. } if fields.contains_key(field))
        };
        let all_have = match &ty {
            Type::Union(members) => members.iter().all(has_field),
            other => has_field(other),
        };
        if all_have {
            let value = match receiver {
                Expr::Ident(name, _) => name.as_str(),
                _ => "value",
            };
            error.help = Some(format!("fields are read with {value}[\"{field}\"]"));
        }
    }

    /// The type of `expr`, leaving the checker as it was.
    fn type_of_aside(&mut self, expr: &Expr) -> Option<Type> {
        let snapshot = self.checker_state_snapshot();
        let found = self.infer_expr(expr).ok().map(|typed| typed.ty());
        self.restore_checker_state(snapshot);
        found
    }

    /// An assignment written where a condition belongs.
    pub(super) fn add_condition_help(condition: &Expr, error: &mut Diagnostic) {
        if matches!(condition, Expr::Assign { .. } | Expr::IndexAssign { .. }) {
            error.help = Some("use `==` to compare".to_string());
        }
    }

    pub(super) fn add_type_name_help(&mut self) {
        let declared: Vec<&str> = self.env.type_decls.keys().map(String::as_str).collect();
        for diagnostic in &mut self.diagnostics {
            if diagnostic.severity != Severity::Error || diagnostic.help.is_some() {
                continue;
            }
            let name = diagnostic.message.strip_prefix("Unknown type '").and_then(|m| m.strip_suffix('\''));
            if let Some(name) = name {
                diagnostic.help = type_name_help(name, &declared);
            }
        }
    }

    /// The help for an operator refused because of one member of a union operand.
    pub(super) fn operand_help(&self, sides: [(&Expr, &Type); 2], adding: bool) -> Option<String> {
        let member = |ty: &Type, test: fn(&Type) -> bool| matches!(ty, Type::Union(ts) if ts.iter().any(test));
        let is_string: fn(&Type) -> bool = |t| matches!(t, Type::Str | Type::StrLit(_));
        let is_null: fn(&Type) -> bool = |t| matches!(t, Type::Null);
        for (test, what) in [(is_string, "String"), (is_null, "Null")] {
            if what == "String" && !adding {
                continue;
            }
            let found: Vec<usize> = (0..2).filter(|&i| member(sides[i].1, test)).collect();
            let which = match found[..] {
                [] => continue,
                [0] => "the left operand",
                [1] => "the right operand",
                _ => "each operand",
            };
            let mut help = format!("{which} can be a `{what}`");
            if what == "Null" {
                help = format!("{which} can be `Null`");
                help.push_str(": check it with `!= null` first, or give it a default with `??`");
                return Some(help);
            }
            let list = found.iter().find_map(|&i| {
                let Expr::Index { object, .. } = sides[i].0 else { return None };
                let Expr::Ident(name, _) = object.as_ref() else { return None };
                match self.env.effective_type(name)? {
                    Type::Array(element) => Some((name.clone(), *element)),
                    _ => None,
                }
            });
            if let Some((name, element)) = list {
                help.push_str(&format!(": the elements of `{name}` are `{element}`"));
            }
            return Some(help);
        }
        None
    }

    /// Where exactly one exchange of two arguments makes a refused call type-check, say so.
    pub(super) fn add_swapped_arguments_help(
        &mut self,
        func: &Expr,
        args: &[Expr],
        span: Span,
        error: &mut Diagnostic,
    ) {
        let Expr::Ident(name, _) = func else { return };
        if self.probing_swap || args.len() > 6 || error.help.is_some() {
            return;
        }
        let Some(wrong) = args.iter().position(|a| a.span() == error.span) else { return };
        let errors = |checker: &Self| {
            checker.diagnostics.iter().filter(|d| d.severity == Severity::Error).count()
        };
        let mut swaps = Vec::new();
        self.probing_swap = true;
        for other in (0..args.len()).filter(|&i| i != wrong) {
            let mut swapped = args.to_vec();
            swapped.swap(wrong, other);
            let snapshot = self.checker_state_snapshot();
            let before = errors(self);
            if self.infer_call(func, &swapped, false, span).is_ok() && errors(self) == before {
                swaps.push((wrong.min(other), wrong.max(other)));
            }
            self.restore_checker_state(snapshot);
        }
        self.probing_swap = false;
        let [(first, second)] = swaps[..] else { return };
        let overloads: Vec<Vec<&str>> = match self.std_imports.get(name) {
            Some((path, export)) => crate::stdlib::exports(export)
                .iter()
                .filter(|e| e.module == path)
                .map(|e| e.params.iter().map(|(n, _)| n.as_str()).collect())
                .collect(),
            None => self.call_names.get(name).into_iter().flatten().map(|names| names.iter().map(String::as_str).collect()).collect(),
        };
        let named = match &overloads[..] {
            [names] if names.len() >= args.len() && names[first] != "_" && names[second] != "_" => {
                Some((names[first], names[second]))
            }
            _ => None,
        };
        error.help = Some(match named {
            Some((a, b)) => format!(
                "the arguments look swapped: `{name}` takes `{a}` as argument {} and `{b}` as argument {}",
                first + 1,
                second + 1
            ),
            None => format!("swapping arguments {} and {} would type-check", first + 1, second + 1),
        });
    }
}
