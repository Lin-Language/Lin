# std/object

std/object — object introspection and transformation, plus Result/Option ergonomics.

```lin
import { keys, values, entries, fromEntries, invert, get, merge, pick, omit, mapValues, isEmpty } from "std/object"
```

`keys`/`values`/`entries` are tag-aware — they work on both a plain `{}`/`AnyVal` record and a typed
index-signature map `{ K: V }` of any key type, returning keys/values in their native types.
`merge`/`pick`/`omit`/`mapValues` are generic over
`{ String: T }` and return a typed map; pass them a value annotated `{ String: T }` (there is no
implicit `AnyVal -> { String: T }` coercion). Key order is insertion order; writing a key
again keeps its place. `get` is the idiomatic defaulted read (`m[k] ?? default`) — a bare `m[k]` already yields
`T | Null`, so the helper folds in a fallback whose type `D` is independent of the value type `T`.

This module also carries the Result/Option ergonomics folded in from the former std/result
(error/isOk/isError/isNull/unwrapOr) — see the section lower in the file. Lin has no
`Result`/`Option` wrapper type: a fallible call returns `T | Error`, an absence-y call returns
`T | Null`, and the success value is the value with no unwrap ceremony on the happy path.

## Reference

#### `keys`

```lin
val keys = <K, V>(obj: { K: V }): K[]
```

`keys`/`values`/`entries` are tag-aware at runtime, so one function serves both a record
and an index-signature map, both in insertion order. `keys` is generic
over the key type `K`: its param `{ K: V }` accepts a record literal, a typed map of ANY key
type (`{ String: T }`, `{ UInt8: T }`, `{ DateNumber: T }`, …), or a `AnyVal` value — while
REJECTING a non-object argument (`keys(1)`, `keys("s")`, `keys([…])` are compile errors).

`keys` returns the keys in their NATIVE type `K[]` (ADR-026, revised): a `{ UInt8: V }` map yields
a `UInt8[]` of integers (usable to re-index the map and in arithmetic), a `{ DateNumber: V }`
(UInt32) map yields `UInt32[]`, and a `{ String: V }` map / plain record yields `String[]`. A
`AnyVal` holding a non-object yields an empty result at runtime.

Return the keys of an object or map.
- **`obj`** — a record, an index-signature map, or a `AnyVal` object.
- **Returns** a `K[]` of the keys in their native key type in insertion order.

**Example:**

```lin
keys({ "a": 1, "b": 2 })   // ["a", "b"]
```

**Example:**

```lin
{ 3: "x", 10: "y" }.keys()   // [3, 10] : UInt8[]  (native integer keys)
```

#### `values`

```lin
val values = <K, V>(obj: { K: V }): V[]
```

`values`/`entries` are generic over the map's key and value types, like `keys` (ADR-026): a
`{ K: V }` map yields `V[]` / `[K, V][]` with both halves in their NATIVE types — a
`{ UInt8: Float64 }` map gives `Float64[]` and `[UInt8, Float64][]`, so the results can be used in
arithmetic and to re-index the map with no decode step. A null-valued entry is kept. A plain
record or an `AnyVal` object gives `String` keys and `AnyVal` values (a record's field types are
heterogeneous in general).

Return the values of an object or map.
- **`obj`** — a record, an index-signature map, or a `AnyVal` object.
- **Returns** a `V[]` of the values in their native type, in key order (`AnyVal[]` for a record / `AnyVal`).

**Example:**

```lin
values({ "a": 1, "b": 2 })   // [1, 2]
```

**Example:**

```lin
{ 3: 1.5, 10: 2.25 }.values()   // [1.5, 2.25] : Float64[]
```

#### `entries`

```lin
val entries = <K, V>(obj: { K: V }): [K, V][]
```

Return the key/value pairs of an object or map.
- **`obj`** — a record, an index-signature map, or a `AnyVal` object.
- **Returns** a `[K, V][]` of `[key, value]` pairs in their native types, in key order
  (`[String, AnyVal][]` for a record / `AnyVal`).

**Example:**

```lin
entries({ "a": 1, "b": 2 })   // [["a", 1], ["b", 2]]
```

**Example:**

```lin
{ 3: "x", 10: "y" }.entries()   // [[3, "x"], [10, "y"]] : [UInt8, String][]
```

#### `entries`

```lin
val entries = <K, V, R>(obj: { K: V }, f: ([K, V]) => R): Null
```

Iterate the key/value pairs of an object or map, calling `f` with each `[key, value]` pair.
The callback-taking companion to the array-returning `entries` above — lets you write
`obj.entries(([k, v]) => ...)` in dot-application style (like `for`/`map`). The pair is typed
`[K, V]`, so the destructured `k`/`v` carry the map's native key and value types.
- **`obj`** — a record, an index-signature map, or an `AnyVal` object.
- **`f`** — callback receiving each `[key, value]` pair; its result is discarded.

**Example:**

```lin
{ "a": 1, "b": 2 }.entries(([k, v]) => print("${ k }=${ v + 1 }"))
```

