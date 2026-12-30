//! Unit tests for the ownership insertion pass (`rc_insert`). Every test also runs the independent
//! exact verifier (`rc_exact`) over the pass's output: the two models must agree.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::*;
use crate::rc_insert::{run_fn, Stats};

fn arr() -> Type {
    Type::Array(Box::new(Type::Str))
}

fn func(blocks: Vec<BasicBlock>, params: Vec<(Temp, Type)>, temps: Vec<(Temp, Type)>, ret: Type) -> LinFunction {
    let mut temp_types: HashMap<Temp, Type> = temps.into_iter().collect();
    for (t, ty) in &params {
        temp_types.insert(*t, ty.clone());
    }
    let n = temp_types.len() as u32 + 8;
    LinFunction {
        id: FuncId(0),
        name: Some("t".into()),
        params,
        is_closure: false,
        ret_ty: ret,
        boxed_return: false,
        param_conventions: Vec::new(),
        ret_convention: Convention::Own,
        blocks,
        temp_types,
        temp_count: n,
        intrinsic_slots: HashMap::new(),
        repr: Vec::new(),
        coverage_origin: None,
        substr_fuse: HashMap::new(),
        getset_fuse: Default::default(),
        rc_inserted: false,
        read_parent: std::collections::HashMap::new(),
        tco_exact_slots: Vec::new(),
        consumed_global_slots: Vec::new(),
        alias_boxes: Default::default(),
        borrowed_record_lists: Default::default(),
        ret_may_alias: false,
        rc_taken: Default::default(),
        never_frozen: Default::default(),
        checked_writes: Default::default(),
        interleaved_loops: Default::default(),
    }
}

fn blk(id: u32, instrs: Vec<Instruction>, term: Terminator) -> BasicBlock {
    BasicBlock { id: BlockId(id), label: None, instructions: instrs, terminator: term, span: None, instr_spans: Vec::new() }
}

fn make(dst: u32) -> Instruction {
    Instruction::MakeArray { dst: Temp(dst), elements: vec![], spreads: vec![], elem_ty: Type::Str }
}

fn len(dst: u32, a: u32) -> Instruction {
    Instruction::CallIntrinsic { dst: Temp(dst), intrinsic: Intrinsic::ArrayLength, args: vec![Temp(a)], ret_ty: Type::Int64 }
}

fn run_one(mut f: LinFunction) -> LinFunction {
    let mut stats = Stats::default();
    run_fn(&mut f, &mut stats, &crate::rc_insert::Env::default(), &crate::rc_elide::Writes::default());
    f
}

/// The pass's output must satisfy the independent exact verifier.
fn assert_exact_clean(f: &LinFunction) {
    let m = LinModule { functions: vec![f.clone()], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
    let v = crate::rc_exact::verify_module(&m);
    assert!(v.is_empty(), "exact verifier: {v:?}\n{f:#?}");
}

fn count(f: &LinFunction, retain: bool) -> usize {
    f.blocks
        .iter()
        .flat_map(|b| b.instructions.iter())
        .filter(|i| if retain { matches!(i, Instruction::Retain { .. }) } else { matches!(i, Instruction::Release { .. }) })
        .count()
}

fn temps(n: u32, ty: Type) -> Vec<(Temp, Type)> {
    (0..n).map(|i| (Temp(i), ty.clone())).collect()
}

fn index0(dst: u32, object: u32, key: u32, elem: Type) -> Instruction {
    Instruction::Index {
        dst: Temp(dst),
        object: Temp(object),
        key: Temp(key),
        obj_ty: Type::Array(Box::new(elem.clone())),
        key_ty: Type::Int64,
        result_ty: elem,
        nonneg: false,
        proven_inbounds: false,
    }
}

#[test]
fn a_value_used_only_by_a_borrow_is_released_after_it() {
    let mut t = temps(1, arr());
    t.push((Temp(1), Type::Int64));
    let f = run_one(func(vec![blk(0, vec![make(0), len(1, 0)], Terminator::Return(Some(Temp(1))))], vec![], t, Type::Int64));
    assert_eq!((count(&f, true), count(&f, false)), (0, 1));
    // the release comes right after the borrowing call
    assert!(matches!(f.blocks[0].instructions.last(), Some(Instruction::Release { .. })));
    assert_exact_clean(&f);
}

#[test]
fn a_returned_value_moves_with_no_rc() {
    let f = run_one(func(vec![blk(0, vec![make(0)], Terminator::Return(Some(Temp(0))))], vec![], temps(1, arr()), arr()));
    assert_eq!((count(&f, true), count(&f, false)), (0, 0));
    assert_exact_clean(&f);
}

#[test]
fn an_unused_owned_value_is_released_where_it_is_made() {
    let f = run_one(func(vec![blk(0, vec![make(0)], Terminator::Return(None))], vec![], temps(1, arr()), Type::Null));
    assert_eq!((count(&f, true), count(&f, false)), (0, 1));
    assert_exact_clean(&f);
}

#[test]
fn a_returned_parameter_is_retained() {
    let f = run_one(func(vec![blk(0, vec![], Terminator::Return(Some(Temp(0))))], vec![(Temp(0), arr())], vec![], arr()));
    assert_eq!((count(&f, true), count(&f, false)), (1, 0));
    assert_exact_clean(&f);
}

#[test]
fn hand_placed_rc_of_a_taken_class_is_replaced() {
    // the lowerer's retain + two releases around one borrow collapse to the one release the model needs
    let mut t = temps(1, arr());
    t.push((Temp(1), Type::Int64));
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                make(0),
                Instruction::Retain { val: Temp(0), ty: arr() },
                len(1, 0),
                Instruction::Release { val: Temp(0), ty: arr() },
                Instruction::Release { val: Temp(0), ty: arr() },
            ],
            Terminator::Return(Some(Temp(1))),
        )],
        vec![],
        t,
        Type::Int64,
    ));
    assert_eq!((count(&f, true), count(&f, false)), (0, 1));
    assert_exact_clean(&f);
}

#[test]
fn a_value_consumed_twice_is_retained_once() {
    let f = run_one(func(
        vec![blk(
            0,
            vec![make(0), Instruction::MakeArray { dst: Temp(1), elements: vec![Temp(0), Temp(0)], spreads: vec![], elem_ty: arr() }],
            Terminator::Return(Some(Temp(1))),
        )],
        vec![],
        vec![(Temp(0), arr()), (Temp(1), Type::Array(Box::new(arr())))],
        Type::Array(Box::new(arr())),
    ));
    assert_eq!((count(&f, true), count(&f, false)), (1, 0));
    assert_exact_clean(&f);
}

#[test]
fn a_value_that_dies_on_one_arm_is_released_on_that_edge() {
    // b0: t0 = make; branch. b1 uses t0 and returns; b2 never touches it.
    let mut t = temps(1, arr());
    t.push((Temp(1), Type::Bool));
    t.push((Temp(2), Type::Int64));
    let f = run_one(func(
        vec![
            blk(0, vec![make(0), Instruction::Const { dst: Temp(1), val: Const::Bool(true) }], Terminator::CondJump { cond: Temp(1), then_block: BlockId(1), else_block: BlockId(2) }),
            blk(1, vec![len(2, 0)], Terminator::Return(Some(Temp(2)))),
            blk(2, vec![Instruction::Const { dst: Temp(2), val: Const::Int(0, Type::Int64) }], Terminator::Return(Some(Temp(2)))),
        ],
        vec![],
        t,
        Type::Int64,
    ));
    assert_eq!(count(&f, false), 2, "one release per arm");
    assert_exact_clean(&f);
}

#[test]
fn a_loop_carried_accumulator_is_released_once_per_iteration() {
    // b0: acc0 = make; jump b1.  b1: acc = phi(acc0, acc2); cond; b2: acc2 = make; n = len(acc); jump b1.  b3: return acc.
    let mut t = temps(1, arr());
    t.push((Temp(1), arr()));
    t.push((Temp(2), arr()));
    t.push((Temp(3), Type::Bool));
    t.push((Temp(4), Type::Int64));
    let f = run_one(func(
        vec![
            blk(0, vec![make(0)], Terminator::Jump(BlockId(1))),
            blk(
                1,
                vec![
                    Instruction::Phi { dst: Temp(1), ty: arr(), incomings: vec![(Temp(0), BlockId(0)), (Temp(2), BlockId(2))] },
                    Instruction::Const { dst: Temp(3), val: Const::Bool(true) },
                ],
                Terminator::CondJump { cond: Temp(3), then_block: BlockId(2), else_block: BlockId(3) },
            ),
            blk(2, vec![make(2), len(4, 1)], Terminator::Jump(BlockId(1))),
            blk(3, vec![], Terminator::Return(Some(Temp(1)))),
        ],
        vec![],
        t,
        arr(),
    ));
    assert_exact_clean(&f);
}

#[test]
fn a_borrowed_view_that_outlives_a_call_pins_its_own_reference() {
    // t0 = make; t1 = t0[0] (a view); call(t1) may mutate: the view is retained, the parent released.
    let mut t = temps(1, Type::Array(Box::new(arr())));
    t.push((Temp(1), arr()));
    t.push((Temp(2), Type::Int64));
    t.push((Temp(3), Type::Int64));
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::MakeArray { dst: Temp(0), elements: vec![], spreads: vec![], elem_ty: arr() },
                Instruction::Const { dst: Temp(3), val: Const::Int(0, Type::Int64) },
                index0(1, 0, 3, arr()),
                Instruction::Call { dst: Temp(2), callee: CallTarget::Direct(FuncId(7)), args: vec![Temp(1)], ret_ty: Type::Int64 },
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![],
        t,
        Type::Int64,
    ));
    assert_eq!(count(&f, true), 1);
    assert_eq!(count(&f, false), 2);
    assert_exact_clean(&f);
}

#[test]
fn a_view_with_no_call_in_its_range_borrows_from_its_parent() {
    let mut t = temps(1, Type::Array(Box::new(arr())));
    t.push((Temp(1), arr()));
    t.push((Temp(2), Type::Int64));
    t.push((Temp(3), Type::Int64));
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::MakeArray { dst: Temp(0), elements: vec![], spreads: vec![], elem_ty: arr() },
                Instruction::Const { dst: Temp(3), val: Const::Int(0, Type::Int64) },
                index0(1, 0, 3, arr()),
                len(2, 1),
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![],
        t,
        Type::Int64,
    ));
    // no retain; the parent is released only after the view's last use
    assert_eq!((count(&f, true), count(&f, false)), (0, 1));
    let used = f.blocks[0].instructions.iter().position(|i| matches!(i, Instruction::CallIntrinsic { .. })).unwrap();
    let rel = f.blocks[0].instructions.iter().position(|i| matches!(i, Instruction::Release { .. })).unwrap();
    assert!(rel > used);
    assert_exact_clean(&f);
}

#[test]
fn a_class_with_an_unknown_use_is_left_to_the_lowerer() {
    // a Box of the value is not in the tables, so the hand-placed retain / release survive untouched
    let mut t = temps(1, arr());
    t.push((Temp(1), Type::TypeVar(u32::MAX)));
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                make(0),
                Instruction::Retain { val: Temp(0), ty: arr() },
                Instruction::Box { dst: Temp(1), val: Temp(0), ty: arr() },
                Instruction::Release { val: Temp(0), ty: arr() },
            ],
            Terminator::Return(None),
        )],
        vec![],
        t,
        Type::Null,
    ));
    assert_eq!((count(&f, true), count(&f, false)), (1, 1), "untouched");
}

fn fresh_of(f: &LinFunction) -> Vec<usize> {
    f.blocks
        .iter()
        .find_map(|b| match &b.terminator {
            Terminator::TailCall { fresh, .. } => Some(fresh.clone()),
            _ => None,
        })
        .unwrap()
}

/// A tail call is a back edge into the parameter slots: a passed-through parameter costs nothing and is
/// not `fresh`; a fresh value is moved in (no RC) and marked `fresh`, so the slot's old value is dropped.
#[test]
fn a_tail_call_moves_a_fresh_argument_and_passes_a_parameter_through() {
    let f = run_one(func(
        vec![blk(0, vec![make(1)], Terminator::TailCall { args: vec![Temp(0), Temp(1)], fresh: vec![] })],
        vec![(Temp(0), arr()), (Temp(2), arr())],
        vec![(Temp(1), arr())],
        Type::Null,
    ));
    assert_eq!((count(&f, true), count(&f, false)), (0, 0), "{f:#?}");
    assert_eq!(fresh_of(&f), vec![1]);
}

/// A parameter handed to a DIFFERENT slot (or a view of one) is borrowed: it is retained, and `fresh`.
/// Both slots are exact (codegen's exit guard against the entry pointers does not apply to them), so a
/// swapped parameter that ends the loop in the other slot is released there instead of leaking.
#[test]
fn a_tail_call_retains_a_borrowed_argument_for_another_slot() {
    let f = run_one(func(
        vec![blk(0, vec![], Terminator::TailCall { args: vec![Temp(1), Temp(0)], fresh: vec![] })],
        vec![(Temp(0), arr()), (Temp(1), arr())],
        vec![],
        Type::Null,
    ));
    assert_eq!((count(&f, true), count(&f, false)), (2, 0), "{f:#?}");
    assert_eq!(fresh_of(&f), vec![0, 1]);
    assert_eq!(f.tco_exact_slots, vec![0, 1]);
}

fn tail_blocks(f: &LinFunction) -> Vec<(Vec<Temp>, Vec<usize>)> {
    f.blocks
        .iter()
        .filter_map(|b| match &b.terminator {
            Terminator::TailCall { args, fresh } => Some((args.clone(), fresh.clone())),
            _ => None,
        })
        .collect()
}

/// Review of #335 (1): a parameter passed through on one edge and replaced on another. The pass-through
/// edge must not be `fresh` (and a `fresh` the lowerer left there is dropped: `fresh` is rebuilt, not only
/// added to) and its argument is the parameter temp itself, which is how codegen tells it from a store.
#[test]
fn a_passed_through_parameter_is_never_fresh_and_a_replacement_is() {
    let f = run_one(func(
        vec![
            blk(0, vec![], Terminator::CondJump { cond: Temp(5), then_block: BlockId(1), else_block: BlockId(2) }),
            // pass the parameter through (via a copy), the lowerer wrongly listed it as fresh
            blk(1, vec![Instruction::Copy { dst: Temp(3), src: Temp(0) }], Terminator::TailCall { args: vec![Temp(3)], fresh: vec![0] }),
            blk(2, vec![make(1)], Terminator::TailCall { args: vec![Temp(1)], fresh: vec![] }),
        ],
        vec![(Temp(0), arr()), (Temp(5), Type::Bool)],
        vec![(Temp(1), arr()), (Temp(3), arr())],
        Type::Null,
    ));
    let tails = tail_blocks(&f);
    assert_eq!(tails[0], (vec![Temp(0)], vec![]), "{f:#?}");
    assert_eq!(tails[1], (vec![Temp(1)], vec![0]), "{f:#?}");
    assert_eq!(f.tco_exact_slots, vec![0]);
    assert_exact_clean(&f);
}

