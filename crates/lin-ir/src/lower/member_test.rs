//! `v is T` where `v`'s static type is a union and `T` a record: the value already is one of the
//! union's members, so which fields it carries usually answers the test without walking it.
//!
//! - A value lacking a required field of `T` is not a `T`. This trusts nothing but the value.
//! - A value that no member outside `T` could be is a `T`. A member whose every value is a `T`
//!   needs no ruling out; any other is ruled out by a required field the value lacks, or holds as
//!   another kind.
//! - A generic write can leave a literal field holding another string (#1290), and a tagged member
//!   can reach a list with a field of the wrong type (#1310). So a `T` with a literal is never
//!   answered "yes" from its fields, and a member with one is ruled out only by the absence of its
//!   literal fields.
//! - The walk also gives an unshaped list or map in the fields it visits the shape its owner
//!   declares. A value with such a field takes the walk whatever its fields say.
//! - Anything else, such as a value carrying the fields of two members, takes the full walk.

use super::match_::{lower_object_pattern_test, resolve_object_fields, variant_has_type_var, PatternTest};
use super::*;

type Fields = indexmap::IndexMap<String, Type>;

pub(super) struct MemberTest {
    keys: Vec<String>,
    wanted: TypedPattern,
    /// The members the value must not look like for `wanted`'s fields to decide the test. `None`
    /// when the fields can never decide it.
    others: Option<Vec<TypedPattern>>,
}

/// Keeps the kind test only of the fields `other` declares at another type, the only ones whose kind
/// tells the two apart.
fn telling<'a>(shape: Vec<(&'a String, Option<Type>)>, own: &Fields, others: &[&Fields]) -> Vec<(&'a String, Option<Type>)> {
    shape
        .into_iter()
        .map(|(key, kind)| {
            let differs = others.iter().any(|o| o.get(key.as_str()).is_some_and(|t| *t != own[key.as_str()]));
            (key, kind.filter(|_| differs))
        })
        .collect()
}

/// The fields a record of type `fields` always carries, each with the kind to test where one test
/// tells it.
fn shape(fields: &Fields) -> Vec<(&String, Option<Type>)> {
    fields
        .iter()
        .filter(|(_, ty)| !admits_absence(ty))
        .map(|(key, ty)| (key, matches!(ty, Type::Str | Type::Bool).then(|| ty.clone())))
        .collect()
}

fn is_scalar(ty: &Type) -> bool {
    match ty {
        Type::Union(members) => members.iter().all(is_scalar),
        _ => ty.is_numeric() || matches!(ty, Type::Bool | Type::Str | Type::Null),
    }
}

fn admits_absence(ty: &Type) -> bool {
    match ty {
        Type::Null | Type::TypeVar(_) => true,
        Type::Union(members) => members.iter().any(admits_absence),
        _ => ty.is_any_val(),
    }
}

fn pattern(shape: &[(&String, Option<Type>)]) -> TypedPattern {
    let span = Span::dummy();
    let fields = shape
        .iter()
        .map(|(key, kind)| TypedPatternField {
            key: (*key).clone(),
            binding_slot: None,
            value_pattern: None,
            type_test: kind.clone().map(|k| Box::new(TypedPattern::TypeCheck(k, span))),
            ty: kind.clone().unwrap_or(Type::Null),
            key_declared: true,
        })
        .collect();
    TypedPattern::Object { fields, rest: None, span }
}

/// The members of the union `ty`, through aliases and nested unions.
pub(super) fn members(ty: &Type, named_defs: &[(String, Type)], depth: usize, out: &mut Vec<Type>) -> bool {
    if depth > 16 {
        return false;
    }
    match ty {
        Type::Union(vs) => vs.iter().all(|v| members(v, named_defs, depth + 1, out)),
        Type::Named(name) => {
            let body = named_defs.iter().find(|(n, _)| n == name).map(|(_, b)| b.clone()).or_else(|| Type::alias_body(name));
            body.is_some_and(|b| members(&b, named_defs, depth + 1, out))
        }
        other => {
            out.push(other.clone());
            true
        }
    }
}

