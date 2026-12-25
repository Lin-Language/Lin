//! A structural `is` test on a value that holds exactly one record member that can match keeps the
//! value as that same record (issue #1030). The arm sees the member's own type, and for each field the
//! test tightens it records a fact (an index narrowing) saying what the field holds now. Reading the value
//! therefore reads the real record, and a write through it changes the real record.
//!
//! A fact lasts until something may have changed the field (see `drop_facts_hit_by_write` and
//! `clear_index_narrowings_after_call`). Using the whole value where the tested type is needed converts it
//! to that type, as `val n: Named = user` does, and is allowed only while every fact of the test still holds.
use super::expr::{place_path_names, DropKind, IndexKey, IndexNarrow, PlacePath};
use super::Checker;
use crate::classify::{classify, BoxedKind, TypeClass};
use crate::typed_ir::TypedExpr;
use crate::types::Type;
use lin_common::Span;
use lin_parse::ast::Expr;

/// What a structural `is` test teaches about one record member of the tested value.
#[derive(Clone)]
pub(crate) struct SamePlan {
    /// The one record member that can match. The tested binding has this type inside the arm.
    pub(crate) member: Type,
    /// The tested type, for a use of the whole value.
    pub(crate) target: Type,
    /// Per tightened field, the path of field names from the member and the type the test leaves it.
    pub(crate) facts: Vec<(Vec<String>, Type)>,
}

/// The facts of one test on one binding, kept so the whole value can be offered as the tested type.
#[derive(Clone)]
pub(crate) struct SameView {
    pub(crate) name: String,
    pub(crate) slot: usize,
    pub(crate) target: Type,
    pub(crate) paths: Vec<(PlacePath, Type)>,
}

enum Refined {
    /// The field cannot hold the tested type, so this member cannot match.
    CannotMatch,
    /// A shape this feature does not handle: the test keeps converting.
    Unsupported,
    Holds,
}

const MAX_DEPTH: usize = 6;

fn field_path(name: &str, fields: &[String]) -> PlacePath {
    let mut p = PlacePath::Root(name.to_string());
    for f in fields {
        p = PlacePath::Index(Box::new(p), IndexKey::StrLit(f.clone()));
    }
    p
}

impl Checker {
    pub(crate) fn resolved(&self, t: &Type) -> Type {
        self.resolve_named_body(t).unwrap_or_else(|| t.clone())
    }

    fn union_members(&self, t: &Type) -> Vec<Type> {
        match self.resolved(t) {
            Type::Union(ms) => ms.iter().map(|m| self.resolved(m)).collect(),
            other => vec![other],
        }
    }

    /// The plan for `scrutinee is target`, when the scrutinee holds exactly one record member that can
    /// match and the test is not an exact-member test (which already narrows to that member).
    pub(crate) fn same_record_plan(&self, scrutinee: &Type, target: &Type) -> Option<SamePlan> {
        let t = self.resolved(target);
        let Type::Object { fields: target_fields, .. } = &t else { return None };
        if target_fields.is_empty() {
            return None;
        }
        let s = crate::compat::declared_object_type(&self.resolved(scrutinee));
        if Type::sum_type_eligible(&s) || s == t || scrutinee.without_variant(target).is_some() {
            return None;
        }
        let originals: Vec<Type> = match self.resolved(scrutinee) {
            Type::Union(ms) => ms,
            other => vec![other],
        };
        let members: Vec<Type> = originals.iter().map(crate::compat::declared_object_type).collect();
        let dynamic = |m: &Type| {
            let r = self.resolved(m);
            r.is_any_val() || matches!(r, Type::TypeVar(_) | Type::Map { .. })
        };
        if members.iter().any(dynamic) {
            return None;
        }
        let mut found: Option<SamePlan> = None;
        for (m, original) in members.iter().zip(&originals) {
            let r = self.resolved(m);
            if !matches!(r, Type::Object { .. }) {
                continue;
            }
            let mut facts = Vec::new();
            match self.refine_fields(&r, &t, &mut Vec::new(), &mut facts, 0) {
                Refined::CannotMatch => {}
                Refined::Unsupported => return None,
                Refined::Holds => {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(SamePlan { member: original.clone(), target: target.clone(), facts });
                }
            }
        }
        found
    }

