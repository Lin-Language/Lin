//! A split read only by field.
//!
//! `val f = line.split(",")` whose list is only measured and read at constant indexes needs no list:
//! the fields are counted where the split was, and each read cuts its own field from the string. A
//! field that is only parsed is parsed in place. A search starts at the front of the string, so this
//! is done only where no read can run again without the split and the searches together stay short.
//!
//! [`run`] rewrites the split before ownership insertion. [`fuse_parse`] runs after it, as
//! `parse_range_fuse` does, and joins a field read with the parse that follows it.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::*;
use crate::rc_exact::successors;

const SPLIT: &str = "std_string_split";
const COUNT: &str = "lin_string_field_count";
const FIELD: &str = "lin_string_field";

/// The list of a split, and what stands in for it.
struct Split {
    string: Temp,
    delimiter: Temp,
    count: Temp,
}

pub fn run(module: &mut LinModule) {
    for func in &mut module.functions {
        run_fn(func);
    }
}

fn run_fn(func: &mut LinFunction) {
    let mut candidates: HashSet<Temp> = HashSet::new();
    let mut constants: HashMap<Temp, i64> = HashMap::new();
    for instr in func.blocks.iter().flat_map(|b| &b.instructions) {
        match instr {
            Instruction::Call { dst, callee: CallTarget::Named(name), args, .. } if name == SPLIT && args.len() == 2 => {
                candidates.insert(*dst);
            }
            Instruction::Const { dst, val: Const::Int(k, _) } => {
                constants.insert(*dst, *k);
            }
            _ => {}
        }
    }
    if candidates.is_empty() {
        return;
    }
    for block in &func.blocks {
        for instr in &block.instructions {
            match instr {
                Instruction::Index { key, .. } if constants.contains_key(key) => {}
                Instruction::CallIntrinsic { intrinsic: Intrinsic::Length, .. } => {}
                Instruction::Release { .. } => {}
                other => {
                    for used in crate::liveness::instr_use_def(other).0 {
                        candidates.remove(&used);
                    }
                }
            }
        }
        for used in crate::liveness::terminator_uses(&block.terminator) {
            candidates.remove(&used);
        }
    }
    let repeats = plan(func, &constants, &mut candidates);
    if candidates.is_empty() {
        return;
    }

    // Counted first: a read may sit in a block that is listed before the split's.
    let mut splits: HashMap<Temp, Split> = HashMap::new();
    for bi in 0..func.blocks.len() {
        for i in 0..func.blocks[bi].instructions.len() {
            let Instruction::Call { dst, args, .. } = &func.blocks[bi].instructions[i] else { continue };
            if !candidates.contains(dst) {
                continue;
            }
            let (list, string, delimiter) = (*dst, args[0], args[1]);
            let count = alloc_temp(func, Type::Int64);
            splits.insert(list, Split { string, delimiter, count });
            func.blocks[bi].instructions[i] = Instruction::Call {
                dst: count,
                callee: CallTarget::Named(COUNT.to_string()),
                args: vec![string, delimiter],
                ret_ty: Type::Int64,
            };
        }
    }

    for bi in 0..func.blocks.len() {
        let mut i = 0;
        while i < func.blocks[bi].instructions.len() {
            let replacement = match func.blocks[bi].instructions[i].clone() {
                Instruction::Index { dst, object, .. } if splits.contains_key(&object) && repeats.contains_key(&dst) => {
                    vec![Instruction::Copy { dst, src: repeats[&dst] }]
                }
                Instruction::Index { dst, object, key, key_ty, .. } if splits.contains_key(&object) => {
                    let split = &splits[&object];
                    let (string, delimiter, count) = (split.string, split.delimiter, split.count);
                    let mut out = Vec::new();
                    let index = if matches!(key_ty, Type::Int64) {
                        key
                    } else {
                        let wide = alloc_temp(func, Type::Int64);
                        out.push(Instruction::Coerce { dst: wide, src: key, from_ty: key_ty, to_ty: Type::Int64 });
                        wide
                    };
                    let checked = alloc_temp(func, Type::Null);
                    out.push(Instruction::CallIntrinsic {
                        dst: checked,
                        intrinsic: Intrinsic::CheckIndex,
                        args: vec![index, count],
                        ret_ty: Type::Null,
                    });
                    out.push(Instruction::Call {
                        dst,
                        callee: CallTarget::Named(FIELD.to_string()),
                        args: vec![string, delimiter, index],
                        ret_ty: Type::Str,
                    });
                    out
                }
                Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::Length, args, ret_ty } if splits.contains_key(&args[0]) => {
                    let count = splits[&args[0]].count;
                    if matches!(ret_ty, Type::Int64) {
                        vec![Instruction::Copy { dst, src: count }]
                    } else {
                        vec![Instruction::Coerce { dst, src: count, from_ty: Type::Int64, to_ty: ret_ty }]
                    }
                }
                Instruction::Release { val, .. } if splits.contains_key(&val) => Vec::new(),
                _ => {
                    i += 1;
                    continue;
                }
            };
            let block = &mut func.blocks[bi];
            let span = block.instr_spans.get(i).copied().flatten();
            let added = replacement.len();
            if i < block.instr_spans.len() {
                // The index check gets no span: a `String[]` read out of range names no location.
                let spans: Vec<_> = replacement
                    .iter()
                    .map(|r| span.filter(|_| !matches!(r, Instruction::CallIntrinsic { intrinsic: Intrinsic::CheckIndex, .. })))
                    .collect();
                block.instr_spans.splice(i..=i, spans);
            }
            block.instructions.splice(i..=i, replacement);
            i += added;
        }
    }
}

