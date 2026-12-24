# std/array

std/array — array-shaped operations over a materialised, indexable, ordered array.

All transformation functions are non-mutating and return new values, except `push` and `set`,
which mutate in place. This module also carries the sorted-array search layer (binarySearch,
lowerBound/upperBound, insertSorted, countInRange) and the keyed aggregators (sortBy, minBy,
maxBy, groupBy, countBy).

```lin
import { sort, sortBy, length, push, slice, sum } from "std/array"
```

The iterable combinators (map, filter, reduce, for, while, take, drop, find, some, every,
flatMap, takeWhile, dropWhile, flatten, concat) and the iterator constructors (range,
iter, iterOf) live in std/iter, where they dispatch on the receiver type (eager over
arrays/iterators, lazy over streams). Import those from std/iter, not std/array.

## Reference

#### `push`

```lin
val push = <T>(arr: T[], item: T): Null
```

Append `item` to the end of `arr`, mutating it in place. The primitive for building up an
accumulator (`val acc: Int32[] = []; xs.for(x => acc.push(x))`).
- **`arr`** — the array to mutate; its element type pins `T` for element checking.
- **`item`** — the element to append; must be assignable to `T` (`push(intArr, "s")` is a compile error), and may be `null` only if `T` holds `null`.
- **Returns** `null`.

**Example:**

```lin
val xs: Int32[] = []; xs.push(1); xs.push(2)   // xs: [1, 2]
```

#### `slice`

```lin
val slice = <T>(arr: T[], start: Int32, end: Int32 = length(arr)): T[]
```

Copy the sub-range `[start, end)` into a new array, preserving the element type (a `UInt8[]`
yields a `UInt8[]`, an `Int32[]` an `Int32[]`, a `AnyVal[]` a `AnyVal[]`).
- **`arr`** — the source array.
- **`start`** — start index (inclusive); negative counts from the end; clamped to `[0, length]`.
- **`end`** — end index (exclusive); defaults to `length(arr)`; negative counts from the end; clamped to `[0, length]`.
- **Returns** a new `T[]` holding the selected elements.

**Example:**

```lin
[10, 20, 30, 40, 50].slice(1, 4)   // [20, 30, 40]
```

**Example:**

```lin
[1, 2, 3, 4, 5].slice(1)           // [2, 3, 4, 5]  (omitted end -> length)
```

**Example:**

```lin
[1, 2, 3, 4, 5].slice(1, -1)       // [2, 3, 4]
```

**Example:**

```lin
[1, 2, 3, 4, 5].slice(-2)          // [4, 5]
```

#### `arrayAllocate`

```lin
val arrayAllocate = (n: Int32): AnyVal
```

Allocate an uninitialised length-`n` array (boxed/tagged `AnyVal`, so untyped use needs no
annotation). For a flat unboxed scalar array, use `arrayAllocateFilled` instead.
- **`n`** — the length of the array to allocate.
- **Returns** an uninitialised `AnyVal` array of length `n`.

#### `arrayAllocateFilled`

```lin
val arrayAllocateFilled = <T>(n: Int32, fill: T): T[]
```

Allocate a length-`n` array with every slot set to `fill`. The element type is inferred from
`fill`, so a concrete scalar (`Int32[]`, `Float64[]`, …) yields a flat unboxed array and anything
else a tagged array; untyped use (`arrayAllocateFilled(n, 0)`) needs no annotation.
- **`n`** — the length of the array to allocate.
- **`fill`** — the value placed in every slot; pins the element type `T`.
- **Returns** a `T[]` of length `n` with every element equal to `fill`.

#### `length`

```lin
val length = (x: AnyVal): Int32
```

The number of elements in an array (or characters/entries in a string/object).
- **`x`** — any array, string, or object.
- **Returns** the element/character/entry count as an `Int32`.

**Example:**

```lin
length([1, 2, 3])     // 3
```

**Example:**

```lin
length("hello")       // 5
```

**Example:**

```lin
length({ "a": 1 })    // 1
```

#### `indexOf`

```lin
val indexOf = <T>(arr: T[], target: T, fromIndex: Int32 = 0): Int32
```

Find the index of the first element equal to `target` (deep `==`), scanning left to right.
- **`arr`** — the array to search.
- **`target`** — the value to look for; must be assignable to the element type `T`.
- **`fromIndex`** — index to start from (default `0`); negative counts from the end.
- **Returns** the index of the first match at or after `fromIndex`, or `-1` if none.