    fn refine_fields(&self, member: &Type, target: &Type, prefix: &mut Vec<String>, facts: &mut Vec<(Vec<String>, Type)>, depth: usize) -> Refined {
        let (Type::Object { fields: mf, .. }, Type::Object { fields: tf, .. }) = (member, target) else { return Refined::Unsupported };
        for (k, target_field) in tf {
            let Some(member_field) = mf.get(k) else { return Refined::CannotMatch };
            prefix.push(k.clone());
            let r = self.refine_value(member_field, target_field, prefix, facts, depth);
            prefix.pop();
            match r {
                Refined::Holds => {}
                other => return other,
            }
        }
        Refined::Holds
    }

    fn refine_value(&self, member_field: &Type, target_field: &Type, prefix: &mut Vec<String>, facts: &mut Vec<(Vec<String>, Type)>, depth: usize) -> Refined {
        let (r, t) = (self.resolved(member_field), self.resolved(target_field));
        // A recursive type is spelled by its name in one place and written out in another.
        let same = |a: &Type, b: &Type| self.same_spelled_out(a, b);
        if same(&r, &t) {
            return Refined::Holds;
        }
        if depth >= MAX_DEPTH || Type::sum_type_eligible(&r) || Type::sum_type_eligible(&t) {
            return Refined::Unsupported;
        }
        let (rm, tm) = (self.union_members(&r), self.union_members(&t));
        let literal_of = |lit: &Type| match lit {
            Type::StrLit(_) => rm.iter().any(|b| matches!(b, Type::Str)),
            Type::IntLit(_) => rm.iter().any(|b| matches!(b, Type::Int32)),
            _ => false,
        };
        if let (Type::Object { .. }, Type::Object { .. }) = (&r, &t) {
            return self.refine_fields(&r, &t, prefix, facts, depth + 1);
        }
        let held = |x: &Type| rm.iter().any(|y| same(y, x));
        if tm.iter().all(|x| held(x) || literal_of(x)) {
            facts.push((prefix.clone(), target_field.clone()));
            return Refined::Holds;
        }
        if rm.iter().all(|x| tm.iter().any(|y| same(x, y))) {
            return Refined::Holds;
        }
        if let ([tm @ Type::Object { .. }], Type::Union(_)) = (tm.as_slice(), &r) {
            let records: Vec<&Type> = rm.iter().filter(|m| matches!(m, Type::Object { .. })).collect();
            if let [only] = records.as_slice() {
                facts.push((prefix.clone(), (*only).clone()));
                return self.refine_fields(only, tm, prefix, facts, depth + 1);
            }
        }
        Refined::Unsupported
    }

    /// Keep the binding `name` (just narrowed to the plan's member) as the same record, and record the
    /// facts of `plan` as one view of it.
    pub(crate) fn enter_same_record(&mut self, name: &str, plan: &SamePlan) {
        self.env.mark_same_record(name);
        if plan.facts.is_empty() {
            return;
        }
        let Some(slot) = self.env.lookup(name).map(|i| i.slot) else { return };
        let group = self.same_record_views.len();
        let mut paths = Vec::new();
        for (fields, ty) in &plan.facts {
            let path = field_path(name, fields);
            self.index_narrowings.push(IndexNarrow { path: path.clone(), ty: ty.clone(), dropped: None, group: Some(group), assigned: false, unsure: false });
            paths.push((path, ty.clone()));
        }
        self.same_record_views.push(SameView { name: name.to_string(), slot, target: plan.target.clone(), paths });
    }

