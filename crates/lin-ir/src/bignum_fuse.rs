//! `std/bignum` operators that build fewer `BigInt`s, planned on the final IR and applied by codegen.
//!
//! Within a block:
//!   * `t = bigInt(n)` used only as an operand of one operator and then released is not built: the
//!     operator takes `n`.
//!   * An operand in a box of the frame's own, released right after its operator, ends its reference at
//!     the call, so the call takes that reference and may put its result there.
//!   * A `var` cloned only to be an operand is read in place; where the result goes back to the same
//!     `var`, the call takes the `var`'s own reference.
//!
//! The IR is left as it is, so the ownership and unwind analyses read the plain calls; the releases a
//! call absorbs follow it with nothing between that can fault.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::*;
use crate::liveness::{instr_use_def, terminator_uses};

/// A call to make instead of the one in the IR.
pub struct Rewrite {
    pub symbol: String,
    pub operands: Vec<Temp>,
    /// The references the call takes: bit 0 the first operand's, bit 1 the second's. `None` for a
    /// symbol with no such parameter.
    pub take: Option<u32>,
}

#[derive(Default)]
pub struct Plan {
    pub rewrite: HashMap<(BlockId, usize), Rewrite>,
    /// Instructions a rewritten call stands for.
    pub skip: HashSet<(BlockId, usize)>,
    /// `CellSet`s whose old value the call before them took.
    pub store_only: HashSet<(BlockId, usize)>,
}

const FROM_INT: &str = "std_bignum_bigInt";

/// The operator a call names, and whether its operands may be swapped.
fn operator(instr: &Instruction) -> Option<(&'static str, bool, Temp, Temp, Temp)> {
    let Instruction::Call { dst, callee: CallTarget::Named(name), args, .. } = instr else { return None };
    let [a, b] = args[..] else { return None };
    let (op, commutes) = match name.strip_prefix("std_bignum_")? {
        "add" => ("add", true),
        "sub" => ("sub", false),
        "mul" => ("mul", true),
        "div" => ("div", false),
        "mod" => ("mod", false),
        "cmp" => ("cmp", false),
        _ => return None,
    };
    Some((op, commutes, *dst, a, b))
}

/// Whether an instruction can neither fault nor write a `var`.
fn cannot_fault(instr: &Instruction) -> bool {
    matches!(instr, Instruction::Const { .. } | Instruction::FieldGet { .. } | Instruction::CellGet { .. } | Instruction::CloneBox { .. } | Instruction::DebugDeclare { .. })
        || matches!(instr, Instruction::Call { callee: CallTarget::Named(n), .. } if n == FROM_INT)
}

/// The temps that always hold a box of this frame's own on the heap, so that a `Release` of one frees
/// that box: the result of an operator or of a Lin function, a `CloneBox`, and a phi of these. Anything
/// else may be a view into a container, or a box in the frame itself.
fn own_boxes(func: &LinFunction) -> HashSet<Temp> {
    let mut own = HashSet::new();
    let mut phis: Vec<(Temp, Vec<Temp>)> = Vec::new();
    for instr in func.blocks.iter().flat_map(|b| &b.instructions) {
        match instr {
            Instruction::CloneBox { dst, .. } | Instruction::Call { dst, callee: CallTarget::Direct(_) | CallTarget::Indirect(_), .. } => {
                own.insert(*dst);
            }
            Instruction::Call { dst, callee: CallTarget::Named(n), .. } if n.starts_with("std_bignum_") && !n.ends_with("__valref") => {
                own.insert(*dst);
            }
            Instruction::Phi { dst, incomings, .. } => {
                own.insert(*dst);
                phis.push((*dst, incomings.iter().map(|(t, _)| *t).collect()));
            }
            _ => {}
        }
    }
    loop {
        let before = own.len();
        for (dst, from) in &phis {
            if !from.iter().all(|t| own.contains(t)) {
                own.remove(dst);
            }
        }
        if own.len() == before {
            return own;
        }
    }
}