**Example:**

```lin
[10, 20, 30].indexOf(20)     // 1
```

**Example:**

```lin
[1, 2, 1, 2].indexOf(2, 2)   // 3
```

**Example:**

```lin
[1, 2, 1, 2].indexOf(1, -1)  // -1   (search starts at index 3)
```

#### `contains`

```lin
val contains = <T>(arr: T[], value: T): Boolean
```

Test whether any element is equal to `value` (deep `==`), stopping at the first match.
- **`arr`** — the array to search.
- **`value`** — the value to look for; must be assignable to the element type `T`.
- **Returns** `true` if `arr` holds `value`, otherwise `false`.

**Example:**

```lin
[1, 2, 3].contains(2)   // true
```

#### `reverse`

```lin
val reverse = <T>(arr: T[]): T[]
```

Return a new array with the elements of `arr` in reverse order. Does not mutate `arr`.
- **`arr`** — the source array.
- **Returns** a new `T[]` holding `arr`'s elements last-to-first.

#### `set`

```lin
val set = <T>(arr: T[], idx: Int32, item: T): Null
```

Write `item` into `arr` at index `idx`, mutating in place.
- **`arr`** — the array to mutate.
- **`idx`** — the slot to write, counted from 0; a negative index is out of bounds.
- **`item`** — the element to store; must be assignable to `T`, and may be `null` only if `T` holds `null`.
- **Returns** `null`.

#### `at`

```lin
val at = <T, D>(arr: T[], index: Int32, default: D = null): T | D
```

Bounds-safe read with a fallback. Returns the element at `index`, or `default` if `index` is out
of bounds. The default's type `D` is separate from the element type `T`, so the result is `T | D`
and the default never pollutes the element type. Subsumes the old `at`/`atOr` pair.
  - `arr.at(i)`        => `T | Null`  (must be null-checked before use as `T`)
  - `arr.at(i, 0)`     => `T | Int32` (= `T` when `T = Int32`: the "definitely present" form)
  - `arr.at(i, "n/a")` => `T | String`
- **`arr`** — the array to read from.
- **`index`** — the index; negative counts from the end.
- **`default`** — value returned when `index` is out of bounds; defaults to `null`, pinning `D`.
- **Returns** the element at `index`, or `default` (typed `T | D`) when out of bounds.

**Example:**

```lin
[10, 20, 30].at(0)         // 10
```

**Example:**

```lin
[10, 20, 30].at(-1)        // 30   (negative wraps)
```

**Example:**

```lin
[].at(0)                   // null               (omitted default -> T | Null)
```

**Example:**

```lin
[10, 20, 30].at(5, -1)     // -1   (out of bounds -> default)
```

**Example:**

```lin
[10, 20, 30].at(9, "n/a")  // "n/a"              (independent default type -> Int32 | String)
```

#### `pop`

```lin
val pop = <T>(arr: T[]): T | Null
```

Remove the last element of `arr` in place and return it.
- **`arr`** — the array to mutate.
- **Returns** the removed element, or `null` when `arr` is empty.

**Example:**

```lin
val xs = [1, 2, 3]; xs.pop()   // 3, leaving [1, 2]
```

#### `removeAt`

```lin
val removeAt = <T>(arr: T[], index: Int32): T | Null
```

Remove the element at `index` of `arr` in place and return it, moving the later elements down one
place. Takes time linear in the number of elements after `index`.
- **`arr`** — the array to mutate.
- **`index`** — the element to remove; a negative index counts from the end.
- **Returns** the removed element, or `null`, leaving `arr` as it was, when `index` is out of bounds.

**Example:**

```lin
val xs = [1, 2, 3]; xs.removeAt(0)   // 1, leaving [2, 3]
```

#### `insertAt`

```lin
val insertAt = <T>(arr: T[], index: Int32, item: T): Null
```

Put `item` into `arr` before the element at `index`, in place, moving the elements from there on up
one place. Takes time linear in the number of elements after `index`.
- **`arr`** — the array to mutate.
- **`index`** — where `item` goes, from 0 to `length(arr)` (which appends); a negative index counts
              from the end. Any other index is a runtime error.
