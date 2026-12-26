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
                let expr = self.widen_literal_result(*expr, expected);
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
                        let before: Vec<Type> = fields.iter().map(|(_, v)| v.ty()).chain(computed_fields.iter().map(|(_, v)| v.ty())).collect();
                        let values = fields.iter_mut().map(|(_, v)| v).chain(computed_fields.iter_mut().map(|(_, v)| v));
                        for value in values {
                            let taken = std::mem::replace(value, TypedExpr::NullLit(span));
                            *value = self.widen_literal_entry(taken, want);
                        }
                        if spreads.is_empty() {
                            let types: Vec<Type> = fields.iter().map(|(_, v)| v.ty()).chain(computed_fields.iter().map(|(_, v)| v.ty())).collect();
                            if types != before && types.iter().all(|t| t == &**want) {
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
                    let before: Vec<Type> = elements.iter().map(|e| e.ty()).collect();
                    for (i, element) in elements.iter_mut().enumerate() {
                        let want = match &target {
                            Some(Type::Array(want)) => &**want,
                            Some(Type::FixedArray(wants)) if wants.len() == count => &wants[i],
                            _ => continue,
                        };
                        let taken = std::mem::replace(element, TypedExpr::NullLit(span));
                        *element = self.widen_literal_entry(taken, want);
                    }
                    let changed = elements.iter().map(|e| e.ty()).ne(before);
                    match &mut ty {
                        _ if !changed => {}
                        Type::Array(have) => {
                            if let Some(first) = elements.first().map(|e| e.ty()) {
                                if elements.iter().all(|e| e.ty() == first) {
                                    **have = first;
                                } else if let Some(Type::Array(want)) = &target {
                                    if elements.iter().all(|e| self.types_compatible(&e.ty(), want)) {
                                        *have = want.clone();
                                    }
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
        // Towards a type parameter of an enclosing function there is nothing to aim at.
        if holds_type_param(expected) || self.failed_result_types.contains(&key) {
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

    /// A result that differs from the expected one only in what its literals may be taken as (the
    /// widths of numbers, the literal type of a string) is checked against it, which reaches what no
    /// rewrite can.
    pub(super) fn check_result_of_other_literals(&mut self, typed: TypedExpr, body: &Expr, expected: &Type, lambda: Span) -> TypedExpr {
        let have = typed.ty();
        if matches!(have, Type::Never) || self.types_compatible(&have, expected) || !self.differs_only_in_literals(&have, expected, &mut 1000) {
            return typed;
        }
        self.try_result_type(lambda, expected, |checker| checker.check_expr(body, expected)).unwrap_or(typed)
    }

    /// Where each case of what `call` produced fits one member of the expected union, but for what
    /// its literals may be taken as, those members alone fix the call's result.
    pub(super) fn check_call_against_members(&mut self, call: &Expr, have: &Type, expected: &Type) -> Option<TypedExpr> {
        let Type::Union(members) = self.expand_named_aliases(expected) else { return None };
        let cases = match self.expand_named_aliases(have) {
            Type::Union(cases) => cases,
            case => vec![case],
        };
        let mut wanted = Vec::new();
        for case in &cases {
            let mut fitting = members.iter().filter(|m| self.differs_only_in_literals(case, m, &mut 1000));
            let only = fitting.next()?;
            if fitting.next().is_some() {
                return None;
            }
            wanted.push(only.clone());
        }
        let wanted = Type::flatten_union(wanted);
        if matches!(&wanted, Type::Union(w) if w.len() == members.len()) {
            return None;
        }
        self.try_result_type(call.span(), &wanted, |checker| checker.check_expr(call, &wanted))
    }

    /// A one-expression body that cannot be typed by itself is checked against the declared
    /// return, as the same expression is after `return`.
    pub(super) fn infer_body(&mut self, body: &Expr, declared: Option<&Type>) -> Result<TypedExpr, Diagnostic> {
        let Some(declared) = declared else { return self.infer_expr(body) };
        if matches!(body, Expr::Block(stmts, ..) if !stmts.is_empty()) {
            return self.infer_expr(body);
        }
        let snapshot = self.checker_state_snapshot();
        match self.infer_expr(body) {
            Ok(typed) => Ok(typed),
            Err(error) => {
                self.restore_checker_state(snapshot);
                self.check_again(body, error, |checker| checker.check_expr(body, declared), declared)
            }
        }
    }

    /// Try `expr`, which failed with `error`, towards `expected`. The first error is reported where
    /// that fails too, and an expression is tried only once, so that nests do not multiply the work.
    pub(super) fn check_again(
        &mut self,
        expr: &Expr,
        error: Diagnostic,
        attempt: impl FnOnce(&mut Self) -> Result<TypedExpr, Diagnostic>,
        expected: &Type,
    ) -> Result<TypedExpr, Diagnostic> {
        let span = expr.span();
        let key = (span.file_id, span.start, span.end);
        if self.failed_checks.contains(&key) {
            return Err(error);
        }
        let errors = |checker: &Self| {
            checker.diagnostics.iter().filter(|d| d.severity == lin_common::Severity::Error).count()
        };
        let snapshot = self.checker_state_snapshot();
        let before = errors(self);
        let pushing = std::mem::replace(&mut self.push_lists, true);
        let attempted = attempt(self);
        self.push_lists = pushing;
        match attempted {
            Ok(typed) if errors(self) == before && self.types_compatible(&typed.ty(), expected) => Ok(typed),
            _ => {
                self.restore_checker_state(snapshot);
                self.failed_checks.insert(key);
                Err(error)
            }
        }
    }

    /// `steps` bounds the walk of recursive types.
    fn differs_only_in_literals(&self, have: &Type, want: &Type, steps: &mut u32) -> bool {
        if have == want {
            return true;
        }
        if *steps == 0 {
            return false;
        }
        *steps -= 1;
        let mut deeper = |h: &Type, w: &Type| self.differs_only_in_literals(h, w, steps);
        match (self.expand_named_aliases(have), self.expand_named_aliases(want)) {
            // The element of an empty literal.
            (Type::Never, _) => true,
            (Type::Union(members), w) => members.iter().all(|m| deeper(m, &w)),
            (h, Type::Union(members)) => members.iter().any(|m| deeper(&h, m)),
            (Type::Object { fields: h, .. }, Type::Map { value: w, .. }) => h.values().all(|h| deeper(h, &w)),
            (h, w) if h.is_numeric() && w.is_numeric() => true,
            (Type::Str, Type::StrLit(_)) => true,
            (h, Type::IntLit(_)) if h.is_integer() => true,
            (Type::Array(h), Type::Array(w)) => deeper(&h, &w),
            (Type::Map { value: h, .. }, Type::Map { value: w, .. }) => deeper(&h, &w),
            (Type::FixedArray(h), Type::FixedArray(w)) => h.len() == w.len() && h.iter().zip(&w).all(|(h, w)| deeper(h, w)),
            (Type::Object { fields: h, .. }, Type::Object { fields: w, .. }) => {
                // A field left out may be an omitted `Null`, and an extra one is dropped, as under an annotation.
                h.iter().all(|(k, h)| w.get(k).map_or(true, |w| deeper(h, w)))
                    && w.iter().all(|(k, w)| h.contains_key(k) || self.types_compatible(&Type::Null, w))
            }
            (h, w) => h == w,
        }
    }

    /// Whether a value of `ty` holds numbers inside it.
    pub(super) fn holds_numbers(&self, ty: &Type) -> bool {
        // Each alias is walked once, wherever it is met, so a recursive type ends.
        fn walk(checker: &Checker, ty: &Type, seen: &mut std::collections::HashSet<String>) -> bool {
            let mut inside = |t: &Type| t.is_numeric() || walk(checker, t, seen);
            match ty {
                Type::Named(name) => {
                    seen.insert(name.clone()) && {
                        let resolved = checker.expand_named_aliases(ty);
                        !matches!(resolved, Type::Named(_)) && walk(checker, &resolved, seen)
                    }
                }
                Type::Array(t) | Type::Map { value: t, .. } => inside(t),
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

    /// The one widening rule for a value put where `expected` is written or fixed (spec §21): an
    /// integer expression is computed in the slot's integer type, and so is each one a literal holds.
    pub(crate) fn widen_to_expected(&mut self, typed: TypedExpr, expected: &Type) -> TypedExpr {
        let typed = self.convert_crossing(typed, expected);
        if !may_widen(&typed) || !expected.is_numeric() && !self.holds_numbers(expected) {
            return typed;
        }
        self.widen_literal_entry(typed, expected)
    }

    /// Convert the numbers of `value` for a written union `want`. Unlike
    /// [`Self::widen_to_expected`] it leaves the width arithmetic is computed at alone.
    pub(super) fn enter_written_union(&mut self, value: TypedExpr, want: &Type) -> TypedExpr {
        let value = self.convert_crossing(value, want);
        let value = self.enter_branches(value, want, Self::enter_written_union);
        self.enter_union(value, want)
    }

    fn widen_literal_entry(&mut self, value: TypedExpr, want: &Type) -> TypedExpr {
        let value = self.enter_branches(value, want, Self::widen_to_expected);
        let value = self.retype_numbers(value, want);
        self.enter_union(value, want)
    }

    /// The branches of a choice written where a union is are each written there, whatever type the
    /// choice was given on its own.
    fn enter_branches(&mut self, value: TypedExpr, want: &Type, leaf: fn(&mut Self, TypedExpr, &Type) -> TypedExpr) -> TypedExpr {
        if !matches!(value, TypedExpr::If { .. } | TypedExpr::Match { .. } | TypedExpr::Block { .. }) {
            return value;
        }
        let want = self.expand_named_aliases(want);
        if !matches!(&want, Type::Union(members) if members.iter().any(|m| m.is_numeric())) {
            return value;
        }
        let mut changed = false;
        let mut enter = |checker: &mut Self, branch: TypedExpr| {
            let before = branch.ty();
            let branch = leaf(checker, branch, &want);
            changed |= branch.ty() != before;
            branch
        };
        match value {
            TypedExpr::Block { stmts, expr, ty, span } => {
                let expr = enter(self, *expr);
                let ty = if changed { expr.ty() } else { ty };
                TypedExpr::Block { stmts, expr: Box::new(expr), ty, span }
            }
            TypedExpr::If { cond, then_br, else_br, result_type, span } => {
                let then_br = Box::new(enter(self, *then_br));
                let else_br = Box::new(enter(self, *else_br));
                let fits = self.takes_every_member(&then_br.ty(), &want) && self.takes_every_member(&else_br.ty(), &want);
                let result_type = if changed && fits { want.clone() } else { result_type };
                TypedExpr::If { cond, then_br, else_br, result_type, span }
            }
            TypedExpr::Match { scrutinee, mut arms, result_type, span } => {
                for arm in &mut arms {
                    let body = std::mem::replace(&mut arm.body, TypedExpr::NullLit(span));
                    arm.body = enter(self, body);
                }
                let fits = arms.iter().all(|arm| self.takes_every_member(&arm.body.ty(), &want));
                let result_type = if changed && fits { want.clone() } else { result_type };
                TypedExpr::Match { scrutinee, arms, result_type, span }
            }
            other => other,
        }
    }

    /// A number going into a union that lacks its type, directly or as a member of another union, is
    /// converted on the way. Only a union the program writes is entered through here.
    fn enter_union(&self, value: TypedExpr, want: &Type) -> TypedExpr {
        let want = self.expand_named_aliases(want);
        let Type::Union(members) = &want else { return value };
        let have = value.ty();
        let span = value.span();
        if let Some(member) = crate::compat::number_member(&have, members) {
            let number = TypedExpr::Coerce { from: have, to: member.clone(), expr: Box::new(value), span };
            return TypedExpr::Coerce { from: member.clone(), to: want.clone(), expr: Box::new(number), span };
        }
        if crate::compat::number_retags(&have, &want) != 0 && self.takes_every_member(&have, &want) {
            return TypedExpr::Retag { from: have, to: want, expr: Box::new(value), span };
        }
        value
    }

    /// A function's results are converted together: where one of them, returned early or falling off
    /// the end, has no place in the union `want`, none is, and the function is refused as it is.
    pub(super) fn leave_unfit_results(&mut self, body: &mut TypedExpr, returned: &mut Vec<Type>, want: Option<&Type>) {
        let Some(want) = want.map(|w| self.expand_named_aliases(w)) else { return };
        if !matches!(&want, Type::Union(members) if members.iter().any(|m| m.is_numeric())) {
            return;
        }
        let tail = body.ty();
        let fits = |t: &Type| matches!(t, Type::Never) || self.takes_every_member(t, &want);
        if fits(&tail) && returned.iter().all(fits) {
            return;
        }
        unconvert(body);
        returned.clear();
        unconvert_returns(body, returned);
    }

    /// Whether the union `want` has a place for every member of `have`, as it is or as the number it
    /// is converted to. A value with a member it has none for is left as it is, to be refused.
    fn takes_every_member(&self, have: &Type, want: &Type) -> bool {
        let Type::Union(members) = want else { return false };
        match self.expand_named_aliases(have) {
            Type::Union(held) => held.iter().all(|m| self.takes_every_member(m, want)),
            held => crate::compat::number_member(&held, members).is_some() || self.types_compatible(&held, want),
        }
    }

    fn retype_numbers(&mut self, value: TypedExpr, want: &Type) -> TypedExpr {
        // A number already boxed into a wider slot is widened before the box.
        let value = match value {
            TypedExpr::Coerce { expr, to, span, .. } if !to.is_numeric() && expr.ty_ref().is_numeric() => {
                let inner = self.widen_literal_entry(*expr, want);
                return TypedExpr::Coerce { span, from: inner.ty(), to, expr: Box::new(inner) };
            }
            value => value,
        };
        let numeric = self.literal_member(want, |t| t.is_numeric());
        let Some(want_number) = numeric else { return self.widen_literal_result(value, want) };
        let in_union = !self.expand_named_aliases(want).is_numeric();
        // A union's float member retypes no plain value, which is converted as it enters; the values
        // of an `if` or `match` are retyped, as when they are checked against the union.
        if in_union && want_number.is_float() && !matches!(value, TypedExpr::If { .. } | TypedExpr::Match { .. } | TypedExpr::Block { .. }) {
            return value;
        }
        if value.ty().is_numeric() && in_union {
            let before = value.ty();
            let widened = self.widen_literal_entry(value, &want_number);
            if widened.ty() == before {
                return widened;
            }
            return TypedExpr::Coerce { span: widened.span(), from: widened.ty(), to: want.clone(), expr: Box::new(widened) };
        }
        let value = Self::widen_arith_to(value, &want_number);
        let have = value.ty();
        if have == want_number || !have.is_numeric() {
            return value;
        }
        // `Int32` is what an unsuffixed literal infers as, and such a literal takes the slot's type.
        // A suffixed one keeps the type written and can only widen, as any other value does.
        let suffixed = {
            let span = value.span();
            self.suffixed_literals.contains(&(span.file_id, span.start, span.end))
        };
        if let TypedExpr::IntLit(v, _, span) = value {
            if let Some((lo, hi)) = integer_range(&want_number).filter(|_| !suffixed && (have == Type::Int32 || Self::int_widens_into(&have, &want_number))) {
                if (v as i128) >= lo && (v as i128) <= hi {
                    return TypedExpr::IntLit(v, want_number, span);
                }
                return value;
            }
        }
        // A float literal takes a `Float32` slot's width, as one written against it does.
        if let TypedExpr::FloatLit(v, _, span) = value {
            if !suffixed && matches!(want_number, Type::Float32) && (v as f32).is_finite() {
                return TypedExpr::FloatLit(v, want_number, span);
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

/// Whether widening could rewrite anything in `typed`: a number, or what builds or chooses a value.
fn may_widen(typed: &TypedExpr) -> bool {
    match typed {
        TypedExpr::IntLit(..)
        | TypedExpr::FloatLit(..)
        | TypedExpr::MakeObject { .. }
        | TypedExpr::MakeArray { .. }
        | TypedExpr::If { .. }
        | TypedExpr::Match { .. }
        | TypedExpr::Block { .. } => true,
        TypedExpr::Coerce { expr, .. } => may_widen(expr),
        TypedExpr::Function { .. } => false,
        other => match &*other.ty_ref() {
            Type::Union(members) => members.iter().any(|m| m.is_numeric()),
            ty => ty.is_numeric(),
        },
    }
}

fn holds_type_param(ty: &Type) -> bool {
    match ty {
        Type::TypeVar(id) => *id != u32::MAX,
        Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Stream(t) | Type::Promise(t) => holds_type_param(t),
        Type::Map { key, value, .. } => holds_type_param(key) || holds_type_param(value),
        Type::FixedArray(ts) | Type::Union(ts) | Type::Opaque(_, ts) => ts.iter().any(holds_type_param),
        Type::Object { fields, .. } => fields.values().any(holds_type_param),
        Type::Function { params, ret, .. } => params.iter().any(holds_type_param) || holds_type_param(ret),
        _ => false,
    }
}

/// Takes off the conversion into a union that was put on the value `expr` ends in.
fn unconvert(expr: &mut TypedExpr) {
    match expr {
        TypedExpr::Coerce { expr: inner, from, to: Type::Union(_), .. } if from.is_numeric() => {
            if let TypedExpr::Coerce { expr: value, to, .. } = &mut **inner {
                if to == from {
                    let span = value.span();
                    let value = std::mem::replace(&mut **value, TypedExpr::NullLit(span));
                    *expr = value;
                }
            }
        }
        TypedExpr::Retag { expr: value, span, .. } => {
            let value = std::mem::replace(&mut **value, TypedExpr::NullLit(*span));
            *expr = value;
        }
        TypedExpr::Block { expr: tail, ty, .. } => {
            unconvert(tail);
            *ty = tail.ty();
        }
        TypedExpr::If { then_br, else_br, .. } => {
            unconvert(then_br);
            unconvert(else_br);
        }
        TypedExpr::Match { arms, .. } => arms.iter_mut().for_each(|arm| unconvert(&mut arm.body)),
        _ => {}
    }
}

fn unconvert_returns(expr: &mut TypedExpr, returned: &mut Vec<Type>) {
    if matches!(expr, TypedExpr::Function { .. }) {
        return;
    }
    crate::typed_ir::for_each_child_mut(expr, &mut |child| unconvert_returns(child, returned));
    if let TypedExpr::Return { value, .. } = expr {
        unconvert(value);
        returned.push(value.ty());
    }
}
