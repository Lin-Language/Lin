//! Async / await / parallel / worker / threadPool runtime support.
//!
//! Real OS-thread concurrency (ADR-041). `async(thunk)` spawns a `std::thread` that runs the
//! thunk inside a fault-isolation boundary (`fault::with_async_boundary`); a runtime fault
//! becomes an `Error` value surfaced at `await` rather than aborting the process. The thunk's
//! captured env is deep-copied (Option C) so the worker owns a private graph and the parent's
//! non-atomic refcounts are never touched concurrently. The result is a boxed `TaggedVal*`
//! computed by the worker and handed to the parent through the promise (the worker thread has
//! exited by the time `await` reads it — ownership transfer, no shared access).

use crate::memory::lin_alloc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

/// A raw pointer asserted safe to move across threads. We uphold the invariant manually: the
/// only pointers wrapped here are (a) a deep-copied, thread-private closure env, and (b) a
/// transferable result the producing thread no longer touches after publishing it.
#[derive(Clone, Copy)]
struct SendPtr(*mut u8);
unsafe impl Send for SendPtr {}

/// The resolved state of a promise: either a value (boxed `TaggedVal*`, owned by the promise)
/// or an error message captured at the thread boundary (built into an `Error` object lazily at
/// `await`, to keep object construction on the awaiting thread).
pub(crate) enum PromiseState {
    /// `true` once a thread is waiting for the outcome, so that publishing has someone to wake.
    Pending(bool),
    Resolved(SendPtr),
    Failed(String),
}

impl Drop for PromiseState {
    /// The promise state OWNS its resolved value: it is freed when the last holder of the shared
    /// state goes away — the last `LinPromise` reference or the worker thread, whichever outlives
    /// the other (a never-awaited promise whose worker is still running frees the value the
    /// moment the worker publishes it). The producing thread has finished with the graph by
    /// then, so a plain (non-atomic) release is sound.
    fn drop(&mut self) {
        if let PromiseState::Resolved(p) = self {
            if !p.0.is_null() {
                unsafe { crate::tagged::lin_tagged_release(p.0) };
            }
        }
    }
}

/// The mutex and condvar a promise and the thread resolving it share.
pub(crate) type SharedPromise = (Mutex<PromiseState>, Condvar);

/// Block on `cvar` until `state` settles or `limit` passes. Every wait for a promise goes through
/// here: `publish` only wakes a promise marked as waited for.
pub(crate) fn wait_pending(cvar: &Condvar, mut state: MutexGuard<'_, PromiseState>, limit: Option<std::time::Duration>) {
    if let PromiseState::Pending(waited) = &mut *state {
        *waited = true;
    }
    let pending = |s: &mut PromiseState| matches!(s, PromiseState::Pending(_));
    match limit {
        Some(limit) => drop(cvar.wait_timeout_while(state, limit, pending).unwrap()),
        None => drop(cvar.wait_while(state, pending).unwrap()),
    }
}

/// Wakes `race`, which waits for any of several promises: a count of settlements seen while
/// anything was racing.
static SETTLED: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());
static RACERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Settle a promise with the outcome of its task and wake everything waiting for it.
pub(crate) fn publish(promise: &SharedPromise, outcome: Result<*mut u8, String>) {
    let (lock, cvar) = promise;
    {
        let mut state = lock.lock().unwrap();
        let waited = matches!(*state, PromiseState::Pending(true));
        *state = match outcome {
            Ok(v) => PromiseState::Resolved(SendPtr(v)),
            Err(msg) => PromiseState::Failed(msg),
        };
        if waited {
            cvar.notify_all();
        }
    }
    // Pairs with the fence in `lin_race`: either this sees the racer, or the racer sees the state.
    std::sync::atomic::fence(Ordering::SeqCst);
    if RACERS.load(Ordering::Relaxed) > 0 {
        *SETTLED.0.lock().unwrap() += 1;
        SETTLED.1.notify_all();
    }
}

/// A Promise — a future value computed on another OS thread (spec §24.2). Backed by a
/// mutex+condvar so `await` blocks until the worker publishes a result.
#[repr(C)]
pub struct LinPromise {
    /// ATOMIC reference count (a promise can be captured by a thunk and awaited on another
    /// thread). Starts at 1 (the creator's reference); freed when it reaches 0. ADR-041.
    rc: AtomicU32,
    inner: Arc<SharedPromise>,
    /// The join handle of a thread that ends with the task; taken (and joined) by the first
    /// awaiter. Dropped (detached) if the promise is released before anyone awaits it.
    handle: Mutex<Option<JoinHandle<()>>>,
}

/// Allocate a `LinPromise` with refcount 1.
unsafe fn new_promise(inner: Arc<SharedPromise>, handle: Option<JoinHandle<()>>) -> *mut LinPromise {
    let p = lin_alloc(std::mem::size_of::<LinPromise>()) as *mut LinPromise;
    std::ptr::write(p, LinPromise { rc: AtomicU32::new(1), inner, handle: Mutex::new(handle) });
    p
}

/// Retain a promise (atomic +1). Null-safe.
pub unsafe fn lin_promise_retain(p: *const u8) {
    if p.is_null() {
        return;
    }
    (*(p as *const LinPromise)).rc.fetch_add(1, Ordering::Relaxed);
}

/// Release a promise (atomic -1); on zero drop the `Arc` (freeing the resolved value if the
/// worker is done) and detach the worker if still running. Null-safe.
pub unsafe fn lin_promise_release(p: *const u8) {
    if p.is_null() {
        return;
    }
    let pr = p as *mut LinPromise;
    if (*pr).rc.fetch_sub(1, Ordering::Release) == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        // Never awaited: reap the worker if it already finished (frees its stack/TLS); if it is
        // still running, detach it — it owns its own reference to the shared state and frees the
        // result when it publishes (PromiseState::drop).
        if let Some(h) = (*pr).handle.lock().unwrap().take() {
            if h.is_finished() {
                let _ = h.join();
            }
        }
        std::ptr::drop_in_place(pr);
        crate::memory::lin_alloc_free(pr as *mut u8, std::mem::size_of::<LinPromise>());
    }
}

/// A unit of work for a thread pool: a thunk (fn_ptr + deep-copied private env) plus the
/// promise state to resolve with its result. All pointers are addresses (Send) recast inside
/// the worker; the env is a thread-private copy (Option C) so non-atomic RC is safe.
struct PoolTask {
    fn_addr: usize,
    env_addr: usize,
    desc_addr: usize,
    env_size: u64,
    result: Arc<SharedPromise>,
}
// SAFETY: fn_addr is read-only code; env is a private deep copy not shared with any other
// thread; `result` is an Arc (Send). The addresses are upheld-valid by the spawn path.
unsafe impl Send for PoolTask {}

/// A bounded thread pool (spec §24.5): `n` worker threads draining a shared MPMC task queue.
/// `pool.async` enqueues work rather than spawning. The handle is atomically refcounted (see
/// `handle_retain` / `handle_release`): the last release shuts the queue down without blocking, so the
/// workers drain what is queued and exit on their own.
#[repr(C)]
pub struct LinThreadPool {
    /// Handle header (see `HANDLE_KIND_*`): the first two words of every opaque handle behind a
    /// `TAG_HANDLE` box, so retain/release can dispatch on what the handle is.
    kind: u32,
    /// Atomic reference count (a pool handle may be copied to a worker thread).
    rc: std::sync::atomic::AtomicU32,
    pub n: i32,
    queue: Arc<PoolQueue>,
    workers: Vec<JoinHandle<()>>,
}

/// First word of every handle behind a `TAG_HANDLE` box.
const HANDLE_KIND_POOL: u32 = 1;
const HANDLE_KIND_WORKER: u32 = 2;
/// A compiled `std/regex` pattern (`regex::LinRegex`, #518).
pub(crate) const HANDLE_KIND_REGEX: u32 = 3;

