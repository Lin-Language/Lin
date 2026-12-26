use super::*;

impl Checker {
    /// Contextual widening (spec §21) of the numbers a literal holds, for a lambda's result whose
    /// expected type is fixed by its caller. Only fresh literals are rewritten: no value is rebuilt
    /// or loses a field, and a body that is not a literal keeps the type it has.
    pub(crate) fn widen_literal_result(&mut self, typed: TypedExpr, expected: &Type) -> TypedExpr {
        match typed {
            TypedExpr::Block { stmts, expr, ty, span } => {
                let expr = self.widen_literal_result(*expr, expected);
                let ty = if matches!(ty, Type::Never) { ty } else { expr.ty() };
                TypedExpr::Block { stmts, expr: Box::new(expr), ty, span }
            }
            TypedExpr::If { cond, then_br, else_br, result_type, span } => {
                let before = (then_br.ty(), else_br.ty());
                let then_br = Box::new(self.widen_literal_result(*then_br, expected));
                let else_br = Box::new(self.widen_literal_result(*else_br, expected));
                let result_type = if (then_br.ty(), else_br.ty()) == before {
                    result_type
                } else {
                    self.join_widened([then_br.ty(), else_br.ty()].into_iter(), result_type)
                };
                TypedExpr::If { cond, then_br, else_br, result_type, span }
            }
            TypedExpr::Match { scrutinee, mut arms, result_type, span } => {
                let mut changed = false;
                for arm in &mut arms {
                    let before = arm.body.ty();
                    let body = std::mem::replace(&mut arm.body, TypedExpr::NullLit(span));
                    arm.body = self.widen_literal_result(body, expected);
                    changed |= arm.body.ty() != before;
                }
                let result_type = if changed {
                    self.join_widened(arms.iter().map(|a| a.body.ty()), result_type)
                } else {
                    result_type
                };
                TypedExpr::Match { scrutinee, arms, result_type, span }
            }
            TypedExpr::Coerce { expr, from, to, span } => {
                let before = expr.ty();
                let expr = self.widen_literal_result((*expr).clone(), expected);
                if expr.ty() == before {
                    TypedExpr::Coerce { expr: Box::new(expr), from, to, span }
                } else {
                    expr
                }
            }
            TypedExpr::MakeObject { mut fields, spreads, mut computed_fields, order, spread_shadows, mut ty, span } => {
                let target = self.literal_member(expected, |t| matches!(t, Type::Object { .. } | Type::Map { .. }));
                match &target {
                    Some(Type::Object { fields: wanted, .. }) => {
                        for (name, value) in &mut fields {
                            let Some(want) = wanted.get(name.as_str()) else { continue };
                            let before = value.ty();
                            let taken = std::mem::replace(value, TypedExpr::NullLit(span));
                            *value = self.widen_literal_entry(taken, want);
                            if let Type::Object { fields: have, .. } = &mut ty {
                                if let Some(slot) = have.get_mut(name.as_str()) {
                                    if *slot == before {
                                        *slot = value.ty();
                                    }
                                }
                            }
                        }
                    }
                    Some(Type::Map { value: want, .. }) => {
                        let values = fields.iter_mut().map(|(_, v)| v).chain(computed_fields.iter_mut().map(|(_, v)| v));
                        for value in values {
                            let taken = std::mem::replace(value, TypedExpr::NullLit(span));
                            *value = self.widen_literal_entry(taken, want);
                        }
                        if spreads.is_empty() {
                            let types: Vec<Type> = fields.iter().map(|(_, v)| v.ty()).chain(computed_fields.iter().map(|(_, v)| v.ty())).collect();
                            if !types.is_empty() && types.iter().all(|t| t == &**want) {
                                match &mut ty {
                                    Type::Map { value, .. } => *value = want.clone(),
                                    Type::Object { fields: have, .. } => have.values_mut().for_each(|t| *t = (**want).clone()),
                                    _ => {}
                                }
                            }
                        }
                    }
                    _ => {}
                }
                TypedExpr::MakeObject { fields, spreads, computed_fields, order, spread_shadows, ty, span }
            }
            TypedExpr::MakeArray { mut elements, spreads, mut ty, span } => {
                let target = self.literal_member(expected, |t| matches!(t, Type::Array(_) | Type::FixedArray(_)));
                if spreads.is_empty() {
                    let count = elements.len();
                    for (i, element) in elements.iter_mut().enumerate() {
                        let want = match &target {
                            Some(Type::Array(want)) => &**want,
                            Some(Type::FixedArray(wants)) if wants.len() == count => &wants[i],
                            _ => continue,
                        };
                        let taken = std::mem::replace(element, TypedExpr::NullLit(span));
                        *element = self.widen_literal_entry(taken, want);
                    }
                    match &mut ty {
                        Type::Array(have) => {
                            if let Some(first) = elements.first().map(|e| e.ty()) {
                                if elements.iter().all(|e| e.ty() == first) {
                                    **have = first;
                                }
                            }
                        }
                        Type::FixedArray(have) if have.len() == count => {
                            *have = elements.iter().map(|e| e.ty()).collect();
                        }
                        _ => {}
                    }
                }
                TypedExpr::MakeArray { elements, spreads, ty, span }
            }
            other => other,
        }
    }

