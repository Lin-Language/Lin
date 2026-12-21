//! Whether the local a `val v = name` binding introduces is written through later in its block.

use super::Checker;
use lin_parse::ast::{Expr, Pattern, Stmt};
use lin_parse::return_check::for_each_child;

/// Whether `e` assigns a field or element reached from the local `name` (`name["f"] = ..`).
fn writes_through(name: &str, e: &Expr) -> bool {
    fn root(e: &Expr) -> Option<&str> {
        match e {
            Expr::Ident(n, _) => Some(n),
            Expr::Index { object, .. } => root(object),
            _ => None,
        }
    }
    if let Expr::IndexAssign { object, .. } = e {
        if root(object) == Some(name) {
            return true;
        }
    }
    let mut found = false;
    for_each_child(e, &mut |c| found |= writes_through(name, c));
    found
}

impl Checker {
    /// Before `val v = name` is checked: does the rest of the block write through `v`?
    pub(crate) fn note_alias_written(&mut self, stmt: &Stmt, rest: &[Stmt], block_tail: &Expr) {
        self.alias_written = false;
        let Stmt::Val { pattern: Pattern::Ident(name, _), type_ann: None, value: Expr::Ident(..), .. } = stmt else { return };
        self.alias_written = rest.iter().any(|s| match s {
            Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => writes_through(name, value),
            Stmt::Expr(e) => writes_through(name, e),
            _ => false,
        }) || writes_through(name, block_tail);
    }
}