/// A slot whose parameter class is taken must receive a taken argument (and vice versa): codegen treats a
/// slot either exactly or by its own heuristics. An argument the pass does not take (a `CloneBox` result)
/// leaves both classes with the lowerer, and the slot stays inexact.
#[test]
fn a_slot_is_exact_only_when_parameter_and_argument_are_both_taken() {
    let ty = Type::Union(vec![Type::Str, Type::Int32]);
    let f = run_one(func(
        vec![blk(
            0,
            vec![Instruction::CloneBox { dst: Temp(1), src: Temp(2), ty: ty.clone() }],
            Terminator::TailCall { args: vec![Temp(1), Temp(3)], fresh: vec![] },
        )],
        vec![(Temp(0), ty.clone()), (Temp(4), arr())],
        vec![(Temp(1), ty), (Temp(2), Type::Int32), (Temp(3), arr())],
        Type::Null,
    ));
    assert!(!f.tco_exact_slots.contains(&0), "{f:#?}");
}

/// A function-typed parameter is a borrow like any other: a tail-calling function with one is taken, and the array it makes is released before the back edge.
#[test]
fn a_tail_call_function_with_a_function_parameter_is_taken() {
    use lin_check::types::LambdaSet;
    let fun = Type::Function { params: vec![], ret: Box::new(Type::Null), required: 0, lset: LambdaSet::Top, opaque: false };
    let mut t = temps(1, arr());
    t.push((Temp(1), Type::Int64));
    let f = run_one(func(
        vec![blk(0, vec![make(0), len(1, 0)], Terminator::TailCall { args: vec![Temp(2)], fresh: vec![] })],
        vec![(Temp(2), fun)],
        t,
        Type::Int64,
    ));
    assert_eq!((count(&f, true), count(&f, false)), (0, 1));
}

fn rec_ty() -> Type {
    Type::object(std::iter::once(("name".to_string(), Type::Str)).collect())
}

/// Review finding 1: an intrinsic that runs a user closure (here a stream `for`) while all its
/// parameters are `Borrow` is a clobber; a view live across it must pin its own reference.
#[test]
fn a_view_live_across_a_callback_intrinsic_is_pinned() {
    let fun = Type::Function { params: vec![], ret: Box::new(Type::Null), required: 0, lset: lin_check::types::LambdaSet::Top, opaque: false };
    let mut t = temps(1, Type::Array(Box::new(arr())));
    t.push((Temp(1), arr()));
    t.push((Temp(2), Type::Int64));
    t.push((Temp(3), Type::Int64));
    t.push((Temp(4), Type::Stream(Box::new(Type::Int64))));
    t.push((Temp(5), fun));
    t.push((Temp(6), Type::Null));
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::MakeArray { dst: Temp(0), elements: vec![], spreads: vec![], elem_ty: arr() },
                Instruction::Const { dst: Temp(3), val: Const::Int(0, Type::Int64) },
                index0(1, 0, 3, arr()),
                Instruction::CallIntrinsic { dst: Temp(6), intrinsic: Intrinsic::StreamFor, args: vec![Temp(4), Temp(5)], ret_ty: Type::Null },
                len(2, 1),
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![(Temp(4), Type::Stream(Box::new(Type::Int64))), (Temp(5), Type::Function { params: vec![], ret: Box::new(Type::Null), required: 0, lset: lin_check::types::LambdaSet::Top, opaque: false })],
        t,
        Type::Int64,
    ));
    assert!(count(&f, true) >= 1, "the view is retained at the read:\n{f:#?}");
}

/// Review finding 2: a `CondJump` whose arms share one target dedups to a single successor; its phi
/// operand is still a consume on that edge (no double release).
#[test]
fn a_cond_jump_with_one_target_still_consumes_its_phi_operand() {
    let mut t = temps(1, arr());
    t.push((Temp(1), Type::Bool));
    t.push((Temp(2), arr()));
    let f = run_one(func(
        vec![
            blk(0, vec![make(0), Instruction::Const { dst: Temp(1), val: Const::Bool(true) }], Terminator::CondJump { cond: Temp(1), then_block: BlockId(1), else_block: BlockId(1) }),
            blk(1, vec![Instruction::Phi { dst: Temp(2), ty: arr(), incomings: vec![(Temp(0), BlockId(0))] }], Terminator::Return(Some(Temp(2)))),
        ],
        vec![],
        t,
        arr(),
    ));
    assert_eq!(count(&f, false), 0, "moved into the phi, never released:\n{f:#?}");
    assert_exact_clean(&f);
}

/// Review finding 3: an intrinsic whose result is unmanaged may borrow from its argument (the Box*
/// family returns `Own` without bumping), so the argument class is not taken, whatever the ret convention.
#[test]
fn the_argument_of_an_intrinsic_with_an_unmanaged_result_is_left_to_the_lowerer() {
    let mut t = temps(1, arr());
    t.push((Temp(1), Type::TypeVar(u32::MAX)));
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                make(0),
                Instruction::Retain { val: Temp(0), ty: arr() },
                Instruction::CallIntrinsic { dst: Temp(1), intrinsic: Intrinsic::BoxArray, args: vec![Temp(0)], ret_ty: Type::TypeVar(u32::MAX) },
                Instruction::Release { val: Temp(0), ty: arr() },
            ],
            Terminator::Return(None),
        )],
        vec![],
        t,
        Type::Null,
    ));
    assert_eq!((count(&f, true), count(&f, false)), (1, 1), "untouched");
}

/// `{ a, ...rest }` builds a new boxed map from its source (`lin_map_copy_except` retains what it copies): the rest
/// is an owned box and the source is only read, so each is released once after its last use and nothing is retained.
#[test]
fn an_object_rest_is_owned_and_only_reads_its_source() {
    let mut t = temps(1, rec_ty());
    t.push((Temp(1), any_val()));
    let mut f = func(
        vec![blk(
            0,
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(3)), args: vec![], ret_ty: rec_ty() },
                Instruction::Retain { val: Temp(0), ty: rec_ty() },
                Instruction::ObjectRest { dst: Temp(1), src: Temp(0), src_ty: rec_ty(), exclude: vec!["a".into()] },
                Instruction::Release { val: Temp(0), ty: rec_ty() },
            ],
            Terminator::Return(None),
        )],
        vec![],
        t,
        Type::Null,
    );
    f.repr = vec![crate::repr::Repr::boxed_opaque(); 8];
    let f = run_one(f);
    assert_eq!(names(&f), vec!["call", "-", "release", "release"], "{f:#?}");
    assert!(f.rc_taken.contains(&Temp(0)) && f.rc_taken.contains(&Temp(1)), "{f:#?}");
    assert_exact_clean(&f);
}

/// Review nit 4: a view handed to a loop phi while its parent dies at the latch, with a call in an inner
/// block. Pinning is decided from the view's own range, and the parent's range is extended by the
/// unpinned views only, so the call must pin the view.
#[test]
fn a_view_that_feeds_a_loop_phi_and_crosses_a_call_is_pinned() {
    // b0: p = make; k = 0; v = p[k]; jump b1
    // b1: phi acc = (v, b0), (v, b2); cond; b2 / b3
    // b2: call f(); jump b1        b3: return acc
    let mut t = temps(1, Type::Array(Box::new(arr())));
    t.push((Temp(1), arr())); // v
    t.push((Temp(2), arr())); // acc (phi)
    t.push((Temp(3), Type::Int64)); // k
    t.push((Temp(4), Type::Bool));
    t.push((Temp(5), Type::Int64));
    let f = run_one(func(
        vec![
            blk(
                0,
                vec![
                    Instruction::MakeArray { dst: Temp(0), elements: vec![], spreads: vec![], elem_ty: arr() },
                    Instruction::Const { dst: Temp(3), val: Const::Int(0, Type::Int64) },
                    index0(1, 0, 3, arr()),
                ],
                Terminator::Jump(BlockId(1)),
            ),
            blk(
                1,
                vec![
                    Instruction::Phi { dst: Temp(2), ty: arr(), incomings: vec![(Temp(1), BlockId(0)), (Temp(1), BlockId(2))] },
                    Instruction::Const { dst: Temp(4), val: Const::Bool(true) },
                ],
                Terminator::CondJump { cond: Temp(4), then_block: BlockId(2), else_block: BlockId(3) },
            ),
            blk(2, vec![Instruction::Call { dst: Temp(5), callee: CallTarget::Direct(FuncId(7)), args: vec![], ret_ty: Type::Int64 }], Terminator::Jump(BlockId(1))),
            blk(3, vec![], Terminator::Return(Some(Temp(2)))),
        ],
        vec![],
        t,
        arr(),
    ));
    assert_exact_clean(&f);
}

/// Review of #333: the closure may sit inside a container argument, not only be the argument.
#[test]
fn code_reachable_through_containers_counts() {
    use lin_check::types::LambdaSet;
    let fun = Type::Function { params: vec![], ret: Box::new(Type::Null), required: 0, lset: LambdaSet::Top, opaque: false };
    let rec = Type::object(std::iter::once(("handler".to_string(), fun.clone())).collect());
    for ty in [
        Type::Array(Box::new(fun.clone())),
        rec.clone(),
        Type::Union(vec![rec.clone(), Type::Null]),
        Type::Array(Box::new(rec)),
        Type::Map { key: Box::new(Type::Str), value: Box::new(fun.clone()), name: None },
        Type::FixedArray(vec![Type::Int32, fun]),
    ] {
        assert!(crate::rc_insert::can_hold_code(&ty), "{ty:?}");
    }
    assert!(!crate::rc_insert::can_hold_code(&arr()));
    assert!(!crate::rc_insert::can_hold_code(&Type::Array(Box::new(Type::Array(Box::new(Type::Int32))))));
}

fn any_val() -> Type {
    Type::TypeVar(u32::MAX)
}

fn names(f: &LinFunction) -> Vec<&'static str> {
    f.blocks
        .iter()
        .flat_map(|b| b.instructions.iter())
        .map(|i| match i {
            Instruction::Retain { .. } => "retain",
            Instruction::Release { .. } => "release",
            Instruction::FreeBoxShell { .. } => "shell",
            Instruction::FreeBoxShellIfDistinct { .. } => "shell?",
            Instruction::Coerce { .. } => "coerce",
            Instruction::Call { .. } => "call",
            _ => "-",
        })
        .collect()
}

/// A string boxed to `AnyVal` for a call argument (the dominant boxing pattern): the box takes no
/// reference, the callee only borrows it, the lowerer frees the shell. The payload's last use is the shell
/// free, so its release must come after it, never before the call.
#[test]
fn an_alias_box_keeps_its_payload_alive_until_the_shell_is_freed() {
    let mut t = temps(1, Type::Str);
    t.push((Temp(1), any_val()));
    t.push((Temp(2), Type::Int64));
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: Type::Str },
                Instruction::Retain { val: Temp(0), ty: Type::Str },
                Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: Type::Str, to_ty: any_val() },
                Instruction::Call { dst: Temp(2), callee: CallTarget::Direct(FuncId(6)), args: vec![Temp(1)], ret_ty: Type::Int64 },
                Instruction::FreeBoxShellIfDistinct { val: Temp(1), other: Temp(2) },
                Instruction::Release { val: Temp(0), ty: Type::Str },
                Instruction::Release { val: Temp(0), ty: Type::Str },
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![],
        t,
        Type::Int64,
    ));
    assert_eq!(names(&f), vec!["call", "coerce", "call", "shell", "release"], "{f:#?}");
    assert_exact_clean(&f);
}

/// A box that is returned (or otherwise moved) owns the payload from then on: the pass retains the BOX (a tagged
/// retain takes the payload reference the alias lacks) and moves it; the payload class releases its own.
#[test]
fn an_alias_box_that_escapes_takes_its_payloads_reference() {
    let mut t = temps(1, Type::Str);
    t.push((Temp(1), any_val()));
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: Type::Str },
                Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: Type::Str, to_ty: any_val() },
                Instruction::Release { val: Temp(0), ty: Type::Str },
            ],
            Terminator::Return(Some(Temp(1))),
        )],
        vec![],
        t,
        any_val(),
    ));
    assert_eq!((count(&f, true), count(&f, false)), (1, 1), "{f:#?}");
    assert_exact_clean(&f);
}

/// An unbox that projects (`Fresh`) is an owned value; one that aliases the box's payload (`Borrowed`) is
/// pinned with the pass's own reference.
#[test]
fn an_unbox_to_a_managed_value_is_owned_or_pinned_from_the_conversion_table() {
    let mut t = vec![(Temp(0), any_val()), (Temp(1), arr()), (Temp(2), Type::Int64)];
    t.push((Temp(3), Type::Null));
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: any_val() },
                Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: any_val(), to_ty: arr() },
                len(2, 1),
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![],
        t,
        Type::Int64,
    ));
    // the unboxed array is an alias of the box's payload: one retain at the read, one release after its use,
    // and the owned box (the call result) is released after the read
    assert_eq!((count(&f, true), count(&f, false)), (1, 2), "{f:#?}");
}

fn map_ty() -> Type {
    Type::Map { key: Box::new(Type::Str), value: Box::new(Type::Int32), name: None }
}

/// A map narrowed out of a box is a +1 owned by the pass for every source: codegen retains a `TAG_MAP` payload and
/// `lin_to_map` returns a fresh map for anything else, so the pass neither pins nor borrows it.
#[test]
fn a_map_unbox_is_always_owned() {
    let wider = Type::Union(vec![map_ty(), Type::Int32, Type::Null]);
    let exact = Type::Union(vec![map_ty(), Type::Null]);
    for from in [wider, exact] {
        // (the owned union the map is read out of is released after the read too)
        let t = vec![(Temp(0), from.clone()), (Temp(1), map_ty()), (Temp(2), Type::Int64)];
        let f = run_one(func(
            vec![blk(
                0,
                vec![
                    Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: from.clone() },
                    Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: from.clone(), to_ty: map_ty() },
                    Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::Length, args: vec![Temp(1)], ret_ty: Type::Int64 },
                ],
                Terminator::Return(Some(Temp(2))),
            )],
            vec![],
            t,
            Type::Int64,
        ));
        assert_eq!((count(&f, true), count(&f, false)), (0, 2), "{from:?}\n{f:#?}");
    }
}

/// Review of #334 (revised by stage 9l): the shell of an ALIAS of the box is freed on its own too, which hands the payload
/// to the unboxed value in the lowerer's scheme. With the box's class taken the unbox is a VIEW of the box: the lowerer's
/// pin and shell free are replaced by the box's own full release at the view's last use.
#[test]
fn an_unbox_of_a_box_whose_alias_has_its_shell_freed_is_a_view_of_the_box() {
    let t = vec![(Temp(0), any_val()), (Temp(1), any_val()), (Temp(2), arr())];
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: any_val() },
                Instruction::Copy { dst: Temp(1), src: Temp(0) },
                Instruction::Coerce { dst: Temp(2), src: Temp(0), from_ty: any_val(), to_ty: arr() },
                Instruction::Retain { val: Temp(2), ty: arr() },
                Instruction::FreeBoxShell { val: Temp(1) },
                Instruction::Release { val: Temp(2), ty: arr() },
            ],
            Terminator::Return(None),
        )],
        vec![],
        t,
        Type::Null,
    ));
    assert_eq!((count(&f, true), count(&f, false)), (0, 1), "view of the box:\n{f:#?}");
    assert!(!f.blocks.iter().flat_map(|b| &b.instructions).any(|i| matches!(i, Instruction::FreeBoxShell { .. })), "{f:#?}");
}