    /// Drop the facts above `len` and those of every test made since `views_base`, which a scope that
    /// removed earlier entries may have left below `len`.
    pub(crate) fn truncate_facts(&mut self, len: usize, views_base: usize) {
        self.index_narrowings.truncate(len);
        self.end_same_record_scope(views_base);
    }

    /// Run `f` as one of the alternative paths that start from the facts in `before`. Returns its
    /// result and the facts that hold where the path ends, and leaves `before` in place for the next.
    pub(crate) fn on_path<R>(&mut self, before: &[IndexNarrow], f: impl FnOnce(&mut Self) -> R) -> (R, Vec<IndexNarrow>) {
        let views_base = self.same_record_views.len();
        let r = f(self);
        let end = std::mem::replace(&mut self.index_narrowings, before.to_vec());
        self.end_same_record_scope(views_base);
        (r, end)
    }

    /// The facts after alternative paths meet: a place is narrowed only if every path in `ends`
    /// leaves it narrowed to the same type, whether that fact predates the paths or each made it. What
    /// was left of a sum variable before them also holds where each path only narrows it further.
    pub(crate) fn join_facts(&mut self, before: Vec<IndexNarrow>, ends: &[Vec<IndexNarrow>]) {
        fn latest<'a>(facts: &'a [IndexNarrow], path: &PlacePath) -> Option<&'a IndexNarrow> {
            facts.iter().rev().find(|n| n.path == *path)
        }
        let Some((first, rest)) = ends.split_first() else {
            self.index_narrowings = before;
            return;
        };
        let same = |c: &Checker, a: &Type, b: &Type| a == b || c.drop_resolved(a) == c.drop_resolved(b);
        fn within(narrow: &Type, wide: &Type) -> bool {
            match (narrow, wide) {
                (Type::Union(ms), _) => ms.iter().all(|m| within(m, wide)),
                (_, Type::Union(ms)) => ms.contains(narrow),
                _ => narrow == wide,
            }
        }
        let mut joined: Vec<IndexNarrow> = Vec::with_capacity(before.len());
        for mut fact in before {
            if fact.dropped.is_none() {
                let ends_with = ends.iter().map(|end| latest(end, &fact.path)).collect::<Vec<_>>();
                let holds = ends_with.iter().all(|n| n.is_some_and(|n| n.dropped.is_none() && same(self, &n.ty, &fact.ty)));
                let narrowed = matches!(fact.path, PlacePath::Root(_))
                    && ends_with.iter().all(|n| n.is_some_and(|n| n.dropped.is_none() && within(&n.ty, &fact.ty)));
                if narrowed && !holds && ends_with.windows(2).any(|w| w[0].zip(w[1]).is_some_and(|(a, b)| a.ty != b.ty)) {
                    fact.unsure |= ends_with.iter().flatten().any(|n| n.unsure);
                    joined.push(fact);
                    continue;
                }
                if holds {
                    fact.unsure |= ends_with.iter().flatten().any(|n| n.unsure);
                    fact.assigned |= ends_with.iter().flatten().any(|n| n.assigned);
                } else {
                    match ends_with.iter().flatten().find_map(|n| n.dropped) {
                        Some(cause) => fact.dropped = Some(cause),
                        None => continue,
                    }
                }
            }
            joined.push(fact);
        }
        for fact in first {
            if fact.group.is_some() {
                continue;
            }
            let Some(fact) = latest(first, &fact.path).filter(|n| n.dropped.is_none()) else { continue };
            if latest(&joined, &fact.path).is_some_and(|n| n.dropped.is_none()) {
                continue;
            }
            let others = rest.iter().map(|end| latest(end, &fact.path)).collect::<Vec<_>>();
            if others.iter().all(|n| n.is_some_and(|n| n.dropped.is_none() && same(self, &n.ty, &fact.ty))) {
                let assigned = fact.assigned || others.iter().flatten().any(|n| n.assigned);
                let unsure = fact.unsure || others.iter().flatten().any(|n| n.unsure);
                joined.push(IndexNarrow { assigned, unsure, group: None, ..fact.clone() });
            }
        }
        self.index_narrowings = joined;
    }

    /// End the current scope's facts: those made inside it stay only if they are about places the
    /// enclosing scope can name, so none that mentions a binding of this scope.
    pub(crate) fn leave_block_facts(&mut self, len: usize, views_base: usize) {
        self.end_same_record_scope(views_base);
        if self.index_narrowings.len() <= len {
            return;
        }
        let inner = self.index_narrowings.split_off(len);
        for fact in inner {
            if fact.dropped.is_none()
                && fact.group.is_none()
                && matches!(fact.path, PlacePath::Index(..))
                && !place_path_names(&fact.path).iter().any(|n| self.env.binds_in_current_scope(n))
            {
                self.index_narrowings.push(fact);
            }
        }
    }

    /// Forget the facts of every test made since `views_base` (the length of `same_record_views` when the
    /// scope opened).
    pub(crate) fn end_same_record_scope(&mut self, views_base: usize) {
        self.index_narrowings.retain(|n| n.group.is_none_or(|g| g < views_base));
    }

    /// The slot of `name` when it is a record-typed narrowing of a value stored as a boxed union or
    /// `AnyVal`, so that a write has to go to the stored value to change the real record.
    fn boxed_record_binding_slot(&self, name: &str) -> Option<usize> {
        let info = self.env.lookup(name)?;
        let declared = self.resolved(info.declared_ty.as_ref()?);
        if declared == info.ty || !matches!(self.resolved(&info.ty), Type::Object { .. }) {
            return None;
        }
        let boxed = declared.is_any_val() || matches!(classify(&declared), TypeClass::Boxed(BoxedKind::Union));
        boxed.then_some(info.slot)
    }

    /// `val v = name` where `name` is a record narrowing of a boxed value (an `AnyVal` or a union) and
    /// `v` is written in its block: `v` becomes a second name for the stored value, narrowed like `name`,
    /// so a write through `v` changes the real record whatever layout the box holds.
    pub(crate) fn boxed_alias(&mut self, src: &str, src_span: Span, vname: &str, name_span: Span, span: Span, written: bool) -> Option<crate::typed_ir::TypedStmt> {
        if !written {
            return None;
        }
        let slot = self.boxed_record_binding_slot(src)?;
        let info = self.env.lookup(src)?.clone();
        if info.mutable || info.same_record {
            return None;
        }
        let declared = info.declared_ty.clone()?;
        let narrowed = info.ty.clone();
        self.check_shadowing(vname, name_span);
        let vslot = self.env.define_at(vname.to_string(), declared.clone(), false, Some(name_span));
        self.env.define_narrowed(vname.to_string(), narrowed, vslot, false, declared.clone());
        let value = TypedExpr::LocalGet { slot, ty: declared.clone(), span: src_span };
        Some(crate::typed_ir::TypedStmt::Val { slot: vslot, name: Some(vname.to_string()), value, ty: declared, annotated: false, span })
    }

    /// Whether the binding is declared as a sum type with a discriminator (or that plus `Null`), which the
    /// sum representation narrows by its tag.
    pub(crate) fn declared_as_sum(&self, name: Option<&str>) -> bool {
        let Some(info) = name.and_then(|n| self.env.lookup(n)) else { return false };
        let declared = self.resolved(info.declared_ty.as_ref().unwrap_or(&info.ty));
        Type::sum_type_eligible(&declared) || Type::nullable_sum(&declared).is_some()
    }

    /// A write to a map narrowed to a record (`match m is Named`): the slot, the map type, its value type and
    /// the span of the binding, so the write lands in the map instead of in a record converted from it.
    pub(crate) fn map_behind_record_narrowing(&self, object: &Expr, typed: &TypedExpr) -> Option<(usize, Type, Type, Span)> {
        let (Expr::Ident(name, _), TypedExpr::LocalGet { slot, span, .. }) = (object, typed) else { return None };
        let info = self.env.lookup(name)?;
        let declared = self.resolved(info.declared_ty.as_ref()?);
        match (&declared, self.resolved(&info.ty)) {
            (Type::Map { value, .. }, Type::Object { .. }) => Some((*slot, declared.clone(), (**value).clone(), *span)),
            _ => None,
        }
    }

    /// `expr` (typed as `typed`) read straight off the stored boxed value: the binding itself, or a chain
    /// of string-literal field reads through records from it. `None` unless it starts at a record-typed
    /// narrowing of a boxed value (and, with `same_record_only`, one kept as the same record).
    pub(crate) fn stored_value_chain(&self, typed: &TypedExpr, expr: &Expr, same_record_only: bool) -> Option<TypedExpr> {
        let any = Type::TypeVar(u32::MAX);
        match (typed, expr) {
            (TypedExpr::Coerce { expr: inner, .. }, _) => match inner.as_ref() {
                TypedExpr::Index { object, result_type, .. } if result_type.is_any_val() && object.ty().is_any_val() => Some(inner.as_ref().clone()),
                _ => self.stored_value_chain(inner, expr, same_record_only),
            },
            (TypedExpr::LocalGet { slot, span, .. }, Expr::Ident(name, _)) => {
                if same_record_only && !self.env.lookup(name)?.same_record {
                    return None;
                }
                (self.boxed_record_binding_slot(name)? == *slot).then(|| TypedExpr::LocalGet { slot: *slot, ty: any, span: *span })
            }
            (TypedExpr::Index { object, key, span, .. }, Expr::Index { object: inner, .. }) => {
                if !matches!(key.as_ref(), TypedExpr::StringLit(..)) {
                    return None;
                }
                let holder = self.resolved(&object.ty().without_null().unwrap_or_else(|| object.ty()));
                if !matches!(holder, Type::Object { .. }) {
                    return None;
                }
                let base = self.stored_value_chain(object, inner, same_record_only)?;
                Some(TypedExpr::Index { object: Box::new(base), key: key.clone(), result_type: any, span: *span })
            }
            _ => None,
        }
    }

    /// The read of the field `key` of `object`, tightened by a fact to `fact_ty`, taken from the stored
    /// value and unwrapped.
    pub(crate) fn stored_field_read(&self, object: &TypedExpr, object_expr: &Expr, key: &TypedExpr, fact_ty: &Type, span: Span) -> Option<TypedExpr> {
        let base = self.stored_value_chain(object, object_expr, true)?;
        let any = Type::TypeVar(u32::MAX);
        let read = TypedExpr::Index { object: Box::new(base), key: Box::new(key.clone()), result_type: any.clone(), span };
        Some(TypedExpr::Coerce { expr: Box::new(read), from: any, to: fact_ty.clone(), span })
    }

    /// The tested type of `name`, while every fact its structural `is` test recorded still holds.
    pub(crate) fn live_same_record_view(&self, name: &str) -> Option<Type> {
        let slot = self.env.lookup(name)?.slot;
        let group = self.index_narrowings.iter().rev().filter_map(|n| n.group).find(|g| {
            let v = &self.same_record_views[*g];
            v.name == name && v.slot == slot
        })?;
        let view = &self.same_record_views[group];
        let live = view.paths.iter().all(|(p, ty)| {
            self.index_narrowings.iter().rev().find(|n| n.path == *p).is_some_and(|n| n.dropped.is_none() && n.group == Some(group) && n.ty == *ty)
        });
        live.then(|| view.target.clone())
    }

    /// A use of the whole binding `name` where `expected` is needed: when the binding does not fit but
    /// its tested type does and every fact still holds, the use is typed as the tested type, which
    /// converts the value as `val n: Named = user` does.
    pub(crate) fn whole_value_view(&self, name: &str, current: &Type, expected: &Type) -> Option<Type> {
        let view = self.live_same_record_view(name)?;
        let flexible = expected.is_any_val() || expected.contains_type_var();
        (!flexible && !self.types_compatible(current, expected) && self.types_compatible(&view, expected)).then_some(view)
    }

    /// A use of the whole binding `name` that needed the tested type but found a fact dropped: remember the
    /// span and the cause, so the error that follows can name the write or call.
    pub(crate) fn note_dropped_whole_use(&mut self, name: &str, span: Span, current: &Type, expected: &Type) {
        let Some(slot) = self.env.lookup(name).map(|i| i.slot) else { return };
        if let Some(cause) = self.anyval_ended.get(&slot) {
            if current.is_any_val() && !expected.is_any_val() && !expected.contains_type_var() {
                self.dropped_reads.push((span, *cause));
            }
        }
        let Some(group) = self.index_narrowings.iter().rev().filter_map(|n| n.group).find(|g| {
            let v = &self.same_record_views[*g];
            v.name == name && v.slot == slot
        }) else {
            return;
        };
        let target = self.same_record_views[group].target.clone();
        if expected.is_any_val() || self.types_compatible(current, expected) || !self.types_compatible(&target, expected) {
            return;
        }
        let cause = self.index_narrowings.iter().filter(|n| n.group == Some(group)).find_map(|n| n.dropped);
        if let Some(cause) = cause {
            self.dropped_reads.push((span, cause));
        }
    }

    /// Does storing a value of type `value` leave a place known to hold `fact` within `fact`?
    pub(crate) fn value_fits_fact(&self, value: &Type, fact: &Type) -> bool {
        let fact_members = self.flat_union_members(fact);
        self.flat_union_members(value).iter().all(|v| {
            fact_members.iter().any(|f| match (v, f) {
                (Type::StrLit(_), Type::Str) | (Type::IntLit(_), Type::Int32) => true,
                _ => v == f,
            })
        })
    }

    /// The explanation of a dropped fact, by what dropped it.
    pub(crate) fn drop_reason(kind: DropKind) -> &'static str {
        match kind {
            DropKind::WriteNull => "this write may set the value to `Null` through another name, so the earlier check no longer holds",
            DropKind::Write => "this write may change the value through another name, so the earlier check no longer holds",
            DropKind::Call => "this call may change the value, so the earlier check no longer holds",
            DropKind::FunctionBody => "a function body may run later, after the earlier check stopped holding",
        }
    }
}

