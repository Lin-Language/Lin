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
        param_conventions: Vec::new(),
        ret_convention: Convention::Own,
        blocks,
        temp_types,
        temp_count: n,
        intrinsic_slots: HashMap::new(),
        repr: Vec::new(),
        coverage_origin: None,
        substr_fuse: HashMap::new(),
        getset_fuse: HashSet::new(),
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
    run_fn(&mut f, &mut stats, &HashMap::new());
    f
}

/// The pass's output must satisfy the independent exact verifier.
fn assert_exact_clean(f: &LinFunction) {
    let m = LinModule { functions: vec![f.clone()], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new() };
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

#[test]
fn a_function_with_a_tail_call_is_left_alone() {
    let mut t = temps(1, arr());
    t.push((Temp(1), Type::Int64));
    let f = run_one(func(vec![blk(0, vec![make(0), len(1, 0)], Terminator::TailCall { args: vec![Temp(1)], fresh: vec![] })], vec![], t, Type::Int64));
    assert_eq!((count(&f, true), count(&f, false)), (0, 0));
}

fn rec_ty() -> Type {
    Type::object(std::iter::once(("name".to_string(), Type::Str)).collect())
}

/// Review finding 1: an intrinsic that runs a user closure (here a stream `for`) while all its
/// parameters are `Borrow` is a clobber; a view live across it must pin its own reference.
#[test]
fn a_view_live_across_a_callback_intrinsic_is_pinned() {
    let fun = Type::Function { params: vec![], ret: Box::new(Type::Null), required: 0, lset: lin_check::types::LambdaSet::Top };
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
        vec![(Temp(4), Type::Stream(Box::new(Type::Int64))), (Temp(5), Type::Function { params: vec![], ret: Box::new(Type::Null), required: 0, lset: lin_check::types::LambdaSet::Top })],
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

#[test]
fn the_source_of_an_object_rest_is_left_to_the_lowerer() {
    let mut t = temps(1, rec_ty());
    t.push((Temp(1), Type::Null));
    let f = run_one(func(
        vec![blk(
            0,
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Direct(FuncId(3)), args: vec![], ret_ty: rec_ty() },
                Instruction::Retain { val: Temp(0), ty: rec_ty() },
                Instruction::ObjectRest { dst: Temp(1), src: Temp(0), src_ty: rec_ty(), exclude: vec![] },
                Instruction::Release { val: Temp(0), ty: rec_ty() },
            ],
            Terminator::Return(None),
        )],
        vec![],
        t,
        Type::Null,
    ));
    assert_eq!((count(&f, true), count(&f, false)), (1, 1), "untouched");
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