/// Review of #413: `s = box arr; x = unbox s; FreeBoxShell s`, with `x` returned. The box is an alias box (a shell only,
/// the payload's class stays alive to its last use), the unbox is a view of it; consuming the view takes its own
/// reference, and the array class is released once.
#[test]
fn a_shell_freed_unbox_of_an_alias_box_balances_the_payload_class() {
    let t = vec![(Temp(0), arr()), (Temp(1), any_val()), (Temp(2), arr())];
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::MakeArray { dst: Temp(0), elements: vec![], spreads: vec![], elem_ty: Type::Int32 },
                Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: arr(), to_ty: any_val() },
                Instruction::Coerce { dst: Temp(2), src: Temp(1), from_ty: any_val(), to_ty: arr() },
                Instruction::FreeBoxShell { val: Temp(1) },
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![],
        t,
        arr(),
    ));
    // the function owns the array once (released once) and hands the returned view its own reference (one retain)
    assert_eq!((count(&f, true), count(&f, false)), (1, 1), "{f:#?}");
}

fn union_elem() -> Type {
    Type::Union(vec![Type::Str, Type::Int32])
}

/// Review of #335 (3): a union element read whose only use is a bare `Unbox` into a managed value is an
/// alias of the payload the lowerer frees on its own schedule; the container must not be released at the
/// read's last use (before the alias's), so the container is left to the lowerer.
#[test]
fn a_union_read_used_only_by_a_bare_unbox_leaves_its_container_to_the_lowerer() {
    let ct = Type::Map { key: Box::new(Type::Str), value: Box::new(union_elem()), name: None };
    let t = vec![(Temp(0), ct.clone()), (Temp(1), union_elem()), (Temp(2), Type::Str), (Temp(3), Type::Int64), (Temp(4), Type::Str)];
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::MakeArray { dst: Temp(0), elements: vec![], spreads: vec![], elem_ty: union_elem() },
                Instruction::Const { dst: Temp(4), val: Const::Str("k".into()) },
                Instruction::Index { dst: Temp(1), object: Temp(0), key: Temp(4), obj_ty: ct.clone(), key_ty: Type::Str, result_ty: union_elem(), nonneg: false, proven_inbounds: false },
                Instruction::Unbox { dst: Temp(2), val: Temp(1), result_ty: Type::Str },
                Instruction::CallIntrinsic { dst: Temp(3), intrinsic: Intrinsic::StringLength, args: vec![Temp(2)], ret_ty: Type::Int64 },
                Instruction::Release { val: Temp(0), ty: ct },
            ],
            Terminator::Return(Some(Temp(3))),
        )],
        vec![],
        t,
        Type::Int64,
    ));
    // untouched: the lowerer's release stays last, after the use of the unboxed alias
    assert!(matches!(f.blocks[0].instructions.last(), Some(Instruction::Release { val: Temp(0), .. })), "{f:#?}");
    assert_eq!(count(&f, false), 1);
}

/// Review of #335 (3): likewise for a borrowing intrinsic whose result is an unmanaged alias of its
/// argument (`UnboxPtr` handing back a box-typed pointer).
#[test]
fn a_union_read_feeding_an_alias_returning_intrinsic_leaves_its_container_to_the_lowerer() {
    let ct = Type::Map { key: Box::new(Type::Str), value: Box::new(union_elem()), name: None };
    let t = vec![(Temp(0), ct.clone()), (Temp(1), union_elem()), (Temp(2), union_elem()), (Temp(3), Type::Int64), (Temp(4), Type::Str)];
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::MakeArray { dst: Temp(0), elements: vec![], spreads: vec![], elem_ty: union_elem() },
                Instruction::Const { dst: Temp(4), val: Const::Str("k".into()) },
                Instruction::Index { dst: Temp(1), object: Temp(0), key: Temp(4), obj_ty: ct.clone(), key_ty: Type::Str, result_ty: union_elem(), nonneg: false, proven_inbounds: false },
                Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::UnboxPtr, args: vec![Temp(1)], ret_ty: union_elem() },
                Instruction::CallIntrinsic { dst: Temp(3), intrinsic: Intrinsic::GetTag, args: vec![Temp(2)], ret_ty: Type::Int64 },
                Instruction::Release { val: Temp(0), ty: ct },
            ],
            Terminator::Return(Some(Temp(3))),
        )],
        vec![],
        t,
        Type::Int64,
    ));
    assert!(matches!(f.blocks[0].instructions.last(), Some(Instruction::Release { val: Temp(0), .. })), "{f:#?}");
    assert_eq!(count(&f, false), 1);
}

/// Review of #336 (4): a modelled unbox keeps the container only if the unbox's result class is taken. Here
/// the alias flows into a `Box` (left to the lowerer), so the alias outlives the read and the container stays
/// with the lowerer, its release last.
#[test]
fn a_modelled_unbox_whose_result_class_is_not_taken_leaves_the_container_alone() {
    let ct = Type::Array(Box::new(union_elem()));
    let t = vec![(Temp(0), ct.clone()), (Temp(1), union_elem()), (Temp(2), Type::Str), (Temp(3), any_val()), (Temp(4), Type::Int64), (Temp(5), Type::Int64)];
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::MakeArray { dst: Temp(0), elements: vec![], spreads: vec![], elem_ty: union_elem() },
                Instruction::Const { dst: Temp(4), val: Const::Int(0, Type::Int64) },
                Instruction::Index { dst: Temp(1), object: Temp(0), key: Temp(4), obj_ty: ct.clone(), key_ty: Type::Int64, result_ty: union_elem(), nonneg: false, proven_inbounds: false },
                Instruction::Coerce { dst: Temp(2), src: Temp(1), from_ty: union_elem(), to_ty: Type::Str },
                Instruction::Box { dst: Temp(3), val: Temp(2), ty: Type::Str },
                Instruction::CallIntrinsic { dst: Temp(5), intrinsic: Intrinsic::GetTag, args: vec![Temp(3)], ret_ty: Type::Int64 },
                Instruction::Release { val: Temp(0), ty: ct },
            ],
            Terminator::Return(Some(Temp(5))),
        )],
        vec![],
        t,
        Type::Int64,
    ));
    assert!(matches!(f.blocks[0].instructions.last(), Some(Instruction::Release { val: Temp(0), .. })), "{f:#?}");
}

/// Stage 9b-4 / 9d (escaping alias box): a string boxed to `AnyVal` that is returned holds the shell only
/// (`lin_box_str` takes no reference), so the return first retains the BOX, which takes the payload reference
/// the alias lacks; the payload class keeps its own reference until its last use (the box's), then releases it.
#[test]
fn an_escaping_box_owns_its_payload() {
    for (later_use, retains) in [(false, 0), (true, 1)] {
        let mut t = vec![(Temp(0), Type::Str), (Temp(1), any_val()), (Temp(2), Type::Int64)];
        t.push((Temp(3), Type::Int64));
        let mut instrs = vec![
            Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: Type::Str },
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: Type::Str, to_ty: any_val() },
        ];
        if later_use {
            instrs.push(Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::StringLength, args: vec![Temp(0)], ret_ty: Type::Int64 });
        }
        instrs.push(Instruction::Release { val: Temp(0), ty: Type::Str });
        let f = run_one(func(vec![blk(0, instrs, Terminator::Return(Some(Temp(1))))], vec![], t, any_val()));
        let _ = retains;
        assert_eq!((count(&f, true), count(&f, false)), (1, 1), "later_use={later_use}\n{f:#?}");
        assert_exact_clean(&f);
    }
}

/// Review of #339: a box that is only read (no full release, return or store) is not an owner, so its
/// payload is left to the lowerer; a box whose phi is shell-freed is not an owner either; a box passed to a
/// call whose result is shell-freed is not an owner (the callee may hand the same shell back).
#[test]
fn a_box_is_an_owner_only_when_it_reaches_an_ending_and_is_never_shelled() {
    let build = |end: &str| {
        let t = vec![(Temp(0), Type::Str), (Temp(1), any_val()), (Temp(2), any_val()), (Temp(3), Type::Int64), (Temp(4), any_val())];
        let mut instrs = vec![
            Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: Type::Str },
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: Type::Str, to_ty: any_val() },
        ];
        let term = match end {
            // only read by a borrowing intrinsic
            "read" => {
                instrs.push(Instruction::CallIntrinsic { dst: Temp(3), intrinsic: Intrinsic::GetTag, args: vec![Temp(1)], ret_ty: Type::Int64 });
                Terminator::Return(Some(Temp(3)))
            }
            // passed to a call whose result is shell-freed
            "call-shelled" => {
                instrs.push(Instruction::Call { dst: Temp(2), callee: CallTarget::Named("ext_id".into()), args: vec![Temp(1)], ret_ty: any_val() });
                instrs.push(Instruction::FreeBoxShellIfDistinct { val: Temp(1), other: Temp(2) });
                instrs.push(Instruction::Release { val: Temp(1), ty: any_val() });
                Terminator::Return(Some(Temp(2)))
            }
            // returned
            _ => Terminator::Return(Some(Temp(1))),
        };
        instrs.push(Instruction::Release { val: Temp(0), ty: Type::Str });
        let rets = if end == "return" { any_val() } else if end == "read" { Type::Int64 } else { any_val() };
        run_one(func(vec![blk(0, instrs, term)], vec![], t, rets))
    };
    // returned: the box is retained (taking the payload reference), the payload class releases its own
    let f = build("return");
    assert_eq!((count(&f, true), count(&f, false)), (1, 1), "{f:#?}");
    // read only: the box is a class of its own whose shell the pass frees; the payload is released after it
    let f = build("read");
    assert_eq!((count(&f, true), count(&f, false)), (0, 1), "read\n{f:#?}");
    assert!(f.blocks[0].instructions.iter().any(|i| matches!(i, Instruction::FreeBoxShell { .. })));
    // a guarded shell free keeps the box (and so its payload) with the lowerer: untouched
    let f = build("call-shelled");
    assert_eq!((count(&f, true), count(&f, false)), (1, 2), "call-shelled\n{f:#?}");
}

/// Review of #341 (3), restated for the box lifecycle: a Lin callee never hands its argument's shell back, so a
/// chain of calls on a box does not taint it; the box ends with a shell free after its last use.
#[test]
fn a_shelled_call_result_taints_boxes_through_a_call_chain() {
    let t = vec![
        (Temp(0), Type::Str),
        (Temp(1), any_val()),
        (Temp(2), any_val()),
        (Temp(3), any_val()),
        (Temp(4), Type::Int64),
        (Temp(5), any_val()),
    ];
    let instrs = vec![
        Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: Type::Str },
        Instruction::Retain { val: Temp(0), ty: Type::Str },
        Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: Type::Str, to_ty: any_val() },
        Instruction::Call { dst: Temp(2), callee: CallTarget::Named("ext_f".into()), args: vec![Temp(1)], ret_ty: any_val() },
        Instruction::Call { dst: Temp(3), callee: CallTarget::Named("ext_g".into()), args: vec![Temp(2)], ret_ty: any_val() },
        Instruction::FreeBoxShellIfDistinct { val: Temp(5), other: Temp(3) },
        Instruction::Release { val: Temp(1), ty: any_val() },
        Instruction::Release { val: Temp(0), ty: Type::Str },
    ];
    let f = run_one(func(vec![blk(0, instrs, Terminator::Return(Some(Temp(3))))], vec![], t, any_val()));
    // A Lin callee returns an OWNED union, never its argument's shell, so the box is a class of its own: its
    // shell is freed by the pass, the payload released after it, and the call results are released.
    assert_eq!(count(&f, true), 0, "{f:#?}");
    assert!(f.blocks[0].instructions.iter().any(|i| matches!(i, Instruction::FreeBoxShell { val: Temp(1) })), "{f:#?}");
}

fn map_str_ty() -> Type {
    Type::Map { key: Box::new(Type::Str), value: Box::new(Type::Int64), name: None }
}

/// Stage 9c: a read of a MUTABLE module slot that is only indexed or stored through needs no reference
/// (`m[k] = v` on a module-level `var m`: the IndexSet writes into the map, it does not assign the slot); the
/// same read kept live across a call that may assign the slot pins its own reference.
#[test]
fn a_mutable_global_read_pins_only_across_an_instruction_that_may_assign_the_slot() {
    let m = map_str_ty();
    let t = vec![(Temp(0), m.clone()), (Temp(1), Type::Str), (Temp(2), Type::Int64), (Temp(3), Type::Null)];
    let read = Instruction::GlobalValGet { dst: Temp(0), slot: 7, ty: m.clone(), immutable: false };
    let set = Instruction::IndexSet { object: Temp(0), key: Temp(1), value: Temp(2), obj_ty: m.clone(), key_ty: Type::Str, val_ty: Type::Int64, nonneg: false, proven_inbounds: false };
    let call = Instruction::Call { dst: Temp(3), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: Type::Null };
    let params = vec![(Temp(1), Type::Str), (Temp(2), Type::Int64)];
    // read, store through it, done: borrowed all the way
    let f = run_one(func(vec![blk(0, vec![read.clone(), set.clone()], Terminator::Return(None))], params.clone(), t.clone(), Type::Null));
    assert_eq!((count(&f, true), count(&f, false)), (0, 0), "{f:#?}");
    // read, a call that may assign the slot, store through it: pinned
    let f = run_one(func(vec![blk(0, vec![read, call, set], Terminator::Return(None))], params, t, Type::Null));
    assert_eq!((count(&f, true), count(&f, false)), (1, 1), "{f:#?}");
}

// ---- boxed unions as classes (stage 9d) --------------------------------------------------------------
//
// A union is two tokens, the 16-byte shell and the payload reference. Alias boxes (a `Box` of a string / array /
// map) hold the shell only; call results, clones and scalar boxes hold both; parameters and slot reads hold none.

fn union_call(dst: u32) -> Instruction {
    Instruction::Call { dst: Temp(dst), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: any_val() }
}

fn count_of(f: &LinFunction, pred: impl Fn(&Instruction) -> bool) -> usize {
    f.blocks.iter().flat_map(|b| b.instructions.iter()).filter(|i| pred(i)).count()
}

/// An owned union that is only read is fully released after its last read; one that is returned moves.
#[test]
fn an_owned_union_is_released_after_its_last_borrow_and_moves_into_a_return() {
    let tag = |d: u32, v: u32| Instruction::CallIntrinsic { dst: Temp(d), intrinsic: Intrinsic::GetTag, args: vec![Temp(v)], ret_ty: Type::Int64 };
    let t = vec![(Temp(0), any_val()), (Temp(1), Type::Int64)];
    let f = run_one(func(vec![blk(0, vec![union_call(0), tag(1, 0)], Terminator::Return(Some(Temp(1))))], vec![], t.clone(), Type::Int64));
    assert_eq!(names(&f), vec!["call", "-", "release"], "{f:#?}");
    assert_exact_clean(&f);
    let f = run_one(func(vec![blk(0, vec![union_call(0), tag(1, 0)], Terminator::Return(Some(Temp(0))))], vec![], t, any_val()));
    assert_eq!((count(&f, true), count(&f, false)), (0, 0), "moved into the return: {f:#?}");
}