pub fn plan(func: &LinFunction) -> Plan {
    let mut plan = Plan::default();
    if !func.blocks.iter().any(|b| b.instructions.iter().any(|i| operator(i).is_some())) {
        return plan;
    }
    let mut uses: HashMap<Temp, usize> = HashMap::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            if !matches!(instr, Instruction::DebugDeclare { .. }) {
                instr_use_def(instr).0.into_iter().for_each(|t| *uses.entry(t).or_default() += 1);
            }
        }
        terminator_uses(&block.terminator).into_iter().for_each(|t| *uses.entry(t).or_default() += 1);
    }
    let own = own_boxes(func);
    // An operand of an operator that is a `TypeVar` in the IR (a combinator's accumulator) is a box too.
    let boxed = |t: Temp| match func.temp_types.get(&t) {
        Some(Type::Opaque(n, _)) => n == "BigInt",
        Some(Type::TypeVar(_)) => true,
        _ => false,
    };

    for block in &func.blocks {
        let code = &block.instructions;
        // `bigInt(n)` results so far: where each is made and its `n`.
        let mut made: HashMap<Temp, (usize, Temp)> = HashMap::new();
        // `var`s read so far, and clones of them: where each is made and of what.
        let mut read: HashMap<Temp, (usize, Temp)> = HashMap::new();
        let mut cloned: HashMap<Temp, (usize, Temp)> = HashMap::new();
        for (at, instr) in code.iter().enumerate() {
            match instr {
                Instruction::CellGet { dst, cell, .. } => {
                    read.insert(*dst, (at, *cell));
                }
                Instruction::CloneBox { dst, src, .. } if read.contains_key(src) => {
                    cloned.insert(*dst, (at, *src));
                }
                _ => {}
            }
            if let Instruction::Call { dst, callee: CallTarget::Named(n), args, .. } = instr {
                if n == FROM_INT && args.len() == 1 {
                    made.insert(*dst, (at, args[0]));
                    continue;
                }
            }
            let Some((op, commutes, dst, a, b)) = operator(instr) else { continue };
            // The releases that directly follow the call.
            let after: Vec<(usize, Temp)> = code[at + 1..]
                .iter()
                .enumerate()
                .map_while(|(k, i)| match i {
                    Instruction::Release { val, .. } => Some((at + 1 + k, *val)),
                    _ => None,
                })
                .collect();
            let released = |t: Temp| after.iter().find(|(_, v)| *v == t).map(|(k, _)| *k);
            let store = after.last().map_or(at + 1, |(k, _)| k + 1);
            // The `var` value `t` is a clone of, when `t` need not be made: nothing between can write
            // the `var`.
            let borrowed = |t: Temp| {
                let (made_at, of) = *cloned.get(&t)?;
                let release = released(t)?;
                (uses.get(&t) == Some(&2) && code[made_at + 1..at].iter().all(cannot_fault)).then_some((made_at, of, release))
            };
            // Whether the result replaces the `var` `t` was read from, so that its reference may go to
            // the call.
            let replaces = |t: Temp| {
                let Some((made_at, _, _)) = borrowed(t) else { return false };
                let (_, value) = cloned[&t];
                let (read_at, from) = read[&value];
                uses.get(&value) == Some(&1)
                    && uses.get(&dst) == Some(&1)
                    && code[read_at + 1..made_at].iter().all(cannot_fault)
                    && matches!(code.get(store), Some(Instruction::CellSet { cell, value, .. }) if *cell == from && *value == dst)
            };
            // Where `t`'s `n` comes from, when `t` need not be built.
            let literal = |t: Temp| {
                let (made_at, n) = *made.get(&t)?;
                let release = released(t)?;
                (uses.get(&t) == Some(&2) && code[made_at + 1..at].iter().all(cannot_fault)).then_some((made_at, n, release))
            };
            let (left, right, int) = match (literal(b), literal(a)) {
                (Some(l), _) => (a, b, Some(l)),
                (None, Some(l)) if commutes => (b, a, Some(l)),
                _ => (a, b, None),
            };
            let replacing: Vec<Temp> = [left, right].into_iter().filter(|t| op != "cmp" && replaces(*t)).collect();
            let taken = |t: Temp| (own.contains(&t) && boxed(t)).then(|| released(t)).flatten();
            let mut take = 0;
            let mut absorbed = Vec::new();
            let mut operands = Vec::new();
            let mut stored = false;
            let sides: &[Temp] = if int.is_some() || left == right { &[left] } else { &[left, right] };
            for (side, &t) in sides.iter().enumerate() {
                if let Some((made_at, value, release)) = borrowed(t).filter(|_| op != "cmp") {
                    plan.skip.insert((block.id, made_at));
                    absorbed.push(release);
                    if !stored && replacing.contains(&t) {
                        stored = true;
                        take |= 1 << side;
                        plan.store_only.insert((block.id, store));
                    }
                    operands.push(value);
                } else {
                    if let Some(k) = taken(t).filter(|_| op != "cmp") {
                        take |= 1 << side;
                        absorbed.push(k);
                    }
                    operands.push(t);
                }
            }
            let symbol = match int {
                Some((made_at, n, release)) => {
                    plan.skip.insert((block.id, made_at));
                    absorbed.push(release);
                    operands.push(n);
                    format!("lin_bignum_{op}_int")
                }
                None => {
                    if left == right {
                        operands.push(operands[0]);
                    }
                    format!("lin_bignum_{op}_take")
                }
            };
            // Without a `bigInt` or a reference to take, the plain call does the same.
            if int.is_none() && (op == "cmp" || absorbed.is_empty()) {
                continue;
            }
            plan.skip.extend(absorbed.into_iter().map(|k| (block.id, k)));
            plan.rewrite.insert((block.id, at), Rewrite { symbol, operands, take: (op != "cmp").then_some(take) });
        }
    }
    plan
}