/// Retain the handle behind a `TAG_HANDLE` payload. Pools and workers are both atomically
/// refcounted.
pub unsafe fn handle_retain(h: *const u8) {
    if h.is_null() {
        return;
    }
    match *(h as *const u32) {
        HANDLE_KIND_POOL => {
            (*(h as *const LinThreadPool)).rc.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        HANDLE_KIND_WORKER => {
            (*(h as *const LinWorker)).rc.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        HANDLE_KIND_REGEX => crate::regex::regex_retain(h as *const crate::regex::LinRegex),
        _ => {}
    }
}

/// Release the handle behind a `TAG_HANDLE` payload. The last release of a pool NEVER blocks: it sets
/// the queue's shutdown flag, wakes the workers and detaches them. They drain the tasks already
/// queued and exit; the shared queue (`Arc<PoolQueue>`) is freed by whichever of the pool and its
/// workers drops it last, and the `LinThreadPool` struct itself is freed here. (Joining here could
/// deadlock: a release can run under a lock, before a promise resolves, or on a thread a pool task is
/// waiting on, and it would make `async` synchronous at scope exit.) At process exit detached workers
/// may be cut off mid-task, exactly like any other detached thread.
pub unsafe fn handle_release(h: *const u8) {
    if h.is_null() {
        return;
    }
    if *(h as *const u32) == HANDLE_KIND_WORKER {
        worker_release(h as *mut LinWorker);
        return;
    }
    if *(h as *const u32) == HANDLE_KIND_REGEX {
        crate::regex::regex_release(h as *mut crate::regex::LinRegex);
        return;
    }
    if *(h as *const u32) != HANDLE_KIND_POOL {
        return;
    }
    let pool = h as *mut LinThreadPool;
    if (*pool).rc.fetch_sub(1, std::sync::atomic::Ordering::Release) != 1 {
        return;
    }
    std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
    {
        Arc::clone(&(*pool).queue).shut_down();
    }
    // Dropping the struct detaches the JoinHandles and drops the pool's `Arc<PoolQueue>`.
    std::ptr::drop_in_place(pool);
    crate::memory::lin_cell_free(pool as *mut u8, std::mem::size_of::<LinThreadPool>());
}

/// Drop one reference on a worker handle (#420). The last release closes the worker if it is still
/// open WITHOUT joining (like a pool: a release can run under a lock or on a thread the worker is
/// waiting on, and a join would make scope exit block), then frees the handle struct. The detached
/// thread keeps only its own channel receiver and private env, so freeing the struct is safe.
unsafe fn worker_release(w: *mut LinWorker) {
    if (*w).rc.fetch_sub(1, std::sync::atomic::Ordering::Release) != 1 {
        return;
    }
    std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
    worker_close(w, false);
    // Drops the sender (the receiver side is owned by the worker thread) and any join handle.
    std::ptr::drop_in_place(w);
    crate::memory::lin_cell_free(w as *mut u8, std::mem::size_of::<LinWorker>());
}

/// Shared task queue + shutdown flag, guarded by a mutex with a condvar for idle workers.
///
/// A worker that finds the queue empty watches it for `IDLE_WATCH` before it parks, one worker at a
/// time, so that a sender keeping pace does not have to wake anyone. At most one wake-up is in
/// flight: a parked worker is woken only if none is on its way and none is watching, and a worker
/// that takes a task and leaves more behind wakes the next.
///
/// No task is stranded: `watching`, `waking`, `parked` and the queue change under one lock. A push
/// that wakes nobody because a worker is watching happened before that worker took the lock again,
/// and it looks at the queue in the same critical section in which it stops being the watcher. So a
/// non-empty queue has a worker watching or woken, or none parked.
struct PoolQueue<T = PoolTask> {
    tasks: Mutex<PoolQueueState<T>>,
    cvar: Condvar,
    /// Whether the queue holds a task, for the watcher to read without the lock.
    queued: AtomicBool,
}
struct PoolQueueState<T> {
    queue: std::collections::VecDeque<T>,
    shutdown: bool,
    parked: usize,
    waking: bool,
    watching: bool,
}

impl<T> PoolQueue<T> {
    fn new() -> Self {
        let state = PoolQueueState { queue: std::collections::VecDeque::new(), shutdown: false, parked: 0, waking: false, watching: false };
        PoolQueue { tasks: Mutex::new(state), cvar: Condvar::new(), queued: AtomicBool::new(false) }
    }

    fn wake_one(&self, state: &mut PoolQueueState<T>) {
        if state.parked > 0 && !state.waking && !state.watching {
            state.waking = true;
            self.cvar.notify_one();
        }
    }

    fn push(&self, task: T) {
        let mut state = self.tasks.lock().unwrap();
        state.queue.push_back(task);
        self.queued.store(true, Ordering::Relaxed);
        self.wake_one(&mut state);
    }

    /// The next task, waiting for one; `None` once the queue is shut down and empty.
    fn take(&self) -> Option<T> {
        let mut state = self.tasks.lock().unwrap();
        let mut watched = false;
        loop {
            if let Some(task) = state.queue.pop_front() {
                if state.queue.is_empty() {
                    self.queued.store(false, Ordering::Relaxed);
                } else {
                    self.wake_one(&mut state);
                }
                return Some(task);
            }
            if state.shutdown {
                return None;
            }
            if !watched && !state.watching {
                state.watching = true;
                drop(state);
                watch(|| self.queued.load(Ordering::Relaxed).then_some(()));
                state = self.tasks.lock().unwrap();
                state.watching = false;
                watched = true;
                continue;
            }
            watched = false;
            state.parked += 1;
            state = self.cvar.wait(state).unwrap();
            state.parked -= 1;
            state.waking = false;
        }
    }

    fn shut_down(&self) {
        self.tasks.lock().unwrap().shutdown = true;
        self.cvar.notify_all();
    }
}

/// An owned, deep-copied message crossing to a worker. It releases itself when dropped, so a message
/// that is still queued when the channel is torn down (a send that raced `close`, or one left behind
/// when the worker thread exited) is freed instead of leaked; the worker takes it out with `into_raw`.
struct MsgBox(*mut u8);
unsafe impl Send for MsgBox {}
impl MsgBox {
    fn into_raw(self) -> *mut u8 {
        let p = self.0;
        std::mem::forget(self);
        p
    }
}
impl Drop for MsgBox {
    fn drop(&mut self) {
        unsafe { crate::tagged::lin_tagged_release(self.0) }
    }
}

/// A message sent to a worker's mailbox (spec §24.6). `Request` carries a oneshot reply
/// channel; `Message` is fire-and-forget; `Close` triggers `onShutdown` + thread exit.
enum WorkerMsg {
    Request { msg: MsgBox, reply: std::sync::mpsc::Sender<WorkerReply> },
    Message { msg: MsgBox },
    Close,
}
unsafe impl Send for WorkerMsg {}

/// How long a thread watches an empty mailbox or task queue before it parks, so that a sender
/// keeping pace does not have to wake it for each message. An idle thread spends this much per
/// message it receives and nothing while it waits.
const IDLE_WATCH: std::time::Duration = std::time::Duration::from_micros(5);
/// Polls made without giving up the CPU. Later ones yield, for when the sender has nowhere to run.
const WATCH_SPINS: u32 = 64;

/// Poll `found` until it answers or `IDLE_WATCH` has passed.
fn watch<T>(mut found: impl FnMut() -> Option<T>) -> Option<T> {
    let mut since = None;
    let mut polls = 0;
    loop {
        if let Some(t) = found() {
            return Some(t);
        }
        if since.get_or_insert_with(std::time::Instant::now).elapsed() >= IDLE_WATCH {
            return None;
        }
        polls += 1;
        if polls < WATCH_SPINS {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
}

fn receive_next<T>(rx: &std::sync::mpsc::Receiver<T>) -> Result<T, std::sync::mpsc::RecvError> {
    use std::sync::mpsc::{RecvError, TryRecvError};
    let polled = watch(|| match rx.try_recv() {
        Ok(m) => Some(Ok(m)),
        Err(TryRecvError::Disconnected) => Some(Err(RecvError)),
        Err(TryRecvError::Empty) => None,
    });
    polled.unwrap_or_else(|| rx.recv())
}

/// A worker's reply to a `request`: the handler's result, or an error if the handler faulted
/// (the worker survives a faulting message; the in-flight request gets the diagnostic, §24.6.5).
enum WorkerReply {
    Ok(SendPtr),
    Err(String),
}
unsafe impl Send for WorkerReply {}

/// A long-lived worker thread + MPSC mailbox (spec §24.6). The handler closure runs on the
/// worker thread, processing messages sequentially — so the handler MAY close over `var`
/// (§24.6.4): the state is confined to this one thread and never concurrently accessed.
/// `request` blocks for the reply; `message` is fire-and-forget; `close` drains, runs
/// `onShutdown`, and joins. Messages crossing into the worker are deep-copied (transferable).
#[repr(C)]
pub struct LinWorker {
    /// Handle header, as in `LinThreadPool`: the handle is atomically refcounted (a worker handle
    /// may be copied to another thread); the last release closes the worker if it is still open,
    /// detaches its thread (no join) and frees this struct (#420).
    kind: u32,
    rc: std::sync::atomic::AtomicU32,
    /// The mailbox sender; `None` once the worker was closed and joined. Dropping it then frees the
    /// channel (including the receiver-wait bookkeeping std grows only if the worker ever blocked),
    /// so a closed worker keeps nothing that depends on thread timing.
    tx: std::sync::RwLock<Option<std::sync::mpsc::Sender<WorkerMsg>>>,
    /// The thread handle. Its mutex also serialises `close`: whoever closes holds it for the whole close
    /// (including the join), so a concurrent `close` from another thread that shares the handle waits for
    /// the first to finish instead of racing it on the slot swap or the closure releases.
    handle: Mutex<Option<JoinHandle<()>>>,
    /// True once `close` has been called, so later sends are rejected (§24.6.5).
    closed: std::sync::atomic::AtomicBool,
    // The handler / onClose closure STRUCTS are deliberately not retained: the worker thread runs only
    // their static code pointers against its PRIVATE env copies (#403), never the parent's closure or
    // env, so nothing here keeps the parent's non-atomic closure refcounts alive or touches them from
    // another thread.
}

/// A private env copy plus what is needed to release it (null `env` = nothing to release).
///
/// The worker's PRIVATE deep copies of the handler / onClose closure envs (#403) are owned by the
/// worker THREAD: it releases them itself when its loop exits, so a worker that is closed without
/// a join (the last handle released, #420) still frees them, and nothing else ever touches them.
#[derive(Clone, Copy)]
struct WorkerEnv {
    env: *mut u8,
    desc: *const u8,
    size: u64,
}

unsafe impl Send for WorkerEnv {}

impl WorkerEnv {
    const NONE: WorkerEnv = WorkerEnv { env: std::ptr::null_mut(), desc: std::ptr::null(), size: 0 };

    unsafe fn release(self) {
        if !self.env.is_null() {
            crate::transfer::release_env_copy(self.env, self.desc, self.size);
        }
    }
}

/// Deep-copy the env of the closure struct `cls` for a worker (#403). A null closure or env copies
/// to nothing. `Err` when a capture cannot cross a thread boundary.
unsafe fn clone_worker_env(cls: *mut u8, cells: &mut crate::transfer::CellMap) -> Result<WorkerEnv, String> {
    if cls.is_null() {
        return Ok(WorkerEnv::NONE);
    }
    let env = *(cls.add(16) as *const *const u8);
    let desc = *(cls.add(40) as *const *const u8);
    if crate::transfer::is_thread_bound(desc) {
        return Err("a worker handler that uses a module-level `var` cannot run on another thread".to_string());
    }
    if env.is_null() {
        return Ok(WorkerEnv::NONE);
    }
    if desc.is_null() {
        return Err("a worker handler's captured state has no capture descriptor and cannot be copied".to_string());
    }
    let copy = crate::transfer::transfer_clone_worker_env(env, desc, cells)?;
    let count = crate::transfer::capture_count(desc) as u64;
    Ok(WorkerEnv { env: copy, desc, size: 8 + count * 8 })
}

/// Build an `Error` map `{ "type": "error", "message": <msg> }` as a TAG_MAP TaggedVal*.
unsafe fn make_error_tagged(msg: &str) -> *mut u8 {
    crate::fs::make_error_tagged(msg)
}

/// Box a raw `*mut LinPromise` into a `TaggedVal*(TAG_PROMISE)` so it round-trips through
/// TypeVar slots and arrays. Null promise → null AnyVal.
#[no_mangle]
pub unsafe extern "C" fn lin_box_promise(p: *mut LinPromise) -> *mut u8 {
    if p.is_null() {
        return std::ptr::null_mut();
    }
    crate::tagged::alloc_tagged(crate::tagged::TAG_PROMISE, p as u64)
}

/// Unbox a `TaggedVal*(TAG_PROMISE)` back to the raw `*mut LinPromise`. Accepts an
/// already-raw pointer defensively (returns it unchanged if its first byte isn't TAG_PROMISE…
/// — but callers always pass a boxed promise). Null → null.
#[no_mangle]
pub unsafe extern "C" fn lin_unbox_promise(p: *mut u8) -> *mut LinPromise {
    if p.is_null() {
        return std::ptr::null_mut();
    }
    let tv = &*(p as *const crate::tagged::TaggedVal);
    if tv.tag == crate::tagged::TAG_PROMISE {
        tv.payload as *mut LinPromise
    } else {
        // Not a boxed promise — treat the pointer itself as the promise (legacy/raw path).
        p as *mut LinPromise
    }
}

/// Box an opaque runtime handle (`*LinThreadPool` / `*LinWorker`) as a TaggedVal*(TAG_HANDLE)
/// so it round-trips through TypeVar slots / AnyVal params. Null → null.
#[no_mangle]
pub unsafe extern "C" fn lin_box_handle(h: *mut u8) -> *mut u8 {
    if h.is_null() {
        return std::ptr::null_mut();
    }
    crate::tagged::alloc_tagged(crate::tagged::TAG_HANDLE, h as u64)
}

/// Unbox a TaggedVal*(TAG_HANDLE) back to the raw handle pointer. Accepts an already-raw
/// pointer defensively. Null → null.
#[no_mangle]
pub unsafe extern "C" fn lin_unbox_handle(p: *mut u8) -> *mut u8 {
    if p.is_null() {
        return std::ptr::null_mut();
    }
    let tv = &*(p as *const crate::tagged::TaggedVal);
    if tv.tag == crate::tagged::TAG_HANDLE {
        tv.payload as *mut u8
    } else {
        p
    }
}

/// Allocate a LinPromise that is already resolved to `value` (no thread). Used for the
/// degenerate inline path and by combinators that need a settled promise.
#[no_mangle]
pub unsafe extern "C" fn lin_make_promise(value: *mut u8) -> *mut LinPromise {
    let inner = Arc::new((Mutex::new(PromiseState::Resolved(SendPtr(value))), Condvar::new()));
    new_promise(inner, None)
}

/// Run the thunk closure `thunk` (a `*LinClosure` { rc, _pad, fn_ptr, env_ptr, .. }) on a
/// thread of its own (`thread_cache`) and return a `LinPromise` for its result. The thunk's captured env is
/// deep-copied (Option C, ADR-041) so the worker owns a private graph and the parent's
/// non-atomic refcounts are never touched concurrently.
///
/// If the env is NOT transferable (no capture descriptor, or it captures a function/iterator —
/// `CAP_OPAQUE`), we cannot safely hand it to another thread, so the thunk is run **inline** on
/// the calling thread and the promise resolves immediately. This is the sound fallback: still
/// correct, just without parallelism for that one thunk. (The checker already bans `var`
/// captures and non-transferable *returns*; an opaque *captured function* is the only case that
/// reaches here, and §24.2.1 allows it — running inline keeps it correct.)
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_async_spawn(thunk: *mut u8) -> *mut LinPromise {
    spawn_thunk(thunk, false)
}

/// `lin_async_spawn` where the caller releases its reference to `thunk` straight afterwards, so a
/// capture that nothing else holds is moved to the thread instead of copied.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_async_spawn_last(thunk: *mut u8) -> *mut LinPromise {
    spawn_thunk(thunk, true)
}

unsafe fn spawn_thunk(thunk: *mut u8, dying: bool) -> *mut LinPromise {
    crate::fault::install_quiet_fault_hook();
    if thunk.is_null() {
        return lin_make_promise(std::ptr::null_mut());
    }
    // Closure layout: offset 8 = fn_ptr, offset 16 = env_ptr, offset 40 = capture descriptor.
    let fn_ptr = *(thunk.add(8) as *const *mut u8);
    let env_ptr = *(thunk.add(16) as *const *mut u8);
    let cap_desc = *(thunk.add(40) as *const *const u8);

    // Deep-copy the env so the worker owns a private graph (null env -> null, no copy needed). When
    // the env cannot be copied -- a non-transferable capture, or a captured value holding a Stream
    // that cannot cross (the partial copy is already released) -- run inline, the sound fallback.
    let env_copy = crate::transfer::spawn_env(thunk, env_ptr, cap_desc, dying);
    let Some(env_copy) = env_copy else {
        return run_thunk_inline(fn_ptr, env_ptr);
    };
    // Capture the pointers as usize (unconditionally Send) and recast inside; the safety
    // invariant — env_copy is a thread-private deep copy, fn_ptr is read-only code — is
    // upheld manually (ADR-041 Option C).
    let env_addr = env_copy as usize;
    start_thunk(fn_ptr, cap_desc, move || env_addr as *mut u8)
}

/// [`spawn_thunk`] with the env copied by the new thread, which then frees what it allocated itself
/// and copies at the same time as its siblings.
///
/// # Safety
/// `thunk` satisfies `transfer::copy_only_reads`, and the calling thread neither runs Lin code nor
/// releases `thunk` before it has awaited the promise.
unsafe fn spawn_thunk_copying_there(thunk: *mut u8) -> *mut LinPromise {
    let fn_ptr = *(thunk.add(8) as *const *mut u8);
    let cap_desc = *(thunk.add(40) as *const *const u8);
    let thunk_addr = thunk as usize;
    start_thunk(fn_ptr, cap_desc, move || {
        let thunk = thunk_addr as *const u8;
        let env_ptr = *(thunk.add(16) as *const *mut u8);
        let desc = *(thunk.add(40) as *const *const u8);
        crate::transfer::spawn_env(thunk, env_ptr, desc, false).expect("an env that was checked before the spawn")
    })
}

/// Call `fn_ptr` on a thread of its own with the env `env` returns there, which the thread owns.
unsafe fn start_thunk(fn_ptr: *mut u8, cap_desc: *const u8, env: impl FnOnce() -> *mut u8 + Send + 'static) -> *mut LinPromise {
    let inner = Arc::new((Mutex::new(PromiseState::Pending(false)), Condvar::new()));
    let inner_for_thread = Arc::clone(&inner);
    let fn_addr = fn_ptr as usize;
    let desc_addr = cap_desc as usize;

    let handle = crate::thread_cache::run(inner_for_thread, Box::new(move || {
        let fn_ptr = fn_addr as *mut u8;
        let desc = desc_addr as *const u8;
        let env_ptr = env();
        let outcome = crate::fault::with_async_boundary(|| {
            let call: unsafe extern "C-unwind" fn(*mut u8) -> *mut u8 = std::mem::transmute(fn_ptr);
            call(env_ptr)
        });
        // Free the thread-private env copy now that the thunk has finished with it.
        if !env_ptr.is_null() {
            let env_size = 8 + crate::transfer::capture_count(desc) as u64 * 8;
            crate::transfer::release_env_copy(env_ptr, desc, env_size);
        }
        outcome
    }));

    new_promise(inner, handle)
}

/// `.promise()` (streams brief §5, Stage 8): MOVE the stream pipeline `s` onto a NEW worker
/// thread that drives it to EOF, and return a `Promise<Null | Error>`. The worker takes its own
/// reference to the stream (the caller keeps and releases its own), so the worker owns
/// the whole pipeline graph — disjoint from the parent's, keeping non-atomic RC sound. A fault
/// inside a transform closure is caught at the async boundary (`with_async_boundary`) and surfaces
/// as the awaited `Error` (ADR-030 / §32.2.2). The worker closes the fd exactly once.
///
/// A null stream resolves immediately to Null. Unlike `lin_async_spawn`, there is no closure env
/// to deep-copy — the single moved resource pointer IS the whole transfer, so this always runs on
/// a real worker (never the inline fallback).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_stream_promise(s: *mut u8) -> *mut LinPromise {
    crate::fault::install_quiet_fault_hook();
    if s.is_null() {
        return lin_make_promise(std::ptr::null_mut());
    }
    if crate::stream::stream_stays_on_thread(s) {
        return match crate::fault::with_async_boundary(|| crate::stream::lin_stream_drain(s)) {
            Ok(v) => lin_make_promise(v),
            Err(msg) => lin_make_promise(make_error_tagged(&msg)),
        };
    }
    let inner = Arc::new((Mutex::new(PromiseState::Pending(false)), Condvar::new()));
    let inner_for_thread = Arc::clone(&inner);
    // The caller BORROWS `s` (like every other stream op: it releases its own reference at scope
    // exit, #272), so the worker takes its OWN shell + `StreamBox` reference (atomic rc). The
    // pointer is Send-by-handoff: the parent will not touch the stream again (affine), so the
    // worker is the only user of the graph. Carry it as a usize.
    // A non-stream value (the in-band `Error` map of a failed `readStream`) is NOT cloned: its
    // non-atomic refcount would be shared with the worker thread. Resolve it eagerly on THIS thread
    // (`drain` surfaces the carried error as the awaited result) and spawn nothing.
    if (*(s as *const crate::tagged::TaggedVal)).tag != crate::tagged::TAG_STREAM {
        return lin_make_promise(crate::stream::lin_stream_drain(s));
    }
    let stream_addr = crate::tagged::lin_tagged_clone(s) as usize;
    let handle = std::thread::spawn(move || {
        let _guard = crate::stack_guard::guard_thread();
        let s = stream_addr as *mut u8;
        let outcome = crate::fault::with_async_boundary(|| {
            // Drive + consume the moved stream on this worker; closes the fd exactly once here.
            crate::stream::lin_stream_drive_owned(s)
        });
        publish(&inner_for_thread, outcome);
    });
    new_promise(inner, Some(handle))
}

/// Await a promise: block until the worker publishes a result, join the thread, and return
/// the resolved `TaggedVal*` (or a freshly-built `Error` object on fault). The result is an
/// independently-owned DEEP COPY: the promise keeps (and later frees) its own value, so awaiting
/// the same promise again returns the same result (ADR-041). Null promise → null (AnyVal null).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_await_promise(promise: *mut LinPromise) -> *mut u8 {
    await_impl(promise, Take::Copy)
}

/// `lin_await_promise` where the caller releases its reference to `promise` straight afterwards. If
/// that is the only reference, the value is handed over instead of copied, when nothing else holds
/// any part of it.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_await_promise_last(promise: *mut LinPromise) -> *mut u8 {
    await_impl(promise, Take::IfSole)
}