/// The fields whose absence rules a value out of a member that holds a literal.
fn tagged_shape(fields: &Fields) -> Vec<(&String, Option<Type>)> {
    let all: Vec<_> = shape(fields).into_iter().map(|(key, _)| (key, None)).collect();
    let tags: Vec<_> = all.iter().filter(|(key, _)| is_literal(&fields[key.as_str()])).cloned().collect();
    if tags.is_empty() { all } else { tags }
}

fn is_literal(ty: &Type) -> bool {
    match ty {
        Type::StrLit(_) | Type::IntLit(_) => true,
        Type::Union(members) => members.iter().all(is_literal),
        _ => false,
    }
}

/// Whether a test for `ty` compares a value with a literal.
fn holds_literal(ty: &Type, named_defs: &[(String, Type)], seen: &mut Vec<String>) -> bool {
    match ty {
        Type::StrLit(_) | Type::IntLit(_) => true,
        Type::Object { fields, .. } => fields.values().any(|t| holds_literal(t, named_defs, seen)),
        Type::Array(t) | Type::Iterator(t) | Type::Stream(t) => holds_literal(t, named_defs, seen),
        Type::Map { value, .. } => holds_literal(value, named_defs, seen),
        Type::FixedArray(ts) | Type::Union(ts) => ts.iter().any(|t| holds_literal(t, named_defs, seen)),
        Type::Named(name) if !seen.contains(name) => {
            seen.push(name.clone());
            let body = named_defs.iter().find(|(n, _)| n == name).map(|(_, b)| b.clone()).or_else(|| Type::alias_body(name));
            body.is_none_or(|b| holds_literal(&b, named_defs, seen))
        }
        _ => false,
    }
}

pub(super) fn member_test(scrut_ty: &Type, target: &Type, named_defs: &[(String, Type)]) -> Option<MemberTest> {
    let mut scrut = Vec::new();
    if !members(scrut_ty, named_defs, 0, &mut scrut) || scrut.len() < 2 {
        return None;
    }
    if variant_has_type_var(target, named_defs, &mut Vec::new()) {
        return None;
    }
    let wanted = resolve_object_fields(target, named_defs).filter(|f| !f.is_empty())?;
    let records: Vec<&Fields> =
        scrut.iter().filter_map(|m| if let Type::Object { fields, .. } = m { Some(&**fields) } else { None }).collect();
    let wanted_shape = telling(shape(wanted), wanted, &records);
    let others = (|| {
        if holds_literal(target, named_defs, &mut Vec::new()) {
            return None;
        }
        let mut others = Vec::new();
        for member in &scrut {
            match member {
                Type::Object { fields, .. } => {
                    let literal = fields.values().any(|t| holds_literal(t, named_defs, &mut Vec::new()));
                    // A record may carry fields its type does not declare, so only declared ones
                    // count: `wanted` takes every such member when it declares all of them.
                    if !literal
                        && wanted.keys().all(|k| fields.contains_key(k))
                        && lin_check::exhaustiveness::takes_every_value(wanted, fields, named_defs, false)
                    {
                        continue;
                    }
                    let other = if literal { tagged_shape(fields) } else { telling(shape(fields), fields, &[wanted]) };
                    // Every value shaped like `wanted` would look like this member too.
                    let implied = |(key, kind): &(&String, Option<Type>)| wanted_shape.iter().any(|(k, held)| k == key && (kind.is_none() || kind == held));
                    // The test of `wanted`'s fields has already passed for the implied ones.
                    let rest: Vec<_> = other.into_iter().filter(|field| !implied(field)).collect();
                    if rest.is_empty() {
                        return None;
                    }
                    others.push(pattern(&rest));
                }
                Type::Null | Type::Bool | Type::Str | Type::StrLit(_) | Type::IntLit(_) | Type::Array(_) | Type::FixedArray(_) => {}
                other if other.is_numeric() => {}
                _ => return None,
            }
        }
        Some(others)
    })();
    // A walk changes nothing under a field `wanted` declares a scalar. A tagged member can hold
    // another type there (#1310).
    let tagged = scrut.iter().any(|m| holds_literal(m, named_defs, &mut Vec::new()));
    let keys = wanted.iter().filter(|(_, t)| tagged || !is_scalar(t)).map(|(key, _)| key.clone()).collect();
    // A field every record member requires is there, so only its kind can be in question. One test
    // stays, to refuse the members that are not records.
    let guaranteed = |key: &str| records.iter().all(|fields| fields.get(key).is_some_and(|t| !admits_absence(t)));
    let mut tested: Vec<_> = wanted_shape.iter().filter(|(key, kind)| kind.is_some() || !guaranteed(key)).cloned().collect();
    if tested.is_empty() {
        tested.extend(wanted_shape.first().cloned());
    }
    Some(MemberTest { keys, wanted: pattern(&tested), others })
}