- **`item`** — the element to insert; must be assignable to `T`, and may be `null` only if `T` holds `null`.
- **Returns** `null`.

**Example:**

```lin
val xs = [1, 3]; xs.insertAt(1, 2)   // xs is [1, 2, 3]
```

#### `partition`

```lin
val partition = <T>(arr: T[], f: (T, Int32) => Boolean): T[][]
```

Split `arr` into the elements that satisfy `f` and those that do not, in source order.
- **`arr`** — the array to partition.
- **`f`** — predicate `(item, index?) => Boolean`; the trailing 0-based `Int32` index is optional.
- **Returns** a 2-element array `[pass, fail]`, each a `T[]` (`result[0]` = matches, `result[1]` = the rest).

**Example:**

```lin
val [evens, odds] = [1, 2, 3, 4, 5].partition(x => x % 2 == 0)   // evens: [2, 4], odds: [1, 3, 5]
```

#### `zip`

```lin
val zip = <A, B>(a: A[], b: B[]): [A, B][]
```

Pair up elements at the same index, truncating to the shorter input.
- **`a`** — the first array (element type `A`).
- **`b`** — the second array (element type `B`).
- **Returns** a `[A, B][]` of paired elements, with length `min(length(a), length(b))`.

#### `unique`

```lin
val unique = <T>(arr: T[]): T[]
```

Return a new array with duplicate elements removed, keeping the first occurrence of each in
source order. Elements are duplicates when `==` says so: numbers by value whatever their type,
lists, records and maps by their contents. NaN equals nothing, itself included (§9), so an element
holding one is never a duplicate.
- **`arr`** — the source array.
- **Returns** a new `T[]` of the distinct elements, in first-seen order.

#### `chunk`

```lin
val chunk = <T>(arr: T[], size: Int32): T[][]
```

Split `arr` into consecutive sub-arrays of at most `size` elements (the last may be shorter).
- **`arr`** — the source array.
- **`size`** — the maximum chunk length; values below 1 are treated as 1.
- **Returns** a `T[][]` of the chunks, in order.

#### `compact`

```lin
val compact = <T>(arr: (T | Null)[]): T[]
```

Return a new array with all `null` elements removed.
- **`arr`** — an array of `T | Null`.
- **Returns** a new `T[]` of the non-null elements, in source order.

#### `sort`

```lin
val sort = <T>(arr: T[], cmp: (T, T) => Int32): T[]
```

Sort with a **comparator** of two elements, `(a, b) => Int32` (vs `sortBy`, which takes a key
function of one element). Use `sort` for descending order, multi-field ordering/tie-breaks, or any
custom ordering; for "sort ascending by one field" `sortBy` is shorter. Stable, O(n log n)
(bottom-up merge sort, O(n) extra space; the comparator is called O(n log n) times). Equal
elements keep their original input order. Does not mutate `arr`. See also: `sortBy`.
- **`arr`** — the array to sort.
- **`cmp`** — comparator `(a, b) => Int32`: negative if `a` sorts before `b`, positive if after, 0 if equal.
- **Returns** a new sorted `T[]`; ties retain their original relative order.

**Example:**

```lin
[3, 1, 4, 1, 5].sort((a, b) => a - b)   // [1, 1, 3, 4, 5]
```

**Example:**

```lin
[3, 1, 4, 1, 5].sort((a, b) => b - a)   // [5, 4, 3, 1, 1] (descending)
```

**Example:**

```lin
people.sort((a, b) => if a["last"] < b["last"] then -1 else if a["last"] > b["last"] then 1 else b["age"] - a["age"])   // by last name, then oldest first
```

#### `sortBy`

```lin
val sortBy = <T, K>(arr: T[], keyFn: (T) => K): T[]
```