#[derive(Clone, Copy, PartialEq)]
enum Take {
    /// The promise keeps its value and the caller gets a deep copy.
    Copy,
    IfSole,
    /// The caller owns the promise outright (never exposed to user code, e.g. a thunk
    /// `parallel`/`retry` just spawned).
    Always,
}

unsafe fn await_impl(promise: *mut LinPromise, take: Take) -> *mut u8 {
    if promise.is_null() {
        return std::ptr::null_mut();
    }
    // The first awaiter takes the join handle and reaps the worker; later awaiters skip it.
    let handle = (*promise).handle.lock().unwrap().take();
    let inner = Arc::clone(&(*promise).inner);
    let result = {
        let (lock, cvar) = &*inner;
        let mut state = lock.lock().unwrap();
        loop {
            match &mut *state {
                PromiseState::Pending(waited) => {
                    *waited = true;
                    state = cvar.wait(state).unwrap();
                }
                PromiseState::Resolved(p) => {
                    let v = p.0;
                    let sole = || {
                        (*promise).rc.load(Ordering::Acquire) == 1 && crate::transfer::solely_owned(v)
                    };
                    if take == Take::Always || (take == Take::IfSole && sole()) {
                        // Overwrite in place WITHOUT running Drop on the old value (we own it now).
                        std::ptr::write(&mut *state, PromiseState::Resolved(SendPtr(std::ptr::null_mut())));
                        break Ok(v);
                    }
                    // Copy while holding the lock so concurrent awaiters/release are ordered.
                    break crate::transfer::transfer_clone_checked(v as *const u8);
                }
                PromiseState::Failed(msg) => break Err(msg.clone()),
            }
        }
    };
    if let Some(h) = handle {
        let _ = h.join();
    }
    match result {
        Ok(v) => {
            // Auto-flatten nested promises (spec §24.2.3): if the thunk itself returned a
            // Promise (boxed TAG_PROMISE), resolve through it, then free the outer box.
            let v_is_promise = !v.is_null()
                && (*(v as *const crate::tagged::TaggedVal)).tag == crate::tagged::TAG_PROMISE;
            if v_is_promise {
                let inner_promise = (*(v as *const crate::tagged::TaggedVal)).payload as *mut LinPromise;
                let flattened = lin_await_promise(inner_promise);
                crate::tagged::lin_tagged_release(v);
                flattened
            } else {
                v
            }
        }
        Err(msg) => make_error_tagged(&msg),
    }
}

