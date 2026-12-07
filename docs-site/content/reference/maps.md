# Maps & Collections

A **map** is an index-signature object type: a dictionary with an open,
runtime-determined set of homogeneous keys, all mapping to a single value type.
This page is the reference for the map type. For the fixed-field record type, see
[Records & Objects](/reference/records.html); for the full array type reference,
see [Types](/reference/types.html).

## Map type syntax `{ K: V }`

A map type is written with a **key type** and a **value type** separated by a
colon (spec §5.1.1, ADR-055). The key is written as a bare type, not a quoted
string — that is how the index-signature form is distinguished from a fixed
record:

```lin
type Counts = { String: Int32 }

var counts: Counts = {}
counts["apple"] = 3
counts["pear"] = 7
```

Both the key set and the value type are **homogeneous**: every key has the same
key type, and every value has the same value type `V`.

**String keys.** The key may be the literal `String`, or any type alias that
resolves to `String` (e.g. `type StopID = String` then `{ StopID: V }`). The
alias is purely a naming convenience documenting intent; the underlying key type
is always `String`.

**Integer keys.** The key type may instead be an integer family (`Int8`…`Int64`,
`UInt8`…`UInt64`), giving a map keyed by an integer:

```lin
var seen: { Int32: Boolean } = {}
seen[42] = true
seen[1000000] = true       // sparse keys — no dense array allocated
```

Integer keys are stored inline as a raw `i64`, so an integer map is faster and
smaller than a string map; `0`, negatives, and large sparse keys all work.
`Float` keys are rejected (equality is a footgun), as are union / `AnyVal` /
function / handle key types. A map has exactly one key kind — you cannot mix
string and integer keys in one map.

> An empty `{}` literal infers its map type from context: an annotated binding or
> return type, or — in a generic call — an annotated parameter of a callback
> argument in the same call, e.g. `words.reduce({}, (acc: { String: Int32 }, w) => …)`
> (the `acc` annotation types the `{}` seed). An evidence-free empty `{}` — no
> annotation, no contextual type, no contents — is a compile error; annotate it,
> e.g. `var m: { String: Int32 } = {}`.

## Reading a map: `m[k] : V | Null`

A map read uses safe bracket access (spec §6.1). A missing key yields `Null`, so
the type of a read is `V | Null`:

```lin
var counts: { String: Int32 } = {}
counts["apple"] = 3
val n = counts["apple"]      // Int32 | Null
val miss = counts["pear"]    // Null
```

This is the same for every key type, including integer and compact unsigned-key maps such as
`{ UInt8: V }`. A missing key is a real `Null`, never `0`, even when `V` is a narrow scalar:

```lin
val bytes: { UInt8: UInt8 } = { 1: 0 }
val k: UInt8 = 2
val hit = bytes[1]           // UInt8 | Null  →  0
val gone = bytes[k]          // UInt8 | Null  →  null
```

For a defaulted read, use the null-coalescing operator `??` (see
[Error Handling](/reference/error-handling.html)), which collapses the result to
the bare value type:

```lin
val safe = counts["pear"] ?? 0    // Int32 — the absent-key Null is replaced
```

The key passed to `m[k]` must match the map's **key kind**: a numeric key into a
`{ String: V }` map, or a string key into a `{ Int: V }` map, is a compile-time
error. The read and write key rules are symmetric.

## Destructuring a map

An object pattern over a `{ String: V }` map reads each named key like `m["k"]`.
In `val` and parameter destructuring the binding is `V | Null`, because the key
may be absent; in a `match` `is { "a": a }` arm the key is known to be present,
so `a` is plain `V`:

```lin
val m: { String: Int32 } = { "a": 5 }
val { "a": x } = m                 // x: Int32 | Null
val n = x ?? 0                     // Int32

val f = (s: { String: Int32 }) => match s
  is { "a": a } => a + 1           // a: Int32
  else => 0
```

Integer-keyed maps cannot be destructured with an object pattern; use `m[k]`.

## Writing a map: `m[k] = v`

A write requires the value to have the map's value type and the key to match the
key kind:

```lin
var counts: { String: Int32 } = {}
counts["apple"] = 3          // ok: key is String, value is Int32
```

## Building a map with computed keys: `{ [k]: v }`

