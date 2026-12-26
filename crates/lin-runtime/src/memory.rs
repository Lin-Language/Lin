/// Heap allocation and reference counting for Lin values.

/// LIN_RC_COUNT instrumentation (Stage 4 measurement). When `LIN_RC_COUNT=1`, atomic counters
/// track retain/release traffic and are printed at process exit. Zero runtime cost when env var
/// is not set (checked once at startup via `RC_COUNT_ENABLED`).
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
pub static RC_COUNT_ENABLED: AtomicBool = AtomicBool::new(false);
pub static RC_RETAIN_COUNT: AtomicU64 = AtomicU64::new(0);
pub static RC_RELEASE_COUNT: AtomicU64 = AtomicU64::new(0);
pub static SEALED_RETAIN_COUNT: AtomicU64 = AtomicU64::new(0);
pub static SEALED_RELEASE_COUNT: AtomicU64 = AtomicU64::new(0);

/// LIN_RC_COUNT: auto-init on first retain call (lazy). Registers lin_rc_count_print via atexit.
fn ensure_rc_count_init() {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        if std::env::var("LIN_RC_COUNT").as_deref() == Ok("1") {
            RC_COUNT_ENABLED.store(true, Ordering::Relaxed);
            // Register print at normal process exit (complements the lin_exit path).
            unsafe { libc::atexit(rc_count_atexit); }
        }
    });
}

extern "C" fn rc_count_atexit() {
    lin_rc_count_print();
}

/// Called at program exit to print RC counts if enabled.
#[no_mangle]
pub extern "C" fn lin_rc_count_print() {
    if RC_COUNT_ENABLED.load(Ordering::Relaxed) {
        let retain = RC_RETAIN_COUNT.load(Ordering::Relaxed);
        let release = RC_RELEASE_COUNT.load(Ordering::Relaxed);
        let sretain = SEALED_RETAIN_COUNT.load(Ordering::Relaxed);
        let srelease = SEALED_RELEASE_COUNT.load(Ordering::Relaxed);
        eprintln!("RC_COUNT: retain={retain} release={release} sealed_retain={sretain} sealed_release={srelease} (runtime-walked drops only; generated per-type drops are not counted)");
    }
}

/// Allocate `size` bytes on the heap, returning a raw pointer.
/// Aborts on allocation failure.
#[no_mangle]
pub extern "C" fn lin_alloc(size: usize) -> *mut u8 {
    if size == 0 {
        return std::ptr::NonNull::dangling().as_ptr();
    }
    unsafe {
        let layout = std::alloc::Layout::from_size_align_unchecked(size, 8);
        let ptr = crate::alloc_object(layout);
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        ptr
    }
}

/// Free a captured-`var` heap cell allocated by codegen via `lin_alloc(size)`.
///
/// A cell is a raw `size`-byte allocation (8 or 16 bytes, align 8) with NO refcount header:
/// it just holds the current value of a mutably-captured `var`, shared by reference among
/// the closures that capture it. The IR-level `FreeCell` instruction releases the cell's
/// owned VALUE first (via the tag-aware / concrete release path), then calls this to reclaim
/// the cell allocation itself. Only emitted for cells the lowerer has PROVEN non-escaping
/// (every capturing closure is a synchronous, non-retained combinator callback argument), so
/// the pointer is unique and dead at this point. Null- and zero-size-safe.
#[no_mangle]
pub unsafe extern "C" fn lin_cell_free(ptr: *mut u8, size: usize) {
    if ptr.is_null() || size == 0 {
        return;
    }
    let layout = std::alloc::Layout::from_size_align_unchecked(size, 8);
    std::alloc::dealloc(ptr, layout);
}

/// Refcounted captured-`var` heap cells (#290 `capvar`, simplification stage 6).
///
/// A heap cell is `[u32 rc | u32 size | u64 kind | value...]`; the pointer handed to compiled
/// code points at the VALUE, 16 bytes into the allocation, so `CellGet`/`CellSet` are unchanged.
/// `kind` is the cell's content kind (a `CaptureRelease` code, derived from the variable's type by
/// `lin_ir::cell_content_kind`): it says how the value is released when the last reference goes and
/// how it is deep-copied when a worker takes a private copy (#403), so both always agree.
/// The creating function owns one reference (released by `FreeCell` at its scope exit) and every
/// closure env that captures the cell owns another (`CaptureRelease::Cell`, taken when the
/// closure is built, dropped by `lin_closure_release`). Whoever drops the last reference releases
/// the value and frees the allocation, so a cell captured by a closure that outlives its creator
/// is neither leaked nor freed early.
#[no_mangle]
pub unsafe extern "C" fn lin_cell_alloc(size: usize, kind: usize) -> *mut u8 {
    let total = 16 + size;
    let base = lin_alloc(total);
    *(base as *mut u32) = 1;
    *(base.add(4) as *mut u32) = total as u32;
    *(base.add(8) as *mut u64) = kind as u64;
    base.add(16)
}