/// Poll a promise without consuming it. Returns `Some(Ok(value))` / `Some(Err(msg))` if it has
/// settled, or `None` if still pending. The returned value pointer is still owned by the
/// promise — callers that keep it must deep-copy.
unsafe fn poll_promise(promise: *mut LinPromise) -> Option<Result<*mut u8, String>> {
    if promise.is_null() {
        return Some(Ok(std::ptr::null_mut()));
    }
    let (lock, _cvar) = &*(*promise).inner;
    let state = lock.lock().unwrap();
    match &*state {
        PromiseState::Pending(_) => None,
        PromiseState::Resolved(p) => Some(Ok(p.0)),
        PromiseState::Failed(msg) => Some(Err(msg.clone())),
    }
}

/// `race(promises)` (spec §24.4): returns a settled promise carrying the result of the FIRST of
/// `promises` to complete. The others keep running; their results are discarded (abandoned, not
/// cancelled — Lin has no cancellation in v1). `promises` is the raw `LinArray*` whose elements'
/// payloads are `*mut LinPromise`. The winning value is deep-copied into the returned promise so
/// ownership is independent of the still-live source promises.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_race(promises: *mut u8) -> *mut LinPromise {
    use crate::array::{lin_array_length, LinArray};
    let arr = promises as *mut LinArray;
    if arr.is_null() {
        return lin_make_promise(std::ptr::null_mut());
    }
    let len = lin_array_length(arr);
    if len == 0 {
        return lin_make_promise(std::ptr::null_mut());
    }
    RACERS.fetch_add(1, Ordering::Relaxed);
    std::sync::atomic::fence(Ordering::SeqCst);
    let settled = loop {
        // Read the count before polling, so a settlement that lands during the poll is not missed.
        let seen = *SETTLED.0.lock().unwrap();
        let first = (0..len as usize).find_map(|i| poll_promise((*(*arr).data.add(i)).payload as *mut LinPromise));
        if let Some(settled) = first {
            break settled;
        }
        let count = SETTLED.0.lock().unwrap();
        drop(SETTLED.1.wait_while(count, |count| *count == seen).unwrap());
    };
    RACERS.fetch_sub(1, Ordering::Relaxed);
    let v = match settled {
        Ok(v) => clone_or_error(v),
        Err(msg) => make_error_tagged(&msg),
    };
    lin_make_promise(v)
}

/// Block until `promise` settles or `limit` passes, then poll it.
unsafe fn wait_settled(promise: *mut LinPromise, limit: Option<std::time::Duration>) -> Option<Result<*mut u8, String>> {
    if !promise.is_null() {
        let (lock, cvar) = &*(*promise).inner;
        let state = lock.lock().unwrap();
        wait_pending(cvar, state, limit);
    }
    poll_promise(promise)
}

/// `timeout(promise, ms)` (spec §24.4): returns a settled promise carrying the original value if
/// `promise` completes within `ms` milliseconds, else the AnyVal null value (timed out — the slow
/// thread is abandoned, not cancelled). An error result is passed through. The value is
/// deep-copied so it is independent of the source promise.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_timeout(promise: *mut LinPromise, ms: i32) -> *mut LinPromise {
    if promise.is_null() {
        return lin_make_promise(std::ptr::null_mut());
    }
    match wait_settled(promise, Some(std::time::Duration::from_millis(ms.max(0) as u64))) {
        Some(Ok(v)) => lin_make_promise(clone_or_error(v)),
        Some(Err(msg)) => lin_make_promise(make_error_tagged(&msg)),
        // Timed out: resolve with null. The source thread keeps running (abandoned).
        None => lin_make_promise(std::ptr::null_mut()),
    }
}

/// `retry(thunk, n)` (spec §24.4): spawn `thunk` up to `n` times, returning a settled promise
/// with the first result that is NOT an `Error`; if all `n` attempts error, the last `Error` is
/// the result. `thunk` is the raw closure pointer. Runs attempts sequentially (each is itself a
/// real spawn+await), which is the spec's "spawns the thunk up to n times" semantics.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_retry(thunk: *mut u8, n: i32) -> *mut LinPromise {
    let attempts = n.max(1);
    let mut last: *mut u8 = std::ptr::null_mut();
    for _ in 0..attempts {
        let p = lin_async_spawn(thunk);
        last = await_impl(p, Take::Always);
        lin_promise_release(p as *const u8);
        if !is_error_value(last) {
            return lin_make_promise(last);
        }
        // Error: free this attempt's box and try again (unless it was the last).
        if !last.is_null() {
            crate::tagged::lin_tagged_release(last);
            last = std::ptr::null_mut();
        }
    }
    // All attempts errored — re-run once more to produce a fresh last Error to return. To avoid
    // an extra spawn, just rebuild a generic error if we cleared the last one.
    if last.is_null() {
        last = make_error_tagged("retry: all attempts failed");
    }
    lin_make_promise(last)
}