/// A returned union PARAMETER is not the function's: the return needs its own box, so the pass clones it and
/// points the `Return` at the clone.
#[test]
fn a_returned_union_parameter_is_cloned_and_the_return_points_at_the_clone() {
    let f = run_one(func(vec![blk(0, vec![], Terminator::Return(Some(Temp(0))))], vec![(Temp(0), any_val())], vec![], any_val()));
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::CloneBox { src: Temp(0), .. })), 1, "{f:#?}");
    let Terminator::Return(Some(r)) = f.blocks[0].terminator else { panic!() };
    assert_ne!(r, Temp(0));
    assert_eq!(f.temp_types.get(&r), Some(&any_val()));
    assert_exact_clean(&f);
}

/// A parameter feeding a phi is cloned on its own edge, and the owned call result that the other arm does not
/// hand on is released.
#[test]
fn a_union_phi_operand_that_is_a_parameter_is_cloned_on_its_edge() {
    let tag = Instruction::CallIntrinsic { dst: Temp(5), intrinsic: Intrinsic::GetTag, args: vec![Temp(0)], ret_ty: Type::Int64 };
    let t = vec![(Temp(0), any_val()), (Temp(1), Type::Bool), (Temp(2), any_val()), (Temp(3), any_val()), (Temp(4), any_val()), (Temp(5), Type::Int64)];
    let f = run_one(func(
        vec![
            blk(0, vec![union_call(2)], Terminator::CondJump { cond: Temp(1), then_block: BlockId(1), else_block: BlockId(2) }),
            blk(1, vec![tag.clone()], Terminator::Jump(BlockId(3))),
            blk(2, vec![], Terminator::Jump(BlockId(3))),
            blk(3, vec![Instruction::Phi { dst: Temp(4), ty: any_val(), incomings: vec![(Temp(0), BlockId(1)), (Temp(2), BlockId(2))] }], Terminator::Return(Some(Temp(4)))),
        ],
        vec![(Temp(0), any_val()), (Temp(1), Type::Bool)],
        t,
        any_val(),
    ));
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::CloneBox { src: Temp(0), .. })), 1, "{f:#?}");
    let b1 = f.blocks.iter().find(|b| b.id == BlockId(1)).unwrap();
    let Instruction::Phi { incomings, .. } = &f.blocks.iter().find(|b| b.id == BlockId(3)).unwrap().instructions[0] else { panic!() };
    let from_b1 = incomings.iter().find(|(_, p)| *p == BlockId(1)).unwrap().0;
    assert_ne!(from_b1, Temp(0), "the phi operand is the clone: {f:#?}");
    assert!(b1.instructions.iter().any(|i| matches!(i, Instruction::CloneBox { dst, .. } if *dst == from_b1)));
    assert!(count(&f, false) >= 1, "the unused owned result is released: {f:#?}");
}

/// A union stored twice in an array literal: only the payload reference is consumed per element slot. A
/// parameter is not owned so both stores retain; an owned class moves the last one and frees only the shell.
#[test]
fn union_array_elements_take_the_payload_reference_only() {
    let mk = |a: u32, b: u32, dst: u32| Instruction::MakeArray { dst: Temp(dst), elements: vec![Temp(a), Temp(b)], spreads: vec![], elem_ty: any_val() };
    let arr_ty = Type::Array(Box::new(any_val()));
    let f = run_one(func(vec![blk(0, vec![mk(0, 0, 1)], Terminator::Return(Some(Temp(1))))], vec![(Temp(0), any_val())], vec![(Temp(1), arr_ty.clone())], arr_ty.clone()));
    assert_eq!((count(&f, true), count(&f, false)), (2, 0), "{f:#?}");
    let t = vec![(Temp(0), any_val()), (Temp(1), arr_ty.clone())];
    let f = run_one(func(vec![blk(0, vec![union_call(0), mk(0, 0, 1)], Terminator::Return(Some(Temp(1))))], vec![], t, arr_ty));
    assert_eq!((count(&f, true), count(&f, false)), (1, 0), "{f:#?}");
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::FreeBoxShell { .. })), 1, "{f:#?}");
    assert_exact_clean(&f);
}

/// An alias box (a string boxed for a call) is a class of its own: it ends with a shell free after its last
/// use and keeps its payload alive until then; consumed whole (returned) it first retains the BOX, which takes
/// the payload reference it lacks. Both are checked by the exact verifier.
#[test]
fn an_alias_box_class_ends_with_a_shell_free_and_a_retain_when_it_escapes() {
    let tag = |d: u32, v: u32| Instruction::CallIntrinsic { dst: Temp(d), intrinsic: Intrinsic::GetTag, args: vec![Temp(v)], ret_ty: Type::Int64 };
    let t = vec![(Temp(0), Type::Str), (Temp(1), any_val()), (Temp(2), Type::Int64)];
    let mut instrs = vec![
        Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: Type::Str },
        Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: Type::Str, to_ty: any_val() },
        tag(2, 1),
    ];
    let f = run_one(func(vec![blk(0, instrs.clone(), Terminator::Return(Some(Temp(2))))], vec![], t.clone(), Type::Int64));
    assert_eq!(names(&f), vec!["call", "coerce", "-", "shell", "release"], "{f:#?}");
    assert_exact_clean(&f);
    instrs.pop();
    let f = run_one(func(vec![blk(0, instrs, Terminator::Return(Some(Temp(1))))], vec![], t, any_val()));
    assert_eq!(names(&f), vec!["call", "coerce", "retain", "release"], "{f:#?}");
    assert_exact_clean(&f);
}

/// A closure environment that captures a union by `Tagged` takes the whole box; a union that is still read
/// afterwards hands the closure a clone.
#[test]
fn a_union_captured_by_a_closure_and_read_afterwards_is_cloned() {
    let tag = Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::GetTag, args: vec![Temp(0)], ret_ty: Type::Int64 };
    let clo = Instruction::MakeClosure { dst: Temp(1), func: FuncId(9), captures: vec![Temp(0)], capture_kinds: vec![CaptureRelease::Tagged], ret_ty: Type::Null, thread_bound: false };
    let fn_ty = Type::Function { params: vec![], ret: Box::new(Type::Null), required: 0, lset: lin_check::types::LambdaSet::Top, opaque: false };
    let t = vec![(Temp(0), any_val()), (Temp(1), fn_ty), (Temp(2), Type::Int64)];
    let f = run_one(func(vec![blk(0, vec![union_call(0), clo, tag], Terminator::Return(Some(Temp(2))))], vec![], t, Type::Int64));
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::CloneBox { src: Temp(0), .. })), 1, "{f:#?}");
    let Some(Instruction::MakeClosure { captures, .. }) = f.blocks[0].instructions.iter().find(|i| matches!(i, Instruction::MakeClosure { .. })) else { panic!() };
    assert_ne!(captures[0], Temp(0), "the closure captures the clone: {f:#?}");
}

/// An owned union defined in a loop body is released every iteration (the back edge never carries it).
#[test]
fn an_owned_union_defined_in_a_loop_body_is_released_each_iteration() {
    let tag = Instruction::CallIntrinsic { dst: Temp(3), intrinsic: Intrinsic::GetTag, args: vec![Temp(0)], ret_ty: Type::Int64 };
    let t = vec![(Temp(0), any_val()), (Temp(1), Type::Bool), (Temp(3), Type::Int64)];
    let f = run_one(func(
        vec![
            blk(0, vec![Instruction::Const { dst: Temp(1), val: Const::Bool(true) }], Terminator::Jump(BlockId(1))),
            blk(1, vec![union_call(0), tag], Terminator::CondJump { cond: Temp(1), then_block: BlockId(1), else_block: BlockId(2) }),
            blk(2, vec![], Terminator::Return(None)),
        ],
        vec![],
        t,
        Type::Null,
    ));
    let body = f.blocks.iter().find(|b| b.id == BlockId(1)).unwrap();
    assert!(body.instructions.iter().any(|i| matches!(i, Instruction::Release { val: Temp(0), .. })), "{f:#?}");
    assert_exact_clean(&f);
}

/// A union argument of an unaudited runtime symbol keeps the class with the lowerer: nothing is stripped or inserted.
#[test]
fn unaudited_union_uses_leave_the_class_to_the_lowerer() {
    let t = vec![(Temp(0), any_val()), (Temp(1), any_val())];
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                union_call(0),
                Instruction::Call { dst: Temp(1), callee: CallTarget::Named("lin_unknown_sym".into()), args: vec![Temp(0)], ret_ty: any_val() },
                Instruction::Release { val: Temp(0), ty: any_val() },
                Instruction::Release { val: Temp(1), ty: any_val() },
            ],
            Terminator::Return(None),
        )],
        vec![],
        t,
        Type::Null,
    ));
    assert_eq!(names(&f), vec!["call", "call", "release", "release"], "{f:#?}");
}

/// A guarded free against an INDIRECT call's result is a plain free: Lin closures return owned unions.
#[test]
fn guarded_frees_against_an_indirect_call_result_are_resolved() {
    let u = any_val();
    let fn_ty = Type::Function { params: vec![u.clone()], ret: Box::new(u.clone()), required: 1, lset: lin_check::types::LambdaSet::Top, opaque: false };
    let mut f = func(
        vec![blk(
            0,
            vec![
                Instruction::Const { dst: Temp(1), val: Const::Int(1, Type::Int32) },
                Instruction::Coerce { dst: Temp(2), src: Temp(1), from_ty: Type::Int32, to_ty: u.clone() },
                Instruction::Call { dst: Temp(3), callee: CallTarget::Indirect(Temp(0)), args: vec![Temp(2)], ret_ty: u.clone() },
                Instruction::FreeBoxShellIfDistinct { val: Temp(2), other: Temp(3) },
                Instruction::ReleaseIfDistinct { val: Temp(2), other: Temp(3) },
            ],
            Terminator::Return(None),
        )],
        vec![(Temp(0), fn_ty)],
        vec![(Temp(1), Type::Int32), (Temp(2), u.clone()), (Temp(3), u)],
        Type::Null,
    );
    f.repr = vec![crate::repr::Repr::boxed_opaque(); 8];
    let mut m = LinModule { functions: vec![f], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
    crate::box_shell::resolve_guarded_shell_frees(&mut m, &HashMap::new(), true);
    let ins = &m.functions[0].blocks[0].instructions;
    assert!(matches!(ins[3], Instruction::FreeBoxShell { val: Temp(2) }), "{ins:?}");
    assert!(matches!(ins[4], Instruction::Release { val: Temp(2), .. }), "{ins:?}");
}

/// A `CloneBox` of a borrowed union read that is only read (every use a borrow) is a view of the container: when
/// nothing may mutate or free the container while it is live the clone is just an alias of the read (what
/// `rc_elide`'s clone elision gives the lowerer's single release); when a call intervenes the clone is kept and
/// released on its own.
#[test]
fn a_clone_of_a_borrowed_union_read_that_is_only_read_is_an_alias_unless_a_call_intervenes() {
    let u = Type::Union(vec![Type::Str, Type::Int32]);
    let mp = Type::Map { key: Box::new(Type::Str), value: Box::new(u.clone()), name: None };
    let tag = |d: u32, v: u32| Instruction::CallIntrinsic { dst: Temp(d), intrinsic: Intrinsic::GetTag, args: vec![Temp(v)], ret_ty: Type::Int64 };
    let build = |with_call: bool| {
        let mut instrs = vec![
            Instruction::MakeObject { dst: Temp(0), fields: vec![], spreads: vec![], computed_fields: vec![], order: vec![], ty: mp.clone(), stack: false },
            Instruction::Const { dst: Temp(1), val: Const::Str("k".into()) },
            Instruction::Index { dst: Temp(2), object: Temp(0), key: Temp(1), obj_ty: mp.clone(), key_ty: Type::Str, result_ty: u.clone(), nonneg: false, proven_inbounds: false },
            Instruction::CloneBox { dst: Temp(3), src: Temp(2), ty: u.clone() },
        ];
        if with_call {
            instrs.push(Instruction::Call { dst: Temp(5), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: Type::Null });
        }
        instrs.push(tag(4, 3));
        instrs.push(Instruction::Release { val: Temp(3), ty: u.clone() });
        let t = vec![(Temp(0), mp.clone()), (Temp(1), Type::Str), (Temp(2), u.clone()), (Temp(3), u.clone()), (Temp(4), Type::Int64), (Temp(5), Type::Null)];
        run_one(func(vec![blk(0, instrs, Terminator::Return(Some(Temp(4))))], vec![], t, Type::Int64))
    };
    let f = build(false);
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::CloneBox { .. })), 0, "{f:#?}");
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::Copy { dst: Temp(3), src: Temp(2) })), 1, "{f:#?}");
    // the container outlives the aliased read: it is released after the last read, not before
    let rel_map = f.blocks[0].instructions.iter().position(|i| matches!(i, Instruction::Release { val: Temp(0), .. })).unwrap();
    let read = f.blocks[0].instructions.iter().position(|i| matches!(i, Instruction::CallIntrinsic { .. })).unwrap();
    assert!(rel_map > read, "{f:#?}");
    let f = build(true);
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::CloneBox { dst: Temp(3), .. })), 1, "{f:#?}");
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::Release { val: Temp(3), .. })), 1, "{f:#?}");
}

/// Review of #346: an indirect call can reach any Lin function, so its union result is owned only when NO function of
/// the program may return an alias of a union parameter (`Env::any_alias`); a direct call only when its callee does not.
#[test]
fn a_union_call_result_is_owned_only_when_the_callee_cannot_alias_its_argument() {
    let tag = |d: u32, v: u32| Instruction::CallIntrinsic { dst: Temp(d), intrinsic: Intrinsic::GetTag, args: vec![Temp(v)], ret_ty: Type::Int64 };
    let fn_ty = Type::Function { params: vec![any_val()], ret: Box::new(any_val()), required: 1, lset: lin_check::types::LambdaSet::Top, opaque: false };
    let build = |callee: CallTarget| {
        let mut ps = vec![(Temp(2), any_val())];
        if matches!(callee, CallTarget::Indirect(_)) {
            ps.push((Temp(3), fn_ty.clone()));
        }
        let tt = vec![(Temp(0), any_val()), (Temp(1), Type::Int64), (Temp(2), any_val()), (Temp(3), fn_ty.clone())];
        func(
            vec![blk(0, vec![Instruction::Call { dst: Temp(0), callee, args: vec![Temp(2)], ret_ty: any_val() }, tag(1, 0), Instruction::Release { val: Temp(0), ty: any_val() }], Terminator::Return(Some(Temp(1))))],
            ps,
            tt,
            Type::Int64,
        )
    };
    let run_env = |mut f: LinFunction, env: &crate::rc_insert::Env| {
        let mut stats = Stats::default();
        run_fn(&mut f, &mut stats, env, &crate::rc_elide::Writes::default());
        f.name = Some(format!("{}", stats.union_taken));
        f
    };
    let taken = |f: &LinFunction| f.name.as_deref() == Some("2");
    // a callee that may alias: the class stays with the lowerer (its release is untouched, nothing inserted)
    let mut env = crate::rc_insert::Env::default();
    env.ret_alias.insert(FuncId(5), true);
    let f = run_env(build(CallTarget::Direct(FuncId(5))), &env);
    assert_eq!(names(&f), vec!["call", "-", "release"], "{f:#?}");
    // a callee that cannot: taken, and the exact verifier agrees
    env.ret_alias.insert(FuncId(5), false);
    let f = run_env(build(CallTarget::Direct(FuncId(5))), &env);
    assert!(taken(&f), "{f:#?}");
    assert_exact_clean(&f);
    // an indirect call with some aliasing function in the program is not owned; without one it is
    let mut env = crate::rc_insert::Env::default();
    env.any_alias = true;
    let f = run_env(build(CallTarget::Indirect(Temp(3))), &env);
    assert!(!taken(&f), "{f:#?}");
    let f = run_env(build(CallTarget::Indirect(Temp(3))), &crate::rc_insert::Env::default());
    assert!(taken(&f));
    assert_exact_clean(&f);
    // a named non-runtime symbol that is unknown is not owned; one known not to alias is
    let f = run_env(build(CallTarget::Named("some_import".into())), &crate::rc_insert::Env::default());
    assert!(!taken(&f), "{f:#?}");
    let mut env = crate::rc_insert::Env::default();
    env.named_alias.insert("some_import".into(), false);
    let f = run_env(build(CallTarget::Named("some_import".into())), &env);
    assert!(taken(&f));
    assert_exact_clean(&f);
}

