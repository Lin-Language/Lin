//! Walks over values of any depth in bounded native stack.

use crate::side_stack::SideStack;
use crate::tagged::TaggedVal;
use std::cell::{Cell, RefCell, UnsafeCell};
use std::collections::HashSet;

/// A release put off until the drain under way reaches it.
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
    /// Set while a release near the end of the stack is working through `PENDING`.
    static DRAINING: Cell<bool> = const { Cell::new(false) };
    static PENDING: RefCell<Vec<Release>> = const { RefCell::new(Vec::new()) };
}

impl Release {
    /// Whether releasing this can release no container in turn, so that it cannot be a link of a
    /// chain: a record or sum node with no heap field, a list of records with none, or a map of
    /// scalars and strings. Read off what the value is laid out as, which no later write changes.
    #[inline(always)]
    unsafe fn holds_no_container(&self) -> bool {
        match *self {
            Release::Map(map) => crate::map::values_are_leaves(map),
            Release::Array(arr) => crate::array::elements_are_flat_records(arr),
            Release::Record(ptr) | Release::SumNode(ptr) => !ptr.is_null() && (*(ptr.add(8) as *const *const u8)).is_null(),
        }
    }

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

/// Run `item` now, or leave it on the work list when the stack is running out.
#[inline(always)]
pub(crate) unsafe fn release(item: Release) {
    if !item.holds_no_container() && stack_low() {
        release_low(item);
    } else {
        item.run();
    }
}

/// [`release`] for a level at which [`stack_low`] held. The first to find the stack really running
/// out runs what every release below it leaves on the list, so none of them goes deeper.
#[cold]
#[inline(never)]
unsafe fn release_low(item: Release) {
    if DRAINING.get() {
        PENDING.with(|pending| pending.borrow_mut().push(item));
        return;
    }
    if room() {
        item.run();
        return;
    }
    let _draining = Draining::start();
    item.run();
    while let Some(item) = PENDING.with(|pending| pending.borrow_mut().pop()) {
        item.run();
    }
}

/// Clears [`DRAINING`] when dropped, also by a fault unwinding through the drain.
struct Draining;

impl Draining {
    fn start() -> Draining {
        DRAINING.set(true);
        Draining
    }
}

impl Drop for Draining {
    fn drop(&mut self) {
        DRAINING.set(false);
    }
}

/// The fault of a conversion that would copy a value that contains itself.
pub(crate) const CYCLIC_COPY: &str = "a value that contains itself cannot be copied into a record";

/// The stack a walk leaves unused below the level it last checked, for what that level calls.
const RESERVE: usize = 256 << 10;

/// The state of the recursive walk under way on this thread.
#[derive(Default)]
struct Walk {
    /// Set on a stack the walk continued on. A conversion of a value that holds itself gets as deep as
    /// anyone likes, so the values a conversion is in are noted only there.
    continued: bool,
    /// On such a stack, the address below which the walk continues on a further one.
    limit: usize,
    /// A side stack kept for the next walk that needs one.
    spare: Option<SideStack>,
    /// The conversions under way on a side stack.
    open: HashSet<(usize, usize)>,
    /// The values taken to pass a check, in the order met, each held so that its address stays its own.
    met: Vec<((usize, usize, u8), u8)>,
    met_keys: HashSet<(usize, usize, u8)>,
}

thread_local! {
    static WALK: UnsafeCell<Walk> = UnsafeCell::default();
    /// The address below which a walk leaves its fast path for [`room`]. It is above every address
    /// before the thread's first walk has found the bounds of its stack, and on a side stack, where
    /// every level of a conversion notes the value it is in.
    static LIMIT: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// No reference to the walk's state outlives the use of it here.
#[inline(always)]
fn state() -> *mut Walk {
    WALK.with(UnsafeCell::get)
}

#[inline(always)]
fn stack_pointer() -> usize {
    let sp: usize;
    unsafe {
        #[cfg(target_arch = "x86_64")]
        std::arch::asm!("mov {}, rsp", out(reg) sp, options(nomem, nostack, preserves_flags));
        #[cfg(target_arch = "aarch64")]
        std::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack, preserves_flags));
    }
    sp
}