/// True if `v` is an Error-shaped value `{ "type": "error", ... }` (TAG_MAP).
/// Used by `retry` to decide success vs. failure.
unsafe fn is_error_value(v: *mut u8) -> bool {
    use crate::tagged::{TaggedVal, TAG_MAP, TAG_STR};
    if v.is_null() { return false; }
    let tv = &*(v as *const TaggedVal);
    let got_type: Option<TaggedVal> = match tv.tag {
        TAG_MAP => {
            let map = tv.payload as *const crate::map::LinMap;
            if map.is_null() { return false; }
            crate::map::map_value_bytes(map, b"type".as_ptr(), 4)
        }
        crate::tagged::TAG_RECORD => {
            // Sealed struct: look up "type" field via lin_record_get_field (descriptor-walk, no LinMap).
            let sealed = tv.payload as *const u8;
            if sealed.is_null() { return false; }
            let k = crate::string::StackStr::new(b"type");
            let field_box = crate::sealed::lin_record_get_field(sealed, k.as_ptr());
            if field_box.is_null() { return false; }
            let is_err = {
                let got = &*(field_box as *const TaggedVal);
                if got.tag != TAG_STR { false } else {
                    let s = got.payload as *const crate::string::LinString;
                    !s.is_null() && (*s).as_str() == "error"
                }
            };
            crate::tagged::lin_tagged_release(field_box);
            return is_err;
        }
        crate::tagged::TAG_SUMNODE => {
            let k = crate::string::StackStr::new(b"type");
            let field_box = crate::sumnode::lin_sumnode_get_field(tv.payload as *mut u8, k.as_ptr());
            if field_box.is_null() { return false; }
            let got = &*(field_box as *const TaggedVal);
            let is_err = got.tag == TAG_STR
                && !(got.payload as *const crate::string::LinString).is_null()
                && (*(got.payload as *const crate::string::LinString)).as_str() == "error";
            crate::tagged::lin_tagged_release(field_box);
            return is_err;
        }
        _ => return false,
    };
    match got_type {
        None => false,
        Some(got) => {
            if got.tag != TAG_STR { return false; }
            let s = got.payload as *const crate::string::LinString;
            if s.is_null() { return false; }
            (*s).as_str() == "error"
        }
    }
}

/// Run all tasks in `tasks` (a tagged `LinArray*`) concurrently on OS threads, then join them
/// in order, returning a fresh tagged `LinArray*` of their boxed results — **order-preserving**
/// (result[i] is task[i]'s result), spec §24.3. A faulting task yields an `Error` object in its
/// slot (fault isolation per task). Each thunk's env is deep-copied for transfer (Option C); a
/// non-transferable task runs inline.
///
/// Each element is dispatched on its runtime TAG (the `parallel` signature is `(tasks: AnyVal)`,
/// deliberately untyped, so the checker cannot distinguish thunks from promises — it MUST be
/// resolved at runtime):
///   * `TAG_FUNCTION` — a thunk closure: spawn it via `lin_async_spawn` and await the promise we
///     just created, moving its result out (we own that promise outright).
///   * `TAG_PROMISE`  — an already-spawned promise (the user holds the reference): do NOT
///     re-spawn (its payload is a `*mut LinPromise`, not a closure — reading the closure layout
///     off it dereferences garbage). Await the existing promise and DEEP-COPY its resolved value
///     (mirroring `race`/`timeout`), because the value is still owned by the promise the user may
///     await again; moving it out would leave a dangling pointer behind it.
///   * anything else — pass the value through unchanged (deep-copied into the result slot).
///
/// `tasks` is the raw (unboxed) array. Ownership of the result array transfers to the caller.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_parallel(tasks: *mut u8) -> *mut u8 {
    use crate::array::{lin_array_alloc, lin_array_length, lin_array_push_tagged, LinArray};
    use crate::tagged::{TAG_FUNCTION, TAG_PROMISE};
    crate::fault::install_quiet_fault_hook();
    let arr = tasks as *mut LinArray;
    if arr.is_null() {
        return lin_array_alloc(4) as *mut u8;
    }
    let len = lin_array_length(arr);

    // First pass: kick off all the work so it overlaps. For thunks we spawn a fresh promise we
    // own; for already-spawned promises we just record the existing handle (already running).
    // `tasks` is a tagged array (elem_tag 0xFF); we borrow each element's payload (no retain).
    enum Slot {
        /// A promise we spawned and own outright — move its result out at join.
        Owned(*mut LinPromise),
        /// A user-held promise — await but DEEP-COPY its value (the promise keeps ownership).
        Borrowed(*mut LinPromise),
        /// A non-task element — pass the value through (deep-copied into the result).
        Passthrough(*const u8),
    }
    // With every thunk's captures only read by a copy, each thread copies its own: this one runs no
    // Lin code until all are joined, so nothing writes what they read. A thunk that had to run here
    // could, so one such thunk keeps every copy on this thread, made before the next thunk runs.
    let copy_there = (0..len as usize).all(|i| {
        let elem = (*arr).data.add(i);
        (*elem).tag != TAG_FUNCTION
            || ((*elem).payload != 0 && crate::transfer::copy_only_reads((*elem).payload as *const u8))
    });
    let mut slots: Vec<Slot> = Vec::with_capacity(len as usize);
    for i in 0..len as usize {
        let elem = (*arr).data.add(i);
        match (*elem).tag {
            TAG_FUNCTION => {
                let cls = (*elem).payload as *mut u8; // closure ptr (TAG_FUNCTION payload)
                slots.push(Slot::Owned(if copy_there { spawn_thunk_copying_there(cls) } else { lin_async_spawn(cls) }));
            }
            TAG_PROMISE => {
                let p = (*elem).payload as *mut LinPromise; // already-spawned promise
                slots.push(Slot::Borrowed(p));
            }
            _ => slots.push(Slot::Passthrough(elem as *const u8)),
        }
    }

    // Second pass: join in order, preserving result positions. push_tagged copies the 16-byte
    // box and takes ownership of the inner payload.
    let out = lin_array_alloc(len.max(1) as u64);
    for slot in slots {
        match slot {
            Slot::Owned(p) => {
                // We own this promise: lin_await returns an owned result box; after push_tagged
                // takes the inner payload we free only the now-redundant box shell.
                let res = await_impl(p, Take::Always);
                lin_promise_release(p as *const u8);
                lin_array_push_tagged(out, res as *const u8);
                if !res.is_null() {
                    crate::tagged::lin_tagged_free_box(res);
                }
            }
            Slot::Borrowed(p) => {
                // User-held promise: block until it settles, then deep-copy its value so the
                // result graph is independent of the still-live source promise (same discipline
                // as `race`/`timeout`), without consuming the promise.
                let v = match wait_settled(p, None) {
                    Some(Ok(v)) => clone_or_error(v),
                    Some(Err(msg)) => make_error_tagged(&msg),
                    None => std::ptr::null_mut(),
                };
                lin_array_push_tagged(out, v as *const u8);
                if !v.is_null() {
                    crate::tagged::lin_tagged_free_box(v);
                }
            }
            Slot::Passthrough(elem) => {
                let copy = clone_or_error(elem);
                lin_array_push_tagged(out, copy as *const u8);
                if !copy.is_null() {
                    crate::tagged::lin_tagged_free_box(copy);
                }
            }
        }
    }
    out as *mut u8
}

/// One pool worker: drain the queue, running each task in a fault boundary and resolving its
/// promise. Exits when the queue is shut down and empty.
unsafe fn pool_worker_loop(queue: Arc<PoolQueue>) {
    crate::fault::install_quiet_fault_hook();
    loop {
        let Some(task) = queue.take() else { return };
        let fn_ptr = task.fn_addr as *mut u8;
        let env_ptr = task.env_addr as *mut u8;
        let outcome = crate::fault::with_async_boundary(|| {
            let call: unsafe extern "C-unwind" fn(*mut u8) -> *mut u8 = std::mem::transmute(fn_ptr);
            call(env_ptr)
        });
        if !env_ptr.is_null() && task.env_size > 0 {
            crate::transfer::release_env_copy(env_ptr, task.desc_addr as *const u8, task.env_size);
        }
        publish(&task.result, outcome);
    }
}

/// Allocate a bounded LinThreadPool with `n` worker threads draining a shared task queue.
/// `n` is clamped to at least 1.
#[no_mangle]
pub unsafe extern "C" fn lin_thread_pool_new(n: i32) -> *mut LinThreadPool {
    let count = n.max(1) as usize;
    let queue = Arc::new(PoolQueue::new());
    let mut workers = Vec::with_capacity(count);
    for _ in 0..count {
        let q = Arc::clone(&queue);
        workers.push(std::thread::spawn(move || {
            let _guard = crate::stack_guard::guard_thread();
            pool_worker_loop(q)
        }));
    }
    let ptr = lin_alloc(std::mem::size_of::<LinThreadPool>()) as *mut LinThreadPool;
    std::ptr::write(ptr, LinThreadPool { kind: HANDLE_KIND_POOL, rc: std::sync::atomic::AtomicU32::new(1), n, queue, workers });
    ptr
}

/// Enqueue `thunk` (a closure pointer) on `pool` and return a `LinPromise` for its result. The
/// thunk's env is deep-copied (Option C) so the worker owns a private graph; a non-transferable
/// env (CAP_OPAQUE) falls back to running inline on the calling thread. Mirror of
/// `lin_async_spawn` but enqueues instead of spawning a fresh thread.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_pool_async_one(pool: *mut LinThreadPool, thunk: *mut u8) -> *mut LinPromise {
    pool_thunk(pool, thunk, false)
}

/// `lin_pool_async_one` for a thunk the caller releases straight afterwards (see
/// `lin_async_spawn_last`).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_pool_async_one_last(pool: *mut LinThreadPool, thunk: *mut u8) -> *mut LinPromise {
    pool_thunk(pool, thunk, true)
}

unsafe fn pool_thunk(pool: *mut LinThreadPool, thunk: *mut u8, dying: bool) -> *mut LinPromise {
    if pool.is_null() || thunk.is_null() {
        return spawn_thunk(thunk, dying);
    }
    let fn_ptr = *(thunk.add(8) as *const *mut u8);
    let env_ptr = *(thunk.add(16) as *const *mut u8);
    let cap_desc = *(thunk.add(40) as *const *const u8);

    let env_copy = crate::transfer::spawn_env(thunk, env_ptr, cap_desc, dying);
    let Some(env_copy) = env_copy else {
        return run_thunk_inline(fn_ptr, env_ptr);
    };
    let env_size: u64 = if env_copy.is_null() {
        0
    } else {
        8 + crate::transfer::capture_count(cap_desc) as u64 * 8
    };

    let result = Arc::new((Mutex::new(PromiseState::Pending(false)), Condvar::new()));
    let task = PoolTask {
        fn_addr: fn_ptr as usize,
        env_addr: env_copy as usize,
        desc_addr: cap_desc as usize,
        env_size,
        result: Arc::clone(&result),
    };
    (*pool).queue.push(task);
    new_promise(result, None)
}

