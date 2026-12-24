//! Walks over values of any depth in bounded native stack.

use crate::side_stack::SideStack;
use crate::tagged::TaggedVal;
use std::cell::{Cell, RefCell, UnsafeCell};
use std::collections::HashSet;

/// How many containers are released one inside another before the rest wait on the work list.
const MAX_NESTED_RELEASES: u32 = 128;

/// Set in [`RELEASING`] while the work list holds something.
const OWES: u32 = 1 << 31;

/// A release put off until the releases under way have returned.
pub(crate) enum Release {
    /// A map whose count reached zero.
    Map(*mut crate::map::LinMap),
    /// A list whose count reached zero.
    Array(*mut crate::array::LinArray),
    /// One reference to a record.
    Record(*mut u8),
    /// One reference to a sum node.
    SumNode(*mut u8),
}

thread_local! {
    /// The number of releases under way one inside another, with [`OWES`].
    static RELEASING: Cell<u32> = const { Cell::new(0) };
    static PENDING: RefCell<Vec<Release>> = const { RefCell::new(Vec::new()) };
}

impl Release {
    #[inline(always)]
    unsafe fn run(self) {
        match self {
            Release::Map(map) => crate::map::drop_map(map),
            Release::Array(arr) => crate::array::drop_array(arr),
            Release::Record(record) => crate::sealed::lin_sealed_release_self(record),
            Release::SumNode(node) => crate::sumnode::lin_sumnode_release_self(node),
        }
    }
}

/// Run `item` now, or leave it on the work list when too many releases are already under way.
#[inline(always)]
pub(crate) unsafe fn release(item: Release) {
    // The pointer is taken out so that the release is not built as a closure of `with`.
    let releasing = &*RELEASING.with(|releasing| releasing as *const Cell<u32>);
    let under_way = releasing.get();
    if under_way & !OWES >= MAX_NESTED_RELEASES {
        put_off(releasing, item);
        return;
    }
    releasing.set(under_way + 1);
    item.run();
    let left = releasing.get() - 1;
    if left == OWES {
        drain(releasing);
    } else {
        releasing.set(left);
    }
}

#[cold]
#[inline(never)]
fn put_off(releasing: &Cell<u32>, item: Release) {
    PENDING.with(|pending| pending.borrow_mut().push(item));
    releasing.set(releasing.get() | OWES);
}

#[cold]
#[inline(never)]
unsafe fn drain(releasing: &Cell<u32>) {
    releasing.set(1);
    while let Some(item) = PENDING.with(|pending| pending.borrow_mut().pop()) {
        item.run();
    }
    releasing.set(0);
}

/// The fault of a conversion that would copy a value that contains itself.
pub(crate) const CYCLIC_COPY: &str = "a value that contains itself cannot be copied into a record";

/// How deep a walk goes on the stack it starts on, which may be a thread's small one, before it
/// continues on another.
const FIRST_SEGMENT: u32 = 100;

/// How many levels each later stack takes.
const SEGMENT: u32 = 1000;


/// How deep a walk goes before it notes the values it is in. A value that holds itself makes a walk
/// as deep as anyone likes, so a shallow one pays nothing and a cycle still ends.
pub(crate) const CYCLE_DEPTH: u32 = 12;

/// The state of the recursive walk under way on this thread.
#[derive(Default)]
struct Walk {
    depth: u32,
    /// Set on a stack the walk continued on.
    continued: bool,
    /// A side stack kept for the next walk that needs one.
    spare: Option<SideStack>,
    /// The conversions under way deeper than [`CYCLE_DEPTH`].
    open: HashSet<(usize, usize)>,
    /// The values taken to pass a check, in the order met, each held so that its address stays its own.
    met: Vec<((usize, usize), u8)>,
    met_keys: HashSet<(usize, usize)>,
}

thread_local! {
    static WALK: UnsafeCell<Walk> = UnsafeCell::default();
}

/// No reference to the walk's state outlives the use of it here.
#[inline(always)]
fn state() -> *mut Walk {
    WALK.with(UnsafeCell::get)
}

/// Run one level of a recursive walk over a value, on a new stack when this one has taken its share.
#[inline(always)]
pub(crate) unsafe fn walk<R>(level: impl FnOnce() -> R) -> R {
    if stack_taken() {
        return on_new_stack(level);
    }
    let _level = deeper();
    level()
}

