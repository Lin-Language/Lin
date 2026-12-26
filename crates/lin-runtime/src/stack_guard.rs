//! Says so when a thread runs off the end of its stack, which otherwise ends the process with a bare
//! segmentation fault. The fault itself stands: the handler writes a message and steps aside.
//!
//! Nothing is taken over from anyone: a signal that already has a handler (a sanitiser's, a foreign
//! library's) keeps it, and so does a thread with a signal stack of its own.

#[cfg(all(any(target_os = "linux", target_os = "macos"), not(feature = "lsan-roots")))]
mod imp {
    use std::cell::Cell;

    const MESSAGE: &[u8] =
        b"Runtime error: stack overflow: the calls are nested too deeply, often a function that calls itself without end\n";
    /// How far below a stack a frame larger than its guard page may first touch.
    const REACH: usize = 64 * 1024;
    const SIGNAL_STACK: usize = 64 * 1024;
    const FAULTS: [libc::c_int; 2] = [libc::SIGSEGV, libc::SIGBUS];

    thread_local! {
        /// The addresses a fault of this thread's stack running out has, from and to.
        static GUARD: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    }

    unsafe extern "C" fn on_fault(signal: libc::c_int, info: *mut libc::siginfo_t, _context: *mut libc::c_void) {
        // A positive code is a fault of this thread; anything else was sent, and has no address.
        let faulted = (*info).si_code > 0;
        if faulted {
            let address = (*info).si_addr() as usize;
            let (from, to) = GUARD.get();
            if address >= from && address < to {
                libc::write(libc::STDERR_FILENO, MESSAGE.as_ptr().cast(), MESSAGE.len());
            }
        }
        // With the default action back, returning repeats the faulting access, which ends the process.
        libc::signal(signal, libc::SIG_DFL);
        if !faulted {
            libc::raise(signal);
        }
    }

    /// Take the fault signals that nobody else handles.
    fn install() -> bool {
        let mut installed = false;
        for signal in FAULTS {
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, std::ptr::null(), &mut old) != 0 || old.sa_sigaction != libc::SIG_DFL {
                    continue;
                }
                let mut new: libc::sigaction = std::mem::zeroed();
                new.sa_sigaction = on_fault as *const () as usize;
                new.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                libc::sigemptyset(&mut new.sa_mask);
                installed |= libc::sigaction(signal, &new, std::ptr::null_mut()) == 0;
            }
        }
        installed
    }

    fn page() -> usize {
        unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as usize
    }

    /// The window around the low end of the calling thread's stack.
    fn window(low: usize, guard: usize) -> (usize, usize) {
        (low.saturating_sub(guard.max(REACH)), low.saturating_add(guard.max(page())))
    }

    #[cfg(target_os = "linux")]
    fn thread_window() -> Option<(usize, usize)> {
        unsafe {
            let mut attr: libc::pthread_attr_t = std::mem::zeroed();
            if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
                return None;
            }
            let (mut low, mut size, mut guard) = (std::ptr::null_mut(), 0, 0);
            let found = libc::pthread_attr_getstack(&attr, &mut low, &mut size) == 0;
            libc::pthread_attr_getguardsize(&attr, &mut guard);
            libc::pthread_attr_destroy(&mut attr);
            found.then(|| window(low as usize, guard))
        }
    }

    /// The main thread's stack ends where the kernel put the program's name, and grows down as far
    /// as the limit. Asking the C library reads `/proc/self/maps`, which costs every start-up.
    #[cfg(target_os = "linux")]
    fn main_window() -> Option<(usize, usize)> {
        unsafe {
            let name = libc::getauxval(libc::AT_EXECFN) as *const libc::c_char;
            let mut limit: libc::rlimit = std::mem::zeroed();
            if name.is_null() || libc::getrlimit(libc::RLIMIT_STACK, &mut limit) != 0 || limit.rlim_cur == libc::RLIM_INFINITY {
                return None;
            }
            let top = (name as usize + libc::strlen(name)).next_multiple_of(page());
            Some(window(top.checked_sub(limit.rlim_cur as usize)?, 0))
        }
    }

    #[cfg(target_os = "macos")]
    fn thread_window() -> Option<(usize, usize)> {
        unsafe {
            let me = libc::pthread_self();
            let top = libc::pthread_get_stackaddr_np(me) as usize;
            Some(window(top.checked_sub(libc::pthread_get_stacksize_np(me))?, 0))
        }
    }

    #[cfg(target_os = "macos")]
    fn main_window() -> Option<(usize, usize)> {
        thread_window()
    }

    /// The signal stack the handler runs on, the thread's own stack being full by then.
    pub(crate) struct ThreadGuard(*mut libc::c_void);

    fn guard(window: Option<(usize, usize)>) -> ThreadGuard {
        let none = ThreadGuard(std::ptr::null_mut());
        let Some(window) = window else { return none };
        unsafe {
            let mut old: libc::stack_t = std::mem::zeroed();
            if libc::sigaltstack(std::ptr::null(), &mut old) != 0 || old.ss_flags & libc::SS_DISABLE == 0 {
                return none;
            }
            let memory = libc::mmap(
                std::ptr::null_mut(),
                SIGNAL_STACK,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            );
            if memory == libc::MAP_FAILED {
                return none;
            }
            let stack = libc::stack_t { ss_sp: memory, ss_flags: 0, ss_size: SIGNAL_STACK };
            if libc::sigaltstack(&stack, std::ptr::null_mut()) != 0 {
                libc::munmap(memory, SIGNAL_STACK);
                return none;
            }
            GUARD.set(window);
            ThreadGuard(memory)
        }
    }

    static INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    pub(crate) fn guard_main_thread() {
        if install() {
            INSTALLED.store(true, std::sync::atomic::Ordering::Release);
            // The main thread's signal stack lasts as long as the process.
            std::mem::forget(guard(main_window()));
        }
    }

    /// For the first line of a thread the runtime starts: keep the result for the thread's life.
    #[must_use]
    pub(crate) fn guard_thread() -> ThreadGuard {
        if !INSTALLED.load(std::sync::atomic::Ordering::Acquire) {
            return ThreadGuard(std::ptr::null_mut());
        }
        guard(thread_window())
    }

    impl Drop for ThreadGuard {
        fn drop(&mut self) {
            if self.0.is_null() {
                return;
            }
            unsafe {
                let off = libc::stack_t { ss_sp: std::ptr::null_mut(), ss_flags: libc::SS_DISABLE, ss_size: SIGNAL_STACK };
                libc::sigaltstack(&off, std::ptr::null_mut());
                libc::munmap(self.0, SIGNAL_STACK);
            }
            GUARD.set((0, 0));
        }
    }
}

#[cfg(not(all(any(target_os = "linux", target_os = "macos"), not(feature = "lsan-roots"))))]
mod imp {
    pub(crate) struct ThreadGuard;

    pub(crate) fn guard_main_thread() {}

    #[must_use]
    pub(crate) fn guard_thread() -> ThreadGuard {
        ThreadGuard
    }
}

pub(crate) use imp::{guard_main_thread, guard_thread};
