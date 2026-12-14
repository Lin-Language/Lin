//! Runtime library for compiled Lin programs.
//! Provides memory management, string operations, array operations, and I/O
//! that are linked into every compiled binary.

#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
#[global_allocator]
static GLOBAL: FastMiMalloc = FastMiMalloc;

/// `mimalloc::MiMalloc` always routes through the `*_aligned` entry points, which cost ~25
/// extra instructions per call over `mi_malloc`/`mi_zalloc`. Every Lin heap object needs at most
/// 8-byte alignment (mimalloc's natural minimum), so take the plain entry points for that case
/// and the aligned ones only for the rare over-aligned layout.
#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
struct FastMiMalloc;

#[cfg(all(feature = "mimalloc-allocator", not(feature = "leak-count")))]
unsafe impl std::alloc::GlobalAlloc for FastMiMalloc {
    #[inline]
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        if bump::on() { return bump::alloc(l.size(), l.align()); }
        if l.align() <= 8 {
            libmimalloc_sys::mi_malloc(l.size()) as *mut u8
        } else {
            libmimalloc_sys::mi_malloc_aligned(l.size(), l.align()) as *mut u8
        }
    }
    #[inline]
    unsafe fn alloc_zeroed(&self, l: std::alloc::Layout) -> *mut u8 {
        if bump::on() { let p = bump::alloc(l.size(), l.align()); std::ptr::write_bytes(p, 0, l.size()); return p; }
        if l.align() <= 8 {
            libmimalloc_sys::mi_zalloc(l.size()) as *mut u8
        } else {
            libmimalloc_sys::mi_zalloc_aligned(l.size(), l.align()) as *mut u8
        }
    }
    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, _l: std::alloc::Layout) {
        if bump::on() { bump::free(p, _l.size(), _l.align()); return; }
        libmimalloc_sys::mi_free(p as *mut std::ffi::c_void)
    }
    #[inline]
    unsafe fn realloc(&self, p: *mut u8, l: std::alloc::Layout, new_size: usize) -> *mut u8 {
        if bump::on() {
            let n = bump::alloc(new_size, l.align());
            std::ptr::copy_nonoverlapping(p, n, l.size().min(new_size));
            bump::free(p, l.size(), l.align());
            return n;
        }
        if l.align() <= 8 {
            libmimalloc_sys::mi_realloc(p as *mut std::ffi::c_void, new_size) as *mut u8
        } else {
            libmimalloc_sys::mi_realloc_aligned(p as *mut std::ffi::c_void, new_size, l.align()) as *mut u8
        }
    }
}

pub mod bump {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
    static MODE: AtomicU8 = AtomicU8::new(0);
    static TOTAL: AtomicUsize = AtomicUsize::new(0);
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    static mut CURV: (usize, usize) = (0, 0);
    static mut FREE: [usize; 65] = [0; 65];
    static RECYCLE: AtomicU8 = AtomicU8::new(0);
    #[inline]
    pub fn recycle() -> bool { RECYCLE.load(Ordering::Relaxed) == 1 }
    #[inline]
    pub unsafe fn free(p: *mut u8, size: usize, align: usize) {
        if !recycle() || align > 16 || size > 1024 || size == 0 { return; }
        let cls = (size + 15) >> 4;
        *(p as *mut usize) = FREE[cls]; FREE[cls] = p as usize;
    }
    const CHUNK: usize = 1 << 28;
    #[inline]
    pub fn on() -> bool {
        match MODE.load(Ordering::Relaxed) { 1 => false, 2 => true, _ => init() }
    }
    #[cold]
    fn init() -> bool {
        let v = unsafe { libc::getenv(b"LIN_BUMP\0".as_ptr() as *const _) };
        let on = !v.is_null();
        if on && unsafe { *v as u8 } == b'2' { RECYCLE.store(1, Ordering::Relaxed); }
        if on { unsafe { libc::atexit(report); } }
        MODE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
        on
    }
    extern "C" fn report() {
        let t = TOTAL.load(Ordering::Relaxed);
        let c = COUNT.load(Ordering::Relaxed);
        let mut buf = [0u8; 96];
        let s = format_into(&mut buf, t, c);
        unsafe { libc::write(2, s.as_ptr() as *const _, s.len()); }
    }
    fn format_into(buf: &mut [u8; 96], t: usize, c: usize) -> &[u8] {
        use std::io::Write;
        let mut cur = std::io::Cursor::new(&mut buf[..]);
        let _ = write!(cur, "BUMP bytes={t} allocs={c}\n");
        let n = cur.position() as usize;
        &buf[..n]
    }
    pub unsafe fn alloc(size: usize, align: usize) -> *mut u8 {
        let size = size.max(1);
        if recycle() && align <= 16 && size <= 1024 {
            let cls = (size + 15) >> 4;
            let h = FREE[cls]; if h != 0 { FREE[cls] = *(h as *const usize); } let hit = h;
            if hit != 0 { return hit as *mut u8; }
            return bump_alloc(cls << 4, 16);
        }
        bump_alloc(size, align)
    }
    unsafe fn bump_alloc(size: usize, align: usize) -> *mut u8 {
        {
            let (mut p, mut end) = CURV;
            let a = align.max(8);
            let mut q = (p + a - 1) & !(a - 1);
            if q + size > end {
                let n = CHUNK.max(size + a);
                let m = libc::mmap(std::ptr::null_mut(), n, libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE, -1, 0);
                if m == libc::MAP_FAILED { libc::abort(); }
                p = m as usize; end = p + n;
                q = (p + a - 1) & !(a - 1);
            }
            CURV = (q + size, end);
            q as *mut u8
        }
    }
}

#[cfg(feature = "leak-count")]
pub mod leak_count;
#[cfg(feature = "leak-count")]
#[global_allocator]
static GLOBAL: leak_count::CountingAlloc = leak_count::CountingAlloc;

pub mod array;
pub mod async_rt;
pub mod decode;
pub mod entry_once;
pub mod env;
pub mod fault;
pub mod ffi;
pub mod frozen;
pub mod fs;
pub mod http;
pub mod io;
pub mod jq;
pub mod json;
pub mod map;
pub mod math;
pub mod memory;
pub mod net;
pub mod number;
pub mod path;
pub mod shared;
pub mod process;
pub mod sealed;
pub mod sumnode;
pub mod server;
pub mod signal;
pub mod stream;
pub mod string;
pub mod tagged;
pub mod template;
pub mod time;
pub mod transfer;
pub mod tty;
pub mod bignum;
pub mod crypto;
pub mod decimal;
pub mod os;
pub mod random;
pub mod regex;
pub mod repr_verify;
pub mod url;
pub mod yaml;
