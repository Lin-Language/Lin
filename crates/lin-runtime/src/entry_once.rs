//! Once-initialisation of a module's top-level definitions (ADR-120, #298): an entry module's that a
//! dependency imports back, and every imported module's `val`s/`var`s. A definition may be reached
//! first by `main` or by another thread through an importer; it must run exactly once. A thread that
//! re-enters it while it runs is reading the definition during its own initialisation, which is a
//! runtime fault; any other thread waits until it is done. If the initialiser faults and the fault
//! unwinds to an async boundary, the definition is poisoned (`poison_from`) and every reader faults.
//!
//! The generated init function is `if done_flag { return }; r = lin_entry_begin(id); if r == 2 {
//! fault }; if r == 0 { return }; <definition>; done_flag = true; lin_entry_end(id)`. The flag is
//! stored with release and loaded with acquire ordering; only the slow path takes the lock.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex};
use std::thread::ThreadId;

enum State {
    Running(ThreadId),
    Done,
    /// The initialiser faulted (unwound to an async boundary) before finishing; the value never
    /// exists, so every later read faults.
    Poisoned,
}

thread_local! {
    /// Definitions this thread has begun and not yet finished, innermost last. An async boundary that
    /// catches a fault poisons the ones begun inside it.
    static RUNNING: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// How many definitions this thread is initialising (recorded at an async boundary's entry).
pub fn running_depth() -> usize {
    RUNNING.with(|r| r.borrow().len())
}

/// A fault unwound out of the initialisers this thread began after `depth`: mark each definition
/// poisoned and wake every thread waiting on it, so they fault instead of waiting forever.
pub fn poison_from(depth: usize) {
    let ids: Vec<u64> = RUNNING.with(|r| {
        let mut r = r.borrow_mut();
        if r.len() > depth { r.split_off(depth) } else { Vec::new() }
    });
    if ids.is_empty() {
        return;
    }
    let mut g = STATES.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    for id in ids {
        map.insert(id, State::Poisoned);
    }
    CHANGED.notify_all();
}

static STATES: Mutex<Option<HashMap<u64, State>>> = Mutex::new(None);
static CHANGED: Condvar = Condvar::new();

/// 1: the caller must run the definition (then call `lin_entry_end`). 0: it is already done, or
/// another thread finished it while we waited. 2: this very thread is already running it, i.e. the
/// definition reads itself while being initialised. 3: its initialiser faulted. The generated code
/// raises a runtime fault for 2 and 3.
#[no_mangle]
pub extern "C" fn lin_entry_begin(id: u64) -> i32 {
    let me = std::thread::current().id();
    let mut g = STATES.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let map = g.get_or_insert_with(HashMap::new);
        match map.get(&id) {
            None => {
                map.insert(id, State::Running(me));
                RUNNING.with(|r| r.borrow_mut().push(id));
                return 1;
            }
            Some(State::Done) => return 0,
            Some(State::Poisoned) => return 3,
            Some(State::Running(t)) if *t == me => return 2,
            Some(State::Running(_)) => {
                g = CHANGED.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

#[no_mangle]
pub extern "C" fn lin_entry_end(id: u64) {
    let mut g = STATES.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(HashMap::new).insert(id, State::Done);
    RUNNING.with(|r| r.borrow_mut().retain(|&i| i != id));
    CHANGED.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    #[test]
    fn exactly_one_thread_runs_a_definition() {
        let id = 0xE000_0000_0000_0001;
        let runs = Arc::new(AtomicU32::new(0));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let runs = runs.clone();
                std::thread::spawn(move || {
                    if lin_entry_begin(id) == 1 {
                        runs.fetch_add(1, Ordering::SeqCst);
                        lin_entry_end(id);
                    }
                    assert_eq!(lin_entry_begin(id), 0);
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn re_entry_on_the_running_thread_is_reported() {
        let id = 0xE000_0000_0000_0002;
        assert_eq!(lin_entry_begin(id), 1);
        assert_eq!(lin_entry_begin(id), 2);
        lin_entry_end(id);
    }

    #[test]
    fn poisoning_wakes_waiters_and_later_readers() {
        let id = 0xE000_0000_0000_0003;
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let initialiser = std::thread::spawn(move || {
            let depth = running_depth();
            assert_eq!(lin_entry_begin(id), 1);
            tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            poison_from(depth);
        });
        rx.recv().unwrap();
        assert_eq!(lin_entry_begin(id), 3);
        initialiser.join().unwrap();
        assert_eq!(lin_entry_begin(id), 3);
    }
}