/// Invoke a worker closure `(env?, msg) -> reply` by raw fn/env pointers on the worker thread.
unsafe fn call_worker_handler(fn_ptr: *mut u8, env_ptr: *mut u8, has_env: u8, msg: *mut u8) -> *mut u8 {
    if fn_ptr.is_null() {
        return std::ptr::null_mut();
    }
    if has_env != 0 {
        let call: unsafe extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8 = std::mem::transmute(fn_ptr);
        call(env_ptr, msg)
    } else {
        let call: unsafe extern "C-unwind" fn(*mut u8) -> *mut u8 = std::mem::transmute(fn_ptr);
        call(msg)
    }
}

/// Run an async thunk on the calling thread (the fallback when its env cannot be copied for a
/// worker), still isolating faults into an `Error` result.
unsafe fn run_thunk_inline(fn_ptr: *mut u8, env_ptr: *mut u8) -> *mut LinPromise {
    let outcome = crate::fault::with_async_boundary(|| {
        let call: unsafe extern "C-unwind" fn(*mut u8) -> *mut u8 = std::mem::transmute(fn_ptr);
        call(env_ptr)
    });
    match outcome {
        Ok(v) => lin_make_promise(v),
        Err(msg) => lin_make_promise(make_error_tagged(&msg)),
    }
}

/// `std/test` fault guard: call the thunk closure `thunk` (`() => T | Error`) on the CURRENT
/// thread inside a fault boundary. Returns the thunk's (tagged) result, or an `Error` value
/// carrying the fault message when a runtime fault unwound to here, so one faulting test fails
/// alone instead of exiting the whole test binary.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_test_guard(thunk: *mut u8) -> *mut u8 {
    crate::fault::install_quiet_fault_hook();
    if thunk.is_null() {
        return std::ptr::null_mut();
    }
    let fn_ptr = *(thunk.add(8) as *const *mut u8);
    let env_ptr = *(thunk.add(16) as *const *mut u8);
    let outcome = crate::fault::with_async_boundary(|| {
        let call: unsafe extern "C-unwind" fn(*mut u8) -> *mut u8 = std::mem::transmute(fn_ptr);
        call(env_ptr)
    });
    match outcome {
        Ok(v) => v,
        Err(msg) => make_error_tagged(&msg),
    }
}

/// Deep-copy `v` for a settled result, or an `Error` value when something in it cannot cross a
/// thread boundary (the partial copy is already released).
unsafe fn clone_or_error(v: *const u8) -> *mut u8 {
    match crate::transfer::transfer_clone_checked(v) {
        Ok(c) => c,
        Err(msg) => make_error_tagged(&msg),
    }
}

/// Release what a worker handler call left behind on the worker thread: the owned reply (`reply`,
/// may be null) and the transferred message copy. The handler borrows its message (the caller
/// releases). A forwarding handler may return the message's own box SHELL with its payload retained
/// (+1), so when `reply == msg` the shell is freed once but the extra payload reference must be
/// dropped separately; otherwise each box is released in full.
pub(crate) unsafe fn release_handler_temps(msg: *mut u8, reply: *mut u8) {
    if !reply.is_null() && reply == msg {
        crate::tagged::release_tagged_payload_pub(&*(reply as *const crate::tagged::TaggedVal));
    } else {
        crate::tagged::lin_tagged_release(reply);
    }
    crate::tagged::lin_tagged_release(msg);
}

/// Spawn a long-lived worker thread with an MPSC mailbox. `on_msg_*` is the message handler
/// closure (`(Msg) => Reply`); `on_close_*` is the optional `onShutdown` closure (`() => Null`,
/// invoked once at `close`). The handler env stays on the worker thread (thread-confined state,
/// so the handler may close over `var`, §24.6.4). Returns a `*LinWorker` handle.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_worker_new(
    on_msg_fn: *mut u8,
    on_msg_env: *mut u8,
    on_msg_has_env: u8,
    on_close_fn: *mut u8,
    on_close_env: *mut u8,
    on_close_has_env: u8,
    on_msg_cls: *mut u8,
    on_close_cls: *mut u8,
) -> *mut LinWorker {
    crate::fault::install_quiet_fault_hook();
    // #403: the worker gets its OWN deep copy of the handler's / onClose's captured state (`val`s
    // and `var` cells alike). Running against the parent's env would share non-atomic refcounts
    // (and mutable cells) across two threads. Copy HERE, on the parent thread, before the worker
    // exists; a capture that cannot cross a thread boundary fails creation with a clear error.
    // Both closures may capture the same `var`, so they share one cell map (one private cell).
    let mut cells = crate::transfer::CellMap::new();
    let msg_priv = match clone_worker_env(on_msg_cls, &mut cells) {
        Ok(e) => e,
        Err(e) => crate::fault::runtime_fault(&format!("Runtime error: worker(...): cannot give the worker a copy of its handler's captured state: {e}")),
    };
    let close_priv = match clone_worker_env(on_close_cls, &mut cells) {
        Ok(e) => e,
        Err(e) => {
            msg_priv.release();
            crate::fault::runtime_fault(&format!("Runtime error: worker(...): cannot give the worker a copy of its onClose's captured state: {e}"))
        }
    };
    // The worker does NOT retain the closure structs: it only reads their static code pointers and
    // runs against the private env copies made above, so the building frame may release the closures
    // freely (the factory in §24.6.4 returns the worker) and no closure refcount is ever touched from
    // the worker's or a closing thread.
    let (tx, rx) = std::sync::mpsc::channel::<WorkerMsg>();

    // Capture handler/onClose pointers as addresses (Send); they are read-only code + a
    // thread-confined env that lives on the worker thread for the worker's lifetime.
    let msg_fn = on_msg_fn as usize;
    // The worker thread sees only its private copies (a closure without a descriptor-bearing
    // struct, i.e. null `cls`, keeps the caller's pointer — it has no captured heap state).
    let msg_env = if on_msg_cls.is_null() { on_msg_env as usize } else { msg_priv.env as usize };
    let close_fn = on_close_fn as usize;
    let close_env = if on_close_cls.is_null() { on_close_env as usize } else { close_priv.env as usize };

    let handle = std::thread::spawn(move || {
        let _guard = crate::stack_guard::guard_thread();
        // The private envs are this thread's to release, once the loop is done (see `WorkerEnv`).
        struct ReleaseEnvs(WorkerEnv, WorkerEnv);
        impl Drop for ReleaseEnvs {
            fn drop(&mut self) {
                unsafe {
                    self.0.release();
                    self.1.release();
                }
            }
        }
        let _envs = ReleaseEnvs(msg_priv, close_priv);
        // Process messages sequentially until Close (or the sender is dropped).
        while let Ok(m) = receive_next(&rx) {
            match m {
                WorkerMsg::Request { msg, reply } => {
                    let msg_ptr = msg.into_raw();
                    // The handler returns an owned +1 reply that may alias worker-private state it
                    // also keeps (`var cache` returned from the handler), whose refcounts are
                    // non-atomic: it must not cross threads as-is. Deep-copy it HERE on the worker
                    // thread and release the original. The copy runs INSIDE the fault boundary so a
                    // reply holding a non-transferable value (a closure over a `var`) surfaces as an
                    // `Error` reply instead of killing the process.
                    let mut original: *mut u8 = std::ptr::null_mut();
                    // A plain scalar reply (null/bool/int/float box, tag <= TAG_FLOAT64) owns no heap
                    // payload, so nothing in it can alias worker-private state, and the box SHELL is
                    // exclusively ours: the handler returns an OWNED box (the lowerer `CloneBox`es a
                    // returned capture or parameter, so a returned var/param is never the cell's or the
                    // caller's own box). That owned box itself crosses (no copy, no free), saving an
                    // allocation per request; a cached static box is immutable and freed by no one.
                    // The one exception, `v != msg_ptr`, is the forwarding convention: a handler may
                    // return the message's own box shell (its payload retained), which the message
                    // release below also frees, so that reply keeps the full copy-then-release path.
                    let mut moved = false;
                    let outcome = crate::fault::with_async_boundary(|| {
                        let v = call_worker_handler(msg_fn as *mut u8, msg_env as *mut u8, on_msg_has_env, msg_ptr);
                        original = v;
                        if !v.is_null() && v != msg_ptr && (*(v as *const crate::tagged::TaggedVal)).tag <= crate::tagged::TAG_FLOAT64 {
                            moved = true;
                            return Ok(v);
                        }
                        crate::transfer::transfer_clone_checked(v as *const u8)
                    });
                    if moved {
                        // The reply box now belongs to the reply: release only the message copy.
                        crate::tagged::lin_tagged_release(msg_ptr);
                    } else {
                        release_handler_temps(msg_ptr, original);
                    }
                    // A reply that cannot cross (composed Stream, closure over a `var`) is an Error.
                    let r = match outcome {
                        Ok(Ok(copy)) => WorkerReply::Ok(SendPtr(copy)),
                        Ok(Err(e)) | Err(e) => WorkerReply::Err(e),
                    };
                    // If the requester has gone away, drop the reply silently.
                    if let Err(std::sync::mpsc::SendError(WorkerReply::Ok(c))) = reply.send(r) {
                        crate::tagged::lin_tagged_release(c.0);
                    }
                }
                WorkerMsg::Message { msg } => {
                    let msg_ptr = msg.into_raw();
                    // Fire-and-forget: a fault here is isolated (worker survives), result dropped.
                    let mut original: *mut u8 = std::ptr::null_mut();
                    let _ = crate::fault::with_async_boundary(|| {
                        original = call_worker_handler(msg_fn as *mut u8, msg_env as *mut u8, on_msg_has_env, msg_ptr);
                    });
                    release_handler_temps(msg_ptr, original);
                }
                WorkerMsg::Close => {
                    // Run onShutdown (if any), then exit the loop. Fault in onShutdown is isolated.
                    if close_fn != 0 {
                        let _ = crate::fault::with_async_boundary(|| {
                            call_worker_handler(close_fn as *mut u8, close_env as *mut u8, on_close_has_env, std::ptr::null_mut())
                        });
                    }
                    break;
                }
            }
        }
    });

    let ptr = lin_alloc(std::mem::size_of::<LinWorker>()) as *mut LinWorker;
    std::ptr::write(ptr, LinWorker {
        kind: HANDLE_KIND_WORKER,
        rc: std::sync::atomic::AtomicU32::new(1),
        tx: std::sync::RwLock::new(Some(tx)),
        handle: Mutex::new(Some(handle)),
        closed: std::sync::atomic::AtomicBool::new(false),
    });
    ptr
}

