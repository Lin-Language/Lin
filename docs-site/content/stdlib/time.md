# std/time

std/time — instants, timing, and timestamp formatting (Unix milliseconds, UTC).

The canonical value is a Unix timestamp in milliseconds (UTC), held as an Int64. `now` reads the
wall clock; for measuring durations prefer `startTimer`/`elapsed`, which use a monotonic clock
unaffected by wall-clock adjustments. toIso/fromIso convert to and from ISO 8601; format/parse use
strftime-style patterns.

For calendar work — `Date`/`DateTime` records, field extraction, day/month/year arithmetic,
durations and ISO parsing — use `std/datetime`, which models the calendar as immutable records and
bridges back to these timestamps with `toTimestamp`/`fromTimestamp`.

```lin
import { now, sleep, toIso, fromIso, format, parse, startTimer, elapsed } from "std/time"
```

## Reference

#### `now`

```lin
val now = (): Int64
```

The current wall-clock time as a Unix timestamp in milliseconds (UTC).

**Example:**

```lin
now()   // e.g. 1716825600000
```

#### `sleep`

```lin
val sleep = (ms: Int64): Null
```

Block the current thread for `ms` milliseconds.
- **`ms`** — how long to sleep, in milliseconds.

#### `sleepMicros`

```lin
val sleepMicros = (us: Int64): Null
```

Block the current thread for `us` microseconds (finer-grained than `sleep`).
- **`us`** — how long to sleep, in microseconds.

#### `startTimer`

```lin
val startTimer = (): Int64
```

Start a monotonic timer and return its opaque handle. Pair with `elapsed`; use this rather than
`now` for measuring durations, as it is unaffected by wall-clock adjustments.
- **Returns** a timer handle to pass to `elapsed`.

**Example:**

```lin
val t = startTimer()   // ...work... print("took ${elapsed(t)}ms")
```

#### `elapsed`

```lin
val elapsed = (timer: Int64): Int64
```

Read the time elapsed since a timer was started.
- **`timer`** — a handle from `startTimer`.
- **Returns** the elapsed time in milliseconds.

#### `toIso`

```lin
val toIso = (ms: Int64): String
```

Render a Unix-millisecond timestamp as an ISO 8601 UTC string.
- **`ms`** — the timestamp in Unix milliseconds.
- **Returns** the ISO 8601 representation.

**Example:**

```lin
toIso(0)   // "1970-01-01T00:00:00.000Z"
```

#### `format`

```lin
val format = (ms: Int64, pattern: String): String
```

Render a Unix-millisecond timestamp (UTC) with a strftime-style pattern.
- **`ms`** — the timestamp in Unix milliseconds.
- **`pattern`** — a strftime-style format string (e.g. "%Y-%m-%d").
- **Returns** the formatted string.

**Example:**

```lin
format(now(), "%Y-%m-%d")   // "2025-05-27"
```

#### `fromIso`

```lin
val fromIso = (s: String): Int64 | Error
```

Parse an ISO 8601 date/datetime string to a Unix-millisecond timestamp.
- **`s`** — the ISO 8601 string to parse.
- **Returns** the timestamp in Unix milliseconds, or an Error if `s` is not valid ISO 8601.

**Example:**

```lin
fromIso("2024-01-15T10:30:00Z")   // 1705313400000
```

#### `parse`

```lin
val parse = (s: String, pattern: String): Int64 | Error
```

Parse a date string against a strftime-style pattern to a Unix-millisecond timestamp (UTC).
- **`s`** — the string to parse.
- **`pattern`** — the strftime-style format the string is expected to match.
- **Returns** the timestamp in Unix milliseconds, or an Error if `s` does not match `pattern`.

**Example:**

```lin
parse("2024-01-15", "%Y-%m-%d")   // 1705276800000
```
