//! Stacks a walk over a deeply nested value continues on. The switch stays on the calling thread, so
//! thread-local state is the same on both stacks.

use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

/// The usable size of a side stack.
const SIZE: usize = 32 << 20;

/// Left unmapped below a side stack, so that running off its end faults.
const GUARD: usize = 64 << 10;

/// A mapped stack, unmapped when dropped.
pub(crate) struct SideStack(*mut u8);

impl SideStack {
    pub(crate) fn mapped() -> SideStack {
        unsafe {
            let base = libc::mmap(
                std::ptr::null_mut(),
                GUARD + SIZE,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE,
                -1,
                0,
            );
            if base != libc::MAP_FAILED {
                let stack = SideStack(base as *mut u8);
                let usable = stack.0.add(GUARD) as *mut libc::c_void;
                if libc::mprotect(usable, SIZE, libc::PROT_READ | libc::PROT_WRITE) == 0 {
                    return stack;
                }
            }
        }
        crate::fault::runtime_fault("Runtime error: out of memory for the stack to walk a deeply nested value")
    }

    /// The lowest usable address.
    pub(crate) fn bottom(&self) -> usize {
        self.0 as usize + GUARD
    }

    /// Call `f` with this stack as the stack. A panic in `f` carries on from the caller's.
    pub(crate) unsafe fn run<F: FnOnce() -> R, R>(&self, f: F) -> R {
        let mut call: Call<F, R> = Call {
            f: Some(f),
            result: None,
            #[cfg(feature = "lsan-roots")]
            from: (std::ptr::null(), 0),
        };
        #[cfg(feature = "lsan-roots")]
        let mut fake = std::ptr::null_mut();
        #[cfg(feature = "lsan-roots")]
        __sanitizer_start_switch_fiber(&mut fake, self.0.add(GUARD), SIZE);
        switch(self.0.add(GUARD + SIZE), enter::<F, R>, &mut call as *mut Call<F, R> as *mut u8);
        #[cfg(feature = "lsan-roots")]
        __sanitizer_finish_switch_fiber(fake, std::ptr::null_mut(), std::ptr::null_mut());
        match call.result.expect("the side stack returned without a result") {
            Ok(result) => result,
            Err(panic) => resume_unwind(panic),
        }
    }
}

impl Drop for SideStack {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.0 as *mut libc::c_void, GUARD + SIZE) };
    }
}

struct Call<F, R> {
    f: Option<F>,
    result: Option<std::thread::Result<R>>,
    /// The bounds of the stack switched from, as AddressSanitizer gave them.
    #[cfg(feature = "lsan-roots")]
    from: (*const u8, usize),
}

/// The first frame on a side stack. No unwinding leaves it.
unsafe extern "C-unwind" fn enter<F: FnOnce() -> R, R>(call: *mut u8) {
    let call = &mut *(call as *mut Call<F, R>);
    #[cfg(feature = "lsan-roots")]
    __sanitizer_finish_switch_fiber(std::ptr::null_mut(), &mut call.from.0, &mut call.from.1);
    if let Some(f) = call.f.take() {
        call.result = Some(catch_unwind(AssertUnwindSafe(f)));
    }
    #[cfg(feature = "lsan-roots")]
    __sanitizer_start_switch_fiber(std::ptr::null_mut(), call.from.0, call.from.1);
}

#[cfg(feature = "lsan-roots")]
extern "C" {
    fn __sanitizer_start_switch_fiber(fake_stack_save: *mut *mut libc::c_void, bottom: *const u8, size: usize);
    fn __sanitizer_finish_switch_fiber(fake_stack_save: *mut libc::c_void, bottom_old: *mut *const u8, size_old: *mut usize);
}

#[cfg(target_arch = "x86_64")]
unsafe fn switch(top: *mut u8, entry: unsafe extern "C-unwind" fn(*mut u8), data: *mut u8) {
    std::arch::asm!(
        "mov r12, rsp",
        "mov rsp, {top}",
        "call {entry}",
        "mov rsp, r12",
        top = in(reg) top,
        entry = in(reg) entry,
        in("rdi") data,
        out("r12") _,
        clobber_abi("C"),
    );
}

#[cfg(target_arch = "aarch64")]
unsafe fn switch(top: *mut u8, entry: unsafe extern "C-unwind" fn(*mut u8), data: *mut u8) {
    std::arch::asm!(
        "mov x20, sp",
        "mov sp, {top}",
        "blr {entry}",
        "mov sp, x20",
        top = in(reg) top,
        entry = in(reg) entry,
        in("x0") data,
        out("x20") _,
        clobber_abi("C"),
    );
}