/// Send a message to a worker and BLOCK for its reply (spec §24.6: `request`). The message is
/// deep-copied for transfer (Option C). On handler fault, returns an `Error` object. Sending to
/// a closed/dead worker returns an `Error` (§24.6.5).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_worker_request(worker: *mut LinWorker, msg: *mut u8) -> *mut u8 {
    worker_request(worker, msg, false)
}

/// `lin_worker_request` where the caller releases the message straight afterwards, so a list or map
/// that nothing else holds is moved to the worker instead of copied.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_worker_request_last(worker: *mut LinWorker, msg: *mut u8) -> *mut u8 {
    worker_request(worker, msg, true)
}

unsafe fn worker_request(worker: *mut LinWorker, msg: *mut u8, dying: bool) -> *mut u8 {
    if worker.is_null() || (*worker).closed.load(std::sync::atomic::Ordering::Acquire) {
        return make_error_tagged("worker is closed");
    }
    // A message that cannot cross a thread boundary is an Error result (nothing is left allocated).
    let moved = dying.then(|| crate::transfer::take_contents(msg)).flatten();
    let msg_copy = match moved.map_or_else(|| crate::transfer::transfer_clone_checked(msg as *const u8), Ok) {
        Ok(c) => c,
        Err(e) => return make_error_tagged(&e),
    };
    let (reply_tx, reply_rx) = std::sync::mpsc::channel::<WorkerReply>();
    // A send that fails, or one that lands after the worker stopped reading (it raced `close`), leaves
    // the message in the channel or in the returned error: `MsgBox` releases it when dropped.
    if worker_send(worker, WorkerMsg::Request { msg: MsgBox(msg_copy), reply: reply_tx }).is_err() {
        return make_error_tagged("worker is dead");
    }
    match reply_rx.recv() {
        Ok(WorkerReply::Ok(v)) => v.0,
        Ok(WorkerReply::Err(e)) => make_error_tagged(&e),
        Err(_) => make_error_tagged("worker died before replying"),
    }
}

/// Fire-and-forget message to a worker (spec §24.6: `message`); the reply is discarded. The
/// message is deep-copied for transfer. Sending to a closed worker is a no-op.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_worker_message(worker: *mut LinWorker, msg: *mut u8) {
    worker_message(worker, msg, false)
}

/// `lin_worker_message` for a message the caller releases straight afterwards (see
/// `lin_worker_request_last`).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_worker_message_last(worker: *mut LinWorker, msg: *mut u8) {
    worker_message(worker, msg, true)
}

unsafe fn worker_message(worker: *mut LinWorker, msg: *mut u8, dying: bool) {
    if worker.is_null() || (*worker).closed.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    // `message` has no result to carry an Error, so a message that cannot cross faults (C-unwind, so
    // it reaches the surrounding boundary) -- before anything is queued, with no partial copy left.
    let moved = dying.then(|| crate::transfer::take_contents(msg)).flatten();
    let msg_copy = moved.unwrap_or_else(|| crate::transfer::lin_transfer_clone(msg as *const u8));
    // A failed send, or one that raced `close` and is never read, is released by `MsgBox`'s drop.
    let _ = worker_send(worker, WorkerMsg::Message { msg: MsgBox(msg_copy) });
}

/// Close a worker (spec §24.6: `close`): send the shutdown sentinel (the worker drains queued
/// messages first, then runs `onShutdown`), and join the thread. Idempotent.
#[no_mangle]
pub unsafe extern "C" fn lin_worker_close(worker: *mut LinWorker) {
    worker_close(worker, true);
}

/// Close `worker` (idempotent): send the shutdown sentinel and, when `join`, wait for the thread.
/// Without `join` (the last handle released, #420) the thread is detached: it drains its queue, runs
/// `onShutdown`, releases its private env and exits on its own. The closing thread touches no
/// closure: the worker owns only private copies (see `LinWorker`), so this can run on any thread.
unsafe fn worker_close(worker: *mut LinWorker, join: bool) {
    if worker.is_null() {
        return;
    }
    // Take the slot lock BEFORE testing `closed`: a loser of a concurrent close then waits here until
    // the winner has finished (joined and released), and only then sees `closed` set.
    let mut slot = (*worker).handle.lock().unwrap_or_else(|e| e.into_inner());
    if (*worker).closed.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let _ = worker_send(worker, WorkerMsg::Close);
    if let Some(h) = slot.take() {
        if join {
            let _ = h.join();
            // The thread has exited and dropped the receiver; dropping the last sender frees the channel.
            *(*worker).tx.write().unwrap_or_else(|e| e.into_inner()) = None;
        }
        // else: dropping the JoinHandle detaches the thread.
    }
}

/// Queue `m` on the worker's mailbox. Fails (returning the message, which the caller drops) when the
/// mailbox is gone or its receiver has exited.
unsafe fn worker_send(worker: *mut LinWorker, m: WorkerMsg) -> Result<(), std::sync::mpsc::SendError<WorkerMsg>> {
    match &*(*worker).tx.read().unwrap_or_else(|e| e.into_inner()) {
        Some(tx) => tx.send(m),
        None => Err(std::sync::mpsc::SendError(m)),
    }
}

#[cfg(test)]
mod parallel_tests {
    use super::*;
    use crate::array::{lin_array_alloc, lin_array_get, lin_array_length, lin_array_push_tagged};
    use crate::tagged::{
        alloc_tagged, lin_get_tag, lin_tagged_release, lin_unbox_int64, TaggedVal, TAG_INT64,
        TAG_PROMISE,
    };

    /// Regression: `lin_parallel` over an array whose elements are ALREADY-SPAWNED promise boxes
    /// (TAG_PROMISE) — the case that used to misread the closure layout and abort. Verifies it
    /// awaits the existing promises (not re-spawning them), preserves order, and — crucially under
    /// ASan — that the user-held source promises are NOT consumed/freed (the result is a deep copy)
    /// so a subsequent independent release of each source value is not a double-free.
    #[test]
    fn parallel_awaits_already_spawned_promises() {
        unsafe {
            // Two resolved promises (no worker thread; degenerate settled state) holding Int64s,
            // plus a passthrough scalar element, to exercise both new dispatch branches.
            let v1 = alloc_tagged(TAG_INT64, 1u64);
            let v2 = alloc_tagged(TAG_INT64, 2u64);
            let p1 = lin_make_promise(v1); // promise owns v1
            let p2 = lin_make_promise(v2); // promise owns v2
            let boxed_p1 = lin_box_promise(p1); // TAG_PROMISE box (the value the "user" holds)
            let boxed_p2 = lin_box_promise(p2);
            assert_eq!(lin_get_tag(boxed_p1), TAG_PROMISE);

            let tasks = lin_array_alloc(4);
            lin_array_push_tagged(tasks, boxed_p1 as *const u8);
            lin_array_push_tagged(tasks, boxed_p2 as *const u8);
            // Passthrough: a plain scalar element flows through unchanged.
            let v3 = alloc_tagged(TAG_INT64, 3u64);
            lin_array_push_tagged(tasks, v3 as *const u8);
            // push_tagged took the value; the box shell is still ours.
            crate::tagged::lin_tagged_free_box(v3);

            let out = lin_parallel(tasks as *mut u8) as *mut crate::array::LinArray;
            assert_eq!(lin_array_length(out), 3);
            let e0 = lin_array_get(out, 0) as *const TaggedVal;
            let e1 = lin_array_get(out, 1) as *const TaggedVal;
            let e2 = lin_array_get(out, 2) as *const TaggedVal;
            assert_eq!(lin_unbox_int64(e0 as *const u8), 1);
            assert_eq!(lin_unbox_int64(e1 as *const u8), 2);
            assert_eq!(lin_unbox_int64(e2 as *const u8), 3);

            // The source promises must still own their original resolved values (NOT consumed by
            // parallel). Awaiting them again must yield the same values with no double-free — this
            // is the ASan-sensitive assertion.
            let again1 = lin_await_promise(p1);
            let again2 = lin_await_promise(p2);
            assert_eq!(lin_unbox_int64(again1), 1);
            assert_eq!(lin_unbox_int64(again2), 2);

            // Clean up everything; under ASan a double-free here would abort.
            lin_tagged_release(again1);
            lin_tagged_release(again2);
            crate::array::lin_array_release(out);
            crate::array::lin_array_release(tasks);
            crate::tagged::lin_tagged_free_box(boxed_p1);
            crate::tagged::lin_tagged_free_box(boxed_p2);
        }
    }

