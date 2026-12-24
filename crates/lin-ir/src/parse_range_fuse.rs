//! Substring-parse fusion pass.
//!
//! `s.substring(i, j).parseInt32()` (and the other `std/number` `parse*` and `tryParse*` functions) builds a string
//! only to read the number out of it. When the substring has no other use, the pair becomes one call
//! to the runtime's `_range` twin of the parser, `(s, i, j)`, which cuts the same codepoint range as
//! `lin_string_slice` and parses it in place: same result for every input, no allocation.
//!
//! A substring temp `t` is fused only when:
//!   1. it is defined by `Call { Named("std_string_substring"), [s, i, j] }`,
//!   2. the next instruction is `Call { Named("std_number_parse<Ty>"), [t] }`, and
//!   3. every other use of `t` is a `Release` (deleted along with the substring).
//!
//! Condition 2 keeps `s`, `i` and `j` live and unchanged at the fused call.
//!
//! Gate: `LIN_NO_PARSE_RANGE_FUSE=1` disables the pass.

use crate::ir::*;
use std::collections::HashMap;

const SUBSTRING: &str = "std_string_substring";

fn range_symbol(parse: &str) -> Option<&'static str> {
    Some(match parse {
        "std_number_parseInt32" => "lin_parse_int32_range",
        "std_number_parseInt64" => "lin_parse_int64_range",
        "std_number_parseUInt8" => "lin_parse_uint8_range",
        "std_number_parseUInt16" => "lin_parse_uint16_range",
        "std_number_parseUInt32" => "lin_parse_uint32_range",
        "std_number_parseUInt64" => "lin_parse_uint64_range",
        "std_number_parseFloat32" => "lin_parse_float32_range",
        "std_number_parseFloat64" => "lin_parse_float64_range",
        "std_number_tryParseInt32" => "lin_pair_try_parse_int32_range",
        "std_number_tryParseInt64" => "lin_pair_try_parse_int64_range",
        "std_number_tryParseUInt8" => "lin_pair_try_parse_uint8_range",
        "std_number_tryParseUInt16" => "lin_pair_try_parse_uint16_range",
        "std_number_tryParseUInt32" => "lin_pair_try_parse_uint32_range",
        "std_number_tryParseUInt64" => "lin_pair_try_parse_uint64_range",
        "std_number_tryParseFloat32" => "lin_pair_try_parse_float32_range",
        "std_number_tryParseFloat64" => "lin_pair_try_parse_float64_range",
        _ => return None,
    })
}

pub fn run(module: &mut LinModule) {
    if std::env::var("LIN_NO_PARSE_RANGE_FUSE").is_ok() {
        return;
    }
    for func in &mut module.functions {
        run_fn(func);
    }
}

fn run_fn(func: &mut LinFunction) {
    let mut uses: HashMap<Temp, usize> = HashMap::new();
    let mut releases: HashMap<Temp, usize> = HashMap::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            for t in crate::liveness::instr_use_def(instr).0 {
                *uses.entry(t).or_insert(0) += 1;
            }
            if let Instruction::Release { val, .. } = instr {
                *releases.entry(*val).or_insert(0) += 1;
            }
        }
        for t in crate::liveness::terminator_uses(&block.terminator) {
            *uses.entry(t).or_insert(0) += 1;
        }
    }

    let mut fused: Vec<Temp> = Vec::new();
    for block in &mut func.blocks {
        let mut i = 0;
        while i + 1 < block.instructions.len() {
            let fuse = match (&block.instructions[i], &block.instructions[i + 1]) {
                (
                    Instruction::Call { dst: t, callee: CallTarget::Named(sub), args: sub_args, .. },
                    Instruction::Call { dst, callee: CallTarget::Named(parse), args: parse_args, ret_ty },
                ) if sub == SUBSTRING
                    && sub_args.len() == 3
                    && parse_args.as_slice() == [*t]
                    && uses.get(t).copied().unwrap_or(0) == 1 + releases.get(t).copied().unwrap_or(0) =>
                {
                    range_symbol(parse).map(|sym| (*t, *dst, sym, sub_args.clone(), ret_ty.clone()))
                }
                _ => None,
            };
            if let Some((t, dst, sym, args, ret_ty)) = fuse {
                block.instructions[i] = Instruction::Call { dst, callee: CallTarget::Named(sym.to_string()), args, ret_ty };
                block.instructions.remove(i + 1);
                fused.push(t);
            }
            i += 1;
        }
    }
    if fused.is_empty() {
        return;
    }
    for block in &mut func.blocks {
        block.instructions.retain(|instr| !matches!(instr, Instruction::Release { val, .. } if fused.contains(val)));
    }
}