    /// Type a lambda's body towards the result its caller fixes, keeping the attempt only if it
    /// produces that result. A lambda that failed once is not tried again, so nests stay linear.
    pub(super) fn try_result_type(
        &mut self,
        lambda: Span,
        expected: &Type,
        attempt: impl FnOnce(&mut Self) -> Result<TypedExpr, Diagnostic>,
    ) -> Option<TypedExpr> {
        let key = (lambda.file_id, lambda.start, lambda.end);
        if self.failed_result_types.contains(&key) {
            return None;
        }
        let snapshot = self.checker_state_snapshot();
        match attempt(self) {
            Ok(typed) if self.types_compatible(&typed.ty(), expected) => Some(typed),
            _ => {
                self.restore_checker_state(snapshot);
                self.failed_result_types.insert(key);
                None
            }
        }
    }

    /// A result that differs from the expected one only in the widths of its numbers is checked
    /// against it, which reaches the calls inside it that no literal rewrite can.
    pub(super) fn check_result_of_other_widths(&mut self, typed: TypedExpr, body: &Expr, expected: &Type, lambda: Span) -> TypedExpr {
        let have = typed.ty();
        if matches!(have, Type::Never) || self.types_compatible(&have, expected) || !self.differs_only_in_widths(&have, expected, &mut 1000) {
            return typed;
        }
        self.try_result_type(lambda, expected, |checker| checker.check_expr(body, expected)).unwrap_or(typed)
    }

    /// `steps` bounds the walk of recursive types.
    fn differs_only_in_widths(&self, have: &Type, want: &Type, steps: &mut u32) -> bool {
        if have == want {
            return true;
        }
        if *steps == 0 {
            return false;
        }
        *steps -= 1;
        let mut deeper = |h: &Type, w: &Type| self.differs_only_in_widths(h, w, steps);
        match (self.expand_named_aliases(have), self.expand_named_aliases(want)) {
            // The element of an empty literal.
            (Type::Never, _) => true,
            (Type::Union(members), w) => members.iter().all(|m| deeper(m, &w)),
            (h, Type::Union(members)) => members.iter().any(|m| deeper(&h, m)),
            (h, w) if h.is_numeric() && w.is_numeric() => true,
            (Type::Array(h), Type::Array(w)) => deeper(&h, &w),
            (Type::Map { value: h, .. }, Type::Map { value: w, .. }) => deeper(&h, &w),
            (Type::FixedArray(h), Type::FixedArray(w)) => h.len() == w.len() && h.iter().zip(&w).all(|(h, w)| deeper(h, w)),
            (Type::Object { fields: h, .. }, Type::Object { fields: w, .. }) => {
                h.len() == w.len() && h.iter().all(|(k, h)| w.get(k).is_some_and(|w| deeper(h, w)))
            }
            (h, w) => h == w,
        }
    }

    /// Whether a value of `ty` holds numbers inside it.
    pub(super) fn holds_numbers(&self, ty: &Type) -> bool {
        fn walk(checker: &Checker, ty: &Type, seen: &mut std::collections::HashSet<String>) -> bool {
            if let Type::Named(name) = ty {
                if !seen.insert(name.clone()) {
                    return false;
                }
            }
            let mut inside = |t: &Type| t.is_numeric() || walk(checker, t, seen);
            match checker.expand_named_aliases(ty) {
                Type::Array(t) | Type::Map { value: t, .. } => inside(&t),
                Type::FixedArray(ts) | Type::Union(ts) => ts.iter().any(inside),
                Type::Object { fields, .. } => fields.values().any(inside),
                _ => false,
            }
        }
        walk(self, ty, &mut Default::default())
    }

    fn join_widened(&self, types: impl Iterator<Item = Type>, otherwise: Type) -> Type {
        types.reduce(|a, b| self.join_branch_types(a, b)).unwrap_or(otherwise)
    }

    /// The one member of `expected` a literal of this shape can be, if there is exactly one.
    fn literal_member(&self, expected: &Type, shape: impl Fn(&Type) -> bool) -> Option<Type> {
        match self.expand_named_aliases(expected) {
            Type::Union(members) => {
                let mut fitting = members.iter().map(|m| self.expand_named_aliases(m)).filter(|m| shape(m));
                let only = fitting.next()?;
                fitting.next().is_none().then_some(only)
            }
            t => shape(&t).then_some(t),
        }
    }

    fn widen_literal_entry(&mut self, value: TypedExpr, want: &Type) -> TypedExpr {
        let numeric = self.literal_member(want, |t| t.is_numeric());
        let Some(want_number) = numeric else { return self.widen_literal_result(value, want) };
        let value = Self::widen_arith_to(value, &want_number);
        let have = value.ty();
        if have == want_number || !have.is_numeric() {
            return value;
        }
        if let TypedExpr::IntLit(v, _, span) = value {
            if let Some((lo, hi)) = integer_range(&want_number) {
                if (v as i128) >= lo && (v as i128) <= hi {
                    return TypedExpr::IntLit(v, want_number, span);
                }
                return value;
            }
        }
        let widens = if want_number.is_integer() {
            Self::int_widens_into(&have, &want_number)
        } else {
            have.is_integer() || have.bit_width() <= want_number.bit_width()
        };
        if widens {
            TypedExpr::Coerce { span: value.span(), from: have, to: want_number, expr: Box::new(value) }
        } else {
            value
        }
    }
}
