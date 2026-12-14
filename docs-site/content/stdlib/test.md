# std/test

std/test — a lightweight test framework. Tests are plain Lin values — no magic, no macros.

```lin
import { suite, test, run, expect } from "std/test"
```

A test body returns an array of assertions (`Assertion[]`) — even a single assertion is written
`[ expect(...).toBe(...) ]`. The array requirement is type-enforced, which is what guarantees
every assertion is actually evaluated. Build tests with `test(name, () => [...])`, group them
with `suite(name, tests)`, then run them: `run` prints a summary and `exit(1)`s if any test
fails (the CI default), while `report` returns the failure count instead of exiting — the
building block for guaranteed afterAll teardown.

Assertions begin with `expect(value)` and chain a matcher: `.toBe(expected)` (deep equality),
`.toBeNull()`, `.toSatisfy(pred)`, `.toSucceed()` / `.toFail()` / `.toFailWith(msg)` (shape
checks on `{ "type": "success" | "failure" }` values).

Lifecycle without keywords: a module-scope `val` above the suite is "beforeAll" (test bodies run
eagerly as the suite array is built); statements after `report(suite)` are "afterAll";
`withFixture(setup, teardown, name, body)` is per-test "beforeEach/afterEach" with dependency
injection — compose it via partial application, e.g. `val withDb = withFixture(openDb, closeDb,)`.
Mocking is the test-only `replace <name> = <expr>` statement (see the Testing tutorial),
permitted only in a `*.test.lin`.

`report` always prints one `##LINTEST## {"event":"summary","passed":N,"failed":M}` record, whatever
the reporter mode, so `lin test` can fail a file that ran zero tests.

Three environment variables (all set by `lin test`, none meant to be set by hand):
- `LIN_TEST_JSON` — emit one `##LINTEST## ` NDJSON record per test result instead of the
  human-readable summary (`lin test --reporter json`).
- `LIN_TEST_ONLY` — newline-separated set of test names to run; every other test is skipped
  without evaluating its body (`lin test --filter-test`).
- `LIN_TEST_TRACE` — print a `##LINTEST## {"event":"start",…}` marker before each test body.
  Test bodies run eagerly and nothing is printed until the suite finishes, so this marker is
  what lets `lin test` name the test that was running when a hanging binary hit its timeout
  and was killed.

Each test body runs inside a fault boundary: a runtime fault (array index out of bounds, division
by zero, ...) fails only that test, reported as `runtime fault: <message>`, and the rest still run.

## Reference

#### `Pass`

```lin
type Pass = { "type": "pass" }
```

A passing assertion.

#### `Fail`

```lin
type Fail = { "type": "fail", "message": String, "expected": AnyVal, "actual": AnyVal }
```

A failing assertion: a `message`, plus the raw `expected`/`actual` pair for comparison matchers. A
matcher with no pair to show (a custom matcher, `toSatisfy`) sets both to `null`; the reporter
treats `null` the same as absent. The pair is `AnyVal` because it holds whatever values the test compared.

#### `Assertion`

```lin
type Assertion = Pass | Fail
```

The result of a single matcher: a `Pass` or a `Fail`. A custom matcher takes an `Asserter` and
returns an `Assertion`. Test bodies are typed `() => Assertion[]`: an array is required (containers
are invariant in their element type, so the body must produce an `Assertion[]` literal or value),
written as `[ expect(...).toBe(...), ... ]`.

#### `Asserter`

```lin
type Asserter<T> = { "value": T }
```

The value under test, wrapped by `expect` for a matcher to inspect. `T` is the type of the value, so a matcher
that compares against another value (`toBe`) checks the two have the same type.

#### `TestPass`

```lin
type TestPass = { "type": "pass", "name": String, "ms": Int64 }
```

A test that passed: its name and elapsed milliseconds.

#### `TestFail`

```lin
type TestFail = { "type": "fail", "name": String, "failures": Assertion[], "ms": Int64 }
```

A test that failed: its name, the failing assertions, and elapsed milliseconds.

#### `TestSkip`

```lin
type TestSkip = { "type": "skip", "name": String }
```

A test skipped by `--filter-test`; it counts as neither pass nor fail.

#### `TestResult`

```lin
type TestResult = TestPass | TestFail | TestSkip
```

The outcome of one `test`, as grouped by `suite` and printed by `report`.

#### `expect`

```lin
val expect = <T>(value: T): Asserter<T>
```

Begin an assertion by wrapping `value` in an asserter for a matcher to inspect.
- **`value`** — the value under test.
- **Returns** an asserter `{ "value": value }`; chain a matcher via dot-syntax, e.g.
  `expect(x).toBe(42)`.

#### `toBe`

```lin
val toBe = <T>(asserter: Asserter<T>, expected: T): Assertion
```

Assert the asserter's value equals `expected` (structural `==`).
- **`asserter`** — the asserter from `expect`.
- **`expected`** — the value it should equal; it must have the type of the value under test.
- **Returns** a passing assertion, or a failing one carrying the expected/actual pair.

**Example:**