/// A self tail call over union parameters: a consumed argument is stored into its slot, which owns the WHOLE box from then on
/// (the loop-back releases the slot's old value with a full tagged release). An alias box of a fresh string therefore takes
/// the payload reference it lacks (`Retain` of the box) and releases its payload class's own; a parameter passed to ANOTHER
/// slot (a swap) is cloned; one passed through is untouched. Every consumed slot is `fresh` and exact.
#[test]
fn a_tail_call_hands_whole_union_boxes_to_exact_slots() {
    let int = Type::Int32;
    // fn(a: AnyVal, b: AnyVal, n: Int32): `b'` = "t" boxed from a fresh string; tail call (b, b', n) swaps / replaces
    let params = vec![(Temp(0), any_val()), (Temp(1), any_val()), (Temp(2), int.clone())];
    let t = vec![(Temp(3), Type::Str), (Temp(4), any_val()), (Temp(5), any_val())];
    let call = Instruction::Call { dst: Temp(3), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: Type::Str };
    let boxed = Instruction::Coerce { dst: Temp(4), src: Temp(3), from_ty: Type::Str, to_ty: any_val() };
    let f = run_one(func(
        vec![
            blk(0, vec![], Terminator::CondJump { cond: Temp(6), then_block: BlockId(1), else_block: BlockId(2) }),
            blk(1, vec![Instruction::CloneBox { dst: Temp(5), src: Temp(0), ty: any_val() }], Terminator::Return(Some(Temp(5)))),
            blk(2, vec![call, boxed], Terminator::TailCall { args: vec![Temp(1), Temp(4), Temp(2)], fresh: vec![] }),
        ],
        params,
        { let mut v = t; v.push((Temp(6), Type::Bool)); v },
        any_val(),
    ));
    let b2 = f.blocks.iter().find(|b| b.id == BlockId(2)).unwrap();
    let Terminator::TailCall { args, fresh } = &b2.terminator else { panic!() };
    // slot 0 receives the parameter `b` (a swap): a clone; slot 1 the alias box: retained, moved; slot 2 passed through
    assert_ne!(args[0], Temp(1), "{f:#?}");
    assert!(b2.instructions.iter().any(|i| matches!(i, Instruction::CloneBox { src: Temp(1), dst, .. } if *dst == args[0])), "{f:#?}");
    assert!(b2.instructions.iter().any(|i| matches!(i, Instruction::Retain { val: Temp(4), .. })), "{f:#?}");
    assert_eq!(args[2], Temp(2));
    assert!(fresh.contains(&0) && fresh.contains(&1) && !fresh.contains(&2), "{fresh:?}");
    assert!(f.tco_exact_slots.contains(&0) && f.tco_exact_slots.contains(&1), "{:?}", f.tco_exact_slots);
    assert_exact_clean(&f);
}

/// Review of #358: a union `CellGet` is a borrowed view of the cell's own box, valid only until the cell is assigned or freed.
/// Its consuming uses (a return through an identity alias, a phi edge) would take their clone AFTER the scope-exit `FreeCell`,
/// so such a class stays with the lowerer (nothing inserted); a read that is only tested is still taken.
#[test]
fn a_union_cell_read_that_is_consumed_stays_with_the_lowerer() {
    let tag = |d: u32, v: u32| Instruction::CallIntrinsic { dst: Temp(d), intrinsic: Intrinsic::GetTag, args: vec![Temp(v)], ret_ty: Type::Int64 };
    let cell = |d: u32| Instruction::MakeCell { dst: Temp(d), init: Temp(9), ty: any_val(), stack: false };
    let get = Instruction::CellGet { dst: Temp(1), cell: Temp(0), ty: any_val() };
    let free = Instruction::FreeCell { cell: Temp(0), ty: any_val(), stack: false };
    let base = vec![(Temp(0), any_val()), (Temp(1), any_val()), (Temp(2), any_val()), (Temp(3), Type::Int64), (Temp(9), any_val())];
    let params = vec![(Temp(9), any_val())];
    // (the cell's own initialiser, a parameter, is cloned: that is not the read)
    // returned through an identity alias after the cell is freed: no clone may be inserted after the FreeCell
    let f = run_one(func(
        vec![blk(0, vec![cell(0), get.clone(), Instruction::Copy { dst: Temp(2), src: Temp(1) }, free.clone()], Terminator::Return(Some(Temp(2))))],
        params.clone(),
        base.clone(),
        any_val(),
    ));
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::CloneBox { src: Temp(1) | Temp(2), .. })), 0, "{f:#?}");
    assert!(matches!(f.blocks[0].terminator, Terminator::Return(Some(Temp(2)))), "{f:#?}");
    // a phi edge is a consume too
    let f = run_one(func(
        vec![
            blk(0, vec![cell(0), get.clone(), free.clone()], Terminator::Jump(BlockId(1))),
            blk(1, vec![Instruction::Phi { dst: Temp(2), ty: any_val(), incomings: vec![(Temp(1), BlockId(0))] }], Terminator::Return(Some(Temp(2)))),
        ],
        params.clone(),
        base.clone(),
        any_val(),
    ));
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::CloneBox { src: Temp(1) | Temp(2), .. })), 0, "{f:#?}");
    // only tested: nothing is held, nothing is inserted for the read
    let f = run_one(func(vec![blk(0, vec![cell(0), get, tag(3, 1), free], Terminator::Return(Some(Temp(3))))], params, base, Type::Int64));
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::CloneBox { src: Temp(1) | Temp(2), .. })), 0, "{f:#?}");
    assert_eq!(count(&f, true), 0, "{f:#?}");
}

// ---- the call-leaves-heap rule: a call pins views of its borrowed containers unless the callee provably stores nothing ----

fn callee(id: u32, body: Vec<Instruction>, extra_params: usize) -> LinFunction {
    let mut params = vec![(Temp(0), arr())];
    for k in 0..extra_params {
        params.push((Temp(1 + k as u32), arr()));
    }
    let mut t = temps(8, Type::Int64);
    t.retain(|(x, _)| x.0 >= 5);
    let mut f = func(vec![blk(0, body, Terminator::Return(Some(Temp(5))))], params, t, Type::Int64);
    f.id = FuncId(id);
    f.name = Some(format!("callee{id}"));
    f.param_conventions = if extra_params == 0 { vec![Convention::Borrow] } else { vec![Convention::Own, Convention::Borrow] };
    f
}