/// The most that the searches for a list's fields may add up to, as a multiple of the furthest one,
/// which building the list would reach at least once.
const SEARCH_LIMIT: i64 = 2;

/// A field read, in the order its block runs.
struct Read {
    block: usize,
    at: usize,
    dst: Temp,
    index: i64,
}

/// Drops the candidates whose list is cheaper to build than to search: one read more often than it is
/// split, or with reads whose searches add up to more than [`SEARCH_LIMIT`] allows. Returns the reads
/// that repeat an earlier one, each with the read whose field it takes.
fn plan(func: &LinFunction, constants: &HashMap<Temp, i64>, candidates: &mut HashSet<Temp>) -> HashMap<Temp, Temp> {
    let index_of: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    let next: Vec<Vec<usize>> =
        func.blocks.iter().map(|b| successors(&b.terminator).iter().map(|s| index_of[s]).collect()).collect();
    // The blocks reachable from `from` by paths that do not enter `avoiding`.
    let reach = |from: &[usize], avoiding: usize| {
        let mut seen = vec![false; next.len()];
        let mut work: Vec<usize> = from.to_vec();
        while let Some(b) = work.pop() {
            if b != avoiding && !std::mem::replace(&mut seen[b], true) {
                work.extend(&next[b]);
            }
        }
        seen
    };
    let mut repeats = HashMap::new();
    candidates.retain(|list| {
        let mut split = 0;
        let mut reads = Vec::new();
        for (block, b) in func.blocks.iter().enumerate() {
            for (at, instr) in b.instructions.iter().enumerate() {
                match instr {
                    Instruction::Call { dst, .. } if dst == list => split = block,
                    Instruction::Index { dst, object, key, .. } if object == list => {
                        reads.push(Read { block, at, dst: *dst, index: constants[key].max(0) });
                    }
                    _ => {}
                }
            }
        }
        if reads.iter().any(|r| r.block != split && reach(&next[r.block], split)[r.block]) {
            return false;
        }
        let dominates = |a: &Read, b: &Read| {
            if a.block == b.block {
                a.at < b.at
            } else {
                !reach(&[0], a.block)[b.block]
            }
        };
        let (mut searched, mut furthest) = (0i64, 0i64);
        let mut found = Vec::new();
        for r in &reads {
            match reads.iter().find(|first| first.index == r.index && dominates(first, r)) {
                Some(first) => found.push((r.dst, first)),
                None => {
                    searched = searched.saturating_add(r.index.saturating_add(1));
                    furthest = furthest.max(r.index.saturating_add(1));
                }
            }
        }
        if searched > furthest.saturating_mul(SEARCH_LIMIT) {
            return false;
        }
        // The first read of a field is the one no other dominates.
        for (dst, mut first) in found {
            while let Some(earlier) = reads.iter().find(|e| e.index == first.index && dominates(e, first)) {
                first = earlier;
            }
            repeats.insert(dst, first.dst);
        }
        true
    });
    repeats
}

