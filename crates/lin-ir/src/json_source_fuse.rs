//! `T.fromJson(readJson(path))`, and `T.fromJson` of a parsed string, as one call.
//!
//! When the parsed tree has no other use, the pair becomes one `FromJson` that parses straight into
//! `T` (`lin_read_json_typed`, `lin_parse_json_typed`) and gives the two-step form's result for every
//! input. A file read moves down to the decode, so only instructions that can neither observe nor
//! change anything may stand between them.
//!
//! The string may be parsed here or by a function that only reads it out of its argument and parses
//! it, as `parseBody` does; the read is then done in place of the call.
//!
//! When the tree is also tested with `is` before the decode, it is held instead: `JsonHold` checks
//! the text and keeps it, the tests read the held form, and the decode parses the text into `T`.
//! Only tests the held form answers are taken. A use reached only when a test is true may be of any
//! kind, and is given the parsed tree by `JsonUnhold`.
//!
//! A target that holds no record or list is left alone: it has no storage to parse into.
//!
//! Gates: `PassSet::json_source_fuse` (off when `readJson` is mocked by `replace`) and
//! `LIN_NO_JSON_SOURCE_FUSE=1`.

use crate::ir::*;
use crate::rc_exact::successors;
use lin_check::types::Type;
use std::collections::{HashMap, HashSet};

const READ_JSON: &str = "std_fs_readJson";
const PARSE_JSON: &str = "lin_parse_json";

pub fn run(module: &mut LinModule) {
    if std::env::var("LIN_NO_JSON_SOURCE_FUSE").is_ok() {
        return;
    }
    let parsers: HashMap<FuncId, FieldParse> =
        module.functions.iter().filter_map(|f| Some((f.id, field_parse(f)?))).collect();
    for func in &mut module.functions {
        run_fn(func, &parsers);
    }
}

fn parsed_directly(target: &Type) -> bool {
    matches!(target, Type::Array(_) | Type::Object { .. } | Type::Named(_))
}

/// Whether moving a file read below `instr` cannot be told apart.
fn inert(instr: &Instruction) -> bool {
    matches!(
        instr,
        Instruction::Const { .. } | Instruction::Copy { .. } | Instruction::DebugDeclare { .. }
    )
}

/// The body of a function that reads a string out of its one argument and returns it parsed: the
/// read, and the constant it takes as its key.
struct FieldParse {
    key: Option<Instruction>,
    read: Instruction,
}

fn field_parse(func: &LinFunction) -> Option<FieldParse> {
    let ([block], [(param, _)]) = (func.blocks.as_slice(), func.params.as_slice()) else { return None };
    let mut body = block.instructions.iter().filter(|i| !matches!(i, Instruction::DebugDeclare { .. }));
    let mut next = body.next()?;
    let key = matches!(next, Instruction::Const { .. }).then(|| next.clone());
    if key.is_some() {
        next = body.next()?;
    }
    let (text, object) = match next {
        Instruction::FieldGet { dst, object, result_ty: Type::Str, .. } if key.is_none() => (*dst, *object),
        Instruction::Index { dst, object, key: at, result_ty: Type::Str, .. }
            if matches!(&key, Some(Instruction::Const { dst: k, .. }) if k == at) =>
        {
            (*dst, *object)
        }
        _ => return None,
    };
    let read = next.clone();
    let Some(Instruction::Call { dst: tree, callee: CallTarget::Named(name), args, .. }) = body.next() else { return None };
    let returned = matches!(&block.terminator, Terminator::Return(Some(t)) if t == tree);
    (object == *param && name == PARSE_JSON && args.as_slice() == [text] && body.next().is_none() && returned)
        .then_some(FieldParse { key, read })
}

/// The instructions that read in a caller, from `object`, what `parse` reads, and the temp they set.
fn read_in_place(func: &mut LinFunction, parse: &FieldParse, object: Temp) -> (Vec<Instruction>, Temp) {
    let mut fresh = |ty: Type| {
        let t = Temp(func.temp_count);
        func.temp_count += 1;
        func.temp_types.insert(t, ty);
        t
    };
    let text = fresh(Type::Str);
    let mut read = parse.read.clone();
    let mut out = Vec::new();
    match &mut read {
        Instruction::FieldGet { dst, object: from, .. } => (*dst, *from) = (text, object),
        Instruction::Index { dst, object: from, key: at, key_ty, .. } => {
            let Some(mut constant) = parse.key.clone() else { unreachable!("an index has a constant key") };
            let k = fresh(key_ty.clone());
            let Instruction::Const { dst: key_dst, .. } = &mut constant else { unreachable!("the key is a constant") };
            *key_dst = k;
            out.push(constant);
            (*dst, *from, *at) = (text, object, k);
        }
        _ => unreachable!("`field_parse` takes these two reads"),
    }
    out.push(read);
    (out, text)
}

/// The parse that produced the value a decode takes.
enum Parse {
    File(Temp),
    Text(Temp),
    Field(FuncId, Temp),
}

