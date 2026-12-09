//! Once-initialisation of a module's top-level definitions (ADR-120, #298): an entry module's that a
//! dependency imports back, and every imported module's `val`s/`var`s. A definition may be reached
//! first by `main` or by another thread through an importer; it must run exactly once. A thread that
//! re-enters it while it runs is reading the definition during its own initialisation, which is a
//! runtime fault; any other thread waits until it is done.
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
}

static STATES: Mutex<Option<HashMap<u64, State>>> = Mutex::new(None);
static CHANGED: Condvar = Condvar::new();

/// 1: the caller must run the definition (then call `lin_entry_end`). 0: it is already done, or
/// another thread finished it while we waited. 2: this very thread is already running it, i.e. the
/// definition reads itself while being initialised (the generated code raises a runtime fault).
#[no_mangle]
pub extern "C" fn lin_entry_begin(id: u64) -> i32 {
    let me = std::thread::current().id();
    let mut g = STATES.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let map = g.get_or_insert_with(HashMap::new);
        match map.get(&id) {
            None => {
                map.insert(id, State::Running(me));
                return 1;
            }
            Some(State::Done) => return 0,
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
    CHANGED.notify_all();
}
