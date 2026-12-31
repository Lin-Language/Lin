use indexmap::IndexMap;
use lin_common::{Diagnostic, Span};
use lin_parse::ast::{ArrayElement, BinOp, Expr, MatchArm, MatchPattern, ObjectField, Pattern, Stmt, StringPart};

use super::Checker;
use super::helpers::{check_int_literal_fits, check_suffixed_int_literal_fits, default_int_literal_type, integer_range, suffix_to_type, unify_types};
use crate::resolve::resolve_type;
use crate::typed_ir::*;
use crate::types::Type;

/// The "place" a flow-narrowing applies to: either a simple identifier (`x`) or an index read
/// (`base[key]…`) given as a `PlacePath`. Index places are the `{String:T}`-map idiom
/// `if m[k] != null then m[k]`, and its nested form `if obj["a"][k] != null then obj["a"][k]`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum NarrowPlace {
    Ident(String),
    /// An index read `base[key]…`, canonicalized as a `PlacePath` whose outermost step is an
    /// `Index` (a bare `Root` is the `Ident` variant instead).
    Index(PlacePath),
}

/// A canonical, stably-re-readable place expression: an identifier root with zero or more index
/// steps. Every step's key is a `StrLit` or a simple `Ident`, and the root is an identifier, so
/// two syntactic reads that canonicalize to the same `PlacePath` are guaranteed to denote the same
/// slot — provided no identifier the path mentions is reassigned and no write lands through any
/// prefix (both enforced by `clear_index_narrowings_for` / the index-assign invalidation).
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum PlacePath {
    /// A simple identifier base (`x`).
    Root(String),
    /// One index step over a base path (`base[key]`).
    Index(Box<PlacePath>, IndexKey),
}

/// The key half of a narrowable index step. Only stable, side-effect-free keys are admitted so
/// that two reads of `base[key]` are guaranteed to denote the same slot.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum IndexKey {
    /// A string literal key (`m["foo"]`).
    StrLit(String),
    /// A simple identifier key (`m[k]`). Sound only while `k` is not reassigned in the branch.
    Ident(String),
    /// A stable nested place-path key (`m[row["from_stop_id"]]`). The key is itself a re-readable
    /// place — an identifier root with index steps over string-literals / simple identifiers — so
    /// two syntactic reads of `base[key]` denote the same slot while no identifier the key path
    /// mentions is reassigned. `place_path_mentions` recurses into the key path to enforce this.
    /// Boxed to break the `PlacePath` ⇄ `IndexKey` type recursion.
    Path(Box<PlacePath>),
}

/// An active index-place narrowing recorded on `Checker::index_narrowings`. `infer_index`
/// consults the stack: a read whose canonical `PlacePath` equals `path` is tightened to `ty`.
#[derive(Clone)]
pub(crate) struct IndexNarrow {
    pub(crate) path: PlacePath,
    pub(crate) ty: Type,
    /// `Some` marks a fact that was dropped (a possible write through another name, or a function
    /// literal boundary). It stays on the stack so a later read of the place can say why it lost its
    /// narrowing, and so the stack keeps the length that branch exits truncate back to.
    pub(crate) dropped: Option<DropCause>,
    /// The structural `is` test that recorded this fact (an index into `Checker::same_record_views`).
    pub(crate) group: Option<usize>,
    /// The fact comes from an assignment to the place, not from a test.
    pub(crate) assigned: bool,
    /// The fact may no longer hold, so a read made under it tests the value.
    pub(crate) unsure: bool,
}

/// Why an index fact was dropped, and the source position responsible.
#[derive(Clone, Copy)]
pub(crate) struct DropCause {
    pub(crate) span: Span,
    pub(crate) kind: DropKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DropKind {
    /// An index write that may have stored into the place a value the fact does not allow.
    Write,
    /// Such a write whose value may be `Null`.
    WriteNull,
    /// A call that may write through another name for the record.
    Call,
    /// A function literal: its body may run after the fact stopped holding.
    FunctionBody,
}

/// Canonicalize a KEY expression into a stable `IndexKey` if it is side-effect-free and re-readable:
/// a string literal, a simple identifier, or a nested place-path (`row["from_stop_id"]`). Anything
/// with a call, arithmetic, etc. is rejected (`None`) — it is not guaranteed to denote the same
/// value on a re-read, so a narrowing keyed on it would be unsound.
fn index_key_of_expr(key: &Expr) -> Option<IndexKey> {
    match key {
        Expr::StringLit(s, _) => Some(IndexKey::StrLit(s.clone())),
        Expr::Ident(k, _) => Some(IndexKey::Ident(k.clone())),
        // A nested index read used as a key (`m[row["id"]]`): admit it only if the key itself
        // canonicalizes to a stable index place-path. A bare `Root` is already covered by the
        // `Ident` arm above, so this only ever produces a `PlacePath::Index`.
        Expr::Index { .. } => match place_path_of_expr(key)? {
            path @ PlacePath::Index(..) => Some(IndexKey::Path(Box::new(path))),
            PlacePath::Root(_) => None,
        },
        _ => None,
    }
}

/// The read `object[key]` as the source writes it, for a message.
pub(crate) fn written_as(object: &Expr, key: &Expr) -> String {
    fn of(expr: &Expr) -> String {
        match expr {
            Expr::Ident(n, _) => n.clone(),
            Expr::StringLit(s, _) => format!("\"{s}\""),
            Expr::Index { object, key, .. } => written_as(object, key),
            _ => "..".to_string(),
        }
    }
    format!("{}[{}]", of(object), of(key))
}

/// What changed a value that a condition tested, for the message of a read that no longer fits.
const LATER_OPERAND: &str = "by a later part of the same condition";

/// `Null` written as the pattern of an `is`.
fn is_null_pattern(pattern: &Pattern) -> bool {
    match pattern {
        Pattern::TypeName(name, _) => name == "Null",
        Pattern::Literal(e) => matches!(e.as_ref(), Expr::NullLit(_)),
        _ => false,
    }
}

/// Canonicalize a place expression into a `PlacePath` if it is stably re-readable — an identifier
/// root with index steps whose keys are each a string-literal, a simple identifier, or a nested
/// stable place-path. Otherwise `None` (a call, arithmetic, etc. in the path is not guaranteed to
/// denote the same slot twice).
fn place_path_of_expr(expr: &Expr) -> Option<PlacePath> {
    match expr {
        Expr::Ident(n, _) => Some(PlacePath::Root(n.clone())),
        Expr::Index { object, key, .. } => {
            let base = place_path_of_expr(object)?;
            let k = index_key_of_expr(key)?;
            Some(PlacePath::Index(Box::new(base), k))
        }
        _ => None,
    }
}

/// The read `object[key]` as the diagnostics compare them: a `PlacePath`, but with a number for a key
/// too, which no narrowing follows.
fn read_path(object: &Expr, key: &Expr) -> Option<PlacePath> {
    let base = match object {
        Expr::Index { object, key, .. } => read_path(object, key)?,
        _ => place_path_of_expr(object)?,
    };
    let key = match key {
        Expr::IntLit(n, ..) => IndexKey::StrLit(format!("#{n}")),
        _ => index_key_of_expr(key)?,
    };
    Some(PlacePath::Index(Box::new(base), key))
}

/// True if `name` appears anywhere in `path` — as the root or as an identifier key. Reassigning
/// such an identifier invalidates the narrowing (the path may denote a different slot/value).
pub(crate) fn place_path_mentions(path: &PlacePath, name: &str) -> bool {
    match path {
        PlacePath::Root(n) => n == name,
        PlacePath::Index(base, key) => {
            place_path_mentions(base, name) || index_key_mentions(key, name)
        }
    }
}

/// Every identifier a place path reads.
pub(crate) fn place_path_names(path: &PlacePath) -> Vec<&str> {
    match path {
        PlacePath::Root(n) => vec![n],
        PlacePath::Index(base, key) => {
            let mut names = place_path_names(base);
            match key {
                IndexKey::StrLit(_) => {}
                IndexKey::Ident(k) => names.push(k),
                IndexKey::Path(p) => names.extend(place_path_names(p)),
            }
            names
        }
    }
}

/// True if `name` appears anywhere in an index KEY — directly as a simple identifier key, or as the
/// root / an identifier key within a nested place-path key (`m[row["id"]]` mentions `row`).
/// Reassigning such an identifier invalidates a narrowing keyed on it.
fn index_key_mentions(key: &IndexKey, name: &str) -> bool {
    match key {
        IndexKey::StrLit(_) => false,
        IndexKey::Ident(k) => k == name,
        IndexKey::Path(p) => place_path_mentions(p, name),
    }
}

/// True if `ty` is `Null` or a union with a `Null` member. Used to gate assignment-based index
/// narrowing: we only narrow when the assigned value type is NON-null (strictly more specific than
/// the nullable map-read type `V | Null`). Conservative — anything we can't prove non-null is
/// treated as possibly-null and not narrowed.
pub(super) fn type_mentions_null(ty: &Type) -> bool {
    match ty {
        Type::Null => true,
        Type::Union(variants) => variants.iter().any(|t| matches!(t, Type::Null)),
        _ => false,
    }
}

/// Whether `path` names a slot inside the container at `outer`.
fn path_is_inside(path: &PlacePath, outer: &PlacePath) -> bool {
    match path {
        PlacePath::Root(_) => false,
        PlacePath::Index(base, _) => **base == *outer || path_is_inside(base, outer),
    }
}

/// The identifier a place path starts from.
fn place_path_root(p: &PlacePath) -> &str {
    match p {
        PlacePath::Root(n) => n,
        PlacePath::Index(base, _) => place_path_root(base),
    }
}

/// Two places of the same container that differ at the first step where their keys differ, both
/// string literals: a write to one cannot change the other.
fn paths_are_disjoint(a: &PlacePath, b: &PlacePath) -> bool {
    fn steps<'a>(p: &'a PlacePath, out: &mut Vec<&'a IndexKey>) {
        if let PlacePath::Index(base, key) = p {
            steps(base, out);
            out.push(key);
        }
    }
    let (mut sa, mut sb) = (Vec::new(), Vec::new());
    steps(a, &mut sa);
    steps(b, &mut sb);
    for (x, y) in sa.iter().zip(sb.iter()) {
        if x == y {
            continue;
        }
        return matches!((x, y), (IndexKey::StrLit(_), IndexKey::StrLit(_)));
    }
    false
}

/// Whether `ty` is `AnyVal`, or a union with an `AnyVal` member.
fn holds_any_val(ty: &Type) -> bool {
    ty.is_any_val() || matches!(ty, Type::Union(members) if members.iter().any(Type::is_any_val))
}

/// The root identifier of a place EXPRESSION (the object of an index-assign target), peeling index
/// steps. Used to invalidate narrowings rooted at the same identifier after a write through it.
fn expr_place_root(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Ident(n, _) => Some(n),
        Expr::Index { object, .. } => expr_place_root(object),
        _ => None,
    }
}

/// Which side (then/else) of a `NarrowTest` to merge when combining facts from `&&` or `||`.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Side { Then, Else }

/// Merge `incoming` facts into `acc` on a single side (`Then` or `Else`), intersecting
/// same-place types.  For `&&`, we merge the `Then` side (both operands were true); for `||`,
/// the `Else` side (both were false). Conservative: disjoint types → drop the narrowing.
/// `keep` says whether a narrowing of a place to the members two tests share is sound.
fn merge_side_into(acc: &mut Vec<NarrowTest>, incoming: Vec<NarrowTest>, side: Side, keep: &dyn Fn(&NarrowPlace, &Type) -> bool) {
    'outer: for new_fact in incoming {
        for existing in acc.iter_mut() {
            if existing.place == new_fact.place {
                existing.unsure = [existing.unsure[0] || new_fact.unsure[0], existing.unsure[1] || new_fact.unsure[1]];
                let holds_in_then = matches!(side, Side::Then);
                existing.proves.extend(new_fact.proves.iter().filter(|(_, then)| *then == holds_in_then).cloned());
                if existing.same_record.is_some() || new_fact.same_record.is_some() {
                    continue 'outer;
                }
                let (acc_slot, new_slot) = match side {
                    Side::Then => (&mut existing.then_ty, &new_fact.then_ty),
                    Side::Else => (&mut existing.else_ty, &new_fact.else_ty),
                };
                match (acc_slot.as_ref(), new_slot.as_ref()) {
                    (Some(a), Some(b)) => {
                        // Keep the tighter type (intersection). `a.without_variant(b)` being
                        // `Some` means `b` is a strict member of `a` as a union → `b` is tighter.
                        let tighter = if a.without_variant(b).is_some() {
                            Some(b.clone())
                        } else if b.without_variant(a).is_some() {
                            Some(a.clone())
                        } else if a == b {
                            Some(a.clone())
                        } else {
                            members_in_both(a, b).filter(|shared| keep(&existing.place, shared))
                        };
                        *acc_slot = tighter;
                    }
                    (None, Some(t)) => *acc_slot = Some(t.clone()),
                    _ => {}
                }
                continue 'outer;
            }
        }
        acc.push(new_fact);
    }
}

/// What `place` is where one of two conditions is known to hold but not which: the union of what `a`
/// and `b` say of it on `side`, when both say something.
fn either(place: &NarrowPlace, a: &[NarrowTest], b: &[NarrowTest], side: Side) -> Option<Type> {
    let of = |facts: &[NarrowTest]| {
        let fact = facts.iter().find(|f| f.place == *place && f.same_record.is_none())?;
        match side {
            Side::Then => fact.then_ty.clone(),
            Side::Else => fact.else_ty.clone(),
        }
    };
    Some(Type::flatten_union(vec![of(a)?, of(b)?]))
}

/// Whether what `condition` says on `side` comes only from tests that failed. Those rule their types
/// out, where a test that passed only says the value fits its type, as it may fit others.
fn from_failed_tests(condition: &Expr, side: Side) -> bool {
    match condition {
        Expr::Is { .. } => side == Side::Else,
        Expr::UnaryOp { op: lin_parse::ast::UnaryOp::Not, operand, .. } => {
            from_failed_tests(operand, if side == Side::Then { Side::Else } else { Side::Then })
        }
        Expr::BinaryOp { left, op: BinOp::And | BinOp::Or, right, .. } => {
            from_failed_tests(left, side) && from_failed_tests(right, side)
        }
        _ => false,
    }
}

/// The union of the members `a` and `b` share, or `None` when they share none.
fn members_in_both(a: &Type, b: &Type) -> Option<Type> {
    let (Type::Union(a), Type::Union(b)) = (a, b) else { return None };
    let shared: Vec<Type> = a.iter().filter(|m| b.contains(m)).cloned().collect();
    (!shared.is_empty()).then(|| Type::flatten_union(shared))
}

/// A fact in force before an operand is checked, and what shows whether it still is afterwards.
pub(crate) struct HeldFact {
    pub(crate) place: NarrowPlace,
    pub(crate) slot: Option<usize>,
    pub(crate) index: Option<(PlacePath, Type)>,
    /// A `var` that some function literal assigns.
    pub(crate) closure_written: bool,
    /// The place as a variable and field names, where it is one.
    pub(crate) known: Option<super::stale::Place>,
    pub(crate) narrowed: Option<Type>,
}

/// A flow-narrowing derived from an `if`/`else` condition that is a type/null test on a simple
/// identifier OR an index place (`m[k]`). Carries the place's narrowed static type for each
/// branch (or `None` when that branch does not tighten the type). See `Checker::null_test_narrowing`.
#[derive(Clone)]
pub(crate) struct NarrowTest {
    pub(crate) place: NarrowPlace,
    then_ty: Option<Type>,
    else_ty: Option<Type>,
    /// A structural `is` test that keeps the value as the same record, and the branch (`true`: then)
    /// that holds it. The other branch learns nothing.
    same_record: Option<(super::same_record::SamePlan, bool)>,
    /// Types proven of an `AnyVal` identifier, each with the branch (`true`: then) that proves it.
    pub(crate) proves: Vec<(Type, bool)>,
    /// Whether what the else (`[0]`) and then (`[1]`) branch learn may no longer hold there.
    pub(crate) unsure: [bool; 2],
}

impl NarrowTest {
    pub(crate) fn narrowed_to(&self, then: bool) -> Option<&Type> {
        if then { self.then_ty.as_ref() } else { self.else_ty.as_ref() }
    }

    /// Drop what the then or else branch learns.
    pub(crate) fn forget(&mut self, then: bool) {
        if then {
            self.then_ty = None;
        } else {
            self.else_ty = None;
        }
        self.proves.retain(|(_, t)| *t != then);
        if matches!(self.same_record, Some((_, t)) if t == then) {
            self.same_record = None;
        }
    }

    /// The identifier the tested place is rooted at.
    pub(crate) fn root_name(&self) -> &str {
        fn root(p: &PlacePath) -> &str {
            match p {
                PlacePath::Root(n) => n,
                PlacePath::Index(base, _) => root(base),
            }
        }
        match &self.place {
            NarrowPlace::Ident(n) => n,
            NarrowPlace::Index(p) => root(p),
        }
    }
}

impl Checker {
    /// Whether `expr`'s own tail-position status is inherited by (some of) its subexpressions.
    /// Only calls (which decide for themselves and clear it for their arguments), `if`/`match`
    /// arms, blocks and a parenthesised single expression qualify. EVERY other form (arrays,
    /// spreads, interpolation, objects, index, operators, `is`/`has`, ...) wraps its children in
    /// a construction that a tail-call jump would discard, so children are never in tail
    /// position there. Clearing by default (rather than per-form) keeps new forms safe (#101).
    fn inherits_tail_position(expr: &Expr) -> bool {
        match expr {
            Expr::Call { .. } | Expr::DotCall { .. } | Expr::If { .. } | Expr::Match { .. }
            | Expr::Coalesce { .. } | Expr::Return(..)
            | Expr::Block(..) | Expr::Function { .. } => true,
            Expr::TupleArgs(exprs, _) => exprs.len() == 1,
            _ => false,
        }
    }

    /// Check `expr` against a type the program declares, not one guessed for a call's type parameter.
    pub(crate) fn check_declared(&mut self, expr: &Expr, declared: &Type) -> Result<TypedExpr, Diagnostic> {
        let outer = std::mem::replace(&mut self.guessed_expectation, false);
        let typed = self.check_expr(expr, declared);
        self.guessed_expectation = outer;
        typed
    }

    /// A function literal written where the result type is fixed must produce that result.
    pub(crate) fn require_lambda_result(&mut self, typed: &TypedExpr, expected_ret: &Type, span: Span) -> Result<(), Diagnostic> {
        let TypedExpr::Function { ret_type, .. } = typed else { return Ok(()) };
        if self.guessed_expectation
            || matches!(expected_ret, Type::Null | Type::Never)
            || crate::compat::contains_free_type_var(expected_ret)
            || self.types_compatible(ret_type, expected_ret)
        {
            return Ok(());
        }
        let mut msg = format!("Function body has type {}, declared return type is {}", ret_type, expected_ret);
        if let Some(breakdown) = self.explain_mismatch(ret_type, expected_ret) {
            msg.push_str(&breakdown);
        }
        Err(self.with_rigid_type_param_help(Diagnostic::error(span, msg), ret_type, expected_ret))
    }

    pub(crate) fn check_expr(&mut self, expr: &Expr, expected: &Type) -> Result<TypedExpr, Diagnostic> {
        let in_fn_ctx = self.function_typed_context || type_mentions_function(expected);
        let prev_fn_ctx = std::mem::replace(&mut self.function_typed_context, in_fn_ctx);
        // A declared return type inside clears the mark, and an error may leave it cleared.
        let guessed = self.guessed_expectation;
        let r = self.check_expr_in_context(expr, expected).map(|typed| self.widen_to_expected(typed, expected));
        self.guessed_expectation = guessed;
        self.function_typed_context = prev_fn_ctx;
        r
    }

    fn check_expr_in_context(&mut self, expr: &Expr, expected: &Type) -> Result<TypedExpr, Diagnostic> {
        if expected.is_any_val() && matches!(expr, Expr::Object(..) | Expr::Array(..)) && !self.dynamic_literal {
            self.dynamic_literal = true;
            let r = self.check_expr(expr, expected);
            self.dynamic_literal = false;
            return r;
        }
        if let Some(r) = self.discard_tail_leaf(expr) {
            let r = self.settle_anyval(r?, expected)?;
            return Ok(self.coerce_literal_dynamic_parts(r, expected));
        }
        let r = if self.in_tail_position && !Self::inherits_tail_position(expr) {
            self.in_tail_position = false;
            let r = self.check_expr_node(expr, expected);
            self.in_tail_position = true;
            r
        } else {
            self.check_expr_node(expr, expected)
        };
        let r = self.settle_anyval(r?, expected)?;
        let mut typed = self.coerce_literal_dynamic_parts(r, expected);
        self.note_generic_tails(expr, expected);
        if expected.is_any_val() {
            typed = Self::loosen_dynamic_literal(typed);
        }
        if let Type::TypeVar(id) = expected {
            if self.is_numeric_tv(*id) {
                adopt_number_literals(&mut typed, expected);
            }
        }
        if !crate::compat::mentions_anyval_or_typevar(expected, Some(&self.env)) {
            return self.adopt_joined_type(typed, expected);
        }
        Ok(typed)
    }

    pub(super) fn is_dynamic(&self, t: &Type) -> bool {
        t.is_any_val() || matches!(t, Type::Union(ms) if ms.iter().any(Type::is_any_val))
    }

    /// Whether converting an `AnyVal` to `target` needs more than a look at the value's kind: it
    /// is, or may be, a list, a tuple or a sum of records.
    pub(super) fn needs_shape_check(&self, target: &Type, depth: usize) -> bool {
        crate::compat::needs_shape_check(target, &|n| self.plain_decl(n), depth)
    }

    fn plain_decl(&self, name: &str) -> Option<Type> {
        self.env.lookup_type(name).filter(|d| d.params.is_empty()).map(|d| d.body.clone())
    }

    /// Deal with every `AnyVal` that `typed` passes on as an `expected`: one reached through
    /// `if`/`match`/block tails and literal parts is converted as it would be on its own, so it
    /// is checked, or refused. Without this, a sibling branch or the literal around it gives the
    /// whole its type and the conversion is made unchecked.
    pub(super) fn settle_anyval(&mut self, typed: TypedExpr, expected: &Type) -> Result<TypedExpr, Diagnostic> {
        if self.lenient_json || self.takes_anything(expected) || !self.passes_on_anyval(&typed, expected, 0) {
            return Ok(typed);
        }
        self.settle_anyval_at(typed, expected, 0)
    }

    /// An `AnyVal` passed for a parameter of a type that another argument or the expected result
    /// fixed (`x: T`) is converted here, as a declared `val` converts it: the instantiated function
    /// would take it unchecked.
    pub(super) fn convert_anyval_argument(&mut self, typed: TypedExpr, param: &Type) -> Result<TypedExpr, Diagnostic> {
        if self.lenient_json || self.takes_anything(param) || self.is_dynamic(param) || !self.passes_on_anyval(&typed, param, 0) {
            return Ok(typed);
        }
        let typed = Self::taking_whole_numbers(typed, param);
        let typed = self.settle_anyval_at(typed, param, 1)?;
        let from = typed.ty();
        if !self.is_dynamic(&from) {
            return Ok(typed);
        }
        Ok(TypedExpr::Coerce { span: typed.span(), expr: Box::new(typed), from, to: param.clone() })
    }

    /// An `AnyVal` a library or generic function takes as an integer converts from a whole float
    /// too (`2.0` is `2`); `2.5`, or a value out of the type's range, is a fault.
    pub(super) fn taking_whole_numbers(typed: TypedExpr, param: &Type) -> TypedExpr {
        let integer = matches!(
            param,
            Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64
        );
        if !integer || !typed.ty().is_any_val() {
            return typed;
        }
        let from = Type::any_val_or_whole_number();
        TypedExpr::Coerce { span: typed.span(), expr: Box::new(typed), from, to: param.clone() }
    }

    /// Whether a value `typed` evaluates to, or holds as a literal, is an `AnyVal`, or where
    /// `expected` names the body's type parameters, a list or map of them.
    fn passes_on_anyval(&self, typed: &TypedExpr, expected: &Type, depth: usize) -> bool {
        if depth > 16 {
            return false;
        }
        let passes = |e: &TypedExpr| self.passes_on_anyval(e, expected, depth + 1);
        match typed {
            TypedExpr::If { then_br, else_br, .. } => passes(then_br) || passes(else_br),
            TypedExpr::Match { arms, .. } => arms.iter().any(|a| passes(&a.body)),
            TypedExpr::Block { expr, .. } => passes(expr),
            TypedExpr::MakeArray { elements, .. } => elements.iter().any(passes),
            TypedExpr::MakeObject { fields, .. } => fields.iter().any(|(_, v)| passes(v)),
            leaf => {
                let ty = leaf.ty();
                self.is_dynamic(&ty) || (names_own_params(expected) && anyval_meets_param(&ty, expected))
            }
        }
    }

    fn takes_anything(&self, t: &Type) -> bool {
        match t {
            Type::TypeVar(id) => !crate::compat::is_rigid_type_param(*id),
            Type::Union(ms) => ms.iter().any(|m| self.takes_anything(m)),
            _ => false,
        }
    }

    /// Whether unboxing an `AnyVal` to this type, which checks its kind, checks all of it.
    pub(super) fn kind_check_suffices(t: &Type) -> bool {
        match t {
            Type::Union(ms) => ms.iter().all(Self::kind_check_suffices),
            Type::Null | Type::Str => true,
            Type::Map { value, .. } => value.is_any_val(),
            other => other.is_flat_scalar(),
        }
    }

    fn settle_anyval_at(&mut self, typed: TypedExpr, expected: &Type, depth: usize) -> Result<TypedExpr, Diagnostic> {
        if depth > 16 {
            return Ok(typed);
        }
        match typed {
            TypedExpr::If { cond, then_br, else_br, result_type, span } => {
                let before = (then_br.ty(), else_br.ty());
                let then_br = self.settle_anyval_at(*then_br, expected, depth + 1)?;
                let else_br = self.settle_anyval_at(*else_br, expected, depth + 1)?;
                let after = (then_br.ty(), else_br.ty());
                let result_type = if before == after {
                    result_type
                } else {
                    self.converted_branches_type(&[after.0, after.1], expected)
                };
                Ok(TypedExpr::If { cond, then_br: Box::new(then_br), else_br: Box::new(else_br), result_type, span })
            }
            TypedExpr::Match { scrutinee, arms, result_type, span } => {
                let mut changed = false;
                let mut settled = Vec::with_capacity(arms.len());
                for mut arm in arms {
                    let before = arm.body.ty();
                    arm.body = self.settle_anyval_at(arm.body, expected, depth + 1)?;
                    changed |= arm.body.ty() != before;
                    settled.push(arm);
                }
                let result_type = if changed {
                    let tys: Vec<Type> = settled.iter().map(|a| a.body.ty()).collect();
                    self.converted_branches_type(&tys, expected)
                } else {
                    result_type
                };
                Ok(TypedExpr::Match { scrutinee, arms: settled, result_type, span })
            }
            TypedExpr::Block { stmts, expr, ty, span } => {
                let before = expr.ty();
                let expr = self.settle_anyval_at(*expr, expected, depth + 1)?;
                let ty = if expr.ty() == before { ty } else { expr.ty() };
                Ok(TypedExpr::Block { stmts, expr: Box::new(expr), ty, span })
            }
            TypedExpr::MakeArray { elements, spreads, ty, span } => {
                let shape = self.literal_target_shape(expected, false, 0);
                let mut settled = Vec::with_capacity(elements.len());
                let mut changed = false;
                for (i, element) in elements.into_iter().enumerate() {
                    let slot = match &shape {
                        Some(Type::Array(e)) => Some((**e).clone()),
                        Some(Type::FixedArray(es)) => es.get(i).cloned(),
                        _ => None,
                    };
                    let before = element.ty();
                    let element = match slot {
                        Some(slot) if !self.takes_anything(&slot) => self.settle_anyval_at(element, &slot, depth + 1)?,
                        _ => element,
                    };
                    changed |= element.ty() != before;
                    settled.push(element);
                }
                let ty = match shape {
                    Some(Type::Array(e)) if changed => Type::Array(e),
                    Some(Type::FixedArray(es)) if es.len() == settled.len() && spreads.is_empty() => Type::FixedArray(settled.iter().map(TypedExpr::ty).collect()),
                    _ => ty,
                };
                Ok(TypedExpr::MakeArray { elements: settled, spreads, ty, span })
            }
            TypedExpr::MakeObject { fields, spreads, computed_fields, order, spread_shadows, mut ty, span } => {
                let shape = self
                    .literal_target_shape(expected, true, 0)
                    .or_else(|| self.discriminated_member_shape(expected, &fields));
                let mut settled = Vec::with_capacity(fields.len());
                for (name, value) in fields {
                    let slot = match &shape {
                        Some(Type::Object { fields, .. }) => fields.get(&name).cloned(),
                        Some(Type::Map { value, .. }) => Some((**value).clone()),
                        _ => None,
                    };
                    let value = match slot {
                        Some(slot) if !self.takes_anything(&slot) => {
                            let before = value.ty();
                            let value = self.settle_anyval_at(value, &slot, depth + 1)?;
                            if value.ty() != before {
                                if let Type::Object { fields, .. } = &mut ty {
                                    fields.insert(name.clone(), value.ty());
                                }
                            }
                            value
                        }
                        _ => value,
                    };
                    settled.push((name, value));
                }
                Ok(TypedExpr::MakeObject { fields: settled, spreads, computed_fields, order, spread_shadows, ty, span })
            }
            leaf => {
                let from = leaf.ty();
                if !self.is_dynamic(&from) {
                    // A list or map of `AnyVal` taken as one of `T`: checked as a single value is.
                    if names_own_params(expected) && anyval_meets_param(&from, expected) && self.types_compatible(&from, expected) {
                        let span = leaf.span();
                        let boxed = TypedExpr::Coerce { expr: Box::new(leaf), from, to: Type::TypeVar(u32::MAX), span };
                        return Ok(check_dynamic_element(boxed, expected));
                    }
                    return Ok(leaf);
                }
                if self.types_compatible(&from, expected) {
                    if names_own_params(expected) {
                        return Ok(check_dynamic_element(leaf, expected));
                    }
                    return if self.needs_shape_check(expected, 0) { self.shape_checked(leaf, expected) } else { Ok(leaf) };
                }
                // A value on its own is left to the check of the place it is put.
                if depth == 0 || Self::kind_check_suffices(expected) {
                    return Ok(leaf);
                }
                let mut msg = format!("Expected type {}, got {}", expected, from);
                if let Some(breakdown) = self.explain_mismatch(&from, expected) {
                    msg.push_str(&breakdown);
                }
                Err(self.with_rigid_type_param_help(Diagnostic::error(leaf.span(), msg), &from, expected))
            }
        }
    }

    /// Converts the tuples a value yields to its declared list, at each branch: the join of the
    /// branches would hide that they are tuples. True if there was one.
    pub(super) fn tuple_tails_as_list(&mut self, value: &mut TypedExpr, declared: &Type) -> bool {
        let slot = self.resolve_named_body(declared).unwrap_or_else(|| declared.clone());
        let is_list = matches!(slot, Type::Array(_));
        match value {
            TypedExpr::If { then_br, else_br, result_type, .. } => {
                let changed = self.tuple_tails_as_list(then_br, declared) | self.tuple_tails_as_list(else_br, declared);
                if changed && is_list && self.types_compatible(&then_br.ty(), &slot) && self.types_compatible(&else_br.ty(), &slot) {
                    *result_type = slot;
                }
                changed
            }
            TypedExpr::Match { arms, result_type, .. } => {
                let mut changed = false;
                for arm in arms.iter_mut() {
                    changed |= self.tuple_tails_as_list(&mut arm.body, declared);
                }
                if changed && is_list && arms.iter().all(|arm| self.types_compatible(&arm.body.ty(), &slot)) {
                    *result_type = slot;
                }
                changed
            }
            TypedExpr::Block { expr, ty, .. } => {
                let changed = self.tuple_tails_as_list(expr, declared);
                if changed {
                    *ty = expr.ty();
                }
                changed
            }
            leaf => {
                let from = leaf.ty();
                let Some(list) = crate::compat::list_slot_for(&from, &slot).cloned() else { return false };
                let span = leaf.span();
                if self.types_compatible(&from, &list) {
                    let value = std::mem::replace(leaf, TypedExpr::NullLit(span));
                    *leaf = TypedExpr::Coerce { expr: Box::new(value), from, to: list, span };
                } else if let Some(copy) = self.copy_tuple_into_list(leaf, &slot) {
                    *leaf = copy;
                } else {
                    return false;
                }
                true
            }
        }
    }

    /// Whether each of a tuple's elements may be stored as an `element`. Compared as tuples, which
    /// refuses an `AnyVal` where a type is required (ADR-009).
    fn elements_assignable(&self, elements: &[Type], element: &Type) -> bool {
        let one = |t: &Type| Type::FixedArray(vec![t.clone()]);
        elements.iter().all(|e| self.types_compatible(&one(e), &one(element)))
    }

    /// A tuple stored under a wider list type, as the list literal of its elements (spec 5.3):
    /// each is stored as an assignment of it would be.
    fn copy_tuple_into_list(&mut self, value: &TypedExpr, expected: &Type) -> Option<TypedExpr> {
        let from = value.ty();
        let Type::FixedArray(elements) = self.resolve_named_body(&from).unwrap_or_else(|| from.clone()) else { return None };
        let list = match self.resolve_named_body(expected).unwrap_or_else(|| expected.clone()) {
            list @ Type::Array(_) => list,
            Type::Union(members) => members
                .iter()
                .map(|m| self.resolve_named_body(m).unwrap_or_else(|| m.clone()))
                .find(|m| matches!(m, Type::Array(element) if self.elements_assignable(&elements, element)))?,
            _ => return None,
        };
        let Type::Array(element) = &list else { return None };
        if !self.elements_assignable(&elements, element) {
            return None;
        }
        let span = value.span();
        let slot = self.env.define_at(format!("tuple copy {}", self.env.next_slot()), from.clone(), false, None);
        let items = elements
            .into_iter()
            .enumerate()
            .map(|(i, result_type)| TypedExpr::Index {
                object: Box::new(TypedExpr::LocalGet { slot, ty: from.clone(), span }),
                key: Box::new(TypedExpr::IntLit(i as i64, Type::Int32, span)),
                result_type,
                span,
            })
            .collect();
        Some(TypedExpr::Block {
            stmts: vec![TypedStmt::Val { slot, name: None, value: value.clone(), ty: from, annotated: false, span }],
            expr: Box::new(TypedExpr::MakeArray { elements: items, spreads: Vec::new(), ty: list.clone(), span }),
            ty: list,
            span,
        })
    }

    /// `value` (an `AnyVal`) converted to `target` after checking all of it.
    pub(super) fn shape_checked(&mut self, value: TypedExpr, target: &Type) -> Result<TypedExpr, Diagnostic> {
        let span = value.span();
        let from = value.ty();
        if !self.types_compatible(&from, target) {
            return Ok(value);
        }
        let mut named_defs = Vec::new();
        crate::checker::call::collect_named_defs(&self.env, target, &mut std::collections::HashSet::new(), &mut named_defs);
        if crate::compat::mentions_function_value(target, &named_defs, &mut Vec::new()) {
            return Err(Diagnostic::error(
                span,
                format!("an AnyVal value cannot be used as {target}: a function inside it cannot be checked"),
            ));
        }
        let checked = TypedExpr::FromJson {
            check: true,
            tested: false,
            target: target.clone(),
            value: Box::new(value),
            result_type: from.clone(),
            named_defs,
            span,
        };
        Ok(TypedExpr::Coerce { expr: Box::new(checked), from, to: target.clone(), span })
    }

    /// A literal made as an `AnyVal` has no declared types, at any depth: its lists, records and
    /// maps are built to take any value. A value from anywhere else keeps the type it has.
    pub(crate) fn loosen_dynamic_literal(typed: TypedExpr) -> TypedExpr {
        let any = Type::TypeVar(u32::MAX);
        let widen = |e: TypedExpr| {
            let from = e.ty();
            if from.is_any_val() {
                e
            } else {
                TypedExpr::Coerce { span: e.span(), from, expr: Box::new(e), to: Type::TypeVar(u32::MAX) }
            }
        };
        // `[1, 2.5]` holds two floats whatever it is made as.
        let as_number = |e: TypedExpr, slot: &Type| {
            let from = e.ty();
            if slot.is_numeric() && from != *slot {
                TypedExpr::Coerce { span: e.span(), from, expr: Box::new(e), to: slot.clone() }
            } else {
                e
            }
        };
        match typed {
            TypedExpr::Coerce { span, expr, to, .. } if to.is_any_val() => {
                let expr = Box::new(Self::loosen_dynamic_literal(*expr));
                TypedExpr::Coerce { span, from: expr.ty(), expr, to }
            }
            TypedExpr::MakeArray { elements, spreads, ty, span } => {
                let elements: Vec<TypedExpr> = elements.into_iter().map(Self::loosen_dynamic_literal).collect();
                match ty {
                    Type::Array(element) if Self::is_plain_data(&element) => TypedExpr::MakeArray {
                        elements: elements.into_iter().map(|e| widen(as_number(e, &element))).collect(),
                        spreads,
                        ty: Type::Array(Box::new(any)),
                        span,
                    },
                    Type::FixedArray(_) => {
                        let ty = Type::FixedArray(elements.iter().map(TypedExpr::ty).collect());
                        TypedExpr::MakeArray { elements, spreads, ty, span }
                    }
                    ty => TypedExpr::MakeArray { elements, spreads, ty, span },
                }
            }
            TypedExpr::MakeObject { fields, spreads, computed_fields, order, spread_shadows, ty, span } => {
                let spreads: Vec<_> = spreads.into_iter().map(Self::loosen_dynamic_literal).collect();
                let mut fields: Vec<_> = fields.into_iter().map(|(k, v)| (k, Self::loosen_dynamic_literal(v))).collect();
                let mut computed_fields: Vec<_> = computed_fields
                    .into_iter()
                    .map(|(k, v)| (k, Self::loosen_dynamic_literal(v)))
                    .collect();
                let ty = match ty {
                    Type::Object { fields: mut declared, .. } => {
                        for (k, v) in &fields {
                            if let Some(slot) = declared.get_mut(k) {
                                *slot = v.ty();
                            }
                        }
                        Type::object(declared.into())
                    }
                    Type::Map { key, value, .. } if Self::is_plain_data(&value) => {
                        fields = fields.into_iter().map(|(k, v)| (k, widen(as_number(v, &value)))).collect();
                        computed_fields = computed_fields.into_iter().map(|(k, v)| (k, widen(as_number(v, &value)))).collect();
                        Type::Map { key, value: Box::new(any), name: None }
                    }
                    other => other,
                };
                TypedExpr::MakeObject { fields, spreads, computed_fields, order, spread_shadows, ty, span }
            }
            TypedExpr::If { cond, then_br, else_br, result_type, span } => {
                let (then_ty, else_ty) = (then_br.ty(), else_br.ty());
                let then_br = Self::loosen_dynamic_literal(*then_br);
                let else_br = Self::loosen_dynamic_literal(*else_br);
                if then_br.ty() == then_ty && else_br.ty() == else_ty {
                    return TypedExpr::If { cond, then_br: Box::new(then_br), else_br: Box::new(else_br), result_type, span };
                }
                TypedExpr::If { cond, then_br: Box::new(widen(then_br)), else_br: Box::new(widen(else_br)), result_type: any, span }
            }
            TypedExpr::Match { scrutinee, arms, result_type, span } => {
                let mut changed = false;
                let mut arms: Vec<_> = arms
                    .into_iter()
                    .map(|mut arm| {
                        let before = arm.body.ty();
                        arm.body = Self::loosen_dynamic_literal(arm.body);
                        changed |= arm.body.ty() != before;
                        arm
                    })
                    .collect();
                let mut result_type = result_type;
                if changed {
                    for arm in &mut arms {
                        let body = std::mem::replace(&mut arm.body, TypedExpr::NullLit(span));
                        arm.body = widen(body);
                    }
                    result_type = any;
                }
                TypedExpr::Match { scrutinee, arms, result_type, span }
            }
            TypedExpr::Block { stmts, expr, ty, span } => {
                let before = expr.ty();
                let expr = Self::loosen_dynamic_literal(*expr);
                let ty = if expr.ty() == before { ty } else { expr.ty() };
                TypedExpr::Block { stmts, expr: Box::new(expr), ty, span }
            }
            other => other,
        }
    }

    /// Whether every value of `ty` may become an `AnyVal`. A function or a handle must stay visible
    /// to the check of the slot it is passed to.
    fn is_plain_data(ty: &Type) -> bool {
        match ty {
            Type::Null | Type::Bool | Type::Str | Type::StrLit(_) | Type::IntLit(_) | Type::Never => true,
            Type::Array(element) => Self::is_plain_data(element),
            Type::Map { value, .. } => Self::is_plain_data(value),
            Type::FixedArray(members) | Type::Union(members) => members.iter().all(Self::is_plain_data),
            Type::Object { fields, .. } => fields.values().all(Self::is_plain_data),
            other => other.is_flat_scalar() || other.is_any_val(),
        }
    }

    /// Whether `t` is a list or map with a declared element type, or a union with one as a member.
    fn holds_container_member(t: &Type) -> bool {
        match t {
            Type::Array(e) => !e.is_any_val(),
            Type::Map { value, .. } => !value.is_any_val(),
            Type::FixedArray(_) => true,
            Type::Union(ms) => ms.iter().any(Self::holds_container_member),
            _ => false,
        }
    }

    /// `name`, just bound to `value`, holds the same value, so what `is` tests have proven of an
    /// `AnyVal` variable read there holds of it too.
    pub(crate) fn carry_proofs(&mut self, value: &Expr, name: &str) {
        let Expr::Ident(source, _) = value else { return };
        let Some(info) = self.env.lookup(source) else { return };
        if info.proven.is_empty() || !(info.ty.is_any_val() || is_type_param(&info.ty)) {
            return;
        }
        let proven = info.proven.clone();
        let unsure = info.unsure;
        self.env.define_proven(name, proven.into_iter());
        if unsure {
            self.env.mark_unsure(name);
        }
    }

    /// The type an `is` test has proven of the `AnyVal` variable `expr` that makes it usable as
    /// `target`, where an unchecked `AnyVal` is refused for `target`.
    pub(crate) fn proven_as(&self, expr: &Expr, target: &Type) -> Option<Type> {
        let Expr::Ident(name, _) = expr else { return self.proven_field_as(expr, target) };
        let info = self.env.lookup(name)?;
        if let Some(variant) = self.tested_variant_as(name, &info.ty, target) {
            return Some(variant);
        }
        if let Some(whole) = self.whole_sum_for(name, target) {
            return Some(whole);
        }
        // In a generic body an unchecked `AnyVal` counts as compatible with `T | Int32`; the proof is
        // what makes it a `T`, so it is applied wherever the target names the body's own types.
        let own_types = |t: &Type| t.contains_generic_var() && !crate::compat::contains_free_type_var(t);
        let generic_proof = own_types(target) && info.proven.iter().any(own_types);
        if info.proven.is_empty()
            || !holds_any_val(&info.ty)
            || (!generic_proof
                && self.types_compatible(&info.ty, target)
                && !crate::compat::holds_unconverted_list(target, Some(&self.env))
                // A list or map may convert to a copy, also where it is one member of a union.
                && !Self::holds_container_member(target))
        {
            return None;
        }
        info.proven
            .iter()
            .find(|proven| *proven == target)
            .or_else(|| {
                info.proven.iter().find(|proven| {
                    (!crate::compat::mentions_anyval_or_typevar(proven, Some(&self.env)) || (generic_proof && own_types(proven)))
                        && self.types_compatible(proven, target)
                })
            })
            .cloned()
    }

    /// [`Self::proven_as`] for a field read `x["f"]..` of a proven `AnyVal` variable `x`: the type
    /// proven of `x`, where the field it declares fits `target`.
    fn proven_field_as(&self, expr: &Expr, target: &Type) -> Option<Type> {
        let (name, path) = field_path(expr)?;
        let info = self.env.lookup(name)?;
        if !(info.ty.is_any_val() || is_type_param(&info.ty))
            || (self.types_compatible(&Type::TypeVar(u32::MAX), target)
                && !crate::compat::holds_unconverted_list(target, Some(&self.env)))
        {
            return None;
        }
        info.proven
            .iter()
            .find(|proven| {
                path.iter()
                    .try_fold((*proven).clone(), |ty, field| self.declared_field(&ty, field))
                    .is_some_and(|ty| !crate::compat::mentions_anyval_or_typevar(&ty, Some(&self.env)) && self.types_compatible(&ty, target))
            })
            .cloned()
    }

    /// Whether `expr` reads out of a value of a type parameter, which makes it an `AnyVal`, where
    /// `target` refuses one. Such a read is converted with the run-time check instead.
    pub(crate) fn is_converted_read(&self, expr: &Expr, target: &Type) -> bool {
        let mut root = expr;
        while let Expr::Index { object, .. } = root {
            root = object;
        }
        let Expr::Ident(name, _) = root else { return false };
        matches!(expr, Expr::Index { .. })
            && self.env.lookup(name).is_some_and(|info| is_type_param(&info.ty))
            && !target.contains_type_var()
            && !self.types_compatible(&Type::TypeVar(u32::MAX), target)
            && !crate::compat::holds_unconverted_list(target, Some(&self.env))
    }

    fn declared_field(&self, ty: &Type, field: &str) -> Option<Type> {
        match self.resolve_named_body(ty).unwrap_or_else(|| ty.clone()) {
            Type::Object { fields, .. } => fields.get(field).cloned(),
            Type::Map { value, .. } => Some(Type::flatten_union(vec![*value, Type::Null])),
            Type::Union(members) => {
                let fields: Option<Vec<Type>> = members.iter().map(|m| self.declared_field(m, field)).collect();
                fields.map(Type::flatten_union)
            }
            _ => None,
        }
    }

    /// Where `name` was narrowed to some of the two or more records of its declared union: that union,
    /// and the members the tests left with the records they ruled out put back.
    pub(crate) fn narrowed_out_of_records(&self, name: &str) -> Option<(Type, Vec<Type>)> {
        let info = self.env.lookup(name)?;
        let declared = info.declared_ty.as_ref()?;
        let members = self.flat_union_members(declared);
        let records: Vec<Type> = members.into_iter().filter(|m| matches!(m, Type::Object { .. })).collect();
        if records.len() < 2 {
            return None;
        }
        let narrowed = self.flat_union_members(&info.ty);
        let is_record = |m: &Type| records.iter().any(|r| self.same_spelled_out(r, m));
        let tested = narrowed.iter().filter(|m| is_record(m)).count();
        if tested == 0 || tested == records.len() {
            return None;
        }
        let others = narrowed.into_iter().filter(|m| !is_record(m));
        let whole = records.iter().cloned().chain(others).collect();
        Some((declared.clone(), whole))
    }

    /// The sum `name` was narrowed out of beside other members, where `target` can hold that sum's node:
    /// storing the variant would take a copy of it out, and a write through `target` must reach the node.
    fn whole_sum_for(&self, name: &str, target: &Type) -> Option<Type> {
        let (declared, whole) = self.narrowed_out_of_records(name)?;
        // The slot holds the declared type, so a target that takes all of it is given the slot as it is.
        // Otherwise the records the tests ruled out come back and the rest stays.
        if target.is_any_val() {
            return self.types_compatible(&declared, target).then_some(declared);
        }
        let members = self.flat_union_members(&declared);
        let slots = self.flat_union_members(target);
        let holds = |all: &[Type]| all.iter().all(|m| slots.iter().any(|s| self.same_spelled_out(s, m)));
        if holds(&members) {
            return Some(declared);
        }
        holds(&whole).then(|| Type::flatten_union(whole))
    }

    /// The variant an `if` test named of the sum variable `name`, where that says more than its type.
    pub(crate) fn tested_variant(&self, name: &str) -> Option<Type> {
        let info = self.env.lookup(name)?;
        let hint = self.index_narrowings.iter().rev().find(|n| matches!(&n.path, PlacePath::Root(r) if r == name))?;
        (hint.dropped.is_none() && matches!(hint.ty, Type::Object { .. } | Type::Union(_)) && hint.ty != info.ty)
            .then(|| hint.ty.clone())
    }

    /// The variant an `if` test named of the sum variable `name`, where `target` takes that variant
    /// but not the whole sum. The variable stays typed as the sum (one node); a use as the variant
    /// converts it, as in a `match ... is` arm.
    fn tested_variant_as(&self, name: &str, current: &Type, target: &Type) -> Option<Type> {
        let hint = self.index_narrowings.iter().rev().find(|n| matches!(&n.path, PlacePath::Root(r) if r == name))?;
        (matches!(hint.ty, Type::Object { .. } | Type::Union(_))
            && !self.types_compatible(current, target)
            && self.types_compatible(&hint.ty, target))
        .then(|| hint.ty.clone())
    }

    /// The member of the union `place` that is `tested` but for how it spells a recursive child: by
    /// the alias, or written out.
    fn member_spelled_otherwise(&self, place: &Type, tested: &Type) -> Option<Type> {
        let Type::Union(members) = self.resolve_named_body(place).unwrap_or_else(|| place.clone()) else { return None };
        if members.contains(tested) {
            return None;
        }
        let mut same = members.iter().filter(|m| self.same_spelled_out(m, tested));
        let found = same.next()?;
        same.next().is_none().then(|| found.clone())
    }

    /// Whether `a` and `b` are one type once their aliases are written out.
    pub(crate) fn same_spelled_out(&self, a: &Type, b: &Type) -> bool {
        if a == b {
            return true;
        }
        let mut named_defs = Vec::new();
        let mut seen = std::collections::HashSet::new();
        crate::checker::call::collect_named_defs(&self.env, a, &mut seen, &mut named_defs);
        crate::checker::call::collect_named_defs(&self.env, b, &mut seen, &mut named_defs);
        crate::exhaustiveness::same_type(a, b, &named_defs)
    }

    /// Check the proven variable `expr` against `target` with the variable narrowed to `proven` for
    /// this use, so it is read exactly as a `match ... is` arm reads it.
    pub(crate) fn check_proven(&mut self, expr: &Expr, proven: Type, target: &Type) -> Result<TypedExpr, Diagnostic> {
        let name = match expr {
            Expr::Ident(name, _) => name.as_str(),
            _ => match field_path(expr) {
                Some((name, _)) => name,
                None => return self.check_expr(expr, target),
            },
        };
        let Some(info) = self.env.lookup(name) else { return self.check_expr(expr, target) };
        let (slot, mutable) = (info.slot, info.mutable);
        let declared = info.declared_ty.clone().unwrap_or_else(|| info.ty.clone());
        let unsure = info.unsure
            || self.index_narrowings.iter().rev().any(|n| n.unsure && matches!(&n.path, PlacePath::Root(r) if r == name));
        self.env.push_scope();
        self.env.define_narrowed(name.to_string(), proven, slot, mutable, declared);
        if unsure {
            self.env.mark_unsure(name);
        }
        let typed = self.check_expr(expr, target);
        self.env.pop_scope();
        typed
    }

    /// ADR-009: a record or array LITERAL checked against a concrete target is built fresh, so an
    /// `AnyVal` value written into a concretely typed field or element is converted there. Each such
    /// part is wrapped in a `Coerce` from the dynamic type to the slot type, which lowering emits as
    /// the checked unbox (`lin_anyval_expect`); the literal's own type is updated to match. Recurses
    /// into nested literals and through block tails and `if` / `match` branches. Anything that is
    /// not a literal is returned unchanged.
    pub(crate) fn coerce_literal_dynamic_parts(&self, typed: TypedExpr, target: &Type) -> TypedExpr {
        self.coerce_literal_go(typed, target, 0)
    }

    /// `target` with a parameterless `Named` alias unfolded, and a union narrowed to its only member
    /// of the literal's shape (`P | Null` for a record literal). `None` when there is no single one.
    fn literal_target_shape(&self, target: &Type, want_object: bool, depth: usize) -> Option<Type> {
        if depth > 8 {
            return None;
        }
        match target {
            Type::Named(n) => match self.env.lookup_type(n) {
                Some(decl) if decl.params.is_empty() => self.literal_target_shape(&decl.body.clone(), want_object, depth + 1),
                _ => None,
            },
            Type::Object { .. } | Type::Map { .. } if want_object => Some(target.clone()),
            Type::Array(_) | Type::FixedArray(_) if !want_object => Some(target.clone()),
            // A union with a dynamic member (`{ "x": Int32 } | AnyVal`) takes the literal as it is:
            // the `AnyVal` arm accepts any shape, so nothing is converted (or faulted) on the way in.
            Type::Union(ms) if ms.iter().any(|m| crate::compat::mentions_anyval_or_typevar(m, Some(&self.env))) => None,
            Type::Union(ms) => {
                let mut found = ms.iter().filter_map(|m| self.literal_target_shape(m, want_object, depth + 1));
                let first = found.next()?;
                found.next().is_none().then_some(first)
            }
            _ => None,
        }
    }

    /// The one record member of a union target that a record literal's constant fields select: every
    /// literal-typed field of the member (`"k": "a"`) is written in the literal with that value. `None`
    /// when no member, or more than one, matches, or when the union has a dynamic member.
    fn discriminated_member_shape(
        &self,
        target: &Type,
        fields: &[(String, TypedExpr)],
    ) -> Option<Type> {
        let Type::Union(members) = target else {
            return None;
        };
        if members
            .iter()
            .any(|m| crate::compat::mentions_anyval_or_typevar(m, Some(&self.env)))
        {
            return None;
        }
        let mut found: Option<Type> = None;
        for m in members {
            let Some(shape) = self.literal_target_shape(m, true, 0) else {
                continue;
            };
            let Type::Object { fields: mf, .. } = &shape else {
                continue;
            };
            let selected = mf.iter().all(|(k, slot)| match slot {
                Type::StrLit(want) => fields.iter().any(|(fk, fv)| {
                    fk == k && matches!(fv, TypedExpr::StringLit(got, _, _) if got == want)
                }),
                Type::IntLit(want) => fields.iter().any(|(fk, fv)| {
                    fk == k && matches!(fv, TypedExpr::IntLit(got, _, _) if got == want)
                }),
                _ => true,
            });
            let has_literal_field = mf
                .values()
                .any(|t| matches!(t, Type::StrLit(_) | Type::IntLit(_)));
            if selected && has_literal_field {
                if found.is_some() {
                    return None;
                }
                found = Some(shape);
            }
        }
        found
    }

    fn coerce_literal_part(&self, v: TypedExpr, slot: &Type, depth: usize) -> TypedExpr {
        let vty = v.ty();
        let dynamic = vty.is_any_val() || matches!(&vty, Type::Union(ms) if ms.iter().any(|m| m.is_any_val()));
        if dynamic && !crate::compat::mentions_anyval_or_typevar(slot, Some(&self.env)) {
            let span = v.span();
            return TypedExpr::Coerce { span, from: vty, to: slot.clone(), expr: Box::new(v) };
        }
        self.coerce_literal_go(v, slot, depth + 1)
    }

    /// The type of an `if` / `match` some of whose branch literals were converted: the slot type when
    /// every branch fits it, otherwise the union of the branch types (which the caller's compatibility
    /// check then rejects). Never the slot type for a branch that does not fit it.
    fn converted_branches_type(&self, branch_tys: &[Type], target: &Type) -> Type {
        let unified = unify_types(branch_tys);
        if self.types_compatible(&unified, target) {
            target.clone()
        } else {
            unified
        }
    }

    /// Materialise the empty arrays inside a branch/arm in the type its `if`/`match` joined to. An
    /// un-annotated `[]` is typed `Never[]` and built in the boxed layout, so left alone it would be
    /// read through the flat/packed layout of the joined element type. A non-literal typed `Never[]`
    /// (a call to a function whose result is an un-annotated `[]`) cannot be retyped and is rejected.
    pub(crate) fn adopt_joined_type(&self, branch: TypedExpr, joined: &Type) -> Result<TypedExpr, Diagnostic> {
        use super::helpers::{never_array_leaf, type_has_never_array};
        if !type_has_never_array(&branch.ty()) || type_has_never_array(joined) {
            return Ok(branch);
        }
        let branch = self.coerce_literal_go(branch, joined, 0);
        match never_array_leaf(&branch) {
            Some(span) => Err(Diagnostic::error(span, super::helpers::EmptyLiteralKind::Array.message().replace("an empty array literal", "this empty array"))),
            None => Ok(branch),
        }
    }

    fn coerce_literal_go(&self, typed: TypedExpr, target: &Type, depth: usize) -> TypedExpr {
        if depth > 16 {
            return typed;
        }
        match typed {
            TypedExpr::MakeObject { fields, spreads, computed_fields, order, spread_shadows, ty, span } => {
                let shape = self
                    .literal_target_shape(target, true, 0)
                    .or_else(|| self.discriminated_member_shape(target, &fields));
                let (field_slot, value_slot): (Option<&indexmap::IndexMap<String, Type>>, Option<&Type>) = match &shape {
                    Some(Type::Object { fields: tf, .. }) => (Some(tf), None),
                    Some(Type::Map { value, .. }) => (None, Some(&**value)),
                    _ => (None, None),
                };
                if field_slot.is_none() && value_slot.is_none() {
                    return TypedExpr::MakeObject { fields, spreads, computed_fields, order, spread_shadows, ty, span };
                }
                let mut ty = ty;
                let fields = fields
                    .into_iter()
                    .map(|(k, v)| {
                        let slot = field_slot.and_then(|tf| tf.get(&k)).or(value_slot);
                        let Some(slot) = slot else { return (k, v) };
                        let before = v.ty();
                        let v = self.coerce_literal_part(v, slot, depth);
                        let after = v.ty();
                        if after != before {
                            if let Type::Object { fields: tyf, .. } = &mut ty {
                                tyf.insert(k.clone(), after);
                            }
                        }
                        (k, v)
                    })
                    .collect();
                // A computed key (`{ [k]: j["a"] }`) only arises in a map literal: its value goes to
                // the map's value slot like a static key's.
                let computed_fields = match value_slot {
                    Some(slot) => computed_fields
                        .into_iter()
                        .map(|(k, v)| (k, self.coerce_literal_part(v, slot, depth)))
                        .collect(),
                    None => computed_fields,
                };
                TypedExpr::MakeObject { fields, spreads, computed_fields, order, spread_shadows, ty, span }
            }
            TypedExpr::MakeArray { elements, spreads, ty, span } => {
                let shape = self.literal_target_shape(target, false, 0);
                let spreads: Vec<(usize, TypedExpr)> = spreads
                    .into_iter()
                    .map(|(i, s)| (i, self.coerce_literal_go(s, target, depth + 1)))
                    .collect();
                let slot_of = |i: usize| -> Option<Type> {
                    match &shape {
                        Some(Type::Array(e)) => Some((**e).clone()),
                        Some(Type::FixedArray(es)) if spreads.is_empty() && es.len() == elements.len() => es.get(i).cloned(),
                        _ => None,
                    }
                };
                let slots: Vec<Option<Type>> = (0..elements.len()).map(slot_of).collect();
                let mut changed = false;
                let elements: Vec<TypedExpr> = elements
                    .into_iter()
                    .zip(slots.iter())
                    .map(|(e, slot)| match slot {
                        Some(slot) => {
                            let before = e.ty();
                            let e = self.coerce_literal_part(e, slot, depth);
                            changed |= e.ty() != before;
                            e
                        }
                        None => e,
                    })
                    .collect();
                // The array is built at the slot's element type once every dynamic element is
                // converted (a `[j["a"], 1]` literal typed `AnyVal[]` becomes an `Int32[]`).
                let never_retyped = super::helpers::type_has_never_array(&ty);
                let ty = match (&shape, changed || never_retyped) {
                    (Some(Type::Array(e)), true) => Type::Array(e.clone()),
                    (Some(Type::FixedArray(_)), true) => Type::FixedArray(elements.iter().map(|e| e.ty()).collect()),
                    _ => ty,
                };
                TypedExpr::MakeArray { elements, spreads, ty, span }
            }
            TypedExpr::Block { stmts, expr, ty, span } => {
                let before = expr.ty();
                let e = self.coerce_literal_go(*expr, target, depth + 1);
                let ty = if e.ty() != before { e.ty() } else { ty };
                TypedExpr::Block { stmts, expr: Box::new(e), ty, span }
            }
            TypedExpr::If { cond, then_br, else_br, result_type, span } => {
                let (tb, eb) = (then_br.ty(), else_br.ty());
                let t = self.coerce_literal_go(*then_br, target, depth + 1);
                let e = self.coerce_literal_go(*else_br, target, depth + 1);
                // The `if`'s type is rebuilt from the converted branches, so a branch that does not
                // fit (an `else null` against `P`, a `String[]` against `Int32[]`) still fails the
                // compatibility check. When the branches do fit, the slot type is kept (as before).
                let result_type = if t.ty() != tb || e.ty() != eb {
                    self.converted_branches_type(&[t.ty(), e.ty()], target)
                } else {
                    result_type
                };
                TypedExpr::If { cond, then_br: Box::new(t), else_br: Box::new(e), result_type, span }
            }
            TypedExpr::Match { scrutinee, arms, result_type, span } => {
                let mut changed = false;
                let arms: Vec<crate::typed_ir::TypedMatchArm> = arms
                    .into_iter()
                    .map(|mut a| {
                        let before = a.body.ty();
                        a.body = self.coerce_literal_go(a.body, target, depth + 1);
                        changed |= a.body.ty() != before;
                        a
                    })
                    .collect();
                let result_type = if changed {
                    let tys: Vec<Type> = arms.iter().map(|a| a.body.ty()).collect();
                    self.converted_branches_type(&tys, target)
                } else {
                    result_type
                };
                TypedExpr::Match { scrutinee, arms, result_type, span }
            }
            other => other,
        }
    }

    fn check_expr_node(&mut self, expr: &Expr, expected: &Type) -> Result<TypedExpr, Diagnostic> {
        if let Expr::Ident(name, span) = expr {
            let current = self.env.lookup(name).map(|i| i.ty.clone());
            if let Some(current) = current {
                if let Some(view) = self.whole_value_view(name, &current, expected) {
                    if let TypedExpr::LocalGet { slot, span, .. } = self.infer_ident(name, *span)? {
                        return Ok(TypedExpr::LocalGet { slot, ty: view, span });
                    }
                } else {
                    self.note_dropped_whole_use(name, *span, &current, expected);
                }
            }
        }
        if let Some(proven) = self.proven_as(expr, expected) {
            return self.check_proven(expr, proven, expected);
        }
        if self.is_converted_read(expr, expected) {
            let typed = self.infer_expr(expr)?;
            let from = typed.ty();
            if from.is_any_val() {
                return Ok(TypedExpr::Coerce { span: typed.span(), expr: Box::new(typed), from, to: expected.clone() });
            }
        }
        if let Expr::Return(value, span) = expr {
            return self.check_return(value.as_deref(), *span, Some(expected));
        }
        // For function expressions with a known expected function type, use the expected
        // param types to guide inference (bidirectional type checking).
        if let (Expr::Function { type_params, params, return_type, body, span, full_span: _ }, Type::Function { params: expected_params, ret: expected_ret, .. }) = (expr, expected) {
            let snap = self.checker_state_snapshot();
            let typed = self.infer_function_with_hints(type_params, params, return_type, body, *span, None, expected_params, expected_ret)?;
            let Err(mismatch) = self.require_lambda_result(&typed, expected_ret, *span) else { return Ok(typed) };
            // A body that only fits once the result type reaches it, such as an empty list under a union.
            // A nested function literal has had its own retry.
            if matches!(Self::body_tail_expr(body), Some(Expr::Function { .. })) || matches!(body.as_ref(), Expr::Function { .. }) {
                return Err(mismatch);
            }
            self.restore_checker_state(snap);
            let outer = std::mem::replace(&mut self.check_callback_body, true);
            let typed = self.infer_function_with_hints(type_params, params, return_type, body, *span, None, expected_params, expected_ret);
            self.check_callback_body = outer;
            return match typed {
                Ok(typed) if self.require_lambda_result(&typed, expected_ret, *span).is_ok() => Ok(typed),
                _ => Err(mismatch),
            };
        }
        if let (Expr::Function { .. }, Type::Union(members)) = (expr, expected) {
            let mut functions = members.iter().filter(|m| matches!(m, Type::Function { .. }));
            if let (Some(only), None) = (functions.next(), functions.next()) {
                return self.check_expr(expr, only);
            }
        }

        // A literal above `i64::MAX` is a `UInt64`: against a signed type, name the literal and the range.
        if let Expr::IntLit(v, Some(lin_common::NumSuffix::U64), span) = expr {
            if *v < 0 && expected.is_integer() && expected.is_signed() {
                let (lo, hi) = integer_range(expected).unwrap_or_default();
                let shown = *v as u64;
                return Err(Diagnostic::error(*span, format!("literal {shown} is out of range for type {expected} ({lo} to {hi})")));
            }
        }

        // Integer literal against an expected type. A suffixless literal takes its context
        // type (spec §21), re-typed at that width if the value fits (else a compile error,
        // not a silent truncation). A *suffixed* literal pins its own type (spec §2.6) — it
        // falls through to `infer_expr` below, and the tail's compatibility check verifies it
        // against `expected` like any other typed expression.
        if let Expr::IntLit(v, None, span) = expr {
            if expected.is_integer() {
                check_int_literal_fits(*v, expected, *span)?;
                return Ok(TypedExpr::IntLit(*v, expected.clone(), *span));
            }
            // A `Number` parameter's type takes a literal, as each concrete type does; specialisation
            // gives it the instantiated type, which has to hold it.
            if matches!(expected, Type::TypeVar(id) if self.is_numeric_tv(*id)) {
                return Ok(TypedExpr::IntLit(*v, expected.clone(), *span));
            }
            // Integer-literal singleton refinement (mirrors ADR-010 for StrLit). A bare integer
            // literal narrows to `IntLit(n)` when the expected type is exactly `IntLit(n)` with the
            // same value, or when it is a closed union of `IntLit` values containing `n`.
            //
            // When the expected type is a single IntLit:
            if let Type::IntLit(t) = expected {
                if v == t {
                    return Ok(TypedExpr::IntLit(*v, Type::IntLit(*t), *span));
                }
                return Err(Diagnostic::error(
                    *span,
                    format!("Expected literal type {}, got {}", t, v),
                ));
            }
            // When the expected type is a closed union of IntLit values:
            if let Some(members) = self.closed_int_literal_keys(expected) {
                if members.iter().any(|m| *m == *v) {
                    return Ok(TypedExpr::IntLit(*v, Type::IntLit(*v), *span));
                }
                return Err(Diagnostic::error(
                    *span,
                    format!("Expected type {}, got {}", expected, v),
                ));
            }
            // A union mixing integer literals with non-integer members (`Port | Null`, ADR-010):
            // mirrors the string-literal rule below.
            let members = self.flat_union_members(expected);
            if members.len() > 1
                && !members.iter().any(|m| m.is_numeric() || m.is_any_val())
                && members.iter().any(|m| matches!(m, Type::IntLit(t) if t == v))
            {
                return Ok(TypedExpr::IntLit(*v, Type::IntLit(*v), *span));
            }
        }

        // A negative literal too wide for the lexer to fold (`-5000000000`) arrives as a negation of a
        // positive one; against a closed integer-literal type it is that member.
        if let Expr::UnaryOp { op: lin_parse::ast::UnaryOp::Neg, operand, span } = expr {
            if let Expr::IntLit(v, None, _) = operand.as_ref() {
                let neg = -*v;
                if *v > 0 && self.closed_int_literal_keys(expected).is_some_and(|ms| ms.contains(&neg)) {
                    return Ok(TypedExpr::IntLit(neg, Type::IntLit(neg), *span));
                }
            }
        }

        // Suffixless numeric literal against an expected UNION (`Int64 | String`, `Float64 | Null`,
        // `Float32 | Null`): the literal takes the union's numeric member type (spec §21).
        if let Some(t) = super::helpers::union_numeric_literal(expr, expected) {
            return Ok(t);
        }

        // Float literal against an expected `Float32`. A suffixless float literal infers to
        // `Float64` by default (spec §21), but when the context type is precisely `Float32`
        // it adopts that width — mirroring the suffixless integer-literal rule above. A
        // *suffixed* float literal pins its own type and falls through to `infer_expr`. The
        // default (no expected type, or expected `Float64`/`Number`) is unchanged: only an
        // exact `Float32` context re-types the literal.
        if let Expr::FloatLit(v, None, span) = expr {
            if matches!(expected, Type::Float32) {
                if (*v as f32).is_infinite() {
                    return Err(Diagnostic::error(*span, format!("float literal {v:e} is too large for type Float32")));
                }
                return Ok(TypedExpr::FloatLit(*v, Type::Float32, *span));
            }
        }

        // Array literal against an expected UNION that has a fixed-length tuple member of matching
        // arity: check the literal against THAT tuple member so it adopts the tuple representation.
        // Without this the literal infers to a homogeneous array (e.g. `Int64[]`, elements widened
        // to i64 at i64 stride), whose flat representation mismatches the tuple member's (i32-element)
        // representation when the value is stored into the union slot and read back as the tuple —
        // silent element corruption (the all-scalar-tuple-in-union-map bug). Picking the tuple member
        // also surfaces a proper per-position type error if an element's type is wrong.
        // A list literal expected at a recursive union named by itself is checked against its members.
        if let (Expr::Array(..), Type::Named(n)) = (expr, expected) {
            if let Some(body @ Type::Union(_)) = self.expand_alias_record(n) {
                return self.check_expr(expr, &body);
            }
        }
        if let (Expr::Array(elements, _, _), Type::Union(variants)) = (expr, expected) {
            let plain_count = elements.iter().filter(|e| matches!(e, ArrayElement::Expr(_))).count();
            if let Some(member) = variants
                .iter()
                .map(|v| self.written_out(v.clone()))
                .find(|v| matches!(v, Type::FixedArray(ts) if ts.len() == plain_count))
            {
                return self.check_expr(expr, &member);
            }
        }

        // Array literal against an expected UNION with array member(s) (`Int64[] | Null`): a fresh
        // literal is never aliased, so check it against an array member so it adopts that element
        // type (the numeric-invariance rule, ADR-020, would otherwise reject the default `Int32[]`).
        // A member that fails to accept the literal is skipped; if none does, fall through.
        if let (Expr::Array(..), Type::Union(variants)) = (expr, expected) {
            let lists: Vec<Type> = variants.iter().map(|v| self.written_out(v.clone())).filter(|v| matches!(v, Type::Array(_))).collect();
            for member in &lists {
                let snap = self.checker_state_snapshot();
                match self.check_expr(expr, member) {
                    Ok(t) => return Ok(t),
                    Err(_) => self.restore_checker_state(snap),
                }
            }
        }

        // Array literals: push the expected element type into each element so suffixless
        // integer literals adopt the correct width (and so the produced MakeArray carries the
        // expected element representation, matching the slot type at codegen). Mirrors the
        // per-element literal-coercion above for nested literals.
        if let (Expr::Array(elements, span, _), Type::Array(expected_elem)) = (expr, expected) {
            // A recursive sum's child is spelled out: the elements are its nodes, not values already boxed.
            let expected_elem = &Box::new(self.unroll_sum_child((**expected_elem).clone()));
            let mut typed_elements: Vec<TypedExpr> = Vec::new();
            let mut typed_spreads: Vec<(usize, TypedExpr)> = Vec::new();
            for elem in elements {
                match elem {
                    ArrayElement::Expr(e) => {
                        typed_elements.push(self.check_expr(e, expected_elem)?);
                    }
                    ArrayElement::Spread(e) => {
                        let te = self.infer_expr(e)?;
                        let spread_ty = te.ty();
                        match &spread_ty {
                            Type::Array(spread_elem) => {
                                // The spread's elements are copied without conversion, so they must
                                // already be the expected element type: a different-but-compatible
                                // numeric width would be reinterpreted, an incompatible type is wrong.
                                let differing_numeric = spread_elem.is_numeric()
                                    && expected_elem.is_numeric()
                                    && spread_elem != expected_elem;
                                if differing_numeric || !self.types_compatible(spread_elem, expected_elem) {
                                    return Err(Diagnostic::error(
                                        e.span(),
                                        format!(
                                            "spread of `{}` cannot be used in an array literal of `{}` elements (spread elements are copied without conversion)",
                                            spread_ty, expected_elem
                                        ),
                                    ));
                                }
                            }
                            _ => return Err(Diagnostic::error(
                                e.span(),
                                format!("spread element must be an array, but got `{}`", spread_ty),
                            )),
                        }
                        let te = match &spread_ty {
                            Type::Array(item) if crate::compat::list_retags(item, &self.expand_named_aliases(expected_elem)) != 0 => {
                                let to = Type::Array(Box::new(self.expand_named_aliases(expected_elem)));
                                TypedExpr::Retag { from: spread_ty.clone(), to, span: te.span(), expr: Box::new(te) }
                            }
                            _ => te,
                        };
                        typed_spreads.push((typed_elements.len(), te));
                    }
                }
            }
            // When the expected element is a TUPLE shape carrying an unresolved generic TypeVar
            // (e.g. the `[String, T]` of a `[String, T][]` param), checking each element resolves it
            // concretely (`[String, Int32]`), but `expected_elem` itself still mentions `T`. Adopt
            // the FIRST checked element's concrete type as the array element so the literal's recorded
            // type is `[String, Int32][]`, not `[String, T][]` — that is what lets the monomorphizer
            // bind `T` positionally from the argument (`fromEntries`, keyed-pair builders). Gated to a
            // FixedArray (tuple) expected element with a NON-AnyVal TypeVar: a bare `AnyVal[]` element
            // (`TypeVar(MAX)`) must keep its wildcard so a heterogeneous `[1, "two", true]` stays a
            // tagged `AnyVal[]`, and a plain `T[]`/`Int32[]` element is unaffected (no tuple to rebuild).
            let tuple_elem_has_generic_tv = matches!(&**expected_elem, Type::FixedArray(ts)
                if ts.iter().any(type_mentions_generic_tv));
            let elem_ty = if tuple_elem_has_generic_tv {
                // Non-empty: adopt the first checked element's concrete tuple type. Empty: there is no
                // element to pin the tuple's generic `T`, and the result is an empty container whose
                // element representation is irrelevant — erase the tuple's generic TypeVars to the
                // `AnyVal` wildcard so a bare `fromEntries([])` still monomorphizes (to an empty map)
                // rather than leaving `T` unconstrained ("cannot infer").
                match typed_elements.first() {
                    Some(t) => t.ty(),
                    None => erase_generic_type_vars(expected_elem),
                }
            } else {
                (**expected_elem).clone()
            };
            return Ok(TypedExpr::MakeArray {
                elements: typed_elements,
                spreads: typed_spreads,
                ty: Type::Array(Box::new(elem_ty)),
                span: *span,
            });
        }

        // Array literal against an expected FIXED-LENGTH array type (`[T1, T2, ...]`, §5.3).
        // Without this, the literal infers to the unbounded `T[]` (with a unioned element type
        // for heterogeneous literals) and then fails the compatibility check against the
        // positional type. Check arity, then push each positional expected type into the
        // matching element so per-element literal coercion (e.g. integer width) applies.
        if let (Expr::Array(elements, span, _), Type::FixedArray(expected_elems)) = (expr, expected) {
            // Spread not supported in fixed-length arrays — the arity check requires exact count.
            let plain_count = elements.iter().filter(|e| matches!(e, ArrayElement::Expr(_))).count();
            if plain_count != expected_elems.len() {
                return Err(Diagnostic::error(
                    *span,
                    format!(
                        "Expected a {}-element array for type {}, got {} element(s)",
                        expected_elems.len(),
                        expected,
                        plain_count,
                    ),
                ));
            }
            let typed_elements: Result<Vec<_>, _> = elements
                .iter()
                .filter_map(|e| if let ArrayElement::Expr(e) = e { Some(e) } else { None })
                .zip(expected_elems.iter())
                .map(|(e, t)| self.check_expr(e, t))
                .collect();
            let typed_elements = typed_elements?;
            // The lowerer packs a tuple whose positions share one numeric type, so a position must
            // carry its declared type where that is numeric, generic, or looser than a numeric
            // element. A union position keeps it too: the slot holds any of its members, and a
            // discriminated one is stored as the union's node, which every read shares. A
            // self-referencing record position keeps its name, so that an element of another layout
            // is converted on the way in.
            let types: Vec<Type> = typed_elements
                .iter()
                .zip(expected_elems.iter())
                .map(|(e, t)| {
                    let declared = match t {
                        Type::TypeVar(id) => *id == u32::MAX || crate::compat::is_rigid_type_param(*id),
                        t => {
                            t.is_flat_scalar()
                                || e.ty().is_flat_scalar()
                                || t.is_self_referencing_record()
                                || matches!(self.expand_named_aliases(t), Type::Union(_))
                                || Type::sum_type_or_null(&self.expand_named_aliases(t))
                                || typed_otherwise_as_function(&e.ty(), t)
                        }
                    };
                    if declared { t.clone() } else { e.ty() }
                })
                .collect();
            return Ok(TypedExpr::MakeArray {
                elements: typed_elements,
                spreads: vec![],
                ty: Type::FixedArray(types),
                span: *span,
            });
        }

        // Singleton string-literal refinement (ADR-010). A bare string literal infers to
        // `String`, but when checked against an expected `StrLit("t")` it is accepted iff its
        // value equals `t`, and the resulting typed expression is narrowed to `StrLit("t")` so
        // it satisfies the literal target (e.g. a discriminant field).
        //
        // The expected type may also be a UNION of string literals (e.g. `DayOfWeek =
        // "Monday" | … | "Sunday"`), possibly behind a `Named` alias. A bare literal that equals
        // one member narrows to that member's `StrLit`, so a `DayOfWeek`-typed binding/argument/
        // return accepts `"Monday"`. Without this, the literal stays `String` and is rejected
        // against the literal-union target. `closed_string_literal_keys` peels `Named` and returns
        // the member literals only when EVERY member is a `StrLit` (the closed-literal-union case).
        if let Expr::StringLit(s, span) = expr {
            if let Type::StrLit(t) = expected {
                if s == t {
                    return Ok(TypedExpr::StringLit(s.clone(), Type::StrLit(t.clone()), *span));
                }
                return Err(Diagnostic::error(
                    *span,
                    format!("Expected literal type \"{}\", got \"{}\"", t, s),
                ));
            }
            // Closed-literal-union target: narrow to the matching member, else error against the
            // whole union. Scoped via `closed_string_literal_keys` so an OPEN union that merely
            // CONTAINS `Str` (e.g. `String | Null`) is untouched — a bare literal stays `String`
            // there and is accepted by ordinary `Str` compatibility downstream.
            if let Some(members) = self.closed_string_literal_keys(expected) {
                if members.iter().any(|m| m == s) {
                    return Ok(TypedExpr::StringLit(s.clone(), Type::StrLit(s.clone()), *span));
                }
                return Err(Diagnostic::error(
                    *span,
                    format!("Expected type {}, got \"{}\"", expected, s),
                ));
            }
            // A union MIXING string literals with non-string members (`StopId | Null`, ADR-010):
            // a literal equal to one of the string-literal members takes that member's `StrLit`,
            // unless the union also admits any `String` (then the literal is fine as `String`).
            // A non-member literal falls through and is rejected by the ordinary check.
            let members = self.flat_union_members(expected);
            if members.len() > 1
                && !members.iter().any(|m| matches!(m, Type::Str) || m.is_any_val())
                && members.iter().any(|m| matches!(m, Type::StrLit(t) if t == s))
            {
                return Ok(TypedExpr::StringLit(s.clone(), Type::StrLit(s.clone()), *span));
            }
        }

        // Object-literal refinement against an expected object/union/named type. Pushing the
        // expected field types down lets a discriminant string literal narrow to its `StrLit`
        // singleton, and (for a union) selects the matching variant by its discriminant tag.
        if let Expr::Object(fields, span, _) = expr {
            if let Some(result) = self.check_object_against(fields, expected, *span)? {
                return Ok(result);
            }
        }

        // Propagate the expected type into the branches of an `if`/`else` (each branch is a
        // tail position whose value is the expression's value), so an object/string literal in
        // a branch is refined against the same expected type (ADR-010). Only when both branches
        // are present (a bare `if ... then x` has an implicit Null else and is handled below).
        //
        // Bidirectional-push fix for the match-arm-union-vs-declared-object bug: when the
        // expected type is structured (an object / named object / union), each branch is checked
        // against the expected type rather than inferred-then-unioned. This refines object
        // literals structurally AND lets an `AnyVal`-typed branch be accepted against a structured
        // object return type (see `check_branch_against` / `branch_value_compatible`), instead of
        // forming `AnyVal | {concrete}` and rejecting that union against the declared return.
        if let Expr::If { condition, then_branch, else_branch, span, .. } = expr {
            // An explicit `else null` is normally left to inference; but against a nullable MAP
            // type (`{ K: V } | Null`, e.g. a map-spread source — ADR-027) the object literal in
            // the other branch must be directed at the map so its values are stored as `V`.
            let nullable_map_target = matches!(expected, Type::Union(vs)
                if vs.iter().any(|v| matches!(v, Type::Null))
                    && vs.iter().any(|v| matches!(v, Type::Map { .. })));
            // Likewise against a nullable LITERAL union (`StopId | Null`, ADR-010): a bare
            // literal in the other branch must be checked against the literal members, or it is
            // inferred as `String` and rejected.
            let literal_target = self
                .flat_union_members(expected)
                .iter()
                .any(|m| matches!(m, Type::StrLit(_) | Type::IntLit(_)));
            // And against a nullable SUM (`L | Null`): the variant literal in the other branch must be checked
            // against the sum's members, or its tag field is inferred as `String` and rejected.
            let nullable_sum_target = is_nullable_discriminated_sum_union(expected);
            // And against a record with a literal tag (`Error | Null`), for the same reason one level down.
            let tagged_record_target = self.holds_literal_field(expected, 0);
            // A branch passing a proven `AnyVal` variable must be checked against the type inside the
            // condition's scope, where the proof holds.
            let proving = !self.types_compatible(&crate::resolve::any_val_type(), expected)
                && self.compound_condition_narrowings(condition).iter().any(|f| !f.proves.is_empty());
            if proving
                || ((self.push_lists
                        || (expected_pushes_into_branches(expected) || array_literal_tails(expected, expr) || lambda_for_function(expected, expr))
                            && array_branches_pushable(expected, expr))
                    && (!matches!(else_branch.as_ref(), Expr::NullLit(_)) || nullable_map_target
                        || lambda_for_function(expected, expr)
                        || literal_target
                        || nullable_sum_target
                        || tagged_record_target))
            {
                let in_tail = self.in_tail_position;
                self.in_tail_position = false;
                let typed_cond = self.check_expr(condition, &Type::Bool).map_err(|mut error| {
            Self::add_condition_help(condition, &mut error);
            error
        })?;
                self.in_tail_position = in_tail;
                let consumed_before = self.consumed_streams.clone();
                let narrowing_facts = self.compound_condition_narrowings(condition);
                let mut kills = std::collections::HashSet::new();
                let mut then_kills = std::collections::HashSet::new();
                let ev0 = self.index_events.len();
                let before = self.index_narrowings.clone();
                let (typed_then, then_facts) = self.on_path(&before, |this| this.in_branch(&mut then_kills, |this| {
                    this.env.push_scope();
                    this.apply_narrowings_list(&narrowing_facts, true);
                    let r = this.check_branch_against(then_branch, expected);
                    this.env.pop_scope();
                    r
                }));
                let typed_then = typed_then?;
                let then_touched: std::collections::HashSet<usize> = self.env.last_branch_touched.iter().copied().collect();
                let then_events = std::mem::take(&mut self.last_branch_events);
                let then_diverges = Self::diverges(&typed_then);
                if !then_diverges {
                    kills.extend(then_kills.iter().copied());
                }
                let consumed_then = if then_diverges { consumed_before.clone() } else { self.consumed_streams.clone() };
                self.consumed_streams = consumed_before.clone();
                self.in_tail_position = in_tail;
                let mut else_kills = std::collections::HashSet::new();
                let (typed_else, else_facts) = self.on_path(&before, |this| this.in_branch(&mut else_kills, |this| {
                    this.env.push_scope();
                    this.apply_narrowings_list(&narrowing_facts, false);
                    let r = this.check_branch_against(else_branch, expected);
                    this.env.pop_scope();
                    r
                }));
                let typed_else = typed_else?;
                let else_touched: std::collections::HashSet<usize> = self.env.last_branch_touched.iter().copied().collect();
                let else_events = std::mem::take(&mut self.last_branch_events);
                let else_diverges = Self::diverges(&typed_else);
                if else_diverges {
                    self.consumed_streams = consumed_before;
                } else {
                    kills.extend(else_kills.iter().copied());
                }
                self.join_branches(&kills);
                let ends: Vec<_> = [(then_diverges, then_facts), (else_diverges, else_facts)].into_iter().filter(|(diverges, _)| !diverges).map(|(_, facts)| facts).collect();
                self.join_facts(before, &ends);
                self.survivor_kills = match (then_diverges, else_diverges) {
                    (true, false) => else_touched,
                    (false, true) => then_touched,
                    _ => std::collections::HashSet::new(),
                };
                self.survivor_events = match (then_diverges, else_diverges) {
                    (true, false) => else_events,
                    (false, true) => then_events,
                    _ => Vec::new(),
                };
                self.consumed_streams.extend(consumed_then);
                // Both branches were CHECKED compatible against `expected` (the declared
                // return / context type). Prefer `expected` itself as the result type when it
                // is a structured (object / union / named) target rather than re-`unify`ing the
                // branches' independently-inferred types. The re-unify loses information the
                // declared type carries: for a recursive sum union (`Num | BinOp` where
                // `BinOp.left/right : Expr`), each branch's inferred type EXPANDS the recursive
                // child to its structural `Object {…}` shape, so `unify_types` produces a union
                // whose children are `Object`, not `Named("Expr")`. lin-ir's
                // `sum_recursive_self_name` then fails to see the recursive child and the whole
                // value falls back to the BOXED representation — and an `if`/`else` tail-return
                // sum literal mis-tags its children (the tail-return pushdown bug). Using
                // `expected` keeps the `Named` recursive-child markers so the construction stays
                // unboxed and consistent with the direct-literal-return path. Sound because the
                // branches already passed the `types_compatible(&ty, expected)` gate in
                // `check_branch_against`. SCOPED to a SUM type (`sum_type_eligible`): only there
                // does the re-unify actually lose load-bearing structure (the `Named` recursive
                // children). For plain objects / sealed records the unify path is equivalent and
                // is what the sealed-stack RC-suppression analysis is tuned for — overriding it
                // there regressed that optimisation (it keys off the unified result type), so we
                // leave it untouched.
                let result_type = if is_discriminated_sum_union(expected) || nullable_sum_target {
                    expected.clone()
                } else {
                    unify_types(&[typed_then.ty(), typed_else.ty()])
                };
                return Ok(TypedExpr::If {
                    cond: Box::new(typed_cond),
                    then_br: Box::new(typed_then),
                    else_br: Box::new(typed_else),
                    result_type,
                    span: *span,
                });
            }
        }

        // Bidirectional-push for `match`: check each arm body against the expected type when the
        // expected type is structured. Same rationale as the `if` branch above — this is the root
        // cause of the match-arm-union-vs-declared-object bug (an `AnyVal` arm + a concrete-object
        // arm declared `: R` was inferred independently, unioned into `AnyVal | {concrete}`, and
        // that union rejected against `R`). Each arm is now checked against `R` directly.
        if let Expr::Match { scrutinee, arms, span, .. } = expr {
            if self.push_lists
                || (expected_pushes_into_branches(expected) || array_literal_tails(expected, expr) || lambda_for_function(expected, expr))
                    && array_branches_pushable(expected, expr)
            {
                return self.check_match(scrutinee, arms, expected, *span);
            }
        }

        // Propagate the expected type into the final expression of a block — for `StrLit`
        // singleton refinement (ADR-010), non-default scalar widths (block whose tail is a bare
        // numeric literal adopts the declared width), and STRUCTURED types (Object / Named /
        // Union). The structured-type case lets a sealed-record expected type flow into a nested
        // `if`/`match` inside the block via `check_branch_against` → `check_object_fields`,
        // producing sealed object literals. Without this, `check_expr(block, sealed_Cursor)`
        // would fall through to `infer_expr(block)` → `infer_if` → `infer_object` → unsealed,
        // triggering a `Coerce` at the function-return boundary (sealed_project_from →
        // lin_map_get per field) even though the object was NEVER stored in a LinMap.
        // Also fires for a `FixedArray` (tuple) expected type when the block's final expression
        // is itself an array literal — the positional tuple check in `check_expr` then validates
        // each element against its declared type. This is deliberately gated on the final
        // expression being an array literal so `if`/`match`/`??` block-tail bodies are not
        // affected (they still go through `infer_expr`, preserving their existing inference).
        // An expected array type whose block tails are all array literals also pushes
        // (`array_literal_tails`).
        let block_push = self.push_lists
            || expected_pushes_into_branches(expected)
            || lambda_for_function(expected, expr)
            || array_literal_tails(expected, expr)
            || matches!((expected, final_expr_of_block(expr)), (Type::FixedArray(_), Some(Expr::Array(..))));
        if let (Expr::Block(stmts, final_expr, span, _), true) = (expr, block_push) {
            self.env.push_scope();
            // Forward-declare function-literal `val` bindings in this block so they can refer to
            // themselves and each other regardless of definition order (local recursion / mutual
            // recursion), exactly as `infer_block` does. Without this, a block checked via the
            // expected-type-directed path (which fires when the enclosing function's declared
            // return is a Union / Named / Object / sized-scalar type) would never hoist its inner
            // function-vals, so a local recursive helper returning e.g. `T | Null` could not call
            // itself ("Undefined variable") — while the same helper with a plain `Int32` return
            // (inferred via `infer_block`) worked.
            self.forward_declare_functions_in(stmts);
            let index_narrow_base = self.index_narrowings.len();
            let views_base = self.same_record_views.len();
            let mut typed_stmts = Vec::new();
            // A block's non-final statements are NOT in tail position; only its final expression
            // is. Clear the flag while checking the statements (mirroring `infer_block`) so a
            // self-recursive call in a `val` RHS isn't mis-marked a tail call — that produced a
            // bogus `TailCall` whose result temp is then read by the (live) tail expression,
            // yielding an undefined-SSA-temp crash in codegen. Restore for the final expression.
            let block_tail = self.in_tail_position;
            self.in_tail_position = false;
            let mut diverged = false;
            for (i, stmt) in stmts.iter().enumerate() {
                self.note_local_mix(stmt, &stmts[i + 1..], final_expr);
                self.note_alias_written(stmt, &stmts[i + 1..], final_expr);
                self.check_stmt_and_flow(stmt, &mut typed_stmts, &mut diverged)?;
            }
            self.in_tail_position = block_tail && !diverged;
            if diverged {
                self.warn_unreachable_tail(final_expr);
            }
            let typed_final = if diverged { self.infer_expr(final_expr)? } else { self.check_expr(final_expr, expected)? };
            self.in_tail_position = block_tail;
            let block_ty = if diverged { Type::Never } else { typed_final.ty() };
            self.leave_block_facts(index_narrow_base, views_base);
            self.env.pop_scope();
            return Ok(TypedExpr::Block {
                stmts: typed_stmts,
                expr: Box::new(typed_final),
                ty: block_ty,
                span: *span,
            });
        }

        // Expected-result-type-driven generic inference (ADR-017). For a generic CALL / DOT-CALL
        // whose context supplies an expected type, stash that type so `infer_call`/`infer_dot_call`
        // can unify it against the function's declared return to PRE-SEED its type-parameter
        // substitutions BEFORE the arguments are checked (so a lambda argument receives a concrete
        // expected type, and a dot-call receiver an expected type derived through the chain). The
        // call consumes (takes) the field immediately, so it never leaks into nested argument
        // inference; the compatibility check at the tail of this function still validates the
        // result against `expected`, so this is purely an inference HINT (sound either way). We only
        // set it for an expected type that could actually constrain a type parameter — a structured
        // (non-`TypeVar`) type — and restore the previous value afterwards (calls nest).
        let set_expected_call_result = matches!(expr, Expr::Call { .. } | Expr::DotCall { .. })
            && !matches!(expected, Type::TypeVar(_));
        let inferred = if set_expected_call_result {
            let saved = self.expected_call_result.replace(expected.clone());
            let r = self.infer_expr(expr);
            self.expected_call_result = saved;
            r?
        } else if matches!(expected, Type::Array(_)) && matches!(expr, Expr::If { .. } | Expr::Match { .. }) && !self.push_lists {
            // Branches that cannot be typed by themselves are each checked against the list.
            let snapshot = self.checker_state_snapshot();
            match self.infer_spread_literal(expr, expected) {
                Ok(typed) => typed,
                Err(error) => {
                    self.restore_checker_state(snapshot);
                    return self.check_again(expr, error, |checker| checker.check_expr(expr, expected), expected);
                }
            }
        } else {
            self.infer_spread_literal(expr, expected)?
        };
        let inferred = if matches!(inferred, TypedExpr::If { .. } | TypedExpr::Match { .. } | TypedExpr::Block { .. }) {
            self.settle_anyval(inferred, expected)?
        } else {
            inferred
        };
        // Contextual integer widening (ADR-019): compute integer arithmetic in the wider expected
        // type rather than at the operands' width and widening only the result. Must run BEFORE the
        // compatibility check (a mixed-signedness root like `Int32 + UInt8` infers `Int64`).
        // A number itself is left to the check: only the numbers a literal holds are rewritten here.
        let inferred = if !expected.is_numeric() {
            self.widen_to_expected(inferred, expected)
        } else if expected.is_integer()
            && (inferred.ty().is_integer()
                || matches!(inferred, TypedExpr::If { .. } | TypedExpr::Match { .. } | TypedExpr::Block { .. }))
        {
            Self::widen_arith_to(inferred, expected)
        } else {
            inferred
        };
        // ADR-009: an inferred `if` (an `else null` branch is left to inference above) whose other
        // branch is a record literal with `AnyVal` fields — `if c then { "x": j["b"] } else null`
        // against `P | Null` — gets the same checked conversion of those fields as the pushed-down
        // form, before the compatibility check (which would reject `{ "x": AnyVal } | Null`).
        let inferred = if matches!(inferred, TypedExpr::If { .. }) {
            self.coerce_literal_dynamic_parts(inferred, expected)
        } else {
            inferred
        };
        let actual_ty = inferred.ty();

        // Refine a fresh `arrayAllocate(n)` against an `Array(_)` expectation (Phase 4.5). The
        // `lin_array_allocate` intrinsic returns the AnyVal-wildcard array `Array(TypeVar(MAX))`.
        // Inside a GENERIC combinator (e.g. `map<…, U>(...): U[] => arrayAllocate(n)`), the body
        // is checked against the abstract return `Array(U)`. We retype the wildcard result to
        // that expected `Array(elem)` so the element type is `U` (the generic param), NOT the
        // never-substituted `MAX` wildcard. When the function is later MONOMORPHIZED at `U=Int32`,
        // type substitution turns the recorded `result_type` into `Array(Int32)`, which finally
        // reaches codegen's `ArrayAllocate` as a concrete-scalar element type — there it emits a
        // FLAT allocation, so the producer's representation matches the concrete-typed reader
        // (which already reads flat via `lin_flat_array_get_<sfx>`). Without this, the result
        // stays tagged while a `Int32[]`-typed reader reads it flat → reinterprets 16-byte tagged
        // slots as packed scalars → garbage.
        //
        // SOUND because (a) the value is a fresh allocation whose representation the compiler
        // fully controls end-to-end, and (b) it is gated STRICTLY to the `lin_array_allocate`
        // intrinsic — no other `AnyVal[]`-returning call (slice/concat/parse, whose runtime
        // representation we do NOT control) is ever refined. The codegen flat/tagged decision is
        // independently re-gated on `is_flat_scalar`, so a `String[]` or a still-abstract generic
        // element stays TAGGED. NO-OP for current code: the only caller today is the non-generic
        // stdlib `arrayAllocate` wrapper, whose body is checked against `AnyVal` (`Array(MAX)` =
        // `Array(MAX)`), so the element is unchanged and the allocation stays tagged.
        if Self::is_fresh_array_allocate_call(expr) {
            if let (Type::Array(actual_elem), Type::Array(exp_elem)) = (&actual_ty, expected) {
                let actual_is_wildcard = matches!(actual_elem.as_ref(), Type::TypeVar(n) if *n == u32::MAX);
                let exp_is_wildcard = matches!(exp_elem.as_ref(), Type::TypeVar(n) if *n == u32::MAX);
                if actual_is_wildcard && !exp_is_wildcard {
                    return Ok(Self::retype_call_result(inferred, expected.clone()));
                }
            }
        }

        // A record literal is exact: a field it omits is absent (ADR-021).
        if !self.expr_types_compatible(expr, &actual_ty, expected) {
            let mut copied = inferred.clone();
            if self.tuple_tails_as_list(&mut copied, expected)
                && !self.function_value_crosses_anyval(expr, &actual_ty, expected)
                && self.types_compatible(&copied.ty(), expected)
            {
                return Ok(copied);
            }
            if set_expected_call_result {
                if let Some(typed) = self.check_call_against_members(expr, &actual_ty, expected) {
                    return Ok(typed);
                }
            }
            let mut msg = format!("Expected type {}, got {}", expected, actual_ty);
            if let Some(breakdown) = self.explain_mismatch_from(&actual_ty, expected, Self::is_exact_record_literal(expr)) {
                msg.push_str(&breakdown);
            }
            let mut diag = self.with_rigid_type_param_help(Diagnostic::error(expr.span(), msg), &actual_ty, expected);
            if let (Expr::Object(fs, _, _), Type::Object { fields, .. }) = (expr, &actual_ty) {
                let has_spread = fs.iter().any(|f| matches!(f, lin_parse::ast::ObjectField::Spread(_)));
                if has_spread && fields.values().any(|t| matches!(t, Type::TypeVar(n) if *n == u32::MAX)) {
                    diag = diag.with_help(
                        "the fields are AnyVal because a spread of a value whose type is not a record may replace them; \
                         put the spread first, or give the spread value a record type",
                    );
                }
            }
            // Hint for the common slip of a SCALAR annotation on an ARRAY literal value
            // (`val x: UInt8 = [1, 2, 3]`). The annotation describes one scalar but the value
            // is an array; if the array's elements are compatible with the scalar, the user
            // almost certainly meant to annotate the element type with `[]` (`UInt8[]`).
            if let (Type::Array(elem_ty), true) =
                (&actual_ty, expected.is_numeric() && matches!(expr, Expr::Array(..)))
            {
                // The element type is compatible with the scalar annotation either directly
                // (`UInt8` ← `UInt8`) or via numeric family (the literal default `Int32` vs a
                // narrower/unsigned `UInt8` annotation — same family, so `UInt8[]` is the fix).
                if self.types_compatible(elem_ty, expected) || elem_ty.is_numeric() {
                    diag = diag.with_help(format!(
                        "did you mean `{0}[]`? (the value is an array; annotate the array element type with `[]`)",
                        expected
                    ));
                }
            }
            // A branch typed on its own may hold a fresh literal which only the expected type can type.
            if matches!(expr, Expr::If { .. } | Expr::Match { .. } | Expr::Block(..)) && !self.push_lists {
                return self.check_again(expr, diag, |checker| checker.check_expr(expr, expected), expected);
            }
            return Err(diag);
        }

        let inferred = self.type_spread_record(inferred, expected);
        if &actual_ty != expected && actual_ty.is_numeric() && expected.is_numeric() {
            Ok(TypedExpr::Coerce {
                span: inferred.span(),
                from: actual_ty,
                to: expected.clone(),
                expr: Box::new(inferred),
            })
        } else {
            Ok(inferred)
        }
    }

    /// A literal that spreads records is a packed record of its own fields, built field by field
    /// with no conversion. Where `expected` is a record it can be built as directly (every field
    /// already storable), it takes that type. Where it must be converted as a whole, it is left
    /// open, which merges through a map and shares what the source holds.
    fn type_spread_record(&self, mut typed: TypedExpr, expected: &Type) -> TypedExpr {
        let TypedExpr::MakeObject { spreads, ty, .. } = &mut typed else { return typed };
        let Some(own) = Type::sealed_fields(ty).filter(|_| !spreads.is_empty()).cloned() else { return typed };
        let expected = self.expand_named_aliases(expected);
        let kept = *ty == expected
            || matches!(&expected, Type::Union(members) if members.contains(ty));
        if kept {
            return typed;
        }
        let storable = Type::sealed_fields(&expected).is_some_and(|wanted| {
            wanted.iter().all(|(key, want)| own.get(key).is_some_and(|have| want.stores_as_is(have)))
        });
        *ty = if storable { expected } else { Type::object(own) };
        typed
    }

    /// True when `expr` is a direct call to the `lin_array_allocate` allocation intrinsic — a
    /// freshly-allocated array whose representation the compiler fully controls, so it is safe
    /// to refine its (AnyVal-wildcard) element type to a concrete expected scalar array type and
    /// emit a flat allocation. Only this exact intrinsic qualifies; the user-facing
    /// `arrayAllocate` stdlib wrapper erases to `AnyVal` and is non-generic, so refining at its
    /// call site would not change the (tagged) array it actually allocates internally.
    fn is_fresh_array_allocate_call(expr: &Expr) -> bool {
        match expr {
            Expr::Call { func, .. } => matches!(func.as_ref(), Expr::Ident(n, _) if n == "lin_array_allocate"),
            _ => false,
        }
    }

    /// Replace a `TypedExpr::Call`'s `result_type` with `new_ty`. Used to retype a fresh
    /// `arrayAllocate` from the AnyVal-wildcard array to a concrete scalar array type.
    fn retype_call_result(call: TypedExpr, new_ty: Type) -> TypedExpr {
        match call {
            TypedExpr::Call { func, args, is_tail, partial, span, .. } => TypedExpr::Call {
                func, args, result_type: new_ty, is_tail, partial, span,
            },
            other => other,
        }
    }

    /// Infer `expr`'s type. When `record_expr_types` is on (the LSP sets it; build/check/test
    /// leave it off, so they pay nothing), every successfully-inferred expression's type is also
    /// recorded against the node's identity — its `span()` + `full_span()` pair — and rendered
    /// (zonked) at the end of `check_module` into `expr_types`. The LSP uses it to type any dot
    /// receiver it locates in the AST (`f(x).▮`, `xs[0].▮`, `(a ?? b).▮`), whose type is otherwise
    /// recorded nowhere: `span_type_map` holds identifier uses (and binary operations) only.
    pub(crate) fn infer_expr(&mut self, expr: &Expr) -> Result<TypedExpr, Diagnostic> {
        let r = self.infer_expr_node(expr);
        if self.record_expr_types {
            if let Ok(typed) = &r {
                self.expr_type_records.push((expr.span(), expr.full_span(), typed.ty()));
            }
        }
        r
    }

    fn infer_expr_node(&mut self, expr: &Expr) -> Result<TypedExpr, Diagnostic> {
        if let Some(r) = self.discard_tail_leaf(expr) {
            return r;
        }
        if let Some(r) = self.infer_literal_tail(expr) {
            return r;
        }
        if self.in_tail_position && !Self::inherits_tail_position(expr) {
            self.in_tail_position = false;
            let r = self.infer_expr_dispatch(expr);
            self.in_tail_position = true;
            return r;
        }
        self.infer_expr_dispatch(expr)
    }

    fn infer_expr_dispatch(&mut self, expr: &Expr) -> Result<TypedExpr, Diagnostic> {
        match expr {
            // Integer literal with no surrounding context. An explicit suffix pins the type
            // (spec §2.6). Otherwise the literal defaults to Int32 (spec §21) when it fits,
            // but a value beyond Int32 widens its default to the smallest type that holds it
            // (Int64, then UInt64 for decimals above i64::MAX) so the value is PRESERVED —
            // never silently truncated. The value is still available for context re-typing at
            // call sites / operators (`call.rs`, `ops.rs`), so e.g. `f(5_000_000_000)` into an
            // Int64 param still works.
            Expr::IntLit(v, suffix, span) => {
                if suffix.is_some() {
                    self.suffixed_literals.insert((span.file_id, span.start, span.end));
                }
                match suffix {
                    Some(suf) => {
                        let ty = suffix_to_type(*suf);
                        if ty.is_integer() {
                            check_suffixed_int_literal_fits(*v, &ty, *span)?;
                            Ok(TypedExpr::IntLit(*v, ty, *span))
                        } else {
                            // Float suffix on an integer literal (e.g. `42f32`).
                            Ok(TypedExpr::FloatLit(*v as f64, ty, *span))
                        }
                    }
                    None => Ok(TypedExpr::IntLit(*v, default_int_literal_type(*v), *span)),
                }
            }
            Expr::FloatLit(v, suffix, span) => {
                if suffix.is_some() {
                    self.suffixed_literals.insert((span.file_id, span.start, span.end));
                }
                let ty = match suffix {
                    Some(suf) => suffix_to_type(*suf),
                    None => Type::Float64,
                };
                Ok(TypedExpr::FloatLit(*v, ty, *span))
            }
            Expr::StringLit(s, span) => Ok(TypedExpr::StringLit(s.clone(), Type::Str, *span)),
            Expr::BoolLit(b, span)   => Ok(TypedExpr::BoolLit(*b, *span)),
            Expr::NullLit(span)      => Ok(TypedExpr::NullLit(*span)),
            Expr::Return(value, span) => self.check_return(value.as_deref(), *span, None),
            Expr::Ident(name, span)  => {
                let typed = self.infer_ident(name, *span)?;
                if self.callee_starts.contains(&span.start) {
                    return Ok(typed);
                }
                let typed = self.with_expanded_signature(typed);
                Ok(self.eager_value_type(name, typed))
            }
            Expr::BinaryOp { left, op, right, span } => self.infer_binary_op(left, *op, right, *span),
            Expr::Coalesce { left, right, span } => self.infer_coalesce(left, right, *span),
            Expr::UnaryOp { op, operand, span } => self.infer_unary_op(*op, operand, *span),
            Expr::Call { func, args, partial, span, .. }  => {
                if let Some(dir) = self.source_dir_literal(func, args, *partial) {
                    return Ok(TypedExpr::StringLit(dir, Type::Str, *span));
                }
                let log_mark = self.closure_log.len();
                let outer = std::mem::replace(&mut self.guessed_expectation, true);
                let r = self.infer_call(func, args, *partial, *span);
                self.guessed_expectation = outer;
                self.note_typed_call(Self::callee_name(func), &r, log_mark);
                let keeps = r.as_ref().is_ok_and(|t| self.call_keeps_facts(t));
                self.clear_index_narrowings_after_call(*span, keeps);
                if let Ok(t) = &r { self.note_handle_call(t); }
                r
            }
            Expr::DotCall { receiver, method, method_span, args, partial, span, .. } => {
                let log_mark = self.closure_log.len();
                let outer = std::mem::replace(&mut self.guessed_expectation, true);
                let r = self.infer_dot_call(receiver, method, *method_span, args, *partial, *span);
                self.guessed_expectation = outer;
                self.note_typed_call(Some(method.as_str()), &r, log_mark);
                let keeps = r.as_ref().is_ok_and(|t| self.call_keeps_facts(t));
                self.clear_index_narrowings_after_call(*span, keeps);
                if let Ok(t) = &r { self.note_handle_call(t); }
                r
            }
            Expr::Index { object, key, span, .. }         => self.infer_index(object, key, *span),
            Expr::If { condition, then_branch, else_branch, span, .. } => self.infer_if(condition, then_branch, else_branch, *span),
            Expr::Match { scrutinee, arms, span, .. }     => self.infer_match(scrutinee, arms, *span),
            Expr::Block(stmts, final_expr, span, _)      => self.infer_block(stmts, final_expr, *span),
            Expr::Function { type_params, params, return_type, body, span, .. } => self.infer_function(type_params, params, return_type, body, *span, None, None),
            Expr::Object(fields, span, _)                => self.infer_object(fields, *span),
            Expr::Array(elements, span, _)               => self.infer_array(elements, *span),
            Expr::Assign { target, value, span }      => self.infer_assign(target, value, *span),
            Expr::IndexAssign { object, key, value, span, .. } => self.infer_index_assign(object, key, value, *span),
            Expr::StringInterp(parts, span)           => self.infer_string_interp(parts, *span),
            Expr::Is { expr, pattern, span } => {
                let typed_expr = self.infer_expr(expr)?;
                if !is_null_pattern(pattern) {
                    self.note_tested_place(expr);
                }
                // The pattern's bindings are scoped to this boolean expression: they are never
                // readable afterwards, and must not leak into the enclosing scope (#245).
                self.env.push_scope();
                let typed_pattern = self.check_pattern(pattern, &typed_expr.ty());
                self.env.pop_scope();
                let typed_pattern = typed_pattern?;
                Ok(TypedExpr::Is { expr: Box::new(typed_expr), pattern: typed_pattern, span: *span })
            }
            Expr::Has { expr, pattern, span } => {
                let typed_expr = self.infer_expr(expr)?;
                // The pattern's bindings are scoped to this boolean expression: they are never
                // readable afterwards, and must not leak into the enclosing scope (#245).
                self.env.push_scope();
                let typed_pattern = self.check_has_pattern(pattern, &typed_expr.ty());
                self.env.pop_scope();
                let typed_pattern = typed_pattern?;
                // The expression is a match on the same pattern, so that the two cannot differ.
                let arm = |pattern, result| TypedMatchArm {
                    pattern,
                    guard: None,
                    body: TypedExpr::BoolLit(result, *span),
                    span: *span,
                };
                Ok(TypedExpr::Match {
                    scrutinee: Box::new(typed_expr),
                    arms: vec![arm(TypedMatchPattern::Has(typed_pattern), true), arm(TypedMatchPattern::Else, false)],
                    result_type: Type::Bool,
                    span: *span,
                })
            }
            Expr::TupleArgs(exprs, span) => {
                if exprs.len() == 1 {
                    self.infer_expr(&exprs[0])
                } else {
                    let typed: Result<Vec<_>, _> = exprs.iter().map(|e| self.infer_expr(e)).collect();
                    let typed = typed?;
                    let types: Vec<Type> = typed.iter().map(|t| t.ty()).collect();
                    Ok(TypedExpr::MakeArray { elements: typed, spreads: vec![], ty: Type::FixedArray(types), span: *span })
                }
            }
            // `StopId[]` outside a `fromJson` receiver / first argument (which intercept it).
            Expr::TypeRef(te, span, _) => Err(Diagnostic::error(
                *span,
                format!(
                    "`{}` is an array type, not a value (an index needs a key); a type expression is only valid as the target of `fromJson`, e.g. `{}.fromJson(value)`",
                    lin_parse::formatter::fmt_type(te),
                    lin_parse::formatter::fmt_type(te),
                ),
            )),
        }
    }

    /// A function used as a value is declared with its parameter and return types in full: one
    /// named before its declaration still has the alias names its forward declaration recorded,
    /// which lay a record out differently from the function's own body.
    fn with_expanded_signature(&self, value: TypedExpr) -> TypedExpr {
        let TypedExpr::LocalGet { slot, mut ty, span } = value else { return value };
        if let Type::Function { params, ret, .. } = &mut ty {
            for param in params.iter_mut() {
                *param = self.expand_named_aliases(param);
            }
            **ret = self.expand_named_aliases(ret);
        }
        TypedExpr::LocalGet { slot, ty, span }
    }

    pub(crate) fn infer_ident(&mut self, name: &str, span: Span) -> Result<TypedExpr, Diagnostic> {
        // ADR-014: an overloaded function name has no single type, so it cannot be used as a bare
        // value (passed, stored, returned). Only a direct call can select an overload from the
        // argument types — the direct-call path in `infer_call` bypasses this method.
        if self.env.is_overloaded(name) {
            return Err(Diagnostic::error(
                span,
                format!("`{}` is an overloaded function and cannot be used as a value", name),
            )
            .with_help(
                "call it directly so the overload can be resolved from the argument types (spec §14.6)"
                    .to_string(),
            ));
        }
        let ty = self.env.effective_type(name).ok_or_else(|| {
            let mut diag = Diagnostic::error(span, format!("Undefined variable '{}'", name));
            diag.help = self.undefined_name_help(name, None);
            diag
        })?;
        let ty = match ty {
            Type::Function { .. } => self.resolve_inferred_params(ty),
            _ => ty,
        };
        let (var_scope_depth, info) = self.env.lookup_with_depth(name).unwrap();
        let slot = info.slot;
        let unsure_of = info.declared_ty.clone().filter(|declared| info.unsure && *declared != info.ty);
        // `lin_*` intrinsics are compiler-internal and must only be referenced from the trusted
        // stdlib (which re-exports them under clean names) — never from user code
        // (ADR-032). The `allow_intrinsics` flag is true for stdlib modules and when the
        // LIN_ALLOW_INTRINSICS test escape hatch is set.
        if !self.allow_intrinsics {
            if let Some(intr) = self.intrinsic_slots.get(&slot) {
                return Err(Diagnostic::error(
                    span,
                    format!("`{}` is a compiler-internal intrinsic and cannot be used in user code", intr),
                ).with_help("import the equivalent function from the standard library instead (e.g. `print` from \"std/io\", `arrayAllocate` from \"std/array\", or use index-assignment `obj[key] = value` instead of `lin_object_set`)".to_string()));
            }
        }
        let is_mutable = info.mutable;
        let def_span = info.def_span;
        self.note_use(slot, span);
        // Record as a capture in every enclosing function where the variable was defined
        // in a strictly outer scope. This handles multi-level captures: when an inner
        // closure (depth N) captures a variable from depth D < N, ALL intermediate
        // closures also need to capture it so each can pass it down to its inner closure.
        // Global scope (depth 0) is always accessible directly — never captured.
        // A function's reference to itself is recorded like any other, for the closures nested in
        // it, and then removed from the function's own captures.
        if var_scope_depth > 0 {
            // Shared with the dot-call method-callee path (`record_dot_call_capture`) — the multi-
            // level capture rule lives in one place; see `record_capture_in_enclosing_fns`.
            // The env holds the binding as it was declared; a narrowed read inside the closure
            // unboxes from that, so the capture is recorded at the declared type.
            let declared = self.env.lookup(name).and_then(|i| i.declared_ty.clone()).unwrap_or_else(|| ty.clone());
            self.record_capture_in_enclosing_fns(var_scope_depth, slot, is_mutable, name, &declared);
        }
        // Affine use-after-move check (streams brief §7): ANY read of a `Stream`-typed binding
        // that has ALREADY been consumed (moved into an ownership-taking adapter/terminal) is a
        // use-after-move ERROR. The CONSUMING happens at the call site (`mark_stream_consumed`),
        // not here — low-level BORROWS (`read`/`close`) read the binding without consuming it, so
        // a recursive pull loop may read it repeatedly; only an ownership-taking op moves it.
        if type_is_streamish(&ty) && self.consumed_streams.contains(&slot) {
            return Err(Diagnostic::error(
                span,
                format!(
                    "Stream `{}` is used after it was consumed — a stream is affine: it can be used once, and \
                     passing it to a function consumes it. Use the stream that function returns, \
                     or open the source again for a second pass.",
                    name
                ),
            ).with_note(def_span.unwrap_or(span), "first bound here"));
        }
        // a function with hidden record-bounded parameters named as a plain
        // value (no call, no function-typed context) is the function over exactly its declared fields.
        let ty = if !self.rec_keep.contains(&span.start) {
            match &ty {
                Type::Function { params, .. } => {
                    let mut d: std::collections::HashMap<u32, Type> = std::collections::HashMap::new();
                    for p in params {
                        if let Type::TypeVar(id) = p {
                            if !crate::compat::is_rigid_type_param(*id) {
                                if let Some(Type::Object { fields, .. }) = crate::compat::record_bound(*id) {
                                    d.insert(*id, Type::object_sealing(fields.into()));
                                }
                            }
                        }
                    }
                    if d.is_empty() { ty } else { super::helpers::apply_type_subs(&ty, &d) }
                }
                _ => ty,
            }
        } else { ty };
        self.span_type_map.push((span, ty.to_string(), def_span));
        let read = TypedExpr::LocalGet { slot, ty: ty.clone(), span };
        Ok(match unsure_of {
            Some(declared) => {
                let held = TypedExpr::LocalGet { slot, ty: declared, span };
                self.checked_read(&held, &ty, name, LATER_OPERAND, read, span)
            }
            None => read,
        })
    }

    /// Mark the Stream binding referenced by `arg` (a simple identifier bound to a streamish type)
    /// as CONSUMED — called at an OWNERSHIP-TAKING stream call site (an adapter/terminal). A later
    /// read of the same binding then errors in `infer_ident`. No-op for non-identifier args (a
    /// freshly-built pipeline expression owns itself) or non-stream bindings.
    pub(crate) fn mark_stream_consumed(&mut self, arg: &Expr) {
        if let Expr::Ident(name, _) = arg {
            if let Some((_, info)) = self.env.lookup_with_depth(name) {
                let slot = info.slot;
                let ty = info.ty.clone();
                if type_is_streamish(&ty) {
                    self.consumed_streams.insert(slot);
                }
            }
        }
    }

    /// An array/tuple index must be an integer (any width, an integer-literal type, or a union of
    /// them). Unresolved inference variables and `AnyVal` are accepted: they are resolved later.
    fn check_array_index_key(&self, key_ty: &Type, key_span: Span) -> Result<(), Diagnostic> {
        fn ok(t: &Type) -> bool {
            match t {
                Type::TypeVar(_) => true,
                Type::Union(vs) => vs.iter().all(ok),
                t => t.is_int_ish(),
            }
        }
        let resolved = self.resolve_named_body(key_ty).unwrap_or_else(|| key_ty.clone());
        if ok(&resolved) {
            return Ok(());
        }
        Err(Diagnostic::error(key_span, format!("array index must be an integer, found `{}`", key_ty))
            .with_help("index an array with an `Int32`/`Int64`/… value; use `.at(i)` or an integer expression"))
    }

    fn only_removes_null(&self, fact: &IndexNarrow) -> bool {
        self.place_path_type(&fact.path)
            .and_then(|declared| declared.without_null())
            .is_some_and(|rest| self.drop_resolved(&rest) == self.drop_resolved(&fact.ty))
    }

    pub(crate) fn infer_index(&mut self, object: &Expr, key: &Expr, span: Span) -> Result<TypedExpr, Diagnostic> {
        let coalesced = std::mem::take(&mut self.coalesced_read);
        let typed_obj = self.infer_expr(object)?;
        let typed_key = self.infer_expr(key)?;
        // Flow-narrowing for an index place (`m[k]`) under an active `if m[k] != null` test: read
        // the tightened type instead of the default `T | Null`. Sound because the same stable
        // `obj`/`key` denote the same slot; the narrowing only drops `Null`.
        // The left of `??` keeps its `Null` when that is all a fact removes, so a default written for a
        // place known to hold a value stays valid.
        let fact = self.lookup_index_narrowing(object, key).filter(|n| !coalesced || !self.only_removes_null(n));
        match fact.map(|n| (n.ty.clone(), n.dropped, n.unsure.then(|| n.path.clone()))) {
            Some((narrowed, None, unsure)) => {
                // A recursive record is typed as every other read of its place types it.
                let narrowed = self.unroll_named_record_elem(narrowed);
                let held = match unsure {
                    Some(path) => Some(self.read_without_fact(&path, object, key, span)?),
                    None => None,
                };
                let read = match self.stored_field_read(&typed_obj, object, &typed_key, &narrowed, span) {
                    Some(read) => read,
                    None => TypedExpr::Index {
                        object: Box::new(typed_obj),
                        key: Box::new(typed_key),
                        result_type: narrowed.clone(),
                        span,
                    },
                };
                return Ok(match held {
                    Some(held) => self.checked_read(&held, &narrowed, &crate::checker::expr::written_as(object, key), LATER_OPERAND, read, span),
                    None => read,
                });
            }
            Some((_, Some(cause), _)) => self.dropped_reads.push((span, cause)),
            None => {}
        }
        if let Some(place) = read_path(object, key) {
            if self.tested_places.iter().any(|(tested, slot)| *tested == place && self.root_slot(tested) == Some(*slot)) {
                self.reads_after_test.push(span);
            }
        }
        // A sum-typed identifier narrowed to one variant by an `if` test keeps its whole-sum slot (reads
        // are not re-typed), so a declared field of that variant is read at the variant's field type.
        if let (Expr::Ident(name, _), TypedExpr::StringLit(key_str, _, _), false) = (object, &typed_key, self.plain_sum_field_reads) {
            let hint = self.index_narrowings.iter().rev().find(|n| matches!(&n.path, PlacePath::Root(r) if r == name));
            if let Some(IndexNarrow { ty: variant @ Type::Object { fields, .. }, unsure, .. }) = hint {
                if let Some(field_ty) = fields.get(key_str) {
                    let checked = unsure.then(|| (typed_obj.clone(), variant.clone()));
                    let read = TypedExpr::Index {
                        object: Box::new(typed_obj),
                        key: Box::new(typed_key),
                        result_type: self.unroll_named_nullable_record(field_ty.clone()),
                        span,
                    };
                    return Ok(match checked {
                        Some((held, variant)) => self.checked_read(&held, &variant, name, LATER_OPERAND, read, span),
                        None => read,
                    });
                }
            }
        }
        let obj_ty = typed_obj.ty();
        let obj_ty = crate::compat::declared_object_type(&obj_ty);
        // Indexing an Array or FixedArray with a possibly-null index would silently produce a
        // null-pointer dereference in codegen (lin_unbox_int64 on a null TaggedVal). Reject it
        // now so the user is forced to narrow the index first, e.g. `arr[i ?? 0]`.
        if matches!(obj_ty, Type::Array(_) | Type::FixedArray(_)) && type_mentions_null(&typed_key.ty()) {
            return Err(Diagnostic::error(
                span,
                "array index may be `Null`",
            ).with_help(
                "an array index must be a non-null integer — narrow it first, e.g. `arr[i ?? 0]` or guard with `if i != null then arr[i] …`",
            ));
        }
        if matches!(obj_ty, Type::Array(_) | Type::FixedArray(_)) {
            self.check_array_index_key(&typed_key.ty(), key.span())?;
        }
        let result_type = match &obj_ty {
            Type::Array(elem) => self.unroll_named_record_elem(*elem.clone()),
            Type::FixedArray(elems) => {
                if let TypedExpr::IntLit(idx, _, _) = typed_key {
                    elems.get(idx as usize).cloned().unwrap_or(Type::Null)
                } else {
                    unify_types(elems)
                }
            }
            Type::Object { fields, .. } => {
                if fields.is_empty() {
                    // Empty schema (e.g. `var result = {}`): object may be populated dynamically,
                    // so any key access must be a runtime lookup → TypeVar.
                    self.env.fresh_type_var()
                } else if let TypedExpr::IntLit(ref n, _, _) = typed_key {
                    // Integer literal key on a fixed record: look up the string representation.
                    // This handles `obj[0]` / `obj[dow]` where the record was expanded from a
                    // `{ <int-literal-union>: V }` index-signature.
                    let key_str = n.to_string();
                    fields.get(&key_str).cloned().unwrap_or(Type::Null)
                } else if let TypedExpr::StringLit(ref key_str, _, _) = typed_key {
                    if !fields.contains_key(key_str) {
                        // Key not in the known object type — emit a warning with a "did you mean" hint.
                        let suggestion = lin_common::closest_match(
                            key_str,
                            fields.keys().map(|s| s.as_str()),
                            3,
                        );
                        let mut diag = lin_common::Diagnostic::warning(
                            span,
                            format!("field \"{}\" does not exist on this object type", key_str),
                        );
                        if let Some(s) = suggestion {
                            diag = diag.with_help(format!("did you mean \"{}\"?", s));
                        }
                        self.diagnostics.push(diag);
                    }
                    fields.get(key_str).cloned().unwrap_or(Type::Null)
                } else {
                    self.object_index_nonliteral(fields, &typed_key.ty())
                }
            }
            // Typed index-signature map `{ K: V }` (ADR-026 + numeric-key extension): a key access
            // yields `V | Null` (the missing-key → Null safe-bracket rule, §6.1). No per-key field
            // tracking — the key set is dynamic by construction. The key type must be compatible with
            // the map's declared key type.
            Type::Map { key: map_key_ty, value: val_ty, .. } => {
                let key_ty = typed_key.ty();
                let key_ok = if map_key_ty.is_integer() {
                    key_ty.is_integer() || matches!(key_ty, Type::TypeVar(_))
                } else {
                    // String-keyed map
                    key_ty.is_string_ish() || matches!(key_ty, Type::TypeVar(_))
                };
                if !key_ok {
                    return Err(Diagnostic::error(
                        span,
                        format!("a `{}` is keyed by `{}`, but the key is `{}`", obj_ty, map_key_ty, key_ty),
                    ));
                }
                Type::flatten_union(vec![(**val_ty).clone(), Type::Null])
            }
            Type::Null => Type::Null,
            // Indexing an `AnyVal` reads an `AnyVal` (ADR-009): a fresh inference variable here was
            // later unified with whatever the read was used as (`unwrapOr(5)` bound it to `Int32`),
            // so a dynamic value was statically typed as a concrete one with nothing checking it.
            // The trusted stdlib keeps the inference variable: its wrappers rebuild typed records
            // and maps from the runtime's `AnyVal` results (`"headers": r["headers"]`), which the
            // record-field and `AnyVal -> { K: V }` rules would otherwise reject.
            Type::TypeVar(n) if *n == u32::MAX && !self.lenient_json => Type::TypeVar(u32::MAX),
            // A read of a `T` is dynamic, as on `AnyVal` (spec §5.6): the body can say nothing
            // of what it yields.
            Type::TypeVar(n) if crate::compat::is_rigid_type_param(*n) => Type::TypeVar(u32::MAX),
            Type::TypeVar(_) => self.env.fresh_type_var(),
            Type::Union(variants) => {
                // Peel Null out, compute result type for the non-null variants, then add Null back.
                let non_null: Vec<Type> = variants.iter().filter(|t| **t != Type::Null).cloned().collect();
                if non_null.is_empty() {
                    Type::Null
                } else {
                    // Set when the key is a string literal declared by EVERY variant of a union with
                    // no `Null` member: the read can never miss, so no `| Null` is added (#248).
                    let mut key_in_every_variant = false;
                    let inner = if non_null.len() == 1 {
                        match &non_null[0] {
                            Type::Object { fields, .. } => {
                                if let TypedExpr::StringLit(ref key_str, _, _) = typed_key {
                                    fields.get(key_str).cloned().unwrap_or(Type::Null)
                                } else {
                                    Type::Union(fields.values().cloned().collect())
                                }
                            }
                            Type::Array(elem) => {
                                self.check_array_index_key(&typed_key.ty(), key.span())?;
                                *elem.clone()
                            }
                            Type::FixedArray(elems) => {
                                self.check_array_index_key(&typed_key.ty(), key.span())?;
                                if let TypedExpr::IntLit(idx, _, _) = typed_key {
                                    elems.get(idx as usize).cloned().unwrap_or(Type::Null)
                                } else {
                                    unify_types(elems)
                                }
                            }
                            // Single-variant nullable MAP (`{ K: V } | Null`). This is the result of
                            // indexing a NESTED map — `idx[a]` over `{ String: { K: V } }` yields
                            // `{ K: V } | Null`, and chaining a second index `idx[a][b]` lands here.
                            // Extract the map's value type `V` so the chained read resolves to
                            // `V | Null` (the `Null` is re-added by the wrap below), IDENTICAL to
                            // binding the intermediate (`val inner = idx[a] ?? {}; inner[b]`). Without
                            // this arm the chained form fell through to a fresh TypeVar, leaving the
                            // result `?T | Null` and defeating downstream `is`/narrowing.
                            Type::Map { key: map_key_ty, value: val_ty, .. } => {
                                // The key must fit the map's key type here too, as for a non-nullable map: a
                                // `Float64` key on `{ Int32: V } | Null` silently read `Null` (#580).
                                let key_ty = typed_key.ty();
                                let key_ok = if map_key_ty.is_integer() {
                                    key_ty.is_integer() || matches!(key_ty, Type::TypeVar(_))
                                } else {
                                    key_ty.is_string_ish() || matches!(key_ty, Type::TypeVar(_))
                                };
                                if !key_ok {
                                    return Err(Diagnostic::error(
                                        span,
                                        format!("a `{}` is keyed by `{}`, but the key is `{}`", obj_ty, map_key_ty, key_ty),
                                    ));
                                }
                                (**val_ty).clone()
                            }
                            _ => self.env.fresh_type_var(),
                        }
                    } else if let TypedExpr::StringLit(ref key_str, _, _) = typed_key {
                        // Multi-variant union indexed by a STRING-LITERAL key. When the key is
                        // statically present in at least one record variant (e.g. `value` of
                        // `{type:"success", value:U} | {type:"failure", error:E}`, a discriminated
                        // `Result`), collect the field's type from EVERY variant that declares it
                        // (and `Null` for variants that lack it — the §6.1 safe-bracket rule) and
                        // union them. This makes a generic result like `mapOk(...): Result<U,E>`
                        // index PRECISELY (to `U | Null` once `U` is pinned), so the inferred type
                        // names the RESOLVED field type instead of an opaque fresh inference var.
                        //
                        // When NO variant declares the key, fall back to a fresh TypeVar so codegen
                        // keeps a DYNAMIC lookup: union members are open objects that may carry
                        // runtime fields beyond their static shape (the decode-`Error` value's
                        // `"path"`, a width-subtyping extra) — narrowing such an access to a static
                        // `Null` would wrongly suppress the runtime lookup.
                        let mut found: Vec<Type> = Vec::new();
                        let mut any_present = false;
                        for v in &non_null {
                            if let Type::Object { fields, .. } = v {
                                if let Some(t) = fields.get(key_str) {
                                    found.push(t.clone());
                                    any_present = true;
                                }
                            }
                        }
                        if any_present {
                            key_in_every_variant = non_null.len() == variants.len()
                                && found.len() == non_null.len();
                            Type::flatten_union(found)
                        } else {
                            self.env.fresh_type_var()
                        }
                    } else {
                        // Non-literal key into a multi-variant union: keep a fresh TypeVar so codegen
                        // performs a DYNAMIC field lookup (see the string-literal note above).
                        self.env.fresh_type_var()
                    };
                    if key_in_every_variant {
                        inner
                    } else {
                        Type::flatten_union(vec![inner, Type::Null])
                    }
                }
            }
            // A value whose static type is a `Type::Named("X")` (e.g. the result of a
            // mutually-recursive call whose return type survived forward-declaration as a Named
            // alias, or an annotated named record). Resolve the alias to its concrete body and
            // index into THAT. `resolve_named_body` peels Named aliases (with a cycle guard so a
            // self-recursive `type T = … T …` does not loop) down to the first non-Named body; if
            // that body is an indexable shape (`Object`/`Map`/`Array`/…) we re-run `infer_index`
            // logic by recursing on the resolved type. If it bottoms out at a still-`Named` (true
            // cycle with no indexable layer) or a non-indexable type, fall through to the existing
            // "Cannot index" error — i.e. fail conservatively, never invent a result type.
            Type::Named(name) => {
                // `name` is the declaration id (`Node@<tag>`); the user-facing name and the raw
                // declaration table (keyed by source name) use the display form.
                let display = Type::decl_display_name(name);
                if let Some(resolved) = self.resolve_named_body(&obj_ty) {
                    // A record held by its alias is read by a runtime key as an `AnyVal` is.
                    let typed_obj = if matches!(resolved, Type::Object { .. }) && !matches!(typed_key, TypedExpr::StringLit(..)) {
                        TypedExpr::Coerce { span: typed_obj.span(), expr: Box::new(typed_obj), from: obj_ty.clone(), to: Type::TypeVar(u32::MAX) }
                    } else {
                        typed_obj
                    };
                    return self.infer_index_into(typed_obj, typed_key, &resolved, span);
                }
                // resolve_named_body returned None: either the decl has generic params (can't
                // be instantiated without type args) or it is a forward-declaration placeholder
                // (the body is `Named(name)` — set by forward_declare_types before check_stmt
                // fills in the real body). Either way we cannot statically index into this type.
                let key_ty = typed_key.ty();
                // Try to surface the expanded body. Prefer the already-resolved env entry;
                // fall back to the raw AST body recorded during forward_declare_types so
                // we can show the source-level shape even for types declared after this usage.
                let expanded: Option<String> = self.env.lookup_type(name).and_then(|decl| {
                    if matches!(&decl.body, Type::Named(n) if n == name) {
                        // Forward-declaration self-cycle — env body not yet resolved.
                        // Use the raw AST body instead.
                        self.raw_type_decls.get(display)
                            .map(|raw| lin_parse::fmt_type(raw))
                    } else if decl.params.is_empty() {
                        Some(format!("{}", decl.body))
                    } else {
                        None // generic — no single expansion
                    }
                });
                let is_generic = self.env.lookup_type(name)
                    .is_some_and(|decl| !decl.params.is_empty());
                let key_is_string_or_unknown =
                    key_ty.is_string_ish() || matches!(key_ty, Type::TypeVar(_));
                // Pick a headline that reflects the actual kind of type.
                let is_fwd_index_sig = self.raw_type_decls.get(display)
                    .is_some_and(|raw| matches!(raw, lin_parse::ast::TypeExpr::IndexSig(..)));
                let headline = if is_fwd_index_sig {
                    format!("`{}` is not yet resolved at this point", display)
                } else {
                    format!("`{}` is a fixed-shape record and cannot be indexed dynamically", display)
                };
                let mut diag = Diagnostic::error(span, headline);
                if is_generic {
                    diag = diag.with_help(format!(
                        "`{}` is a generic type — provide type arguments to index into it", display
                    ));
                } else {
                    let raw_is_index_sig = self.raw_type_decls.get(display)
                        .is_some_and(|raw| matches!(raw, lin_parse::ast::TypeExpr::IndexSig(..)));
                    let help = if raw_is_index_sig {
                        // The type IS declared as a map (`{ KeyType: ValueType }`) but the
                        // forward-declaration self-cycle prevented resolution. Tell the user
                        // the type and that moving it earlier will fix the error.
                        match &expanded {
                            Some(body) => format!(
                                "`{}` = {} — move this type declaration above its first use",
                                display, body
                            ),
                            None => format!(
                                "`{}` is declared as a map but not yet resolved — move the type declaration above its first use",
                                display
                            ),
                        }
                    } else {
                        // The type is a fixed-shape record. If key is string-like, suggest
                        // switching to a map declaration.
                        match (&expanded, key_is_string_or_unknown) {
                            (Some(body), true) => format!(
                                "`{}` = {} — to index dynamically, change to a map: `{{ String: <ValueType> }}`",
                                display, body
                            ),
                            (Some(body), false) => format!("`{}` = {}", display, body),
                            (None, true) => "to index dynamically, change the type to a map: `{ String: <ValueType> }`".to_string(),
                            (None, false) => String::new(),
                        }
                    };
                    if !help.is_empty() {
                        diag = diag.with_help(help);
                    }
                }
                return Err(diag);
            }
            _ => {
                let key_ty = typed_key.ty();
                let key_label = if matches!(key_ty, Type::TypeVar(_)) {
                    "a dynamically-typed key".to_string()
                } else {
                    format!("a key of type `{}`", key_ty)
                };
                return Err(Diagnostic::error(
                    span,
                    format!("cannot index into `{}` with {}", obj_ty, key_label),
                ));
            }
        };
        let result_type = self.unroll_named_nullable_record(result_type);
        Ok(TypedExpr::Index { object: Box::new(typed_obj), key: Box::new(typed_key), result_type, span })
    }

    /// The type a destructured field `key` of a nullable record (`R | Null`) binds at: `r["key"]`'s
    /// type, the field widened with `Null` (§7.1-7.2: a read through `Null` is `Null`), so destructuring
    /// a null source binds every field to null (#573). `None` when `ty` is not `R | Null`.
    pub(crate) fn nullable_record_field_ty(&self, ty: &Type, key: &str) -> Option<Type> {
        let inner = ty.without_null()?;
        let body = match &inner {
            Type::Named(n) => self.expand_alias_record(n)?,
            other => other.clone(),
        };
        let Type::Object { fields, .. } = body else { return None };
        let field = fields.get(key).cloned().unwrap_or(Type::Null);
        Some(Type::flatten_union(vec![field, Type::Null]))
    }

    /// Resolve a `Type::Named` to its underlying non-`Named` body via the type environment,
    /// peeling chained aliases (`type A = B; type B = { … }`). Cycle-guarded: a self-referential
    /// alias that never reaches a concrete body (`type T = T`, or a recursive union with no
    /// indexable layer at the top) returns `None` rather than looping forever. Generic named types
    /// (params non-empty) and unknown names also return `None`. Returns the resolved body for any
    /// other (non-Named) starting type unchanged.
    /// The fully-expanded record type behind a (possibly self-recursive) type alias `n`, e.g.
    /// `Tree` -> `Object { v, l: Named("Tree") | Null, sealed, name: "Tree" }`. A recursive alias's
    /// stored declaration body can be the opaque `Named(n)` cycle sentinel, so this re-runs the
    /// resolver's cycle-safe expansion instead of reading `decl.body`. `None` for generics / unknowns.
    pub(crate) fn expand_alias_record(&self, n: &str) -> Option<Type> {
        let decl = self.env.lookup_type(n)?;
        if !decl.params.is_empty() {
            return None;
        }
        let mut visiting = std::collections::HashSet::new();
        crate::resolve::expand_declaration(&Type::Named(n.to_string()), &self.env, &mut visiting).ok()
    }

    /// A recursive union's reference to itself in a list, tuple or map, spelled out: left as an alias,
    /// an element is taken for a value already in the slot's form. The union's own references stay
    /// `Named`, so this is finite.
    fn unroll_sum_child(&self, ty: Type) -> Type {
        match ty {
            Type::Named(ref n) => match self.expand_alias_record(n) {
                Some(body) if matches!(body, Type::Union(_)) => body,
                _ => ty,
            },
            Type::Array(e) => Type::Array(Box::new(self.unroll_sum_child(*e))),
            Type::FixedArray(es) => Type::FixedArray(es.into_iter().map(|e| self.unroll_sum_child(e)).collect()),
            Type::Map { key, value, name } => Type::Map { key, value: Box::new(self.unroll_sum_child(*value)), name },
            // A list, tuple or map member of a union (`E[] | Null`). A `Named` member itself is left
            // to the caller, which decides how `Named | Null` is held.
            Type::Union(ms) => Type::Union(
                ms.into_iter().map(|m| if matches!(m, Type::Named(_)) { m } else { self.unroll_sum_child(m) }).collect(),
            ),
            other => other,
        }
    }

    /// PERFORMANCE.md § Nullable records: a recursive record's self-reference field (`type Tree = { "l": Tree | Null }`)
    /// is stored as the cycle-breaking `Union([Named("Tree"), Null])`. Reading it out gives a
    /// value whose static type hides the record's fields, so every downstream gate that dispatches
    /// on the fields (`nullable_sealed_record`, the NullableRecord field-read fast path, repr
    /// seeding, equality/boxing) treated it differently from the non-recursive `Trip | Null`.
    /// Unroll ONE level at the read: `Named("Tree") | Null` becomes `Union([<Tree body>, Null])`
    /// (the body's own recursive field stays `Named`, so the unrolling is finite and happens
    /// again at the next read).
    ///
    /// A reference to a recursive sum is spelled out wherever a read yields it, alone or as the element
    /// of a list, tuple or map (`unroll_sum_child`).
    pub(crate) fn unroll_named_nullable_record(&self, ty: Type) -> Type {
        let ty = self.unroll_sum_child(ty);
        let Type::Union(members) = &ty else { return ty };
        if members.len() != 2 || !members.iter().any(|m| matches!(m, Type::Null)) {
            return ty;
        }
        let Some(Type::Named(n)) = members.iter().find(|m| !matches!(m, Type::Null)) else { return ty };
        // Fully expand the alias (cycle-safe: the body's own self-references stay `Named`).
        let Some(body) = self.expand_alias_record(n) else { return ty };
        if matches!(body, Type::Object { sealed: true, .. }) && Type::sealed_fields(&body).is_some() {
            return Type::Union(
                members.iter().map(|m| if matches!(m, Type::Null) { Type::Null } else { body.clone() }).collect(),
            );
        }
        // The alias is a UNION (a boxed sum / discriminated union, e.g. `type E = A | B` read as
        // `E | Null`): spell it out as a plain boxed union so no consumer mistakes the
        // `Named | Null` shape for a raw nullable sealed pointer (PERFORMANCE.md § Nullable records).
        if let Type::Union(vs) = &body {
            let mut out: Vec<Type> = vs.clone();
            out.push(Type::Null);
            return Type::flatten_union(out);
        }
        // Any other concrete, non-record body (a recursive MAP alias `type Tree = { String: Tree }`,
        // an array alias, ...): spell it out too. Left as `Named | Null`, `is_named_nullable_union`
        // misclassifies it as a raw nullable sealed pointer and the read is boxed as a record.
        // A record body that is NOT sealable (a second non-sealable field such as `Int32 | Null`,
        // #208): the value is a boxed TaggedVal, not a raw nullable sealed pointer, so spell the
        // body out too instead of leaving `Named | Null` for `is_named_nullable_union` to misread.
        let unsealable_record = matches!(body, Type::Object { .. }) && Type::sealed_fields(&body).is_none();
        if unsealable_record || !matches!(body, Type::Named(_) | Type::Object { .. }) {
            return Type::Union(
                members.iter().map(|m| if matches!(m, Type::Null) { Type::Null } else { body.clone() }).collect(),
            );
        }
        ty
    }

    /// PERFORMANCE.md § Nullable records for an array element: a recursive record's array field (`type Tree = { "kids": Tree[] }`)
    /// keeps the cycle-breaking `Array(Named("Tree"))`, so `xs[i]` read a bare `Named("Tree")` whose
    /// static type hides the record. Flowing into a `Tree`-typed slot (a `: Tree` return, #569) it was
    /// carried as the array's `TaggedVal*` box but read as a sealed struct. Unroll the element ONE
    /// level to the sealed record body at the read, so the read projects the boxed element into a
    /// fresh struct. The array's own type stays `Named`, so its (boxed) representation is unchanged.
    pub(crate) fn unroll_named_record_elem(&self, ty: Type) -> Type {
        let Type::Named(n) = &ty else { return ty };
        match self.expand_alias_record(n) {
            Some(body) if matches!(body, Type::Object { sealed: true, .. }) && Type::sealed_fields(&body).is_some() => body,
            _ => ty,
        }
    }

    /// An alias for a record, map or list written out one level (its own references stay `Named`),
    /// also through `| Null`. A recursive type's value can be typed by its name alone, so a rule that
    /// matches on the shape of a type reads it through this.
    pub(crate) fn written_out(&self, ty: Type) -> Type {
        match ty {
            Type::Named(ref n) => match self.expand_alias_record(n) {
                Some(body @ (Type::Object { .. } | Type::Map { .. } | Type::Array(_) | Type::FixedArray(_))) => body,
                _ => ty,
            },
            Type::Union(members) if members.len() == 2 && members.contains(&Type::Null) => {
                Type::Union(members.into_iter().map(|m| self.written_out(m)).collect())
            }
            other => other,
        }
    }

    fn spread_source_ty(&self, t: &TypedExpr) -> Type {
        self.written_out(spread_source_bound(t))
    }

    /// Whether a value of `ty` has a record field of a literal type, at any depth up to 4.
    pub(crate) fn holds_literal_field(&self, ty: &Type, depth: u32) -> bool {
        depth < 4
            && self.flat_union_members(ty).iter().any(|member| match self.resolve_named_body(member) {
                Some(Type::Object { fields, .. }) => fields.values().any(|field| {
                    self.flat_union_members(field).iter().any(|m| matches!(m, Type::StrLit(_) | Type::IntLit(_)))
                        || self.holds_literal_field(field, depth + 1)
                }),
                Some(Type::Array(element)) => self.holds_literal_field(&element, depth + 1),
                _ => false,
            })
    }

    pub(crate) fn resolve_named_body(&self, ty: &Type) -> Option<Type> {
        let mut current = ty.clone();
        let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
        loop {
            match &current {
                Type::Named(n) => {
                    if !visited.insert(n.clone()) {
                        // Cycle with no concrete body in between → give up (conservative).
                        return None;
                    }
                    let decl = self.env.lookup_type(n)?;
                    if !decl.params.is_empty() {
                        return None;
                    }
                    current = decl.body.clone();
                }
                _ => return Some(current),
            }
        }
    }

    /// If `ty` denotes a CLOSED set of string-literal keys — a single `StrLit` or a union whose
    /// every member is a `StrLit` (after peeling `Named` aliases) — return that set of literal
    /// strings. Otherwise return `None`.
    ///
    /// Used by the index-result computation: when an object is indexed by a non-literal key whose
    /// TYPE is such a closed literal set AND every literal is a declared field, the access is
    /// provably total, so the safe-bracket `Null` (§6.1, missing-key fallback) must NOT be added.
    /// A `dow: DayOfWeek` (= `"Monday" | … | "Sunday"`) indexing a `ServiceDays` record whose keys
    /// are exactly those seven literals reads precisely `Boolean`, never `Boolean | Null`.
    pub(crate) fn closed_string_literal_keys(&self, ty: &Type) -> Option<Vec<String>> {
        let resolved = self.resolve_named_body(ty)?;
        match resolved {
            Type::StrLit(s) => Some(vec![s]),
            Type::Union(variants) => {
                let mut keys = Vec::with_capacity(variants.len());
                for v in &variants {
                    match self.resolve_named_body(v)? {
                        Type::StrLit(s) => keys.push(s),
                        _ => return None,
                    }
                }
                Some(keys)
            }
            _ => None,
        }
    }

    /// If `ty` denotes a CLOSED set of integer-literal values — a single `IntLit` or a union whose
    /// every member is an `IntLit` (after peeling `Named` aliases) — return those values.
    /// Otherwise return `None`. Mirrors `closed_string_literal_keys` for the integer domain.
    pub(crate) fn closed_int_literal_keys(&self, ty: &Type) -> Option<Vec<i64>> {
        let resolved = self.resolve_named_body(ty)?;
        match resolved {
            Type::IntLit(n) => Some(vec![n]),
            Type::Union(variants) => {
                let mut keys = Vec::with_capacity(variants.len());
                for v in &variants {
                    match self.resolve_named_body(v)? {
                        Type::IntLit(n) => keys.push(n),
                        _ => return None,
                    }
                }
                Some(keys)
            }
            _ => None,
        }
    }

    /// Compute the result type of indexing an `Object`'s `fields` with a non-literal key of type
    /// `key_ty`. Returns the precise union of just the addressed fields' types (NO safe-bracket
    /// `Null`) when `key_ty` is a closed set of string literals all present in `fields`; otherwise
    /// the conservative `<all field types> | Null`. Shared by both `infer_index` and
    /// `infer_index_into` so the precise-totality rule applies through `Named`-alias objects too.
    fn object_index_nonliteral(&self, fields: &IndexMap<String, Type>, key_ty: &Type) -> Type {
        if let Some(keys) = self.closed_string_literal_keys(key_ty) {
            if keys.iter().all(|k| fields.contains_key(k)) {
                return Type::flatten_union(
                    keys.iter().map(|k| fields[k].clone()).collect(),
                );
            }
        }
        // Closed integer-literal union key (e.g. `DayOfWeek = 0|1|…|6`) on a record expanded from
        // `{ DayOfWeek: V }`: all keys are known to be present, so access is total (no `| Null`).
        if let Some(int_keys) = self.closed_int_literal_keys(key_ty) {
            let str_keys: Vec<String> = int_keys.iter().map(|n| n.to_string()).collect();
            if str_keys.iter().all(|k| fields.contains_key(k)) {
                return Type::flatten_union(
                    str_keys.iter().map(|k| fields[k].clone()).collect(),
                );
            }
        }
        // Conservative fallback: any field value, plus the safe-bracket `Null` (§6.1). Routed
        // through `flatten_union` so duplicate value types collapse (`Boolean | Boolean | Null`
        // → `Boolean | Null`) — duplicates were what surfaced the un-collapsed `Boolean × 7`.
        let mut members: Vec<Type> = fields.values().cloned().collect();
        members.push(Type::Null);
        Type::flatten_union(members)
    }

    /// The body of `infer_index`'s result-type computation, factored out so the `Type::Named` arm
    /// can recurse after resolving the alias. Re-runs `infer_index` on an already-typed object and
    /// key against an explicitly-provided object type (`obj_ty`). This is only entered from the
    /// `Named` arm with a freshly-resolved concrete body, so a `Named` arriving here again is a
    /// genuine cycle and yields the "cannot index into" error.
    fn infer_index_into(
        &mut self,
        typed_obj: TypedExpr,
        typed_key: TypedExpr,
        obj_ty: &Type,
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        // Mirror the guard in `infer_index`: a Named alias that resolves to Array/FixedArray must
        // also reject a nullable index. The caller already typed the key, so inspect it here.
        if matches!(obj_ty, Type::Array(_) | Type::FixedArray(_)) && type_mentions_null(&typed_key.ty()) {
            return Err(Diagnostic::error(
                span,
                "array index may be `Null`",
            ).with_help(
                "an array index must be a non-null integer — narrow it first, e.g. `arr[i ?? 0]` or guard with `if i != null then arr[i] …`",
            ));
        }
        let result_type = match obj_ty {
            Type::Array(elem) => self.unroll_named_record_elem(*elem.clone()),
            Type::FixedArray(elems) => {
                if let TypedExpr::IntLit(idx, _, _) = typed_key {
                    elems.get(idx as usize).cloned().unwrap_or(Type::Null)
                } else {
                    unify_types(elems)
                }
            }
            Type::Object { fields, .. } => {
                if fields.is_empty() {
                    self.env.fresh_type_var()
                } else if let TypedExpr::StringLit(ref key_str, _, _) = typed_key {
                    if !fields.contains_key(key_str) {
                        let suggestion = lin_common::closest_match(
                            key_str,
                            fields.keys().map(|s| s.as_str()),
                            3,
                        );
                        let mut diag = lin_common::Diagnostic::warning(
                            span,
                            format!("field \"{}\" does not exist on this object type", key_str),
                        );
                        if let Some(s) = suggestion {
                            diag = diag.with_help(format!("did you mean \"{}\"?", s));
                        }
                        self.diagnostics.push(diag);
                    }
                    fields.get(key_str).cloned().unwrap_or(Type::Null)
                } else {
                    self.object_index_nonliteral(fields, &typed_key.ty())
                }
            }
            Type::Map { key: map_key_ty, value: val_ty, .. } => {
                // Map key must match the map's key type (mirrors `infer_index` / the index-assign guard).
                let key_ty = typed_key.ty();
                let key_ok = if map_key_ty.is_integer() {
                    key_ty.is_integer() || matches!(key_ty, Type::TypeVar(_))
                } else {
                    key_ty.is_string_ish() || matches!(key_ty, Type::TypeVar(_))
                };
                if !key_ok {
                    return Err(Diagnostic::error(
                        span,
                        format!("a `{}` is keyed by `{}`, but the key is `{}`", obj_ty, map_key_ty, key_ty),
                    ));
                }
                Type::flatten_union(vec![(**val_ty).clone(), Type::Null])
            }
            Type::Null => Type::Null,
            // Indexing an `AnyVal` reads an `AnyVal` (ADR-009): a fresh inference variable here was
            // later unified with whatever the read was used as (`unwrapOr(5)` bound it to `Int32`),
            // so a dynamic value was statically typed as a concrete one with nothing checking it.
            // The trusted stdlib keeps the inference variable: its wrappers rebuild typed records
            // and maps from the runtime's `AnyVal` results (`"headers": r["headers"]`), which the
            // record-field and `AnyVal -> { K: V }` rules would otherwise reject.
            Type::TypeVar(n) if *n == u32::MAX && !self.lenient_json => Type::TypeVar(u32::MAX),
            // A read of a `T` is dynamic, as on `AnyVal` (spec §5.6): the body can say nothing
            // of what it yields.
            Type::TypeVar(n) if crate::compat::is_rigid_type_param(*n) => Type::TypeVar(u32::MAX),
            Type::TypeVar(_) => self.env.fresh_type_var(),
            Type::Union(variants) => {
                // A Named alias resolving to a union (e.g. `type Ast = Num | BinOp`). Mirror the
                // inline multi-variant `Union` arm in `infer_index`: a single record variant is
                // indexed precisely; a multi-variant union indexed by a string-literal key collects
                // the field's type from every variant that declares it (precise per-variant lookup),
                // falling back to a fresh TypeVar only when NO variant declares the key (a dynamic
                // open-object lookup). The safe-bracket `Null` is re-added either way.
                let non_null: Vec<Type> =
                    variants.iter().filter(|t| **t != Type::Null).cloned().collect();
                let inner = if non_null.len() == 1 {
                    let body = self.resolve_named_body(&non_null[0]).unwrap_or_else(|| non_null[0].clone());
                    match &body {
                        Type::Object { fields, .. } => {
                            if let TypedExpr::StringLit(ref key_str, _, _) = typed_key {
                                fields.get(key_str).cloned().unwrap_or(Type::Null)
                            } else {
                                Type::Union(fields.values().cloned().collect())
                            }
                        }
                        Type::Array(elem) => *elem.clone(),
                        _ => self.env.fresh_type_var(),
                    }
                } else if non_null.is_empty() {
                    return Ok(TypedExpr::Index {
                        object: Box::new(typed_obj),
                        key: Box::new(typed_key),
                        result_type: Type::Null,
                        span,
                    });
                } else if let TypedExpr::StringLit(ref key_str, _, _) = typed_key {
                    let mut found: Vec<Type> = Vec::new();
                    let mut any_present = false;
                    for v in &non_null {
                        let body = self.resolve_named_body(v).unwrap_or_else(|| v.clone());
                        if let Type::Object { fields, .. } = &body {
                            if let Some(t) = fields.get(key_str) {
                                found.push(t.clone());
                                any_present = true;
                            }
                        }
                    }
                    if any_present {
                        Type::flatten_union(found)
                    } else {
                        self.env.fresh_type_var()
                    }
                } else {
                    self.env.fresh_type_var()
                };
                Type::flatten_union(vec![inner, Type::Null])
            }
            other => {
                let key_ty = typed_key.ty();
                let key_label = if matches!(key_ty, Type::TypeVar(_)) {
                    "a dynamically-typed key".to_string()
                } else {
                    format!("a key of type `{}`", key_ty)
                };
                return Err(Diagnostic::error(
                    span,
                    format!("cannot index into `{}` with {}", other, key_label),
                ));
            }
        };
        let result_type = self.unroll_named_nullable_record(result_type);
        Ok(TypedExpr::Index { object: Box::new(typed_obj), key: Box::new(typed_key), result_type, span })
    }

    /// Flow-narrowing for an `if`/`else` condition: when it is a type/null test on a simple
    /// identifier whose static type is a union, narrow that binding in EACH branch where the static
    /// type tightens. Generalizes the old null-only form to any `is X` test (incl. the structural
    /// `Error` member).
    ///
    /// Returns `Some(NarrowTest { name, then_ty, else_ty })`, where each `*_ty` is the binding's
    /// narrowed type in that branch (or `None` if that branch does not tighten the type):
    ///   - `v is X`     → THEN narrows to `X` (the matched member), ELSE to the complement
    ///                    (`union minus X`).
    ///   - `v == null`  → THEN narrows to `Null`, ELSE to the complement.
    ///   - `v != null`  → THEN narrows to the complement, ELSE to `Null`.
    ///
    /// Only fires when the binding's static type is a union that contains the tested type as an
    /// exact member (so the complement is well-defined and non-empty — see `without_variant`). The
    /// matched-member (`then` for `is`) narrowing fires whenever `X` is an exact member, which is
    /// the case the union/complement check already guarantees. Composes with — and does not replace
    /// — the existing `match`/`is` narrowing.
    pub(crate) fn null_test_narrowing(&self, condition: &Expr) -> Option<NarrowTest> {
        // `x == null` / `x != null` against the `null` literal (either operand order).
        // `x["k"] == "v"` over a sum-typed identifier: the variant carrying that discriminant value
        // holds in THEN (in ELSE for `!=`), the remaining variants in the other branch.
        if let Expr::BinaryOp { left, op, right, .. } = condition {
            if matches!(op, lin_parse::ast::BinOp::Eq | lin_parse::ast::BinOp::NotEq) {
                if let (Expr::Index { object, key, .. }, Expr::StringLit(disc_val, _)) = (left.as_ref(), right.as_ref()) {
                    if let (Expr::Ident(name, _), Expr::StringLit(disc_key, _)) = (object.as_ref(), key.as_ref()) {
                        let place_ty = self.narrow_place_type(&NarrowPlace::Ident(name.clone()))?;
                        if let Some((variant, rest)) = self.sum_variant_split(&place_ty, Some(disc_key), disc_val) {
                            let eq = matches!(op, lin_parse::ast::BinOp::Eq);
                            let (then_ty, else_ty) = if eq { (Some(variant), rest) } else { (rest, Some(variant)) };
                            return Some(NarrowTest { place: NarrowPlace::Ident(name.clone()), then_ty, else_ty, same_record: None, proves: Vec::new(), unsure: [false; 2] });
                        }
                    }
                }
            }
        }
        let (place, matched, then_gets_matched) = match condition {
            Expr::BinaryOp { left, op, right, .. }
                if matches!(op, lin_parse::ast::BinOp::Eq | lin_parse::ast::BinOp::NotEq) =>
            {
                let place = match (left.as_ref(), right.as_ref()) {
                    (operand, Expr::NullLit(_)) | (Expr::NullLit(_), operand) => {
                        self.narrow_place_of(operand)
                    }
                    _ => None,
                }?;
                // `== null`: Null (the matched type) holds in THEN. `!= null`: Null holds in ELSE.
                let then_gets_matched = matches!(op, lin_parse::ast::BinOp::Eq);
                (place, Type::Null, then_gets_matched)
            }
            // `x is X`: `X` (the matched type) holds in THEN, the complement in ELSE. `X` may be
            // `Null`, a scalar (`Int32`), a named/structural type, or `Error` (the structural
            // alias). Only simple-identifier subjects are narrowed here, and index places for
            // `is Null`, which is their `== null`.
            Expr::Is { expr, pattern, .. } if matches!(expr.as_ref(), Expr::Index { .. }) => {
                if !is_null_pattern(pattern) {
                    return None;
                }
                (self.narrow_place_of(expr)?, Type::Null, true)
            }
            Expr::Is { expr, pattern, .. } => {
                let ident = match expr.as_ref() {
                    Expr::Ident(n, _) => n,
                    _ => return None,
                };
                let matched = match pattern.as_ref() {
                    // Same resolution as the `match` arm path, so a bare `is Worker` (ADR-040)
                    // takes its arguments from the binding's matching union member.
                    lin_parse::ast::Pattern::TypeName(name, span) => {
                        let place_ty = self.narrow_place_type(&NarrowPlace::Ident(ident.clone()))?;
                        self.resolve_is_type_name(name, *span, &place_ty).ok()?
                    }
                    lin_parse::ast::Pattern::Type(written, _) => resolve_type(written, &self.env).ok()?,
                    lin_parse::ast::Pattern::Literal(e) if matches!(e.as_ref(), Expr::NullLit(_)) => {
                        Type::Null
                    }
                    // `x is "r"` / `x is 3`: the singleton literal type (ADR-010).
                    lin_parse::ast::Pattern::Literal(e) => Self::literal_pattern_type(e)?,
                    _ => return None,
                };
                (NarrowPlace::Ident(ident.clone()), matched, true)
            }
            _ => return None,
        };
        // The place's current static type — for an ident it is the binding's type; for an index
        // place it is the index read's result type (`T | Null` for a `{String:T}` map).
        let place_ty = self.narrow_place_type(&place)?;
        // `is` converts nothing about an `AnyVal`'s static type, but it does store the lists inside the
        // value at the tested type, so the value may then be passed as that type.
        if place_ty.is_any_val() && then_gets_matched && matches!(place, NarrowPlace::Ident(_))
            && self.literal_members(&matched).is_none()
            && !matched.is_any_val()
            && matched != Type::Null
        {
            return Some(NarrowTest { place, then_ty: None, else_ty: None, same_record: None, proves: vec![(matched, true)], unsure: [false; 2] });
        }
        // A literal test (`is "r"`, `is StopId` with `StopId = "r" | "o"`) narrows a `String`-ish
        // place to the matching literals (ADR-010), which `without_variant` (exact members only)
        // cannot express.
        if self.literal_members(&matched).is_some() {
            let (then_ty, else_ty) = self.literal_test_narrowing(&place_ty, &matched)?;
            return Some(NarrowTest { place, then_ty, else_ty, same_record: None, proves: Vec::new(), unsure: [false; 2] });
        }
        // A sum-typed identifier narrows to the variant its discriminant names, even when the written
        // variant type spells a recursive child differently from the union's own member.
        if then_gets_matched {
            if let Some(Type::Object { fields, .. }) = self.resolve_named_body(&matched).or_else(|| Some(matched.clone())).as_ref() {
                if let Some(disc) = Type::sum_type_discriminant(&self.resolve_named_body(&place_ty).unwrap_or_else(|| place_ty.clone())) {
                    if let Some(Type::StrLit(v)) = fields.get(&disc) {
                        if let Some((variant, rest)) = self.sum_variant_split(&place_ty, None, v) {
                            let rest = rest.filter(|_| self.test_takes_its_member(&place_ty, &matched));
                            return Some(NarrowTest { place, then_ty: Some(variant), else_ty: rest, same_record: None, proves: Vec::new(), unsure: [false; 2] });
                        }
                    }
                }
            }
        }
        if let Some((group, rest)) = self.variant_group_split(&place_ty, &matched) {
            let (then_ty, else_ty) = if then_gets_matched { (Some(group), rest) } else { (rest, Some(group)) };
            return Some(NarrowTest { place, then_ty, else_ty, same_record: None, proves: Vec::new(), unsure: [false; 2] });
        }
        let matched = self.member_spelled_otherwise(&place_ty, &matched).unwrap_or(matched);
        // A structural test on a value with one matching record member keeps the value as that record.
        if then_gets_matched {
            if let NarrowPlace::Ident(_) = &place {
                if let Some(plan) = self.same_record_plan(&place_ty, &matched) {
                    return Some(NarrowTest { place, then_ty: Some(plan.member.clone()), else_ty: None, same_record: Some((plan, true)), proves: Vec::new(), unsure: [false; 2] });
                }
            }
        }
        // The complement (union minus the matched member) — also confirms `matched` is an exact
        // member of the union, the precondition for narrowing in either direction.
        let Some(complement) = place_ty.without_variant(&matched) else {
            // The union's `AnyVal` member takes a value of a type the union does not name.
            if !(holds_any_val(&place_ty) && then_gets_matched && matches!(place, NarrowPlace::Ident(_)) && matched != Type::Null) {
                return None;
            }
            // A record may hold more fields than the tested type, which stay readable: the test only
            // proves the type, as it does of a plain `AnyVal`. Anything else is read as tested.
            let record = self.flat_union_members(&matched).iter().any(|m| {
                matches!(self.resolve_named_body(m).as_ref().unwrap_or(m), Type::Object { .. })
            });
            let (then_ty, proves) = if record { (None, vec![(matched, true)]) } else { (Some(matched), Vec::new()) };
            return Some(NarrowTest { place, then_ty, else_ty: None, same_record: None, proves, unsure: [false; 2] });
        };
        // The matched branch narrows the place to the matched member alone; the other branch to
        // the complement.
        let (then_ty, else_ty) = if then_gets_matched {
            (Some(matched), Some(complement))
        } else {
            (Some(complement), Some(matched))
        };
        Some(NarrowTest { place, then_ty, else_ty, same_record: None, proves: Vec::new(), unsure: [false; 2] })
    }

    /// Whether a value of `place` failing `is tested` cannot be the member with the tested tag.
    fn test_takes_its_member(&self, place: &Type, tested: &Type) -> bool {
        let mut named_defs = Vec::new();
        let mut seen = std::collections::HashSet::new();
        crate::checker::call::collect_named_defs(&self.env, place, &mut seen, &mut named_defs);
        crate::checker::call::collect_named_defs(&self.env, tested, &mut seen, &mut named_defs);
        crate::exhaustiveness::member_takes_every_value(place, tested, &named_defs)
    }

    /// Split a sum-typed place type at the variant whose discriminant is `disc_val`: that variant and the
    /// union of the others (`None` when it was the only one). `disc_key` must be the sum's own
    /// discriminant when given. `None` for a place that is not a sum or has no such variant.
    fn sum_variant_split(&self, place_ty: &Type, disc_key: Option<&str>, disc_val: &str) -> Option<(Type, Option<Type>)> {
        let resolved = self.resolve_named_body(place_ty).unwrap_or_else(|| place_ty.clone());
        if !Type::sum_type_eligible(&resolved) {
            return None;
        }
        let disc = Type::sum_type_discriminant(&resolved)?;
        if disc_key.is_some_and(|k| k != disc) {
            return None;
        }
        let Type::Union(members) = &resolved else { return None };
        let is_variant = |m: &Type| matches!(m, Type::Object { fields, .. } if matches!(fields.get(&disc), Some(Type::StrLit(v)) if v == disc_val));
        let variant = members.iter().find(|m| is_variant(m))?.clone();
        let rest: Vec<Type> = members.iter().filter(|m| !is_variant(m)).cloned().collect();
        Some((variant, if rest.is_empty() { None } else { Some(Type::flatten_union(rest)) }))
    }

    /// A test naming several variants of a discriminated union (`is NN` where `NN = A | B`), split into
    /// that group and the other variants.
    fn variant_group_split(&self, place_ty: &Type, tested: &Type) -> Option<(Type, Option<Type>)> {
        let resolved = self.resolve_named_body(place_ty).unwrap_or_else(|| place_ty.clone());
        let Type::Union(members) = &resolved else { return None };
        if !Self::is_discriminated(members) {
            return None;
        }
        let wanted = self.flat_union_members(tested);
        let names = |m: &Type, w: &Type| self.same_spelled_out(m, w);
        if wanted.len() < 2 || !wanted.iter().all(|w| members.iter().any(|m| names(m, w))) {
            return None;
        }
        let (group, rest): (Vec<Type>, Vec<Type>) = members.iter().cloned().partition(|m| wanted.iter().any(|w| names(m, w)));
        Some((Type::flatten_union(group), (!rest.is_empty()).then(|| Type::flatten_union(rest))))
    }

    /// Whether every member is a record and one key holds a different string literal in each.
    fn is_discriminated(members: &[Type]) -> bool {
        let fields = |m: &Type| match m {
            Type::Object { fields, .. } => Some(fields.clone()),
            _ => None,
        };
        let Some(records) = members.iter().map(fields).collect::<Option<Vec<_>>>() else { return false };
        records.first().is_some_and(|first| {
            first.keys().any(|key| {
                let mut seen = std::collections::HashSet::new();
                records.iter().all(|r| matches!(r.get(key), Some(Type::StrLit(v)) if seen.insert(v.clone())))
            })
        })
    }

    /// The singleton literal type of a literal PATTERN expression: `"r"` → `StrLit("r")`,
    /// `3` / `-3` → `IntLit`. `None` for any other pattern expression (null, floats, booleans, …).
    pub(crate) fn literal_pattern_type(e: &Expr) -> Option<Type> {
        match e {
            Expr::StringLit(s, _) => Some(Type::StrLit(s.clone())),
            Expr::IntLit(v, None, _) => Some(Type::IntLit(*v)),
            _ => None,
        }
    }

    /// The members of `ty` after peeling `Named` aliases and flattening nested unions.
    pub(crate) fn flat_union_members(&self, ty: &Type) -> Vec<Type> {
        let resolved = self.resolve_named_body(ty).unwrap_or_else(|| ty.clone());
        match resolved {
            Type::Union(vs) => vs.iter().flat_map(|v| self.flat_union_members(v)).collect(),
            other => vec![other],
        }
    }

    /// If EVERY member of `ty` (after peeling aliases) is a string or integer literal type, return
    /// those members; otherwise `None`.
    pub(crate) fn literal_members(&self, ty: &Type) -> Option<Vec<Type>> {
        let members = self.flat_union_members(ty);
        members
            .iter()
            .all(|m| matches!(m, Type::StrLit(_) | Type::IntLit(_)))
            .then_some(members)
    }

    /// Narrowing for a literal type test `place is L`, where every member of `L` is a literal
    /// (ADR-010). Returns `(then, else)`:
    ///   - THEN: the members of `L` the place can actually hold — a member is kept when the place
    ///     type has it as an exact member, or has its base type (`String` for a string literal, an
    ///     integer type for an integer literal), or is dynamic (`AnyVal`). `L` itself is kept (for
    ///     its alias name) when every member survives. `None` when no member survives.
    ///   - ELSE: the place type with `L`'s exact literal members removed (`"r" | "o" | Null` minus
    ///     `"r"` = `"o" | Null`). `None` when nothing was removed (`String` stays `String`) or the
    ///     remainder would be empty.
    pub(crate) fn literal_test_narrowing(&self, place_ty: &Type, matched: &Type) -> Option<(Option<Type>, Option<Type>)> {
        let lits = self.literal_members(matched)?;
        let place = self.flat_union_members(place_ty);
        // The narrowed binding reuses the original slot, so the literal's representation must be
        // the place's: a string literal is a `String` (and may come out of a boxed `AnyVal`); an
        // integer literal is an `Int32`, so only an `Int32` place narrows to it (an `Int64` or
        // `AnyVal` slot holds a different width / may carry another integer tag).
        let holds = |l: &Type| {
            place.iter().any(|p| {
                p == l
                    || match l {
                        Type::StrLit(_) => matches!(p, Type::Str) || p.is_any_val(),
                        Type::IntLit(_) => matches!(p, Type::Int32),
                        _ => false,
                    }
            })
        };
        let kept: Vec<Type> = lits.iter().filter(|l| holds(l)).cloned().collect();
        let then_ty = if kept.is_empty() {
            None
        } else if kept.len() == lits.len() && !place.iter().any(|p| lits.contains(p)) {
            Some(matched.clone())
        } else {
            Some(Type::flatten_union(kept))
        };
        let rest: Vec<Type> = place.iter().filter(|p| !lits.contains(p)).cloned().collect();
        let else_ty = if rest.len() == place.len() || rest.is_empty() {
            None
        } else {
            Some(Type::flatten_union(rest))
        };
        Some((then_ty, else_ty))
    }

    /// Recursive compound-condition narrowing: given a boolean condition expression, return the
    /// list of `NarrowTest` facts that govern each branch. Each `NarrowTest` carries both the
    /// `then_ty` (type when the overall condition is true) and `else_ty` (when false) for its
    /// place; either field may be `None` when no sound narrowing is derivable for that branch.
    ///
    /// Rules (Boolean algebra of narrowing facts):
    ///   - atomic test (`x != null`, `x is T`, …): delegate to `null_test_narrowing` directly.
    ///   - `A && B`: then_ty = intersect(A.then_ty, B.then_ty); else_ty = None (De Morgan).
    ///   - `A || B`: then_ty = None (De Morgan); else_ty = intersect(A.else_ty, B.else_ty).
    ///   - `!inner`: swap `then_ty` and `else_ty` for every fact from `inner`.
    ///
    /// `apply_narrowings_list(facts, entering_then=true)` applies `then_ty`; `false` applies `else_ty`.
    pub(crate) fn compound_condition_narrowings(&self, condition: &Expr) -> Vec<NarrowTest> {
        match condition {
            // `A && B` — then_ty = intersect; else_ty = union.
            Expr::BinaryOp { left, op: BinOp::And, right, span } => {
                let mut facts_a = self.compound_condition_narrowings(left);
                let facts_b = self.compound_condition_narrowings(right);
                let else_a = facts_a.clone();
                let ruled_out = from_failed_tests(left, Side::Then) || from_failed_tests(right, Side::Then);
                let keep = |place: &NarrowPlace, narrowed: &Type| ruled_out || self.excludes_the_rest(place, narrowed);
                self.forget_lost(&mut facts_a, *span, Side::Then);
                merge_side_into(&mut facts_a, facts_b.clone(), Side::Then, &keep);
                let ruled_out = from_failed_tests(condition, Side::Else);
                let keep = |place: &NarrowPlace, narrowed: &Type| ruled_out || self.excludes_the_rest(place, narrowed);
                // The else side is ¬A ∨ ¬B: a place is known there only when both say what it is.
                for f in &mut facts_a {
                    f.else_ty = either(&f.place, &else_a, &facts_b, Side::Else).filter(|t| keep(&f.place, t));
                    f.proves.retain(|(_, then)| *then);
                    if matches!(f.same_record, Some((_, false))) {
                        f.same_record = None;
                    }
                }
                facts_a
            }
            // `A || B` — else_ty = intersect; then_ty = union.
            Expr::BinaryOp { left, op: BinOp::Or, right, span } => {
                let mut facts_a = self.compound_condition_narrowings(left);
                let facts_b = self.compound_condition_narrowings(right);
                let then_a = facts_a.clone();
                let ruled_out = from_failed_tests(left, Side::Else) || from_failed_tests(right, Side::Else);
                let keep = |place: &NarrowPlace, narrowed: &Type| ruled_out || self.excludes_the_rest(place, narrowed);
                self.forget_lost(&mut facts_a, *span, Side::Else);
                merge_side_into(&mut facts_a, facts_b.clone(), Side::Else, &keep);
                let ruled_out = from_failed_tests(condition, Side::Then);
                let keep = |place: &NarrowPlace, narrowed: &Type| ruled_out || self.excludes_the_rest(place, narrowed);
                for f in &mut facts_a {
                    f.then_ty = either(&f.place, &then_a, &facts_b, Side::Then).filter(|t| keep(&f.place, t));
                    f.proves.retain(|(_, then)| !*then);
                    if matches!(f.same_record, Some((_, true))) {
                        f.same_record = None;
                    }
                }
                facts_a
            }
            // `!inner` — swap then_ty and else_ty for every inner fact.
            Expr::UnaryOp { op: lin_parse::ast::UnaryOp::Not, operand, .. } => {
                let mut facts = self.compound_condition_narrowings(operand);
                for f in &mut facts {
                    std::mem::swap(&mut f.then_ty, &mut f.else_ty);
                    for (_, then) in &mut f.proves {
                        *then = !*then;
                    }
                    if let Some((_, holds_in_then)) = &mut f.same_record {
                        *holds_in_then = !*holds_in_then;
                    }
                }
                facts
            }
            // Atomic: delegate to the existing single-test narrowing.
            other => {
                if let Some(test) = self.null_test_narrowing(other) {
                    vec![test]
                } else {
                    vec![]
                }
            }
        }
    }

    /// Apply a list of flow-narrowings within the CURRENT scope. Called after `push_scope`.
    pub(crate) fn apply_narrowings_list(&mut self, facts: &[NarrowTest], entering_then: bool) {
        for test in facts {
            self.apply_null_narrowing(&Some(test.clone()), entering_then);
        }
    }

    /// Whether `place` is a binding that nothing can reassign.
    pub(crate) fn is_immutable_binding(&mut self, place: &NarrowPlace) -> bool {
        matches!(place, NarrowPlace::Ident(name) if self.env.lookup(name).is_some_and(|info| !info.mutable))
    }

    /// If `expr` is a narrowable place — a simple identifier, or an index read `base[key]…` whose
    /// base canonicalizes to an identifier-rooted `PlacePath` and whose every key is a
    /// string-literal or a simple identifier — return the corresponding `NarrowPlace`. Otherwise
    /// `None` (the expression is not stably re-readable, so narrowing it would be unsound).
    fn narrow_place_of(&self, expr: &Expr) -> Option<NarrowPlace> {
        match place_path_of_expr(expr)? {
            PlacePath::Root(n) => Some(NarrowPlace::Ident(n)),
            path @ PlacePath::Index(..) => Some(NarrowPlace::Index(path)),
        }
    }

    /// Whether no value of a member of `place`'s type outside `narrowed` is also a value of a member of
    /// `narrowed`. Tests are structural, so a value of one record type may pass the test for another;
    /// narrowing away its own type would read it with the wrong layout.
    fn excludes_the_rest(&self, place: &NarrowPlace, narrowed: &Type) -> bool {
        let Some(ty) = self.narrow_place_type(place) else { return false };
        let kept = self.flat_union_members(narrowed);
        self.flat_union_members(&ty)
            .iter()
            .filter(|m| !kept.contains(m))
            .all(|m| kept.iter().all(|k| self.disjoint(m, k, 0)))
    }

    /// Whether no value is both an `a` and a `b`. `false` where that cannot be told.
    fn disjoint(&self, a: &Type, b: &Type, depth: u32) -> bool {
        if depth > 8 {
            return false;
        }
        let (a, b) = (self.flat_union_members(a), self.flat_union_members(b));
        if a.len() > 1 || b.len() > 1 {
            return a.iter().all(|x| b.iter().all(|y| self.disjoint(x, y, depth + 1)));
        }
        let (Some(a), Some(b)) = (a.first(), b.first()) else { return false };
        let kind = |t: &Type| match t {
            Type::Null => Some(0),
            Type::Bool => Some(1),
            Type::Str | Type::StrLit(_) => Some(2),
            Type::IntLit(_) => Some(3),
            t if t.is_numeric() => Some(3),
            Type::Array(_) | Type::FixedArray(_) => Some(4),
            Type::Object { .. } | Type::Map { .. } => Some(5),
            _ => None,
        };
        match (a, b) {
            (Type::StrLit(x), Type::StrLit(y)) => x != y,
            (Type::IntLit(x), Type::IntLit(y)) => x != y,
            (Type::Object { fields: x, .. }, Type::Object { fields: y, .. }) => {
                x.iter().any(|(key, t)| y.get(key).is_some_and(|u| self.disjoint(t, u, depth + 1)))
            }
            _ => matches!((kind(a), kind(b)), (Some(x), Some(y)) if x != y),
        }
    }

    fn root_slot(&self, path: &PlacePath) -> Option<usize> {
        match path {
            PlacePath::Root(name) => self.env.lookup(name).map(|info| info.slot),
            PlacePath::Index(base, _) => self.root_slot(base),
        }
    }

    /// Record that a type test read `expr`, where it is an index place.
    fn note_tested_place(&mut self, expr: &Expr) {
        if let Expr::Index { object, key, .. } = expr {
            let Some(path) = read_path(object, key) else { return };
            if let Some(slot) = self.root_slot(&path) {
                self.tested_places.push((path, slot));
            }
        }
    }

    /// The current static type of a narrowable place. For an identifier this is the binding's
    /// declared/narrowed type, or what earlier tests left of a sum, which the binding's type does
    /// not carry; for an index path it is the type a read of that path would produce.
    fn narrow_place_type(&self, place: &NarrowPlace) -> Option<Type> {
        match place {
            NarrowPlace::Ident(name) => {
                let ty = &self.env.lookup(name)?.ty;
                let hint = self.index_narrowings.iter().rev().find(|n| matches!(&n.path, PlacePath::Root(r) if r == name));
                Some(hint.filter(|n| n.dropped.is_none()).map_or(ty, |n| &n.ty).clone())
            }
            NarrowPlace::Index(path) => self.place_path_type(path),
        }
    }

    /// The static type a READ of `path` would produce, walked from the root. The root is a binding
    /// lookup; each index step models the read type for the base's shape — `Type::Map` (`{String:T}`
    /// → `T | Null`, the safe-bracket rule) and `Type::Array` (`T[]` → element type). A `Named`
    /// alias base is resolved one or more levels first. Any other base shape returns `None`, keeping
    /// the narrowing scoped to the map/array idiom that motivated it (a fixed-record field read does
    /// not produce a `| Null` that a null-test could strip).
    fn place_path_type(&self, path: &PlacePath) -> Option<Type> {
        match path {
            PlacePath::Root(name) => Some(self.env.lookup(name)?.ty.clone()),
            PlacePath::Index(base, key) => {
                let base_ty = self.place_path_type(base)?;
                let base_ty = crate::compat::declared_object_type(&base_ty);
                let base_ty = self.resolve_named_body(&base_ty).unwrap_or(base_ty);
                // A map that is itself a map entry may be read through while absent: a write through it
                // makes it.
                let base_ty = match base_ty.without_null().map(|t| self.resolve_named_body(&t).unwrap_or(t)) {
                    Some(map @ Type::Map { .. }) => map,
                    _ => base_ty,
                };
                match base_ty {
                    Type::Map { value: val_ty, .. } => {
                        Some(Type::flatten_union(vec![(*val_ty).clone(), Type::Null]))
                    }
                    // `T[]` indexed: element type (array reads are not `| Null`, so a null test on
                    // one cannot narrow — `without_variant(Null)` will fail and bail out).
                    Type::Array(elem) => Some((*elem).clone()),
                    // A fixed-record field read on an INTERMEDIATE step of the path (e.g.
                    // `service["dates"]` in `service["dates"][date]`): a string-literal key reads
                    // the declared field type. This is how a compound place reaches the inner
                    // Map/Array that the final step's null-test actually narrows. The field read
                    // itself is total for a known key, so no `| Null` is introduced here.
                    Type::Object { fields, .. } => match key {
                        IndexKey::StrLit(k) => fields.get(k).cloned(),
                        // A non-literal key (a variable or nested place-path) on a fixed record is
                        // not statically a known field, so we cannot reach the inner type.
                        IndexKey::Ident(_) | IndexKey::Path(_) => None,
                    },
                    _ => None,
                }
            }
        }
    }

    /// Record what `test` proves of an `AnyVal` variable in the branch being entered.
    pub(crate) fn apply_proofs(&mut self, test: &NarrowTest, entering_then: bool) {
        let NarrowPlace::Ident(name) = &test.place else { return };
        if test.proves.iter().any(|(_, then)| *then == entering_then) {
            let proven = test.proves.iter().filter(|(_, then)| *then == entering_then).map(|(t, _)| t.clone());
            self.env.define_proven(name, proven);
            if test.unsure[usize::from(entering_then)] {
                self.env.mark_unsure(name);
            }
        }
    }

    /// Apply a flow-narrowing (from `null_test_narrowing`) within the CURRENT scope, using the
    /// narrowed type for the branch being entered (if that branch tightens the type). Reuses the
    /// original slot via `define_narrowed` so `LocalGet` reads the same TaggedVal pointer (the value
    /// is bit-identical — only the static type tightens). Must be called immediately after
    /// `push_scope` for the branch and undone by the matching `pop_scope`.
    pub(crate) fn apply_null_narrowing(&mut self, narrowing: &Option<NarrowTest>, entering_then: bool) {
        if let Some(test) = narrowing {
            self.apply_proofs(test, entering_then);
            if let (NarrowPlace::Ident(name), Some((plan, holds_in_then))) = (&test.place, &test.same_record) {
                if *holds_in_then == entering_then {
                    if let Some(info) = self.env.lookup(name) {
                        let (slot, mutable) = (info.slot, info.mutable);
                        let declared = info.declared_ty.clone().unwrap_or_else(|| info.ty.clone());
                        self.env.define_narrowed(name.clone(), plan.member.clone(), slot, mutable, declared);
                        if test.unsure[usize::from(entering_then)] {
                            self.env.mark_unsure(name);
                        }
                        self.enter_same_record(name, plan);
                    }
                }
                return;
            }
            let narrowed_ty = if entering_then { &test.then_ty } else { &test.else_ty };
            let unsure = test.unsure[usize::from(entering_then)];
            if let Some(narrowed_ty) = narrowed_ty {
                match &test.place {
                    NarrowPlace::Ident(name) => {
                        // A sum-typed identifier is one `*SumNode`: narrowing its static type to a
                        // variant would need a projected copy at every read. Record the variant as a
                        // hint instead: a field write (`infer_index_assign`) and a field read
                        // (`infer_index`) consult it, while the binding itself stays typed as the whole sum.
                        let info_ty = self.env.lookup(name).map(|i| i.declared_ty.clone().unwrap_or_else(|| i.ty.clone()));
                        if let Some(sum_ty) = info_ty.as_ref().and_then(|t| self.resolve_named_body(t).or_else(|| Some(t.clone()))) {
                            if Type::sum_type_eligible(&sum_ty) {
                                if matches!(narrowed_ty, Type::Object { .. } | Type::Union(_)) {
                                    self.index_narrowings.push(IndexNarrow { path: PlacePath::Root(name.clone()), ty: narrowed_ty.clone(), dropped: None, group: None, assigned: false, unsure });
                                }
                                return;
                            }
                        }
                        if let Some(info) = self.env.lookup(name) {
                            let slot = info.slot;
                            let mutable = info.mutable;
                            // For the declared type: if the original binding is itself a
                            // narrowing shadow, keep its declared_ty; otherwise use its ty.
                            let declared = info.declared_ty.clone().unwrap_or_else(|| info.ty.clone());
                            self.env.define_narrowed(name.clone(), narrowed_ty.clone(), slot, mutable, declared);
                            if unsure {
                                self.env.mark_unsure(name);
                            }
                        }
                    }
                    // Index places are narrowed via the `index_narrowings` stack, which
                    // `infer_index` consults. The caller (`infer_if`) records the stack depth
                    // before the branch and truncates back to it afterwards.
                    NarrowPlace::Index(path) => {
                        // A recursive record slot narrowed non-null reads as the record itself, like the unrolled
                        // `Named | Null` read it narrows (`unroll_named_nullable_record`), not the bare alias.
                        self.index_narrowings.push(IndexNarrow {
                            path: path.clone(),
                            ty: self.unroll_named_record_elem(narrowed_ty.clone()),
                            dropped: None,
                            group: None,
                            assigned: false,
                            unsure,
                        });
                    }
                }
            }
        }
    }

    /// `object[key]` as it reads with nothing narrowed about the place itself.
    fn read_without_fact(&mut self, path: &PlacePath, object: &Expr, key: &Expr, span: Span) -> Result<TypedExpr, Diagnostic> {
        let saved = self.index_narrowings.clone();
        self.index_narrowings.retain(|n| n.path != *path);
        let read = self.infer_index(object, key, span);
        self.index_narrowings = saved;
        read
    }

    /// Invalidate any active index-narrowing whose path MENTIONS `name` — as its root object or as
    /// an identifier key (e.g. after an `obj = …` reassignment, or a write to a key variable `k`
    /// used in `m[k]`). The path may now denote a different slot/value, so the tightened type no
    /// longer holds. Conservative by design: clearing too much only loses a narrowing (re-widens to
    /// `T | Null`), never unsoundly keeps a stale one. Called from assignment checking.
    pub(crate) fn clear_index_narrowings_for(&mut self, name: &str) {
        self.index_events.push(Some(name.to_string()));
        self.index_narrowings.retain(|n| !place_path_mentions(&n.path, name));
    }

    /// Invalidate ALL active index-narrowings after a function CALL. A call could mutate the base
    /// map of any recorded narrowing — e.g. delete the key, reassign the slot through a captured
    /// reference, or hand the map to code that re-keys it — so a previously-assigned non-null value
    /// is no longer guaranteed present. Maximally conservative (clears everything regardless of
    /// which map a call might touch); over-clearing only re-widens a read to `V | Null`, never a
    /// type hole. Called AFTER the call's receiver/arguments have been inferred, so any narrowed
    /// read that fed INTO the call (e.g. the `m[k]` receiver of `m[k].push(x)`) already captured
    /// its tightened type — the brief's required ordering for the `addLink` idiom.
    /// Narrowings entering a function body: a sum-variant hint on a mutable binding from outside does not
    /// carry in (the body may run after the binding is reassigned); hints on immutable bindings do. Returns
    /// the outer stack, to be restored when the body has been checked.
    pub(crate) fn enter_function_narrowings(&mut self, span: Span) -> Vec<IndexNarrow> {
        let outer = self.index_narrowings.clone();
        let mut inner = std::mem::take(&mut self.index_narrowings);
        for n in inner.iter_mut() {
            if matches!(n.path, PlacePath::Index(..)) && n.dropped.is_none() {
                n.dropped = Some(DropCause { span, kind: DropKind::FunctionBody });
            }
        }
        inner.retain(|n| match &n.path {
            PlacePath::Root(name) => self.env.lookup(name).is_some_and(|i| !i.mutable),
            _ => true,
        });
        self.index_narrowings = inner;
        outer
    }

    /// With `keep_tests`, the facts a test recorded survive (the call only reads its arguments);
    /// a fact from an assignment still ends at any call.
    pub(crate) fn clear_index_narrowings_after_call(&mut self, span: Span, keep_tests: bool) {
        self.index_events.push(None);
        // A sum-variant hint on an immutable binding survives a call: the binding cannot be reassigned
        // and a field write never changes the variant.
        let mut kept = Vec::new();
        for mut n in std::mem::take(&mut self.index_narrowings) {
            match &n.path {
                PlacePath::Root(name) => {
                    if self.env.lookup(name).is_some_and(|i| !i.mutable) {
                        kept.push(n);
                    }
                }
                PlacePath::Index(..) => {
                    if n.dropped.is_none() && !(keep_tests && !n.assigned) {
                        n.dropped = Some(DropCause { span, kind: DropKind::Call });
                    }
                    kept.push(n);
                }
            }
        }
        self.index_narrowings = kept;
    }

    /// Look up an active index-narrowing for an index read. `infer_index` calls this with the
    /// syntactic object/key; the read is canonicalized to a `PlacePath` and a hit returns the
    /// tightened (`Null`-stripped) read type.
    pub(crate) fn lookup_index_narrowing(&self, object: &Expr, key: &Expr) -> Option<&IndexNarrow> {
        if self.index_narrowings.is_empty() {
            return None;
        }
        // Reconstruct the full read path `object[key]` and canonicalize it.
        let base = place_path_of_expr(object)?;
        let k = index_key_of_expr(key)?;
        let path = PlacePath::Index(Box::new(base), k);
        // Last match wins (innermost/most-recent narrowing).
        self.index_narrowings.iter().rev().find(|n| n.path == path)
    }

    pub(crate) fn drop_resolved(&self, ty: &Type) -> Type {
        let t = self.resolve_named_body(ty).unwrap_or_else(|| ty.clone());
        match t.without_null() {
            Some(n) if type_mentions_null(&t) => self.resolve_named_body(&n).unwrap_or(n),
            _ => t,
        }
    }

    /// Can two containers be the same runtime value? Decided by type shape, not equality: inline
    /// record parameters share records across different types.
    fn containers_may_alias(&self, a: &Type, b: &Type) -> bool {
        let (a, b) = (self.drop_resolved(a), self.drop_resolved(b));
        let dynamic = |t: &Type| t.is_any_val() || matches!(t, Type::TypeVar(_) | Type::Union(_) | Type::Named(_));
        if dynamic(&a) || dynamic(&b) {
            return true;
        }
        match (&a, &b) {
            (Type::Object { .. } | Type::Map { .. }, Type::Object { .. } | Type::Map { .. }) => true,
            (Type::Array(_) | Type::FixedArray(_), Type::Array(_) | Type::FixedArray(_)) => true,
            _ => false,
        }
    }

    /// Can the write `w[w_key] = v` change what the place `path` reads? The final step is hit when
    /// the containers may be the same, the keys may be equal and the written value may be null; an
    /// intermediate step (or a step inside a nested key path) is hit on container and key alone.
    fn write_may_hit(&self, path: &PlacePath, w_ty: &Type, w_key: Option<&str>, v_may_null: bool, last: bool) -> bool {
        let PlacePath::Index(base, key) = path else { return false };
        let key_may_eq = match (key, w_key) {
            (IndexKey::StrLit(a), Some(b)) => a == b,
            _ => true,
        };
        let hit_here = key_may_eq
            && (!last || v_may_null)
            && self.place_path_type(base).is_none_or(|bt| self.containers_may_alias(&bt, w_ty));
        if hit_here {
            return true;
        }
        if let IndexKey::Path(kp) = key {
            if self.write_may_hit(kp, w_ty, w_key, v_may_null, false) {
                return true;
            }
        }
        self.write_may_hit(base, w_ty, w_key, v_may_null, false)
    }

    /// Drop every index fact the write `container[key] = value` may invalidate: one through another name
    /// for the same container, with a key that may be equal and a value the fact does not allow.
    fn drop_facts_hit_by_write(&mut self, w_ty: &Type, w_key: Option<&str>, v_ty: &Type, span: Span) {
        let v = self.drop_resolved(v_ty);
        let v_may_null = type_mentions_null(v_ty) || v.is_any_val() || matches!(v, Type::TypeVar(_) | Type::Null);
        let mut facts = std::mem::take(&mut self.index_narrowings);
        for n in facts.iter_mut() {
            if n.dropped.is_some() || !matches!(n.path, PlacePath::Index(..)) {
                continue;
            }
            if self.write_may_hit(&n.path, w_ty, w_key, self.value_breaks_fact(n, v_ty, v_may_null), true) {
                n.dropped = Some(DropCause { span, kind: if v_may_null { DropKind::WriteNull } else { DropKind::Write } });
            }
        }
        self.index_narrowings = facts;
    }

    /// Can storing a value of type `v_ty` into the place of `fact` make the fact false? A fact that only
    /// says the place is not `Null` is broken by a value that may be `Null`; any other fact by a value that
    /// is not within its type.
    fn value_breaks_fact(&self, fact: &IndexNarrow, v_ty: &Type, v_may_null: bool) -> bool {
        let only_not_null = self.place_path_type(&fact.path).and_then(|t| t.without_null()).is_some_and(|t| t == fact.ty);
        if only_not_null {
            v_may_null
        } else {
            !self.value_fits_fact(v_ty, &fact.ty)
        }
    }

    /// Settle the facts rooted at `root` after a write to `written` (when it is a stable place): a fact
    /// about a different literal key of the same container still holds, and so does the written place's
    /// own fact when the value is within its type. Every other fact that mentions `root` is dropped.
    fn drop_facts_under_root(&mut self, root: &str, written: Option<&PlacePath>, v_ty: &Type, span: Span) {
        let facts = std::mem::take(&mut self.index_narrowings);
        let mut kept = Vec::with_capacity(facts.len());
        for mut n in facts {
            let sum_hint = matches!(&n.path, PlacePath::Root(r) if r == root);
            if sum_hint || !place_path_mentions(&n.path, root) {
                kept.push(n);
                continue;
            }
            if place_path_root(&n.path) != root {
                continue;
            }
            // Writing inside the container at a non-null place leaves the place itself non-null.
            let holds = n.dropped.is_none()
                && written.is_some_and(|w| {
                    paths_are_disjoint(&n.path, w)
                        || (n.group.is_some() && *w == n.path && self.value_fits_fact(v_ty, &n.ty))
                        || (!type_mentions_null(v_ty)
                            && path_is_inside(w, &n.path)
                            && self.place_path_type(&n.path).and_then(|t| t.without_null()).is_some_and(|t| self.drop_resolved(&t) == self.drop_resolved(&n.ty)))
                });
            if !holds && n.dropped.is_none() {
                n.dropped = Some(DropCause { span, kind: DropKind::Write });
            }
            kept.push(n);
        }
        self.index_narrowings = kept;
    }

    pub(crate) fn infer_if(&mut self, condition: &Expr, then_branch: &Expr, else_branch: &Expr, span: Span) -> Result<TypedExpr, Diagnostic> {
        self.reject_unpinned_generic_value(then_branch, "an `if` branch")?;
        self.reject_unpinned_generic_value(else_branch, "an `if` branch")?;
        // Condition is not in tail position; branches inherit it.
        let in_tail = self.in_tail_position;
        self.in_tail_position = false;
        let typed_cond = self.check_expr(condition, &Type::Bool).map_err(|mut error| {
            Self::add_condition_help(condition, &mut error);
            error
        })?;
        self.in_tail_position = in_tail;
        // Affine branch merge (streams brief §7): each branch starts from the consumed set as it
        // was BEFORE the `if`; afterwards a Stream is consumed if it was consumed in EITHER branch
        // (conservative — prevents a use after a possible move). The condition runs before both
        // branches, so any consume there is shared by both.
        let consumed_before = self.consumed_streams.clone();
        // Flow-narrow a union binding on a type/null test, including compound boolean conditions.
        // `compound_condition_narrowings` handles `&&`, `||`, `!` recursively, delegating atomic
        // tests to `null_test_narrowing`. The returned then/else fact-lists are applied in a scope
        // around each branch and cleaned up after.
        let narrowing_facts = self.compound_condition_narrowings(condition);
        let mut kills = std::collections::HashSet::new();
        let mut then_kills = std::collections::HashSet::new();
        let before = self.index_narrowings.clone();
        let (typed_then, then_facts) = self.on_path(&before, |this| this.in_branch(&mut then_kills, |this| {
            this.env.push_scope();
            this.apply_narrowings_list(&narrowing_facts, true);
            let r = this.infer_expr(then_branch);
            this.env.pop_scope();
            r
        }));
        let typed_then = typed_then?;
        let then_touched: std::collections::HashSet<usize> = self.env.last_branch_touched.iter().copied().collect();
                let then_events = std::mem::take(&mut self.last_branch_events);
        let then_diverges = Self::diverges(&typed_then);
        if !then_diverges {
            kills.extend(then_kills.iter().copied());
        }
        let consumed_then = if then_diverges { consumed_before.clone() } else { self.consumed_streams.clone() };
        self.consumed_streams = consumed_before.clone();
        self.in_tail_position = in_tail;
        let mut else_kills = std::collections::HashSet::new();
        let (typed_else, else_facts) = self.on_path(&before, |this| this.in_branch(&mut else_kills, |this| {
            this.env.push_scope();
            this.apply_narrowings_list(&narrowing_facts, false);
            let r = this.infer_expr(else_branch);
            this.env.pop_scope();
            r
        }));
        let typed_else = typed_else?;
        let else_touched: std::collections::HashSet<usize> = self.env.last_branch_touched.iter().copied().collect();
                let else_events = std::mem::take(&mut self.last_branch_events);
        let else_diverges = Self::diverges(&typed_else);
        if else_diverges {
            self.consumed_streams = consumed_before;
        } else {
            kills.extend(else_kills.iter().copied());
        }
        self.join_branches(&kills);
        let ends: Vec<_> = [(then_diverges, then_facts), (else_diverges, else_facts)].into_iter().filter(|(diverges, _)| !diverges).map(|(_, facts)| facts).collect();
        self.join_facts(before, &ends);
        self.survivor_kills = match (then_diverges, else_diverges) {
            (true, false) => else_touched,
            (false, true) => then_touched,
            _ => std::collections::HashSet::new(),
        };
        self.survivor_events = match (then_diverges, else_diverges) {
            (true, false) => else_events,
            (false, true) => then_events,
            _ => Vec::new(),
        };
        self.consumed_streams.extend(consumed_then);
        let then_ty = typed_then.ty();
        let else_ty = typed_else.ty();
        self.reject_function_branch_crossing(&[then_ty.clone(), else_ty.clone()], span)?;
        // Path-11: snapshot branch lambda sets BEFORE the merge so a function-typed `if` whose arms
        // are distinct lambdas (`if c then f else g`) yields a 2-set rather than aliasing onto
        // whichever branch the structural collapse picks (PartialEq ignores `lset`).
        let then_lset = top_level_lambda_set(&then_ty);
        let else_lset = top_level_lambda_set(&else_ty);
        let any_opaque = then_ty.is_opaque_function() || else_ty.is_opaque_function();
        let result_type = self.join_branch_types(then_ty, else_ty);
        // Path-11: stamp the result with the join of the branch lambda sets (inert metadata).
        let result_type = with_joined_lambda_set(result_type, &then_lset, &else_lset);
        let result_type = or_opaque_marker(result_type, any_opaque);
        let typed_then = self.adopt_joined_type(typed_then, &result_type)?;
        let typed_else = self.adopt_joined_type(typed_else, &result_type)?;
        Ok(TypedExpr::If {
            cond: Box::new(typed_cond),
            then_br: Box::new(typed_then),
            else_br: Box::new(typed_else),
            result_type,
            span,
        })
    }

    /// Function-valued branches of one `if`/`match` are joined into a single function type, and a function
    /// value is not wrapped: branches whose signatures differ by an `AnyVal` crossing (`(Int32) => AnyVal`
    /// against `(Int32) => Int32`) would be called through the wrong representation (#552).
    pub(crate) fn reject_function_branch_crossing(
        &self,
        branches: &[Type],
        span: Span,
    ) -> Result<(), Diagnostic> {
        if self.lenient_json {
            return Ok(());
        }
        for (i, a) in branches.iter().enumerate() {
            for (j, b) in branches.iter().enumerate() {
                if i != j
                    && crate::compat::nested_function_anyval_crossing(a, b, Some(&self.env), 0)
                {
                    return Err(Diagnostic::error(
                        span,
                        format!(
                            "branches have function types that differ by an `AnyVal` crossing: `{a}` and `{b}`"
                        ),
                    )
                    .with_help(
                        "a function value is not converted, so give the branches one signature (annotate the lambda's parameter and return types)",
                    ));
                }
            }
        }
        Ok(())
    }

    /// Whether `arg` writes out a value for a parameter that the arguments before it fixed to a type of
    /// the enclosing function's `Number` parameters (`push(xs, { "a": 100 })` with `xs: { "a": T }[]`):
    /// it is checked against that type, as it is when the type is concrete.
    pub(crate) fn literal_against_number_param(&self, arg: &Expr, param: &Type, substituted: &Type) -> bool {
        let (mut declared, mut fixed) = (Vec::new(), Vec::new());
        super::collect_type_var_ids(param, &mut declared);
        super::collect_type_var_ids(substituted, &mut fixed);
        writes_out_a_value(arg) && !fixed.is_empty() && fixed.iter().all(|id| self.is_numeric_tv(*id) && !declared.contains(id))
    }

    /// Resolve the static type of an `if`/`else` expression given the independently-inferred types
    /// of its two branches. This is a lattice join over Lin's type structure; the arms below encode
    /// a fixed precedence — earlier arms override later ones. The ordering is load-bearing:
    ///
    /// 1. **Empty-array wins**: `Never[]` (the bottom array `[]`) yields to any non-empty-array
    ///    branch; `types_compatible` otherwise picks `Never[]` and discards the real element type.
    /// 2. **Distinct generic params**: two different quantified `TypeVar`s (`T9001 × D9002`) must
    ///    form a union — `types_compatible` collapses them to one and breaks monomorphization.
    /// 3. **Exactly-one-Null**: keep the union so the value-producing branch survives
    ///    monomorphization; `AnyVal | Null` collapses to `AnyVal` (redundant, leaks the sentinel id).
    /// 4. **Dynamic top type**: one `AnyVal`/unconstrained-inference-var branch means the result
    ///    IS `AnyVal` — `types_compatible` would otherwise pick the concrete branch, giving the
    ///    `AnyVal` value a wrong static tag at the phi merge → crash/corruption on unbox.
    /// 5. **`types_compatible` collapse**: standard structural subtype check (then⊆else, or vice
    ///    versa); picks the more general side.
    /// 6. **Fallback union**: neither is a subtype of the other → honest union.
    ///
    /// Lambda-set stamping (`Path-11`) is applied by the caller AFTER this function so it can
    /// snapshot the branch sets before they are consumed by the merge.
    pub(crate) fn join_branch_types(&self, then_ty: Type, else_ty: Type) -> Type {
        // TypeVar ids ≥ 9001 are quantified generic params; the AnyVal wildcard is u32::MAX.
        const GENERIC_TV_BASE: u32 = 9000;

        // A branch that never completes (it ends in `return`) contributes nothing to the join.
        if then_ty == Type::Never {
            return else_ty;
        }
        if else_ty == Type::Never {
            return then_ty;
        }

        // Arm 1 — empty-array branch: `Array(Never)` (bottom array `[]`) must not win.
        // `types_compatible` treats `Never[]` as assignable to/from anything, so the collapse in
        // arm 5 would otherwise pick `Never[]` and discard the real element type.
        let then_empty_arr = matches!(&then_ty, Type::Array(e) if matches!(**e, Type::Never));
        let else_empty_arr = matches!(&else_ty, Type::Array(e) if matches!(**e, Type::Never));
        if then_empty_arr != else_empty_arr {
            let other = if then_empty_arr { &else_ty } else { &then_ty };
            let holds_array = |t: &Type| match t {
                Type::Array(_) => true,
                Type::Union(ms) => ms.iter().any(|m| matches!(m, Type::Array(_))),
                _ => false,
            };
            if holds_array(other) {
                return other.clone();
            }
            // A non-array branch cannot absorb the empty array: dropping `Never[]` would type the
            // merge as the other branch alone, so the array value would be read at the wrong type.
            if !(is_any_val(other) || matches!(other, Type::TypeVar(_))) {
                return Type::flatten_union(vec![then_ty, else_ty]);
            }
        }

        // Arm 2 — distinct quantified generic params: `T × D` (both ids in [GENERIC_TV_BASE,
        // u32::MAX), different ids). `types_compatible` unifies an unconstrained TypeVar with
        // anything, so arm 5 would collapse them to one — breaking monomorphization.
        let distinct_generic_params = matches!(
            (&then_ty, &else_ty),
            (Type::TypeVar(a), Type::TypeVar(b))
                if a != b
                    && *a >= GENERIC_TV_BASE && *a != u32::MAX
                    && *b >= GENERIC_TV_BASE && *b != u32::MAX
        );
        if distinct_generic_params {
            return Type::flatten_union(vec![then_ty, else_ty]);
        }

        // Arm 2.5 — a `Number`-bounded generic var against a concrete numeric (`if n > 0 then n else 300`): the
        // join is a variable derived from the bounded one, so it flows through monomorphization and resolves,
        // per instantiation, to the type the concrete program's join gives (`Int8` and a literal join to
        // `Int32`, `Float64` stays `Float64`).
        let numeric_tv = |t: &Type| matches!(t, Type::TypeVar(id) if self.is_numeric_tv(*id));
        let derived = |tv: &Type, other: &Type| match tv {
            Type::TypeVar(id) => crate::widen::derived_join_tv(*id, other).map(Type::TypeVar),
            _ => None,
        };
        if numeric_tv(&then_ty) && else_ty.is_numeric() {
            if let Some(j) = derived(&then_ty, &else_ty) {
                return j;
            }
        }
        if numeric_tv(&else_ty) && then_ty.is_numeric() {
            if let Some(j) = derived(&else_ty, &then_ty) {
                return j;
            }
        }

        // Arm 3 — exactly one branch is `Null`: form a union so the value-producing branch
        // survives. Exception: `AnyVal | Null` collapses to `AnyVal` (AnyVal subsumes Null; keeping the
        // union would leak the `?T4294967295` sentinel into diagnostics).
        if (then_ty == Type::Null) != (else_ty == Type::Null) {
            let other = if then_ty == Type::Null { &else_ty } else { &then_ty };
            return if is_any_val(other) {
                other.clone()
            } else {
                Type::flatten_union(vec![then_ty, else_ty])
            };
        }

        // An unsolved inference TypeVar (id < GENERIC_TV_BASE, not the AnyVal wildcard, not in
        // `solved_type_vars`) behaves like `AnyVal` for the merge: it holds a boxed AnyVal value at
        // runtime. Treating it as concrete would give it the wrong static tag at the phi merge.
        let is_unconstrained_var = |t: &Type| matches!(t, Type::TypeVar(id)
            if *id < GENERIC_TV_BASE && *id != u32::MAX
                && !self.solved_type_vars.contains_key(id));
        let then_dynamic = is_any_val(&then_ty) || is_unconstrained_var(&then_ty);
        let else_dynamic = is_any_val(&else_ty) || is_unconstrained_var(&else_ty);

        // Arm 4 — exactly one dynamic branch: result is `AnyVal`. `types_compatible` would pick
        // the concrete branch's type, boxing the dynamic branch value at the wrong tag → crash.
        if then_dynamic != else_dynamic {
            return Type::TypeVar(u32::MAX);
        }

        // Arm 4.5 — sealed-record wins over its unsealed twin. When one branch is a sealed object
        // (`sealed=true`) and the other is the structurally identical unsealed object, prefer the
        // sealed representation so the phi does not degrade it to a boxed TAG_MAP. `sealed` is a
        // representation detail invisible to `types_compatible` (which ignores the flag), so
        // without this arm Arm 5 would pick `else_ty` (the first ⊆ check fires) regardless of
        // which side is sealed — degrading a sealed literal to boxed when the else branch is the
        // declared-return-type unsealed alias.
        match (&then_ty, &else_ty) {
            (Type::Object { fields: tf, sealed: true, .. }, Type::Object { fields: ef, sealed: false, .. })
                if tf == ef => return then_ty,
            (Type::Object { fields: tf, sealed: false, .. }, Type::Object { fields: ef, sealed: true, .. })
                if tf == ef => return else_ty,
            _ => {}
        }

        // Arm 4.55 — a hidden record parameter joined with a different record is held as the union
        // of the two, never collapsed to one: the caller's record keeps every field it has, and a
        // write through the join is rejected rather than reaching only one of them.
        {
            let hidden = |t: &Type| crate::compat::record_bound_of(t).is_some();
            let rec = |t: &Type| hidden(t) || matches!(t, Type::Object { .. });
            if (hidden(&then_ty) || hidden(&else_ty)) && rec(&then_ty) && rec(&else_ty) && then_ty != else_ty {
                return Type::flatten_union(vec![then_ty, else_ty]);
            }
        }

        // Arm 4.6 — two records of DIFFERENT physical layout (stage 7 / D2: every record is a packed
        // struct). Collapsing `{ a, b }` into the structurally-wider-compatible `{ a }` would narrow
        // the value BY COPY at the phi, silently dropping `b` for any later dynamic use (`AnyVal`,
        // `toString`, `==`). Keep the honest union; a same-layout pair still collapses below.
        let holds_record = |t: &Type| match t {
            Type::Object { .. } => true,
            Type::Union(ms) => ms.iter().any(|m| matches!(m, Type::Object { .. })),
            _ => false,
        };
        // Two bare records over the SAME field set (a different order, or a numeric field of a different
        // width) are the same shape: they join through Arm 5, and the branch whose layout differs is
        // re-packed (with the numeric conversion) at the phi. Only a genuinely different field set keeps
        // the union.
        // Same field set: join field-wise (a numeric field widens: `{ "x": Int32 }` / `{ "x": Float64 }`
        // is `{ "x": Float64 }`), keeping the then-branch's field order; the branch whose layout
        // differs is re-packed at the phi. A field pair that is neither equal nor numeric falls through.
        if let (Type::Object { fields: tf, sealed: ts, name: _ }, Type::Object { fields: ef, sealed: es, name: _ }) = (&then_ty, &else_ty) {
            if tf.len() == ef.len() && tf.keys().all(|k| ef.contains_key(k)) && (*ts || *es) {
                let mut joined = indexmap::IndexMap::new();
                let mut ok = true;
                for (k, a) in tf.iter() {
                    let b = &ef[k];
                    if a == b {
                        joined.insert(k.clone(), a.clone());
                    } else if a.is_numeric() && b.is_numeric() {
                        match crate::widen::widen_numeric(a, b) {
                            Some(w) => { joined.insert(k.clone(), w); }
                            None => { ok = false; break; }
                        }
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok && !then_ty.layout_eq(&else_ty) || (ok && joined.values().zip(tf.values()).any(|(j, t)| j != t)) {
                    return Type::object_sealing(joined);
                }
            }
        }
        let same_field_set = match (&then_ty, &else_ty) {
            (Type::Object { fields: a, .. }, Type::Object { fields: b, .. }) => {
                a.len() == b.len() && a.keys().all(|k| b.contains_key(k))
            }
            _ => false,
        };
        if holds_record(&then_ty) && holds_record(&else_ty) && !same_field_set && !then_ty.layout_eq(&else_ty) && then_ty != else_ty {
            return Type::flatten_union(vec![then_ty, else_ty]);
        }

        // Arm 5 — structural subtype collapse: standard path.
        // A branch whose number the other has no place for under its own type stays a member, so that
        // the value keeps it.
        if self.types_compatible(&then_ty, &else_ty) && !crate::compat::number_needs_conversion(&then_ty, &else_ty) {
            return else_ty;
        }
        if self.types_compatible(&else_ty, &then_ty) && !crate::compat::number_needs_conversion(&else_ty, &then_ty) {
            return then_ty;
        }

        // Arm 6 — fallback: neither is a subtype of the other.
        Type::flatten_union(vec![then_ty, else_ty])
    }

    /// Null-coalescing `left ?? right` (ADR-005). Semantically `if left != null then left else
    /// right`: `left` is evaluated exactly once and `right` only when `left` is Null. Coalesces
    /// `Null` ONLY — an `Error` member of the left type flows through unchanged (Lin's value-based
    /// error convention stays explicit).
    ///
    /// Typing: the left type must INCLUDE Null (bare `Null`, a union containing `Null`, or the
    /// dynamic `AnyVal`) — otherwise a "left operand of `??` is never null" diagnostic. The result is
    /// `(left minus Null) | D` (D = right's type), collapsed to the bare stripped type when D is
    /// assignable to it (mirroring `object.get`, SPECIFICATION.md §6.1).
    ///
    /// We DESUGAR to `{ val tmp = left; if tmp != null then tmp else right }` at the typed-IR
    /// level (NOT in the parser — the formatter round-trips the surface `??`). This inherits the
    /// proven if/else + `!= null` lowering, ownership, and RC-reconciliation paths verbatim
    /// instead of hand-rolling union-temp RC (the #1 source of leaks/UAF here).
    pub(crate) fn infer_coalesce(&mut self, left: &Expr, right: &Expr, span: Span) -> Result<TypedExpr, Diagnostic> {
        // `a ?? b` desugars to `if tmp != null then tmp else b`: `b` inherits tail position, `a`
        // never does.
        let outer_tail = self.in_tail_position;
        self.in_tail_position = false;
        // A `x["f"] ?? d` on a sum identifier narrowed to a variant reads the field as a possibly-missing one,
        // as it did before such reads were narrowed, so existing defaults stay valid.
        let prev_plain_sum_reads = std::mem::replace(&mut self.plain_sum_field_reads, matches!(left, Expr::Index { .. }));
        self.coalesced_read = matches!(left, Expr::Index { .. });
        let typed_left = self.infer_expr(left);
        self.coalesced_read = false;
        self.plain_sum_field_reads = prev_plain_sum_reads;
        self.in_tail_position = outer_tail;
        let typed_left = typed_left?;
        let left_ty = self.coalesced_operand_type(&typed_left);

        // The left type must be able to be Null. `AnyVal` is dynamically nullable; a bare `Null` is
        // allowed (then the value is always null and the result is just `right`'s type); a union is
        // null-inclusive iff it has a `Null` member.
        let is_bare_null = left_ty == Type::Null;
        let union_has_null = matches!(&left_ty, Type::Union(vs) if vs.iter().any(|v| *v == Type::Null));
        let left_is_any_val = is_any_val(&left_ty);
        if !is_bare_null && !union_has_null && !left_is_any_val {
            if reads_from_untyped_empty_object(&typed_left, &left_ty) {
                return Err(Diagnostic::error(
                    left.span(),
                    "cannot infer the value type of the empty `{}` this reads from; add a type annotation to it",
                )
                .with_help(
                    "declare it on its own, e.g. `val counts: { String: Int32 } = {}`, or declare the type of the record that holds it",
                ));
            }
            return Err(Diagnostic::error(
                left.span(),
                format!("left operand of `??` is never null (its type is {})", left_ty),
            )
            .with_help(
                "`??` supplies a default only when the left operand can be Null; here it never is, so the default is dead — drop the `?? …`",
            ));
        }

        // The non-null contribution of the left operand. For `AnyVal` it stays `AnyVal` (which already
        // subsumes Null and is its own normalisation below); for a `T | Null` union it is the union
        // with `Null` removed (`without_null`); for a bare `Null` left there is nothing left, so the
        // then-branch is dead and the result is purely `right`'s type — model that as `Never`.
        let stripped = if left_is_any_val {
            left_ty.clone()
        } else if is_bare_null {
            Type::Never
        } else {
            left_ty.without_null().unwrap_or(Type::Never)
        };

        // When the stripped left type is a concrete pushable type (not Never, not AnyVal), try to
        // check the right operand against it so that a bare literal default (`?? {}`, `?? []`)
        // refines to the stripped type rather than inferring as an unrelated `{}` / `[]`.
        // We fall back to plain inference if the directed check fails (genuine different-shaped
        // default → documented `stripped | D` union result).
        //
        // Diagnostic-leak guard: check_expr_branch_inner only returns Err via Diagnostic return
        // (no self.diagnostics.push before Err for Object/Array arms), but snapshot defensively.
        let mut kills = std::collections::HashSet::new();
        let before = self.index_narrowings.clone();
        let (right_result, right_facts) = self.on_path(&before, |this| this.in_branch(&mut kills, |this| -> Result<_, Diagnostic> {
            Ok(if !left_is_any_val && stripped != Type::Never {
            let diag_len_before = this.diagnostics.len();
            match this.check_expr_branch_inner(right, &stripped) {
                Ok(typed) => {
                    let ty = typed.ty();
                    (typed, ty)
                }
                Err(_) => {
                    // Discard stray diagnostics pushed before the error (defensive).
                    this.diagnostics.truncate(diag_len_before);
                    let typed = this.infer_expr(right)?;
                    let ty = typed.ty();
                    (typed, ty)
                }
            }
        } else {
            let typed = this.infer_expr(right)?;
            let ty = typed.ty();
            (typed, ty)
        })
        }));
        let (typed_right, right_ty) = right_result?;
        self.join_branches(&kills);
        // The default may not run.
        self.join_facts(before.clone(), &[before, right_facts]);

        // Result type = stripped | D, collapsed to `stripped` when D is assignable to it. A bare
        // `Null` left collapses to `right`'s type (its stripped half is `Never`). For an `AnyVal` left
        // the union goes through `flatten_union`, which subsumes a concrete `D` into `AnyVal` exactly
        // as the documented `object.get`/if-merge normalisation does.
        let result_type = if is_bare_null {
            right_ty.clone()
        } else if left_is_any_val {
            Type::flatten_union(vec![stripped.clone(), right_ty.clone()])
        } else if self.types_compatible(&right_ty, &stripped) {
            stripped.clone()
        } else {
            Type::flatten_union(vec![stripped.clone(), right_ty.clone()])
        };

        // --- desugar to `{ val tmp = left; if tmp != null then tmp else right }` ---
        // Bind `left` to a fresh anonymous slot so it is evaluated exactly once. The synthetic name
        // can never collide with a user binding (it is not a valid identifier).
        let tmp_slot = self.env.define("$coalesce".to_string(), left_ty.clone(), false);
        // The then-branch reads the slot at its NON-NULL (stripped) type — mirroring how the real
        // `if x != null then x` narrows `x` inside the then-branch. For a bare-`Null`/AnyVal left this
        // is `Never`/`AnyVal` respectively; lowering coerces the branch to `result_type` regardless.
        let then_get = TypedExpr::LocalGet { slot: tmp_slot, ty: stripped.clone(), span };
        let cond = TypedExpr::BinaryOp {
            left: Box::new(TypedExpr::LocalGet { slot: tmp_slot, ty: left_ty.clone(), span }),
            op: BinOp::NotEq,
            right: Box::new(TypedExpr::NullLit(span)),
            result_type: Type::Bool,
            span,
        };
        let if_expr = TypedExpr::If {
            cond: Box::new(cond),
            then_br: Box::new(then_get),
            else_br: Box::new(typed_right),
            result_type: result_type.clone(),
            span,
        };
        Ok(TypedExpr::Block {
            stmts: vec![TypedStmt::Val {
                slot: tmp_slot,
                name: None,
                value: typed_left,
                ty: left_ty,
                annotated: false,
                span,
            }],
            expr: Box::new(if_expr),
            ty: result_type,
            span,
        })
    }

    /// Check a single `if`/`match` branch body against the expected (declared return / context)
    /// type, refining object/string literals structurally. An `AnyVal` branch is taken where the
    /// same value on its own would be, or where checking its kind checks all of it.
    pub(crate) fn check_branch_against(&mut self, body: &Expr, expected: &Type) -> Result<TypedExpr, Diagnostic> {
        // First try the bidirectional refinement path (object/string-literal/nested if/match).
        let typed = self.check_expr_branch_inner(body, expected)?;
        let typed = self.widen_to_expected(typed, expected);
        let typed = self.settle_anyval(typed, expected)?;
        let ty = typed.ty();
        let unchecked = self.lenient_json || self.takes_anything(expected) || Self::kind_check_suffices(expected);
        if is_any_val(&ty) && unchecked || self.types_compatible(&ty, expected) {
            Ok(typed)
        } else {
            let mut msg = format!("Expected type {}, got {}", expected, ty);
            if let Some(breakdown) = self.explain_mismatch(&ty, expected) {
                msg.push_str(&breakdown);
            }
            Err(self.with_rigid_type_param_help(Diagnostic::error(body.span(), msg), &ty, expected))
        }
    }

    /// Infer/refine a branch body, pushing the expected type in where it helps (object literals,
    /// nested `if`/`match`, string literals) but tolerating a mismatch here — the caller
    /// (`check_branch_against`) makes the final compatibility decision (including the AnyVal-arm
    /// allowance). We can't call `check_expr` directly because it errors on an `AnyVal` value vs a
    /// structured object target.
    fn check_expr_branch_inner(&mut self, body: &Expr, expected: &Type) -> Result<TypedExpr, Diagnostic> {
        if self.proven_as(body, expected).is_some() || self.is_converted_read(body, expected) {
            return self.check_expr(body, expected);
        }
        match body {
            Expr::Object(..) | Expr::If { .. } | Expr::Match { .. } | Expr::StringLit(..)
            | Expr::IntLit(..) | Expr::FloatLit(..) | Expr::Array(..) | Expr::Block(..) | Expr::Function { .. } => {
                // These have bidirectional handling in check_expr that does not spuriously reject
                // an AnyVal value (objects/literals refine; nested if/match recurse through this same
                // branch logic via expected_pushes_into_branches).
                self.check_expr(body, expected)
            }
            Expr::Call { .. } | Expr::DotCall { .. } if self.push_lists => self.check_expr(body, expected),
            _ => self.infer_expr(body),
        }
    }

    /// Compute the COMPLEMENT narrowing for the arm at `idx`: the scrutinee type with every type
    /// definitely excluded by a guard-free `is`-arm STRICTLY BEFORE `idx` subtracted from it.
    /// Match arms are tried top-to-bottom, so any arm reached after a guard-free `is X` arm
    /// operates on a value that is not an `X`; subtracting each such `X` from the union is sound.
    ///
    /// Generalizes the old `null_excluded_before`/`without_null` pairing: `is Null` excludes
    /// `Null` (`T | Null` → `T`), `is Error` excludes the structural `Error` member
    /// (`String | Error` → `String`), `is Int32` excludes `Int32` from a numeric/mixed union,
    /// etc. Returns `None` when nothing was excluded or the subtraction is not well-defined (the
    /// excluded type is not an exact union member) — in that case the arm sees the unnarrowed
    /// scrutinee type rather than an unsound guess (see `Type::without_variant`).
    fn complement_narrowing(&self, scrutinee_ty: &Type, arms: &[MatchArm], idx: usize) -> Option<Type> {
        let mut narrowed: Option<Type> = None;
        for arm in &arms[..idx] {
            if arm.guard.is_some() {
                continue;
            }
            let base = narrowed.as_ref().unwrap_or(scrutinee_ty);
            let Some(excluded) = self.arm_excluded_type(arm, base) else { continue };
            // A literal arm (`is "r"`, `is StopId`) removes its literal members (ADR-010).
            if self.literal_members(&excluded).is_some() {
                if let Some((_, Some(next))) = self.literal_test_narrowing(base, &excluded) {
                    narrowed = Some(next);
                }
                continue;
            }
            if let Some(next) = base.without_variant(&excluded) {
                narrowed = Some(next);
            }
        }
        narrowed
    }

    /// The `Type` an `is`-arm definitely tests for (so a later arm can subtract it from the
    /// scrutinee union). Returns `None` for non-`is` arms, `is` arms whose pattern is not a plain
    /// type/`null`-literal check (bindings, destructuring object/array patterns, etc.), and types
    /// that fail to resolve. `is Null`/`is null` → `Null`; `is Error` → the structural Error alias
    /// `{ "type": "error", "message": String }` (so it subtracts the union's Error member);
    /// `is Int32` / `is <Name>` → the resolved named/scalar type. Soundness for the resolved type
    /// is delegated to `without_variant`, which only subtracts an exactly-matching union member.
    pub(crate) fn arm_excluded_type(&self, arm: &MatchArm, scrutinee_ty: &Type) -> Option<Type> {
        let lin_parse::ast::MatchPattern::Is(pat) = &arm.pattern else { return None };
        let tested = match pat {
            lin_parse::ast::Pattern::Literal(e) if matches!(e.as_ref(), Expr::NullLit(_)) => {
                Some(Type::Null)
            }
            lin_parse::ast::Pattern::Literal(e) => Self::literal_pattern_type(e),
            lin_parse::ast::Pattern::TypeName(name, span) => {
                // `is Error` resolves to the structural Error alias; resolving "Error" via the
                // env yields exactly `error_type()`, which is the union member to subtract. A bare
                // `is Worker` (ADR-040) resolves to the scrutinee's matching Worker member.
                self.resolve_is_type_name(name, *span, scrutinee_ty).ok()
            }
            lin_parse::ast::Pattern::Type(written, _) => resolve_type(written, &self.env).ok(),
            _ => None,
        }?;
        Some(self.member_spelled_otherwise(scrutinee_ty, &tested).unwrap_or(tested))
    }

    /// Check a `match` expression with the expected type pushed into each arm body.
    /// For arm `i` of a `match` on an index place that follows an `is Null` arm: the test showing the
    /// place non-null. A guard above the arm could have changed the place, so none may precede it.
    fn scrutinee_past_null(&self, scrutinee: &Expr, arms: &[MatchArm], i: usize) -> Option<NarrowTest> {
        let above = &arms[..i];
        let null_above = above.iter().any(|a| matches!(&a.pattern, MatchPattern::Is(p) if is_null_pattern(p)));
        if !null_above || above.iter().any(|a| a.guard.is_some()) || !matches!(scrutinee, Expr::Index { .. }) {
            return None;
        }
        let place = self.narrow_place_of(scrutinee)?;
        let rest = self.narrow_place_type(&place)?.without_null()?;
        Some(NarrowTest { place, then_ty: None, else_ty: Some(rest), same_record: None, proves: Vec::new(), unsure: [false; 2] })
    }

    pub(crate) fn check_match(
        &mut self,
        scrutinee: &Expr,
        arms: &[MatchArm],
        expected: &Type,
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        let outer_tail = self.in_tail_position;
        self.in_tail_position = false;
        let typed_scrutinee = self.infer_expr(scrutinee);
        self.in_tail_position = outer_tail;
        let typed_scrutinee = typed_scrutinee?;
        let scrutinee_ty = typed_scrutinee.ty();
        let scrutinee_name = if let Expr::Ident(name, _) = scrutinee {
            Some(name.as_str())
        } else {
            None
        };
        let mut typed_arms = Vec::new();
        let mut arm_types = Vec::new();
        if arms.iter().any(|a| matches!(a.pattern, lin_parse::ast::MatchPattern::Is(_))) {
            self.note_tested_place(scrutinee);
        }
        let mut flow = self.begin_arms();
        let mut before = self.index_narrowings.clone();
        let mut ends = Vec::new();
        // Flow-narrow the scrutinee union across arms: once a preceding guard-free `is X` arm has
        // handled (and thus excluded) the `X` case, every subsequent arm (notably `else`) sees the
        // scrutinee narrowed to the complement (`union minus X`). Generalizes the old Null-only
        // narrowing to any `is` test, incl. the structural `Error` member. See
        // `complement_narrowing`.
        let left = scrutinee_name.and_then(|name| self.narrow_place_type(&NarrowPlace::Ident(name.to_string())));
        for (i, arm) in arms.iter().enumerate() {
            let narrowed = self.complement_narrowing(left.as_ref().unwrap_or(&scrutinee_ty), arms, i);
            let not_null = self.scrutinee_past_null(scrutinee, arms, i);
            let (typed_arm, facts) = self.on_path(&before, |this| {
                this.apply_null_narrowing(&not_null, false);
                this.run_arm(&mut flow, |a: &TypedMatchArm| Self::diverges(&a.body), |this| {
                this.check_match_arm_against(arm, &scrutinee_ty, scrutinee_name, expected, narrowed.as_ref())
            })
            });
            let typed_arm = typed_arm?;
            if !Self::diverges(&typed_arm.body) {
                ends.push(facts);
            }
            if arm.guard.is_some() {
                // A guard runs before the arms after it, whether or not its own arm is taken.
                let guarded = std::mem::take(&mut self.guard_facts);
                self.join_facts(before.clone(), &[before, guarded]);
                before = self.index_narrowings.clone();
            }
            arm_types.push(typed_arm.body.ty());
            typed_arms.push(typed_arm);
        }
        self.finish_arms(flow);
        self.join_facts(before, &ends);
        // Prefer the (structured) `expected` as the result type — every arm was CHECKED
        // compatible against it (see the `if` counterpart for the full rationale: re-`unify`ing
        // the arm types expands a recursive sum union's `Named` children to structural `Object`,
        // which defeats lin-ir's `sum_recursive_self_name` and forces the BOXED representation).
        let result_type = if is_discriminated_sum_union(expected) && !arm_types.is_empty() {
            expected.clone()
        } else if arm_types.is_empty() {
            Type::Never
        } else {
            unify_types(&drop_empty_array_arms(&arm_types))
        };
        // Path-11: join arm inhabitant sets onto a function-typed result (see `infer_match`).
        let result_type = join_arm_lambda_sets(result_type, &arm_types);
        let result_type = or_opaque_marker(result_type, arm_types.iter().any(|t| t.is_opaque_function()));

        let exhaustiveness_diags =
            crate::exhaustiveness::check_exhaustiveness(&scrutinee_ty, &typed_arms, span);
        for d in exhaustiveness_diags {
            self.diagnostics.push(d);
        }

        for arm in &mut typed_arms {
            let body = std::mem::replace(&mut arm.body, TypedExpr::NullLit(span));
            arm.body = self.adopt_joined_type(body, &result_type)?;
        }
        Ok(TypedExpr::Match { scrutinee: Box::new(typed_scrutinee), arms: typed_arms, result_type, span })
    }

    pub(crate) fn infer_match(&mut self, scrutinee: &Expr, arms: &[MatchArm], span: Span) -> Result<TypedExpr, Diagnostic> {
        let outer_tail = self.in_tail_position;
        self.in_tail_position = false;
        let typed_scrutinee = self.infer_expr(scrutinee);
        self.in_tail_position = outer_tail;
        let typed_scrutinee = typed_scrutinee?;
        let scrutinee_ty = typed_scrutinee.ty();
        // Extract the scrutinee variable name for narrowing, if it's a simple identifier.
        let scrutinee_name = if let Expr::Ident(name, _) = scrutinee {
            Some(name.as_str())
        } else {
            None
        };
        let mut typed_arms = Vec::new();
        let mut arm_types = Vec::new();
        // Affine branch merge (streams brief §7): each arm starts from the consumed set AFTER the
        // scrutinee (the scrutinee runs once, before every arm); afterwards a Stream is consumed
        // if it was consumed in ANY arm (conservative). Mirrors `infer_if`.
        if arms.iter().any(|a| matches!(a.pattern, lin_parse::ast::MatchPattern::Is(_))) {
            self.note_tested_place(scrutinee);
        }
        let mut flow = self.begin_arms();
        let mut before = self.index_narrowings.clone();
        let mut ends = Vec::new();
        // See `check_match`: narrow the scrutinee to the complement of every preceding guard-free
        // `is X` arm (the `X` cases are already handled) in arms reached after them.
        let left = scrutinee_name.and_then(|name| self.narrow_place_type(&NarrowPlace::Ident(name.to_string())));
        for (i, arm) in arms.iter().enumerate() {
            let narrowed = self.complement_narrowing(left.as_ref().unwrap_or(&scrutinee_ty), arms, i);
            let not_null = self.scrutinee_past_null(scrutinee, arms, i);
            let (typed_arm, facts) = self.on_path(&before, |this| {
                this.apply_null_narrowing(&not_null, false);
                this.run_arm(&mut flow, |a: &TypedMatchArm| Self::diverges(&a.body), |this| {
                this.check_match_arm(arm, &scrutinee_ty, scrutinee_name, narrowed.as_ref())
            })
            });
            let typed_arm = typed_arm?;
            if !Self::diverges(&typed_arm.body) {
                ends.push(facts);
            }
            if arm.guard.is_some() {
                // A guard runs before the arms after it, whether or not its own arm is taken.
                let guarded = std::mem::take(&mut self.guard_facts);
                self.join_facts(before.clone(), &[before, guarded]);
                before = self.index_narrowings.clone();
            }
            arm_types.push(typed_arm.body.ty());
            typed_arms.push(typed_arm);
        }
        self.finish_arms(flow);
        self.join_facts(before, &ends);
        self.reject_function_branch_crossing(&arm_types, span)?;
        let result_type = if arm_types.is_empty() { Type::Never } else { unify_types(&drop_empty_array_arms(&arm_types)) };
        // Path-11: a function-typed match (arms returning distinct lambdas) carries the JOIN of the
        // arms' inhabitant sets, since `unify_types`/PartialEq ignore `lset`.
        let result_type = join_arm_lambda_sets(result_type, &arm_types);
        let result_type = or_opaque_marker(result_type, arm_types.iter().any(|t| t.is_opaque_function()));

        // Exhaustiveness check: emit diagnostics but don't fail — warnings stay as warnings,
        // errors are collected alongside other diagnostics and reported together.
        let exhaustiveness_diags = crate::exhaustiveness::check_exhaustiveness(
            &scrutinee_ty,
            &typed_arms,
            span,
        );
        for d in exhaustiveness_diags {
            self.diagnostics.push(d);
        }

        for arm in &mut typed_arms {
            let body = std::mem::replace(&mut arm.body, TypedExpr::NullLit(span));
            arm.body = self.adopt_joined_type(body, &result_type)?;
        }
        Ok(TypedExpr::Match { scrutinee: Box::new(typed_scrutinee), arms: typed_arms, result_type, span })
    }

    pub(crate) fn infer_block(&mut self, stmts: &[Stmt], final_expr: &Expr, span: Span) -> Result<TypedExpr, Diagnostic> {
        self.env.push_scope();
        // Index-place narrowings (assignment-based) established INSIDE this block persist forward
        // across its statements but must NOT leak past the block. Record the stack depth on entry
        // and truncate back to it on exit — the same scoping discipline `infer_if` uses for the
        // null-test index narrowings. Any narrowing that mentions a block-local binding necessarily
        // goes away here too, since that binding is out of scope after the block.
        let index_narrow_base = self.index_narrowings.len();
        let views_base = self.same_record_views.len();
        // Forward-declare any function-literal `val` bindings in this block so they can refer
        // to each other regardless of definition order (hoisting, mirrors module-level ADR-024).
        self.forward_declare_functions_in(stmts);
        let mut typed_stmts = Vec::new();
        let block_tail = self.in_tail_position;
        self.in_tail_position = false;
        let mut diverged = false;
        for (i, stmt) in stmts.iter().enumerate() {
            self.note_local_mix(stmt, &stmts[i + 1..], final_expr);
            self.note_alias_written(stmt, &stmts[i + 1..], final_expr);
            match self.check_stmt_and_flow(stmt, &mut typed_stmts, &mut diverged) {
                Ok(()) => {}
                Err(diag) => { self.leave_block_facts(index_narrow_base, views_base); self.env.pop_scope(); return Err(diag); }
            }
        }
        self.in_tail_position = block_tail && !diverged;
        if diverged {
            self.warn_unreachable_tail(final_expr);
        }
        let typed_final = match self.infer_expr(final_expr) {
            Ok(t) => t,
            Err(diag) => { self.leave_block_facts(index_narrow_base, views_base); self.env.pop_scope(); return Err(diag); }
        };
        self.in_tail_position = block_tail;
        let ty = if diverged { Type::Never } else { typed_final.ty() };
        self.leave_block_facts(index_narrow_base, views_base);
        self.env.pop_scope();
        Ok(TypedExpr::Block { stmts: typed_stmts, expr: Box::new(typed_final), ty, span })
    }

    pub(crate) fn infer_object(&mut self, fields: &[ObjectField], span: Span) -> Result<TypedExpr, Diagnostic> {
        self.infer_object_with(fields, span, None, Vec::new())
    }

    /// The records a literal with a spread may be written as where `expected` is wanted.
    fn spread_targets(&self, expected: &Type) -> Vec<Type> {
        match expected {
            Type::Object { .. } => vec![expected.clone()],
            Type::Named(n) => match self.expand_alias_record(n) {
                Some(Type::Named(body)) if body == *n => Vec::new(),
                Some(body) => self.spread_targets(&body),
                None => Vec::new(),
            },
            Type::Union(variants) => match self.literal_target_members(variants) {
                Some(members) if !members.iter().any(|m| matches!(m, Type::Map { .. })) => {
                    members.into_iter().filter(|m| matches!(m, Type::Object { .. })).collect()
                }
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Infer a literal with a spread, giving what it writes the field types of the record it is
    /// wanted as. With a union, that is the one member the literal fits.
    fn infer_spread_literal(&mut self, expr: &Expr, expected: &Type) -> Result<TypedExpr, Diagnostic> {
        let Expr::Object(fields, span, _) = expr else { return self.infer_expr(expr) };
        if !fields.iter().any(|f| matches!(f, ObjectField::Spread(_))) {
            return self.infer_expr(expr);
        }
        let targets = self.spread_targets(expected);
        if targets.is_empty() {
            return self.infer_expr(expr);
        }
        if self.spread_as_tested || !self.spreads_tested_variant(fields) {
            return self.infer_spread_as(expr, fields, *span, targets);
        }
        let snapshot = self.checker_state_snapshot();
        let typed = self.infer_spread_as(expr, fields, *span, targets.clone())?;
        if self.expr_types_compatible(expr, &typed.ty(), expected) {
            return Ok(typed);
        }
        // An `if` test leaves a sum variable typed as the whole sum: spread it as the variant the
        // test named, as a field read or a use as that variant would.
        self.restore_checker_state(snapshot);
        self.spread_as_tested = true;
        let typed = self.infer_spread_as(expr, fields, *span, targets);
        self.spread_as_tested = false;
        typed
    }

    fn spreads_tested_variant(&self, fields: &[ObjectField]) -> bool {
        fields.iter().any(|field| match field {
            ObjectField::Spread(Expr::Ident(name, _)) => self.tested_variant(name).is_some(),
            ObjectField::Spread(Expr::Object(inner, ..)) => self.spreads_tested_variant(inner),
            _ => false,
        })
    }

    fn infer_spread_source(&mut self, expr: &Expr) -> Result<TypedExpr, Diagnostic> {
        if let (true, Expr::Ident(name, _)) = (self.spread_as_tested, expr) {
            if let Some(variant) = self.tested_variant(name) {
                return self.check_proven(expr, variant.clone(), &variant);
            }
        }
        self.infer_expr(expr)
    }

    fn infer_spread_as(&mut self, expr: &Expr, fields: &[ObjectField], span: Span, mut targets: Vec<Type>) -> Result<TypedExpr, Diagnostic> {
        let mut spreads = Vec::new();
        if targets.len() > 1 {
            spreads = self.type_leading_spreads(fields)?;
            let mut seen = std::collections::HashMap::new();
            let complete = self.seen_fields(fields, &spreads, &mut seen);
            targets.retain(|target| Self::record_admits(target, |key| seen.get(key).cloned(), complete));
        }
        let wanted = match targets.as_slice() {
            [Type::Object { fields: wanted, .. }] => Some(wanted),
            _ => None,
        };
        let typed = self.infer_object_with(fields, span, wanted.map(|w| &**w), spreads)?;
        if self.record_expr_types {
            self.expr_type_records.push((expr.span(), expr.full_span(), typed.ty()));
        }
        Ok(typed)
    }

    /// A field value written beside a spread, checked as the field `want` of a record literal
    /// where it can be. A value that does not fit keeps its own type, so the mismatch is reported
    /// against the whole literal.
    fn infer_written_field(&mut self, value: &Expr, want: Option<&Type>) -> Result<(TypedExpr, Type), Diagnostic> {
        let Some(want) = want.filter(|w| w.is_any_val() || !w.contains_type_var()) else {
            let typed = self.infer_expr(value)?;
            let ty = typed.ty();
            return Ok((typed, ty));
        };
        let outermost = self.written_field_depth == 0;
        self.written_field_depth += 1;
        let result = self.check_written_field(value, want);
        self.written_field_depth -= 1;
        if outermost {
            self.failed_written_fields.clear();
        }
        result
    }

    /// A value that failed as `want` is not checked again while an enclosing field is retried:
    /// each level checking it twice would double the work with every level of nesting.
    fn check_written_field(&mut self, value: &Expr, want: &Type) -> Result<(TypedExpr, Type), Diagnostic> {
        let at = (value.span(), value.full_span());
        if !self.failed_written_fields.iter().any(|(span, ty)| *span == at && ty == want) {
            let snapshot = self.checker_state_snapshot();
            match self.check_record_field(value, want, true) {
                Ok(checked) => return Ok(checked),
                Err(_) => {
                    self.restore_checker_state(snapshot);
                    self.failed_written_fields.push((at, want.clone()));
                }
            }
        }
        let typed = self.infer_expr(value)?;
        let ty = typed.ty();
        Ok((typed, ty))
    }

    /// As `infer_object`; `wanted` holds the field types a literal with a spread is to be written as,
    /// and `typed_spreads` the spreads already typed, by position.
    fn infer_object_with(
        &mut self,
        fields: &[ObjectField],
        span: Span,
        wanted: Option<&IndexMap<String, Type>>,
        typed_spreads: Vec<Option<TypedExpr>>,
    ) -> Result<TypedExpr, Diagnostic> {
        // Detect whether this is an integer-keyed map literal (§5.1.1).
        // A bare integer literal key (`1:`, `-1:`, `42:`) unambiguously signals `{ Int: T }`.
        // Negative literals arrive as UnaryOp(Neg, v).
        let first_int_key = fields.iter().find_map(|f| {
            if let ObjectField::Pair(k, _) = f { extract_int_key(k) } else { None }
        });
        let first_str_key = fields.iter().any(|f| {
            matches!(f, ObjectField::Pair(Expr::StringLit(..), _))
        });
        // A computed key uses `[expr]` syntax — parsed as a single-element array literal.
        let has_computed_key = fields.iter().any(|f| match f {
            ObjectField::Pair(k, _) => extract_computed_key(k).is_some(),
            ObjectField::Spread(_) => false,
        });
        let has_spread = fields.iter().any(|f| matches!(f, ObjectField::Spread(_)));
        // A computed key `[expr]:` — or an integer-literal key alongside a spread
        // (`{ ...m, 3: v }`) — takes the map-literal path, which infers the key type
        // (String or an integer type) from the keys and any Map-typed spreads.
        if has_computed_key || (first_int_key.is_some() && has_spread) {
            return self.infer_map_literal_with_computed(fields, span);
        }
        if first_int_key.is_some() {
            // All keys must be integer literals — mixing string and int keys is a type error.
            if first_str_key {
                return Err(Diagnostic::error(
                    span,
                    "mixed key types in object literal: cannot mix integer keys and string keys \
                     (use all integer keys for `{ Int: T }` or all string keys for `{ String: T }`)",
                ));
            }
            return self.infer_int_map_literal(fields, span);
        }
        let mut entries: Vec<MapLitEntry> = Vec::new();
        let mut field_types = Vec::new();
        let mut typed_spreads = typed_spreads.into_iter();
        // An object literal's field values are not in tail position (see `check_object_fields`):
        // clear the flag so a self-recursive call in a field isn't mis-marked a tail call.
        let saved_tail = self.in_tail_position;
        self.in_tail_position = false;
        for field in fields {
            match field {
                ObjectField::Pair(key_expr, val_expr) => {
                    let want = match key_expr {
                        Expr::StringLit(key, _) => wanted.and_then(|w| w.get(key)),
                        _ => None,
                    };
                    let (typed_val, field_ty) = self.infer_written_field(val_expr, want)?;
                    let val_ty = typed_val.ty();
                    // Placement restriction (streams brief §8): a Stream may not live in an object
                    // field — confining the affine move-checker to local bindings (no container
                    // linearity). Hard ERROR.
                    if type_is_streamish(&val_ty) {
                        return Err(Diagnostic::error(
                            val_expr.span(),
                            "a Stream cannot be stored in an object field — keep it in a `val` \
                             binding (a Stream is an affine resource; v1 confines it to local bindings)",
                        ));
                    }
                    if let Expr::StringLit(key, key_span) = key_expr {
                        field_types.push(field_ty);
                        entries.push(MapLitEntry::Str(key.clone(), typed_val, *key_span));
                    } else {
                        return Err(unsupported_record_key(key_expr));
                    }
                }
                ObjectField::Spread(expr) => {
                    let typed_spread = match expr {
                        Expr::Object(inner, inner_span, _) if wanted.is_some() => {
                            typed_spreads.next();
                            self.infer_object_with(inner, *inner_span, wanted, Vec::new())?
                        }
                        _ => match typed_spreads.next().flatten() {
                            Some(typed) => typed,
                            None => self.infer_spread_source(expr)?,
                        },
                    };
                    entries.push(MapLitEntry::Spread(typed_spread, expr.span()));
                }
            }
        }
        self.in_tail_position = saved_tail;
        // A spread of a typed map `{ K: V }` makes the literal a map, not a record: its entries
        // (and key kind) are only known at runtime. Route through the map-literal inference so
        // key kinds are checked (an `{ Int32: V }` spread can't be merged with an `{ Int64: V }`
        // or string-keyed source) — the record path would type it as `{}` and merge blindly.
        if entries.iter().any(|e| matches!(e, MapLitEntry::Spread(s, _) if matches!(strip_null(&s.ty()), Type::Map { .. }))) {
            return self.finish_map_literal(entries, span);
        }
        let mut typed_fields = Vec::new();
        let mut spreads = Vec::new();
        let mut order = Vec::new();
        let mut spread_shadows: Vec<Vec<String>> = Vec::new();
        let mut obj_type = IndexMap::new();
        let mut field_types = field_types.into_iter();
        for entry in entries {
            match entry {
                MapLitEntry::Str(key, typed_val, _) => {
                    // Source order (ADR-027): a later field/spread overrides an earlier one, in the
                    // type as at runtime.
                    obj_type.insert(key.clone(), field_types.next().unwrap_or_else(|| typed_val.ty()));
                    order.push(ObjEntry::Field(typed_fields.len()));
                    typed_fields.push((key, typed_val));
                }
                MapLitEntry::Spread(typed_spread, _) => {
                    spread_shadows.push(if spread_holds_exactly_its_type(&self.spread_source_ty(&typed_spread)) {
                        Vec::new()
                    } else {
                        let own: Vec<String> = match self.spread_source_ty(&typed_spread) {
                            Type::Object { ref fields, .. } => fields.keys().cloned().collect(),
                            _ => Vec::new(),
                        };
                        obj_type.keys().filter(|k| !own.contains(k)).cloned().collect()
                    });
                    if let Type::Object { ref fields, .. } = self.spread_source_ty(&typed_spread) {
                        for (k, v) in fields { obj_type.insert(k.clone(), v.clone()); }
                    } else if matches!(strip_null(&self.spread_source_ty(&typed_spread)), Type::TypeVar(_)) {
                        // A spread of a dynamic value may replace any earlier field with a value of
                        // another type, so none of them can promise a static type.
                        for v in obj_type.values_mut() {
                            *v = Type::TypeVar(u32::MAX);
                        }
                        if let Some(last) = spread_shadows.last_mut() {
                            last.clear();
                        }
                    }
                    order.push(ObjEntry::Spread(spreads.len()));
                    spreads.push(typed_spread);
                }
                MapLitEntry::Int(..) | MapLitEntry::Computed(..) => unreachable!("record path has only string keys and spreads"),
            }
        }
        // Object literal → anonymous structural type. Stage 7 / D2 (decision 2): a literal is a packed
        // struct of its inferred field list, unless a spread's fields are only known at run time.
        let records_only = spreads.iter().all(|s| Type::sealed_fields(&s.ty()).is_some());
        let ty = if records_only && !self.dynamic_literal { Type::object_sealing(obj_type) } else { Type::object(obj_type) };
        Ok(TypedExpr::MakeObject { fields: typed_fields, spreads, computed_fields: Vec::new(), order, spread_shadows, ty, span })
    }

    /// Infer an integer-keyed map literal `{ 1: v, -1: w, 42: x }`.
    /// Keys are stored as their decimal string representation in `TypedExpr::MakeObject.fields`
    /// so the existing IR/codegen machinery is reused; codegen dispatches to `lin_map_set_int`
    /// when the map type has an integer key (it already allocates with KEY_KIND_INT).
    fn infer_int_map_literal(&mut self, fields: &[ObjectField], span: Span) -> Result<TypedExpr, Diagnostic> {
        let saved_tail = self.in_tail_position;
        self.in_tail_position = false;
        let mut typed_fields: Vec<(String, TypedExpr)> = Vec::new();
        let mut value_types: Vec<Type> = Vec::new();
        for field in fields {
            match field {
                ObjectField::Pair(key_expr, val_expr) => {
                    let key_int = extract_int_key(key_expr).ok_or_else(|| {
                        Diagnostic::error(
                            key_expr.span(),
                            "integer-keyed map literals must use integer literal keys",
                        )
                    })?;
                    let typed_val = self.infer_expr(val_expr)?;
                    let val_ty = typed_val.ty();
                    if type_is_streamish(&val_ty) {
                        return Err(Diagnostic::error(
                            val_expr.span(),
                            "a Stream cannot be stored in a map value — keep it in a `val` binding",
                        ));
                    }
                    value_types.push(val_ty);
                    typed_fields.push((key_int.to_string(), typed_val));
                }
                ObjectField::Spread(_) => {
                    return Err(Diagnostic::error(
                        span,
                        "spread syntax is not supported in integer-keyed map literals",
                    ));
                }
            }
        }
        self.in_tail_position = saved_tail;
        let value_ty = unify_types(&value_types);
        // `Int32` (the integer-literal default), or `Int64` when a key does not fit `Int32` — the
        // same rule as `infer_computed_map_key_type` (a 3000000000 key must not be truncated).
        let key_ty = if typed_fields.iter().all(|(k, _)| k.parse::<i32>().is_ok()) { Type::Int32 } else { Type::Int64 };
        Ok(TypedExpr::MakeObject {
            fields: typed_fields,
            spreads: Vec::new(),
            computed_fields: Vec::new(),
            order: Vec::new(),
            spread_shadows: Vec::new(),
            ty: Type::Map { key: Box::new(key_ty), value: Box::new(value_ty), name: None },
            span,
        })
    }

    /// Infer an object literal that contains at least one computed (runtime-expression) key
    /// `[expr]: value` (or integer-literal keys alongside a spread).
    ///
    /// The result is a `Type::Map { K: V }` (see `finish_map_literal`): `K` is inferred from the
    /// keys and spread sources (`infer_computed_map_key_type`), `V` is the join of all value
    /// types. Entries keep their source order (ADR-027).
    ///
    /// For example:
    ///   `{ [k]: v }` (k: String) → `{ String: typeof(v) }`
    ///   `{ [id]: v }` (id: Int32) → `{ Int32: typeof(v) }`
    ///   `{ ...acc, [k]: v }` (acc: {Int32:Int32}, k: Int32) → `{ Int32: Int32 }`
    fn infer_map_literal_with_computed(
        &mut self,
        fields: &[ObjectField],
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        let saved_tail = self.in_tail_position;
        self.in_tail_position = false;
        let mut entries: Vec<MapLitEntry> = Vec::new();
        for field in fields {
            match field {
                ObjectField::Pair(key_expr, val_expr) => {
                    let typed_val = self.infer_expr(val_expr)?;
                    if type_is_streamish(&typed_val.ty()) {
                        return Err(Diagnostic::error(
                            val_expr.span(),
                            "a Stream cannot be stored in an object field — keep it in a `val` \
                             binding (a Stream is an affine resource; v1 confines it to local bindings)",
                        ));
                    }
                    if let Expr::StringLit(key, key_span) = key_expr {
                        entries.push(MapLitEntry::Str(key.clone(), typed_val, *key_span));
                    } else if let Some(n) = extract_int_key(key_expr) {
                        entries.push(MapLitEntry::Int(n, typed_val, key_expr.span()));
                    } else if let Some(inner_key) = extract_computed_key(key_expr) {
                        let typed_key = self.infer_expr(inner_key)?;
                        entries.push(MapLitEntry::Computed(typed_key, typed_val, inner_key.span()));
                    } else {
                        return Err(unsupported_record_key(key_expr));
                    }
                }
                ObjectField::Spread(expr) => {
                    let typed_spread = self.infer_expr(expr)?;
                    entries.push(MapLitEntry::Spread(typed_spread, expr.span()));
                }
            }
        }
        self.in_tail_position = saved_tail;
        self.finish_map_literal(entries, span)
    }

    /// Bidirectional refinement for an object literal against an expected type (ADR-010).
    ///
    /// Returns `Ok(Some(_))` when it produced a refined typed object; `Ok(None)` to defer to
    /// ordinary inference (e.g. the expected type is not object-shaped, or the literal contains
    /// spreads, which the refinement path does not narrow). Only fires when the expected type
    /// actually carries a `StrLit` field somewhere — otherwise it defers, leaving non-literal
    /// behaviour exactly as before.
    fn check_object_against(
        &mut self,
        fields: &[ObjectField],
        expected: &Type,
        span: Span,
    ) -> Result<Option<TypedExpr>, Diagnostic> {
        let has_spread = fields.iter().any(|f| matches!(f, ObjectField::Spread(_)));
        let has_computed = fields.iter().any(|f| match f {
            ObjectField::Pair(k, _) => extract_computed_key(k).is_some(),
            ObjectField::Spread(_) => false,
        });
        // Computed keys against a record (`Object`) type: rejected in the Object arm below.
        // Computed keys against other non-Map types: defer to ordinary inference.
        // Against Map types, the Map arm handles computed keys and spreads.
        // Plain spreads (no computed keys) against non-Map types: defer (original behaviour).
        let handled_here = matches!(expected, Type::Map { .. } | Type::Named(_) | Type::Union(_))
            || (has_computed && matches!(expected, Type::Object { .. }));
        if (has_spread || has_computed) && !handled_here {
            return Ok(None);
        }
        match expected {
            // Unfold a non-generic Named alias one level and retry.
            Type::Named(n) => {
                if let Some(decl) = self.env.lookup_type(n) {
                    if decl.params.is_empty() {
                        let body = decl.body.clone();
                        // A recursive alias' stored body is either the opaque `Named(n)` sentinel or
                        // an UNSEALED record whose self-reference stays `Named`; the fully expanded
                        // form (cycle-safe, nested self-references stay `Named` so the retry is
                        // finite) is the SEALED named record the bind-first path builds. Direct a
                        // nested literal against that so it has the same representation as its
                        // sealed parent (issue #104: `[{..}]` in a recursive record's array field
                        // was built unsealed and read back as null).
                        // Only for aliases whose body still refers to itself: non-recursive aliases
                        // keep the (unchanged) stored-body path.
                        if type_mentions_named(&body, n) {
                            if let Some(r @ (Type::Object { .. } | Type::Union(_))) = self.expand_alias_record(n) {
                                return self.check_object_against(fields, &r, span);
                            }
                        }
                        // Guard against a self-referential body (the opaque `Named(n)` sentinel):
                        // unfolding it and retrying would loop forever. Defer to inference.
                        if matches!(&body, Type::Named(b) if b == n) {
                            return Ok(None);
                        }
                        return self.check_object_against(fields, &body, span);
                    }
                }
                Ok(None)
            }
            Type::Object { fields: expected_fields, sealed, name } => {
                // A computed key `[expr]:` builds a `{ K: V }` map whose keys are only known at
                // runtime — it can never satisfy a fixed record type. Reject it explicitly rather
                // than letting directed field checking silently drop the computed entry.
                let has_required_field = expected_fields
                    .values()
                    .any(|ft| !crate::compat::is_compatible(&Type::Null, ft));
                if has_computed && !has_required_field {
                    // `{}` (or a record of only optional fields) — a map may satisfy it: defer to
                    // ordinary inference + structural compatibility, as before ADR-027.
                    return Ok(None);
                }
                if has_computed {
                    let key_span = fields.iter().find_map(|f| match f {
                        ObjectField::Pair(k, _) if extract_computed_key(k).is_some() => Some(k.span()),
                        _ => None,
                    }).unwrap_or(span);
                    return Err(Diagnostic::error(
                        key_span,
                        format!(
                            "a computed key `[expr]:` builds a map `{{ K: V }}`, but the expected type is \
                             the record `{expected}` — use string-literal keys for a record, or declare \
                             the target as a map such as `{{ String: V }}`"
                        ),
                    ));
                }
                // Integer-literal-keyed object literal against a fixed record whose keys are all
                // decimal digit strings (produced by expanding `{ DayOfWeek: Boolean }` where
                // `DayOfWeek = 0|1|...|6`). Treat each integer key as its decimal string form and
                // check each value against the corresponding expected field type.
                let all_int_keys = !fields.is_empty()
                    && fields.iter().all(|f| matches!(f, ObjectField::Pair(k, _) if extract_int_key(k).is_some()));
                let expected_all_digit_keys = !expected_fields.is_empty()
                    && expected_fields.keys().all(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_digit()));
                if all_int_keys && expected_all_digit_keys {
                    let mut typed_fields = Vec::new();
                    for field in fields {
                        if let ObjectField::Pair(key_expr, val_expr) = field {
                            let n = extract_int_key(key_expr).unwrap();
                            let key_str = n.to_string();
                            let expected_val_ty = expected_fields.get(&key_str)
                                .cloned()
                                .unwrap_or_else(|| self.env.fresh_type_var());
                            let typed_val = self.check_expr(val_expr, &expected_val_ty)?;
                            typed_fields.push((key_str, typed_val));
                        }
                    }
                    let ty = Type::Object {
                        fields: expected_fields.clone(),
                        sealed: *sealed,
                        name: name.clone(),
                    };
                    return Ok(Some(TypedExpr::MakeObject {
                        fields: typed_fields,
                        spreads: Vec::new(),
                        computed_fields: Vec::new(),
                        order: Vec::new(),
                        spread_shadows: Vec::new(),
                        ty,
                        span,
                    }));
                }
                // Take over with directed field-by-field checking when it would actually change
                // the outcome — otherwise stay on the existing undirected inference path so plain
                // structural objects are unaffected. Cases that need directing:
                //   (1) a `StrLit` field — so a discriminant literal narrows to its singleton;
                //   (2) a `Map` field (possibly nested inside a further record field) — so an
                //       object literal in that field position key-widens to `{ String: T }`
                //       (a `LinMap`) instead of being inferred to its own fixed-record type;
                //   (3) THIS expected type is itself a sealed record, or a (nested) field is a
                //       sealed record(-array) — so the producer adopts the sealed element type and
                //       builds the same packed/sealed representation the consumer reads back at
                //       (Path-9C seal-propagation symmetry — see `expected_field_needs_directing`).
                if !*sealed
                    && !expected_fields.values().any(|t| {
                        expected_field_needs_directing(t) || self.mentions_shape_var(t) || matches!(t, Type::TypeVar(id) if self.is_numeric_tv(*id))
                    })
                {
                    return Ok(None);
                }
                // OMISSION GUARD (§5.9.1 soundness): the directed path only checks the fields the
                // literal actually carries — it would silently accept a literal that OMITS a
                // required field (one whose expected type does not admit `Null`). The undirected
                // inference + structural compatibility path catches that and reports the proper
                // "Expected type … got …" diagnostic, so DEFER to it whenever a required field is
                // absent. (Extending directing to sealed records — every plain all-scalar named
                // record is sealed — made this reachable for shapes like `Point = {x,y}` that
                // previously always deferred; without the guard, `val p: Point = { x: 1 }` would
                // wrongly type-check. A missing field whose type INCLUDES `Null` stays directed:
                // that is a permitted omission and the result type is unchanged from inference.)
                let present: std::collections::HashSet<&str> = fields
                    .iter()
                    .filter_map(|f| match f {
                        ObjectField::Pair(Expr::StringLit(k, _), _) => Some(k.as_str()),
                        _ => None,
                    })
                    .collect();
                // A non-string-literal key (mixed-key literal) is not directed: fall back to the
                // undirected path rather than raising the record-key error from the directed one.
                if fields.iter().any(|f| matches!(f, ObjectField::Pair(k, _) if !matches!(k, Expr::StringLit(..)))) {
                    return Ok(None);
                }
                let omits_required = expected_fields.iter().any(|(k, ft)| {
                    !present.contains(k.as_str())
                        && !crate::compat::is_compatible(&Type::Null, ft)
                });
                if omits_required {
                    return Ok(None);
                }
                // An `Error` literal is built packed, as it was before its tag became the literal
                // `"error"` (ADR-030): the undirected path it used to take sealed it, and every
                // `Error` consumer already reads a packed or boxed record by its runtime tag.
                let error_literal = !*sealed && *expected == crate::resolve::error_type();
                Ok(Some(self.check_object_fields(fields, expected_fields, *sealed || error_literal, span)?))
            }
            // An object literal checked against a typed index-signature map `{ K: V }`
            // (ADR-026 + numeric-key extension): each literal value must be `V`; the result is
            // typed `Map{K,V}` and lowered into a `LinMap`. The empty `{}` literal is the common
            // case (`var m: { String: T } = {}`), which produces an empty hashed map of the right
            // type — this is how `{}` infers a map from its assignment-target / return-type context.
            Type::Map { key: map_key_ty, value: val_ty, .. } => {
                let mut typed_fields = Vec::new();
                let mut computed_fields: Vec<(TypedExpr, TypedExpr)> = Vec::new();
                let mut spreads: Vec<TypedExpr> = Vec::new();
                // Source order of the entries (ADR-027): later entries override earlier ones.
                let mut order: Vec<ObjEntry> = Vec::new();
                if map_key_ty.is_integer() {
                    // Integer-keyed map: each key is an integer literal (static, stored as its
                    // decimal string) or a computed `[expr]` key checked against the key type
                    // (inserted at runtime via `lin_map_set_int`). Spreads must be maps of the
                    // same type.
                    for field in fields {
                        match field {
                            ObjectField::Pair(key_expr, val_expr) => {
                                if let Some(key_int) = extract_int_key(key_expr) {
                                    // A suffixed key, and one above `i64::MAX`, holds its type's bits.
                                    let fits = if matches!(key_expr, Expr::IntLit(_, Some(_), _)) {
                                        check_suffixed_int_literal_fits
                                    } else {
                                        check_int_literal_fits
                                    };
                                    fits(key_int, map_key_ty, key_expr.span()).map_err(|_| {
                                        Diagnostic::error(
                                            key_expr.span(),
                                            format!("integer key {key_int} is out of range for this map's key type `{map_key_ty}`"),
                                        )
                                    })?;
                                    let typed_val = self.check_expr(val_expr, val_ty)?;
                                    order.push(ObjEntry::Field(typed_fields.len()));
                                    typed_fields.push((key_int.to_string(), typed_val));
                                } else if let Some(inner_key) = extract_computed_key(key_expr) {
                                    let typed_key = self.check_expr(inner_key, map_key_ty)?;
                                    let typed_val = self.check_expr(val_expr, val_ty)?;
                                    order.push(ObjEntry::Computed(computed_fields.len()));
                                    computed_fields.push((typed_key, typed_val));
                                } else if let Expr::StringLit(key, key_span) = key_expr {
                                    return Err(Diagnostic::error(
                                        *key_span,
                                        format!(
                                            "string key \"{key}\" in an integer-keyed map `{expected}` \
                                             — keys must be integers"
                                        ),
                                    ));
                                } else {
                                    return Ok(None);
                                }
                            }
                            ObjectField::Spread(expr) => {
                                let typed_spread = self.check_map_spread(expr, map_key_ty, val_ty)?;
                                order.push(ObjEntry::Spread(spreads.len()));
                                spreads.push(typed_spread);
                            }
                        }
                    }
                } else {
                    for field in fields {
                        match field {
                            ObjectField::Pair(Expr::StringLit(key, _), val_expr) => {
                                let typed_val = self.check_expr(val_expr, val_ty)?;
                                order.push(ObjEntry::Field(typed_fields.len()));
                                typed_fields.push((key.clone(), typed_val));
                            }
                            ObjectField::Pair(key_expr, val_expr) => {
                                // Computed key `[expr]`: extract the inner expression and type-check
                                // it against the map's key type. Value is checked against V.
                                let inner_key = extract_computed_key(key_expr).unwrap_or(key_expr);
                                let typed_key = self.check_expr(inner_key, map_key_ty)?;
                                let typed_val = self.check_expr(val_expr, val_ty)?;
                                order.push(ObjEntry::Computed(computed_fields.len()));
                                computed_fields.push((typed_key, typed_val));
                            }
                            ObjectField::Spread(expr) => {
                                let typed_spread = self.check_map_spread(expr, map_key_ty, val_ty)?;
                                order.push(ObjEntry::Spread(spreads.len()));
                                spreads.push(typed_spread);
                            }
                        }
                    }
                }
                Ok(Some(TypedExpr::MakeObject {
                    fields: typed_fields,
                    spreads,
                    computed_fields,
                    order,
                    spread_shadows: Vec::new(),
                    ty: Type::Map { key: map_key_ty.clone(), value: val_ty.clone(), name: None },
                    span,
                }))
            }
            Type::Union(variants) => {
                let members = self.literal_target_members(variants);
                let maps: Vec<Type> = members.iter().flatten().filter(|m| matches!(m, Type::Map { .. })).cloned().collect();
                let records: Vec<&Type> = members.iter().flatten().filter(|m| matches!(m, Type::Object { .. })).collect();
                // A literal with a non-string key (`{ 1: "a" }`), a computed key or a spread can only
                // be a map here.
                let has_non_string_key = fields.iter().any(|f| {
                    matches!(f, ObjectField::Pair(k, _) if !matches!(k, Expr::StringLit(..)))
                });
                if has_non_string_key {
                    return match maps.as_slice() {
                        [map] => self.check_object_against(fields, map, span),
                        _ => Ok(None),
                    };
                }
                if has_spread {
                    return match (maps.as_slice(), records.is_empty()) {
                        ([map], true) => self.check_object_against(fields, map, span),
                        _ => Ok(None),
                    };
                }
                // `None` when some member (`AnyVal`, a type parameter) may take the literal as it is.
                if let Some(members) = &members {
                    // Nested unions and aliases of unions are spelled out, so that every record
                    // is selected by the same rules.
                    let nested = variants.iter().any(|v| match v {
                        Type::Union(_) => true,
                        Type::Named(n) => matches!(self.expand_alias_record(n), Some(Type::Union(_))),
                        _ => false,
                    });
                    if nested {
                        return self.check_object_against(fields, &Type::Union(members.clone()), span);
                    }
                    match (maps.as_slice(), records.as_slice()) {
                        ([map], []) => return self.check_object_against(fields, map, span),
                        // Directed against the record itself, so that nested record fields are
                        // built in its representation.
                        ([], [record @ Type::Object { sealed: true, .. }]) if Type::sealed_fields(record).is_some() => {
                            return self.check_object_against(fields, record, span);
                        }
                        _ => {}
                    }
                }
                if maps.is_empty() {
                    return self.check_object_against_records(fields, expected, variants, span);
                }
                // A record which the literal could be keeps it, as long as its fields check.
                if records.iter().any(|record| Self::literal_could_be(fields, record)) {
                    let snapshot = self.checker_state_snapshot();
                    let error = match self.check_object_against_records(fields, expected, variants, span) {
                        Ok(typed) => return Ok(typed),
                        Err(error) => error,
                    };
                    self.restore_checker_state(snapshot);
                    return match self.check_object_against_maps(fields, &maps, span) {
                        Ok(Some(typed)) => Ok(Some(typed)),
                        _ => Err(error),
                    };
                }
                self.check_object_against_maps(fields, &maps, span)
            }
            _ => Ok(None),
        }
    }

    /// The members of a union an object literal may be checked against, with nested unions and
    /// aliases spelled out. `None` when a member is dynamic or not yet known.
    fn literal_target_members(&self, variants: &[Type]) -> Option<Vec<Type>> {
        let mut members = Vec::new();
        let mut pending: Vec<Type> = variants.iter().rev().cloned().collect();
        let mut expanded = std::collections::HashSet::new();
        while let Some(member) = pending.pop() {
            match member {
                Type::Union(inner) => pending.extend(inner.into_iter().rev()),
                Type::Named(n) => {
                    if expanded.insert(n.clone()) {
                        match self.expand_alias_record(&n)? {
                            Type::Named(body) if body == n => return None,
                            body => pending.push(body),
                        }
                    }
                }
                Type::TypeVar(_) => return None,
                other => members.push(other),
            }
        }
        Some(members)
    }

    /// Whether `record`'s required fields are all written in the literal and no literal tag
    /// contradicts it.
    fn literal_could_be(fields: &[ObjectField], record: &Type) -> bool {
        let written = |key: &str| {
            fields.iter().find_map(|f| match f {
                ObjectField::Pair(Expr::StringLit(k, _), v) if k == key => Some(Written::of(v)),
                _ => None,
            })
        };
        Self::record_admits(record, written, true)
    }

    /// Whether `record` can hold a literal seen to have `written` under each key. `complete` says
    /// the literal has no other keys.
    fn record_admits(record: &Type, written: impl Fn(&str) -> Option<Written>, complete: bool) -> bool {
        let Type::Object { fields: declared, .. } = record else { return false };
        declared.iter().all(|(key, ty)| match (written(key), ty) {
            (None, ty) => !complete || crate::compat::is_compatible(&Type::Null, ty),
            (Some(Written::Str(got)), Type::StrLit(want)) => got == *want,
            (Some(Written::Int(got)), Type::IntLit(want)) => got == *want,
            _ => true,
        })
    }

    /// Collect what a literal with spreads is seen to hold, without typing anything: its keys, its
    /// literal values, and the fields of the spreads in `typed` (by position). False where it may
    /// hold keys that were not seen.
    fn seen_fields(
        &self,
        fields: &[ObjectField],
        typed: &[Option<TypedExpr>],
        seen: &mut std::collections::HashMap<String, Written>,
    ) -> bool {
        let mut complete = true;
        let mut spread = 0;
        for field in fields {
            match field {
                ObjectField::Pair(Expr::StringLit(key, _), value) => {
                    seen.insert(key.clone(), Written::of(value));
                }
                ObjectField::Pair(..) => complete = false,
                ObjectField::Spread(Expr::Object(inner, ..)) => {
                    complete &= self.seen_fields(inner, &[], seen);
                    spread += 1;
                }
                ObjectField::Spread(_) => {
                    let ty = typed.get(spread).and_then(Option::as_ref).and_then(|t| Some(self.spread_source_ty(t)));
                    match ty {
                        Some(Type::Object { fields: held, .. }) => {
                            for (key, ty) in held {
                                seen.insert(key, Written::of_type(&ty));
                            }
                        }
                        _ => complete = false,
                    }
                    spread += 1;
                }
            }
        }
        complete
    }

    /// Type the spreads that no value written before them could change, by spread position.
    fn type_leading_spreads(&mut self, fields: &[ObjectField]) -> Result<Vec<Option<TypedExpr>>, Diagnostic> {
        fn inert(expr: &Expr) -> bool {
            match expr {
                Expr::StringLit(..) | Expr::IntLit(..) | Expr::FloatLit(..) | Expr::BoolLit(..)
                | Expr::NullLit(..) | Expr::Ident(..) => true,
                Expr::Object(fields, ..) => fields.iter().all(|f| matches!(f, ObjectField::Pair(_, v) if inert(v))),
                _ => false,
            }
        }
        let mut typed = Vec::new();
        let saved_tail = self.in_tail_position;
        self.in_tail_position = false;
        for field in fields {
            match field {
                ObjectField::Pair(_, value) if !inert(value) => break,
                ObjectField::Pair(..) => {}
                ObjectField::Spread(expr @ Expr::Object(..)) => {
                    if !inert(expr) {
                        break;
                    }
                    typed.push(None);
                }
                ObjectField::Spread(expr) => typed.push(Some(self.infer_spread_source(expr)?)),
            }
        }
        self.in_tail_position = saved_tail;
        Ok(typed)
    }

    /// The literal as the one map of `maps` it checks against. With several that take it, or none
    /// of several, the first one's error or plain inference decides.
    fn check_object_against_maps(
        &mut self,
        fields: &[ObjectField],
        maps: &[Type],
        span: Span,
    ) -> Result<Option<TypedExpr>, Diagnostic> {
        if let [map] = maps {
            return self.check_object_against(fields, map, span);
        }
        let mut fitting = Vec::new();
        let mut first_error = None;
        for map in maps {
            let snapshot = self.checker_state_snapshot();
            match self.check_object_against(fields, map, span) {
                Ok(_) => fitting.push(map),
                Err(error) => first_error = first_error.or(Some(error)),
            }
            self.restore_checker_state(snapshot);
        }
        match (fitting.as_slice(), first_error) {
            ([map], _) => self.check_object_against(fields, map, span),
            ([], Some(error)) => Err(error),
            _ => Ok(None),
        }
    }

    /// An object literal against the record members of a union.
    fn check_object_against_records(
        &mut self,
        fields: &[ObjectField],
        expected: &Type,
        variants: &[Type],
        span: Span,
    ) -> Result<Option<TypedExpr>, Diagnostic> {
                // Discriminant selection: find the variant whose literal-typed field matches a
                // matching literal field in the object. Only consider variants that have a
                // discriminant (a StrLit field) — these are the tagged-union cases.
                // A variant declared after the union that holds it is still a name here.
                let bodies: Vec<Type> = variants
                    .iter()
                    .map(|v| match v {
                        Type::Named(n) => self.expand_alias_record(n).unwrap_or_else(|| v.clone()),
                        other => other.clone(),
                    })
                    .collect();
                let literal_variants: Vec<&IndexMap<String, Type>> = bodies
                    .iter()
                    .filter_map(|v| match v {
                        Type::Object { fields: f, .. } if f.values().any(is_literal_tag) => Some(&**f),
                        _ => None,
                    })
                    .collect();
                let field_expr = |key: &str| {
                    fields.iter().find_map(|f| match f {
                        ObjectField::Pair(Expr::StringLit(k, _), v) if k == key => Some(v),
                        _ => None,
                    })
                };
                // Pick the first variant all of whose literal tags are matched by the literal.
                let chosen = literal_variants.iter().find(|vf| {
                    vf.iter().all(|(k, t)| match t {
                        Type::StrLit(want) => matches!(field_expr(k), Some(Expr::StringLit(got, _)) if got == want),
                        Type::IntLit(want) => field_expr(k).and_then(extract_int_key) == Some(*want),
                        _ => true,
                    })
                });
                // The union also has a record member without a literal tag (an untagged `T` in
                // `T | Error`), which the literal may be.
                let has_untagged_record = variants.iter().any(|v| {
                    let resolved = match v {
                        Type::Named(n) => self.expand_alias_record(n),
                        other => Some(other.clone()),
                    };
                    matches!(resolved, Some(Type::Object { ref fields, .. })
                        if !fields.values().any(is_literal_tag))
                });
                // A tag written as something other than a literal (a `val` of the tag's type) may
                // name a tagged member, so the untagged one is not assumed.
                let computed_tag = literal_variants.iter().flat_map(|vf| vf.iter()).any(|(k, t)| {
                    is_literal_tag(t)
                        && field_expr(k).is_some_and(|e| {
                            !matches!(e, Expr::StringLit(..)) && extract_int_key(e).is_none()
                        })
                });
                if chosen.is_none() && has_untagged_record && computed_tag {
                    return Ok(None);
                }
                if chosen.is_none() && (literal_variants.is_empty() || has_untagged_record) {
                    // No discriminant variant matches. Try structural matching against the others: check
                    // the object literal
                    // against each Object variant whose required (non-nullable) fields are all
                    // present in the literal. Pick the first compatible variant so field values
                    // are directed against the variant's expected types rather than inferred
                    // bottom-up (which degrades types from surrounding pattern-narrowing context).
                    // Named aliases are resolved one level so `type TimetableLeg = Leg & {…}`
                    // (stored as Object after intersection expansion) is reachable.
                    // Returns Ok(None) when no variant matches, falling back to plain inference.
                    let lit_keys: std::collections::HashSet<&str> = fields
                        .iter()
                        .filter_map(|f| match f {
                            ObjectField::Pair(Expr::StringLit(k, _), _) => Some(k.as_str()),
                            _ => None,
                        })
                        .collect();
                    // Resolve each variant to its Object form (expanding a Named alias once).
                    let resolved_variants: Vec<(crate::types::Fields, bool)> = variants
                        .iter()
                        .filter(|v| !matches!(v, Type::Object { fields: f, .. }
                            if f.values().any(is_literal_tag)))
                        .filter_map(|v| {
                            let resolved = match v {
                                Type::Named(n) => {
                                    self.env.lookup_type(n)
                                        .filter(|d| d.params.is_empty())
                                        .map(|d| d.body.clone())
                                        .unwrap_or_else(|| v.clone())
                                }
                                other => other.clone(),
                            };
                            match resolved {
                                Type::Object { fields: f, sealed, .. } => Some((f, sealed)),
                                _ => None,
                            }
                        })
                        .collect();
                    let structural_candidates: Vec<&(crate::types::Fields, bool)> =
                        resolved_variants
                            .iter()
                            .filter(|(f, _)| {
                                // All required (non-nullable) fields of the variant must be present.
                                f.iter().all(|(k, ft)| {
                                    lit_keys.contains(k.as_str())
                                        || crate::compat::is_compatible(&Type::Null, ft)
                                })
                            })
                            .collect();
                    // Unique match: direct against that variant. Several: against what they declare
                    // between them. None: defer to plain inference.
                    if structural_candidates.len() > 1 {
                        self.literal_trial_depth += 1;
                        let typed = self
                            .shared_literal_fields(fields, &structural_candidates)
                            .map(|shared| {
                                // A literal only one record can be is checked as that record.
                                let mut agreeing = structural_candidates.iter().filter(|(record, _)| {
                                    shared.iter().all(|(key, ty)| record.get(key).is_none_or(|want| want == ty))
                                });
                                match (agreeing.next(), agreeing.next()) {
                                    (Some((record, sealed)), None) => {
                                        self.check_object_fields(fields, record, *sealed, span)
                                    }
                                    _ => self.check_object_fields(fields, &shared, false, span),
                                }
                            })
                            .transpose();
                        self.literal_trial_depth -= 1;
                        if self.literal_trial_depth == 0 {
                            self.literal_trials.clear();
                        }
                        return typed;
                    }
                    if structural_candidates.len() == 1 {
                        let (vf, sealed) = structural_candidates[0];
                        return Ok(Some(self.check_object_fields(fields, vf, *sealed, span)?));
                    }
                    return Ok(None);
                }
                match chosen {
                    // A union variant selected by its discriminant is a named record variant; the
                    // chosen field map came from a `Type::Object` variant whose seal flag is not
                    // threaded through `literal_variants` (it only kept the field maps). These
                    // tagged-union variants are not packed as sealed scalar arrays, so directing
                    // them UNSEALED preserves existing behaviour (the discriminant still narrows).
                    Some(vf) => {
                        // A recursive union that holds its records by pointer takes a literal spelling one
                        // of them, keys in order, as that record.
                        let record = expected.is_boxed_record_union()
                            && Type::is_record_union_member(vf)
                            && fields.len() == vf.len()
                            && fields.iter().zip(vf.keys()).all(|(f, key)| {
                                matches!(f, ObjectField::Pair(Expr::StringLit(name, _), _) if name == key)
                            });
                        let mut typed = self.check_object_fields(fields, vf, record, span)?;
                        // Typed as the member itself, so the record has that member's layout and no
                        // read of it has to convert it.
                        if record {
                            let member = bodies.iter().find(|m| {
                                matches!(m, Type::Object { fields: f, .. } if std::ptr::eq(&**f, *vf))
                            });
                            if let (Some(Type::Object { fields: f, name, .. }), TypedExpr::MakeObject { ty, .. }) = (member, &mut typed) {
                                *ty = Type::Object { fields: f.clone(), sealed: true, name: name.clone() };
                            }
                        }
                        Ok(Some(typed))
                    }
                    None => {
                        // An integer tag written as something other than a literal (a `val` of the
                        // tag's type) is judged by the compatibility check.
                        let computed_int_tag = literal_variants.iter().flat_map(|vf| vf.iter()).any(|(k, t)| {
                            matches!(t, Type::IntLit(_)) && field_expr(k).is_some_and(|e| extract_int_key(e).is_none())
                        });
                        if computed_int_tag {
                            return Ok(None);
                        }
                        // No variant matched: report the valid discriminant tags.
                        let mut tags = Vec::new();
                        for vf in &literal_variants {
                            for t in vf.values().filter(|t| is_literal_tag(t)) {
                                tags.push(t.to_string());
                            }
                        }
                        tags.sort();
                        tags.dedup();
                        Err(Diagnostic::error(
                            span,
                            format!(
                                "Object does not match any variant of {}; expected a discriminant tag in [{}]",
                                expected,
                                tags.join(", ")
                            ),
                        ))
                    }
                }
    }

    /// What each key of a literal is declared as, where several records of a union could be what it
    /// is: any of them may be what it is later taken for, so each may write what it declares. A
    /// record that declares a type some value of the literal is not of is none of them. `None` when
    /// no record is left.
    fn shared_literal_fields(
        &mut self,
        fields: &[ObjectField],
        records: &[&(crate::types::Fields, bool)],
    ) -> Option<IndexMap<String, Type>> {
        let values: Vec<(&String, &Expr)> = fields
            .iter()
            .filter_map(|f| match f {
                ObjectField::Pair(Expr::StringLit(k, _), v) => Some((k, v)),
                _ => None,
            })
            .collect();
        let mut shared: IndexMap<String, Vec<Type>> = IndexMap::new();
        for (record, _) in records {
            let fits = values.iter().all(|(key, value)| {
                let Some(want) = record.get(*key) else { return true };
                // Where every record declares the same type for a value of this kind there is nothing
                // to choose between, and a nested literal is not checked once per record.
                let held = types_that_hold(value, want);
                if records.iter().all(|(other, _)| other.get(*key).is_some_and(|w| types_that_hold(value, w) == held)) {
                    return true;
                }
                let snapshot = self.checker_state_snapshot();
                let fits = self.check_field_value(value, want).is_ok_and(|typed| self.types_compatible(&typed.ty(), want));
                self.restore_checker_state(snapshot);
                fits
            });
            if !fits {
                continue;
            }
            for (key, _) in &values {
                let Some(want) = record.get(*key) else { continue };
                let types = shared.entry((*key).clone()).or_default();
                if !types.contains(want) {
                    types.push(want.clone());
                }
            }
        }
        let mut shared: IndexMap<String, Type> =
            shared.into_iter().map(|(key, types)| (key, Type::flatten_union(types))).collect();
        // A literal typed by several records at once must still be one of them: one that holds every
        // type the others add, whose types it then takes.
        let members = |ty: &Type| match ty {
            Type::Union(members) => members.clone(),
            other => vec![other.clone()],
        };
        let (record, _) = records.iter().find(|(record, _)| {
            shared.iter().all(|(key, ty)| {
                record.get(key).is_none_or(|want| {
                    let declared = members(want);
                    members(ty).iter().all(|member| {
                        declared.contains(member)
                            || matches!(member, Type::StrLit(_) | Type::IntLit(_))
                                && declared.iter().any(|d| self.types_compatible(member, d))
                    })
                })
            })
        })?;
        for (key, ty) in &mut shared {
            if let Some(want) = record.get(key) {
                *ty = want.clone();
            }
        }
        (!shared.is_empty()).then_some(shared)
    }

    /// `check_expr`, done once per type for a value made of literals alone, which checks the same
    /// every time and leaves nothing behind in the checker.
    fn check_field_value(&mut self, value: &Expr, want: &Type) -> Result<TypedExpr, Diagnostic> {
        let container = matches!(value, Expr::Object(..) | Expr::Array(..));
        if self.literal_trial_depth == 0 || !container || !is_literal_data(value) {
            return self.check_expr(value, want);
        }
        let at = value.span();
        let key = (at.file_id, at.start, at.end, want.to_string());
        if let Some(checked) = self.literal_trials.get(&key) {
            return checked.clone();
        }
        let checked = self.check_expr(value, want);
        self.literal_trials.insert(key, checked.clone());
        checked
    }

    /// The value written for a record field declared as `want`, and the type the literal records
    /// for that field. `sealed` says the literal is being built as a packed record.
    fn check_record_field(&mut self, value: &Expr, want: &Type, sealed: bool) -> Result<(TypedExpr, Type), Diagnostic> {
        let typed_val = self.check_field_value(value, want)?;
        // When building a SEALED record and the expected field type is a sum-type union
        // (which maps to a single *SumNode pointer at runtime), record the EXPECTED type
        // rather than the value's narrowed variant type. Without this, checking
        // `{ "node": { "kind": "num", "value": 42 } }` against `{ "node": Expr, "pos": Int32 }`
        // would record `node: unsealed_variant_obj` (the matched variant type), which
        // `is_sealed_heap_field()` rejects — preventing the outer Cursor from being sealed.
        // Using the expected sum type is sound: the value is compatible with it (the
        // check above already enforced that), and codegen's `sealed_construct` emits a
        // `compile_ir_coerce(val, from=variant_obj, to=Expr)` → `sumnode_project_from_boxed`
        // to project the variant into the correct *SumNode layout.
        // Also use the expected field type when building a sealed literal (`sealed=true`)
        // and the expected field type is a sealed heap pointer (e.g. `Tree|Null` or a
        // nested sealed record): the inferred value type may be narrower (e.g. `Null`
        // for a null literal, or an unsealed object for a record literal) but the field
        // slot IS a heap pointer and must be recorded as such so `all_fields_sealed`
        // below can confirm the parent record is sealable. Without this, a `Null` literal
        // for a `Tree|Null` field produces `field_ty = Null` → `all_fields_sealed = false`
        // → the parent record is not sealed, triggering an unnecessary map allocation.
        let use_want = !self.mentions_shape_var(want)
            && self.types_compatible(&typed_val.ty(), want)
            && (Type::sum_type_or_null(want)
                // Stage 7 / D2: a TAGGED slot (`Int32 | Null`, `AnyVal`, a function, ...) is a
                // 16-byte `TaggedVal` in the expected layout, so the literal records the
                // EXPECTED field type too: a `true` for a `Boolean | Null` field must not make
                // the literal a `{ Boolean }` struct, whose layout differs from the declared one.
                || (sealed && (want.is_sealed_heap_field() || want.is_sealed_tagged_field()))
                // A literal's field is of the type declared for it, not of the value it starts with:
                // a `"c"` for a `String | Null` field must not refuse a later `null`.
                || matches!(want, Type::Union(_))
                // A function typed otherwise is converted where it enters the field.
                || typed_otherwise_as_function(&typed_val.ty(), want));
        let field_ty = if use_want { want.clone() } else { typed_val.ty() };
        Ok((typed_val, field_ty))
    }

    /// Check each object-literal field against the matching expected field type, narrowing
    /// literal-typed fields. The resulting object type uses the expected field types where a
    /// field is present (preserving `StrLit` singletons), so the whole object is assignable to
    /// the expected (object or selected union variant) type.
    fn check_object_fields(
        &mut self,
        fields: &[ObjectField],
        expected_fields: &IndexMap<String, Type>,
        sealed: bool,
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        let mut typed_fields = Vec::new();
        let mut obj_type = IndexMap::new();
        // An object LITERAL is never itself a tail call, and none of its field values are in
        // tail position — even when the literal is the tail expression of a function (an
        // `if`/`match` branch value). A self-recursive call in a field (`{ left: chain(n-1) }`,
        // the canonical recursive-constructor shape) would otherwise inherit the enclosing tail
        // flag and be mis-marked a tail call → codegen's TCO transform would loop it back,
        // DISCARDING the surrounding node construction (the recursive child never materializes).
        // Clear the flag for the field values and restore it after.
        let saved_tail = self.in_tail_position;
        self.in_tail_position = false;
        for field in fields {
            if let ObjectField::Pair(key_expr, val_expr) = field {
                if !matches!(key_expr, Expr::StringLit(..)) {
                    return Err(unsupported_record_key(key_expr));
                }
                if let Expr::StringLit(key, _) = key_expr {
                    let (typed_val, field_ty) = match expected_fields.get(key) {
                        Some(ft) => self.check_record_field(val_expr, ft, sealed)?,
                        None => {
                            let typed_val = self.infer_expr(val_expr)?;
                            let ty = typed_val.ty();
                            (typed_val, ty)
                        }
                    };
                    obj_type.insert(key.clone(), field_ty);
                    typed_fields.push((key.clone(), typed_val));
                }
            }
        }
        self.in_tail_position = saved_tail;
        if sealed
            && Type::sealable_record_fields(expected_fields)
            && !expected_fields.values().any(|t| self.mentions_shape_var(t))
            && obj_type.keys().all(|k| expected_fields.contains_key(k.as_str()))
        {
            for (key, ft) in expected_fields {
                if !obj_type.contains_key(key.as_str()) && crate::compat::is_compatible(&Type::Null, ft) {
                    let null = TypedExpr::NullLit(span);
                    let value = TypedExpr::Coerce { expr: Box::new(null), from: Type::Null, to: ft.clone(), span };
                    obj_type.insert(key.clone(), ft.clone());
                    typed_fields.push((key.clone(), value));
                }
            }
        }
        // Carry the EXPECTED type's seal flag onto the refined literal's own type (Path-9C) — but
        // ONLY when every field is sealed-eligible. This is the producer/consumer SEAL SYMMETRY fix:
        // recording the literal SEALED makes the PRODUCER build the same packed representation the
        // CONSUMER reads back at, keeping the two sides' repr classification (and codegen layout) in
        // agreement. `is_sealed_field` is the canonical sealed-record gate (scalar + Bool + String +
        // Array + Map + nested sealed record + sum-type pointer). Sealed-ARRAY eligibility
        // (`is_sealed_array_field_packable`) is a stricter sub-gate: only fields whose type allows
        // a packed sealed-array element (not sum-type pointers yet — pack_named_payload_impl lacks
        // NKIND_SUMNODE support). The sealed flag on the LITERAL drives whether the standalone record
        // is a packed struct; the sealed-ARRAY gate is checked separately by `sealed_array_elem` when
        // the record type appears as an array element. Keeping both gates in sync:
        //   - A record with only sealed-array-packable fields → sealed literal AND sealed array elem.
        //   - A record with a sum-type pointer field (e.g. Cursor{node:Ast, pos:Int32}) → sealed
        //     literal (no map alloc, field reads are const-offset), but Cursor[] stays a boxed array
        //     (sealed_array_elem returns None). No pack_named_payload_impl NKIND_SUMNODE path taken.
        // `Type` equality/subtyping ignores the seal flag, so this is representation-only and never
        // changes assignability. A field directed only because of a nested `StrLit`/`Map` (the outer
        // literal itself unsealed) keeps the historical UNSEALED result.
        //
        // Two-gate rule for auto-seal:
        //   (A) ALL fields pass `is_sealed_field()` — the necessary condition.
        //   (B) EITHER `sealed=true` was passed by the caller (the expected type was already
        //       sealed, so the producer/consumer repr is already coordinated) OR at least one
        //       field is `sum_type_eligible` (a SumNode-pointer field like Cursor.node — the new
        //       capability this PR adds, not covered by the old packability gate).
        //
        // Gate B guards against spurious auto-sealing of types like Journey/Trip/TimetableLeg
        // (whose fields are Array/String/Int32, all passing gate A) that the CONSUMER reads as
        // boxed TAG_MAP. If the consumer path was built without `sealed=true` on the expected
        // type, it never set up packed-struct readers, so a sealed producer would mismatch →
        // segfault. The SumNode exemption is safe: SumNode-pointer records are always consumed
        // via the sealed-record path (codegen checks `is_sum_type` and routes to SumNode reads),
        // so no consumer/producer repr mismatch arises.
        let all_fields_sealed =
            !obj_type.is_empty() && Type::sealable_record_fields(&obj_type);
        let has_sum_field = obj_type.values().any(|t| Type::sum_type_eligible(t));
        // A self-recursive child field (`next: Node | Null`, a `Named` alias) is accepted by
        // `is_sealed_field` eagerly, on the promise that the named record is itself sealed. When the
        // EXPECTED record is not sealable as a whole (e.g. a sibling `label: String | Null`), the
        // consumer reads it as a boxed record, so a packed literal here would carry a boxed/raw child
        // where its `*sealed` child pointer belongs (#181). Keep such a literal boxed.
        let named_child = |t: &Type| match t {
            Type::Named(_) => true,
            Type::Union(ms) => ms.iter().any(|m| matches!(m, Type::Named(_)))
                && ms.iter().all(|m| matches!(m, Type::Named(_) | Type::Null)),
            _ => false,
        };
        let expected_sealable = Type::sealable_record_fields(expected_fields);
        let unsealable_named_child = !expected_sealable && obj_type.values().any(|t| named_child(t));
        // A declared record with no packed form (a recursive field) is held as a boxed record. Its literal is
        // typed as declared, never by its values: a packed layout of its own would be converted, so copied,
        // at every read as the declared type.
        let declared_is_boxed = sealed && !expected_sealable && !expected_fields.values().any(|t| self.mentions_shape_var(t));
        let ty = if declared_is_boxed {
            Type::sealed_object(expected_fields.iter()
                .filter(|(k, _)| obj_type.contains_key(k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .chain(obj_type.iter()
                    .filter(|(k, _)| !expected_fields.contains_key(k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone())))
                .collect())
        } else if all_fields_sealed && (sealed || has_sum_field) && !unsealable_named_child {
            // Use the EXPECTED field order for the sealed struct descriptor, not the literal's
            // field order. The sealed struct's byte layout is determined by the type's field order,
            // and the consumer (field reads, function return coerces) uses the declared type's
            // order. A literal like `{ "departureTime": x, "legs": y }` checked against
            // `Journey = { "legs": Leg[], "departureTime": Int32 }` must produce a struct with
            // `legs` at the first slot (matching Journey's declared order), not `departureTime`.
            // Without this, the producer writes `departureTime` at offset 24 but the consumer
            // reads `legs` (a pointer) from offset 24 → mis-read → crash.
            let ordered: IndexMap<String, Type> = expected_fields.keys()
                .filter_map(|k| obj_type.get(k).map(|v| (k.clone(), v.clone())))
                .chain(obj_type.iter()
                    .filter(|(k, _)| !expected_fields.contains_key(k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone())))
                .collect();
            Type::sealed_object(ordered)
        } else {
            Type::object(obj_type)
        };
        Ok(TypedExpr::MakeObject { fields: typed_fields, spreads: Vec::new(), computed_fields: Vec::new(), order: Vec::new(), spread_shadows: Vec::new(), ty, span })
    }

    pub(crate) fn infer_array(&mut self, elements: &[ArrayElement], span: Span) -> Result<TypedExpr, Diagnostic> {
        self.infer_array_with(elements, span, None)
    }

    /// As `infer_array`, but a record literal element is checked against `literal_as` (the declared
    /// record of an inline record parameter) while the other elements keep the type they have.
    pub(crate) fn infer_array_with(&mut self, elements: &[ArrayElement], span: Span, literal_as: Option<&Type>) -> Result<TypedExpr, Diagnostic> {
        let mut typed_elements: Vec<TypedExpr> = Vec::new();
        let mut typed_spreads: Vec<(usize, TypedExpr)> = Vec::new();
        let mut elem_types: Vec<Type> = Vec::new();
        // `elem_types` index of each plain (non-spread) element, by plain-element position.
        let mut plain_slots: Vec<usize> = Vec::new();

        for elem in elements {
            match elem {
                ArrayElement::Expr(e) => {
                    self.reject_unpinned_generic_value(e, "an array element")?;
                    let te = match (literal_as, e) {
                        (Some(declared), Expr::Object(..)) => self.check_expr(e, declared)?,
                        _ => self.infer_expr(e)?,
                    };
                    plain_slots.push(elem_types.len());
                    elem_types.push(te.ty());
                    typed_elements.push(te);
                }
                ArrayElement::Spread(e) => {
                    let te = self.infer_expr(e)?;
                    let spread_ty = te.ty();
                    let inner_ty = match &spread_ty {
                        Type::Array(inner) => *inner.clone(),
                        _ => {
                            return Err(Diagnostic::error(
                                e.span(),
                                format!(
                                    "spread element must be an array, but got `{}`",
                                    spread_ty
                                ),
                            ));
                        }
                    };
                    elem_types.push(inner_ty);
                    // Record insertion position (number of plain elements before this spread).
                    typed_spreads.push((typed_elements.len(), te));
                }
            }
        }

        // Placement restriction (streams brief §8): a Stream may not live in an array element.
        for (te, elem) in typed_elements.iter().zip(elements.iter().filter(|e| matches!(e, ArrayElement::Expr(_)))) {
            if type_is_streamish(&te.ty()) {
                return Err(Diagnostic::error(
                    elem.span(),
                    "a Stream cannot be stored in an array element — keep it in a `val` binding \
                     (a Stream is an affine resource; v1 confines it to local bindings)",
                ));
            }
        }

        // `[[1], []]`: an empty-literal element infers as `Never[]`, which would union with the
        // sibling's `Int32[]` into `Int32[] | Never[]` and leave a generic consumer (`flatten`)
        // unable to infer its type parameter. Re-check each such element against the sibling's
        // concrete array type so the literal is the uniform `Int32[][]` (#196).
        let plain_exprs: Vec<&Expr> = elements
            .iter()
            .filter_map(|e| if let ArrayElement::Expr(x) = e { Some(x) } else { None })
            .collect();
        let sibling = typed_elements.iter().map(|t| t.ty()).find(|t| {
            matches!(t, Type::Array(inner) if !matches!(**inner, Type::Never) && !crate::compat::contains_free_type_var(inner))
        });
        if let Some(sibling) = sibling {
            for (i, te) in typed_elements.iter_mut().enumerate() {
                let is_empty_lit = matches!(plain_exprs.get(i), Some(Expr::Array(es, _, _)) if es.is_empty());
                if is_empty_lit && matches!(te.ty(), Type::Array(ref inner) if matches!(**inner, Type::Never)) {
                    if let Ok(t) = self.check_expr(plain_exprs[i], &sibling) {
                        elem_types[plain_slots[i]] = t.ty();
                        *te = t;
                    }
                }
            }
        }
        let ty = if elem_types.is_empty() {
            Type::Array(Box::new(Type::Never))
        } else {
            Type::Array(Box::new(unify_types(&elem_types)))
        };
        Ok(TypedExpr::MakeArray { elements: typed_elements, spreads: typed_spreads, ty, span })
    }

    pub(crate) fn infer_assign(&mut self, target: &str, value: &Expr, span: Span) -> Result<TypedExpr, Diagnostic> {
        let (var_scope_depth, info) = self.env.lookup_with_depth(target).ok_or_else(|| {
            Diagnostic::error(span, format!("Undefined variable '{}'", target))
        })?;
        if !info.mutable {
            return Err(Diagnostic::error(span, format!("Cannot assign to immutable binding '{}'", target)));
        }
        // If this binding is a flow-narrowing shadow (e.g. `var x: T|Null` narrowed to `T` inside
        // `if x != null`), the RHS must be checked against the DECLARED type, not the narrowed
        // type. The narrowing is also invalidated after the assignment so subsequent reads in the
        // same block see the declared type rather than the stale refinement.
        let is_narrowing_shadow = info.declared_ty.is_some();
        let proven = !info.proven.is_empty();
        let info_ty = info.ty.clone();
        let expected_ty = info.declared_ty.clone().unwrap_or_else(|| info.ty.clone());
        let slot = info.slot;
        let def_span = info.def_span;
        let is_mutable = info.mutable;
        // Register as a capture in every enclosing function where the variable is defined
        // in a strictly outer scope (same multi-level propagation as infer_ident).
        if var_scope_depth > 0 {
            for (i, &fn_entry_depth) in self.function_scope_depths.iter().enumerate().rev() {
                if var_scope_depth < fn_entry_depth {
                    if let Some(captures) = self.capture_stack.get_mut(i) {
                        captures.entry(slot).or_insert_with(|| Capture {
                            name: target.to_string(),
                            outer_slot: slot,
                            is_mutable,
                            ty: expected_ty.clone(),
                        });
                    }
                } else {
                    break;
                }
            }
        }
        let typed_value = self.check_declared(value, &expected_ty)?;
        self.span_type_map.push((span, expected_ty.to_string(), def_span));
        // The narrowing survives only when the stored value has the narrowed type's own
        // representation; otherwise the variable is back to its declared type from here on.
        let narrowed_ty = info_ty;
        if is_narrowing_shadow && !proven && self.assignment_keeps_narrowing(&typed_value.ty(), &narrowed_ty) {
        } else if is_narrowing_shadow {
            self.env.widen_slot(slot);
        } else {
            self.env.clear_narrowing(target);
        }
        self.note_assigned_in_frames(slot);
        // Reassigning `target` invalidates any active index-narrowing whose path mentions it —
        // whether as the root object (`target[..]`, `target["a"][k]`) or as a key (`m[target]`) —
        // since the path may denote a possibly-different value now.
        self.clear_index_narrowings_for(target);
        Ok(TypedExpr::LocalSet { slot, value: Box::new(typed_value), ty: expected_ty, span })
    }

    pub(crate) fn infer_index_assign(&mut self, object: &Expr, key: &Expr, value: &Expr, span: Span) -> Result<TypedExpr, Diagnostic> {
        self.refuse_copy_write(object, span)?;
        let typed_obj = self.infer_expr(object)?;
        let mut typed_key = self.infer_expr(key)?;
        // An integer-LITERAL key into a record whose fields are the closed integer-literal key set
        // (`type M = { 1 | 2: String }`, fields "1" and "2") names the field by its decimal string.
        if let (Type::Object { fields, .. }, TypedExpr::IntLit(n, _, kspan)) = (&self.written_out(typed_obj.ty()), &typed_key) {
            let name = n.to_string();
            if fields.contains_key(&name) {
                typed_key = TypedExpr::StringLit(name.clone(), Type::StrLit(name), *kspan);
            }
        }
        let obj_ty = self.written_out(crate::compat::declared_object_type(&typed_obj.ty()));
        // Only a nullable field of a RECORD parent (declared string-literal key) is rejected; map
        // and array element places keep their existing (vivifying / lenient) behaviour.
        let was_nullable = matches!(&obj_ty, Type::Union(vs) if vs.iter().any(|t| matches!(t, Type::Null)))
            && match &typed_obj {
                TypedExpr::Index { object: parent, key: pk, .. } => match (self.written_out(parent.ty()), pk.as_ref()) {
                    (Type::Object { fields, .. }, TypedExpr::StringLit(name, _, _)) => !fields.is_empty() && fields.contains_key(name),
                    _ => false,
                },
                _ => false,
            };
        // A nullable map/object slot reached via a (safe) nested index — e.g. `m[k]` typed
        // `Map | Null` from `outer[i]` — is still a writable map/object. Strip the `Null` so the
        // value is checked against the real slot value type (driving tuple/width coercion), rather
        // than falling into the lenient `Union => infer_expr` arm which loses the expected type and
        // mis-represents an array literal as `Int64[]` (the all-scalar-tuple-in-union-map bug).
        let obj_ty = match &obj_ty {
            Type::Union(vs) if vs.iter().any(|t| matches!(t, Type::Null)) => {
                let non_null: Vec<Type> = vs.iter().filter(|t| !matches!(t, Type::Null)).cloned().collect();
                match non_null.len() {
                    1 => non_null.into_iter().next().unwrap(),
                    _ => Type::Union(non_null),
                }
            }
            _ => obj_ty,
        };
        if matches!(obj_ty, Type::Array(_) | Type::FixedArray(_)) {
            self.check_array_index_key(&typed_key.ty(), key.span())?;
        }
        // A *record* has no vivification (spec §6.1: only absent map levels are created), so a
        // write through a possibly-null record has nowhere to go. Reject it and ask for narrowing.
        if was_nullable && matches!(obj_ty, Type::Object { .. }) {
            return Err(Diagnostic::error(
                span,
                format!(
                    "cannot assign through a possibly-null value of type `{} | Null`; narrow it first by binding it to a local (e.g. `val x = <place>`, then `if x != null then x[..] = ..`)",
                    obj_ty
                ),
            ));
        }
        // A sum-typed value (a union of tagged record variants) is one `*SumNode`. A field write through
        // a place still typed as the whole sum has no variant to write into and is rejected. Once a flow
        // test has narrowed an identifier place to ONE variant, a write to a payload field that variant
        // declares goes into the node itself (in place, shared like a record); the discriminant cannot be
        // written, since it would change the variant.
        let mut sum_write_ty: Option<Type> = None;
        let obj_ty = match object {
            Expr::Ident(name, _) if Type::sum_type_eligible(&obj_ty) => self
                .index_narrowings
                .iter()
                .rev()
                .find(|n| matches!(&n.path, PlacePath::Root(r) if r == name))
                .map(|n| n.ty.clone())
                .unwrap_or(obj_ty),
            _ => obj_ty,
        };
        {
            let declared_root_ty = match object {
                Expr::Ident(name, _) => self.env.lookup(name).map(|i| i.declared_ty.clone().unwrap_or_else(|| i.ty.clone())),
                _ => None,
            };
            let as_sum = |t: &Type| {
                let t = self.resolve_named_body(t).unwrap_or_else(|| t.clone());
                let t = t.without_null().unwrap_or(t);
                Type::sum_type_eligible(&t).then_some(t)
            };
            let declared_sum = declared_root_ty.as_ref().and_then(as_sum);
            if as_sum(&obj_ty).is_some() || declared_sum.is_some() {
                let narrowed_key = match (&obj_ty, &typed_key) {
                    (Type::Object { fields, .. }, TypedExpr::StringLit(k, _, _)) if fields.contains_key(k) => Some(k.clone()),
                    _ => None,
                };
                let writable = match (&declared_sum, &narrowed_key, &typed_obj) {
                    (Some(sum), Some(k), TypedExpr::LocalGet { .. }) => {
                        Type::sum_type_discriminant(sum).is_some_and(|d| d != *k)
                    }
                    _ => false,
                };
                if !writable {
                    return Err(Diagnostic::error(
                        span,
                        format!(
                            "cannot assign to a field of a sum-typed value (`{}`): narrow it to one variant first (`if x is V then x[\"f\"] = ..`); the discriminant cannot be assigned, so rebuild the value instead (e.g. `x = {{ \"k\": .., .. }}`)",
                            declared_sum.clone().unwrap_or_else(|| obj_ty.clone())
                        ),
                    ));
                }
                sum_write_ty = declared_sum;
            }
        }
        let typed_value = match &obj_ty {
            Type::Object { fields, .. } => {
                // A record (packed, or an open anonymous parameter specialised to a packed layout) has a
                // FIXED set of fields (no hash table to grow): a write to an absent field, or through a
                // runtime key that is not provably one of its fields, cannot be honoured, and silently
                // dropping it is worse than refusing it. (ADR-025; the dictionary pattern needs
                // `{ String: T }`.) An empty `{}` is the map-like open object and is exempt.
                if !fields.is_empty() {
                    let hint = "a record has a fixed set of fields; to use it as a growing dictionary annotate it as a map, e.g. `val counts: { String: Int32 } = { \"a\": 0 }`";
                    // The statically known key set of a runtime key whose type is a closed union of string
                    // literals (`type K = "a" | "b"`): every member must name a field.
                    fn closed_string_keys(t: &Type) -> Option<Vec<String>> {
                        match t {
                            Type::StrLit(s) => Some(vec![s.clone()]),
                            Type::Union(ms) if !ms.is_empty() => {
                                let mut out = Vec::new();
                                for m in ms { out.extend(closed_string_keys(m)?); }
                                Some(out)
                            }
                            _ => None,
                        }
                    }
                    match &typed_key {
                        TypedExpr::StringLit(ref key_str, _, _) if !fields.contains_key(key_str) => {
                            return Err(Diagnostic::error(
                                span,
                                format!("cannot add the field `{key_str}` to a record of type `{obj_ty}`: {hint}"),
                            ));
                        }
                        TypedExpr::StringLit(..) => {}
                        other => match closed_string_keys(&other.ty()) {
                            Some(keys) if keys.iter().all(|k| fields.contains_key(k)) => {
                                // A sum-typed field is a `*SumNode`, projected by generated code that a
                                // runtime-key write cannot reach: write it with a literal key.
                                if let Some(k) = keys.iter().find(|k| Type::sum_type_eligible(&fields[*k])) {
                                    return Err(Diagnostic::error(
                                        span,
                                        format!("cannot write the sum-typed field `{k}` through a runtime key; assign it with a literal key (`r[\"{k}\"] = ..`)"),
                                    ));
                                }
                            }
                            Some(keys) => {
                                let bad = keys.iter().find(|k| !fields.contains_key(*k)).cloned().unwrap_or_default();
                                return Err(Diagnostic::error(
                                    span,
                                    format!("cannot add the field `{bad}` to a record of type `{obj_ty}`: {hint}"),
                                ));
                            }
                            None => {
                                return Err(Diagnostic::error(
                                    span,
                                    format!("cannot write to a record of type `{obj_ty}` through a runtime key: {hint}"),
                                ));
                            }
                        },
                    }
                }
                if let TypedExpr::StringLit(ref key_str, _, _) = typed_key {
                    if let Some(field_ty) = fields.get(key_str) {
                        {
                            let v = self.check_expr(value, field_ty)?;
                            self.coerce_literal_part(v, field_ty, 0)
                        }
                    } else {
                        self.infer_expr(value)?
                    }
                } else {
                    self.infer_expr(value)?
                }
            }
            // Typed index-signature map `{ K: V }` (ADR-026 + numeric-key extension): the key must
            // be compatible with `K` and the value must be `V`.
            Type::Map { key: map_key_ty, value: val_ty, .. } => {
                let key_ty = typed_key.ty();
                let key_ok = if map_key_ty.is_integer() {
                    key_ty.is_integer() || matches!(key_ty, Type::TypeVar(_))
                } else {
                    key_ty.is_string_ish() || matches!(key_ty, Type::TypeVar(_))
                };
                if !key_ok {
                    return Err(Diagnostic::error(
                        span,
                        format!("a `{}` is keyed by `{}`, but the key is `{}`", obj_ty, map_key_ty, key_ty),
                    ));
                }
                {
                    let v = self.check_expr(value, val_ty)?;
                    let v = self.coerce_literal_part(v, val_ty, 0);
                    check_dynamic_element(v, val_ty)
                }
            }
            Type::Array(elem) => {
                let v = self.check_expr(value, elem)?;
                let v = self.coerce_literal_part(v, elem, 0);
                let v = check_dynamic_element(v, elem);
                // A record literal stored into an array of a sum is built as that sum's node, as
                // `push` does, so every read of the slot yields the same node.
                if Type::sum_type_eligible(elem) && matches!(v, TypedExpr::MakeObject { .. }) && v.ty() != **elem {
                    let from = v.ty();
                    TypedExpr::Coerce { span: v.span(), expr: Box::new(v), from, to: (**elem).clone() }
                } else {
                    v
                }
            }
            Type::FixedArray(elems) => {
                if let TypedExpr::IntLit(idx, _, _) = typed_key {
                    if let Some(elem_ty) = elems.get(idx as usize) {
                        {
                            let v = self.check_expr(value, elem_ty)?;
                            self.coerce_literal_part(v, elem_ty, 0)
                        }
                    } else {
                        self.infer_expr(value)?
                    }
                } else {
                    self.infer_expr(value)?
                }
            }
            Type::TypeVar(_) | Type::Union(_) | Type::Null => self.infer_expr(value)?,
            _ => return Err(Diagnostic::error(span, format!("Cannot assign into type {}", obj_ty))),
        };
        let slot_is_dynamic = {
            let full = typed_obj.ty();
            match full.without_null().unwrap_or(full) {
                Type::Array(element) => element.is_any_val(),
                Type::Map { value, .. } => value.is_any_val(),
                container => container.is_any_val(),
            }
        };
        let typed_value = if slot_is_dynamic { Self::loosen_dynamic_literal(typed_value) } else { typed_value };
        // Assignment-based narrowing (mirrors the `if m[k] != null` index-place narrowing): after a
        // write `m[k] = e` to a STABLE index place, a later read of that SAME place narrows to the
        // assigned (non-null) type. This admits the `m[k] = m[k] ?? []; m[k].push(x)` idiom — the
        // re-read no longer types as the nullable map-read `V | Null`.
        //
        // SOUNDNESS: record only when
        //   (1) the LHS canonicalizes to a stable `PlacePath::Index` (identifier root, side-effect
        //       free keys — so two reads denote the same slot), AND
        //   (2) the slot's READ type is nullable (`V | Null`) — the safe-bracket map idiom — AND
        //   (3) the assigned value's type is strictly more specific: non-null. (It is already
        //       checked assignable to the slot's value type above, so it is a subtype that drops
        //       `Null`.) AND
        //   (4) the slot's non-null value type `V` is NOT itself a union. When `V` is a union
        //       (`{ String: A | B }`) the slot is stored in the union (tagged) representation, and a
        //       re-read narrowed to a bare member takes codegen's bare-record projection path, which
        //       currently MISREADS the tagged value (a pre-existing hazard the `if m[k] != null`
        //       narrowing shares — but which we must not newly trip from a plain assignment). The
        //       motivating idioms narrow to a single record (`Wide`), an array (`V[]`), or a scalar
        //       — all non-union — so this gate costs nothing real while keeping the narrowing sound.
        //
        // We narrow to the slot's DECLARED non-null value type `V` (`read_ty` minus `Null`), NOT to
        // the assigned expression's type: a `{ String: { "type": String } }` slot only holds the
        // narrow `{ "type": String }`, even if a wider record was assigned (the store projects it).
        // Recording the wider assigned type would falsely claim dropped fields still exist.
        // The narrowing is cleared by the same invalidation as the if-test narrowings: reassigning
        // any identifier the path mentions (root or key, incl. a nested key path), or a write
        // landing through the same base prefix (`clear_index_narrowings_for` above / on the next
        // index-assign). It is scoped to the enclosing block (`infer_block` truncates on exit) and
        // never leaks past the block/if it was established in. When unsure we simply do not record,
        // which only loses a narrowing (re-widens to `V | Null`) — never a type hole.
        // A write `obj[..] = ..` invalidates every narrowing rooted at the same identifier (a write
        // through `rec["a"][k]` may alias a narrowed `rec["a"][j]`). It takes effect after the value
        // is evaluated, so the value may still rely on those facts; calls in the target, key or
        // value have already dropped theirs.
        let stored_is_any = typed_obj.ty().is_any_val();
        if let Some(root) = expr_place_root(object) {
            self.index_events.push(Some(root.to_string()));
            // A field write never changes a sum value's variant, so the root's own variant hint survives.
            let written = match (place_path_of_expr(object), index_key_of_expr(key)) {
                (Some(base), Some(k)) => Some(PlacePath::Index(Box::new(base), k)),
                _ => None,
            };
            let v_ty = typed_value.ty();
            self.drop_facts_under_root(root, written.as_ref(), &v_ty, span);
        }
        {
            let w_key = match &typed_key {
                TypedExpr::StringLit(k, _, _) => Some(k.clone()),
                _ => None,
            };
            let w_ty = typed_obj.ty();
            let v_ty = typed_value.ty();
            self.drop_facts_hit_by_write(&w_ty, w_key.as_deref(), &v_ty, span);
            self.end_anyval_narrowings_hit_by_write(&w_ty, w_key.as_deref(), &v_ty, span);
        }
        if let (Some(base), Some(k)) = (place_path_of_expr(object), index_key_of_expr(key)) {
            let path = PlacePath::Index(Box::new(base), k);
            // Re-derive the read type of the place (nullable map-read) and the value type, gated on
            // both being well-formed for narrowing.
            if let Some(read_ty) = self.place_path_type(&path) {
                let value_ty = typed_value.ty();
                // `V` = the slot's declared non-null value type. Only narrow when it exists (the
                // read was nullable) and is NOT a union (codegen hazard, see above).
                if let Some(slot_value_ty) = read_ty.without_null() {
                    let kept_group_fact = self.index_narrowings.iter().any(|n| n.path == path && n.group.is_some() && n.dropped.is_none());
                    if !kept_group_fact && !type_mentions_null(&value_ty) {
                        self.index_narrowings.push(IndexNarrow { path, ty: slot_value_ty, dropped: None, group: None, assigned: true, unsure: false });
                    }
                }
            }
        }
        if stored_is_any {
            let ty = typed_value.ty();
            self.widen_into_any(&ty, span);
        }
        if let (Expr::Ident(name, _), TypedExpr::LocalGet { slot, span: obj_span, .. }) = (object, &typed_obj) {
            if let Some(member) = self.written_member(name) {
                let tested_slot = typed_value.ty();
                let (stored, ty) = self.value_for_copied_member(name, &typed_key, value, typed_value, &tested_slot, span)?;
                let from = stored.ty();
                let stored = if from == ty { stored } else { TypedExpr::Coerce { expr: Box::new(stored), from, to: ty, span } };
                let obj = TypedExpr::LocalGet { slot: *slot, ty: member.clone(), span: *obj_span };
                return Ok(TypedExpr::IndexSet { object: Box::new(obj), key: Box::new(typed_key), value: Box::new(stored), obj_ty: member, span });
            }
        }
        let stored_target = if sum_write_ty.is_none() { self.stored_value_chain(&typed_obj, object, false) } else { None };
        let typed_value = match (&sum_write_ty, &obj_ty, &typed_key) {
            (Some(_), Type::Object { fields, .. }, TypedExpr::StringLit(k, _, _)) => match fields.get(k) {
                Some(field_ty) => {
                    let (typed_value, field_ty) = match object {
                        Expr::Ident(name, _) => self.value_for_copied_member(name, &typed_key, value, typed_value, field_ty, span)?,
                        _ => (typed_value, field_ty.clone()),
                    };
                    // The assignment's value takes this type, and a sum spelt by its alias alone
                    // would be read as a boxed value.
                    let expanded = self.expand_named_aliases(&field_ty);
                    let field_ty = if matches!(field_ty, Type::Named(_)) && Type::sum_type_or_null(&expanded) { expanded } else { field_ty };
                    if typed_value.ty() != field_ty {
                        let from = typed_value.ty();
                        TypedExpr::Coerce { expr: Box::new(typed_value), from, to: field_ty, span }
                    } else {
                        typed_value
                    }
                }
                None => typed_value,
            },
            _ => typed_value,
        };
        let (typed_obj, obj_ty) = match sum_write_ty {
            Some(sum) => {
                let typed_obj = match typed_obj {
                    TypedExpr::LocalGet { slot, span, .. } => TypedExpr::LocalGet { slot, ty: sum.clone(), span },
                    other => other,
                };
                (typed_obj, sum)
            }
            None => (typed_obj, obj_ty),
        };
        if let Some((slot, map_ty, value_ty, span_o)) = self.map_behind_record_narrowing(object, &typed_obj) {
            let from = typed_value.ty();
            let value = if from == value_ty { typed_value } else { TypedExpr::Coerce { span: typed_value.span(), expr: Box::new(typed_value), from, to: value_ty } };
            let obj = TypedExpr::LocalGet { slot, ty: map_ty.clone(), span: span_o };
            return Ok(TypedExpr::IndexSet { object: Box::new(obj), key: Box::new(typed_key), value: Box::new(value), obj_ty: map_ty, span });
        }
        // A value typed by its alias alone is held boxed, whatever the alias's shape, so once the write
        // is checked against the shape it is made as a write to an `AnyVal` is.
        let by_name = typed_obj.ty().without_null().unwrap_or_else(|| typed_obj.ty());
        let stored_target = stored_target.or_else(|| matches!(by_name, Type::Named(_)).then(|| typed_obj.clone()));
        if let Some(chain) = stored_target {
            let any = Type::TypeVar(u32::MAX);
            let from = typed_value.ty();
            let value = if from.is_any_val() { typed_value } else { TypedExpr::Coerce { span: typed_value.span(), expr: Box::new(typed_value), from, to: any.clone() } };
            return Ok(TypedExpr::IndexSet { object: Box::new(chain), key: Box::new(typed_key), value: Box::new(value), obj_ty: any, span });
        }
        let obj_ty = {
            let full = typed_obj.ty();
            let place_ty = full.without_null().unwrap_or(full);
            if crate::compat::declared_object_type(&place_ty) != place_ty { place_ty } else { obj_ty }
        };
        Ok(TypedExpr::IndexSet {
            object: Box::new(typed_obj),
            key: Box::new(typed_key),
            value: Box::new(typed_value),
            obj_ty,
            span,
        })
    }

    pub(crate) fn infer_string_interp(&mut self, parts: &[StringPart], span: Span) -> Result<TypedExpr, Diagnostic> {
        let mut typed_parts = Vec::new();
        for part in parts {
            match part {
                StringPart::Literal(s) => typed_parts.push(TypedStringPart::Literal(s.clone())),
                StringPart::Expr(e) => typed_parts.push(TypedStringPart::Expr(self.infer_expr(e)?)),
            }
        }
        Ok(TypedExpr::StringInterp { parts: typed_parts, span })
    }
}

/// True if `ty` contains a `StrLit` singleton anywhere in its structure. Used to scope the
/// bidirectional literal refinement (ADR-010) so the if/block expected-type propagation only
/// fires for literal-typed targets, leaving all other inference behaviour unchanged.
/// True when the expected type is one we want pushed into `if`/`match` branch bodies for
/// bidirectional checking: a structured object, a named (alias) type, a union, or anything that
/// mentions a `StrLit` singleton (ADR-010). Plain scalars / arrays / iterators / `AnyVal` keep the
/// old inference-then-unify path (pushing into them buys nothing and risks behaviour changes).
/// An `Array` pushes when its element type would (sized scalar, record, map, nested array...), so
/// array literals adopt the element type; `if`/`match` additionally require literal-only branch
/// tails for an array target (`array_branches_pushable`).
pub(crate) fn expected_pushes_into_branches(ty: &Type) -> bool {
    match ty {
        Type::Object { .. } | Type::Named(_) | Type::Union(_) | Type::FixedArray(_) | Type::Map { .. } => true,
        // An array pushes only when its element type would (sized scalar, record, map, nested
        // array, ...), so literals in it adopt the element type. `Int32[]` / `AnyVal[]` do not push
        // here; a body built only of array literals is routed separately by `array_literal_tails`.
        // `AnyVal[]` pushes too (stage 7, decision 4): a fresh literal in any branch must adopt the `AnyVal`
        // element type, since a concrete `T[]` no longer widens to `AnyVal[]` after the fact.
        Type::Array(elem) if elem.is_any_val() => true,
        Type::Array(elem) => expected_pushes_into_branches(elem),
        _ => expected_pushes_scalar_width(ty) || type_mentions_strlit(ty),
    }
}

/// Whether `expr` can produce a function literal where `expected` asks for a function type, so the
/// expected type has to reach that literal.
pub(crate) fn lambda_for_function(expected: &Type, expr: &lin_parse::ast::Expr) -> bool {
    use lin_parse::ast::{ArrayElement, Expr, ObjectField};
    fn leads(e: &Expr) -> bool {
        match e {
            // Fully annotated parameters need no expected type, and the body's inferred type is
            // compared with the declared one.
            Expr::Function { params, body, .. } => params.is_empty() || params.iter().any(|p| p.type_ann.is_none()) || leads(body),
            Expr::If { then_branch, else_branch, .. } => leads(then_branch) || leads(else_branch),
            Expr::Match { arms, .. } => arms.iter().any(|a| leads(&a.body)),
            Expr::Block(_, tail, _, _) => leads(tail),
            Expr::Return(Some(v), _) => leads(v),
            Expr::Array(items, ..) => items.iter().any(|i| matches!(i, ArrayElement::Expr(v) if leads(v))),
            Expr::Object(fields, ..) => fields.iter().any(|f| matches!(f, ObjectField::Pair(_, v) if leads(v))),
            _ => false,
        }
    }
    type_mentions_function(expected) && !mentions_discarding_function(expected) && leads(expr)
}

/// Whether `ty` holds a function type with a `Null` result. A function written for one may produce
/// anything, so the type is not pushed into it from outside.
fn mentions_discarding_function(ty: &Type) -> bool {
    match ty {
        Type::Function { ret, .. } => matches!(**ret, Type::Null) || mentions_discarding_function(ret),
        Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Stream(t) | Type::Promise(t) => mentions_discarding_function(t),
        Type::Map { value, .. } => mentions_discarding_function(value),
        Type::FixedArray(ts) | Type::Union(ts) | Type::Opaque(_, ts) => ts.iter().any(mentions_discarding_function),
        Type::Object { fields, .. } => fields.values().any(mentions_discarding_function),
        _ => false,
    }
}

/// For an expected `Array` type, pushing it into `if`/`match` branches is only sound when every
/// branch tail is an array LITERAL (which adopts the element type). A branch that is an existing
/// array value keeps its own width (`Int32[]`), and merging it with a literal branch pushed to
/// `Int64[]` would form a union of array widths; those keep the infer-then-unify path, whose
/// result is converted at the binding/return boundary exactly like a plain `val v: Int64[] = xs`.
/// Non-array expected types are unaffected.
fn array_branches_pushable(expected: &Type, expr: &lin_parse::ast::Expr) -> bool {
    !matches!(expected, Type::Array(_)) || all_tails_array_literals(expr)
}

pub(crate) fn all_tails_array_literals(e: &lin_parse::ast::Expr) -> bool {
    use lin_parse::ast::Expr;
    match e {
        Expr::Array(..) => true,
        Expr::If { then_branch, else_branch, .. } => {
            all_tails_array_literals(then_branch) && all_tails_array_literals(else_branch)
        }
        Expr::Match { arms, .. } => arms.iter().all(|a| all_tails_array_literals(&a.body)),
        Expr::Block(_, tail, _, _) => all_tails_array_literals(tail),
        Expr::Return(Some(v), _) => all_tails_array_literals(v),
        _ => false,
    }
}

/// An expected array type whose target expression is built entirely from array literals (directly
/// or through `if`/`match`/block tails): each literal must adopt the expected element type, or an
/// empty `[]` is inferred with a wildcard element and allocates a tagged buffer under a flat static
/// type (`(): Int32[] => []`).
pub(crate) fn array_literal_tails(expected: &Type, expr: &lin_parse::ast::Expr) -> bool {
    matches!(expected, Type::Array(_)) && all_tails_array_literals(expr)
}

/// Return the final (tail) expression of a `Block`, or `None` if the expression is not a block.
/// Used to check whether a block's tail is an array literal, which enables the
/// `FixedArray`-expected block-push path.
fn final_expr_of_block(expr: &lin_parse::ast::Expr) -> Option<&lin_parse::ast::Expr> {
    if let lin_parse::ast::Expr::Block(_, final_expr, _, _) = expr {
        match final_expr.as_ref() {
            lin_parse::ast::Expr::Return(Some(v), _) => Some(v.as_ref()),
            other => Some(other),
        }
    } else {
        None
    }
}

/// True for a concrete scalar type whose *width* must be pushed into branch / block-tail
/// positions so a suffixless numeric literal there adopts it instead of the default
/// (`Int32` / `Float64`). Covers every non-default sized integer and `Float32`. Without this,
/// `(): Int64 => if c then 28 else 31` infers the literals as `Int32` and codegen emits an `i32`
/// value into an `i64`-returning function (invalid IR / "ret i32 ... i64"). `Int32` / `Float64`
/// are the literal defaults, so pushing them buys nothing and is omitted (keeps the old path).
pub(crate) fn expected_pushes_scalar_width(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Int8
            | Type::Int16
            | Type::Int64
            | Type::UInt8
            | Type::UInt16
            | Type::UInt32
            | Type::UInt64
            | Type::Float32
    )
}

/// True if `ty` is the `AnyVal` dynamic top type (`TypeVar(u32::MAX)`). A value of this type is
/// accept-any in checked branch/arm position (see `check_branch_against`).
/// The variable and literal keys of a read `x["a"]["b"]`.
pub(crate) fn field_path(expr: &Expr) -> Option<(&str, Vec<&str>)> {
    let Expr::Index { object, key, .. } = expr else { return None };
    let Expr::StringLit(key, _) = key.as_ref() else { return None };
    let (name, mut path) = match object.as_ref() {
        Expr::Ident(name, _) => (name.as_str(), Vec::new()),
        other => field_path(other)?,
    };
    path.push(key.as_str());
    Some((name, path))
}

/// A type parameter of the generic body being checked.
pub(crate) fn is_type_param(ty: &Type) -> bool {
    matches!(ty, Type::TypeVar(n) if crate::compat::is_rigid_type_param(*n))
}

pub(crate) fn is_any_val(ty: &Type) -> bool {
    matches!(ty, Type::TypeVar(n) if *n == u32::MAX)
}

/// Drop empty-array (`Array(Never)`) members from a set of branch/arm types when another member
/// holds an array type (a non-empty array, or a union with an array member).
///
/// An `[]` arm (`match x is Null => [] else => xs`, or the `if` counterpart) is the bottom array
/// type: it carries no element information and must not pollute or win the merged union, since the
/// real arm (`xs: Neighbor[]`) carries the element type. Keeping the `Never[]` member would make
/// `.for` over the union lower the element at a bogus repr.
///
/// If no member holds an array, or every member is an empty array, the list is returned unchanged.
fn drop_empty_array_arms(arm_types: &[Type]) -> Vec<Type> {
    let is_empty_arr = |t: &Type| matches!(t, Type::Array(e) if matches!(**e, Type::Never));
    let holds_array = |t: &Type| match t {
        Type::Array(_) => !is_empty_arr(t),
        Type::Union(ms) => ms.iter().any(|m| matches!(m, Type::Array(_))),
        _ => false,
    };
    if arm_types.iter().any(holds_array) && arm_types.iter().any(is_empty_arr) {
        arm_types.iter().filter(|t| !is_empty_arr(t)).cloned().collect()
    } else {
        arm_types.to_vec()
    }
}

/// True if `ty` IS a `Stream` or a `Union` that includes a `Stream` variant. The source
/// intrinsics return `Stream<…> | Error`, so a binding's static type is usually the union; the
/// affine/placement checks must treat the union-with-Stream the same as a bare Stream (a stream
/// pipeline `.lines()` narrows the union to the Stream variant at the dot-call boundary).
pub(crate) fn type_is_streamish(ty: &Type) -> bool {
    match ty {
        Type::Stream(_) => true,
        Type::Union(variants) => variants.iter().any(type_is_streamish),
        _ => false,
    }
}

fn mentions_rigid_type_param(ty: &Type) -> bool {
    matches!(ty, Type::TypeVar(id) if crate::compat::is_rigid_type_param(*id))
}

/// True if an expected field type warrants the directed object-checking path (so an object
/// literal in that field position is checked AGAINST the type rather than freely inferred).
/// This is the gate for `check_object_against`'s `Type::Object` arm. It fires when the type is
/// — or transitively (in a record-field position) contains — any of:
///   - a `StrLit` singleton (so a discriminant narrows);
///   - a `Map` (so a record literal key-widens to `{ String: T }`);
///   - a SEALED record, or an `Array`/`FixedArray` whose element is (transitively) a sealed
///     record (Path-9C seal-propagation symmetry). Directing the literal against a sealed
///     record(-array) field makes the PRODUCER adopt the sealed element type, so the
///     `MakeArray`/`MakeObject` it builds carries the same sealed representation the CONSUMER
///     reads it back at (`trip["stopTimes"]` whose `result_ty` is the sealed `StopTime[]`).
///     Without this the field falls to UNDIRECTED inference → an UNSEALED `Object[]`, and a
///     producer/consumer representation divergence (a silent mis-read for scalar fields today;
///     a misaligned-pointer crash once heap-field packing widens the gate).
/// The transitive walk handles nested records like `{ headers: { String: String } }` (Map) and
/// `{ stopTimes: StopTime[] }` (sealed-record array) where the outer record has no DIRECT
/// directing field but a nested one does.
pub(crate) fn expected_field_needs_directing(ty: &Type) -> bool {
    match ty {
        Type::StrLit(_) | Type::IntLit(_) | Type::Map { .. } => true,
        // A tuple of an enclosing generic's type parameter: bottom-up `[a, b]` is a `T[]`.
        Type::FixedArray(elems) if elems.iter().any(mentions_rigid_type_param) => true,
        // A non-default sized scalar field: direct the literal so a suffixless numeric literal
        // adopts the field width (`{ "k": -1 }` against `{ "k": Int8 }`).
        t if expected_pushes_scalar_width(t) => true,
        Type::Object { sealed: true, .. } => true,
        Type::Object { fields, sealed: false, .. } => fields.values().any(expected_field_needs_directing),
        Type::Array(elem) | Type::Iterator(elem) | Type::Shared(elem) | Type::Stream(elem) => {
            expected_field_needs_directing(elem)
        }
        Type::FixedArray(elems) | Type::Union(elems) => elems.iter().any(expected_field_needs_directing),
        // A function that passes records, so that the literal is typed with the field's function type
        // and the function is converted to it.
        Type::Function { params, ret, opaque: false, .. } => {
            params.iter().chain([ret.as_ref()]).any(passes_record)
        }
        _ => false,
    }
}

fn passes_record(ty: &Type) -> bool {
    match ty {
        Type::Object { .. } | Type::Named(_) => true,
        Type::Array(elem) => passes_record(elem),
        Type::Map { value, .. } => passes_record(value),
        Type::FixedArray(elems) | Type::Union(elems) => elems.iter().any(passes_record),
        _ => false,
    }
}

/// True when `ty` is a DISCRIMINATED sum union: a `Union` of ≥2 record variants where every
/// variant carries a `StrLit` discriminant field. This is the (checker-side, conservative)
/// recognizer for the type shape lin-ir packs as an unboxed `SumNode` — used to decide when an
/// `if`/`match` checked against this type should adopt it AS the result type (preserving any
/// `Named` recursive-child markers the structural re-unify would erase, which lin-ir needs to
/// keep the construction unboxed). Deliberately narrow: a plain object / sealed record does NOT
/// match, so the existing structural-unify result type — and the optimisations keyed off it —
/// stay unchanged for those.
pub(crate) fn is_discriminated_sum_union(ty: &Type) -> bool {
    let Type::Union(variants) = ty else { return false };
    if variants.len() < 2 {
        return false;
    }
    variants.iter().all(|v| match v {
        Type::Object { fields, .. } => fields.values().any(|t| matches!(t, Type::StrLit(_))),
        _ => false,
    })
}

/// A discriminated sum plus `Null` (`L | Null`, flattened to `[Nil, Cons, Null]`).
fn is_nullable_discriminated_sum_union(ty: &Type) -> bool {
    let Type::Union(variants) = ty else { return false };
    let non_null: Vec<Type> = variants.iter().filter(|v| !matches!(v, Type::Null)).cloned().collect();
    non_null.len() + 1 == variants.len() && is_discriminated_sum_union(&Type::Union(non_null))
}

/// True when `ty` mentions `Named(name)` anywhere (a self-referential alias body).
pub(crate) fn type_mentions_named(ty: &Type, name: &str) -> bool {
    match ty {
        Type::Named(n) => n == name,
        Type::Array(inner) | Type::Iterator(inner) | Type::Shared(inner) | Type::Stream(inner) | Type::Promise(inner) => {
            type_mentions_named(inner, name)
        }
        Type::FixedArray(elems) | Type::Union(elems) | Type::Opaque(_, elems) => elems.iter().any(|e| type_mentions_named(e, name)),
        Type::Object { fields, .. } => fields.values().any(|f| type_mentions_named(f, name)),
        Type::Map { value, .. } => type_mentions_named(value, name),
        _ => false,
    }
}

/// Whether `ty` has a string/integer literal type as a VALUE position — itself, a union member, or
/// an array/tuple element — rather than only inside a record field (a discriminant, which the
/// record-literal paths already handle).
pub(crate) fn type_mentions_literal(ty: &Type) -> bool {
    match ty {
        Type::StrLit(_) | Type::IntLit(_) => true,
        Type::Array(inner) => type_mentions_literal(inner),
        Type::FixedArray(elems) => elems.iter().any(type_mentions_literal),
        Type::Union(variants) => variants.iter().any(type_mentions_literal),
        _ => false,
    }
}

pub(crate) fn type_mentions_strlit(ty: &Type) -> bool {
    match ty {
        Type::StrLit(_) => true,
        Type::Array(inner) | Type::Iterator(inner) | Type::Shared(inner) | Type::Stream(inner) | Type::Promise(inner) => type_mentions_strlit(inner),
        Type::FixedArray(elems) | Type::Opaque(_, elems) => elems.iter().any(type_mentions_strlit),
        Type::Union(variants) => variants.iter().any(type_mentions_strlit),
        Type::Object { fields, .. } => fields.values().any(type_mentions_strlit),
        Type::Function { params, ret, .. } => {
            params.iter().any(type_mentions_strlit) || type_mentions_strlit(ret)
        }
        _ => false,
    }
}

/// Path-11: the lambda set carried at the TOP LEVEL of `ty` if it is a function type, else `None`
/// (a non-function branch contributes nothing to a function-typed merge's inhabitant set).
fn top_level_lambda_set(ty: &Type) -> Option<crate::types::LambdaSet> {
    match ty {
        Type::Function { lset, .. } => Some(lset.clone()),
        _ => None,
    }
}

/// Path-11: if `ty` is a function type and at least one branch contributed a set, stamp it with the
/// JOIN of the two branch sets. A missing branch set (non-function branch) is treated as `Top` — a
/// merge of a function with a non-function can only be reasoned about as ⊤. Inert: only the `lset`
/// metadata changes; params/ret/required are untouched.
fn with_joined_lambda_set(
    ty: Type,
    then_lset: &Option<crate::types::LambdaSet>,
    else_lset: &Option<crate::types::LambdaSet>,
) -> Type {
    use crate::types::LambdaSet;
    if let Type::Function { params, ret, required, opaque, .. } = ty {
        let a = then_lset.clone().unwrap_or(LambdaSet::Top);
        let b = else_lset.clone().unwrap_or(LambdaSet::Top);
        Type::Function { params, ret, required, lset: a.join(&b), opaque }
    } else {
        ty
    }
}

/// A merge of function types that are equal apart from the `opaque` marker (bare `Function` vs a
/// written `(AnyVal) => AnyVal`; `PartialEq` ignores the marker) must not depend on which branch
/// comes first: opaque (any arity) wins, so `if c then g else h` and `if c then h else g` agree.
fn or_opaque_marker(result: Type, any_opaque: bool) -> Type {
    match result {
        Type::Function { params, ret, required, lset, .. } if any_opaque => {
            Type::Function { params, ret, required, lset, opaque: true }
        }
        other => other,
    }
}

/// Path-11: if `result` is a function type, stamp it with the JOIN of every arm's top-level lambda
/// set. A non-function arm (or an arm with no set) contributes `Top`. Inert metadata only.
fn join_arm_lambda_sets(result: Type, arm_types: &[Type]) -> Type {
    use crate::types::LambdaSet;
    if let Type::Function { params, ret, required, opaque, .. } = result {
        let mut joined = LambdaSet::Known(vec![]);
        for at in arm_types {
            let s = top_level_lambda_set(at).unwrap_or(LambdaSet::Top);
            joined = joined.join(&s);
        }
        Type::Function { params, ret, required, lset: joined, opaque }
    } else {
        result
    }
}

/// Replace every GENERIC (quantified, non-AnyVal-wildcard) `TypeVar` in `ty` with the `AnyVal` wildcard.
/// Used to erase the unconstrained tuple element type of an empty array literal flowing into a
/// `[String, T][]` param, so the empty container monomorphizes instead of leaving `T` unsolved.
pub(crate) fn erase_generic_type_vars(ty: &Type) -> Type {
    match ty {
        // KEEP: intentional erasure of unsolved generic params to AnyVal so that an empty-container
        // monomorphizes as $AnyVal (safe tagged repr) rather than at a bogus concrete element type.
        Type::TypeVar(id) if *id != u32::MAX => Type::TypeVar(u32::MAX),
        Type::Array(t) => Type::Array(Box::new(erase_generic_type_vars(t))),
        Type::Iterator(t) => Type::Iterator(Box::new(erase_generic_type_vars(t))),
        Type::Shared(t) => Type::Shared(Box::new(erase_generic_type_vars(t))),
        Type::Stream(t) => Type::Stream(Box::new(erase_generic_type_vars(t))),
        Type::Promise(t) => Type::Promise(Box::new(erase_generic_type_vars(t))),
        Type::Opaque(n, args) => Type::Opaque(n.clone(), args.iter().map(erase_generic_type_vars).collect()),
        Type::Map { key, value, .. } => Type::Map { key: Box::new(erase_generic_type_vars(key)), value: Box::new(erase_generic_type_vars(value)), name: None },
        Type::FixedArray(ts) => Type::FixedArray(ts.iter().map(erase_generic_type_vars).collect()),
        Type::Union(ts) => Type::Union(ts.iter().map(erase_generic_type_vars).collect()),
        Type::Object { fields, sealed, name } => Type::Object {
            fields: fields.iter().map(|(k, v)| (k.clone(), erase_generic_type_vars(v))).collect(),
            sealed: *sealed,
            name: name.clone(),
        },
        Type::Function { params, ret, required, lset, opaque } => Type::Function {
            params: params.iter().map(erase_generic_type_vars).collect(),
            ret: Box::new(erase_generic_type_vars(ret)),
            required: *required,
            lset: lset.clone(),
            opaque: *opaque,
        },
        _ => ty.clone(),
    }
}

/// Gives the literals an `if`, `match` or block ends in the `Number` type `number` expected of it,
/// when every other ending is of that type already: specialisation then gives them the instantiated
/// type, as the concrete program's literals take the type expected of them.
fn adopt_number_literals(value: &mut TypedExpr, number: &Type) {
    fn fits(e: &TypedExpr, number: &Type) -> bool {
        match e {
            TypedExpr::IntLit(_, ty, _) => ty == number || *ty == Type::Int32,
            TypedExpr::If { then_br, else_br, .. } => fits(then_br, number) && fits(else_br, number),
            TypedExpr::Match { arms, .. } => arms.iter().all(|a| fits(&a.body, number)),
            TypedExpr::Block { expr, .. } => fits(expr, number),
            _ => e.ty() == *number,
        }
    }
    fn retype(e: &mut TypedExpr, number: &Type) {
        match e {
            TypedExpr::IntLit(_, ty, _) => *ty = number.clone(),
            TypedExpr::If { then_br, else_br, result_type, .. } => {
                retype(then_br, number);
                retype(else_br, number);
                *result_type = number.clone();
            }
            TypedExpr::Match { arms, result_type, .. } => {
                arms.iter_mut().for_each(|a| retype(&mut a.body, number));
                *result_type = number.clone();
            }
            TypedExpr::Block { expr, ty, .. } => {
                retype(expr, number);
                *ty = number.clone();
            }
            _ => {}
        }
    }
    if fits(value, number) {
        retype(value, number);
    }
}

/// Whether `arg` is a value written in place, which an expected type can reach into.
fn writes_out_a_value(arg: &Expr) -> bool {
    matches!(arg, Expr::IntLit(..) | Expr::Object(..) | Expr::Array(..) | Expr::If { .. } | Expr::Match { .. } | Expr::Block(..))
}

/// True when `ty` mentions a GENERIC (quantified, non-AnyVal-wildcard) `TypeVar`. The `AnyVal` wildcard
/// `TypeVar(u32::MAX)` is excluded — it is a concrete dynamic type, not an unresolved type parameter.
/// So is a type parameter of an enclosing generic function: inside its body it is one fixed type, not
/// something a call still has to solve.
pub(crate) fn type_mentions_generic_tv(ty: &Type) -> bool {
    match ty {
        Type::TypeVar(id) => *id != u32::MAX && !crate::compat::is_rigid_type_param(*id),
        Type::Array(inner) | Type::Iterator(inner) | Type::Shared(inner) | Type::Stream(inner) | Type::Promise(inner) => type_mentions_generic_tv(inner),
        Type::Map { key, value, .. } => type_mentions_generic_tv(key) || type_mentions_generic_tv(value),
        Type::FixedArray(elems) | Type::Opaque(_, elems) => elems.iter().any(type_mentions_generic_tv),
        Type::Union(variants) => variants.iter().any(type_mentions_generic_tv),
        Type::Object { fields, .. } => fields.values().any(type_mentions_generic_tv),
        Type::Function { params, ret, .. } => {
            params.iter().any(type_mentions_generic_tv) || type_mentions_generic_tv(ret)
        }
        _ => false,
    }
}

/// Whether a record field of type `ty` tags its union member.
fn is_literal_tag(ty: &Type) -> bool {
    matches!(ty, Type::StrLit(_) | Type::IntLit(_))
}

/// Extract a compile-time i64 from an integer literal, as a record key or a tag value.
/// Accepts bare `IntLit(v)` and the negation form `UnaryOp(Neg, v)` so that
/// `{ -1: … }` is recognised as key `-1` (§5.1.1 disambiguation rule).
fn extract_int_key(expr: &Expr) -> Option<i64> {
    match expr {
        Expr::IntLit(v, _, _) => Some(*v),
        Expr::UnaryOp { op: lin_parse::ast::UnaryOp::Neg, operand, .. } => match operand.as_ref() {
            Expr::IntLit(v, _, _) => v.checked_neg(),
            _ => None,
        },
        _ => None,
    }
}

/// Extract the inner key expression from a computed-key object entry.
/// In Lin, computed keys use `[expr]` syntax — the parser produces `Expr::Array([expr])`.
/// Returns the inner expression if this is a single-element array, `None` otherwise.
fn extract_computed_key(expr: &Expr) -> Option<&Expr> {
    match expr {
        Expr::Array(elems, _, _) if elems.len() == 1 => Some(elems[0].inner_expr()),
        _ => None,
    }
}

/// Diagnostic for an object-literal key that is neither a quoted string, an integer literal,
/// nor a single-expression computed key `[expr]` — e.g. `{ ["a", "b"]: v }` or an interpolated
/// string key `{ "${k}": v }`. Such keys used to be silently dropped from the literal.
fn unsupported_record_key(key_expr: &Expr) -> Diagnostic {
    let msg = match key_expr {
        Expr::Array(..) => "a computed key must be exactly one expression in brackets: `[expr]: value`",
        Expr::StringInterp(..) => {
            "an interpolated string cannot be an object key — use a computed key: `[\"${…}\"]: value`"
        }
        _ => "object keys must be quoted strings, integer literals, or computed keys `[expr]: value`",
    };
    Diagnostic::error(key_expr.span(), msg)
}

/// One inferred entry of an object literal, in source order (see `finish_map_literal`).
enum MapLitEntry {
    /// A quoted-string key with the key's span.
    Str(String, TypedExpr, Span),
    /// An integer-literal key (`3:` / `-1:`) with the key's span.
    Int(i64, TypedExpr, Span),
    /// A computed key `[k]: v` — (typed key, typed value, key span).
    Computed(TypedExpr, TypedExpr, Span),
    /// A spread `...e` with its span.
    Spread(TypedExpr, Span),
}

/// Strip `Null` from a union (a `null` spread source is a no-op, spec §3.3).
fn strip_null(ty: &Type) -> Type {
    match ty {
        Type::Union(vs) => {
            let rest: Vec<Type> = vs.iter().filter(|v| !matches!(v, Type::Null)).cloned().collect();
            if rest.len() == 1 { rest[0].clone() } else { Type::Union(rest) }
        }
        t => t.clone(),
    }
}

impl Checker {
    /// Build a `{ K: V }` map-literal `MakeObject` from its inferred entries: infer `K` from the keys
    /// and spread sources (`infer_computed_map_key_type`), join every value type into `V`, and record
    /// the entries' source order (ADR-027) so later entries override earlier ones at runtime.
    fn finish_map_literal(&self, entries: Vec<MapLitEntry>, span: Span) -> Result<TypedExpr, Diagnostic> {
        let mut keys: Vec<(Type, Span, bool)> = Vec::new();
        let mut val_types: Vec<Type> = Vec::new();
        // Each spread's value types, with its span: a spread is MERGED VERBATIM at runtime (no
        // per-value conversion), so after `V` is known every one of these must have `V`'s exact
        // representation (see `spread_value_fits`).
        let mut spread_vals: Vec<(Type, Span)> = Vec::new();
        for e in &entries {
            match e {
                MapLitEntry::Str(_, v, s) => { keys.push((Type::Str, *s, false)); val_types.push(v.ty()); }
                MapLitEntry::Int(n, v, s) => { keys.push((Type::IntLit(*n), *s, false)); val_types.push(v.ty()); }
                MapLitEntry::Computed(k, v, s) => { keys.push((k.ty(), *s, false)); val_types.push(v.ty()); }
                MapLitEntry::Spread(src, s) => {
                    let mut vs = Vec::new();
                    self.map_spread_contribution(&self.spread_source_ty(src), *s, &mut keys, &mut vs, is_exact_record_source(src), 0)?;
                    spread_vals.extend(vs.iter().map(|t| (t.clone(), *s)));
                    val_types.extend(vs);
                }
            }
        }
        let key_ty = infer_computed_map_key_type(&keys, span)?;
        // A dynamic `AnyVal` contribution makes the whole value type `AnyVal` (sound: every value is
        // then read back as a dynamic value), rather than a union that hides it.
        let value_ty = if val_types.iter().any(|t| t.is_any_val()) {
            Type::TypeVar(u32::MAX)
        } else {
            unify_types(&val_types)
        };
        for (t, s) in &spread_vals {
            if !spread_value_fits(t, &value_ty) {
                return Err(Diagnostic::error(
                    *s,
                    format!(
                        "this spread's values have type `{t}`, but this literal's map value type is `{value_ty}` \
                         (inferred from its entries) — spread values are copied without conversion, so they \
                         must already be `{value_ty}`. Give the literal a map type so its entries are checked \
                         against it, e.g. `val x: {{ {key_ty}: {t} }} = …`"
                    ),
                ));
            }
        }
        let mut fields = Vec::new();
        let mut spreads = Vec::new();
        let mut computed = Vec::new();
        let mut order = Vec::new();
        for e in entries {
            match e {
                MapLitEntry::Str(k, v, _) => { order.push(ObjEntry::Field(fields.len())); fields.push((k, v)); }
                // Integer keys are stored as their decimal string (int-map IR convention).
                MapLitEntry::Int(n, v, _) => { order.push(ObjEntry::Field(fields.len())); fields.push((n.to_string(), v)); }
                MapLitEntry::Computed(k, v, _) => { order.push(ObjEntry::Computed(computed.len())); computed.push((k, v)); }
                MapLitEntry::Spread(s, _) => { order.push(ObjEntry::Spread(spreads.len())); spreads.push(s); }
            }
        }
        Ok(TypedExpr::MakeObject {
            fields,
            spreads,
            computed_fields: computed,
            order,
            spread_shadows: Vec::new(),
            ty: Type::Map { key: Box::new(key_ty), value: Box::new(value_ty), name: None },
            span,
        })
    }

    /// Check a spread `...expr` inside a literal checked against `{ K: V }` (ADR-027).
    ///
    /// A spread is MERGED VERBATIM at runtime (`lin_map_merge` copies each tagged value — no
    /// per-value conversion), so the source's values must already have `V`'s exact
    /// representation; mere compatibility (e.g. `Int32` → `Int64`) is not enough.
    /// - An inline object literal is checked against `{ K: V }` itself (it becomes a map literal
    ///   whose values are directed at, and stored as, `V`).
    /// - Any other source is first checked against `{ K: V } | Null` speculatively (so an
    ///   expected type reaches, e.g., the object literals in an `if` source), falling back to
    ///   inference; either way the resulting source type must FIT (`map_spread_source_problem`).
    fn check_map_spread(&mut self, expr: &Expr, key_ty: &Type, val_ty: &Type) -> Result<TypedExpr, Diagnostic> {
        let map_ty = Type::Map { key: Box::new(key_ty.clone()), value: Box::new(val_ty.clone()), name: None };
        if matches!(expr, Expr::Object(..)) {
            return self.check_expr(expr, &map_ty);
        }
        let nullable = Type::flatten_union(vec![map_ty.clone(), Type::Null]);
        let snap = self.checker_state_snapshot();
        let typed = match self.check_expr(expr, &nullable) {
            Ok(t) => t,
            Err(_) => {
                self.restore_checker_state(snap);
                self.infer_expr(expr)?
            }
        };
        let ty = self.spread_source_ty(&typed);
        let exact = is_exact_record_source(&typed);
        match self.map_spread_source_problem(&ty, key_ty, val_ty, exact, 0) {
            None => Ok(typed),
            Some(why) => Err(Diagnostic::error(
                expr.span(),
                format!("cannot spread `{ty}` into `{map_ty}`: {why}"),
            )),
        }
    }

    /// Why a spread source of type `ty` cannot be merged verbatim into a `{ K: V }` map, or
    /// `None` if it can: `Null`; a map with key type `K` whose values have `V`'s exact
    /// representation; for String keys, a non-empty record whose fields all do; a union whose
    /// members all fit. A source whose runtime value types are unknown — an open `{}` record, a
    /// generic `T`, a dynamic `AnyVal` — fits only a `{ String: AnyVal }` map.
    ///
    /// `exact`: the source expression is a record LITERAL (or an `if`/`else` of them), whose
    /// runtime fields are exactly its declared ones. Otherwise an UNSEALED (anonymous) record type
    /// is OPEN — structural width subtyping lets the value carry extra fields of other types,
    /// which a verbatim merge would copy — so it fits only `{ String: AnyVal }`. A sealed (named)
    /// record holds exactly its declared fields.
    fn map_spread_source_problem(&self, ty: &Type, key_ty: &Type, val_ty: &Type, exact: bool, depth: u32) -> Option<String> {
        let dynamic_ok = val_ty.is_any_val() && matches!(key_ty, Type::Str);
        match ty {
            Type::Null | Type::Never => None,
            Type::Union(vs) => vs.iter().find_map(|v| self.map_spread_source_problem(v, key_ty, val_ty, exact, depth)),
            Type::Map { key, value, .. } => {
                if key.as_ref() != key_ty {
                    Some(format!("its key type `{key}` is not `{key_ty}`"))
                } else if !spread_value_fits(value, val_ty) {
                    Some(format!(
                        "its values have type `{value}`, not exactly `{val_ty}` — spread values are copied \
                         without conversion"
                    ))
                } else {
                    None
                }
            }
            Type::Object { fields, sealed, .. } => {
                if !matches!(key_ty, Type::Str) {
                    Some("a record has String keys".to_string())
                } else if fields.is_empty() {
                    if dynamic_ok { None } else {
                        Some("an open record type can hold fields of any type at runtime".to_string())
                    }
                } else if !(*sealed || exact) {
                    if dynamic_ok { None } else {
                        Some("an anonymous record type can carry extra fields of other types at runtime \
                              (spread a named record type, a map, or an object literal instead)".to_string())
                    }
                } else {
                    fields.iter().find_map(|(k, f)| (!spread_value_fits(f, val_ty)).then(|| format!(
                        "its field \"{k}\" has type `{f}`, not exactly `{val_ty}` — spread values are \
                         copied without conversion"
                    )))
                }
            }
            Type::Named(n) if depth < 8 => match self.env.lookup_type(n).filter(|d| d.params.is_empty()) {
                Some(d) if !matches!(&d.body, Type::Named(b) if b == n) => {
                    let body = d.body.clone();
                    self.map_spread_source_problem(&body, key_ty, val_ty, exact, depth + 1)
                }
                _ => if dynamic_ok { None } else { Some("its value types are not known statically".to_string()) },
            },
            Type::TypeVar(_) => if dynamic_ok { None } else {
                Some(if ty.is_any_val() {
                    "a dynamic `AnyVal` object can hold values of any type".to_string()
                } else {
                    "a generic or not-yet-inferred value can hold values of any type at runtime \
                     (spread it into a `{ String: AnyVal }`, or give it a concrete map type)".to_string()
                })
            },
            _ => Some("it is not a map or a record".to_string()),
        }
    }

    /// Record what a spread source `...e` (of type `ty`) contributes to a map literal: its key type
    /// (tagged `from_spread`) and its value type(s). Sound for every source shape:
    /// - `null` / the `Null` arm of a union: nothing (a null spread is a no-op, §3.3);
    /// - a typed map `{ K: V }`: key `K`, value `V`;
    /// - a record (incl. a non-generic named record): String keys, the join of its field types;
    /// - a union (e.g. of records): each member's contribution;
    /// - a dynamic `AnyVal` object, or any other source whose fields are not statically known
    ///   (e.g. a generic `T`): String keys and an `AnyVal` value type, so reads are dynamic rather
    ///   than mis-typed;
    /// - an unresolved inference variable: an error asking for an annotation (its key kind is
    ///   unknown, so neither a String nor an integer map would be sound).
    fn map_spread_contribution(
        &self,
        ty: &Type,
        span: Span,
        keys: &mut Vec<(Type, Span, bool)>,
        vals: &mut Vec<Type>,
        exact: bool,
        depth: u32,
    ) -> Result<(), Diagnostic> {
        match ty {
            Type::Null => {}
            Type::Map { key, value, .. } => { keys.push(((**key).clone(), span, true)); vals.push((**value).clone()); }
            Type::Object { fields, sealed, .. } => {
                // An EMPTY record type `{}` (e.g. an unannotated `reduce` accumulator seeded with
                // `{}`) says nothing about its runtime keys: pass it through as-is so the key
                // inference can ask for an annotation if the other keys are integers.
                keys.push((if fields.is_empty() { ty.clone() } else { Type::Str }, span, true));
                if fields.is_empty() || !(*sealed || exact) {
                    // An empty or ANONYMOUS (unsealed, non-literal) record type is OPEN: width
                    // subtyping lets the value carry extra fields of any type at runtime, so its
                    // values are only soundly readable dynamically.
                    vals.push(Type::TypeVar(u32::MAX));
                } else {
                    // Each field type on its own (not pre-joined: a join would widen `Int32` and
                    // `Int64` fields to `Int64` and hide that the `Int32` ones are stored narrow).
                    vals.extend(fields.values().cloned());
                }
            }
            Type::Union(vs) => {
                for v in vs {
                    self.map_spread_contribution(v, span, keys, vals, exact, depth)?;
                }
            }
            Type::Named(n) if depth < 8 => {
                let body = self.env.lookup_type(n).filter(|d| d.params.is_empty()).map(|d| d.body.clone());
                match body {
                    Some(b) if !matches!(&b, Type::Named(bn) if bn == n) => {
                        self.map_spread_contribution(&b, span, keys, vals, exact, depth + 1)?;
                    }
                    _ => { keys.push((Type::Str, span, true)); vals.push(Type::TypeVar(u32::MAX)); }
                }
            }
            Type::TypeVar(id) if !ty.is_any_val() && !(9001..u32::MAX).contains(id) => {
                return Err(Diagnostic::error(
                    span,
                    "cannot infer the type of this spread source — annotate it, e.g. \
                     `(acc: { Int32: V }, x) => { ...acc, [x]: … }`",
                ));
            }
            _ => { keys.push((Type::Str, span, true)); vals.push(Type::TypeVar(u32::MAX)); }
        }
        Ok(())
    }
}

/// The static type of a spread SOURCE as it exists at runtime: a checker-inserted `Coerce`
/// does not convert a map/record spread's entries, so look through it to the source type.
///
/// Only a TOP-LEVEL `Coerce` is looked through, deliberately: a `Coerce` nested inside an
/// `if`/`match` branch is not expected to reach here. `check_branch_against` only requires a
/// branch to be compatible with the expected type (it does not wrap map/record branches in a
/// `Coerce`), and the branch types flow into the `if`'s `result_type` unchanged. No program
/// reaching the nested case was found.
fn spread_source_bound(t: &TypedExpr) -> Type {
    let ty = match t {
        TypedExpr::Coerce { from, .. } => from.clone(),
        other => other.ty(),
    };
    crate::compat::record_bound_of(&ty).unwrap_or(ty)
}

/// True when a spread SOURCE expression's runtime fields are exactly its static record type's
/// declared fields: a record literal without spreads (or `null`, or an `if`/`else` of such).
/// Any other record-typed source may carry extra fields via structural width subtyping.
fn is_exact_record_source(t: &TypedExpr) -> bool {
    match t {
        TypedExpr::MakeObject { spreads, .. } => spreads.is_empty(),
        TypedExpr::NullLit(..) => true,
        TypedExpr::Coerce { expr, .. } => is_exact_record_source(expr),
        TypedExpr::If { then_br, else_br, .. } => is_exact_record_source(then_br) && is_exact_record_source(else_br),
        _ => false,
    }
}

/// True when a spread value of static type `t` already has the exact runtime representation of
/// a map value type `v` — spread values are merged verbatim, so no widening/conversion may be
/// needed (`Int32` into `Int64` would read back as the wrong number). `AnyVal` accepts anything
/// (read dynamically); a union `v` accepts any of its members; literal singletons share their
/// base type's representation.
fn spread_value_fits(t: &Type, v: &Type) -> bool {
    fn same_repr(t: &Type, v: &Type) -> bool {
        t == v
            || (matches!(t, Type::StrLit(_)) && matches!(v, Type::Str))
            || (matches!(t, Type::IntLit(_)) && matches!(v, Type::Int32))
    }
    if v.is_any_val() || t == v {
        return true;
    }
    match t {
        Type::Never => true,
        Type::Union(ts) => ts.iter().all(|m| spread_value_fits(m, v)),
        _ => match v {
            Type::Union(vs) => vs.iter().any(|m| same_repr(t, m)),
            _ => same_repr(t, v),
        },
    }
}

/// Classification of a map-literal key's type, for inferring a computed-key map's key type.
enum MapKeyClass {
    Str,
    /// An integer key, with its concrete integer member types (empty for an integer literal; a
    /// union of integer widths lists each width).
    Int(Vec<Type>),
    /// A quantified generic key type-parameter `<K>` (see resolve.rs's `{ K: V }` rule).
    Generic(Type),
    /// An unresolved inference variable.
    Unknown,
    /// An empty record type `{}` (only from a spread source): String-keyed if anything, but its
    /// key kind is really unknown.
    EmptyRecord,
    Bad,
}

fn classify_map_key(ty: &Type) -> MapKeyClass {
    match ty {
        Type::Str | Type::StrLit(_) => MapKeyClass::Str,
        t if t.is_integer() => MapKeyClass::Int(vec![t.clone()]),
        Type::IntLit(_) => MapKeyClass::Int(Vec::new()),
        Type::Union(vs) if !vs.is_empty() && vs.iter().all(|v| v.is_string_ish()) => MapKeyClass::Str,
        Type::Union(vs) if !vs.is_empty() && vs.iter().all(|v| v.is_int_map_key()) => {
            let mut members: Vec<Type> = Vec::new();
            for v in vs {
                if let Type::IntLit(_) = v {
                    // Literal members are range-checked against the inferred key type.
                    if !members.contains(v) { members.push(v.clone()); }
                } else if let MapKeyClass::Int(ms) = classify_map_key(v) {
                    for m in ms {
                        if !members.contains(&m) { members.push(m); }
                    }
                }
            }
            MapKeyClass::Int(members)
        }
        t if t.is_any_val() => MapKeyClass::Bad,
        Type::TypeVar(id) if (9001..u32::MAX).contains(id) => MapKeyClass::Generic(ty.clone()),
        Type::TypeVar(_) => MapKeyClass::Unknown,
        Type::Object { fields, .. } if fields.is_empty() => MapKeyClass::EmptyRecord,
        _ => MapKeyClass::Bad,
    }
}

/// Infer the key type `K` of a map literal with computed keys from its key types (static
/// literal keys, `[expr]` key expressions, and the key types of spread sources — each tagged
/// `from_spread`).
///
/// - all string-typed → `String`;
/// - all integer-typed → every spread map must have the SAME key type, which is then `K`, and
///   each other key must be assignable to it; with no spread map, `K` is the widening of the keys'
///   concrete integer types (`Int32` + `Int64` → `Int64`), or `Int32` for integer literals alone
///   (`Int64` if a literal doesn't fit `Int32`) — matching `{ 1: v }`;
/// - mixing string and integer keys, an incompatible integer key, or any other key type (Float,
///   Boolean, a record, a dynamic `AnyVal`, …) is an error — the same key domain as `{ K: V }`
///   index signatures; an unresolved key type is an error asking for an annotation.
fn infer_computed_map_key_type(keys: &[(Type, Span, bool)], span: Span) -> Result<Type, Diagnostic> {
    let mut saw_str = false;
    let mut saw_int = false;
    let mut spread_key: Option<(Type, Span)> = None;
    let mut generic: Option<Type> = None;
    let mut empty_record_spread: Option<Span> = None;
    let mut conflict_span: Option<Span> = None;
    // Integer keys that must fit `K`: (concrete member types, span, is-literal-value).
    let mut int_keys: Vec<(Type, Span)> = Vec::new();
    for (ty, key_span, from_spread) in keys {
        match classify_map_key(ty) {
            MapKeyClass::Str => {
                saw_str = true;
                // The first key whose kind conflicts with an earlier key is where we report.
                if saw_int { conflict_span.get_or_insert(*key_span); }
            }
            MapKeyClass::Int(members) => {
                saw_int = true;
                if saw_str { conflict_span.get_or_insert(*key_span); }
                if *from_spread {
                    if let Some((prev, _)) = &spread_key {
                        if prev != ty {
                            return Err(Diagnostic::error(
                                *key_span,
                                format!(
                                    "spread maps have different key types `{prev}` and `{ty}` — a map \
                                     literal has exactly one key type"
                                ),
                            ));
                        }
                    } else {
                        spread_key = Some((ty.clone(), *key_span));
                    }
                } else if members.is_empty() {
                    int_keys.push((ty.clone(), *key_span));
                } else {
                    for m in members {
                        int_keys.push((m, *key_span));
                    }
                }
            }
            MapKeyClass::Generic(t) => {
                if let Some(g) = &generic {
                    if g != &t {
                        return Err(Diagnostic::error(
                            *key_span,
                            format!("mixed key types in object literal: `{t}` and `{g}`"),
                        ));
                    }
                }
                generic = Some(t);
            }
            MapKeyClass::EmptyRecord => {
                empty_record_spread.get_or_insert(*key_span);
            }
            MapKeyClass::Unknown => {
                return Err(Diagnostic::error(
                    *key_span,
                    "cannot infer the type of this computed key — annotate it as String or an \
                     integer type (e.g. `(x: String) => { [x]: … }`)",
                ));
            }
            MapKeyClass::Bad => {
                let hint = if matches!(ty, Type::Float32 | Type::Float64) {
                    " (Float keys are not allowed — convert the key with `.toString()` or to an integer type)"
                } else if ty.is_any_val() {
                    " (a dynamic `AnyVal` key must first be converted to a String or an integer)"
                } else {
                    ""
                };
                return Err(Diagnostic::error(
                    *key_span,
                    format!(
                        "computed object key must be a String or an integer type, but it has type `{ty}`{hint}"
                    ),
                ));
            }
        }
    }
    if (saw_str && saw_int) || (generic.is_some() && (saw_str || saw_int)) {
        return Err(Diagnostic::error(
            conflict_span.unwrap_or(span),
            "mixed key types in object literal: cannot mix integer keys and string keys \
             (a map literal's keys — including spread sources — must all be Strings or all be integers)",
        ));
    }
    if let (Some(es), true) = (empty_record_spread, saw_int || generic.is_some()) {
        return Err(Diagnostic::error(
            es,
            "this spread source has the empty record type `{}`, so its keys are unknown — annotate \
             it with a map type, e.g. `(acc: { Int32: V }, x) => { ...acc, [x]: … }`",
        ));
    }
    if let Some(g) = generic {
        return Ok(g);
    }
    if !saw_int {
        return Ok(Type::Str);
    }
    let key_ty = if let Some((k, _)) = spread_key {
        k
    } else {
        let mut acc: Option<Type> = None;
        for (t, s) in &int_keys {
            if !t.is_integer() {
                continue;
            }
            acc = Some(match acc {
                None => t.clone(),
                Some(a) => match crate::widen::widen_numeric(&a, t) {
                    Some(w) if w.is_integer() => w,
                    _ => {
                        return Err(Diagnostic::error(
                            *s,
                            format!(
                                "integer keys of types `{a}` and `{t}` have no common integer key type — \
                                 convert them to one type"
                            ),
                        ))
                    }
                },
            });
        }
        acc.unwrap_or_else(|| {
            let fits_i32 = int_keys.iter().all(|(t, _)| match t {
                Type::IntLit(n) => i32::try_from(*n).is_ok(),
                _ => true,
            });
            if fits_i32 { Type::Int32 } else { Type::Int64 }
        })
    };
    for (t, s) in &int_keys {
        // An integer-literal key must be in range for the key type's width and signedness
        // (`compat` accepts any `IntLit` → integer, so `300` / `-1` into `{ UInt8: V }` would
        // otherwise be silently truncated at runtime).
        if let Type::IntLit(n) = t {
            check_int_literal_fits(*n, &key_ty, *s).map_err(|_| {
                Diagnostic::error(
                    *s,
                    format!("integer key {n} is out of range for this map's key type `{key_ty}`"),
                )
            })?;
            continue;
        }
        if !crate::compat::is_compatible(t, &key_ty) {
            return Err(Diagnostic::error(
                *s,
                format!("a key of type `{t}` does not fit this map's key type `{key_ty}`"),
            ));
        }
    }
    Ok(key_ty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::Checker;

    fn join(then_ty: Type, else_ty: Type) -> Type {
        Checker::new().join_branch_types(then_ty, else_ty)
    }

    /// Arm 3: exactly one `Null` branch forms a union with the value-producing branch.
    #[test]
    fn null_and_concrete_forms_union() {
        let result = join(Type::Null, Type::Bool);
        assert_eq!(result, Type::Union(vec![Type::Null, Type::Bool]));

        let result = join(Type::Bool, Type::Null);
        assert_eq!(result, Type::Union(vec![Type::Bool, Type::Null]));
    }

    /// Arm 3 exception: `Null × AnyVal` collapses to `AnyVal` (AnyVal subsumes Null).
    #[test]
    fn null_and_anyval_collapses_to_anyval() {
        let any_val = Type::TypeVar(u32::MAX);
        assert_eq!(join(Type::Null, any_val.clone()), any_val.clone());
        assert_eq!(join(any_val.clone(), Type::Null), any_val);
    }

    /// Arm 1: `Never[]` (empty-array bottom) yields to a non-empty-array branch.
    #[test]
    fn empty_array_branch_yields_to_real_array() {
        let never_arr = Type::Array(Box::new(Type::Never));
        let string_arr = Type::Array(Box::new(Type::Str));
        // then=Never[], else=String[] → String[]
        assert_eq!(join(never_arr.clone(), string_arr.clone()), string_arr.clone());
        // then=String[], else=Never[] → String[]
        assert_eq!(join(string_arr.clone(), never_arr.clone()), string_arr);
        // both Never[] → Never[] (unchanged)
        assert_eq!(join(never_arr.clone(), never_arr.clone()), never_arr);
    }

    /// Arm 2: two DISTINCT quantified generic params form a union, not a collapse.
    #[test]
    fn distinct_generic_params_form_union() {
        let t = Type::TypeVar(9001);
        let d = Type::TypeVar(9002);
        let result = join(t.clone(), d.clone());
        assert_eq!(result, Type::Union(vec![t, d]));
    }

    /// Arm 2 does NOT fire for the same generic param on both sides (T | T → T).
    #[test]
    fn same_generic_param_collapses() {
        let t = Type::TypeVar(9001);
        // types_compatible is permissive on non-MAX TypeVars → arm 5 picks else_ty = t
        let result = join(t.clone(), t.clone());
        assert_eq!(result, t);
    }

    /// Arm 4: `AnyVal` (TypeVar(u32::MAX)) × concrete → result is `AnyVal`.
    #[test]
    fn anyval_and_concrete_yields_anyval() {
        let any_val = Type::TypeVar(u32::MAX);
        assert_eq!(join(any_val.clone(), Type::Bool), any_val.clone());
        assert_eq!(join(Type::Int32, any_val.clone()), any_val.clone());
    }

    /// Arm 4: unsolved inference TypeVar (id < 9000, not u32::MAX, not solved) × concrete → AnyVal.
    #[test]
    fn unsolved_inference_var_and_concrete_yields_anyval() {
        // A fresh Checker has an empty solved_type_vars map, so TypeVar(42) is unsolved.
        let unsolved = Type::TypeVar(42);
        let result = join(unsolved, Type::Bool);
        assert_eq!(result, Type::TypeVar(u32::MAX));
    }

    /// Arm 5: standard subtype collapse — Bool ⊆ Bool → Bool.
    #[test]
    fn compatible_types_collapse() {
        assert_eq!(join(Type::Bool, Type::Bool), Type::Bool);
        assert_eq!(join(Type::Int32, Type::Int32), Type::Int32);
    }

    /// Arm 6: unrelated concrete types form a union.
    #[test]
    fn unrelated_types_form_union() {
        let result = join(Type::Bool, Type::Str);
        assert_eq!(result, Type::Union(vec![Type::Bool, Type::Str]));
    }
}

/// Does `ty` mention a function type anywhere (an array of callbacks, a record of them, a function itself)?
pub(crate) fn type_mentions_function(ty: &Type) -> bool {
    match ty {
        Type::Function { .. } => true,
        Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Stream(t) | Type::Promise(t) => type_mentions_function(t),
        Type::Map { key, value, .. } => type_mentions_function(key) || type_mentions_function(value),
        Type::FixedArray(ts) | Type::Union(ts) | Type::Opaque(_, ts) => ts.iter().any(type_mentions_function),
        Type::Object { fields, .. } => fields.values().any(type_mentions_function),
        _ => false,
    }
}

/// True when a spread source holds exactly the fields its static type lists: a sealed record (named
/// or literal-typed), `Null`, or a union of those. Any other source may carry fields its type does
/// not name.
fn spread_holds_exactly_its_type(t: &Type) -> bool {
    match t {
        Type::Null => true,
        Type::Union(ts) => ts.iter().all(spread_holds_exactly_its_type),
        other => Type::sealed_fields(other).is_some(),
    }
}

/// Whether `t` mentions type parameters of the body being checked, and no unsolved variable.
fn names_own_params(t: &Type) -> bool {
    t.contains_generic_var() && !crate::compat::contains_free_type_var(t)
}

/// Whether a value of type `from` puts an `AnyVal` where `to` has a type parameter.
fn anyval_meets_param(from: &Type, to: &Type) -> bool {
    match (from, to) {
        (f, t) if f.is_any_val() => t.contains_generic_var(),
        (Type::Array(f), Type::Array(t)) => anyval_meets_param(f, t),
        (Type::Map { value: f, .. }, Type::Map { value: t, .. }) => anyval_meets_param(f, t),
        (Type::FixedArray(f), Type::FixedArray(t)) => f.iter().zip(t).any(|(f, t)| anyval_meets_param(f, t)),
        (Type::Object { fields: f, .. }, Type::Object { fields: t, .. }) => {
            t.iter().any(|(name, t)| f.get(name).is_some_and(|f| anyval_meets_param(f, t)))
        }
        (f, Type::Union(ts)) => ts.iter().any(|t| anyval_meets_param(f, t)),
        (Type::Union(fs), t) => fs.iter().any(|f| anyval_meets_param(f, t)),
        _ => false,
    }
}

/// An `AnyVal` stored as a type parameter is checked against the type the parameter is instantiated at.
fn check_dynamic_element(value: TypedExpr, elem: &Type) -> TypedExpr {
    let from = value.ty();
    if !from.is_any_val() || elem.is_any_val() || !elem.contains_type_var() {
        return value;
    }
    let span = value.span();
    // Lowering drops the shape check where the instantiated type only needs the value's kind.
    let checked = TypedExpr::FromJson { check: true, tested: false, target: elem.clone(), value: Box::new(value), result_type: from.clone(), named_defs: Vec::new(), span };
    TypedExpr::Coerce { span, expr: Box::new(checked), from, to: elem.clone() }
}

/// What a literal is seen to hold under a key before its value is checked.
/// The members of `want` that could hold `value`: of a record, map or list literal, those that are
/// not scalars.
fn types_that_hold<'t>(value: &Expr, want: &'t Type) -> Vec<&'t Type> {
    let container = matches!(value, Expr::Object(..) | Expr::Array(..));
    match want {
        Type::Union(members) if container => members
            .iter()
            .filter(|m| !matches!(m, Type::Null | Type::Bool | Type::Str | Type::StrLit(_) | Type::IntLit(_)) && !m.is_numeric())
            .collect(),
        other => vec![other],
    }
}

/// Whether `value` is written out entirely: no name, call or function anywhere in it.
fn is_literal_data(value: &Expr) -> bool {
    match value {
        Expr::Object(fields, ..) => fields.iter().all(|field| match field {
            ObjectField::Pair(Expr::StringLit(..), value) => is_literal_data(value),
            _ => false,
        }),
        Expr::Array(elements, ..) => elements.iter().all(|element| match element {
            ArrayElement::Expr(element) => is_literal_data(element),
            ArrayElement::Spread(_) => false,
        }),
        Expr::IntLit(..) | Expr::FloatLit(..) | Expr::StringLit(..) | Expr::BoolLit(..) | Expr::NullLit(..) => true,
        _ => false,
    }
}

#[derive(Clone)]
enum Written {
    Str(String),
    Int(i64),
    Other,
}

impl Written {
    fn of(value: &Expr) -> Self {
        match value {
            Expr::StringLit(s, _) => Written::Str(s.clone()),
            other => extract_int_key(other).map_or(Written::Other, Written::Int),
        }
    }

    fn of_type(ty: &Type) -> Self {
        match ty {
            Type::StrLit(s) => Written::Str(s.clone()),
            Type::IntLit(n) => Written::Int(*n),
            _ => Written::Other,
        }
    }
}

/// Whether `value` is a function whose parameters or return differ from those of the function `want`
/// holds.
fn typed_otherwise_as_function(value: &Type, want: &Type) -> bool {
    let want = match want {
        Type::Union(members) => {
            let mut functions = members.iter().filter(|m| matches!(m, Type::Function { .. }));
            match (functions.next(), functions.next()) {
                (Some(only), None) => only,
                _ => return false,
            }
        }
        _ => want,
    };
    let (
        Type::Function { params: have, ret: made, opaque: false, .. },
        Type::Function { params, ret, opaque: false, .. },
    ) = (value, want)
    else {
        return false;
    };
    (have != params || made != ret) && !want.contains_type_var() && !value.contains_type_var()
}

/// Whether `read`, of type `ty`, is an entry of an empty `{}` that nothing gave a value type.
fn reads_from_untyped_empty_object(read: &TypedExpr, ty: &Type) -> bool {
    let (TypedExpr::Index { object, .. } | TypedExpr::FieldGet { object, .. }) = read else { return false };
    matches!(ty, Type::TypeVar(_)) && !ty.is_any_val()
        && matches!(&object.ty(), Type::Object { fields, .. } if fields.is_empty())
}