```lin
expect(1 + 2).toBe(3)
```

**Example:**

```lin
expect("hi".toUpper()).toBe("HI")
```

#### `toBeNull`

```lin
val toBeNull = <T>(asserter: Asserter<T>): Assertion
```

Assert the asserter's value is `null`.
- **`asserter`** — the asserter from `expect`.
- **Returns** a passing assertion, or a failing one carrying the actual value.

#### `toSatisfy`

```lin
val toSatisfy = <T>(asserter: Asserter<T>, pred: (T) => Boolean): Assertion
```

Assert the asserter's value satisfies a predicate.
- **`asserter`** — the asserter from `expect`.
- **`pred`** — a `(T) => Boolean` predicate the value must satisfy.
- **Returns** a passing assertion if `pred(value)` is true, otherwise a failing one.

#### `toSucceed`

```lin
val toSucceed = <T>(asserter: Asserter<T>): Assertion
```

Assert the asserter's value is a success result (`{ "type": "success" }`).
- **`asserter`** — the asserter from `expect`.
- **Returns** a passing assertion if it is a success, otherwise a failing one.

#### `toFail`

```lin
val toFail = <T>(asserter: Asserter<T>): Assertion
```

Assert the asserter's value is a failure result (`{ "type": "failure" }`).
- **`asserter`** — the asserter from `expect`.
- **Returns** a passing assertion if it is a failure, otherwise a failing one.

#### `toFailWith`

```lin
val toFailWith = <T>(asserter: Asserter<T>, message: String): Assertion
```

Assert the asserter's value is a failure result whose `error` equals `message`.
- **`asserter`** — the asserter from `expect`.
- **`message`** — the expected failure error message.
- **Returns** a passing assertion if it is a failure with that message, otherwise a failing one
  carrying the expected/actual pair.

#### `test`

```lin
val test = (name: String, body: () => Assertion[]): TestResult
```

Define a test: eagerly run its body and store the result alongside the name.
- **`name`** — the test name (also used by `--filter-test` selection).
- **`body`** — a thunk returning an `Assertion[]` (use the `[ expect(...).toBe(...), ... ]` form,
  even for a single assertion); every assertion is evaluated and the test fails if any fails.
- **Returns** a result record. When `--filter-test` (via LIN_TEST_ONLY) did not select this test, the
  body is not evaluated (no side effects, no fixture setup/teardown) and a `{ "type": "skip" }`
  sentinel is produced, which `report` counts as neither pass nor fail.

#### `withFixture`

```lin
val withFixture = <F>(setup: () => F, teardown: (F) => Null, name: String, body: (F) => Assertion[]): TestResult
```

Run a test with per-test setup/teardown and dependency injection: build a fixture, inject it into
the body, and tear it down — all within a single `test`. The functional alternative to keyword
beforeEach/afterEach; compose via partial application into a per-fixture helper, e.g.
`val withDb = withFixture(openDb, closeDb,)`, then `withDb("name", db => [ ... ])`.
- **`setup`** — builds the fixture value.
- **`teardown`** — releases the fixture; always runs, even when the body's assertions fail (because
  assertion failures are values, not exceptions).
- **`name`** — the test name.
- **`body`** — receives the fixture and returns an `Assertion[]`.
- **Returns** the test result record (same as `test`).

#### `Suite`

```lin
type Suite = { "name": String, "tests": TestResult[] }
```

A named group of test result records, as built by `suite`.

#### `suite`

```lin
val suite = (name: String, tests: TestResult[]): Suite
```

Group test results into a named suite for `report`/`run`.
- **`name`** — the suite name.
- **`tests`** — the array of test result records (from `test`/`withFixture`).
- **Returns** a suite record `{ "name", "tests" }`.

#### `report`

```lin
val report = (s: Suite): Int32
```

Print a suite's results and return the failure count. Unlike `run`, does not call `exit`, so
statements after it run regardless of outcome — the building block for guaranteed afterAll
teardown: `val failures = report(s); cleanup(); if failures > 0 then exit(1)`.
- **`s`** — the suite from `suite`.
- **Returns** the number of failed tests (0 = all passed). Skipped tests (from `--filter-test`) are
  excluded from both pass and fail counts. When LIN_TEST_JSON is set, the human-readable lines
  are suppressed and one NDJSON record is emitted per test (for `lin test --reporter json`); the
  return value is identical in both modes.

#### `report`

```lin
val report = (suites: Suite[]): Int32
```

Print every suite's results and return the total failure count across all of them.
- **`suites`** — the suites from `suite`.
- **Returns** the total number of failed tests.

#### `run`

```lin
val run = (s: Suite): Null
```

Run a suite: print results and `exit(1)` if any test failed (the common case — a non-zero status
fails CI). For guaranteed post-run teardown even on failure, use `report` instead.
- **`s`** — the suite from `suite`.

#### `run`

```lin
val run = (suites: Suite[]): Null
```

Run several suites: print every suite's results and `exit(1)` if any test in any of them failed.
- **`suites`** — the suites from `suite`.