Sort ascending by a **key function** of one element, `(item) => key` (vs `sort`, which takes a
comparator of two elements). The best fit for "sort by a field": shorter than a comparator, and
each key is computed once per element (decorate-sort-undecorate) rather than on every comparison.
Stable; ascending only. Keys compare with Lin's natural ordering: numbers numerically (Int and
Float mix exactly by value, NaN after every other number), strings by byte (so "Z" < "a" and "10" < "9"), booleans `false` before
`true`, and arrays lexicographically — element by element with the same rules, a shorter array
that is a prefix of a longer one first — so a tuple key `p => [p["last"], p["first"]]` sorts by
several fields. An object key (or an array of objects) is a compile-time error; an object
reaching the comparison through an `AnyVal` key, an alias of `sortBy`, a namespace import or a
generic wrapper (none of which are checked when compiling) compares equal to every other object
(input order kept). `BigInt` and `Decimal` keys order by value among their own kind. Keys of
different kinds order null < boolean < number < BigInt < Decimal < string < array < object, but
prefer a single key type.
Descending numbers: negate the key. Descending strings or mixed directions: use `sort`
(`.reverse()` also flips the order of ties). Does not mutate `arr`. See also: `sort`,
`minBy`/`maxBy`, `searchBy`.
- **`arr`** — the array to sort.
- **`keyFn`** — maps an element to its sort key `K` (a number, string, boolean or array of those); must accept the element type `T`.
- **Returns** a new `T[]` sorted ascending by key, ties in original order.

**Example:**

```lin
people.sortBy(p => p["name"])
```

**Example:**

```lin
people.sortBy(p => [p["last"], p["first"]])   // by last name, then first name
```

**Example:**

```lin
people.sortBy(p => p["active"])   // inactive (false) first
```

**Example:**

```lin
people.sortBy(p => -p["age"])   // oldest first; equal ages keep input order
```

### Sortedarray search layer (binary search / bounds / sortedinsert)

#### `lowerBound`

```lin
val lowerBound = <T>(arr: T[], target: T, compare: (T, T) => Int32): Int32
```

