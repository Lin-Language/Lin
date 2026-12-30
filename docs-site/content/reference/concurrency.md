# Concurrency Reference

Import concurrency primitives from `std/async`:

```lin
import {
  async, await, parallel, race, timeout, retry,
  worker, message, request, close,
  threadPool, poolAsync,
  shared, get, set, withLock, frozen
} from "std/async"
```

## `Promise<T>`

An opaque runtime type representing a value of type `T` being computed on another OS thread.

`T` must be a **transferable** type: JSON-compatible values. The opaque types `Function` and `Iterator` are not transferable; `Worker`, `ThreadPool` and `Promise` handles are shared across threads (atomically reference-counted).

## `async(thunk)`

Spawns the thunk on a new OS thread, returns a `Promise<T>` immediately:

```lin
val p = async(() => compute())
```

The thunk must be `() => T` (zero arguments). Thunks may not capture `var` bindings (compile-time error), and must return a transferable (JSON-shaped) value — returning a `Function` or `Iterator` is a compile-time error.

A thunk also may not reach shared mutable module state, directly or through the functions it calls (in its own module or in another): using a module-level `var`, or a module-level `val` holding an array, record or map that something in the program mutates, is a compile-time error ("this function runs on another thread but uses module-level `val g` ... which every thread shares, but the program mutates `g`"). A module-level aggregate that no element or field write, `push` or other in-place mutator ever reaches, anywhere in the program, may be read from any thread. Module-level scalars, strings, functions, `Shared<T>` values and `frozen(...)` values are always fine. Use `frozen(...)` for data that is written while it is built and read-only afterwards, a `Shared<T>` for state threads update, or bind the value to a local `val` and capture that. The rule covers `async`, `parallel`, `retry`, `poolAsync` and `worker` handlers alike.

## `await(promise)`

Blocks the current thread until the promise resolves, returning `T | Error`:

```lin
val result = await(p)   // T | Error
match result
  is Error => print("failed")
  else     => print("got ${result}")
```

A fault (runtime error) inside the thunk is caught at the thread boundary and surfaces as an `Error` value at `await`, so the result type is always `T | Error`.

A caught fault does not release the values that the unwound frames owned: they leak for the rest of the program (bounded per fault, and nothing is corrupted). This matters only for long-running programs that catch many faults.

**You must handle the `Error` case.** Assigning an awaited result straight to a binding of the bare value type is a compile-time error — the type checker enforces it (spec §32.2.2):

```lin
val n: Int32 = await(p)   // compile error: Int32 | Error is not assignable to Int32
```