An object literal key written in square brackets is a **computed key**: it is
evaluated at runtime (spec §3.3, ADR-092). A literal with a computed key always
builds a map `{ K: V }`, never a record — its key set is not known statically.
Combined with a spread it gives an expression-style "copy with one entry
changed":

```lin
val id = "apple"
val one = { [id]: 1 }                           // { String: Int32 }

val counts: { String: Int32 } = { "apple": 3 }
val bumped = { ...counts, [id]: (counts[id] ?? 0) + 1 }   // { String: Int32 }
```

**Key type.** When the literal has an expected map type (an annotation, a
parameter or a return type), each computed key is checked against that map's key
type `K` and each value against `V`. Each spread must fit the map: a map with
key type `K`, a `{ K: V } | Null` value (a `null` spread adds nothing), or — for a
`{ String: V }` map — a record whose fields all have type `V`. Otherwise `K` is
inferred from the keys and the spread sources:

- all string keys (or record / `{ String: V }` spreads) give `{ String: V }`;
- all integer keys give an integer-keyed map. If an integer-keyed map is spread,
  `K` is that map's key type, every spread map must have the same key type, and
  every other key must fit it. Without one, `K` is the widening of the keys'
  integer types (`Int32` and `Int64` keys give `Int64`), or `Int32` for integer
  literals alone (`Int64` if a literal does not fit).

```lin
val n: Int32 = 7
val byNum = { [n]: "seven", 8: "eight" }        // { Int32: String }

val small: { UInt8: String } = { 1: "one" }
val more = { ...small, 2: "two" }               // { UInt8: String }
// { ...small, 300: "big" }  — error: integer key 300 is out of range for `UInt8`
```

Integer-literal keys are **range-checked** against the key type's width and
signedness, so `300` or `-1` in a `{ UInt8: V }` map is a compile error rather
than a silently truncated key. As with any map, you cannot mix string keys and
integer keys in one literal, and a `Float`, `Boolean`, record or `AnyVal` key is
rejected. A key whose type is not yet known (an unannotated lambda parameter) is
an error — annotate it.

**Value type.** `V` is the join of every value: the explicit and computed
values, a spread map's `V`, and the field types of a spread record (or of every
record in a spread union). A spread whose fields are not statically known — an
`AnyVal` object, an open `{}` record, a generic `T`, or a value of an anonymous
record type (which may carry extra fields at runtime) — makes `V` `AnyVal`. A
named record type or an object literal has exactly its declared fields.

A spread's entries are copied as they are, without converting any value. So
every spread value must already have **exactly** the type `V`. An `Int32` map or
record spread next to an `Int64` value, or into an annotated
`{ String: Float64 }`, is a compile error rather than a silent widening. Convert
the values to one type first. Explicit and computed values are converted to `V`
as usual. Under an annotation, a source whose value types are unknown (`{}`, a
generic `T`, `AnyVal`) is accepted only into `{ String: AnyVal }`.

**Order.** Entries apply left to right, so a later entry wins:
`{ ...defaults, [k]: v }` overrides `defaults[k]`, while
`{ [k]: v, ...defaults }` keeps the value from `defaults`.

**With `reduce`.** A computed key plus a spread is the natural accumulator step
for a fold. Annotate the accumulator parameter so its `{}` seed gets a map type:

```lin
import { reduce } from "std/iter"

val nums: Int32[] = [1, 2, 2, 3]
val freq = nums.reduce({}, (acc: { Int32: Int32 }, x) => { ...acc, [x]: (acc[x] ?? 0) + 1 })
```

Each step copies the accumulator. For a large fold, an in-place `m[k] = v` on a
`var` map is cheaper.

## Nested-write auto-vivification

A nested index-assignment **auto-vivifies absent intermediate map levels** (spec
§7.1, ADR-076). When an intermediate level along the write path is absent, an
empty map of that level's statically-known value type is created and stored back,
then the write proceeds — so a nested write always succeeds rather than being
silently dropped:

```lin
var index: { String: { String: Int32 } } = {}
index["x"]["y"] = 5          // creates the inner { String: Int32 } map, then sets "y"
val r = index["x"]["y"]      // Int32 | Null  →  5
```

This recurses outermost-first, so every intermediate map level of an arbitrarily
deep `m[a][b][c] = v` is created.

The behaviour is **bounded to map intermediates**:

- **Records are total** — their fields always exist, so there is nothing to
  vivify.
