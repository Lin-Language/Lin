//! Union-typed values whose box never leaves the function, so codegen can hold them in stack storage
//! instead of allocating a box: element reads, and values boxed on the way into a join.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;
use lin_parse::ast::BinOp;

use crate::append_borrow::Keeps;
use crate::ir::*;
use crate::liveness::Liveness;
use crate::liveness::{instr_use_def, terminator_uses};
use crate::repr::Repr;

/// The destinations of the union-typed list and tuple `Index` instructions, `AnyVal` reads by key or
/// position, `at` reads and map walk reads of `func` whose box is only read, then released on every path. The box holds its own reference either way, so whether the list changes in
/// between does not matter.
pub fn elem_scratch_temps(func: &LinFunction) -> HashSet<Temp> {
    let mut defs: HashMap<Temp, (usize, usize)> = HashMap::new();
    for (b, block) in func.blocks.iter().enumerate() {
        for (i, instr) in block.instructions.iter().enumerate() {
            let read = match instr {
                Instruction::Index { dst, obj_ty: Type::Array(_) | Type::FixedArray(_), result_ty, .. } => Some((dst, result_ty)),
                Instruction::Index { dst, obj_ty, key_ty, result_ty, .. }
                    if obj_ty.is_any_val()
                        && result_ty.is_any_val()
                        && (matches!(key_ty, Type::Str | Type::StrLit(_)) || key_ty.is_integer()) =>
                {
                    Some((dst, result_ty))
                }
                Instruction::Call { dst, callee: CallTarget::Named(name), ret_ty, .. } if in_registers(name).is_some() => {
                    Some((dst, ret_ty))
                }
                _ => None,
            };
            if let Some((dst, ty)) = read {
                if is_union(ty) && matches!(func.repr_of(*dst), Repr::Boxed(_) | Repr::Unknown) {
                    defs.insert(*dst, (b, i));
                }
            }
        }
    }
    if defs.is_empty() {
        return HashSet::new();
    }
    for block in &func.blocks {
        for instr in &block.instructions {
            for used in instr_use_def(instr).0 {
                if defs.contains_key(&used) && !only_reads(instr, used) {
                    defs.remove(&used);
                }
            }
        }
        if !matches!(block.terminator, Terminator::Switch { .. }) {
            for used in terminator_uses(&block.terminator) {
                defs.remove(&used);
            }
        }
    }
    let at: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    defs.retain(|&temp, &mut def| released_on_every_path(func, &at, temp, def));
    defs.into_keys().collect()
}

/// The list element reads of `reads` ([`elem_scratch_temps`]) asked nothing but their tag: each use is
/// an `is` the tag decides, or a comparison with `null`. Codegen can copy the tag alone out of the
/// slot, which holds no reference and is unaffected by later writes.
pub fn tag_only_elem_temps(func: &LinFunction, reads: &HashSet<Temp>) -> HashSet<Temp> {
    let mut only: HashSet<Temp> = HashSet::new();
    let mut nulls: HashSet<Temp> = HashSet::new();
    for instr in func.blocks.iter().flat_map(|b| &b.instructions) {
        match instr {
            Instruction::Index { dst, obj_ty: Type::Array(_), key_ty, .. } if reads.contains(dst) && key_ty.is_integer() => {
                only.insert(*dst);
            }
            Instruction::Const { dst, val: Const::Null } => {
                nulls.insert(*dst);
            }
            _ => {}
        }
    }
    for instr in func.blocks.iter().flat_map(|b| &b.instructions) {
        for used in instr_use_def(instr).0 {
            let asks_tag = match instr {
                Instruction::IsType { ty, .. } => decided_by_tag(ty),
                Instruction::Binary { op: BinOp::Eq | BinOp::NotEq, lhs, rhs, .. } => {
                    nulls.contains(if *lhs == used { rhs } else { lhs })
                }
                Instruction::Release { .. } => true,
                _ => false,
            };
            if !asks_tag {
                only.remove(&used);
            }
        }
    }
    only
}

/// Whether `is ty` reads nothing of a box but its tag. A map is told by its keys and a handle by its
/// kind word.
fn decided_by_tag(ty: &Type) -> bool {
    match ty {
        Type::Union(members) => members.iter().all(decided_by_tag),
        Type::Map { key, .. } => key.is_integer(),
        Type::Opaque(..) => false,
        _ => true,
    }
}