#### `fromEntries`

```lin
val fromEntries = <K, V>(pairs: [K, V][]): { K: V }
```

Build an object from a list of `[key, value]` pairs (the inverse of `entries`). Later pairs with
the same key overwrite earlier ones. Generic over the key type, so an integer-keyed map
round-trips: `m.entries().fromEntries()` rebuilds a `{ UInt8: V }` from a `{ UInt8: V }`.
- **`pairs`** — an array of `[K, V]` pairs.
- **Returns** a `{ K: V }` map from each key to its value.

**Example:**

```lin
fromEntries([["a", 1], ["b", 2]])   // { "a": 1, "b": 2 }
```

**Example:**

```lin
entries(m).map(([k, v]) => [k, v * 2]).fromEntries()   // double every value
```

#### `invert`

```lin
val invert = <K>(obj: { K: String }): { String: K }
val invert = <K>(obj: { K: Int8 }): { Int8: K }
val invert = <K>(obj: { K: Int16 }): { Int16: K }
val invert = <K>(obj: { K: Int32 }): { Int32: K }
val invert = <K>(obj: { K: Int64 }): { Int64: K }
val invert = <K>(obj: { K: UInt8 }): { UInt8: K }
val invert = <K>(obj: { K: UInt16 }): { UInt16: K }
val invert = <K>(obj: { K: UInt32 }): { UInt32: K }
val invert = <K>(obj: { K: UInt64 }): { UInt64: K }
```

Swap the keys and values of a map: each `value` becomes a key mapping back to its original key.
Map keys can only be `String` or an integer type, so `invert` is an overload set over the VALUE
type — one overload per valid key type (`String`, `Int8`…`Int64`, `UInt8`…`UInt64`). A map whose
values are anything else (`{ String: Int32[] }`, `{ String: Float64 }`, …) is a compile error
(`no matching overload`). Both halves keep their native types, so an integer-keyed map
round-trips: `m.invert().invert()` rebuilds `m` when its values are distinct. When several keys
share a value, the key inserted last wins.
Pass a typed map (`{ K: String }` etc.), not a plain record or an `AnyVal` value.
- **`obj`** — a typed map whose values are `String` or an integer type.
- **Returns** a `{ V: K }` map from each value to its key (`{ String: K }` for string values).

**Example:**

```lin
{ 0: "r", 1: "o" }.invert()   // { "r": 0, "o": 1 } : { String: Int32 }
```

**Example:**

```lin
ages.invert()   // { 30: "ann", 41: "bob" } : { Int32: String }  (for ages: { String: Int32 })
```

#### `merge`

```lin
val merge = <T>(a: { String: T }, b: { String: T }): { String: T }
```

Merge two maps into a new one. Right-biased: keys present in `b` win over those in `a`.
- **`a`** — the base map.
- **`b`** — the overriding map; its entries take precedence on key collisions.
- **Returns** a new `{ String: T }` with the entries of both.

**Example:**

```lin
a.merge(b)   // { "a": 1, "b": 99, "c": 3 }   (right-side values win on conflict)
```

#### `pick`

```lin
val pick = <T>(obj: { String: T }, ks: String[]): { String: T }
```

Build a new map containing only the named keys that are present in `obj`.
- **`obj`** — the source map.
- **`ks`** — the keys to keep; keys absent from `obj` are skipped.
- **Returns** a new `{ String: T }` with just the selected present entries.

**Example:**

```lin
m.pick(["a", "c"])   // { "a": 1, "c": 3 }
```

#### `omit`

```lin
val omit = <T>(obj: { String: T }, ks: String[]): { String: T }
```

Build a new map with the named keys removed.
- **`obj`** — the source map.
- **`ks`** — the keys to drop.
- **Returns** a new `{ String: T }` with every entry of `obj` except those keyed in `ks`.

**Example:**

```lin
m.omit(["b"])   // { "a": 1, "c": 3 }
```

#### `mapValues`

```lin
val mapValues = <V, W>(obj: { String: V }, f: (V) => W): { String: W }
```

Transform every value of a map, keeping the keys unchanged.
- **`obj`** — the source map (value type `V`).
- **`f`** — `(value) => W` applied to each value.
- **Returns** a new `{ String: W }` with the same keys and mapped values.

**Example:**

```lin
m.mapValues(v => v * 10)   // { "a": 10, "b": 20 } : { String: Int32 }
```

#### `get`

```lin
val get = <T, D>(m: { String: T }, key: String, default: D = null): T | D
```

Read the value at `key`, with a fallback when the key is absent. The default's type `D` is
separate from the value type `T`, so the result is `T | D` and the default never pollutes `T`.
  - `m.get(k)`        => `T | Null`
  - `m.get(k, 0)`     => `T | Int32` (= `T` when `T = Int32`: the "definitely present" form)
  - `m.get(k, "n/a")` => `T | String`
- **`m`** — the map to read from.
- **`key`** — the key to look up.
- **`default`** — value returned when `key` is absent; defaults to `null`, pinning `D`.
- **Returns** the value at `key`, or `default` (typed `T | D`) when the key is absent.

