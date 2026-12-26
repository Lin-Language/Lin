use super::*;
use crate::compat::{list_retags, number_needs_conversion};

impl Checker {
    /// `value` converted for the written type `want` where its numbers cross one at a time: a function
    /// value's arguments and results, and the items of an iterator.
    pub(super) fn convert_crossing(&mut self, value: TypedExpr, want: &Type) -> TypedExpr {
        let have = value.ty();
        // A literal is typed against the written signature as it is checked.
        if !matches!(have, Type::Function { .. } | Type::Iterator(_)) || matches!(value, TypedExpr::Function { .. }) {
            return value;
        }
        let want = self.expand_named_aliases(want);
        match (&have, &want) {
            (Type::Function { .. }, Type::Function { .. }) if self.function_needs_conversion(&have, &want) => {
                self.adapt_function(value, &want)
            }
            (Type::Function { .. }, Type::Union(members)) => {
                let mut functions = members.iter().filter(|m| matches!(m, Type::Function { .. }));
                match (functions.next(), functions.next()) {
                    (Some(function), None) if self.function_needs_conversion(&have, function) => {
                        let adapted = self.adapt_function(value, function);
                        let (from, span) = (adapted.ty(), adapted.span());
                        TypedExpr::Coerce { expr: Box::new(adapted), from, to: want.clone(), span }
                    }
                    _ => value,
                }
            }
            (Type::Iterator(item), Type::Array(wanted) | Type::Iterator(wanted)) if list_retags(item, wanted) != 0 => {
                let span = value.span();
                let from = Type::Array(item.clone());
                TypedExpr::Retag { from, to: Type::Array(wanted.clone()), expr: Box::new(value), span }
            }
            _ => value,
        }
    }

    /// Convert what each `return` of the function body `expr` hands back for the written type `want`.
    pub(super) fn enter_returns(&mut self, expr: &mut TypedExpr, want: &Type) {
        if matches!(expr, TypedExpr::Function { .. }) {
            return;
        }
        crate::typed_ir::for_each_child_mut(expr, &mut |child| self.enter_returns(child, want));
        if let TypedExpr::Return { value, span } = expr {
            let held = std::mem::replace(&mut **value, TypedExpr::NullLit(*span));
            **value = self.enter_written_union(held, want);
        }
    }

    /// Whether calling a `have` where a `want` is written passes, or returns, a number that has to be
    /// converted.
    fn function_needs_conversion(&self, have: &Type, want: &Type) -> bool {
        let (Type::Function { params: takes, ret: gives, .. }, Type::Function { params: passed, ret: wanted, opaque, .. }) =
            (have, want)
        else {
            return false;
        };
        !opaque
            && (passed.iter().zip(takes).any(|(from, to)| self.value_needs_conversion(from, to))
                || self.value_needs_conversion(gives, wanted))
    }

    fn value_needs_conversion(&self, from: &Type, to: &Type) -> bool {
        let (from, to) = (self.expand_named_aliases(from), self.expand_named_aliases(to));
        match (&from, &to) {
            (Type::Function { .. }, Type::Function { .. }) => self.function_needs_conversion(&from, &to),
            (Type::Iterator(a), Type::Array(b) | Type::Iterator(b)) => list_retags(a, b) != 0,
            _ => number_needs_conversion(&from, &to),
        }
    }

    /// A function of type `want` that calls `value`, converting what crosses in either direction.
    fn adapt_function(&mut self, value: TypedExpr, want: &Type) -> TypedExpr {
        let have = value.ty();
        let (Type::Function { params: takes, ret: gives, .. }, Type::Function { params: passed, ret: wanted, .. }) =
            (&have, want)
        else {
            return value;
        };
        let span = value.span();
        self.env.push_scope();
        let slot = self.env.define("__adapted".to_string(), have.clone(), false);
        let mut params = Vec::new();
        let mut args = Vec::new();
        for (i, ty) in passed.iter().enumerate() {
            let name = format!("__adapted{i}");
            let slot = self.env.define(name.clone(), ty.clone(), false);
            params.push(TypedParam { slot, name, ty: ty.clone(), default: None });
            if let Some(to) = takes.get(i) {
                let arg = TypedExpr::LocalGet { slot, ty: ty.clone(), span };
                args.push(self.enter_written_union(arg, to));
            }
        }
        self.env.pop_scope();
        let call = TypedExpr::Call {
            func: Box::new(TypedExpr::LocalGet { slot, ty: have.clone(), span }),
            args,
            result_type: (**gives).clone(),
            is_tail: false,
            partial: false,
            span,
        };
        let result = self.enter_written_union(call, wanted);
        let bind = |value: TypedExpr| TypedStmt::Val {
            slot,
            name: Some("__adapted".to_string()),
            value,
            ty: have.clone(),
            annotated: false,
            span,
        };
        let adapter = TypedExpr::Function {
            name: None,
            params,
            body: Box::new(result),
            ret_type: (**wanted).clone(),
            captures: vec![Capture { name: "__adapted".to_string(), outer_slot: slot, is_mutable: false, ty: have.clone() }],
            span,
            lambda_id: self.next_lambda_id(),
            thread_bound: false,
        };
        let ty = adapter.ty();
        TypedExpr::Block { stmts: vec![bind(value)], expr: Box::new(adapter), ty, span }
    }
}