/// The values of each join (`Phi`, and the `Copy`/`Bind` aliases around it) that can live in stack
/// storage: every value that may flow in is boxed here or is `Null`, every use only reads the box, and
/// no value is boxed while an earlier one from the same stack slot is still to be read.
pub fn join_scratch_temps(func: &LinFunction) -> HashSet<Temp> {
    enum Def {
        Boxes,
        Nothing,
        Joins(Vec<Temp>),
    }
    let mut defs: HashMap<Temp, (Def, usize, usize)> = HashMap::new();
    let mut joins = false;
    for (b, block) in func.blocks.iter().enumerate() {
        for (i, instr) in block.instructions.iter().enumerate() {
            let (dst, def) = match instr {
                Instruction::Phi { dst, ty, incomings } if is_union(ty) => {
                    joins = true;
                    (*dst, Def::Joins(incomings.iter().map(|(t, _)| *t).collect()))
                }
                Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => (*dst, Def::Joins(vec![*src])),
                // The same box under a narrower or wider union.
                Instruction::Coerce { dst, src, from_ty, to_ty }
                    if is_union(from_ty) && is_union(to_ty) && is_plain_union(to_ty) && lin_check::compat::number_retags(from_ty, to_ty) == 0 =>
                {
                    (*dst, Def::Joins(vec![*src]))
                }
                Instruction::Const { dst, val: Const::Null } => (*dst, Def::Nothing),
                Instruction::Coerce { dst, from_ty: Type::Null, to_ty, .. } if is_union(to_ty) => (*dst, Def::Nothing),
                Instruction::Coerce { dst, src, from_ty, to_ty }
                    if is_union(to_ty) && boxes_on_stack(from_ty) && !matches!(func.repr_of(*src), Repr::FlatBox { .. }) =>
                {
                    (*dst, Def::Boxes)
                }
                Instruction::Call { dst, callee: CallTarget::Named(name), ret_ty, .. }
                    if in_registers(name).is_some() && is_union(ret_ty) =>
                {
                    (*dst, Def::Boxes)
                }
                _ => continue,
            };
            if matches!(func.repr_of(dst), Repr::Boxed(_) | Repr::Unknown) {
                defs.insert(dst, (def, b, i));
            }
        }
    }
    if !joins {
        return HashSet::new();
    }

    // Values that reach one another through a join stand or fall together.
    let mut group: HashMap<Temp, Temp> = HashMap::new();
    fn root(group: &mut HashMap<Temp, Temp>, t: Temp) -> Temp {
        let parent = *group.get(&t).unwrap_or(&t);
        if parent == t {
            return t;
        }
        let r = root(group, parent);
        group.insert(t, r);
        r
    }
    let mut flows: HashMap<Temp, Vec<Temp>> = HashMap::new();
    for (&dst, (def, ..)) in &defs {
        if let Def::Joins(sources) = def {
            for &src in sources {
                flows.entry(src).or_default().push(dst);
                let (a, b) = (root(&mut group, src), root(&mut group, dst));
                group.insert(a, b);
            }
        }
    }

    let mut bad: HashSet<Temp> = HashSet::new();
    for (def, ..) in defs.values() {
        if let Def::Joins(sources) = def {
            for src in sources {
                if !defs.contains_key(src) {
                    bad.insert(root(&mut group, *src));
                }
            }
        }
    }
    for (temp, _) in &func.params {
        bad.insert(root(&mut group, *temp));
    }
    for block in &func.blocks {
        for instr in &block.instructions {
            for used in instr_use_def(instr).0 {
                let joined = instr_use_def(instr).1.iter().any(|d| matches!(defs.get(d), Some((Def::Joins(_), ..))));
                // A callee may hand a box back as its result, so a joined box stays on the heap
                // when it is passed to a call.
                let call = matches!(instr, Instruction::Call { .. } | Instruction::CallIntrinsic { .. });
                if !joined && !matches!(instr, Instruction::Retain { .. }) && (call || !only_reads(instr, used)) {
                    bad.insert(root(&mut group, used));
                }
            }
        }
        if !matches!(block.terminator, Terminator::Switch { .. }) {
            for used in terminator_uses(&block.terminator) {
                bad.insert(root(&mut group, used));
            }
        }
    }

    let liveness = Liveness::compute(func);
    let has_join: HashSet<Temp> = flows.values().flatten().map(|&t| root(&mut group, t)).collect();
    for (&temp, (def, b, i)) in &defs {
        if !matches!(def, Def::Boxes) {
            continue;
        }
        // Every temp that may come to point at this value's slot.
        let mut holders = vec![temp];
        let mut seen: HashSet<Temp> = HashSet::from([temp]);
        while let Some(t) = holders.pop() {
            for &next in flows.get(&t).into_iter().flatten() {
                if seen.insert(next) {
                    holders.push(next);
                }
            }
        }
        if seen.iter().any(|&t| liveness.is_live_before(func.blocks[*b].id, *i, t)) {
            bad.insert(root(&mut group, temp));
        }
    }

    defs.keys()
        .copied()
        .filter(|&t| {
            let r = root(&mut group, t);
            has_join.contains(&r) && !bad.contains(&r)
        })
        .collect()
}

