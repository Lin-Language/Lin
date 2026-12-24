//! Character-compare fusion pass.
//!
//! `at(s, i) == "o"` builds (or looks up) a one-character string only to compare it. When every use of
//! the result is `==`/`!=` against a one-codepoint literal or another such result, the call becomes
//! `lin_string_char_code(s, i)` and the compares become integer compares. The answer is the same for
//! every input: an index out of range gives `""`, which equals only another `""`, and `-1`, which
//! equals only another `-1`.
//!
//! Gate: `LIN_NO_CHAR_FUSE=1` disables the pass.

use crate::ir::*;
use lin_parse::ast::BinOp;
use lin_check::types::Type;
use std::collections::{HashMap, HashSet};

const AT: &str = "std_string_at";
const CHAR_CODE: &str = "lin_string_char_code";
/// The unchecked forms `version_over_string_reads` emits.
const ASCII_AT: &str = "lin_string_ascii_char";
const ASCII_CODE: &str = "lin_string_ascii_code";

pub fn run(module: &mut LinModule) {
    if std::env::var_os("LIN_NO_CHAR_FUSE").is_some() {
        return;
    }
    for func in &mut module.functions {
        run_fn(func);
    }
}

/// The other operand of a string `==`/`!=` that reads `t`.
fn compared_with(instr: &Instruction, t: Temp) -> Option<Temp> {
    match instr {
        Instruction::Binary { op: BinOp::Eq | BinOp::NotEq, lhs, rhs, operand_ty, .. } if operand_ty.is_string_ish() => {
            if *lhs == t {
                Some(*rhs)
            } else if *rhs == t {
                Some(*lhs)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn run_fn(func: &mut LinFunction) {
    let mut fused: HashSet<Temp> = HashSet::new();
    let mut literals: HashMap<Temp, char> = HashMap::new();
    for instr in func.blocks.iter().flat_map(|b| &b.instructions) {
        match instr {
            Instruction::Call { dst, callee: CallTarget::Named(name), args, .. } if (name == AT || name == ASCII_AT) && args.len() == 2 => {
                fused.insert(*dst);
            }
            Instruction::Const { dst, val: Const::Str(text) } => {
                let mut chars = text.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    literals.insert(*dst, c);
                }
            }
            _ => {}
        }
    }
    // Dropping one candidate can disqualify another that is compared with it.
    loop {
        let mut rejected: Vec<Temp> = func.blocks.iter().flat_map(|b| crate::liveness::terminator_uses(&b.terminator)).collect();
        for instr in func.blocks.iter().flat_map(|b| &b.instructions) {
            for t in crate::liveness::instr_use_def(instr).0 {
                if !fused.contains(&t) || matches!(instr, Instruction::Retain { .. } | Instruction::Release { .. }) {
                    continue;
                }
                if !compared_with(instr, t).is_some_and(|other| literals.contains_key(&other) || fused.contains(&other)) {
                    rejected.push(t);
                }
            }
        }
        let before = fused.len();
        for t in rejected {
            fused.remove(&t);
        }
        if fused.len() == before {
            break;
        }
    }
    if fused.is_empty() {
        return;
    }
    let code_ty = Type::Int32;
    for &t in &fused {
        func.temp_types.insert(t, code_ty.clone());
        if let Some(repr) = func.repr.get_mut(t.0 as usize) {
            *repr = crate::repr::Repr::FlatScalar(crate::repr::ScalarTy::I32);
        }
    }
    for block in &mut func.blocks {
        block.instr_spans.resize(block.instructions.len(), None);
        let mut i = 0;
        while i < block.instructions.len() {
            match &mut block.instructions[i] {
                Instruction::Call { dst, callee, ret_ty, .. } if fused.contains(dst) => {
                    let unchecked = matches!(callee, CallTarget::Named(name) if name == ASCII_AT);
                    *callee = CallTarget::Named(if unchecked { ASCII_CODE } else { CHAR_CODE }.to_string());
                    *ret_ty = code_ty.clone();
                }
                Instruction::Retain { val, .. } | Instruction::Release { val, .. } if fused.contains(val) => {
                    block.instructions.remove(i);
                    block.instr_spans.remove(i);
                    continue;
                }
                Instruction::Binary { lhs, rhs, operand_ty, .. } if fused.contains(lhs) || fused.contains(rhs) => {
                    *operand_ty = code_ty.clone();
                    let literal = [*lhs, *rhs].into_iter().find(|t| !fused.contains(t));
                    if let Some(old) = literal {
                        let code = Temp(func.temp_count);
                        func.temp_count += 1;
                        func.temp_types.insert(code, code_ty.clone());
                        func.repr.resize(code.0 as usize, crate::repr::Repr::boxed_opaque());
                        func.repr.push(crate::repr::Repr::FlatScalar(crate::repr::ScalarTy::I32));
                        if *lhs == old {
                            *lhs = code;
                        } else {
                            *rhs = code;
                        }
                        let val = Const::Int(literals[&old] as i64, code_ty.clone());
                        block.instructions.insert(i, Instruction::Const { dst: code, val });
                        block.instr_spans.insert(i, None);
                        i += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
}
