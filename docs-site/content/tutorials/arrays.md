# Arrays & Iteration

Lin's array model is built on JSON arrays. The iterable combinators (`map`, `filter`, `reduce`, `for`, `while`, `find`, `range`, …) live in the [`std/iter`](/stdlib/iter.html) module, while array-shaped operations (`push`, `slice`, `sort`, `sum`, …) live in [`std/array`](/stdlib/array.html). The same combinator names work over arrays, iterators, **and** [streams](/stdlib/stream.html) — see [iterating over streams](#iterating-over-streams) below.

## Array literals

```lin
val numbers = [1, 2, 3, 4, 5]
val words = ["apple", "banana", "cherry"]
val empty: Int32[] = []
```

Array types are written `T[]` for an unbounded array of `T`.

## Importing iteration and array functions

The combinators come from `std/iter`; array-shaped operations like `sort`/`sortBy` come from `std/array`:

```lin
import { map, filter, reduce, for, range, find, some, every } from "std/iter"
import { sort, sortBy } from "std/array"
```

## `map` — transform each element

```lin
val doubled = [1, 2, 3].map(x => x * 2)
// [2, 4, 6]
```

## `filter` — keep matching elements

```lin
val evens = [1, 2, 3, 4, 5].filter(x => x % 2 == 0)
// [2, 4]
```

## `reduce` — fold to a single value

The accumulator comes first, then each element:

```lin
val total = [1, 2, 3, 4].reduce(0, (sum, x) => sum + x)
// 10

val longest = ["cat", "elephant", "dog"].reduce("", (acc, word) =>
  return if word.length() > acc.length() then word else acc
)
// "elephant"
```

## `for` — iterate with side effects

```lin
import { print } from "std/io"
import { for } from "std/iter"

[1, 2, 3].for(x => print(x))
```

`for` returns `null`; it is used for side effects.

## Passing functions directly

A combinator's callback is just a function value, so wherever a named function already does what you want, pass it directly instead of wrapping it in a lambda:

```lin
import { print } from "std/io"
import { for, map } from "std/iter"

val square = (x: Int32) => x * x

["a", "b", "c"].for(print)        // same as .for(x => print(x))
[1, 2, 3, 4].map(square)          // same as .map(x => square(x)) — [1, 4, 9, 16]
```

This works because functions are first-class values. It also tolerates an arity mismatch in the callback's favour: the combinators pass each element *and* its 0-based index (`for`'s callback is `(T, Int32) => Null`), but a one-argument function like `print` simply ignores the extra index. So `.for(print)` and `.for(x => print(x))` are equivalent — both receive the element and discard the index.

## `range` — integer ranges

```lin
import { print } from "std/io"
import { range, for, map } from "std/iter"

range(0, 5).for(i => print(i))
// 0 1 2 3 4

val squares = range(1, 6).map(i => i * i)
// [1, 4, 9, 16, 25]
```

## Chaining pipelines

Because dot syntax makes the left value the first argument, you can chain operations naturally:

```lin
import { print } from "std/io"
import { map, filter, reduce } from "std/iter"

val result = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
  .filter(x => x % 2 == 0)
  .map(x => x * x)
  .reduce(0, (sum, x) => sum + x)

print(result)   // 220
```

## `find` — first matching element

Returns the first element for which the predicate returns true, or `null`:

```lin
val first = [1, 3, 5, 6, 7].find(x => x % 2 == 0)
// 6
```

## `some` and `every`

```lin
[1, 2, 3].some(x => x > 2)    // true
[1, 2, 3].every(x => x > 0)   // true
[1, 2, 3].every(x => x > 1)   // false
```

## `while` — conditional iteration

`while` (from `std/iter`) comes in **two forms**.

**Over an iterable** — `while(iterable, predicate)` walks the items **while the predicate holds**, stopping as soon as the predicate returns `false` (or at exhaustion). It is the eager, short-circuiting sibling of `takeWhile`, and runs for side effects (it returns `null`):

```lin
import { print } from "std/io"
import { while } from "std/iter"

[1, 2, -3, 4].while(x =>
  print(x)
  return x >= 0
)
// prints 1, 2, -3 — the body runs on -3, then the predicate (x >= 0) is false, so it stops before 4
```

