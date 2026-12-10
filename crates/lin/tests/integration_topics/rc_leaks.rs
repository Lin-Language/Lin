//! Refcount, leak-count, and ASan regression tests.

#[allow(unused_imports)]
use super::*;

#[test]
fn test_emitter_send_of_unsealed_envelope_does_not_leak_per_call() {
    // `send` builds an unsealed `{ kind, value }` envelope; `message` boxes it for the runtime and the
    // 16-byte box shell (borrowing the map) must be freed after the call.
    assert_no_per_call_leak(|n| format!(r#"import {{ emitter, send, drain, stop }} from "std/event"
import {{ range, for }} from "std/iter"

val sink = emitter((x: Int32, sum: Int32): Int32 => sum + x, 0, 0)
range(0, {n}).for(i => send(sink, i))
val total: Int32 | Error = drain(sink, 0)
stop(sink)
"#), "emitter_send");
}