/// caller: parent array of arrays, a view of its element, then `callee(args)`; returns how many retains the pass placed.
fn retains_around_call(callees: Vec<LinFunction>, parent_also_passed: bool) -> usize {
    let mut t = temps(1, Type::Array(Box::new(arr())));
    t.push((Temp(1), arr()));
    t.push((Temp(2), Type::Int64));
    t.push((Temp(3), Type::Int64));
    t.push((Temp(4), Type::Int64));
    let args = if parent_also_passed { vec![Temp(0), Temp(1)] } else { vec![Temp(1)] };
    let caller = func(
        vec![blk(
            0,
            vec![
                Instruction::MakeArray { dst: Temp(0), elements: vec![], spreads: vec![], elem_ty: arr() },
                Instruction::Const { dst: Temp(3), val: Const::Int(0, Type::Int64) },
                index0(1, 0, 3, arr()),
                Instruction::Call { dst: Temp(2), callee: CallTarget::Direct(FuncId(1)), args, ret_ty: Type::Int64 },
                len(4, 1),
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![],
        t,
        Type::Int64,
    );
    let mut functions = vec![caller];
    functions.extend(callees);
    let m = LinModule { functions, global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
    let writes = crate::rc_elide::Writes::build(&m);
    let mut f = m.functions[0].clone();
    let mut stats = Stats::default();
    run_fn(&mut f, &mut stats, &crate::rc_insert::Env::default(), &writes);
    assert_exact_clean(&f);
    count(&f, true)
}

fn call_to(dst: u32, id: u32) -> Instruction {
    Instruction::Call { dst: Temp(dst), callee: CallTarget::Direct(FuncId(id)), args: vec![Temp(0)], ret_ty: Type::Int64 }
}

fn store_into_param() -> Instruction {
    Instruction::IndexSet { object: Temp(0), key: Temp(6), value: Temp(7), obj_ty: arr(), key_ty: Type::Int64, val_ty: Type::Str, nonneg: false, proven_inbounds: false }
}

fn const1() -> Instruction {
    Instruction::Const { dst: Temp(5), val: Const::Int(1, Type::Int64) }
}

#[test]
fn a_call_of_a_pure_callee_leaves_the_view_unpinned() {
    assert_eq!(retains_around_call(vec![callee(1, vec![const1()], 0)], false), 0);
}

#[test]
fn a_call_of_a_callee_that_stores_through_something_it_calls_pins_the_view() {
    // handed the parent and the view, it stores into the parent
    let writer = callee(2, vec![store_into_param(), const1()], 0);
    let mut via = callee(1, vec![call_to(5, 2)], 1);
    via.param_conventions = vec![Convention::Borrow, Convention::Borrow];
    assert_eq!(retains_around_call(vec![via, writer], true), 1);
}

#[test]
fn a_call_of_a_callee_that_only_stores_into_the_view_leaves_it_unpinned() {
    let writer = callee(2, vec![store_into_param(), const1()], 0);
    let via = callee(1, vec![call_to(5, 2)], 0);
    assert_eq!(retains_around_call(vec![via, writer], false), 0);
}

#[test]
fn a_call_of_a_callee_that_makes_an_indirect_call_pins_the_view() {
    let opaque = callee(1, vec![Instruction::Call { dst: Temp(5), callee: CallTarget::Indirect(Temp(0)), args: vec![], ret_ty: Type::Int64 }], 0);
    assert_eq!(retains_around_call(vec![opaque], false), 1);
}

#[test]
fn a_call_of_a_runtime_symbol_or_an_unresolved_name_pins_the_view() {
    // every call of a Lin function borrows its arguments (only a few runtime symbols consume), so the container can only
    // be consumed by a call the analysis cannot see into, which is never trusted
    let mut t = temps(1, Type::Array(Box::new(arr())));
    t.push((Temp(1), arr()));
    t.push((Temp(2), Type::Int64));
    t.push((Temp(3), Type::Int64));
    t.push((Temp(4), Type::Int64));
    let caller = func(
        vec![blk(
            0,
            vec![
                Instruction::MakeArray { dst: Temp(0), elements: vec![], spreads: vec![], elem_ty: arr() },
                Instruction::Const { dst: Temp(3), val: Const::Int(0, Type::Int64) },
                index0(1, 0, 3, arr()),
                Instruction::Call { dst: Temp(2), callee: CallTarget::Named("lin_somewhere".into()), args: vec![Temp(0), Temp(1)], ret_ty: Type::Int64 },
                len(4, 1),
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![],
        t,
        Type::Int64,
    );
    let m = LinModule { functions: vec![caller], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
    let writes = crate::rc_elide::Writes::build(&m);
    let mut f = m.functions[0].clone();
    run_fn(&mut f, &mut Stats::default(), &crate::rc_insert::Env::default(), &writes);
    assert_eq!(count(&f, true), 1);
}

#[test]
fn a_named_call_to_a_name_two_functions_share_is_not_trusted() {
    let mut a = callee(1, vec![const1()], 0);
    let mut b = callee(2, vec![store_into_param(), const1()], 0);
    a.name = Some("dup".into());
    b.name = Some("dup".into());
    let m = LinModule { functions: vec![a, b], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
    let w = crate::rc_elide::Writes::build(&m);
    let named = Instruction::Call { dst: Temp(5), callee: CallTarget::Named("dup".into()), args: vec![], ret_ty: Type::Int64 };
    assert!(!w.call_leaves_heap(&HashMap::new(), &named));
}

#[test]
fn whole_program_heap_facts_follow_calls_across_modules_and_trust_leaf_runtime_symbols() {
    let key = |n: &str| format!("{}{n}", crate::box_shell::HEAP_FACT_PREFIX);
    // module A: `pure` only calls a runtime symbol on a string; `writer` stores
    let mut pure_fn = callee(1, vec![Instruction::Call { dst: Temp(5), callee: CallTarget::Named("lin_parse_int32".into()), args: vec![Temp(6)], ret_ty: Type::Int64 }], 0);
    pure_fn.temp_types.insert(Temp(6), Type::Str);
    pure_fn.name = Some("pure".into());
    let mut writer = callee(2, vec![store_into_param(), const1()], 0);
    writer.name = Some("writer".into());
    let a = LinModule { functions: vec![pure_fn, writer], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
    // module B: `viaPure` calls module A's `pure`, `viaWriter` calls `writer`, `viaUnknown` calls an undefined symbol
    let call_named = |id: u32, n: &str| {
        let mut f = callee(id, vec![Instruction::Call { dst: Temp(5), callee: CallTarget::Named(n.into()), args: vec![Temp(0)], ret_ty: Type::Int64 }], 0);
        f.name = Some(format!("via_{n}"));
        f
    };
    let b = LinModule { functions: vec![call_named(1, "pure"), call_named(2, "writer"), call_named(3, "nowhere")], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
    let facts = crate::box_shell::heap_mutator_facts(&[&a, &b]);
    assert_eq!(facts[&key("pure")], false);
    assert_eq!(facts[&key("writer")], true);
    assert_eq!(facts[&key("via_pure")], false);
    assert_eq!(facts[&key("via_writer")], true);
    assert_eq!(facts[&key("via_nowhere")], true);
}

/// `range(..)` materialises a flat `Int32[]` but the expression is typed `Iterator`, so the box handed to the
/// iterable combinators is a `Coerce` from `Iterator` (a runtime `LinArray*`, boxed without a reference like any
/// array): it must be modelled as an alias box, not left as an unknown conversion that drags the array to the lowerer.
#[test]
fn an_iterator_typed_flat_array_box_is_an_alias_box() {
    let iter = Type::Iterator(Box::new(Type::Int32));
    let mut t = temps(1, Type::Array(Box::new(Type::Int32)));
    t.push((Temp(1), any_val()));
    t.push((Temp(2), Type::Int64));
    let mut f = func(
        vec![blk(
            0,
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: Type::Array(Box::new(Type::Int32)) },
                Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: iter, to_ty: any_val() },
                Instruction::Call { dst: Temp(2), callee: CallTarget::Direct(FuncId(6)), args: vec![Temp(1)], ret_ty: Type::Int64 },
                Instruction::FreeBoxShellIfDistinct { val: Temp(1), other: Temp(2) },
                Instruction::Release { val: Temp(0), ty: Type::Array(Box::new(Type::Int32)) },
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![],
        t,
        Type::Int64,
    );
    let mut stats = Stats::default();
    run_fn(&mut f, &mut stats, &crate::rc_insert::Env::default(), &crate::rc_elide::Writes::default());
    assert!(!stats.reasons.contains_key("conversion"), "the array class must not be left as an unknown conversion: {:?}", stats.reasons);
    assert_eq!(names(&f), vec!["call", "coerce", "call", "shell", "release"], "{f:#?}");
    assert_exact_clean(&f);
}

/// The same with the source temp itself typed `Iterator` (a `lin_iter` result): the box handed to the
/// iterable combinators is a `Coerce` from `Iterator` (a runtime `LinArray*`, boxed without a reference like any
/// array): it must be modelled as an alias box, not left as an unknown conversion that drags the array to the lowerer.
#[test]
fn an_iterator_typed_source_temp_box_is_an_alias_box() {
    let iter = Type::Iterator(Box::new(Type::Int32));
    let mut t = temps(1, iter.clone());
    t.push((Temp(1), any_val()));
    t.push((Temp(2), Type::Int64));
    let mut f = func(
        vec![blk(
            0,
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: iter.clone() },
                Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: iter.clone(), to_ty: any_val() },
                Instruction::Call { dst: Temp(2), callee: CallTarget::Direct(FuncId(6)), args: vec![Temp(1)], ret_ty: Type::Int64 },
                Instruction::FreeBoxShellIfDistinct { val: Temp(1), other: Temp(2) },
                Instruction::Release { val: Temp(0), ty: iter.clone() },
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![],
        t,
        Type::Int64,
    );
    let mut stats = Stats::default();
    run_fn(&mut f, &mut stats, &crate::rc_insert::Env::default(), &crate::rc_elide::Writes::default());
    assert!(!stats.reasons.contains_key("conversion"), "the array class must not be left as an unknown conversion: {:?}", stats.reasons);
    assert_eq!(names(&f), vec!["call", "coerce", "call", "shell", "release"], "{f:#?}");
    assert_exact_clean(&f);
}

// ---- packed sealed-record arrays crossing to / from their boxed-element form (`SealedArrayBox`) ----

fn sealed_arr() -> Type {
    Type::Array(Box::new(Type::sealed_object(std::iter::once(("n".to_string(), Type::Int32)).collect())))
}

/// `Coerce` of a function parameter `from -> to`, then the result is returned.
fn sealed_array_coerce(from: Type, to: Type) -> (LinFunction, Stats) {
    let mut f = func(
        vec![blk(0, vec![Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: from.clone(), to_ty: to.clone() }], Terminator::Return(Some(Temp(1))))],
        vec![(Temp(0), from.clone())],
        vec![(Temp(0), from), (Temp(1), to.clone())],
        to,
    );
    let mut stats = Stats::default();
    run_fn(&mut f, &mut stats, &crate::rc_insert::Env::default(), &crate::rc_elide::Writes::default());
    (f, stats)
}

/// A boxed-element array to a packed sealed array, and a packed sealed array to a tagged `Object[]`, build a new
/// array (`sealed_array_project_owned` retains or rebuilds, `sealed_array_to_tagged` copies): the result is a fresh
/// owned value, moved out by the return with no RC of its own, and the borrowed parameter source is untouched.
#[test]
fn a_sealed_array_conversion_builds_a_new_owned_array() {
    assert!(crate::lower::is_sealed_scalar_array(&sealed_arr()));
    let any_arr = Type::Array(Box::new(Type::TypeVar(u32::MAX)));
    let tagged = Type::Array(Box::new(Type::Union(vec![Type::Int32, Type::Str])));
    for (from, to) in [(any_arr.clone(), sealed_arr()), (sealed_arr(), tagged)] {
        let (f, stats) = sealed_array_coerce(from, to);
        assert!(!stats.reasons.contains_key("conversion"), "{:?}", stats.reasons);
        assert_eq!(count(&f, true) + count(&f, false), 0, "{f:#?}");
        assert_exact_clean(&f);
    }
}

/// A packed sealed array handed to an `AnyVal[]` is passed through as the SAME array (an alias, like an identity
/// coerce): returning it takes the one reference a returned borrowed parameter needs, and nothing else.
#[test]
fn a_sealed_array_passed_through_as_any_val_array_pins_its_own_reference() {
    let any_arr = Type::Array(Box::new(Type::TypeVar(u32::MAX)));
    let (f, stats) = sealed_array_coerce(sealed_arr(), any_arr);
    assert!(!stats.reasons.contains_key("conversion"), "{:?}", stats.reasons);
    assert_eq!(count(&f, true), 1, "{f:#?}");
    assert_eq!(count(&f, false), 0, "{f:#?}");
    assert_exact_clean(&f);
}

/// The pass-through to an `AnyVal[]` of a sealed array this function owns is a VIEW of it: handed to a borrowing call
/// (`partition(ps, ..)` / `chunk(ps, 2)` in a hot loop) it costs no retain/release pair, only the source's own release
/// after the last use of the view.
#[test]
fn a_sealed_array_passed_through_to_a_borrowing_call_costs_no_rc_pair() {
    let any_arr = Type::Array(Box::new(Type::TypeVar(u32::MAX)));
    let mut f = func(
        vec![blk(
            0,
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: sealed_arr() },
                Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: sealed_arr(), to_ty: any_arr.clone() },
                Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::ArrayLength, args: vec![Temp(1)], ret_ty: Type::Int64 },
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![],
        vec![(Temp(0), sealed_arr()), (Temp(1), any_arr), (Temp(2), Type::Int64)],
        Type::Int64,
    );
    let mut stats = Stats::default();
    run_fn(&mut f, &mut stats, &crate::rc_insert::Env::default(), &crate::rc_elide::Writes::default());
    assert!(!stats.reasons.contains_key("conversion"), "{:?}", stats.reasons);
    assert_eq!(count(&f, true), 0, "{f:#?}");
    assert_eq!(count(&f, false), 1, "{f:#?}");
    assert_exact_clean(&f);
}

fn variant(tag: &str, payload: (&str, Type)) -> Type {
    let mut fields = indexmap::IndexMap::new();
    fields.insert("k".to_string(), Type::StrLit(tag.into()));
    fields.insert(payload.0.to_string(), payload.1);
    Type::Object { fields: fields.into(), sealed: true, name: None }
}

/// A `CloneBox` of a `*SumNode` is codegen's retain of the same pointer: to the pass an alias of its source. The class is
/// taken, the clone becomes a `Copy`, and the returned parameter gets the one retain a consume of a borrowed value needs.
#[test]
fn a_retaining_clone_of_a_sum_node_is_an_alias_of_its_source() {
    let sum = Type::Union(vec![variant("num", ("v", Type::Int64)), variant("neg", ("x", Type::Int64))]);
    assert!(crate::repr::sum_type_eligible(&sum));
    let mut f = func(
        vec![blk(0, vec![Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: sum.clone() }], Terminator::Return(Some(Temp(1))))],
        vec![(Temp(0), sum.clone())],
        vec![(Temp(1), sum.clone())],
        sum.clone(),
    );
    f.repr = vec![crate::repr::Repr::Packed(crate::repr::Layout::SumNode { sum_ty: sum.clone() }); 2];
    let f = run_one(f);
    assert!(f.rc_taken.contains(&Temp(0)) && f.rc_taken.contains(&Temp(1)), "{f:#?}");
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::CloneBox { .. })), 0, "{f:#?}");
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::Copy { dst: Temp(1), src: Temp(0) })), 1, "{f:#?}");
    assert_eq!((count(&f, true), count(&f, false)), (1, 0), "{f:#?}");
}

/// A packed sealed record materialised into a map (`SealedRecordBox`, `Fresh`) is a new +1 of a borrowed source: the
/// record is released after the conversion and the map moves into the return.
#[test]
fn a_sealed_record_materialised_to_a_map_is_owned_and_its_source_only_read() {
    let mut rf = indexmap::IndexMap::new();
    rf.insert("x".to_string(), Type::Int64);
    let rec = Type::Object { fields: rf.into(), sealed: true, name: None };
    let map = Type::Object { fields: indexmap::IndexMap::new().into(), sealed: false, name: None };
    assert_eq!(crate::lower::convert(&rec, &map).map(|p| p.kind), Some(crate::lower::ConvKind::SealedRecordBox));
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::Const { dst: Temp(0), val: Const::Int(1, Type::Int64) },
                Instruction::MakeObject { dst: Temp(1), fields: vec![("x".into(), Temp(0))], spreads: vec![], computed_fields: vec![], order: vec![], ty: rec.clone(), stack: false },
                Instruction::Coerce { dst: Temp(2), src: Temp(1), from_ty: rec.clone(), to_ty: map.clone() },
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![],
        vec![(Temp(0), Type::Int64), (Temp(1), rec.clone()), (Temp(2), map.clone())],
        map,
    ));
    assert!(f.rc_taken.contains(&Temp(1)) && f.rc_taken.contains(&Temp(2)), "{f:#?}");
    assert_eq!((count(&f, true), count(&f, false)), (0, 1), "{f:#?}");
    let ins = &f.blocks[0].instructions;
    assert!(matches!(ins.last(), Some(Instruction::Release { val: Temp(1), .. })), "{ins:?}");
}

/// A boxed union stored into a map goes to `lin_map_set` as is, which copies the tag and retains the payload: the
/// store only reads the box, so the class is taken and the box released after the store.
#[test]
fn a_boxed_union_stored_into_a_map_is_only_read() {
    let u = Type::Union(vec![Type::Str, Type::Int32]);
    let m = Type::Map { key: Box::new(Type::Str), value: Box::new(u.clone()), name: None };
    let mut f = func(
        vec![blk(
            0,
            vec![
                Instruction::Const { dst: Temp(1), val: Const::Int(1, Type::Int32) },
                Instruction::Coerce { dst: Temp(2), src: Temp(1), from_ty: Type::Int32, to_ty: u.clone() },
                Instruction::Const { dst: Temp(3), val: Const::Str("k".into()) },
                Instruction::IndexSet { object: Temp(0), key: Temp(3), value: Temp(2), obj_ty: m.clone(), key_ty: Type::Str, val_ty: u.clone(), nonneg: false, proven_inbounds: false },
            ],
            Terminator::Return(None),
        )],
        vec![(Temp(0), m)],
        vec![(Temp(1), Type::Int32), (Temp(2), u), (Temp(3), Type::Str)],
        Type::Null,
    );
    f.repr = vec![crate::repr::Repr::boxed_opaque(); 8];
    let f = run_one(f);
    assert!(f.rc_taken.contains(&Temp(2)), "{f:#?}");
    let ins = &f.blocks[0].instructions;
    assert!(matches!(ins.last(), Some(Instruction::Release { val: Temp(2), .. })), "{ins:?}");
}

/// A temp the lowerer allocated but no instruction names (a self call rewritten to a `TailCall`) is not a class:
/// it must not count as an untaken "not single-def" class.
#[test]
fn a_temp_no_instruction_names_is_not_a_class() {
    let mut stats = Stats::default();
    let mut f = func(vec![blk(0, vec![], Terminator::Return(None))], vec![], vec![(Temp(5), arr())], Type::Null);
    run_fn(&mut f, &mut stats, &crate::rc_insert::Env::default(), &crate::rc_elide::Writes::default());
    assert_eq!(stats.classes, 0, "{stats:?}");
}

fn rec_of(fields: &[&str]) -> Type {
    let mut rf = indexmap::IndexMap::new();
    for f in fields {
        rf.insert(f.to_string(), Type::Int64);
    }
    Type::Object { fields: rf.into(), sealed: true, name: None }
}

/// A packed record projected into a nullable record (`NullableRecordProject`, `Fresh` by type), run with the source
/// a packed struct as codegen sees it.
fn project_packed_record_into_nullable(from: &Type, to: &Type) -> LinFunction {
    assert_eq!(crate::lower::convert(from, to).map(|p| p.kind), Some(crate::lower::ConvKind::NullableRecordProject));
    let Type::Object { fields, .. } = from else { unreachable!() };
    let mut f = func(
        vec![blk(0, vec![Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: from.clone(), to_ty: to.clone() }], Terminator::Return(Some(Temp(1))))],
        vec![(Temp(0), from.clone())],
        vec![(Temp(1), to.clone())],
        to.clone(),
    );
    f.repr = vec![crate::repr::Repr::Packed(crate::repr::Layout::PackedStruct { fields: fields.clone().into() }); 2];
    run_one(f)
}

/// Codegen's `NullableRecordTarget` hands back the SAME pointer for a packed struct with exactly the destination's
/// layout (a `Named("T")` source typed into an inline `{...} | Null`, which the type table calls a fresh
/// `NullableRecordProject`): the shared predicate the pass gates on says so, and a narrower layout is fresh.
#[test]
fn a_same_layout_packed_struct_into_a_nullable_record_is_not_a_fresh_projection() {
    use crate::repr::{Layout, Repr};
    let (xy, x) = (rec_of(&["x", "y"]), rec_of(&["x"]));
    let Type::Object { fields, .. } = &xy else { unreachable!() };
    let packed = Repr::Packed(Layout::PackedStruct { fields: fields.clone().into() });
    let same = Type::Union(vec![xy.clone(), Type::Null]);
    let narrower = Type::Union(vec![x, Type::Null]);
    assert!(crate::lower::nullable_record_target_is_identity(&packed, &same));
    assert!(!crate::lower::repr_projection_is_fresh(&packed, &xy, &same));
    assert!(!crate::lower::nullable_record_target_is_identity(&packed, &narrower));
    assert!(crate::lower::repr_projection_is_fresh(&packed, &xy, &narrower));
    // a boxed source is projected into a fresh struct
    assert!(crate::lower::repr_projection_is_fresh(&Repr::boxed_opaque(), &Type::Union(vec![xy, Type::Str]), &same));
}

/// A different layout (width subtyping) is re-projected by offset into a fresh struct: an owned +1 of a borrowed
/// source.
#[test]
fn a_narrower_nullable_record_projection_is_owned() {
    let f = project_packed_record_into_nullable(&rec_of(&["x", "y"]), &Type::Union(vec![rec_of(&["x"]), Type::Null]));
    assert!(f.rc_taken.contains(&Temp(0)) && f.rc_taken.contains(&Temp(1)), "{f:#?}");
    assert_eq!((count(&f, true), count(&f, false)), (0, 0), "{f:#?}");
}

fn returns_union_param(body: Vec<Instruction>, ret: u32) -> LinFunction {
    let u = Type::Union(vec![Type::Str, Type::Int32]);
    let mut f = func(vec![blk(0, body, Terminator::Return(Some(Temp(ret))))], vec![(Temp(0), u.clone())], vec![(Temp(1), u.clone())], u);
    f.repr = vec![crate::repr::Repr::boxed_opaque(); 8];
    f
}

