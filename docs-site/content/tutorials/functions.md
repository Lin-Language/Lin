# Functions

Functions are first-class values in Lin. They are defined with arrow syntax and can be passed around, stored in variables, and returned from other functions.

## Basic function syntax

```lin
val add = (a: Int32, b: Int32): Int32 =>
  return a + b
```

The return type annotation is optional — Lin can infer it:

```lin
val add = (a: Int32, b: Int32) => a + b
```

Single-expression functions can go on one line.

## Multi-line function bodies

A function body with multiple statements uses indentation. A body of several statements returns a value with `return`, as in a JavaScript arrow function with braces:

```lin
import { print } from "std/io"

val total = (price: Float64, qty: Int32): Float64 =>
  val subtotal = price * qty
  val tax = subtotal * 0.2
  return subtotal + tax
```

A single-expression body returns its expression implicitly, even when it is written on its own indented lines, so `return` is only needed in bodies of several statements. A body that ends without a `return` returns `Null`. `return` may appear earlier in the body to leave the function early, and a bare `return` returns `Null`:

```lin
val safeDivide = (a: Int32, b: Int32): Int32 | Null =>
  if b == 0 then return null
  return a / b
```

## Calling functions

```lin
val result = add(3, 4)   // 7
```

## Dot application

Lin uses dot notation as an alternative calling convention where the value on the left becomes the first argument:

```lin
import { toUpper } from "std/string"

val shout = "hello".toUpper()   // "HELLO"
// same as: toUpper("hello")
```

This makes chaining natural:

```lin
import { trim, toUpper } from "std/string"

val result = "  hello world  "
  .trim()
  .toUpper()
```

## Partial application

To partially apply a function — supply some arguments now and get back a function
awaiting the rest — add an **explicit trailing comma** after the arguments you provide:

```lin
val add = (a: Int32, b: Int32) => a + b

val addTen = add(10,)    // a function: (Int32) => Int32
val result = addTen(5)   // 15
```

The trailing comma is what marks the call as partial. Without it, `add(10)` is a
complete call that's missing an argument — an error, unless the omitted parameter
has a default value.

## Optional parameters

A parameter can declare a default with `= expr` after its type. Such a parameter is
optional: a complete call may leave it out, and the default fills in.

```lin
import { print } from "std/io"

val greet = (name: String, greeting: String = "Hello"): String =>
  return "${greeting}, ${name}!"

print(greet("World"))         // Hello, World!
print(greet("World", "Hi"))   // Hi, World!
```

Optional parameters must come last — once a parameter has a default, every parameter
after it must too. A default can reference parameters declared before it, so defaults
can chain:

```lin
val box = (w: Int32, h: Int32 = w, area: Int32 = w * h): Int32 => area

box(4)        // h = 4, area = 16
box(4, 3)     // area = 12
box(4, 3, 99) // area = 99
```

A complete call still has to supply the required (non-defaulted) parameters; omitting
those is an error. And remember the distinction from partial application: `greet("World")`
*fills* the default, while `greet("World",)` — with the trailing comma — *curries*,
returning a `(String) => String` that still expects `greeting`.

## Recursion

A `val` function can reference itself by name:

```lin
import { print } from "std/io"

val factorial = (n: Int32): Int32 =>
  return if n == 0 then 1
  else n * factorial(n - 1)

print(factorial(10))
```

## Tail-call optimisation

Lin performs TCO for direct self-recursive calls in tail position. Accumulator-style recursion runs in constant stack space:

```lin
val fib = (n: Int32, a: Int32, b: Int32): Int32 =>
  return if n == 0 then a
  else fib(n - 1, b, a + b)

val result = fib(1000, 0, 1)   // no stack overflow
```

## First-class functions

Functions are values. Store them, pass them, return them:

```lin
import { map } from "std/iter"

val double = (x: Int32) => x * 2
val nums = [1, 2, 3, 4]
val doubled = nums.map(double)   // [2, 4, 6, 8]
```

Inline (anonymous) functions work too:

```lin
val doubled = [1, 2, 3].map(x => x * 2)
```

Passing a named function directly (`nums.map(double)`) rather than wrapping it in a lambda (`nums.map(x => double(x))`) is the point-free style — see [passing functions directly](/tutorials/arrays.html#passing-functions-directly) for when the two are equivalent.

## Overloading

Several functions can share one name, distinguished by their parameter types. The compiler picks which one a call means from the static types of the arguments — at compile time, with no runtime dispatch:

```lin
import { print } from "std/io"
import { toString } from "std/string"

type Circle = { "radius": Float64 }
type Rect = { "width": Float64, "height": Float64 }

val area = (c: Circle): Float64 => 3.14159 * c["radius"] * c["radius"]
val area = (r: Rect): Float64 => r["width"] * r["height"]

val c: Circle = { "radius": 2.0 }
val r: Rect = { "width": 3.0, "height": 4.0 }

print(toString(area(c)))   // picks area(Circle)
print(toString(area(r)))   // picks area(Rect)
```

Resolution looks at **all** the argument types, not just the first — so `encode(s)` and `encode(n)` below select different overloads:

```lin
import { print } from "std/io"
import { toString } from "std/string"

val encode = (s: String): String => "str:${s}"
val encode = (n: Int32): String => "int:${toString(n)}"

print(encode("hi"))   // str:hi
print(encode(42))     // int:42
```

Two overloads can never have the same parameter types — the return type is not consulted. A call whose argument types match no overload, or match several with no clear winner, is a compile error (`no matching overload` / `ambiguous call`).

See the [functions reference](/reference/functions.html) for the full resolution rules.

## Closures

Functions capture their enclosing scope:

```lin
val makeAdder = (n: Int32) =>
  return (x: Int32) => x + n

val addFive = makeAdder(5)
val result = addFive(3)   // 8
```

`var` bindings are captured by reference — all closures over the same `var` share the same mutable cell:

```lin
val makeCounter = () =>
  var count = 0
  return () =>
    count = count + 1
    return count

val counter = makeCounter()
counter()   // 1
counter()   // 2
counter()   // 3
```

## Generic functions

A function can declare type parameters in angle brackets before its argument list. They let one function work over many types while keeping the relationship between argument and result types precise:

```lin
import { print } from "std/io"
import { toString } from "std/string"

val identity = <T>(x: T): T => x

print(toString(identity(42)))   // 42
print(identity("hello"))        // hello
```

Type parameters are inferred from the arguments at each call site — you don't write them explicitly when calling. Use several when the types relate to each other:

```lin
val pair = <A, B>(a: A, b: B): { "first": A, "second": B } =>
  return { "first": a, "second": b }

val firstOf = <T>(xs: T[]): T => xs[0]

print(firstOf([10, 20, 30]))    // 10
print(firstOf(["a", "b"]))      // a
```

Here `firstOf` guarantees its result has the same element type as the array it was given — an `Int32[]` in, an `Int32` out. See the [Types reference](/reference/types.html#generic-types) for generic *type* declarations (`type Result<T, E> = ...`) and variance.