/// A union, or `AnyVal`, that a box enters unchanged: nothing in it has a form other than its box.
fn is_plain_union(ty: &Type) -> bool {
    ty.is_any_val()
        || matches!(ty, Type::Union(members) if members.iter().all(|m| matches!(m, Type::Null | Type::Str | Type::StrLit(_)) || boxes_on_stack_scalar(m)))
}

fn boxes_on_stack_scalar(ty: &Type) -> bool {
    matches!(ty, Type::Bool | Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::Float64)
}

/// Whether a value of type `ty` is boxed by writing its tag and word, with no allocation beyond the box.
fn boxes_on_stack(ty: &Type) -> bool {
    boxes_on_stack_scalar(ty)
        || matches!(ty, Type::Str | Type::StrLit(_) | Type::Array(_) | Type::Map { .. } | Type::Object { sealed: false, .. })
}

/// What the functions of a module may write.
pub struct HeapEffects(crate::rc_elide::Writes);

impl HeapEffects {
    pub fn of(module: &LinModule) -> HeapEffects {
        HeapEffects(crate::rc_elide::Writes::build(module))
    }
}

/// The reads of `reads` ([`elem_scratch_temps`]) that need no reference of their own: from the read to
/// every release of it nothing may write or free what a borrowed view points into
/// ([`crate::rc_insert::clobbers`], or a call to a function that leaves the heap alone), and nothing but
/// strings is released, so the container lives on.
pub fn borrowed_elem_temps(func: &LinFunction, reads: &HashSet<Temp>, effects: &HeapEffects) -> HashSet<Temp> {
    let at: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    let mut defs: HashMap<Temp, (usize, usize)> = HashMap::new();
    for (b, block) in func.blocks.iter().enumerate() {
        for (i, instr) in block.instructions.iter().enumerate() {
            for d in instr_use_def(instr).1 {
                if reads.contains(&d) {
                    defs.insert(d, (b, i));
                }
            }
        }
    }
    // A shell freed on its own means the value's reference went to someone else.
    let moved: HashSet<Temp> = func
        .blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .filter_map(|i| match i {
            Instruction::FreeBoxShell { val } => Some(*val),
            _ => None,
        })
        .collect();
    let kept = |temp: Temp, instr: &Instruction| match instr {
        Instruction::Release { val, ty } => *val == temp || matches!(ty, Type::Str | Type::StrLit(_)),
        Instruction::Retain { val, .. } => *val != temp,
        Instruction::FreeBoxShell { .. } => true,
        _ => effects.0.call_leaves_heap(&func.temp_types, instr) || !crate::rc_insert::clobbers(&func.temp_types, instr),
    };
    let keeps = Keeps::new(func, &effects.0);
    defs.into_iter()
        .filter(|&(temp, def)| !moved.contains(&temp) && until_released(func, &at, temp, def, |instr| kept(temp, instr) || keeps.keeps(temp, instr)))
        .map(|(temp, _)| temp)
        .collect()
}

/// The reads of a whole record out of a list, `list[i]`, whose record needs no reference of its own: it is only
/// read and handed to functions, and from the read to its release nothing may write or free anything, as for
/// [`borrowed_elem_temps`].
pub fn borrowed_record_reads(func: &LinFunction, effects: &HeapEffects) -> HashSet<Temp> {
    let mut defs: HashMap<Temp, (usize, usize)> = HashMap::new();
    for (b, block) in func.blocks.iter().enumerate() {
        for (i, instr) in block.instructions.iter().enumerate() {
            if let Instruction::Index { dst, object, key_ty, obj_ty: Type::Array(_), result_ty, .. } = instr {
                if key_ty.is_integer()
                    && Type::sealed_fields(result_ty).is_some()
                    && func.repr_of(*object).packed_sealed_array_layout().is_some()
                    && !func.borrows_record(*object, key_ty, result_ty)
                {
                    defs.insert(*dst, (b, i));
                }
            }
        }
    }
    for block in &func.blocks {
        for instr in &block.instructions {
            for used in instr_use_def(instr).0 {
                if defs.contains_key(&used) && !reads_record(instr, used) {
                    defs.remove(&used);
                }
            }
        }
        for used in terminator_uses(&block.terminator) {
            defs.remove(&used);
        }
    }
    if defs.is_empty() {
        return HashSet::new();
    }
    let at: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    let keeps = Keeps::new(func, &effects.0);
    // Releasing another borrowed record drops no reference, so the sets stand or fall together.
    loop {
        let before = defs.len();
        let failed: Vec<Temp> = defs
            .iter()
            .filter(|&(&temp, &def)| {
                !until_released(func, &at, temp, def, |instr| match instr {
                    Instruction::Release { val, ty } => {
                        *val == temp || defs.contains_key(val) || matches!(ty, Type::Str | Type::StrLit(_))
                    }
                    _ => effects.0.call_leaves_heap(&func.temp_types, instr) || !crate::rc_insert::clobbers(&func.temp_types, instr) || keeps.keeps(temp, instr),
                })
            })
            .map(|(&temp, _)| temp)
            .collect();
        for temp in failed {
            defs.remove(&temp);
        }
        if defs.len() == before {
            return defs.into_keys().collect();
        }
    }
}

