use lin_common::{Diagnostic, Span};
use lin_parse::ast::Pattern;

use super::Checker;
use crate::types::Type;

impl Checker {
    /// Reject a destructuring pattern that no value of `ty` could satisfy. A union passes where any
    /// member does: a member without the key reads as null.
    pub(super) fn require_destructurable(&self, pattern: &Pattern, ty: &Type, span: Span) -> Result<(), Diagnostic> {
        let (kind, wanted) = match pattern {
            Pattern::Object(..) => ("object", None),
            Pattern::Array(elements, _, _) => ("array", Some(elements.len())),
            _ => return Ok(()),
        };
        if self.destructurable(ty, wanted) {
            return Ok(());
        }
        let mut message = format!("Cannot destructure non-{kind} type {ty}");
        if let (Some(wanted), Type::FixedArray(types)) = (wanted, self.resolve_named_body(ty).as_ref().unwrap_or(ty)) {
            message = format!("this pattern takes {wanted} elements, but {ty} has {}", types.len());
        }
        Err(Diagnostic::error(span, message))
    }

    /// Whether some value of `ty` has keys (`wanted` is `None`) or that many elements.
    fn destructurable(&self, ty: &Type, wanted: Option<usize>) -> bool {
        let resolved = self.resolve_named_body(ty);
        match resolved.as_ref().unwrap_or(ty) {
            Type::Union(members) => members.iter().any(|m| self.destructurable(m, wanted)),
            Type::TypeVar(_) | Type::Named(_) | Type::Never => true,
            Type::Object { .. } | Type::Map { .. } => wanted.is_none(),
            Type::Array(_) => wanted.is_some(),
            Type::FixedArray(types) => wanted.is_some_and(|n| n <= types.len()),
            _ => false,
        }
    }
}