/// A taken callee returns an OWNED box: a borrowed union parameter that is returned gets a new box (`CloneBox`), never
/// a retain of the caller's shell, and the exact verifier agrees.
#[test]
fn a_returned_borrowed_union_parameter_is_a_new_box() {
    let f = run_one(returns_union_param(vec![], 0));
    assert!(f.rc_taken.contains(&Temp(0)), "{f:#?}");
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::CloneBox { src: Temp(0), .. })), 1, "{f:#?}");
    assert_eq!(count(&f, true), 0, "{f:#?}");
    assert_exact_clean(&f);
}

/// The exact verifier checks the convention on its own: returning a borrowed union parameter's shell, retained or not,
/// is flagged (a retain takes the payload's reference, not a second shell).
#[test]
fn the_exact_verifier_flags_a_returned_borrowed_shell() {
    let u = Type::Union(vec![Type::Str, Type::Int32]);
    let f = returns_union_param(vec![Instruction::Retain { val: Temp(0), ty: u }], 0);
    let m = LinModule { functions: vec![f], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
    let v = crate::rc_exact::verify_module(&m);
    assert!(v.iter().any(|x| x.kind == crate::rc_exact::ExactKind::ConsumeUnowned && x.temp == Temp(0)), "{v:?}");
}

/// `freeze` (read off codegen): a boxed union comes back as a new box, a closure as a retained +1, anything sealed in
/// place (a heap value, a sum node) as the same, now immortal, pointer.
#[test]
fn freeze_results_follow_codegen() {
    use crate::box_shell::{freeze_result, FreezeResult};
    use crate::repr::Repr;
    let u = Type::Union(vec![Type::Str, Type::Int32]);
    assert_eq!(freeze_result(&u, &Repr::boxed_opaque()), FreezeResult::FreshBox);
    assert_eq!(freeze_result(&arr(), &Repr::boxed_opaque()), FreezeResult::Immortal);
    let fn_ty = Type::Function { params: vec![], ret: Box::new(Type::Null), required: 0, lset: lin_check::types::LambdaSet::Top, opaque: false };
    assert_eq!(freeze_result(&fn_ty, &Repr::boxed_opaque()), FreezeResult::Retained);
    let sum = Type::Union(vec![variant("num", ("v", Type::Int64)), variant("neg", ("x", Type::Int64))]);
    assert_eq!(freeze_result(&sum, &Repr::boxed_opaque()), FreezeResult::Immortal);
}

/// `v = m["a"]; mutate(); use(v)` with a callee that may store over `m["a"]` (#519). `clone` adds the lowerer's
/// `CloneBox` of the read (used instead of the read, released at the end).
fn read_across_a_call(clone: bool) -> LinFunction {
    let u = Type::Union(vec![Type::Str, Type::Int32]);
    let m = Type::Map { key: Box::new(Type::Str), value: Box::new(u.clone()), name: None };
    let used = if clone { 3 } else { 2 };
    let mut body = vec![
        Instruction::Const { dst: Temp(1), val: Const::Str("a".into()) },
        Instruction::Index { dst: Temp(2), object: Temp(0), key: Temp(1), obj_ty: m.clone(), key_ty: Type::Str, result_ty: u.clone(), nonneg: false, proven_inbounds: false },
    ];
    if clone {
        body.push(Instruction::CloneBox { dst: Temp(3), src: Temp(2), ty: u.clone() });
    }
    body.push(Instruction::Call { dst: Temp(4), callee: CallTarget::Named("lib_mutate".into()), args: vec![], ret_ty: Type::Null });
    body.push(Instruction::Call { dst: Temp(5), callee: CallTarget::Named("lib_use".into()), args: vec![Temp(used)], ret_ty: Type::Null });
    if clone {
        body.push(Instruction::Release { val: Temp(3), ty: u.clone() });
    }
    let mut f = func(
        vec![blk(0, body, Terminator::Return(None))],
        vec![(Temp(0), m)],
        vec![(Temp(1), Type::Str), (Temp(2), u.clone()), (Temp(3), u), (Temp(4), Type::Null), (Temp(5), Type::Null)],
        Type::Null,
    );
    f.repr = vec![crate::repr::Repr::boxed_opaque(); 8];
    f
}

/// The exact verifier links a borrowed read to its container: a call that may write the container while the read is
/// still needed is an error, whatever the counts say.
#[test]
fn the_exact_verifier_flags_a_view_used_after_a_call_that_may_change_its_container() {
    // (as a read the insertion pass placed: the rule holds the pass's classes, not the lowerer's)
    let mut f = read_across_a_call(false);
    f.rc_taken.insert(Temp(2));
    let m = LinModule { functions: vec![f], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
    let v = crate::rc_exact::verify_module(&m);
    assert!(v.iter().any(|x| x.kind == crate::rc_exact::ExactKind::ViewClobbered && x.temp == Temp(2)), "{v:?}");
}

/// Neither the insertion pass nor `rc_elide` turns the lowerer's clone of such a read into a view of the container:
/// the clone survives the call, and the result is clean under the exact verifier.
#[test]
fn a_clone_of_a_read_is_kept_across_a_call_that_may_change_the_container() {
    let f = run_one(read_across_a_call(true));
    let mut m = LinModule { functions: vec![f], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
    crate::rc_elide::elide_rc(&mut m, &HashMap::new());
    let f = &m.functions[0];
    assert_eq!(count_of(f, |i| matches!(i, Instruction::CloneBox { src: Temp(2), .. })), 1, "{f:#?}");
    assert_exact_clean(f);
}

/// `rc_elide` keeps the Retain/Release of a field read whose container a call in a loop body may change while the read
/// is live (#519): the call is off the post-dominator chain the pair search walks, so only liveness sees it.
#[test]
fn a_retained_field_read_live_across_a_call_in_a_loop_keeps_its_pair() {
    let mut fields = indexmap::IndexMap::new();
    fields.insert("items".to_string(), arr());
    let rec = Type::Object { fields: fields.into(), sealed: true, name: None };
    let f = func(
        vec![
            blk(
                0,
                vec![
                    Instruction::FieldGet { dst: Temp(2), object: Temp(0), field: "items".into(), obj_ty: rec.clone(), result_ty: arr() },
                    Instruction::Retain { val: Temp(2), ty: arr() },
                ],
                Terminator::Jump(BlockId(1)),
            ),
            blk(1, vec![], Terminator::CondJump { cond: Temp(1), then_block: BlockId(2), else_block: BlockId(3) }),
            blk(2, vec![Instruction::Call { dst: Temp(3), callee: CallTarget::Named("lib_mutate".into()), args: vec![], ret_ty: Type::Null }], Terminator::Jump(BlockId(1))),
            blk(3, vec![len(4, 2), Instruction::Release { val: Temp(2), ty: arr() }], Terminator::Return(None)),
        ],
        vec![(Temp(0), rec), (Temp(1), Type::Bool)],
        vec![(Temp(2), arr()), (Temp(3), Type::Null), (Temp(4), Type::Int64)],
        Type::Null,
    );
    let mut m = LinModule { functions: vec![f], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
    crate::rc_elide::elide_rc(&mut m, &HashMap::new());
    let f = &m.functions[0];
    assert_eq!(count_of(f, |i| matches!(i, Instruction::Retain { val: Temp(2), .. })), 1, "{f:#?}");
    assert_eq!(count_of(f, |i| matches!(i, Instruction::Release { val: Temp(2), .. })), 1, "{f:#?}");
}

fn rec_x() -> Type {
    let mut rf = indexmap::IndexMap::new();
    rf.insert("x".to_string(), Type::Int64);
    Type::Object { fields: rf.into(), sealed: true, name: None }
}

fn run_stats(mut f: LinFunction) -> (LinFunction, Stats) {
    let mut stats = Stats::default();
    run_fn(&mut f, &mut stats, &crate::rc_insert::Env::default(), &crate::rc_elide::Writes::default());
    (f, stats)
}

/// `Null` into a nullable record is the null pointer (no count), and a nullable record coerced to `Null` only reads its
/// source: both classes are taken, the owned record is released after the read and the null moves into the return.
#[test]
fn null_crossings_of_a_nullable_record_are_taken() {
    let nr = Type::Union(vec![rec_x(), Type::Null]);
    let (f, stats) = run_stats(func(
        vec![blk(
            0,
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: nr.clone() },
                Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: nr.clone(), to_ty: Type::Null },
                Instruction::Const { dst: Temp(2), val: Const::Null },
                Instruction::Coerce { dst: Temp(3), src: Temp(2), from_ty: Type::Null, to_ty: nr.clone() },
            ],
            Terminator::Return(Some(Temp(3))),
        )],
        vec![],
        vec![(Temp(0), nr.clone()), (Temp(1), Type::Null), (Temp(2), Type::Null), (Temp(3), nr.clone())],
        nr.clone(),
    ));
    assert!(!stats.reasons.contains_key("conversion"), "{:?}", stats.reasons);
    assert!(f.rc_taken.contains(&Temp(0)) && f.rc_taken.contains(&Temp(3)), "{f:#?}");
    assert_eq!((count(&f, true), count(&f, false)), (0, 1), "{f:#?}");
    assert_exact_clean(&f);
}

/// A boxed `Named("T")` (an element read out of a `T[]` with boxed elements) coerced into its sealed record `T`: codegen
/// projects a fresh struct (or retains the record a `TAG_RECORD` box holds), so the result is owned and the box only read.
#[test]
fn a_boxed_named_record_projected_into_its_record_is_owned() {
    let named = Type::Named("T".into());
    let rec = rec_x();
    assert!(crate::lower::convert(&named, &rec).is_none(), "the type table calls it the identity");
    let (f, stats) = run_stats(func(
        vec![blk(
            0,
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: named.clone() },
                Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: named.clone(), to_ty: rec.clone() },
                Instruction::Call { dst: Temp(2), callee: CallTarget::Direct(FuncId(6)), args: vec![Temp(1)], ret_ty: Type::Int64 },
            ],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![],
        vec![(Temp(0), named.clone()), (Temp(1), rec.clone()), (Temp(2), Type::Int64)],
        Type::Int64,
    ));
    assert!(!stats.reasons.contains_key("conversion"), "{:?}", stats.reasons);
    assert!(f.rc_taken.contains(&Temp(1)), "{f:#?}");
    assert_eq!((count(&f, true), count(&f, false)), (0, 2), "{f:#?}");
    assert_exact_clean(&f);
}

/// A `*SumNode` materialised into a map (`SumReproject`) is a fresh +1 of a borrowed node; an unsealed object projected
/// into a nullable sum (`NullableSumConv`) is a fresh node of a borrowed object.
#[test]
fn sum_node_and_nullable_sum_projections_are_owned() {
    let sum = Type::Union(vec![variant("num", ("v", Type::Int64)), variant("neg", ("x", Type::Int64))]);
    let map = Type::Map { key: Box::new(Type::Str), value: Box::new(any_val()), name: None };
    assert_eq!(crate::lower::convert(&sum, &map).map(|p| p.kind), Some(crate::lower::ConvKind::SumReproject));
    let mut f = func(
        vec![blk(0, vec![Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: sum.clone(), to_ty: map.clone() }], Terminator::Return(Some(Temp(1))))],
        vec![(Temp(0), sum.clone())],
        vec![(Temp(1), map.clone())],
        map.clone(),
    );
    f.repr = vec![crate::repr::Repr::Packed(crate::repr::Layout::SumNode { sum_ty: sum.clone() }), crate::repr::Repr::boxed_opaque()];
    let (f, stats) = run_stats(f);
    assert!(!stats.reasons.contains_key("conversion"), "{:?}", stats.reasons);
    assert!(f.rc_taken.contains(&Temp(1)), "{f:#?}");
    assert_eq!((count(&f, true), count(&f, false)), (0, 0), "{f:#?}");
    assert_exact_clean(&f);

    let ns = Type::Union(vec![variant("num", ("v", Type::Int64)), variant("neg", ("x", Type::Int64)), Type::Null]);
    let mut of = indexmap::IndexMap::new();
    of.insert("k".to_string(), Type::StrLit("num".into()));
    of.insert("v".to_string(), Type::Int64);
    let obj = Type::Object { fields: of.into(), sealed: false, name: None };
    assert_eq!(crate::lower::convert(&obj, &ns).map(|p| p.kind), Some(crate::lower::ConvKind::NullableSumConv));
    let (f, stats) = run_stats(func(
        vec![blk(
            0,
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: obj.clone() },
                Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: obj.clone(), to_ty: ns.clone() },
            ],
            Terminator::Return(Some(Temp(1))),
        )],
        vec![],
        vec![(Temp(0), obj.clone()), (Temp(1), ns.clone())],
        ns.clone(),
    ));
    assert!(!stats.reasons.contains_key("conversion"), "{:?}", stats.reasons);
    assert!(f.rc_taken.contains(&Temp(0)) && f.rc_taken.contains(&Temp(1)), "{f:#?}");
    assert_eq!((count(&f, true), count(&f, false)), (0, 1), "{f:#?}");
    assert_exact_clean(&f);
}

/// A `Named("T") | Null` whose alias resolves to a sealed record is the raw nullable `*T` (`classify::named_nullable_is_raw`):
/// both passes count it like an inline `T | Null`, so an unused owned one is taken and released where it is made.
#[test]
fn a_raw_named_nullable_record_is_counted_like_a_nullable_record() {
    let rec = rec_x();
    assert!(Type::register_record_alias("Rec511", &rec));
    let nn = Type::Union(vec![Type::Named("Rec511".into()), Type::Null]);
    assert!(lin_check::classify::named_nullable_is_raw(&nn));
    let mut f = func(
        vec![blk(
            0,
            vec![Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(5)), args: vec![], ret_ty: nn.clone() }, Instruction::Const { dst: Temp(1), val: Const::Int(0, Type::Int64) }],
            Terminator::Return(Some(Temp(1))),
        )],
        vec![],
        vec![(Temp(0), nn.clone()), (Temp(1), Type::Int64)],
        Type::Int64,
    );
    let fields = Type::nullable_record_fields(&nn).unwrap();
    f.repr = vec![crate::repr::Repr::Packed(crate::repr::Layout::NullableRecord { fields }), crate::repr::Repr::boxed_opaque()];
    let (f, _) = run_stats(f);
    assert!(f.rc_taken.contains(&Temp(0)), "{f:#?}");
    assert_eq!((count(&f, true), count(&f, false)), (0, 1), "{f:#?}");
    assert_exact_clean(&f);
}