- **Arrays cannot be vivified by key** — an out-of-range array index stays a
  runtime error.

**Reads are unchanged.** A read never mutates: it null-propagates and returns
`Null` for an absent path. The read/write asymmetry is intentional — a read
retrieves (absence is a valid `Null` answer), a write stores (so it ensures the
path).

## Assignment-based index-place narrowing

A map read is nullable (`V | Null`), so the "default the slot, then mutate it"
idiom needs the re-read to be known non-null. Lin narrows it: after an
assignment `m[k] = e` with a **non-null** `e`, a later read of `m[k]` narrows to
the assigned non-null type (spec §7.2, ADR-077). This makes the array-bucket
idiom type-check:

```lin
import { push } from "std/array"

var groups: { String: Int32[] } = {}
groups["a"] = groups["a"] ?? []   // slot is now a non-null Int32[]
groups["a"].push(1)               // the re-read narrows to Int32[], so .push is valid
```

The narrowing is **deliberately conservative** — only the read *immediately*
following the assignment (before any intervening call) is narrowed. A recorded
narrowing of `m[k]` is dropped when, between the assignment and a later read:

- **(a)** the base, or any identifier in the (possibly nested) key path, is
  reassigned;
- **(b)** a write lands through the same base (`m[j] = …`);
- **(c)** **any** function call occurs — a call could delete or re-key the map;
- **(d)** the enclosing block ends.

Because the receiver read of `m[k].push(x)` captures its narrowed type *before*
`push` is dispatched, rule (c) does not interfere with that idiom. When any
precondition is uncertain, the narrowing is simply not recorded — the read merely
re-widens to `V | Null`, which is a usability nit, never an unsound type.

## Map utilities

`std/object` introspects a `{ K: V }` map in its **native** key and value types:

- `keys(m) : K[]`
- `values(m) : V[]`
- `entries(m) : [K, V][]`

An integer-keyed map yields integer keys, so they work directly in arithmetic and
to re-index the map. `fromEntries` is the inverse of `entries` and round-trips the
map type, integer keys included. `invert` swaps keys and values; it only accepts a
map whose values are themselves a valid key type (`String` or an integer), so
inverting a `{ String: Int32[] }` is a compile error. The callback form of `entries`
destructures each pair with its native types:

```lin
import { print } from "std/io"
import { keys, values, entries, fromEntries, invert } from "std/object"
import { map } from "std/iter"

var temps: { UInt8: Float64 } = {}
temps[3] = 21.5
temps[10] = 18.25

val ks: UInt8[] = temps.keys()          // [3, 10]
val vs: Float64[] = temps.values()      // [21.5, 18.25]
val es: [UInt8, Float64][] = temps.entries()
print(es[1][0] + 1)                     // 11
print(temps[ks[0]] ?? 0.0)              // 21.5

temps.entries(([day, t]) => print("day ${ day }: ${ t * 2.0 }"))

val copy: { UInt8: Float64 } = temps.entries().fromEntries()

val codes: { String: UInt8 } = temps.keys().map(d => ["day${ d }", d]).fromEntries()
val byCode: { UInt8: String } = codes.invert()
print(byCode[10] ?? "none")             // day10
```

A plain record or an `AnyVal` object is accepted too: its keys are `String` and
its values `AnyVal`.

A `{ K: V }` value is backed at runtime by a hashed container
giving **O(1) average** lookup and insert — reach for a map whenever you have a
genuinely large or open-keyed dictionary, rather than a dynamic `AnyVal` object
(whose association-list layout is O(n) per access).

There is no implicit `AnyVal → { K: V }` coercion: decode an `AnyVal` value
through `fromJson` or narrow it, exactly as for any other concrete type (see
[Error Handling](/reference/error-handling.html)).
The same holds one level down: `{ K: AnyVal }` is not assignable to `{ K: V }` (nor
`AnyVal[]` to `V[]`), since assignment does not convert the values. Going the
other way, `{ K: V }` to `{ K: AnyVal }`, is not allowed either: maps are invariant in their value type (the whole map may still be passed as `AnyVal`).

## Arrays

Arrays are covered in full under [Types](/reference/types.html): `T[]` is an
unbounded array of `T`, and `[T1, T2, …]` is a fixed-length array with positional
element types. Unlike maps, an out-of-range array index is a runtime error, not
`Null`.
