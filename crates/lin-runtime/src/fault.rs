//! Fault isolation at the async thread boundary (spec §24.2.2).
//!
//! Every runtime fault (array OOB, division by zero, non-exhaustive match, explicit
//! `lin_panic`, null-spread) historically called `std::process::exit(1)` — uncatchable,
//! which is correct for the top-level program (spec §20.1) but wrong inside an `async`
//! thunk, where the fault must be *caught at the thread boundary* and surfaced as an
//! `Error` value at `await`.
//!
//! Mechanism: a thread-local "async boundary depth". A spawned thunk runs inside
//! `with_async_boundary`, which bumps the depth and wraps the call in
//! `std::panic::catch_unwind`. While depth > 0, a fault `panic!`s (unwinds to the
//! boundary, where it becomes an `Error`); while depth == 0 (the main thread, outside
//! any async), a fault keeps the old `process::exit(1)` behaviour.
//!
//! Unwinding crosses the LLVM/Rust boundary: a fault panics in a Rust `lin_*` frame and
//! unwinds back through the compiled Lin frames to the `catch_unwind` on the worker
//! thread. For that to be sound the compiled frames must NOT be marked `nounwind` when
//! the program uses async — codegen drops the attribute in that case (see
//! `Codegen::module_uses_async`).

use std::cell::Cell;

thread_local! {
    /// How many async boundaries are active on this thread. Faults unwind (instead of
    /// `process::exit`) iff this is > 0.
    static ASYNC_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// True if the current thread is executing inside an async boundary.
#[inline]
pub fn in_async_boundary() -> bool {
    ASYNC_DEPTH.with(|d| d.get() > 0)
}

/// The payload carried by a fault panic so the boundary can rebuild an `Error` value.
pub struct FaultPanic {
    pub message: String,
}

/// `in_async_boundary` for generated code: non-zero when a fault raised now would be caught rather than
/// end the process.
#[no_mangle]
pub extern "C" fn lin_fault_catchable() -> u8 {
    in_async_boundary() as u8
}

/// Raise a runtime fault. Inside an async boundary this `panic!`s (caught at the boundary
/// and turned into an `Error`); otherwise it prints to stderr and exits the process — the
/// historical, uncatchable top-level behaviour (spec §20.1).
///
/// `-> !` is a lie inside a boundary (we unwind rather than diverge to exit), but every
/// caller treats it as diverging, which a panic also does, so it is sound.
#[cold]
#[inline(never)]
pub fn runtime_fault(message: &str) -> ! {
    if in_async_boundary() {
        // Unwind to the boundary's catch_unwind. The payload lets the boundary rebuild a
        // structured Error; the string is also what `panic!`'s default hook would show.
        std::panic::panic_any(FaultPanic { message: message.to_string() });
    } else {
        eprintln!("{}", message);
        std::process::exit(1);
    }
}

/// Raise a runtime fault located at `loc`, a static `path:line:col` `LinString` (null when the site has
/// no tracked location). The location is part of the message, so a fault caught at an async boundary
/// keeps it in the resulting `Error`.
#[cold]
#[inline(never)]
pub unsafe fn runtime_fault_at(loc: *const crate::string::LinString, message: &str) -> ! {
    if loc.is_null() {
        runtime_fault(message)
    } else {
        let bytes = std::slice::from_raw_parts((*loc).data.as_ptr(), (*loc).len as usize);
        runtime_fault(&format!("{}: {}", String::from_utf8_lossy(bytes), message))
    }
}

/// Fault for a checked conversion, whose `site` is the target type's name and then, after a NUL, its
/// location; `message` is given the name. Code in the runtime passes the name alone, or nothing.
#[cold]
#[inline(never)]
pub unsafe fn runtime_fault_named(site: *const crate::string::LinString, message: impl FnOnce(&str) -> String) -> ! {
    let site = if site.is_null() { "the expected type" } else { (*site).as_str() };
    match site.rsplit_once('\0') {
        Some((name, "")) => runtime_fault(&message(name)),
        Some((name, loc)) => runtime_fault(&format!("{loc}: {}", message(name))),
        None => runtime_fault(&message(site)),
    }
}

/// `catch_unwind` for every site that intercepts a runtime fault. A fault that unwinds out of a
/// once-guarded definition's initialiser (begun inside `f`) leaves it Running forever, so such
/// definitions are poisoned and their waiters woken. Use this instead of a bare
/// `std::panic::catch_unwind` anywhere in the runtime that catches generated-code unwinds.
#[inline]
pub fn catch_fault<F, R>(f: F) -> std::thread::Result<R>
where
    F: FnOnce() -> R,
{
    let inits_before = crate::entry_once::running_depth();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    if result.is_err() {
        crate::entry_once::poison_from(inits_before);
        crate::copy_memo::reset();
        crate::deep::reset();
    }
    result
}

/// Run `f` inside an async boundary, catching any runtime fault it raises.
///
/// Returns `Ok(value)` on normal completion or `Err(message)` if a fault unwound to here.
/// The depth is restored even if `f` panics (the guard's Drop runs during unwind).
pub fn with_async_boundary<F, R>(f: F) -> Result<R, String>
where
    F: FnOnce() -> R,
{
    struct DepthGuard;
    impl DepthGuard {
        fn enter() -> Self {
            ASYNC_DEPTH.with(|d| d.set(d.get() + 1));
            DepthGuard
        }
    }
    impl Drop for DepthGuard {
        fn drop(&mut self) {
            ASYNC_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }

    // Suppress the default panic hook's backtrace spam for *fault* panics while still
    // letting genuine bugs print. We only quiet our own FaultPanic payload.
    let result = catch_fault(|| {
        let _guard = DepthGuard::enter();
        f()
    });

    match result {
        Ok(v) => Ok(v),
        Err(payload) => {
            let msg = if let Some(fp) = payload.downcast_ref::<FaultPanic>() {
                fp.message.clone()
            } else if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "runtime error".to_string()
            };
            Err(msg)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fault_outside_boundary_flag_is_false() {
        assert!(!in_async_boundary());
    }

    #[test]
    fn boundary_catches_fault_as_error() {
        install_quiet_fault_hook();
        let r: Result<i32, String> = with_async_boundary(|| {
            assert!(in_async_boundary());
            runtime_fault("boom");
        });
        assert_eq!(r, Err("boom".to_string()));
        // Depth restored after the boundary.
        assert!(!in_async_boundary());
    }

    #[test]
    fn boundary_returns_value_on_success() {
        let r = with_async_boundary(|| 7);
        assert_eq!(r, Ok(7));
        assert!(!in_async_boundary());
    }

    #[test]
    fn nested_boundaries_restore_depth() {
        install_quiet_fault_hook();
        let outer: Result<Result<i32, String>, String> = with_async_boundary(|| {
            assert!(in_async_boundary());
            let inner = with_async_boundary(|| -> i32 { runtime_fault("inner") });
            // Still inside the outer boundary after the inner one unwound+caught.
            assert!(in_async_boundary());
            inner
        });
        assert_eq!(outer, Ok(Err("inner".to_string())));
        assert!(!in_async_boundary());
    }
}

/// Install a panic hook that stays silent for `FaultPanic` (which is caught and turned into
/// an `Error`) but defers to the default hook for any other panic (genuine runtime bug).
/// Idempotent; called lazily the first time a boundary is set up.
pub fn install_quiet_fault_hook() {
    use std::sync::Once;
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if info.payload().is::<FaultPanic>() {
                // Caught at the boundary and surfaced as an Error — no stderr noise.
                return;
            }
            default(info);
        }));
    });
}