Leftmost insertion index: the first `i` with `compare(arr[i], target) >= 0`. If `target` is
present this is the index of its first occurrence; if absent it is the gap before the first
greater element. O(log n) (Python's `bisect_left` / C++ `lower_bound`). Precondition: `arr` is sorted by `compare`.
- **`arr`** — a sorted array.
- **`target`** — the value to locate.
- **`compare`** — the same comparator `arr` is sorted by.
- **Returns** the leftmost index in `[0, length(arr)]` where `target` could be inserted to stay sorted.

#### `upperBound`

```lin
val upperBound = <T>(arr: T[], target: T, compare: (T, T) => Int32): Int32
```

Rightmost insertion index: the first `i` with `compare(arr[i], target) > 0`. If `target` is
present this is one past its last occurrence, so `upperBound - lowerBound` is its occurrence count.
O(log n) (Python's `bisect_right` / C++ `upper_bound`). Precondition: `arr` is sorted by `compare`.
- **`arr`** — a sorted array.
- **`target`** — the value to locate.
- **`compare`** — the same comparator `arr` is sorted by.
- **Returns** the rightmost index in `[0, length(arr)]` where `target` could be inserted to stay sorted.

#### `bisectLeft`

```lin
val bisectLeft = <T>(arr: T[], target: T, compare: (T, T) => Int32): Int32
```

Alias of `lowerBound`, named for readers coming from Python's `bisect`.
- **Returns** the leftmost insertion index for `target`; see `lowerBound`.

#### `bisectRight`

```lin
val bisectRight = <T>(arr: T[], target: T, compare: (T, T) => Int32): Int32
```

Alias of `upperBound`, named for readers coming from Python's `bisect`.
- **Returns** the rightmost insertion index for `target`; see `upperBound`.

#### `binarySearch`

```lin
val binarySearch = <T>(arr: T[], target: T, compare: (T, T) => Int32): { "found": Boolean, "index": Int32 }
```

Binary search a sorted array for `target`. O(log n). Precondition: `arr` is sorted by `compare`.
- **`arr`** — a sorted array.
- **`target`** — the value to find.
- **`compare`** — the same comparator `arr` is sorted by (negative if a before b, positive if after, 0 if equal).
- **Returns** `{ found, index }`: `found` is true iff an equal element is present; `index` is the leftmost
         matching index on a hit, or the insertion point (in `[0, length(arr)]`) on a miss.

#### `searchBy`

```lin
val searchBy = <T, K>(arr: T[], key: K, f: (T) => K): { "found": Boolean, "index": Int32 }
```

Key-extractor variant of `binarySearch`, mirroring `sortBy`: search an array sorted by `f`'s key
for the element whose key equals `key`. Keys are compared in `sortBy`'s order, whatever their
kind, so `arr.sortBy(f)` then `arr.searchBy(k, f)` are a matched pair. O(log n). Precondition: `arr` is sorted by `f`'s key.
- **`arr`** — the array, sorted by `f`'s key.
- **`key`** — the comparable key value to find.
- **`f`** — the same key extractor `arr` was sorted by.
- **Returns** `{ found, index }` as in `binarySearch` (leftmost match; insertion point when absent).

#### `insertSorted`

```lin
val insertSorted = <T>(arr: T[], item: T, compare: (T, T) => Int32): T[]
```

Return a new array with `item` inserted into the sorted `arr` at `lowerBound(arr, item)`, before
any existing equal elements (a stable left-insert, matching Python's `insort_left`). Does not
modify `arr`. O(log n) to find the position + O(n) to build the result. Repeated `insertSorted`
maintains a running sorted collection without a full re-sort. Precondition: `arr` is sorted by `compare`.
- **`arr`** — the sorted array.
- **`item`** — the element to insert.
- **`compare`** — the same comparator `arr` is sorted by.
- **Returns** a new sorted `T[]` of length `length(arr) + 1` containing `item`.

#### `countInRange`

```lin
val countInRange = <T>(arr: T[], lo: T, hi: T, compare: (T, T) => Int32): Int32
```

Count the elements of the sorted `arr` in the half-open range [lo, hi) — those `x` with
`compare(x, lo) >= 0` and `compare(x, hi) < 0`. O(log n), not a scan. A common analytics
primitive (histogram buckets, "values between X and Y"). Precondition: `arr` is sorted by `compare`.
- **`arr`** — the sorted array.
- **`lo`** — inclusive lower bound.
- **`hi`** — exclusive upper bound.
- **`compare`** — the same comparator `arr` is sorted by.
- **Returns** the count, clamped to 0 when `hi` compares less than `lo`.

#### `sum`

```lin
val sum = (arr: Int32[]): Int32
val sum = (arr: Int64[]): Int64
val sum = (arr: Float64[]): Float64
val sum = (arr: Int8[]): Int8
val sum = (arr: Int16[]): Int16
val sum = (arr: UInt8[]): UInt8
val sum = (arr: UInt16[]): UInt16
val sum = (arr: UInt32[]): UInt32
val sum = (arr: UInt64[]): UInt64
val sum = (arr: Float32[]): Float32
val sum = (arr: Number[]): Number
```

Sum the elements of `arr`.
- **`arr`** — an array of numeric elements.
- **Returns** the sum (`0` for an empty array).
There is one native typed-fold overload per numeric element type; a non-numeric element type
(`String[]`, `Int32[][]`, ...) is a compile-time error. The `Number[]` overload serves
`Number`-generic callers; its seed is derived from the elements so it takes the instantiated width.

#### `product`

```lin
val product = (arr: Int32[]): Int32
val product = (arr: Int64[]): Int64
val product = (arr: Float64[]): Float64
val product = (arr: Int8[]): Int8
val product = (arr: Int16[]): Int16
val product = (arr: UInt8[]): UInt8
val product = (arr: UInt16[]): UInt16
val product = (arr: UInt32[]): UInt32
val product = (arr: UInt64[]): UInt64
val product = (arr: Float32[]): Float32
val product = (arr: Number[]): Number
```

Multiply the elements of `arr` together.
- **`arr`** — an array of numeric elements.
- **Returns** the product (`1` for an empty array).
There is one native typed-fold overload per numeric element type; a non-numeric element type
(`String[]`, `Int32[][]`, ...) is a compile-time error. The `Number[]` overload serves
`Number`-generic callers; its seed is derived from the elements so it takes the instantiated width.

#### `min`

```lin
val min = <T>(arr: T[]): T
```

Find the smallest element of `arr` by natural `<` ordering.
- **`arr`** — a non-empty array of comparable elements.
- **Returns** the minimum element.

#### `max`

```lin
val max = <T>(arr: T[]): T
```

Find the largest element of `arr` by natural `>` ordering.
- **`arr`** — a non-empty array of comparable elements.
- **Returns** the maximum element.

#### `minBy`

```lin
val minBy = <T>(arr: T[], keyFn: (T) => Number): T
```

Find the element with the smallest key under `keyFn`.
Takes a key function like `sortBy`, but keys must be numbers.
- **`arr`** — a non-empty array.
- **`keyFn`** — maps an element to a `Number` key, compared with `<`; checked against the element type.
- **Returns** the element whose key is smallest (the first such element on a tie).

#### `maxBy`

```lin
val maxBy = <T>(arr: T[], keyFn: (T) => Number): T
```

Find the element with the largest key under `keyFn`.
Takes a key function like `sortBy`, but keys must be numbers.
- **`arr`** — a non-empty array.
- **`keyFn`** — maps an element to a `Number` key, compared with `>`; checked against the element type.
- **Returns** the element whose key is largest (the first such element on a tie).

#### `append`

```lin
val append = <T>(arr: T[], item: T): T[]
```

Append `item` to the end of `arr`, returning a new array (does not mutate `arr`). A flat array
(e.g. `UInt8[]`) stays flat; a tagged `AnyVal[]` stays tagged.
- **`arr`** — the source array; its element type pins `T` for element checking.
- **`item`** — the element to append; must be assignable to `T` (`append(intArr, "s")` is a compile error).
- **Returns** a new `T[]` with `item` appended.

#### `prepend`

```lin
val prepend = <T>(arr: T[], item: T): T[]
```

Prepend `item` to the front of `arr`, returning a new array (does not mutate `arr`). Preserves
flatness like `append`.
- **`arr`** — the source array; its element type pins `T`.
- **`item`** — the element to prepend; must be assignable to `T`.
- **Returns** a new `T[]` with `item` at the front.

#### `scan`

```lin
val scan = <T, U>(arr: T[], init: U, f: (U, T) => U): U[]
```

Like `reduce`, but return every intermediate accumulator value, including `init`.
- **`arr`** — the array to fold over.
- **`init`** — the initial accumulator (also the first output element); pins the accumulator type `U`.
- **`f`** — `(acc, item) => acc'` folding step.
- **Returns** a `U[]` of length `length(arr) + 1`: `init` followed by each successive accumulator.

#### `groupBy`

```lin
val groupBy = <T>(arr: T[], keyFn: (T) => String): { String: T[] }
```

Group elements into buckets by a string key (a global, hashed grouping).
- **`arr`** — the array to group.
- **`keyFn`** — maps each element to its `String` group key.
- **Returns** a `{ String: T[] }` map from key to the elements with that key, each group in source order.

#### `countBy`

```lin
val countBy = <T>(arr: T[], keyFn: (T) => String): { String: Int32 }
```

Count elements by a string key.
- **`arr`** — the array to count over.
- **`keyFn`** — maps each element to its `String` bucket key.
- **Returns** a `{ String: Int32 }` map from key to the number of elements with that key.

#### `findIndex`

```lin
val findIndex = <T>(arr: T[], f: (T, Int32) => Boolean): Int32
```

Index of the first element for which `f` returns `true` (the index-returning sibling of `find`).
- **`arr`** — the array to scan.
- **`f`** — predicate `(item, index?) => Boolean`; the trailing 0-based `Int32` index is optional.
- **Returns** the index of the first match, or `-1` if none match.

#### `findLast`

```lin
val findLast = <T>(arr: T[], f: (T, Int32) => Boolean): T | Null
```

Find the last element for which `f` returns `true`.
- **`arr`** — the array to scan.
- **`f`** — predicate `(item, index?) => Boolean`; the trailing 0-based `Int32` index is optional.
- **Returns** the last matching element, or `null` if none match (typed `T | Null`).

#### `findLastIndex`

```lin
val findLastIndex = <T>(arr: T[], f: (T, Int32) => Boolean): Int32
```

Index of the last element for which `f` returns `true`.
- **`arr`** — the array to scan.
- **`f`** — predicate `(item, index?) => Boolean`; the trailing 0-based `Int32` index is optional.
- **Returns** the index of the last match, or `-1` if none match.

#### `dedupBy`

```lin
val dedupBy = <T, K>(arr: T[], f: (T) => K): T[][]
```

Group consecutive elements with the same key into sub-arrays (maximal runs of adjacent
equal-keyed elements, in order). The positional analogue of `groupBy` (which is global and hashed).
- **`arr`** — the array to scan.
- **`f`** — maps each element to its (comparable) run key `K`.
- **Returns** a `T[][]` of the consecutive runs (`[]` for an empty input).