/// Whether `instr` leaves the record `t` with its holder: it reads it, passes it to a function, or releases it.
fn reads_record(instr: &Instruction, t: Temp) -> bool {
    match instr {
        Instruction::FieldGet { object, .. } => *object == t,
        Instruction::Call { callee, .. } => !matches!(callee, CallTarget::Indirect(c) if *c == t),
        Instruction::Release { .. } | Instruction::IsType { .. } | Instruction::DebugDeclare { .. } => true,
        _ => false,
    }
}

/// The reader that returns in registers what the runtime call `name` returns in a box.
pub fn in_registers(name: &str) -> Option<&'static str> {
    match name {
        "lin_map_raw_value_at" => Some("lin_map_raw_value_words"),
        "lin_array_at" => Some("lin_array_at_value"),
        _ => None,
    }
}

fn is_union(ty: &Type) -> bool {
    matches!(ty, Type::Union(_)) || ty.is_any_val()
}

/// Whether a box converted to `ty` yields a value of its own, never the box again: codegen reads the
/// payload, or builds a record from it. Any other type may be handed the box itself.
fn leaves_the_box(ty: &Type) -> bool {
    boxes_on_stack(ty)
        || matches!(ty, Type::Object { .. })
        || matches!(lin_check::classify::classify(ty), lin_check::classify::TypeClass::Scalar)
}

/// Whether `instr` leaves the box `t` where it is: it reads it, copies out of it, or ends its life.
fn only_reads(instr: &Instruction, t: Temp) -> bool {
    match instr {
        Instruction::IsType { .. }
        | Instruction::HasPattern { .. }
        | Instruction::MatchesSchema { .. }
        | Instruction::Unary { .. }
        | Instruction::Binary { .. }
        | Instruction::CloneBox { .. }
        | Instruction::Release { .. }
        | Instruction::FreeBoxShell { .. }
        | Instruction::CallIntrinsic { .. } => true,
        Instruction::Call { callee, .. } => !matches!(callee, CallTarget::Indirect(c) if *c == t),
        // A conversion reads the box only when its result is a value of its own: a union or a type
        // variable may be the same box.
        Instruction::Unbox { result_ty, .. } => leaves_the_box(result_ty),
        Instruction::Coerce { to_ty, .. } => leaves_the_box(to_ty),
        Instruction::FieldGet { object, .. } => *object == t,
        Instruction::Index { object, key, .. } => *object == t && *key != t,
        _ => false,
    }
}

/// Every path from the read reaches `Release`/`FreeBoxShell` of `temp` before it leaves the function or
/// runs the read again. A faulting path (`Unreachable`) is covered by the unwind cleanup.
fn released_on_every_path(func: &LinFunction, at: &HashMap<BlockId, usize>, temp: Temp, def: (usize, usize)) -> bool {
    until_released(func, at, temp, def, |_| true)
}

/// [`released_on_every_path`], with every instruction on the way to the release passing `allowed`.
fn until_released(
    func: &LinFunction,
    at: &HashMap<BlockId, usize>,
    temp: Temp,
    def: (usize, usize),
    allowed: impl Fn(&Instruction) -> bool,
) -> bool {
    let mut seen: HashSet<usize> = HashSet::new();
    let mut work = vec![(def.0, def.1 + 1)];
    while let Some((b, from)) = work.pop() {
        let block = &func.blocks[b];
        let mut released = false;
        for (i, instr) in block.instructions.iter().enumerate().skip(from) {
            if (b, i) == def {
                return false;
            }
            if matches!(instr, Instruction::Release { val, .. } | Instruction::FreeBoxShell { val } if *val == temp) {
                released = true;
                break;
            }
            if !allowed(instr) {
                return false;
            }
        }
        if released {
            continue;
        }
        let next: Vec<BlockId> = match &block.terminator {
            Terminator::Jump(t) => vec![*t],
            Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
            Terminator::Switch { cases, default, .. } => cases.iter().map(|c| c.1).chain([*default]).collect(),
            Terminator::Unreachable => Vec::new(),
            Terminator::Return(_) | Terminator::TailCall { .. } => return false,
        };
        for n in next {
            let n = at[&n];
            if seen.insert(n) {
                work.push((n, 0));
            }
        }
    }
    true
}