The predicate *is* the loop body: each statement runs and the value you `return` is the boolean that decides whether to continue. Like the other combinators, it also receives the 0-based index as an optional second argument (`(x, i) => …`).

**Condition-only** — `while(() => Boolean)` takes a zero-argument closure and loops **while it returns `true`**, with no underlying collection. This is the classic imperative `while (cond) { … }`, typically advancing a `var` until a data-dependent stop:

```lin
import { print } from "std/io"
import { while } from "std/iter"

var n = 1
while(() =>
  print(n)
  n = n * 2
  return n < 100
)
// prints 1 2 4 8 16 32 64
```

The condition-only form is pure-Lin tail recursion under the hood, so it runs in **constant stack** no matter how many times it loops — there is no recursion-depth limit to worry about.

Over a [`Stream`](#iterating-over-streams), the iterable form `while(stream, predicate)` is a lazy **terminal** that drives the stream one item at a time and gains an `| Error` arm, like the other stream terminals.

## `sort` and `sortBy`

`sort` takes a **comparator**, a function of two elements that returns a negative number, zero or a positive number:

```lin
[3, 1, 4, 1, 5].sort((a, b) => a - b)
// [1, 1, 3, 4, 5]
```

`sortBy` takes a **key function**, a function of one element that returns the value to sort on:

```lin
val people = [
  { "name": "Charlie", "age": 35 },
  { "name": "Alice", "age": 30 },
  { "name": "Bob", "age": 25 }
]

val sorted = people.sortBy(p => p["name"])
// Alice, Bob, Charlie
```

Keys can be numbers, strings, booleans (`false` first) or arrays. Arrays compare element by element, so returning a tuple sorts by several fields:

```lin
val staff = [
  { "first": "Cara", "last": "Smith" },
  { "first": "Ann", "last": "Jones" },
  { "first": "Bob", "last": "Smith" }
]

val byName = staff.sortBy(p => [p["last"], p["first"]])
// Ann Jones, Bob Smith, Cara Smith
```

Both are stable. Use `sortBy` to sort ascending by a field, or by several fields with a tuple key. It is shorter, and it computes each key only once. Use `sort` for descending strings or any custom order (a numeric field can be sorted descending with `sortBy(p => -p["age"])`). Objects have no ordering, so an object key is a compile-time error. See the [`sort`](/stdlib/array.html#sort) and [`sortBy`](/stdlib/array.html#sortby) reference for more.

## Mutating arrays: `push`

`push` appends to an array in place (one of the few mutating operations):

```lin
val xs: Int32[] = []
xs.push(1)
xs.push(2)
xs.push(3)
// xs is now [1, 2, 3]
```

## `length`

```lin
import { length } from "std/array"

length([1, 2, 3])   // 3
length([])          // 0
```

## Iterating over streams

The `std/iter` combinators dispatch on the **type of the receiver**. Over an array or an iterator they run **eagerly** and return a new array. Over a [`Stream`](/stdlib/stream.html) — a lazy, fallible sequence over a file, socket, or other OS resource — the *same* names run **lazily**, one item at a time, with bounded memory:

```lin
import { drop, take, map, reduce } from "std/iter"
import { readStream } from "std/stream"

// Drop the header, take 4 records, sum each line's length — lazily, one line at a time:
val total = readStream("data.csv")
  .lines()                      // Stream<String>
  .drop(1)                      // Stream<String>  (lazy adapter — reads nothing yet)
  .take(4)                      // Stream<String>  (lazy adapter)
  .map(line => length(line))    // Stream<Int32>
  .reduce(0, (acc, n) => acc + n)   // Int32 | Error  (terminal — drives the stream)
```

The adapters (`drop`/`take`/`map`/…) build a lazy pipeline and read nothing; a **terminal** combinator (`reduce`/`for`/`find`/…) drives it. Because a stream read can fail mid-traversal, a terminal over a stream gains an `| Error` arm, so you handle the failure once, at the end:

```lin
match total
  is Error => print("read failed: ${total["message"]}")
  else     => print("sum = ${total}")
```

A stream is single-use (affine): a combinator that routes to a stream consumes it, so a pipeline can be driven only once. See [`std/iter`](/stdlib/iter.html) for the eager/lazy dispatch rules and [`std/stream`](/stdlib/stream.html) for stream sources, sinks, and lifetime.
