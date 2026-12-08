# std/async

std/async — concurrency primitives: async/await, workers, thread pools, and shared state.

```lin
import { async, await, parallel, race, timeout, retry } from "std/async"
import { worker, message, request, close } from "std/async"
import { threadPool, poolAsync } from "std/async"
import { shared, get, set, withLock, frozen } from "std/async"
```

`async(thunk)` runs a zero-argument thunk on a background thread and returns a `Promise`;
`await(p)` blocks for the result as `T | Error`. A fault in the thunk surfaces as the `Error`
arm, which you must handle — assigning the result straight to the bare value type is a
compile-time error. An async thunk may not capture `var` bindings. Workers, being
single-threaded, may close over `var`.

`worker(handler, onClose)` spawns a long-lived background thread for request/reply messaging;
`threadPool(n)` bounds concurrency to `n` in-flight thunks. `shared`/`get`/`set`/`withLock`
give opt-in shared mutable state safe across threads; `frozen` deep-freezes a value into
lock-free read-only state any thread can share without copying.

## Reference

#### `ThreadPool`

```lin
type ThreadPool = opaque
```

A bounded pool of worker threads, from `threadPool`. An opaque, nominal handle (it does not widen
to `AnyVal`). The handle is atomically reference-counted, so it can be shared with other threads.

#### `Worker`

```lin
type Worker<Msg, Reply> = opaque
```

A long-lived worker thread with thread-confined state, from `worker`. An opaque, nominal handle:
the only operations are `request`, `message` and `close`, and it does not widen to `AnyVal`.

#### `async`

```lin
val async = <T>(f: () => T): Promise<T>
```

`async` runs thunk `f` concurrently and returns an opaque `Promise<T>` handle; resolve it with
`await`. The value materialises only at the await site, where any fault is injected as an
`Error`. Example:

```lin
val p = async(() => expensiveComputation())   // ... do other work ...
match await(p) is Error => print("failed") else => print("${await(p)}")
```

#### `await`

```lin
val await = <T>(p: Promise<T>): T | Error
```

Resolve a promise to its value.
- **`p`** — the `Promise<T>` handle to await.
- **Returns** the resolved value, or an `Error` if the thunk faulted. The `T | Error` union must be
  handled (e.g. `match … is Error => … else => …`); assigning it to a bare binding that ignores
  the Error arm is a compile-time error.

#### `parallel`

```lin
val parallel = (tasks: AnyVal): AnyVal[]
```