fn run_fn(func: &mut LinFunction, parsers: &HashMap<FuncId, FieldParse>) {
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
    for at in 0..func.blocks.len() {
        let mut i = 0;
        while i < func.blocks[at].instructions.len() {
            if let Some((read, parse, tree)) = parse_before(&func.blocks[at].instructions, i, parsers) {
                if uses.get(&tree).copied().unwrap_or(0) == 1 + releases.get(&tree).copied().unwrap_or(0) {
                    let (in_place, argument, from) = match parse {
                        Parse::File(path) => (Vec::new(), path, JsonSource::File),
                        Parse::Text(text) => (Vec::new(), text, JsonSource::Text),
                        Parse::Field(parser, object) => {
                            let (in_place, text) = read_in_place(func, &parsers[&parser], object);
                            (in_place, text, JsonSource::Text)
                        }
                    };
                    let block = &mut func.blocks[at];
                    if let Instruction::CallIntrinsic { intrinsic: Intrinsic::FromJson { source, .. }, args, .. } =
                        &mut block.instructions[i]
                    {
                        *source = from;
                        args[0] = argument;
                    }
                    i = i + in_place.len();
                    block.splice_instructions(read..=read, in_place);
                    fused.push(tree);
                    continue;
                }
            }
            i += 1;
        }
    }
    hold_tested(func, parsers);
    if fused.is_empty() {
        return;
    }
    for block in &mut func.blocks {
        block.retain_instructions(|instr| {
            !matches!(instr, Instruction::Release { val, .. } | Instruction::DebugDeclare { temp: val, .. } if fused.contains(val))
        });
    }
}

/// Whether the held form of a document answers `instr` as its tree does.
fn answered_by_held(instr: &Instruction) -> Option<Temp> {
    match instr {
        Instruction::HasPattern { val, pattern, .. } => {
            let names_fields = !pattern.required_fields.is_empty() || !pattern.str_fields.is_empty();
            (!pattern.by_type && names_fields).then_some(*val)
        }
        Instruction::IsType { val, ty, .. } => {
            (ty.is_numeric() || matches!(ty, Type::Str | Type::Null | Type::Bool)).then_some(*val)
        }
        _ => None,
    }
}

/// Which blocks are reached from the entry without entering `avoid`.
fn reached(func: &LinFunction, from: &[BlockId], avoid: BlockId) -> HashSet<BlockId> {
    let blocks: HashMap<BlockId, &BasicBlock> = func.blocks.iter().map(|b| (b.id, b)).collect();
    let mut seen = HashSet::new();
    let mut work = from.to_vec();
    while let Some(id) = work.pop() {
        if id != avoid && seen.insert(id) {
            work.extend(successors(&blocks[&id].terminator));
        }
    }
    seen
}

/// A parse to hold: where it is, what it produced and its one decode.
struct Held {
    parse: (usize, usize),
    tree: Temp,
    decode: (usize, usize),
    /// The fields the tests name.
    names: Vec<String>,
    /// Uses that need the tree: a block and the index in it (the length for the terminator).
    unhold: Vec<(usize, usize)>,
}

fn find_held(func: &LinFunction, parse: (usize, usize), tree: Temp) -> Option<Held> {
    let entry = func.blocks.first()?.id;
    let mut predecessors: HashMap<BlockId, usize> = HashMap::new();
    for block in &func.blocks {
        for next in successors(&block.terminator) {
            *predecessors.entry(next).or_insert(0) += 1;
        }
    }

    // The blocks only a true test of the tree leads to.
    let mut when_true: HashSet<BlockId> = HashSet::new();
    let mut tests = 0;
    let mut names: Vec<String> = Vec::new();
    let all: HashSet<BlockId> = func.blocks.iter().map(|b| b.id).collect();
    for block in &func.blocks {
        let Terminator::CondJump { cond, then_block, else_block } = &block.terminator else { continue };
        let tested = block.instructions.iter().any(|i| {
            matches!(i, Instruction::HasPattern { dst, val, .. } | Instruction::IsType { dst, val, .. } if dst == cond && *val == tree)
        });
        if tested && then_block != else_block && predecessors.get(then_block) == Some(&1) {
            let others = reached(func, &[entry], *then_block);
            when_true.extend(all.difference(&others));
        }
    }

    let mut decode = None;
    let mut unhold = Vec::new();
    for (b, block) in func.blocks.iter().enumerate() {
        for (i, instr) in block.instructions.iter().enumerate() {
            if matches!(instr, Instruction::Release { val, .. } | Instruction::DebugDeclare { temp: val, .. } if *val == tree)
                || !crate::liveness::instr_use_def(instr).0.contains(&tree)
            {
                continue;
            }
            if answered_by_held(instr) == Some(tree) {
                tests += 1;
                if let Instruction::HasPattern { pattern, .. } = instr {
                    names.extend(pattern.required_fields.iter().cloned());
                    names.extend(pattern.str_fields.iter().map(|(name, _)| name.clone()));
                    names.extend(pattern.string_fields.iter().cloned());
                }
            } else if matches!(instr, Instruction::Phi { .. }) {
                return None;
            } else if when_true.contains(&block.id) {
                unhold.push((b, i));
            } else {
                let Instruction::CallIntrinsic {
                    intrinsic: Intrinsic::FromJson { target, view: false, tested: false, source: JsonSource::Value, .. },
                    ..
                } = instr
                else {
                    return None;
                };
                if !parsed_directly(target) || decode.replace((b, i)).is_some() {
                    return None;
                }
            }
        }
        if crate::liveness::terminator_uses(&block.terminator).contains(&tree) {
            if !when_true.contains(&block.id) {
                return None;
            }
            unhold.push((b, block.instructions.len()));
        }
    }
    let decode = decode?;
    // A decode that repeats would parse the text each time.
    let again = reached(func, &successors(&func.blocks[decode.0].terminator), func.blocks[parse.0].id);
    let repeats = decode.0 != parse.0 && again.contains(&func.blocks[decode.0].id);
    names.sort();
    names.dedup();
    // A name with a NUL could be the entry that holds the text.
    let fits = tests > 0 && !repeats && names.iter().all(|name| !name.contains('\0'));
    fits.then_some(Held { parse, tree, decode, names, unhold })
}