/// Run one level of a recursive walk over a value, on a new stack when this one is running out.
#[inline(always)]
pub(crate) unsafe fn walk<R>(level: impl FnOnce() -> R) -> R {
    if stack_low() {
        return walk_slow(level);
    }
    level()
}

#[cold]
#[inline(never)]
unsafe fn walk_slow<R>(level: impl FnOnce() -> R) -> R {
    if room() {
        return level();
    }
    on_new_stack(level)
}

/// Whether the next level of a walk has to ask [`room`].
#[inline(always)]
pub(crate) fn stack_low() -> bool {
    stack_pointer() < LIMIT.get()
}

/// Whether a level for which [`stack_low`] held can run on this stack after all.
pub(crate) unsafe fn room() -> bool {
    let walk = state();
    if (*walk).continued {
        return stack_pointer() >= (*walk).limit;
    }
    if LIMIT.get() != usize::MAX {
        return false;
    }
    LIMIT.set(thread_stack_limit());
    !stack_low()
}

/// Run `level` on a side stack.
#[inline(never)]
pub(crate) unsafe fn on_new_stack<R>(level: impl FnOnce() -> R) -> R {
    let walk = state();
    let stack = (*walk).spare.take().unwrap_or_else(SideStack::mapped);
    // Restored also when a fault unwinds through.
    let before = Before { limit: LIMIT.get(), side_limit: (*walk).limit, continued: (*walk).continued, stack: Some(stack) };
    let stack = before.stack.as_ref().unwrap_unchecked();
    let limit = stack.bottom() + RESERVE;
    stack.run(|| {
        LIMIT.set(usize::MAX);
        (*state()).limit = limit;
        (*state()).continued = true;
        level()
    })
}

/// The lowest address a walk may take the calling thread's own stack to.
#[cold]
unsafe fn thread_stack_limit() -> usize {
    let (top, size) = thread_stack();
    top - size + RESERVE.min(size / 2)
}

#[cfg(target_os = "linux")]
unsafe fn thread_stack() -> (usize, usize) {
    let mut attr: libc::pthread_attr_t = std::mem::zeroed();
    let (mut base, mut size) = (std::ptr::null_mut(), 0);
    if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) == 0 {
        libc::pthread_attr_getstack(&attr, &mut base, &mut size);
        libc::pthread_attr_destroy(&mut attr);
    }
    if size == 0 {
        return (stack_pointer(), RESERVE);
    }
    let top = base as usize + size;
    // The main thread's stack grows to its resource limit, which musl does not report as its size.
    if libc::getpid() == libc::syscall(libc::SYS_gettid) as libc::pid_t {
        let mut limit: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_STACK, &mut limit) == 0 {
            size = (limit.rlim_cur as u64).min(64 << 20) as usize;
        }
    }
    (top, size)
}

#[cfg(target_os = "macos")]
unsafe fn thread_stack() -> (usize, usize) {
    let thread = libc::pthread_self();
    (libc::pthread_get_stackaddr_np(thread) as usize, libc::pthread_get_stacksize_np(thread))
}

/// The walk as it was before it moved to a side stack, which is kept for the next.
struct Before {
    limit: usize,
    side_limit: usize,
    continued: bool,
    stack: Option<SideStack>,
}

impl Drop for Before {
    fn drop(&mut self) {
        let walk = state();
        LIMIT.set(self.limit);
        unsafe {
            (*walk).continued = self.continued;
            (*walk).limit = self.side_limit;
            (*walk).spare = self.stack.take();
        }
    }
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
    if !(*walk).continued {
        return Some(Open(None));
    }
    (*walk).open.insert((value, to)).then_some(Open(Some((value, to))))
}

/// The walks over a value, as the second half of the key [`walk_into`] notes. A comparison notes the two
/// values it is in instead, and a conversion the value and the descriptor it converts to.
pub(crate) const PRINT: usize = 1;
pub(crate) const JSON: usize = 2;
pub(crate) const HASH: usize = 3;
/// Marks the second value of a comparison that reads copies of the two values, so that it is not
/// taken for the comparison of those copies.
pub(crate) const BY_COPY: usize = 1;