/// The content kind of a heap cell (see `lin_cell_alloc`).
pub unsafe fn lin_cell_kind(cell: *mut u8) -> u8 {
    *(cell.sub(16).add(8) as *const u64) as u8
}

#[no_mangle]
pub unsafe extern "C" fn lin_cell_retain(cell: *mut u8) {
    if !cell.is_null() {
        // A shared (module-global) closure's env and a thread-local closure can hold the same `var`
        // cell, so in the shared runtime the cell count is atomic.
        #[cfg(feature = "shared-rc")]
        std::sync::atomic::AtomicU32::from_ptr(cell.sub(16) as *mut u32).fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(feature = "shared-rc"))]
        {
            *(cell.sub(16) as *mut u32) += 1;
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn lin_cell_release(cell: *mut u8) {
    if cell.is_null() {
        return;
    }
    let base = cell.sub(16);
    let rc = base as *mut u32;
    #[cfg(feature = "shared-rc")]
    let last = std::sync::atomic::AtomicU32::from_ptr(rc).fetch_sub(1, std::sync::atomic::Ordering::AcqRel) == 1;
    #[cfg(not(feature = "shared-rc"))]
    let last = {
        *rc -= 1;
        *rc == 0
    };
    if last {
        let kind = *(base.add(8) as *const u64) as u8;
        // A scalar cell (kind 0) may be narrower than a word: read the value only when it owns one.
        if kind != crate::transfer::CAP_NONE {
            crate::transfer::release_word(kind, *(cell as *const u64));
        }
        let total = *(base.add(4) as *const u32) as usize;
        let layout = std::alloc::Layout::from_size_align_unchecked(total, 8);
        std::alloc::dealloc(base, layout);
    }
}

/// Release a closure struct.
///
/// Closure layout (56 bytes, all fields written by codegen `alloc_closure` and its callers):
///   offset  0: u32  refcount
///   offset  4: u32  signature id of the typed entry (0 = none)
///   offset  8: ptr  fn_ptr   (LLVM function pointer)
///   offset 16: ptr  env_ptr  (heap env struct, or null for non-capturing)
///   offset 24: u64  env_size (byte-size of a separately allocated env; 0 when env_ptr is null or the
///                   env lives in the same allocation, immediately after the 56-byte header)
///   offset 32: ptr  default_descriptor (static global, or null; never freed here)
///   offset 40: ptr  capture_descriptor (static global, or null; never freed here)
///   offset 48: ptr  typed_fn `(env, T...) -> R`, valid when the signature id is non-zero
///
/// The env struct is `{ u64 size, cap0, cap1, ... }` — captures at byte offset `8 + i*8`.
/// The capture descriptor (PERFORMANCE.md § Closure captures) is `{ u32 count, u8 kinds[count] }`: when non-null, the
/// closure OWNS one reference per owning capture, so each is released here before the env is
/// freed (mirroring `lin_array_release`/`lin_object_release` recursive element release). A null
/// capture descriptor means there are no owning captures (a capture-less closure); a partial
/// application always carries one, because it owns the arguments it was given.
/// Both descriptors are static read-only globals and are never freed.
#[no_mangle]
pub unsafe extern "C" fn lin_closure_release(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    let rc_ptr = ptr as *mut u32;
    debug_assert!(*rc_ptr > 0 || *rc_ptr >= crate::string::IMMORTAL_RC, "lin_closure_release: refcount underflow (double free)");
    crate::string::rc_dec_then!(rc_ptr, {
        // Read env_ptr (offset 16), env_size (offset 24), capture descriptor (offset 40).
        let env_ptr = *(ptr.add(16) as *const *mut u8);
        let env_size = *(ptr.add(24) as *const u64);
        let cap_desc = *(ptr.add(40) as *const *const u8);
        // Release owning captures (the env owns one ref per owning capture). Each capture word
        // lives at env offset 8 + i*8; the descriptor's kind byte says how to release it.
        if !env_ptr.is_null() && !cap_desc.is_null() {
            release_captures(env_ptr, cap_desc);
        }
        // A closure built with its env in the same allocation points `env_ptr` just past the 56-byte
        // header and records `env_size == 0` (a separate env always records its non-zero size, so an
        // env that merely sits next to the closure is never mistaken for an inline one); the env's own offset-0 word holds the env byte size, so
        // the one block is `56 + env bytes`. Otherwise the env is a separate allocation.
        let mut total = 56usize;
        if !env_ptr.is_null() {
            if env_size == 0 && env_ptr == ptr.add(56) {
                total += *(env_ptr as *const u64) as usize;
            } else if env_size > 0 {
                let env_layout = std::alloc::Layout::from_size_align_unchecked(env_size as usize, 8);
                std::alloc::dealloc(env_ptr, env_layout);
            }
        }
        // Both descriptors (offsets 32, 40) are static globals and are not freed.
        let cls_layout = std::alloc::Layout::from_size_align_unchecked(total, 8);
        std::alloc::dealloc(ptr, cls_layout);
    });
}

/// Release each owning capture in `env_ptr` per the capture descriptor `{u32 count, u8 kinds[]}`.
/// Kind codes mirror `lin_ir::ir::CaptureRelease::code()`:
///   0 None (scalar / borrowed var-cell pointer — skip), 1 Str, 2 Array, 3 Object,
///   4 Closure, 5 Tagged (boxed TaggedVal*).
pub(crate) unsafe fn release_captures(env_ptr: *mut u8, cap_desc: *const u8) {
    let count = crate::transfer::capture_count(cap_desc);
    let kinds = cap_desc.add(std::mem::size_of::<u32>());
    for i in 0..count {
        let word = *(env_ptr.add(8 + i * 8) as *const *mut u8);
        match *kinds.add(i) {
            1 => crate::string::lin_string_release(word as *mut crate::string::LinString),
            2 => crate::array::lin_array_release(word as *mut crate::array::LinArray),
            // CAP_OBJECT (3): after Phase 3, open objects are LinMap-backed; release via lin_map_release.
            3 => crate::map::lin_map_release(word as *mut crate::map::LinMap),
            4 => lin_closure_release(word),
            5 => crate::tagged::lin_tagged_release(word),
            // 7 Sealed: a captured sealed scalar record (packed struct). Release via its self-sized
            // release (reads the byte size from the struct's offset-4 header); NEVER lin_object_release
            // (that would walk the struct as a LinObject — heap-buffer-overflow, ASan-caught).
            7 => crate::sealed::lin_sealed_release_self(word),
            // 8 SumNode: a captured `S | Null` (raw nullable `*SumNode`, PERFORMANCE.md § Nullable sums) — null-safe.
            8 => crate::sumnode::lin_sumnode_release_self(word),
            // >= CAP_CELL_BASE: the env's reference on a shared captured-`var` cell (the cell's own
            // content kind, not this byte, decides how its value is dropped).
            k if k >= crate::transfer::CAP_CELL_BASE => lin_cell_release(word),
            // 6 Move: a captured Stream the closure owns one reference to. A thread copy of the env
            // retains its own reference (nothing is stolen from this slot), so this always releases.
            6 => crate::tagged::lin_tagged_release(word),
            _ => {} // 0: scalar or borrowed cell pointer — nothing to release
        }
    }
}

/// Reference counting operations for heap-allocated Lin values.

/// Atomic init-flag: 0=unchecked, 1=checked.
static RC_COUNT_CHECKED: AtomicBool = AtomicBool::new(false);

/// Out-of-line half of an inline retain for a count at or above `SHARED_FLAG`: atomic for a shared
/// value, inert for an immortal one.
#[cfg(feature = "shared-rc")]
#[no_mangle]
pub unsafe extern "C" fn lin_rc_shared_retain(ptr: *mut u32) {
    crate::string::rc_retain_raw(ptr);
}

/// `lin_rc_retain` for runtime callers: the same effect without the call, the lazy-init check once
/// it has run, or the statistics store unless `LIN_RC_COUNT` is on.
#[inline(always)]
pub(crate) unsafe fn rc_retain_inline(ptr: *mut u32) {
    if !RC_COUNT_CHECKED.load(Ordering::Relaxed) || RC_COUNT_ENABLED.load(Ordering::Relaxed) {
        return lin_rc_retain(ptr);
    }
    if !ptr.is_null() {
        crate::string::rc_inc!(ptr);
    }
}

/// Copy the pointers at `from` to `to` up to the first null one, taking a reference to each.
/// Returns how many were copied.
#[inline]
pub(crate) unsafe fn retain_run(from: *const *mut u8, to: *mut *mut u8, len: usize) -> usize {
    let mut done = 0;
    while done < len {
        let ptr = *from.add(done);
        if ptr.is_null() {
            break;
        }
        crate::string::rc_inc!(ptr as *mut u32);
        *to.add(done) = ptr;
        done += 1;
    }
    if !RC_COUNT_CHECKED.load(Ordering::Relaxed) {
        RC_COUNT_CHECKED.store(true, Ordering::Relaxed);
        ensure_rc_count_init();
    }
    if RC_COUNT_ENABLED.load(Ordering::Relaxed) {
        RC_RETAIN_COUNT.fetch_add(done as u64, Ordering::Relaxed);
    }
    done
}

#[no_mangle]
pub extern "C" fn lin_rc_retain(ptr: *mut u32) {
    // Lazy init: check env var exactly once.
    if !RC_COUNT_CHECKED.load(Ordering::Relaxed) {
        RC_COUNT_CHECKED.store(true, Ordering::Relaxed);
        ensure_rc_count_init();
    }
    if !ptr.is_null() {
        unsafe {
            // Immortal (interned) string literals carry a saturated refcount (>= IMMORTAL_RC).
            // Strings reach this path via the codegen `Retain` instruction for `Type::Str`, so a
            // retain of an interned literal must be a no-op to keep its refcount from climbing past
            // u32::MAX. Arrays/objects/closures (the other users of this offset-0 refcount) can
            // never reach 2^31 live owners, so the guard never affects them. Mirror of the
            // sentinel guard in lin_string_release.
            crate::string::rc_inc!(ptr);
        }
    }
    if RC_COUNT_ENABLED.load(Ordering::Relaxed) {
        RC_RETAIN_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

#[no_mangle]
pub extern "C" fn lin_rc_release(ptr: *mut u32, size: usize, align: usize) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        // Immortal (frozen / interned) objects carry a saturated refcount (>= IMMORTAL_RC) and must
        // be inert to RC — `lin_rc_retain` and `lin_sealed_release` both skip them. This path
        // (Type::Array/Object/Closure release) did NOT, so a `frozen()` graph whose records/arrays
        // are released here got decremented out of the immortal range and eventually freed while
        // still referenced → use-after-free (silent heap corruption: e.g. freezing RAPTOR's
        // tripsByRoute Trip graph zeroed the scan). Mirror the retain/sealed-release guard.
        crate::string::rc_dec_then!(ptr, {
            let layout = std::alloc::Layout::from_size_align_unchecked(size, align);
            std::alloc::dealloc(ptr as *mut u8, layout);
        });
    }
}

/// Cold path called by the codegen inline-retain path when `LIN_RC_COUNT=1` to tally a retain.
/// The inline code emits the actual inc/dec, then calls this only for the counter bookkeeping.
#[no_mangle]
pub extern "C" fn lin_rc_retain_count_cold() {
    RC_RETAIN_COUNT.fetch_add(1, Ordering::Relaxed);
}

/// Cold dealloc path: free a raw allocation of `size` bytes, align 8. Called by the inline release
/// after the refcount has already been decremented to zero in the emitted LLVM IR. The IMMORTAL
/// guard fires in the inline path before the dec, so this is only reached for genuinely live heap
/// allocations. Not null-safe (callers must null-check before the inline dec).
#[no_mangle]
pub unsafe extern "C" fn lin_alloc_free(ptr: *mut u8, size: usize) {
    let layout = std::alloc::Layout::from_size_align_unchecked(size, 8);
    std::alloc::dealloc(ptr, layout);
}

#[cfg(test)]
mod closure_layout_tests {
    /// Mirror of the closure struct codegen builds (`Codegen::CLOSURE_SIZE`); a drift here means the
    /// release/clone paths and generated code disagree about the layout.
    #[repr(C)]
    struct Closure {
        rc: u32,
        sig: u32,
        fn_ptr: *const u8,
        env_ptr: *const u8,
        env_size: u64,
        default_desc: *const u8,
        capture_desc: *const u8,
        typed_fn: *const u8,
    }

    #[test]
    fn closure_field_offsets_match_codegen() {
        assert_eq!(std::mem::offset_of!(Closure, rc), 0);
        assert_eq!(std::mem::offset_of!(Closure, sig), 4);
        assert_eq!(std::mem::offset_of!(Closure, fn_ptr), 8);
        assert_eq!(std::mem::offset_of!(Closure, env_ptr), 16);
        assert_eq!(std::mem::offset_of!(Closure, env_size), 24);
        assert_eq!(std::mem::offset_of!(Closure, default_desc), 32);
        assert_eq!(std::mem::offset_of!(Closure, capture_desc), 40);
        assert_eq!(std::mem::offset_of!(Closure, typed_fn), 48);
        assert_eq!(std::mem::size_of::<Closure>(), 56);
    }
}

/// Roots of the values module-level `val`s hold for the whole program. The compiler may fold a `val`
/// that is only read through the value it was initialised with out of existence; recording the value
/// here keeps it reachable until exit, so a leak checker does not report a program-lifetime value.
static GLOBAL_ROOTS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

#[no_mangle]
pub extern "C" fn lin_global_root(ptr: *const u8) {
    if ptr.is_null() {
        return;
    }
    GLOBAL_ROOTS.lock().unwrap_or_else(|e| e.into_inner()).push(ptr as usize);
}