Run a list of thunks (or already-spawned promises) concurrently and collect their results in order.
- **`tasks`** — an array of zero-argument thunks (`(() => T)[]`) or already-spawned `Promise<T>` values
              (or a mix: the runtime dispatches on each element's tag at runtime). Typed `AnyVal`
              because the element type is a genuinely heterogeneous thunk-or-promise union the
              type system can't express, and each element may yield a different result type. The
              argument is an Array (not a bare Function), so it is unaffected by the Function→AnyVal
              rejection rule; this is the documented dynamic-escape case, not a smuggled function.
- **Returns** a `AnyVal[]` of the results, one per task, in input order.

**Example:**

```lin
val [a, b, c] = parallel([() => fetchUsers(), () => fetchPosts(), () => fetchComments()])
```

#### `race`

```lin
val race = <T>(promises: Promise<T>[]): Promise<T>
```

Return a promise that resolves to the first of `promises` to settle.
- **`promises`** — an array of `Promise` handles.
- **Returns** an opaque `Promise` handle for the first settled result; resolve with `await`.

**Example:**

```lin
val fastest = await(race([async(() => fetchFrom("a")), async(() => fetchFrom("b"))]))
```

#### `timeout`

```lin
val timeout = <T>(p: Promise<T>, ms: Int32): Promise<T>
```

Return a promise that fails with a timeout `Error` if `p` does not settle within `ms`.
- **`p`** — the promise handle to bound.
- **`ms`** — the timeout in milliseconds.
- **Returns** an opaque `Promise` handle; awaiting it yields `p`'s value or a timeout `Error`.

**Example:**

```lin
match await(timeout(longOp, 5000)) is Null => print("timed out") is Error => print("failed") else => print("ok")
```

#### `retry`

```lin
val retry = <T>(f: () => T, times: Int32): Promise<T>
```

Retry a faulting thunk up to `times` attempts.
- **`f`** — a zero-argument thunk `() => T`.
- **`times`** — the maximum number of attempts.
- **Returns** an opaque `Promise` handle; awaiting it yields the first success, or the last `Error`.

**Example:**

```lin
val data = await(retry(() => unstableFetch(), 3))
```

#### `threadPool`

```lin
val threadPool = (size: Int32): ThreadPool
```

Create a fixed-size pool of worker threads.
- **`size`** — the number of worker threads in the pool.
- **Returns** an opaque pool handle for `poolAsync`.

#### `poolAsync`

```lin
val poolAsync = <T>(pool: ThreadPool, f: () => T): Promise<T>
```

Submit thunk `f` to a thread pool for execution. A pool bounds concurrency: at most `n` thunks
run at once, and excess work queues until a worker frees up. Designed for the dot-call form
`pool.poolAsync(thunk)`.
- **`pool`** — a `ThreadPool` from `threadPool`.
- **`f`** — a zero-argument thunk `() => T`.
- **Returns** an opaque `Promise` handle for the result; resolve with `await`.

**Example:**

```lin
val pool = threadPool(8)
```

**Example:**

```lin
val result = await(pool.poolAsync(() => heavyWork()))
```

#### `worker`

```lin
val worker = <Msg, Reply>(handler: (Msg) => Reply, onClose: () => Null): Worker<Msg, Reply>
```

Spawn a long-lived worker thread that owns thread-confined state.
- **`handler`** — the per-message handler run on the worker thread; receives a message and returns a reply.
- **`onClose`** — a zero-argument cleanup callback run when the worker shuts down.
- **Returns** an opaque worker handle for `request`/`message`/`close`. Workers may close over `var`
  bindings; being single-threaded, they have no races.

**Example:**

```lin
val w = worker((msg: String) => "echo: ${msg}", () => null)
```

**Example:**

```lin
val reply = request(w, "hello")   // "echo: hello"
```

**Example:**

```lin
message(w, "fire-and-forget")
```

**Example:**

```lin
close(w)
```

#### `request`

```lin
val request = <Msg, Reply>(w: Worker<Msg, Reply>, msg: Msg): Reply | Error
```

Send `msg` to a worker and block until it replies. This is synchronous and gives backpressure.
- **`w`** — a worker handle from `worker`.
- **`msg`** — the message payload.
- **Returns** the worker's reply (or an `Error` injected at the worker boundary on a handler fault).

#### `message`

```lin
val message = <Msg, Reply>(w: Worker<Msg, Reply>, msg: Msg): Null
```

Send `msg` to a worker, fire-and-forget: enqueue it and return immediately, with no reply.
- **`w`** — a worker handle from `worker`.
- **`msg`** — the message payload.

#### `close`

```lin
val close = <Msg, Reply>(w: Worker<Msg, Reply>): Null
```

Shut a worker down (drain in-flight work, run its `onClose`, join the thread).
- **`w`** — the worker handle to close.

#### `shared`

```lin
val shared = <T>(v: T): Shared<T>
```

Box a value into opt-in shared mutable state.
- **`v`** — the value to share; a private copy is boxed.
- **Returns** a `Shared<T>` handle that remembers its payload type `T`. Only the accessors below
  operate on it; any other operation (push, indexing, and so on) on a `Shared` value is a
  compile-time type error. A `Shared` box does not auto-unwrap to its inner value — read it
  with `get` or `withLock`.

#### `get`

```lin
val get = <T>(s: Shared<T>): T
```

Snapshot the current value out of a `Shared` cell under the lock.
- **`s`** — the `Shared<T>` handle.
- **Returns** a copy of the shared value, typed as `T`.

#### `set`

```lin
val set = <T>(s: Shared<T>, v: T): Null
```

Copy a new value into a `Shared` cell under the write lock.
- **`s`** — the `Shared<T>` handle.
- **`v`** — the new value to store; must match the payload type `T`.

#### `withLock`

```lin
val withLock = <T, R>(s: Shared<T>, f: (T) => R): R
```

Mutate a `Shared` cell in place under the write lock.
- **`s`** — the `Shared<T>` handle.
- **`f`** — a function that receives the held value `T` while the lock is held and returns `R`.
- **Returns** whatever `f` returned (`R`).

**Example:**

```lin
val counter = shared(0)
```

**Example:**

```lin
counter.withLock(n => n + 1)   // atomic increment
```

**Example:**

```lin
val current = get(counter)     // snapshot copy; set(counter, 100) replaces it
```

#### `frozen`

```lin
val frozen = <T>(v: T): T
```

Deep-freeze a transferable graph into opt-in shared read-only state.
- **`v`** — the value graph to freeze.
- **Returns** an immutable, lock-free-readable value that any thread can share without copying.
  A frozen value is read-only; readers use the plain type.

**Example:**

```lin
val config = frozen({ "retries": 3, "timeout": 5000 })
```