/// Run one level of a walk that reads the container at `value`, with `with` naming the walk. A walk
/// that is already in the container faults: a value that contains itself has no end.
#[inline(always)]
pub(crate) unsafe fn walk_into<R>(value: usize, with: usize, level: impl FnOnce() -> R) -> R {
    walk(|| {
        let Some(_open) = open(value, with) else { endless(with) };
        level()
    })
}

/// [`walk_into`] for a container that `nests`. One that holds no container, going by how it is laid
/// out, leads the walk no deeper and cannot be in a cycle.
#[inline(always)]
pub(crate) unsafe fn walk_into_if<R>(nests: bool, value: usize, with: usize, level: impl FnOnce() -> R) -> R {
    if nests {
        walk_into_nesting(value, with, level)
    } else {
        level()
    }
}

/// Out of line, to keep what the guard needs out of the walk of a container that holds none.
#[inline(never)]
unsafe fn walk_into_nesting<R>(value: usize, with: usize, level: impl FnOnce() -> R) -> R {
    walk_into(value, with, level)
}

/// Whether the record at `record`, which has a header, can hold a container.
#[inline(always)]
pub(crate) unsafe fn record_nests(record: *const u8) -> bool {
    if record.is_null() {
        return false;
    }
    // The layout of the heap fields: a count, then an offset and a kind for each.
    let heap = *(record.add(8) as *const *const u32);
    !heap.is_null() && (0..*heap as usize).any(|field| *heap.add(2 + 2 * field) != crate::sealed::KIND_STRING)
}

#[inline(always)]
pub(crate) unsafe fn array_nests(arr: *const crate::array::LinArray) -> bool {
    use crate::array::{SEALED_ARRAY_TAG, SEALED_PTR_ARRAY_TAG};
    !arr.is_null()
        && matches!((*arr).elem_tag, 0xFF | SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG)
        && !crate::array::elements_are_flat_records(arr)
}

#[inline(always)]
pub(crate) unsafe fn map_nests(map: *const crate::map::LinMap) -> bool {
    !map.is_null() && !crate::map::values_are_leaves(map)
}

/// Whether the container of tag `tag` at `value` can hold a container.
#[inline(always)]
pub(crate) unsafe fn nests(tag: u8, value: usize) -> bool {
    match tag {
        crate::tagged::TAG_ARRAY => array_nests(value as *const _),
        crate::tagged::TAG_MAP => map_nests(value as *const _),
        crate::tagged::TAG_RECORD => record_nests(value as *const u8),
        _ => true,
    }
}

#[cold]
#[inline(never)]
fn endless(with: usize) -> ! {
    let done = match with {
        PRINT => "printed",
        JSON => "converted to JSON",
        _ => "compared",
    };
    let mut message = String::from("Runtime error: a value that contains itself cannot be ");
    message.push_str(done);
    crate::fault::runtime_fault(&message)
}

/// Take `value` to pass the check at `to` made in `mode`: `None` when it is taken so already, else the mark that
/// [`forget_since`] returns to should the check fail.
pub(crate) unsafe fn meet(value: *const TaggedVal, to: usize, mode: u8) -> Option<usize> {
    let walk = &mut *state();
    let key = ((*value).payload as usize, to, mode);
    walk.met_keys.insert(key).then(|| {
        crate::tagged::retain_tagged_payload_pub(&*value);
        walk.met.push((key, (*value).tag));
        walk.met.len() - 1
    })
}

/// The values a check meets, forgotten when this is dropped.
pub(crate) struct MetScope(usize);

pub(crate) fn met_scope() -> MetScope {
    MetScope(unsafe { (&(*state()).met).len() })
}

impl Drop for MetScope {
    #[inline]
    fn drop(&mut self) {
        unsafe {
            if (&(*state()).met).len() > self.0 {
                forget_since(self.0);
            }
        }
    }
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

/// Forget a walk that a fault unwound out of.
pub(crate) fn reset() {
    unsafe {
        forget_since(0);
        (*state()).open.clear();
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