    static KEPT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// Handler that keeps a worker-private array and returns a +1 reference to it (the
    /// `var cache` returned from a handler shape).
    unsafe extern "C-unwind" fn keep_and_return(_msg: *mut u8) -> *mut u8 {
        let kept = KEPT.load(std::sync::atomic::Ordering::SeqCst) as *mut crate::array::LinArray;
        crate::memory::lin_rc_retain(kept as *mut u32);
        alloc_tagged(crate::tagged::TAG_ARRAY, kept as u64)
    }

    /// Regression: a worker reply must be a deep copy, never an alias of worker-private state
    /// (non-atomic refcounts would race across threads), and the worker must release the original
    /// reply and the transferred message (no leaks, no double-free; ASan-sensitive).
    #[test]
    fn worker_reply_is_deep_copied() {
        unsafe {
            let kept = lin_array_alloc(2);
            let one = alloc_tagged(TAG_INT64, 1u64);
            lin_array_push_tagged(kept, one as *const u8);
            lin_tagged_release(one);
            KEPT.store(kept as usize, std::sync::atomic::Ordering::SeqCst);

            let w = lin_worker_new(
                keep_and_return as *mut u8, std::ptr::null_mut(), 0,
                std::ptr::null_mut(), std::ptr::null_mut(), 0,
                std::ptr::null_mut(), std::ptr::null_mut(),
            );
            let msg = alloc_tagged(TAG_INT64, 7u64);
            let reply = lin_worker_request(w, msg);
            lin_worker_message(w, msg);
            lin_worker_close(w);
            lin_tagged_release(msg);

            assert_eq!(lin_get_tag(reply), crate::tagged::TAG_ARRAY);
            let reply_arr = (*(reply as *const TaggedVal)).payload as *mut crate::array::LinArray;
            assert_ne!(reply_arr, kept, "reply must not alias the worker's kept array");
            assert_eq!(lin_array_length(reply_arr), 1);
            // The worker released its +1 on the original reply: only our `kept` reference remains.
            assert_eq!((*kept).refcount, 1);
            lin_tagged_release(reply);
            crate::array::lin_array_release(kept);
        }
    }

    unsafe extern "C-unwind" fn null_handler(_msg: *mut u8) -> *mut u8 {
        std::ptr::null_mut()
    }

    unsafe fn plain_worker() -> *mut LinWorker {
        lin_worker_new(
            null_handler as *mut u8, std::ptr::null_mut(), 0,
            std::ptr::null_mut(), std::ptr::null_mut(), 0,
            std::ptr::null_mut(), std::ptr::null_mut(),
        )
    }

    /// #420: a worker handle is shared by several threads (it is atomically refcounted). Closing it
    /// concurrently from two threads, while a third keeps messaging it, must neither race on the
    /// `closed` flag / join-handle slot nor double-release (TSan + ASan sensitive); the last
    /// release then frees the handle.
    #[test]
    fn worker_handle_concurrent_close_and_release() {
        for _ in 0..50 {
            unsafe {
                let w = plain_worker();
                handle_retain(w as *const u8);
                handle_retain(w as *const u8);
                let addr = w as usize;
                let t1 = std::thread::spawn(move || {
                    lin_worker_close(addr as *mut LinWorker);
                    handle_release(addr as *const u8);
                });
                let t2 = std::thread::spawn(move || {
                    lin_worker_close(addr as *mut LinWorker);
                    handle_release(addr as *const u8);
                });
                let t3 = std::thread::spawn(move || {
                    for i in 0..20 {
                        let m = alloc_tagged(TAG_INT64, i as u64);
                        lin_worker_message(addr as *mut LinWorker, m);
                        lin_tagged_release(m);
                    }
                });
                t1.join().unwrap();
                t2.join().unwrap();
                t3.join().unwrap();
                // The creator's own reference: the worker is already closed, so this only frees it.
                handle_release(w as *const u8);
            }
        }
    }

    /// #420: releasing the last reference of a worker that was never closed closes it WITHOUT a join
    /// and frees the handle; the detached thread drains its queue and releases its own state.
    #[test]
    fn worker_last_release_closes_and_detaches() {
        unsafe {
            let w = plain_worker();
            let m = alloc_tagged(TAG_INT64, 5u64);
            lin_worker_message(w, m);
            lin_tagged_release(m);
            handle_release(w as *const u8);
        }
    }
}

/// `v is Worker` / `v is ThreadPool` (ADR-040): does the boxed value `p` hold a `TAG_HANDLE` of the
/// given kind (1 = thread pool, 2 = worker)? Null and every other tag are false.
#[no_mangle]
pub unsafe extern "C" fn lin_is_handle_kind(p: *const u8, kind: u32) -> u8 {
    if p.is_null() {
        return 0;
    }
    let tv = &*(p as *const crate::tagged::TaggedVal);
    if tv.tag != crate::tagged::TAG_HANDLE || tv.payload == 0 {
        return 0;
    }
    (*(tv.payload as *const u32) == kind) as u8
}

#[cfg(test)]
mod await_last_tests {
    use super::*;
    use crate::array::{lin_array_alloc, lin_array_push_tagged, LinArray};
    use crate::tagged::{alloc_tagged, lin_tagged_release, TaggedVal, TAG_ARRAY, TAG_STR};

    /// A promise whose thread built a list of one string; `extra` more references to the string.
    unsafe fn list_from_a_thread(extra: u32) -> *mut LinPromise {
        let inner = Arc::new((Mutex::new(PromiseState::Pending(false)), Condvar::new()));
        let worker = Arc::clone(&inner);
        let handle = std::thread::spawn(move || unsafe {
            let s = crate::string::lin_string_alloc(1);
            *(*s).data.as_mut_ptr() = b'a';
            let list = lin_array_alloc(4);
            let item = TaggedVal { tag: TAG_STR, _pad: [0; 7], payload: s as u64 };
            lin_array_push_tagged(list, &item as *const TaggedVal as *const u8);
            (*s).refcount += extra;
            publish(&worker, Ok(alloc_tagged(TAG_ARRAY, list as u64)));
        });
        new_promise(inner, Some(handle))
    }

    unsafe fn string_of(boxed: *const u8) -> *const crate::string::LinString {
        let list = (*(boxed as *const TaggedVal)).payload as *const LinArray;
        (*(*list).data).payload as *const crate::string::LinString
    }

    unsafe fn published(promise: *mut LinPromise) -> *mut u8 {
        wait_settled(promise, None).unwrap().unwrap()
    }

    #[test]
    fn last_await_hands_over_a_value_only_it_holds() {
        unsafe {
            let promise = list_from_a_thread(0);
            let value = published(promise);
            let got = lin_await_promise_last(promise);
            assert_eq!(got, value);
            lin_promise_release(promise as *const u8);
            lin_tagged_release(got);
        }
    }

    #[test]
    fn last_await_copies_when_a_part_or_the_promise_is_held_elsewhere() {
        unsafe {
            let promise = list_from_a_thread(1);
            let value = published(promise);
            let held = string_of(value) as *mut crate::string::LinString;
            let got = lin_await_promise_last(promise);
            assert_ne!(string_of(got), held as *const _);
            lin_tagged_release(got);
            lin_promise_release(promise as *const u8);
            crate::string::lin_string_release(held);

            let promise = list_from_a_thread(0);
            lin_promise_retain(promise as *const u8);
            let value = published(promise);
            let got = lin_await_promise_last(promise);
            assert_ne!(got, value);
            lin_tagged_release(got);
            lin_promise_release(promise as *const u8);
            lin_promise_release(promise as *const u8);
        }
    }

    /// Every task is run, and `WORKERS` tasks that wait for one another all get a worker: a wake-up
    /// that went missing would leave one queued behind workers that never come back for it.
    #[test]
    fn pool_queue_never_strands_a_task() {
        const WORKERS: usize = 4;
        for seed in 1..=300u64 {
            let queue: Arc<PoolQueue<(u64, Option<Arc<std::sync::Barrier>>)>> = Arc::new(PoolQueue::new());
            let done = Arc::new(AtomicU32::new(0));
            let workers: Vec<_> = (0..WORKERS)
                .map(|_| {
                    let (queue, done) = (Arc::clone(&queue), Arc::clone(&done));
                    std::thread::spawn(move || {
                        while let Some((pause, barrier)) = queue.take() {
                            for _ in 0..pause {
                                std::thread::yield_now();
                            }
                            if let Some(barrier) = barrier {
                                barrier.wait();
                            }
                            done.fetch_add(1, Ordering::SeqCst);
                        }
                    })
                })
                .collect();
            let mut random = seed;
            let mut next = |n: u64| {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                random % n
            };
            let mut sent = 0;
            for _ in 0..1 + next(4) {
                for _ in 0..next(12) {
                    queue.push((next(3), None));
                    sent += 1;
                    for _ in 0..next(3) {
                        std::thread::yield_now();
                    }
                    // Gaps on both sides of `IDLE_WATCH`, so that pushes meet a worker that is
                    // watching, about to park and parked.
                    if next(4) == 0 {
                        let gap = IDLE_WATCH * next(5) as u32 / 2;
                        let since = std::time::Instant::now();
                        while since.elapsed() < gap {
                            std::hint::spin_loop();
                        }
                    }
                }
                let barrier = Arc::new(std::sync::Barrier::new(WORKERS + 1));
                for _ in 0..WORKERS {
                    queue.push((next(3), Some(Arc::clone(&barrier))));
                    sent += 1;
                }
                let (met, meeting) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    barrier.wait();
                    let _ = met.send(());
                });
                meeting.recv_timeout(std::time::Duration::from_secs(20)).unwrap_or_else(|_| panic!("seed {seed}: a task was stranded"));
            }
            queue.shut_down();
            for worker in workers {
                worker.join().unwrap();
            }
            assert_eq!(done.load(Ordering::SeqCst), sent, "seed {seed}");
        }
    }
}