/// Holds the text of every parse whose tree is only tested and decoded.
fn hold_tested(func: &mut LinFunction, parsers: &HashMap<FuncId, FieldParse>) {
    let mut found = Vec::new();
    for (b, block) in func.blocks.iter().enumerate() {
        for (i, instr) in block.instructions.iter().enumerate() {
            let Instruction::Call { dst, callee, args, .. } = instr else { continue };
            if args.len() != 1 {
                continue;
            }
            let parses = match callee {
                CallTarget::Named(name) => name == READ_JSON || name == PARSE_JSON,
                CallTarget::Direct(id) => parsers.contains_key(id),
                _ => false,
            };
            if parses {
                found.extend(find_held(func, (b, i), *dst));
            }
        }
    }
    // Each rewrite moves only instructions after the ones it changes, so take them last first.
    for held in found.into_iter().rev() {
        hold(func, held, parsers);
    }
}

fn hold(func: &mut LinFunction, held: Held, parsers: &HashMap<FuncId, FieldParse>) {
    let (b, i) = held.decode;
    if let Instruction::CallIntrinsic { intrinsic: Intrinsic::FromJson { source, .. }, .. } =
        &mut func.blocks[b].instructions[i]
    {
        *source = JsonSource::Held;
    }
    let mut unhold = held.unhold;
    unhold.sort_unstable();
    for (b, i) in unhold.into_iter().rev() {
        let dst = Temp(func.temp_count);
        func.temp_count += 1;
        func.temp_types.insert(dst, Type::Null);
        let call = Instruction::CallIntrinsic {
            dst,
            intrinsic: Intrinsic::JsonUnhold,
            args: vec![held.tree],
            ret_ty: Type::Null,
        };
        let block = &mut func.blocks[b];
        let span = block.instr_spans.get(i).copied().flatten();
        block.insert_instruction(i, call, span);
    }
    let (b, i) = held.parse;
    let Instruction::Call { dst, callee, args, ret_ty } = func.blocks[b].instructions[i].clone() else { return };
    let (mut in_place, argument, file) = match callee {
        CallTarget::Direct(id) => {
            let (in_place, text) = read_in_place(func, &parsers[&id], args[0]);
            (in_place, text, false)
        }
        CallTarget::Named(name) => (Vec::new(), args[0], name == READ_JSON),
        _ => return,
    };
    in_place.push(Instruction::CallIntrinsic {
        dst,
        intrinsic: Intrinsic::JsonHold { file, names: held.names },
        args: vec![argument],
        ret_ty,
    });
    func.blocks[b].splice_instructions(i..=i, in_place);
}

/// For a decode at `at`, the index of the call that parsed its value, what it parsed and its result.
fn parse_before(
    instructions: &[Instruction],
    at: usize,
    parsers: &HashMap<FuncId, FieldParse>,
) -> Option<(usize, Parse, Temp)> {
    let Instruction::CallIntrinsic {
        intrinsic: Intrinsic::FromJson { target, view: false, source: JsonSource::Value, .. },
        args,
        ..
    } = &instructions[at]
    else {
        return None;
    };
    if !parsed_directly(target) {
        return None;
    }
    let tree = *args.first()?;
    for read in (0..at).rev() {
        match &instructions[read] {
            Instruction::Call { dst, callee, args, .. } if *dst == tree => {
                let [argument] = args.as_slice() else { return None };
                let parse = match callee {
                    CallTarget::Named(name) if name == READ_JSON => Parse::File(*argument),
                    CallTarget::Named(name) if name == PARSE_JSON => Parse::Text(*argument),
                    CallTarget::Direct(id) if parsers.contains_key(id) => Parse::Field(*id, *argument),
                    _ => return None,
                };
                return Some((read, parse, tree));
            }
            other if inert(other) => {}
            _ => return None,
        }
    }
    None
}
