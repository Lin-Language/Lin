//! A record-literal seed that a callback may replace with an element of an inline record array parameter.

use super::Checker;
use crate::types::Type;
use crate::typed_ir::TypedExpr;
use lin_parse::ast::Expr;
use std::collections::HashMap;

impl Checker {
    /// `xs.reduce({ "v": 0 }, (acc, x) => if x["v"] > acc["v"] then x else acc)` over an inline record
    /// array parameter: the type parameter the seed fixes is also what the callback returns, and the
    /// callback is handed the caller's records. The type parameter is then the join of the seed's record
    /// and the hidden record, so a result that is an element is the caller's own record rather than a
    /// copy cut down to the seed's type, and a result that is the seed is the fresh record.
    pub(crate) fn join_seed_with_hidden_elements(
        &self,
        params: &[Type],
        args: &[Expr],
        typed: &[Option<TypedExpr>],
        subs: &mut HashMap<u32, Type>,
    ) {
        for (i, p) in params.iter().enumerate() {
            let Type::TypeVar(seed_var) = p else { continue };
            if *seed_var == u32::MAX || !matches!(args.get(i), Some(Expr::Object(..))) {
                continue;
            }
            let Some(seed @ Type::Object { .. }) = subs.get(seed_var).cloned() else { continue };
            let returned_by_callback = params.iter().any(|q| matches!(q, Type::Function { ret, .. } if **ret == *p));
            if !returned_by_callback {
                continue;
            }
            let hidden = typed.iter().enumerate().filter(|(j, _)| *j != i).find_map(|(_, t)| {
                let id = crate::compat::hidden_leaf_id(&t.as_ref()?.ty())?;
                (crate::compat::is_rigid_type_param(id)).then_some(id)
            });
            let Some(hidden) = hidden else { continue };
            subs.insert(*seed_var, Type::flatten_union(vec![seed, Type::TypeVar(hidden)]));
        }
    }
}