**Example:**

```lin
counts.get("a", 0)        // 7
```

**Example:**

```lin
counts.get("missing", 0)  // 0
```

**Example:**

```lin
counts.get("z", "n/a")    // "n/a"   (independent default type -> Int32 | String)
```

#### `isEmpty`

```lin
val isEmpty = (x: AnyVal): Boolean
```

Test whether an object, map, array, or string is empty.
- **`x`** — any object, map, array, or string.
- **Returns** `true` iff `x` has zero entries/elements/characters.

**Example:**

```lin
isEmpty({})        // true
```

**Example:**

```lin
isEmpty([])        // true
```

**Example:**

```lin
isEmpty({ "a": 1 })   // false
```

#### `error`

```lin
val error = (message: String): Error
```

Result/Option ergonomics for the two fallible-value conventions: `T | Error` and `T | Null`.

Lin has no `Result`/`Option` wrapper type. A fallible call returns `T | Error` (the canonical
`Error` is `{ "type":"error","message":String }`, discriminated with `is Error`) and an absence-y
call returns `T | Null`. The success value is the value — no unwrap ceremony on the happy path.
This module adds small, total, side-effect-free helpers over those conventions: the `isOk` /
`isError` / `isNull` predicates, the default-driven `unwrapOr` collapse, and the `error`
constructor below.

Construct the canonical Error value. Useful for fabricating an Error to feed a default arm, a
test, or a hand-rolled fallible function.
- **`message`** — the human-readable error message.
- **Returns** the `Error` `{ "type": "error", "message": message }`, the exact value `is Error` discriminates on.

#### `isError`

```lin
val isError = <T>(x: T): Boolean
```

Test whether `x` is the canonical Error — the `is Error` discriminant as a plain predicate, usable
in `if`/`&&` positions and combinator callbacks (e.g. `xs.filter`).
Note: this does not narrow the union — after `if isError(x)` the compiler still sees `x : T | Error`.
Use the built-in `is Error` test to unlock the success arm's fields; this is for filtering/counting/branching.
- **`x`** — any value.
- **Returns** `true` iff `x` is the canonical Error.

#### `isOk`

```lin
val isOk = <T>(x: T): Boolean
```

Test whether `x` is not the canonical Error — the negation of `isError`. A `Null` `x` is "ok"
here (it is not an Error); use `isNull` to test absence.
- **`x`** — any value.
- **Returns** `true` unless `x` is the canonical Error.

#### `isNull`

```lin
val isNull = <T>(x: T): Boolean
```

Test whether `x` is the `Null` value (the absence arm of a `T | Null`).
- **`x`** — any value.
- **Returns** `true` iff `x` is `null`.

#### `unwrapOr`

```lin
val unwrapOr = <T, D>(x: T | Error | Null, default: D): T | D
```

Collapse the failure arm of a fallible value with a default. Handles both conventions: the
success value is returned when `x` is neither an `Error` nor `Null`, otherwise `default`.

**Example:**

```lin
val port: Int32 = parsePort(input).unwrapOr(8080)    // T | Error -> T
```

**Example:**

```lin
val name: String = config["name"].unwrapOr("anon")   // T | Null  -> T
```

**Example:**

```lin
val v = parse(s).unwrapOr(null)                    // Int32 | Error -> Int32 | Null
```
- **`x`** — a `T | Error`, `T | Null` or `T | Error | Null` value.
- **`default`** — the fallback returned for the `Error`/`Null` arms; pins `D`.
- **Returns** the success value, or `default`, typed `T | D` (just `T` when the default is a `T`).

#### `shallowClone`

```lin
val shallowClone = <T>(value: T): T
```

A shallow copy is `[...x]` or `{ ...x }`; a deep copy is the copy a value gets when it crosses to
another thread, made also of frozen values.

Return a new record, map or list holding the same values as `value`, the same as spreading it.
Changing the copy does not change `value`; a nested list, map or record is shared by both.
- **`value`** — a record, map or list; a number, flag or string is returned as it is.
- **Returns** a value of the type of `value`, with keys and elements in the same order.

**Example:**

```lin
{ "name": "a", "tags": ["t"] }.shallowClone()["name"]   // "a"
```

**Example:**

```lin
[1, 2, 3].shallowClone()   // [1, 2, 3]
```

#### `deepClone`

```lin
val deepClone = <T>(value: T): T
```

Return a copy of `value` that shares nothing that can change with it, at any depth. A list, map or
record reached twice within `value` becomes two copies. A `Shared` handle stays the same handle.
The copy of a `frozen` value can be changed. A value that contains itself stops the program.
- **`value`** — any value whose type holds no function, iterator, stream or promise.
- **Returns** a value of the type of `value`.

**Example:**

```lin
[[1], [2]].deepClone()   // [[1], [2]]
```

**Example:**

```lin
{ "a": [1, 2] }.deepClone()["a"]   // [1, 2]
```
