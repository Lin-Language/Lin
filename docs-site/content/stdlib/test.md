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

## Reference

#### `Assertion`

```lin
type Assertion = AnyVal
```

An Assertion is the result of a single matcher: a pass, or a fail carrying a message (and,
for comparison matchers, the raw expected/actual pair). Assertion VALUES flow as `AnyVal`: a
failing assertion carries OPEN extra keys (`message`/`expected`/`actual`) that downstream
consumers (the reporter, the VSCode Test Explorer) read by name, so the value must NOT be
projected to a fixed field set. Under sealed-records (a named `type T = {…}` is a sealed,
fixed-layout record that DROPS extra fields on assignment), a concrete `Assertion = {type}`
return type would lossily project away those extra keys — so the helpers/matchers return `AnyVal`.
The "every test returns an ARRAY of assertions" guard is preserved at the array level: test
bodies are typed `() => Assertion[]` (an array is still required; `Assertion` names the `AnyVal`
element type so the signature reads as the contract — containers are invariant in their element
type, so the body must produce an `Assertion[]` literal or value, not a differently-typed array),
and `docs/STDLIB.md` documents the `[ expect(...).toBe(...), … ]` form.
The element type of a test body's result array: one matcher result (see the note above).

#### `expect`

```lin
val expect = (value: AnyVal): AnyVal
```

Begin an assertion by wrapping `value` in an asserter for a matcher to inspect.
- **`value`** — the value under test.
- **Returns** an asserter `{ "value": value }`; chain a matcher via dot-syntax, e.g.
  `expect(x).toBe(42)`.

#### `toBe`

```lin
val toBe = (asserter: AnyVal, expected: AnyVal): AnyVal
```

Assert the asserter's value equals `expected` (structural `==`).
- **`asserter`** — the asserter from `expect`.
- **`expected`** — the value it should equal.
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
val toBeNull = (asserter: AnyVal): AnyVal
```

Assert the asserter's value is `null`.
- **`asserter`** — the asserter from `expect`.
- **Returns** a passing assertion, or a failing one carrying the actual value.

#### `toSatisfy`

```lin
val toSatisfy = (asserter: AnyVal, pred: Function): AnyVal
```

Assert the asserter's value satisfies a predicate.
- **`asserter`** — the asserter from `expect`.
- **`pred`** — a `(AnyVal) => Boolean` predicate the value must satisfy.
- **Returns** a passing assertion if `pred(value)` is true, otherwise a failing one.

#### `toSucceed`

```lin
val toSucceed = (asserter: AnyVal): AnyVal
```

Assert the asserter's value is a success result (`{ "type": "success" }`).
- **`asserter`** — the asserter from `expect`.
- **Returns** a passing assertion if it is a success, otherwise a failing one.

#### `toFail`

```lin
val toFail = (asserter: AnyVal): AnyVal
```

Assert the asserter's value is a failure result (`{ "type": "failure" }`).
- **`asserter`** — the asserter from `expect`.
- **Returns** a passing assertion if it is a failure, otherwise a failing one.

#### `toFailWith`

```lin
val toFailWith = (asserter: AnyVal, message: String): AnyVal
```

Assert the asserter's value is a failure result whose `error` equals `message`.
- **`asserter`** — the asserter from `expect`.
- **`message`** — the expected failure error message.
- **Returns** a passing assertion if it is a failure with that message, otherwise a failing one
  carrying the expected/actual pair.

#### `test`

```lin
val test = (name: String, body: () => Assertion[]): AnyVal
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
val withFixture = (setup: () => AnyVal, teardown: (AnyVal) => Null, name: String, body: (AnyVal) => Assertion[]): AnyVal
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
type Suite = { "name": String, "tests": AnyVal[] }
```

A named group of test result records, as built by `suite`.

#### `suite`

```lin
val suite = (name: String, tests: AnyVal[]): Suite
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