fn shallow(test: &TypedPattern, scrut: Temp, scrut_ty: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    match lower_object_pattern_test(test, scrut, scrut_ty, false, builder, ctx) {
        PatternTest::Cond(c) => c,
        PatternTest::Always => builder.const_temp(Const::Bool(true)),
    }
}

/// Emits `test`, calling `walk` for the values the fields do not decide.
pub(super) fn emit_member_test(
    test: &MemberTest,
    scrut: Temp,
    scrut_ty: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
    walk: impl FnOnce(&mut FuncBuilder) -> Temp,
) -> Temp {
    let join = builder.alloc_block("is_member_join");
    let no = builder.alloc_block("is_member_no");
    let walk_block = builder.alloc_block("is_member_walk");
    let mut incomings = Vec::new();
    let branch = |cond: Temp, then_block: Option<BlockId>, else_block: Option<BlockId>, builder: &mut FuncBuilder| {
        let next = builder.alloc_block("is_member_next");
        builder.terminate(Terminator::CondJump {
            cond,
            then_block: then_block.unwrap_or(next),
            else_block: else_block.unwrap_or(next),
        });
        builder.switch_to(next);
    };
    let boxed = super::match_::boxed_for_walk(scrut, builder);
    for key in &test.keys {
        let key = builder.const_temp(Const::Str(key.clone()));
        let settled = builder.alloc_temp(Type::Bool);
        builder.emit(Instruction::Call {
            dst: settled,
            callee: CallTarget::Named("lin_value_field_settled".to_string()),
            args: vec![boxed, key],
            ret_ty: Type::Bool,
        });
        branch(settled, None, Some(walk_block), builder);
    }
    let has_wanted = shallow(&test.wanted, scrut, scrut_ty, builder, ctx);
    branch(has_wanted, None, Some(no), builder);
    if let Some(others) = &test.others {
        for other in others {
            let looks_like = shallow(other, scrut, scrut_ty, builder, ctx);
            branch(looks_like, Some(walk_block), None, builder);
        }
        let yes = builder.const_temp(Const::Bool(true));
        incomings.push((yes, builder.current_block));
        builder.terminate(Terminator::Jump(join));
    } else {
        builder.terminate(Terminator::Jump(walk_block));
    }
    builder.switch_to(walk_block);
    let walked = walk(builder);
    incomings.push((walked, builder.current_block));
    builder.terminate(Terminator::Jump(join));
    builder.switch_to(no);
    let failed = builder.const_temp(Const::Bool(false));
    incomings.push((failed, builder.current_block));
    builder.terminate(Terminator::Jump(join));
    builder.switch_to(join);
    let dst = builder.alloc_temp(Type::Bool);
    builder.emit(Instruction::Phi { dst, ty: Type::Bool, incomings });
    dst
}