fn alloc_temp(func: &mut LinFunction, ty: Type) -> Temp {
    let temp = Temp(func.temp_count);
    func.temp_count += 1;
    func.temp_types.insert(temp, ty);
    temp
}

fn field_symbol(parse: &str) -> Option<&'static str> {
    Some(match parse {
        "std_number_parseInt32" => "lin_parse_int32_field",
        "std_number_parseInt64" => "lin_parse_int64_field",
        "std_number_parseUInt8" => "lin_parse_uint8_field",
        "std_number_parseUInt16" => "lin_parse_uint16_field",
        "std_number_parseUInt32" => "lin_parse_uint32_field",
        "std_number_parseUInt64" => "lin_parse_uint64_field",
        "std_number_parseFloat32" => "lin_parse_float32_field",
        "std_number_parseFloat64" => "lin_parse_float64_field",
        "std_number_tryParseInt32" => "lin_pair_try_parse_int32_field",
        "std_number_tryParseInt64" => "lin_pair_try_parse_int64_field",
        "std_number_tryParseUInt8" => "lin_pair_try_parse_uint8_field",
        "std_number_tryParseUInt16" => "lin_pair_try_parse_uint16_field",
        "std_number_tryParseUInt32" => "lin_pair_try_parse_uint32_field",
        "std_number_tryParseUInt64" => "lin_pair_try_parse_uint64_field",
        "std_number_tryParseFloat32" => "lin_pair_try_parse_float32_field",
        "std_number_tryParseFloat64" => "lin_pair_try_parse_float64_field",
        _ => return None,
    })
}

/// Join `t = lin_string_field(s, d, k)` and the parse of `t` that directly follows it, when `t` has no
/// other use.
pub fn fuse_parse(module: &mut LinModule) {
    for func in &mut module.functions {
        fuse_parse_fn(func);
    }
}

fn fuse_parse_fn(func: &mut LinFunction) {
    let reads_field = |i: &Instruction| matches!(i, Instruction::Call { callee: CallTarget::Named(n), .. } if n == FIELD);
    if !func.blocks.iter().any(|b| b.instructions.iter().any(reads_field)) {
        return;
    }
    let mut uses: HashMap<Temp, usize> = HashMap::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            if !matches!(instr, Instruction::Release { .. }) {
                for t in crate::liveness::instr_use_def(instr).0 {
                    *uses.entry(t).or_insert(0) += 1;
                }
            }
        }
        for t in crate::liveness::terminator_uses(&block.terminator) {
            *uses.entry(t).or_insert(0) += 1;
        }
    }
    let mut fused: HashSet<Temp> = HashSet::new();
    for block in &mut func.blocks {
        let mut i = 0;
        while i + 1 < block.instructions.len() {
            let fuse = match (&block.instructions[i], &block.instructions[i + 1]) {
                (
                    Instruction::Call { dst: t, callee: CallTarget::Named(field), args: field_args, .. },
                    Instruction::Call { dst, callee: CallTarget::Named(parse), args: parse_args, ret_ty },
                ) if field == FIELD && parse_args.as_slice() == [*t] && uses.get(t) == Some(&1) => {
                    field_symbol(parse).map(|sym| (*t, *dst, sym, field_args.clone(), ret_ty.clone()))
                }
                _ => None,
            };
            if let Some((t, dst, sym, args, ret_ty)) = fuse {
                block.instructions[i] = Instruction::Call { dst, callee: CallTarget::Named(sym.to_string()), args, ret_ty };
                block.instructions.remove(i + 1);
                if i + 1 < block.instr_spans.len() {
                    block.instr_spans.remove(i + 1);
                }
                fused.insert(t);
            }
            i += 1;
        }
    }
    for block in &mut func.blocks {
        let mut i = 0;
        while i < block.instructions.len() {
            if matches!(&block.instructions[i], Instruction::Release { val, .. } if fused.contains(val)) {
                block.instructions.remove(i);
                if i < block.instr_spans.len() {
                    block.instr_spans.remove(i);
                }
            } else {
                i += 1;
            }
        }
    }
}