To await several computations at once, use [`parallel`](#parallelthunks) (collect a whole array of results) or `await` each `Promise<T>` handle in turn.

> The `T | Error` union is attached at `await` rather than at `async` (the promise handle in flight is opaque; only `await` materialises a result that can fault). `Promise<T>` is a first-class opaque type that does not widen to `AnyVal`, so the checker enforces "handle the `Error`" **and** catches "forgot to `await`" (passing a `Promise<T>` where its resolved value is expected is a type error). See ADR-030.

## `parallel(thunks)`

Runs all thunks concurrently and returns results in input order:

```lin
val [users, posts] = parallel([
  () => fetchUsers(),
  () => fetchPosts()
])
```

Same var-capture restriction as `async`.

## `race(promises)`

Resolves with the first promise to complete:

```lin
val fastest = race([mirror1Promise, mirror2Promise])
val data = await(fastest)
```

## `timeout(promise, ms)`

Resolves with the original value if completed within `ms` milliseconds, otherwise resolves to `Null`:

```lin
val result = await(timeout(longOp, 5000))
match result
  is Null  => print("timed out")
  is Error => print("failed")
  else     => print("got ${result}")
```

## `retry(thunk, n)`

Runs the thunk up to `n` times, returning the first non-Error result:

```lin
val data = await(retry(() => unstableNetwork(), 3))
```

## `Worker`

A long-lived OS thread processing messages sequentially. `Worker` (like `ThreadPool`) is a nominal opaque type exported by `std/async`; it does not convert to `AnyVal`, so annotate handles as `Worker<Msg, Reply>` / `ThreadPool`. `Worker` carries the handler's message type `Msg` and reply type `Reply` (checked nominally and invariantly); `request(w, msg)` requires a `Msg` and returns `Reply | Error`. A bare `Worker` without arguments is a compile error.

### `worker(handler, onClose)`

Create a worker:

```lin
val w = worker(
  (msg: String) => "echo: ${msg}",
  () => null
)
```

`Msg` and `Reply` are inferred from the handler's annotated parameter (above), or from an annotated binding, so the handler can stay a bare lambda:

```lin
val counter: Worker<Int32, Int32> = worker(n => n + 1, () => null)
```

With neither annotation (`val w = worker(n => n + 1, () => null)`) the message type cannot be inferred and the `worker(...)` call is a compile error that suggests one of the two forms.

### `request(worker, msg)`

Send a message, wait for the reply:

```lin
val reply = request(w, "hello")
// or: val reply = w.request("hello")
```

### `message(worker, msg)`

Fire-and-forget — enqueues without waiting:

```lin
message(w, "background task")
```

### `close(worker)`

Waits for in-progress message to finish, calls `onClose`, terminates the thread:

```lin
close(w)
```

Workers may close over `var` bindings (safe because messages are processed one at a time). A handler may not use a module-level `var` or a module-level aggregate the program mutates (see `async` above): that state is a program global, not a capture, so it is not copied to the worker.

## `ThreadPool`

### `threadPool(n)`

Create a pool of `n` threads:

```lin
val pool = threadPool(8)
```

### `poolAsync(pool, thunk)`

Submit a thunk to the pool, returning a `Promise`:

```lin
val p = poolAsync(pool, () => work())
// or, with dot application:
val p2 = pool.poolAsync(() => work())
val result = await(p)
```

For high-fan-out work, submit many thunks and await each promise:

```lin
import { push } from "std/array"
import { range, for } from "std/iter"

val promises = []
range(0, 100).for(i => push(promises, pool.poolAsync(() => work(i))))
```

## Shared state

`std/async` provides opt-in shared mutable state for cases where threads must coordinate.

### `shared(v)`, `get(s)`, `set(s, v)`, `withLock(s, f)`

`shared(v)` boxes a value into a `Shared` cell. `get` snapshots the value out, `set` copies a new value in, and `withLock` mutates it in place under a write lock:

```lin
import { shared, withLock, get } from "std/async"
import { parallel } from "std/async"
import { push } from "std/array"

val box = shared([])
parallel([
  () => withLock(box, a => push(a, 1)),
  () => withLock(box, a => push(a, 1))
])
val final = get(box)
```

Only the four accessors (`get`, `set`, `withLock`, plus `shared` to create one) may operate on a `Shared` value — using a non-accessor operation (indexing, `push`, …) on it is a compile-time type error.

### `frozen(v)`

`frozen(v)` deep-freezes a transferable graph into an immortal, immutable value that any thread can read by reference with no copies and no locks:

```lin
import { frozen } from "std/async"

val table = frozen([10, 20, 30, 40])
// read table[i] from any thread, lock-free
```

A frozen value is read-only, and every thread uses the same value. Writing to it is a compile error where the compiler can see that it is frozen, and otherwise a runtime fault, except into a number or `Boolean` field of a typed record, into a `Boolean[]` and into an `Int`-keyed map, where the write is performed. A copy (`[...list]`, `{ ...value }`, `deepClone`) can be written.

## Transferability rules

A value is transferable if it is:
- A JSON-compatible value: `String`, `Boolean`, `Null`, any numeric, `T[]` of transferable `T`, or an object with transferable values.
- A `Function` that closes over no `var` bindings.

Non-transferable: `Function` with `var` captures and `Iterator`. `Worker`, `ThreadPool` and `Promise` handles are shared rather than copied.