/// `LIN_VERIFY_STATIC_IS` builds call this when an `is` test decided from the static union type
/// disagrees with the structural probe of the same value.
#[no_mangle]
pub extern "C" fn lin_verify_static_is_failed() -> ! {
    eprintln!("LIN_VERIFY_STATIC_IS: a statically decided `is` test disagrees with the structural probe");
    std::process::abort();
}

/// `LIN_VERIFY_ARRAY_FORM` builds call this when an in-bounds read of an `S[]` over a sum type finds
/// an element that is not a packed node of `S`. `code & 15`: 0 null array, 1 not a tagged array, 2 slot
/// is not a sum node, 3 null node, 4 node of another sum. `code & 16`: the compiler had proved the
/// array holds only packed nodes (`lin_ir::array_form`) and would not have checked: that is a
/// compiler bug, and the program aborts. Any other miss is expected (the read then takes the general
/// path) and is only recorded, in the file `LIN_VERIFY_ARRAY_FORM_LOG` names, for surveying.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_verify_array_form_failed(code: i32, arr: *const crate::array::LinArray, idx: i64) {
    use std::io::Write;
    let trusted = code & 16 != 0;
    let log = std::env::var_os("LIN_VERIFY_ARRAY_FORM_LOG");
    if !trusted && log.is_none() {
        return;
    }
    let what = ["null array", "not a tagged array", "slot is not a sum node", "null node", "node of another sum"];
    let (elem_tag, slot_tag, len) = if arr.is_null() {
        (0u8, 0u8, 0u64)
    } else {
        let et = (*arr).elem_tag;
        let st = if et == 0xFF && (idx as u64) < (*arr).len { (*(*arr).data.add(idx as usize)).tag } else { 0 };
        (et, st, (*arr).len)
    };
    let exe = crate::io::process_args().into_iter().next().unwrap_or_default();
    let line = format!(
        "LIN_VERIFY_ARRAY_FORM: {}{} (code {code}) elem_tag={elem_tag:#x} slot_tag={slot_tag} idx={idx} len={len} exe={exe}",
        if trusted { "TRUSTED READ MISSED: " } else { "" },
        what.get((code & 15) as usize).copied().unwrap_or("?")
    );
    if let Some(path) = log {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }
    if trusted {
        eprintln!("{line}");
        std::process::abort();
    }
}

/// A module-level array read before the statement that defines it has run.
#[no_mangle]
pub extern "C-unwind" fn lin_array_read_before_init() -> ! {
    runtime_fault("Runtime error: a module-level array was read before its definition ran")
}
