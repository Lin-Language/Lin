//! The threads `async` runs its thunks on. Each running thunk has a thread of its own: a task is
//! never queued behind another, so tasks that wait for tasks cannot deadlock. A thread that has
//! finished its thunk parks and takes the next one, which costs a wake-up instead of a thread.

use crate::async_rt::{publish, SharedPromise};
use std::sync::Arc;

type Task = Box<dyn FnOnce() -> Result<*mut u8, String> + Send>;

/// Run `task` and settle `promise` with its outcome, on a thread of its own. The leak-count runtime
/// starts a thread per task and returns its handle for `await` to join, as the number of parked
/// threads depends on timing and each holds allocations.
#[cfg(feature = "leak-count")]
pub(crate) fn run(promise: Arc<SharedPromise>, task: Task) -> Option<std::thread::JoinHandle<()>> {
    Some(std::thread::spawn(move || {
        let _guard = crate::stack_guard::guard_thread();
        publish(&promise, task())
    }))
}

#[cfg(not(feature = "leak-count"))]
pub(crate) fn run(promise: Arc<SharedPromise>, task: Task) -> Option<std::thread::JoinHandle<()>> {
    cache::run(promise, task);
    None
}

#[cfg(not(feature = "leak-count"))]
mod cache {
    use super::*;
    use std::sync::{Condvar, Mutex};

    struct Job {
        promise: Arc<SharedPromise>,
        task: Task,
        /// The caller's signal mask, which the thread takes on as a new thread would inherit it.
        signals: SignalMask,
    }

    #[derive(Default)]
    struct Slot {
        job: Mutex<Option<Job>>,
        ready: Condvar,
    }

    static IDLE: Mutex<Vec<Arc<Slot>>> = Mutex::new(Vec::new());
    /// Threads kept parked; a thread finishing beyond this exits.
    const MAX_IDLE: usize = 64;

    pub(super) fn run(promise: Arc<SharedPromise>, task: Task) {
        let job = Job { promise, task, signals: SignalMask::current() };
        let parked = IDLE.lock().unwrap().pop();
        match parked {
            Some(slot) => {
                *slot.job.lock().unwrap() = Some(job);
                slot.ready.notify_one();
            }
            None => {
                std::thread::spawn(move || worker(job));
            }
        }
    }

    fn worker(mut job: Job) {
        let _guard = crate::stack_guard::guard_thread();
        let slot = Arc::new(Slot::default());
        loop {
            let Job { promise, task, signals } = job;
            signals.set();
            let outcome = task();
            // Until its next job the thread takes no signal: one meant for a `waitSignal` stays pending.
            SignalMask::all().set();
            // A fault can leave the lists a compound `is` pattern was still collecting.
            #[cfg(unix)]
            unsafe {
                crate::decode::settle_deferred(false);
            }
            // Park before publishing, so that whoever awaits this task finds the thread free.
            let parked = {
                let mut idle = IDLE.lock().unwrap();
                let room = idle.len() < MAX_IDLE;
                if room {
                    idle.push(Arc::clone(&slot));
                }
                room
            };
            publish(&promise, outcome);
            drop(promise);
            if !parked {
                return;
            }
            let next = slot.job.lock().unwrap();
            job = slot.ready.wait_while(next, |job| job.is_none()).unwrap().take().expect("woken with a job");
        }
    }

    #[derive(Clone, Copy)]
    struct SignalMask {
        #[cfg(unix)]
        set: libc::sigset_t,
    }

    impl SignalMask {
        #[cfg(unix)]
        fn current() -> Self {
            unsafe {
                let mut set = std::mem::zeroed();
                libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut set);
                SignalMask { set }
            }
        }

        #[cfg(unix)]
        fn all() -> Self {
            unsafe {
                let mut set = std::mem::zeroed();
                libc::sigfillset(&mut set);
                SignalMask { set }
            }
        }

        #[cfg(unix)]
        fn set(&self) {
            unsafe {
                libc::pthread_sigmask(libc::SIG_SETMASK, &self.set, std::ptr::null_mut());
            }
        }

        #[cfg(not(unix))]
        fn current() -> Self {
            SignalMask {}
        }

        #[cfg(not(unix))]
        fn all() -> Self {
            SignalMask {}
        }

        #[cfg(not(unix))]
        fn set(&self) {}
    }
}

#[cfg(all(test, unix, not(feature = "leak-count")))]
mod tests {
    use super::*;
    use crate::async_rt::PromiseState;
    use std::sync::{Condvar, Mutex};

    fn on_cached_thread(f: impl FnOnce() + Send + 'static) {
        let promise = Arc::new((Mutex::new(PromiseState::Pending(false)), Condvar::new()));
        run(
            Arc::clone(&promise),
            Box::new(move || {
                f();
                Ok(std::ptr::null_mut())
            }),
        );
        let state = promise.0.lock().unwrap();
        crate::async_rt::wait_pending(&promise.1, state, None);
    }

    fn blocked(sig: i32) -> bool {
        unsafe {
            let mut now = std::mem::zeroed();
            libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut now);
            libc::sigismember(&now, sig) == 1
        }
    }

    #[test]
    fn a_reused_thread_has_the_signal_mask_of_its_caller() {
        for _ in 0..50 {
            on_cached_thread(|| unsafe {
                assert!(!blocked(libc::SIGUSR2), "the previous task's mask survived");
                let mut set = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGUSR2);
                libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
            });
        }
    }
}