/// Whether this stack has taken its share of the walk.
#[inline(always)]
pub(crate) unsafe fn stack_taken() -> bool {
    let walk = state();
    let depth = (*walk).depth;
    depth >= FIRST_SEGMENT && (!(*walk).continued || depth >= SEGMENT)
}

/// Count one more level.
#[inline(always)]
pub(crate) unsafe fn deeper() -> Level {
    (*state()).depth += 1;
    Level
}

/// Run `level` on a side stack.
#[cold]
#[inline(never)]
pub(crate) unsafe fn on_new_stack<R>(level: impl FnOnce() -> R) -> R {
    let walk = state();
    let stack = (*walk).spare.take().unwrap_or_else(SideStack::mapped);
    // Restored also when a fault unwinds through, before the levels outside are counted off.
    let _before = Before { depth: (*walk).depth, continued: (*walk).continued, stack: Some(stack) };
    let stack = _before.stack.as_ref().unwrap_unchecked();
    stack.run(|| {
        (*state()).depth = 0;
        (*state()).continued = true;
        level()
    })
}

/// The walk as it was before it moved to a side stack, which is kept for the next.
struct Before {
    depth: u32,
    continued: bool,
    stack: Option<SideStack>,
}

impl Drop for Before {
    fn drop(&mut self) {
        let walk = state();
        unsafe {
            (*walk).depth = self.depth;
            (*walk).continued = self.continued;
            (*walk).spare = self.stack.take();
        }
    }
}

/// A level of a walk under way, which ends when this is dropped.
pub(crate) struct Level;

impl Drop for Level {
    #[inline(always)]
    fn drop(&mut self) {
        unsafe { (*state()).depth -= 1 };
    }
}

/// Count one more level, or `None` past the depth where [`open`] and [`walk`] are needed.
#[inline(always)]
pub(crate) unsafe fn shallow() -> Option<Level> {
    let walk = state();
    if (*walk).depth >= CYCLE_DEPTH || (*walk).continued {
        return None;
    }
    Some(deeper())
}

/// A conversion under way, which ends when this is dropped.
pub(crate) struct Open(Option<(usize, usize)>);

impl Drop for Open {
    fn drop(&mut self) {
        if let Some(key) = self.0 {
            unsafe { (*state()).open.remove(&key) };
        }
    }
}

/// Note that the value at `value` is being converted to the type at `to`, or `None` when it already
/// is: the value holds itself.
#[inline(always)]
pub(crate) unsafe fn open(value: usize, to: usize) -> Option<Open> {
    let walk = state();
    if (*walk).depth < CYCLE_DEPTH {
        return Some(Open(None));
    }
    (*walk).open.insert((value, to)).then_some(Open(Some((value, to))))
}

/// Take `value` to pass the check at `to`: `None` when it is taken so already, else the mark that
/// [`forget_since`] returns to should the check fail.
pub(crate) unsafe fn meet(value: *const TaggedVal, to: usize) -> Option<usize> {
    let walk = &mut *state();
    let key = ((*value).payload as usize, to);
    walk.met_keys.insert(key).then(|| {
        crate::tagged::retain_tagged_payload_pub(&*value);
        walk.met.push((key, (*value).tag));
        walk.met.len() - 1
    })
}

/// Forget the values met from `mark` on.
pub(crate) unsafe fn forget_since(mark: usize) {
    while (*state()).met.len() > mark {
        let walk = &mut *state();
        let Some((key, tag)) = walk.met.pop() else { break };
        walk.met_keys.remove(&key);
        crate::tagged::release_tagged_payload_pub(&TaggedVal { tag, _pad: [0; 7], payload: key.0 as u64 });
    }
}

/// Forget every value met, at the end of a check.
#[inline(always)]
pub(crate) unsafe fn forget_met() {
    if !(*state()).met.is_empty() {
        forget_since(0);
    }
}

/// Forget a walk that a fault unwound out of.
pub(crate) fn reset() {
    unsafe {
        forget_met();
        (*state()).open.clear();
        (*state()).depth = 0;
        (*state()).continued = false;
    }
}

/// An owned box, released when dropped, so that a fault unwinding past it does not leak it.
pub(crate) struct Boxed(pub(crate) *mut u8);

impl Drop for Boxed {
    fn drop(&mut self) {
        unsafe { crate::tagged::lin_tagged_release(self.0) }
    }
}