/// The `(module, export)` pairs the module mocks with `replace`, sorted and without duplicates.
pub fn replaced_exports(module: &lin_parse::ast::Module) -> Vec<(String, String)> {
    use lin_parse::ast::Stmt;
    let mut origins: std::collections::HashMap<&str, (&str, &str)> = std::collections::HashMap::new();
    for stmt in &module.statements {
        if let Stmt::Import { bindings, path, .. } = stmt {
            for b in bindings {
                origins.insert(b.alias.as_ref().unwrap_or(&b.name), (path, &b.name));
            }
        }
    }
    let mut out: Vec<(String, String)> = module
        .statements
        .iter()
        .filter_map(|s| match s {
            Stmt::Replace { name, .. } => origins.get(name.as_str()).map(|(p, n)| (p.to_string(), n.to_string())),
            _ => None,
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

impl Checker {
    /// Does the argument type hold only data a library function can read, never run (no function, handle
    /// or iterator inside)? `scalar_only` additionally refuses records, arrays and maps.
    fn plain_data(&self, t: &Type, scalar_only: bool, depth: usize) -> bool {
        if depth > 8 {
            return false;
        }
        match self.resolved(t) {
            Type::Null | Type::Bool | Type::Str | Type::StrLit(_) | Type::IntLit(_) => true,
            r if r.is_any_val() => !scalar_only,
            r if r.is_numeric() => true,
            Type::Union(ms) => ms.iter().all(|m| self.plain_data(m, scalar_only, depth + 1)),
            Type::Array(e) => !scalar_only && self.plain_data(&e, false, depth + 1),
            Type::Map { value, .. } => !scalar_only && self.plain_data(&value, false, depth + 1),
            Type::Object { fields, .. } => !scalar_only && fields.values().all(|f| self.plain_data(f, false, depth + 1)),
            _ => false,
        }
    }

    /// Record that calling the function bound to `slot` writes nothing: its body assigns nothing and
    /// makes no call that could. A `replace` anywhere in the program leaves every function unknown.
    pub(crate) fn note_write_free(&mut self, slot: usize, value: &TypedExpr) {
        let TypedExpr::Function { .. } = value else { return };
        if !self.mocked_exports.is_empty() {
            return;
        }
        let writes = self.writes_of_function(value);
        self.function_writes.insert(slot, writes);
        self.write_free_slots.insert(slot);
        let TypedExpr::Function { body, .. } = value else { return };
        if !self.writes_nothing(body) {
            self.write_free_slots.remove(&slot);
        }
    }

    /// Whether running `expr` assigns nothing and calls nothing that might.
    pub(crate) fn writes_nothing(&self, expr: &TypedExpr) -> bool {
        if matches!(expr, TypedExpr::Function { .. }) {
            return true;
        }
        let harmless = match expr {
            TypedExpr::LocalSet { .. } | TypedExpr::IndexSet { .. } => false,
            TypedExpr::Call { .. } => self.call_writes_nothing(expr),
            _ => true,
        };
        let mut all = harmless;
        crate::typed_ir::for_each_child(expr, &mut |child| all = all && self.writes_nothing(child));
        all
    }

    /// Whether the call itself writes nothing: of a function known to, or of a library function that
    /// only reads and is handed only functions that write nothing.
    pub(crate) fn call_writes_nothing(&self, call: &TypedExpr) -> bool {
        let TypedExpr::Call { func, args, .. } = call else { return false };
        match func.as_ref() {
            TypedExpr::LocalGet { slot, .. } if self.write_free_slots.contains(slot) => true,
            TypedExpr::LocalGet { slot, .. } => self.std_import_slots.get(slot).is_some_and(|(path, name)| {
                !self.mocked_exports.contains(&(path.clone(), name.clone()))
                    && args.iter().all(|a| {
                        self.plain_data(&a.ty(), !lin_common::stdlib_effects::only_reads(path, name), 0) || self.writes_nothing_when_run(a)
                    })
            }),
            TypedExpr::Function { body, .. } => self.writes_nothing(body),
            _ => false,
        }
    }

    /// An argument that a callee can run without anything being written.
    fn writes_nothing_when_run(&self, arg: &TypedExpr) -> bool {
        match arg {
            TypedExpr::Function { body, .. } => self.writes_nothing(body),
            TypedExpr::Coerce { expr, .. } => self.writes_nothing_when_run(expr),
            TypedExpr::LocalGet { slot, .. } if self.write_free_slots.contains(slot) => true,
            _ => false,
        }
    }

    /// A call that cannot change a record the caller holds: in the right operand of `&&`/`||`, a function
    /// that writes nothing; anywhere, a library function (by its resolved module and
    /// name, not mocked by a `replace`) that only reads its arguments, or takes nothing but scalars, and is
    /// handed no function or handle that could run other code. Anything unknown may write.
    pub(crate) fn call_keeps_facts(&self, call: &TypedExpr) -> bool {
        if let TypedExpr::Coerce { expr, .. } = call {
            return self.call_keeps_facts(expr);
        }
        let TypedExpr::Call { func, args, .. } = call else { return false };
        let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return false };
        if self.condition_operands > 0 && self.call_writes_nothing(call) {
            return true;
        }
        let Some((path, name)) = self.std_import_slots.get(slot) else { return false };
        if self.mocked_exports.contains(&(path.clone(), name.clone())) {
            return false;
        }
        let reads = lin_common::stdlib_effects::only_reads(path, name);
        args.iter().all(|a| self.plain_data(&a.ty(), !reads, 0))
    }
}