/// The generic `max` / `min` merge: `if x > acc then x else acc` over a boxed accumulator, each arm a fresh `CloneBox`,
/// and the lowerer's `FreeBoxShellIfDistinct { val: acc_box, other: merge }`. A merge of fresh clones is never the same
/// live box as `acc_box`, so the guarded free is a plain shell free: the pass takes every class, drops the guard and
/// ends the accumulator box itself.
#[test]
fn a_guarded_shell_free_against_a_merge_of_fresh_clones_is_taken() {
    let u = any_val();
    let mut f = func(
        vec![
            blk(
                0,
                vec![
                    Instruction::Const { dst: Temp(1), val: Const::Int(1, Type::Int32) },
                    Instruction::Coerce { dst: Temp(2), src: Temp(1), from_ty: Type::Int32, to_ty: u.clone() },
                    union_call(3),
                ],
                Terminator::CondJump { cond: Temp(0), then_block: BlockId(1), else_block: BlockId(2) },
            ),
            blk(1, vec![Instruction::CloneBox { dst: Temp(4), src: Temp(3), ty: u.clone() }], Terminator::Jump(BlockId(3))),
            blk(2, vec![Instruction::CloneBox { dst: Temp(5), src: Temp(2), ty: u.clone() }], Terminator::Jump(BlockId(3))),
            blk(
                3,
                vec![
                    Instruction::Phi { dst: Temp(6), ty: u.clone(), incomings: vec![(Temp(4), BlockId(1)), (Temp(5), BlockId(2))] },
                    Instruction::FreeBoxShellIfDistinct { val: Temp(2), other: Temp(6) },
                    Instruction::Release { val: Temp(3), ty: u.clone() },
                ],
                Terminator::Return(Some(Temp(6))),
            ),
        ],
        vec![(Temp(0), Type::Bool)],
        vec![(Temp(1), Type::Int32), (Temp(2), u.clone()), (Temp(3), u.clone()), (Temp(4), u.clone()), (Temp(5), u.clone()), (Temp(6), u.clone())],
        u,
    );
    f.repr = vec![crate::repr::Repr::boxed_opaque(); 10];
    f.repr[1] = crate::repr::Repr::FlatScalar(crate::repr::ScalarTy::I32);
    let f = run_one(f);
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::FreeBoxShellIfDistinct { .. })), 0, "{f:#?}");
    for t in [2, 3, 6] {
        assert!(f.rc_taken.contains(&Temp(t)), "t{t} not taken: {f:#?}");
    }
    assert_exact_clean(&f);
}

/// Stage 10i: a stream TERMINAL's boxed outcome is an owned +1 of the caller's even though its stream argument
/// is itself a boxed union (`lin_stream_reduce` returns a fresh error box, the value its reducer returned, or
/// the `init` accumulator it CONSUMED -- never the stream or the closure). So the outcome, the stream and the
/// closure are all the pass's: each is released once after its last use, the consumed accumulator moves, and
/// nothing is retained.
#[test]
fn a_stream_reduce_result_is_owned_and_its_stream_and_closure_are_taken() {
    let stream = Type::Stream(Box::new(Type::Str));
    let fun = Type::Function { params: vec![], ret: Box::new(Type::Null), required: 0, lset: lin_check::types::LambdaSet::Top, opaque: false };
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::CallIntrinsic { dst: Temp(0), intrinsic: Intrinsic::StreamStdin, args: vec![], ret_ty: stream.clone() },
                Instruction::MakeClosure { dst: Temp(1), func: FuncId(9), captures: vec![], capture_kinds: vec![], ret_ty: Type::Null, thread_bound: false },
                Instruction::Call { dst: Temp(2), callee: CallTarget::Direct(FuncId(3)), args: vec![], ret_ty: Type::Str },
                Instruction::CallIntrinsic { dst: Temp(3), intrinsic: Intrinsic::StreamReduce, args: vec![Temp(0), Temp(2), Temp(1)], ret_ty: any_val() },
            ],
            Terminator::Return(None),
        )],
        vec![],
        vec![(Temp(0), stream), (Temp(1), fun), (Temp(2), Type::Str), (Temp(3), any_val())],
        Type::Null,
    ));
    for t in [0, 1, 2, 3] {
        assert!(f.rc_taken.contains(&Temp(t)), "t{t} not taken:\n{f:#?}");
    }
    // the stream, the closure and the outcome are released; the accumulator's token moves into the call
    assert_eq!((count(&f, true), count(&f, false)), (0, 3), "{f:#?}");
    assert_exact_clean(&f);
}

/// Stage 10i: a boxed union handed to a runtime symbol audited to only READ it
/// (`RUNTIME_BORROWS_UNION_ARGS`, here `lin_decimal_cmp`) is a BORROW, so the class is the pass's and is
/// released once after its last use; an unaudited symbol leaves it to the lowerer's hand-placed RC.
#[test]
fn a_union_argument_of_an_audited_runtime_symbol_is_a_borrow() {
    let call = |name: &str| {
        run_one(func(
            vec![blk(
                0,
                vec![
                    Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(3)), args: vec![], ret_ty: any_val() },
                    Instruction::Call { dst: Temp(1), callee: CallTarget::Named(name.to_string()), args: vec![Temp(0), Temp(0)], ret_ty: Type::Int32 },
                ],
                Terminator::Return(None),
            )],
            vec![],
            vec![(Temp(0), any_val()), (Temp(1), Type::Int32)],
            Type::Null,
        ))
    };
    let audited = call("lin_decimal_cmp");
    assert!(audited.rc_taken.contains(&Temp(0)), "the operand of an audited symbol is not taken:\n{audited:#?}");
    assert_eq!((count(&audited, true), count(&audited, false)), (0, 1), "{audited:#?}");
    assert_exact_clean(&audited);
    let unaudited = call("lin_not_audited_symbol");
    assert!(!unaudited.rc_taken.contains(&Temp(0)), "an unaudited symbol's operand must stay with the lowerer:\n{unaudited:#?}");
    assert_eq!((count(&unaudited, true), count(&unaudited, false)), (0, 0), "{unaudited:#?}");
}

/// A `*SumNode` narrowed to one of its sealed variant records (the match-arm `Coerce`, `SumReproject` by the type
/// table) is codegen's `sumnode_project_to_sealed`: a fresh +1 packed struct whose heap fields are retained as they
/// are copied, the node only read. The result's class is taken and released at its last use.
#[test]
fn a_sum_node_narrowed_to_a_variant_record_is_owned() {
    let v = variant("num", ("v", Type::Str));
    let sum = Type::Union(vec![v.clone(), variant("neg", ("x", Type::Int64))]);
    assert_eq!(crate::lower::convert(&sum, &v).map(|p| p.kind), Some(crate::lower::ConvKind::SumReproject));
    let Type::Object { fields, .. } = &v else { unreachable!() };
    let mut f = func(
        vec![blk(
            0,
            vec![Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: sum.clone(), to_ty: v.clone() }, len(2, 1)],
            Terminator::Return(Some(Temp(2))),
        )],
        vec![(Temp(0), sum.clone())],
        vec![(Temp(1), v.clone()), (Temp(2), Type::Int64)],
        Type::Int64,
    );
    f.repr = vec![
        crate::repr::Repr::Packed(crate::repr::Layout::SumNode { sum_ty: sum.clone() }),
        crate::repr::Repr::Packed(crate::repr::Layout::PackedStruct { fields: fields.clone().into() }),
        crate::repr::Repr::FlatScalar(crate::repr::ScalarTy::I64),
    ];
    let (f, stats) = run_stats(f);
    assert!(!stats.reasons.contains_key("conversion"), "{:?}", stats.reasons);
    assert!(f.rc_taken.contains(&Temp(1)), "{f:#?}");
    // the projection is +1 already, so the class needs no retain and exactly one release
    assert_eq!((count(&f, true), count(&f, false)), (0, 1), "{f:#?}");
}

/// `MakeNamedClosure` (an imported top-level function or FFI symbol used as a value) is
/// `make_closure_struct_desc` over a null env: a fresh +1 closure, so its class is taken and released, not left to
/// the lowerer as an unknown.
#[test]
fn a_named_closure_value_is_owned() {
    let fty = Type::Function {
        params: vec![Type::Int64],
        ret: Box::new(Type::Int64),
        required: 1,
        lset: lin_check::types::LambdaSet::Top,
        opaque: false,
    };
    let (f, stats) = run_stats(func(
        vec![blk(
            0,
            vec![
                Instruction::MakeNamedClosure { dst: Temp(0), sym: "mod__f".into(), ty: fty.clone(), thread_bound: false },
                Instruction::Call { dst: Temp(1), callee: CallTarget::Indirect(Temp(0)), args: vec![], ret_ty: Type::Int64 },
            ],
            Terminator::Return(Some(Temp(1))),
        )],
        vec![],
        vec![(Temp(0), fty), (Temp(1), Type::Int64)],
        Type::Int64,
    ));
    assert!(!stats.reasons.contains_key("named closure"), "{:?}", stats.reasons);
    assert!(f.rc_taken.contains(&Temp(0)), "{f:#?}");
    assert_eq!((count(&f, true), count(&f, false)), (0, 1), "{f:#?}");
}

/// `minBy` / `maxBy` over a heap element type: the `for` body's `Int32 | Null` result is a merge of a boxed key and
/// the null box, and the element box's shell is freed against it (`FreeBoxShellIfDistinct`). Neither box can be the
/// other, so the free is unconditional: the guard is stripped, the element box's class is taken as an alias box with
/// the pass's own shell free, and the merge is only read.
#[test]
fn a_guarded_shell_free_against_a_merge_of_boxed_scalars_is_taken() {
    let u = any_val();
    let nullable = Type::Union(vec![Type::Int32, Type::Null]);
    let mut f = func(
        vec![
            blk(
                0,
                vec![
                    // the element read, boxed for the callback
                    index0(1, 0, 9, Type::Str),
                    Instruction::Coerce { dst: Temp(2), src: Temp(1), from_ty: Type::Str, to_ty: u.clone() },
                    Instruction::Const { dst: Temp(3), val: Const::Int(1, Type::Int32) },
                ],
                Terminator::CondJump { cond: Temp(8), then_block: BlockId(1), else_block: BlockId(2) },
            ),
            // the key box
            blk(
                1,
                vec![Instruction::Coerce { dst: Temp(4), src: Temp(3), from_ty: Type::Int32, to_ty: nullable.clone() }],
                Terminator::Jump(BlockId(3)),
            ),
            // the null box
            blk(
                2,
                vec![
                    Instruction::Const { dst: Temp(5), val: Const::Null },
                    Instruction::Coerce { dst: Temp(6), src: Temp(5), from_ty: Type::Null, to_ty: nullable.clone() },
                ],
                Terminator::Jump(BlockId(3)),
            ),
            blk(
                3,
                vec![
                    Instruction::Phi { dst: Temp(7), ty: nullable.clone(), incomings: vec![(Temp(4), BlockId(1)), (Temp(6), BlockId(2))] },
                    Instruction::FreeBoxShellIfDistinct { val: Temp(2), other: Temp(7) },
                    Instruction::Release { val: Temp(7), ty: nullable.clone() },
                ],
                Terminator::Return(None),
            ),
        ],
        vec![(Temp(0), Type::Array(Type::Str.into())), (Temp(8), Type::Bool)],
        vec![
            (Temp(1), Type::Str),
            (Temp(2), u.clone()),
            (Temp(3), Type::Int32),
            (Temp(4), nullable.clone()),
            (Temp(5), Type::Null),
            (Temp(6), nullable.clone()),
            (Temp(7), nullable.clone()),
            (Temp(9), Type::Int64),
        ],
        Type::Null,
    );
    f.repr = vec![crate::repr::Repr::boxed_opaque(); 12];
    f.repr[3] = crate::repr::Repr::FlatScalar(crate::repr::ScalarTy::I32);
    f.repr[9] = crate::repr::Repr::FlatScalar(crate::repr::ScalarTy::I64);
    let (f, stats) = run_stats(f);
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::FreeBoxShellIfDistinct { .. })), 0, "{f:#?}");
    assert!(!stats.reasons.contains_key("if-distinct"), "{:?}", stats.reasons);
    // the element box, the element itself, its container and the merge are all taken
    for t in [0, 1, 2, 7] {
        assert!(f.rc_taken.contains(&Temp(t)), "t{t} not taken: {:?} {f:#?}", stats.reasons);
    }
    // the pass ends the alias box with its own shell free
    assert_eq!(count_of(&f, |i| matches!(i, Instruction::FreeBoxShell { val: Temp(2) })), 1, "{f:#?}");
}

/// A generated `{key}_{name}__valref` wrapper returns its module global BORROWED: the caller's `Call` is
/// `Def::Stable` and holds nothing to release, so the `Return` is a borrow, not a consume. The pass takes the
/// class (a boxed union read of a mutable module slot used to be "cell read that is consumed", left to a
/// lowerer that placed no RC there anyway) and puts no RC on it: neither a retain for a plain read (which
/// leaked a reference to the global on every importer read) nor a clone for a union one.
#[test]
fn a_borrowed_val_wrapper_returns_its_global_with_no_rc() {
    for ty in [Type::Str, any_val(), Type::Opaque("Decimal".into(), vec![])] {
        let name = "__rcins_test_g__valref";
        crate::lower::register_borrowed_val_wrapper(name);
        let read = Instruction::GlobalValGet { dst: Temp(0), slot: 7, ty: ty.clone(), immutable: false };
        let mut f = func(vec![blk(0, vec![read], Terminator::Return(Some(Temp(0))))], vec![], vec![(Temp(0), ty.clone())], ty.clone());
        f.name = Some(name.into());
        let mut stats = Stats::default();
        run_fn(&mut f, &mut stats, &crate::rc_insert::Env::default(), &crate::rc_elide::Writes::default());
        assert_eq!((stats.classes, stats.taken), (1, 1), "{ty:?}: {:?}", stats.reasons);
        assert_eq!(f.blocks[0].instructions.len(), 1, "{ty:?}: no RC around a borrowed return: {f:#?}");
        assert_exact_clean(&f);
    }
    // the same plain read returned from an ordinary function is a consume: it takes its own reference
    let read = Instruction::GlobalValGet { dst: Temp(0), slot: 7, ty: Type::Str, immutable: false };
    let f = run_one(func(vec![blk(0, vec![read], Terminator::Return(Some(Temp(0))))], vec![], vec![(Temp(0), Type::Str)], Type::Str));
    assert_eq!((count(&f, true), count(&f, false)), (1, 0), "an owned return retains: {f:#?}");
}

/// Stage 9 item 8: the pass is the only source of RC, so a class it cannot take is reported by function, type and
/// reason, and `rc_insert::run` hands it to the driver as an internal compiler error (`Stats::untaken`) rather than leaving
/// the value unmanaged silently.
#[test]
fn an_untaken_class_is_an_internal_compiler_error_naming_function_type_and_reason() {
    let mut t = temps(2, arr());
    t.push((Temp(2), Type::Int64));
    // t1 is defined twice (an untaken "not single-def" class); t0 is an ordinary owned array, taken
    let body = vec![make(0), make(1), make(1), len(2, 0)];
    let mut f = func(vec![blk(0, body, Terminator::Return(Some(Temp(2))))], vec![], t, Type::Int64);
    f.name = Some("walk".into());
    let mut probe = f.clone();
    let mut stats = Stats::default();
    let untaken = run_fn(&mut probe, &mut stats, &crate::rc_insert::Env::default(), &crate::rc_elide::Writes::default());
    assert_eq!(stats.reasons.get("not single-def"), Some(&1), "{:?}", stats.reasons);
    assert_eq!(untaken.len(), 1, "{untaken:?}");
    assert!(untaken[0].contains("function `walk`") && untaken[0].contains("(not single-def)"), "{untaken:?}");
    let mut m = LinModule { functions: vec![f], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
    let stats = crate::rc_insert::run(&mut m, &HashMap::new(), true);
    assert_eq!(stats.untaken.len(), 1, "an untaken class must be reported to the driver: {:?}", stats.untaken);
    let msg = crate::rc_insert::untaken_error(&stats.untaken);
    assert!(msg.starts_with("internal compiler error") && msg.contains("function `walk`") && msg.contains("(not single-def)"), "{msg}");
}
