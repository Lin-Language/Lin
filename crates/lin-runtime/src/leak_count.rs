//! Leak-count oracle (`--features leak-count`; testing only, never part of a shipped runtime).
//!
//! A counting global allocator that tracks the number of live heap allocations and live bytes, and
//! prints them to stderr at process exit as
//!
//! ```text
//! LEAK_COUNT: live_allocs=<n> live_bytes=<n> total_allocs=<n>
//! ```
//!
//! The boundary fuzzer (`crates/lin/tests/boundary_fuzz.rs`) compares this line between a program
//! that pushes a value through a chain of representation crossings and the same program with the
//! chain removed: a crossing is semantically the identity, so the two must leave exactly the same
//! number of live allocations. Comparing two runs (instead of expecting zero) cancels everything the
//! runtime and the top-level globals keep alive on purpose, which is what made ASan's own leak check
//! unusable here.
//!
//! Build: `scripts/build-leakcount-runtime.sh`; select with `LIN_RUNTIME_LIB=<that .a>`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

thread_local! {
    static IMMORTAL_SCOPE: Cell<bool> = const { Cell::new(false) };
}

/// Run `f` with its allocations excluded from every count. Immortal caches (built once, never
/// freed on purpose) are allocated inside it, so they neither show up as live at exit nor make a
/// program's live count depend on whether it happened to touch the cache.
pub fn immortal<R>(f: impl FnOnce() -> R) -> R {
    let prev = IMMORTAL_SCOPE.with(|c| c.replace(true));
    let r = f();
    IMMORTAL_SCOPE.with(|c| c.set(prev));
    r
}

#[inline]
fn in_immortal_scope() -> bool {
    IMMORTAL_SCOPE.with(|c| c.get())
}

pub struct CountingAlloc;

static LIVE_ALLOCS: AtomicI64 = AtomicI64::new(0);
static LIVE_BYTES: AtomicI64 = AtomicI64::new(0);
/// Every allocation ever made (a cost measure: an extra box or clone per call shows up here).
static TOTAL_ALLOCS: AtomicI64 = AtomicI64::new(0);
static REGISTERED: AtomicBool = AtomicBool::new(false);
/// String appends done in place.
static APPENDS: AtomicI64 = AtomicI64::new(0);

pub(crate) fn note_append() {
    APPENDS.fetch_add(1, Ordering::Relaxed);
}

/// Lists and maps a spread literal extended instead of copying.
static IN_PLACE: AtomicI64 = AtomicI64::new(0);

pub(crate) fn note_in_place() {
    IN_PLACE.fetch_add(1, Ordering::Relaxed);
}

struct StackBuf {
    buf: [u8; 160],
    len: usize,
}

impl core::fmt::Write for StackBuf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let b = s.as_bytes();
        let n = b.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&b[..n]);
        self.len += n;
        Ok(())
    }
}

extern "C" fn report() {
    use core::fmt::Write;
    let mut out = StackBuf { buf: [0; 160], len: 0 };
    let _ = write!(
        out,
        "LEAK_COUNT: live_allocs={} live_bytes={} total_allocs={}\n",
        LIVE_ALLOCS.load(Ordering::SeqCst),
        LIVE_BYTES.load(Ordering::SeqCst),
        TOTAL_ALLOCS.load(Ordering::SeqCst)
    );
    unsafe {
        libc::write(2, out.buf.as_ptr() as *const libc::c_void, out.len);
    }
    let appends = APPENDS.load(Ordering::SeqCst);
    if appends > 0 {
        let mut out = StackBuf { buf: [0; 160], len: 0 };
        let _ = writeln!(out, "STRING_APPENDS: {appends}");
        unsafe {
            libc::write(2, out.buf.as_ptr() as *const libc::c_void, out.len);
        }
    }
    let in_place = IN_PLACE.load(Ordering::SeqCst);
    if in_place > 0 {
        let mut out = StackBuf { buf: [0; 160], len: 0 };
        let _ = writeln!(out, "IN_PLACE: {in_place}");
        unsafe {
            libc::write(2, out.buf.as_ptr() as *const libc::c_void, out.len);
        }
    }
}

#[inline]
fn note_alloc(size: usize) {
    if in_immortal_scope() {
        return;
    }
    LIVE_ALLOCS.fetch_add(1, Ordering::Relaxed);
    TOTAL_ALLOCS.fetch_add(1, Ordering::Relaxed);
    LIVE_BYTES.fetch_add(size as i64, Ordering::Relaxed);
    if !REGISTERED.swap(true, Ordering::Relaxed) {
        unsafe {
            libc::atexit(report);
        }
        // std allocates the main thread's `Thread` handle the first time it needs it (the first mpsc
        // receive that actually blocks) and never frees it. Whether a program blocks depends on thread
        // timing, so left lazy it adds one live allocation to some runs and not others. Creating it
        // here, before any program work, makes it part of the constant baseline.
        let _ = std::thread::current();
    }
}

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc(layout);
        if !p.is_null() {
            note_alloc(layout.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(layout);
        if !p.is_null() {
            note_alloc(layout.size());
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if !in_immortal_scope() {
            LIVE_ALLOCS.fetch_sub(1, Ordering::Relaxed);
            LIVE_BYTES.fetch_sub(layout.size() as i64, Ordering::Relaxed);
        }
        System.dealloc(ptr, layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = System.realloc(ptr, layout, new_size);
        if !p.is_null() && !in_immortal_scope() {
            LIVE_BYTES.fetch_add(new_size as i64 - layout.size() as i64, Ordering::Relaxed);
        }
        p
    }
}
