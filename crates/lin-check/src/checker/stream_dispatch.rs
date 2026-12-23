//! A `std/iter` combinator over a value that may or may not be a stream (`T[] | Stream`). The eager
//! and the lazy forms are different code, so the call is checked once for each and the choice is
//! made at run time. A combinator used as a value has only the eager form, so its type takes no
//! stream.

use super::*;

/// The type of an argument before the coercion to its parameter.
fn source_of(arg: &TypedExpr) -> (&TypedExpr, Type) {
    match arg {
        TypedExpr::Coerce { expr, from, .. } => (expr, from.clone()),
        other => (other, other.ty()),
    }
}

/// `(rest, streams)` of a union with both stream and other members.
fn split_stream(ty: &Type) -> Option<(Type, Type)> {
    let Type::Union(members) = ty else { return None };
    let (streams, rest): (Vec<Type>, Vec<Type>) =
        members.iter().cloned().partition(|t| matches!(t, Type::Stream(_)));
    (!streams.is_empty() && !rest.is_empty())
        .then(|| (Type::flatten_union(rest), Type::flatten_union(streams)))
}

/// `ty` with each `Stream<E>` replaced by `Iterator<E>`: the same union representation, and a
/// stream is no longer accepted.
fn without_stream(ty: &Type) -> Type {
    match ty {
        Type::Stream(elem) => Type::Iterator(elem.clone()),
        Type::Union(members) => Type::flatten_union(members.iter().map(without_stream).collect()),
        other => other.clone(),
    }
}

impl Checker {
    fn std_iter_export(&self, local_name: &str) -> Option<&str> {
        let (module, export) = self.import_origins.get(local_name)?;
        let lazy = super::call::is_std_iter_stream_combinator(export) || export == "findMap";
        (module == "std/iter" && lazy && !self.lenient_json).then_some(export.as_str())
    }

    /// The type of a `std/iter` combinator used as a value rather than called.
    pub(crate) fn eager_value_type(&self, local_name: &str, value: TypedExpr) -> TypedExpr {
        if self.std_iter_export(local_name).is_none() {
            return value;
        }
        match value {
            TypedExpr::LocalGet { slot, mut ty, span } => {
                if let Type::Function { params, .. } = &mut ty {
                    for param in params.iter_mut() {
                        *param = without_stream(param);
                    }
                }
                TypedExpr::LocalGet { slot, ty, span }
            }
            other => other,
        }
    }

    /// Whether `func` applied to `source` is a `std/iter` call that has to choose between the eager
    /// and the lazy form at run time.
    pub(crate) fn splits_on_stream(&self, func: &Expr, source: &TypedExpr) -> bool {
        matches!(func, Expr::Ident(name, _) if self.std_iter_export(name).is_some())
            && split_stream(&source_of(source).1).is_some()
    }

    /// Type the call as `if source is <not a stream> then eager else lazy`.
    pub(crate) fn split_call_on_stream(
        &mut self,
        func: &Expr,
        args: &[Expr],
        span: Span,
        source: TypedExpr,
    ) -> Result<TypedExpr, Diagnostic> {
        let (value, ty) = source_of(&source);
        let Some((rest, stream)) = split_stream(&ty) else {
            unreachable!("the source was split on")
        };

        self.env.push_scope();
        let mut call_args = args.to_vec();
        // A source that is not already a name is bound to one, so it is evaluated once.
        let mut stmts = Vec::new();
        if !matches!(args[0], Expr::Ident(..)) {
            let name = format!("__source{}", args[0].span().start);
            let slot = self.env.define(name.clone(), ty.clone(), false);
            stmts.push(TypedStmt::Val {
                slot,
                name: None,
                value: value.clone(),
                ty,
                annotated: false,
                span: args[0].span(),
            });
            call_args[0] = Expr::Ident(name, args[0].span());
        }
        let result = self.stream_branches(func, &call_args, rest, stream, span);
        self.env.pop_scope();
        let branch = result?;
        if stmts.is_empty() {
            return Ok(branch);
        }
        let ty = branch.ty();
        Ok(TypedExpr::Block { stmts, expr: Box::new(branch), ty, span })
    }

    fn stream_branches(
        &mut self,
        func: &Expr,
        args: &[Expr],
        rest: Type,
        stream: Type,
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        let Expr::Ident(name, name_span) = &args[0] else {
            unreachable!("the source is a name")
        };
        let test = self.infer_ident(name, *name_span)?;
        let info = self.env.lookup(name).expect("an inferred name is bound");
        let (slot, mutable) = (info.slot, info.mutable);
        let declared = info.declared_ty.clone().unwrap_or_else(|| info.ty.clone());
        let mut branch = |checker: &mut Self, ty: Type| {
            checker.env.push_scope();
            checker.env.define_narrowed(name.clone(), ty, slot, mutable, declared.clone());
            let typed = checker.infer_call(func, args, false, span);
            checker.env.pop_scope();
            typed
        };
        let first = self.diagnostics.len();
        let eager = branch(self, rest.clone())?;
        let second = self.diagnostics.len();
        let lazy = branch(self, stream)?;
        // Both branches check the same callbacks: report what they both found once.
        let repeated = self.diagnostics.split_off(second);
        for diagnostic in repeated {
            let seen = self.diagnostics[first..second]
                .iter()
                .any(|d| d.message == diagnostic.message && d.span == diagnostic.span);
            if !seen {
                self.diagnostics.push(diagnostic);
            }
        }
        let result_type = Type::flatten_union(vec![eager.ty(), lazy.ty()]);
        Ok(TypedExpr::If {
            cond: Box::new(TypedExpr::Is {
                expr: Box::new(test),
                pattern: TypedPattern::TypeCheck(rest, span),
                span,
            }),
            then_br: Box::new(eager),
            else_br: Box::new(lazy),
            result_type,
            span,
        })
    }
}
