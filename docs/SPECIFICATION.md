# Lin Language Specification

> **About this document.** This is the normative specification for **Lin**, a
> small, expression-based language built around strict JSON data, structural
> typing, first-argument function application, destructuring, pattern matching,
> opaque iterator/runtime types, and value-based error handling. Where this
> document describes behaviour, it describes what the reference implementation
> (`lin build`, the Rust workspace under `crates/`) actually does today; planned
> but unimplemented features are collected in Appendix B. The standard-library
> reference lives in a separate document, `docs/STDLIB.md`; the rationale for
> non-obvious implementation choices lives in `docs/DECISIONS.md`.

---

# Part I — Overview

## 1. Introduction

### 1.1 Purpose

Lin is a small expression-based programming language built around strict JSON
data, structural typing, first-argument function application (dot syntax),
destructuring, pattern matching, opaque iterator/runtime types, and value-based
error handling.

The design goal is to keep the language surface small while supporting practical
programming with JSON-shaped data and functional-style pipelines.

### 1.2 Design Principles

1. Everything is an expression.
2. Runtime data values are strict JSON values, plus opaque runtime values such as functions, iterators, and modules.
3. JSON object keys are strings and must be quoted in object literals.
4. There are no semicolons.
5. Whitespace and indentation are significant.
6. Types are structural by default.
7. Errors are ordinary values, usually represented with union types.
8. There are no classes.
9. Behaviour is expressed with functions, closures, partial application, and opaque runtime protocols.
10. Pattern matching is the primary way to consume union types.

---

# Part II — Lexical Structure

## 2. Lexical Structure

### 2.1 Comments

Only line comments are supported. They begin with `//` and continue to the end of the line. There are no block comments.

```txt
// This is a comment
val x = 1 // This is also a comment
```

### 2.2 Whitespace and Indentation

Indentation defines blocks. Indentation is always two spaces per level. Tabs are not permitted for indentation.

Source files use LF line endings. CRLF is rejected with a diagnostic; mixed line endings are an error.

Blank lines are permitted anywhere inside a block and do not affect block structure.

```txt
val add = (a: Int32, b: Int32) =>
  a + b
```

A block in expression position (a `val` initialiser, an `if` branch, a `match` arm) evaluates to its final expression. A function body of more than one statement is different: it produces a value only through `return` (§14.3).

```txt
val calculate = (x: Int32): Int32 =>
  val doubled = x * 2
  return doubled + 1
```

A logical line may continue on the next line when the continuation begins with `&&` or `||`. The continuation must be indented at least one level deeper than the start of the line; any deeper indent is acceptable. Multiple stacked continuations are allowed.

A line may not end with a binary operator: outside `()`, `[]` and `{}`, the right-hand side must be on the operator's line, and leaving it for the next line is a parse error. Inside those delimiters line breaks are free.

```txt
val isAdultBob = person["age"] >= 18
  && person["name"] == "Bob"
  && person["active"]
```

### 2.3 Identifiers

Identifiers are used for values, functions, type names, imports, destructuring bindings, and local bindings.

By convention, built-in and named types use `CamelCase`:

```txt
String
Boolean
Null
AnyVal
Int32
Float64
Iterator<T>
```

Value and function names usually use lower camel case:

```txt
substring
indexOf
parseInt32
```

### 2.4 Reserved Keywords

The core reserved keywords are:

```txt
val
var
type
export
if
then
else
match
is
has
when
import
as
foreign
return
null
true
false
```

`from` (the separator in `import { … } from "…"`), `replace` (§22.8) and `keyof` (§5.10) are contextual: they have their meaning only in that position and are ordinary identifiers everywhere else.

### 2.5 String Literals

Strings are delimited with double quotes (`"`).

```txt
val name = "Bob"
```

Strings may span multiple lines. Newlines inside the literal are preserved verbatim.

```txt
val poem = "Roses are red,
Violets are blue."
```

Everything between the quotes is kept, including the indentation of continuation lines. `std/string`'s `stripIndent` and `stripMargin` remove it when it is only there for layout (`docs/STDLIB.md`).

#### 2.5.1 Escape Sequences

Inside a string literal, the following escape sequences are recognised:

```txt
\"   double quote
\\   backslash
\n   newline
\r   carriage return
\t   tab
\0   null character
\u{HHHH}   unicode codepoint (1–6 hex digits)
```

#### 2.5.2 Interpolation

Strings support interpolation with `${ expression }`. The expression is evaluated in the surrounding scope and its result is converted to a string via `toString`. Interpolation is the only way to build strings from parts; `+` does not work on strings.

```txt
val name = "Bob"
val age = 42
val greeting = "Hello ${name}, you are ${age + 1} next year"
```

Because the compiler sees all parts of an interpolated string as a single AST node, it can compute the total length and allocate exactly once, with no intermediate allocations.

Interpolated expressions can themselves contain string literals, function calls, and arbitrary expressions, but they cannot span multiple statements.

A literal `$` is written `\$` when followed by `{`. A literal `${` not intended as interpolation is written `\${`.

### 2.6 Numeric Literals

Integer literals may be written in:

```txt
42        decimal
0xFF      hexadecimal
0b1010    binary
0o755     octal
1_000_000 underscores as visual separators (no semantic effect)
```

Floating-point literals may include an exponent and underscores:

```txt
3.14
3.14e2
1_000.5
6.022e23
```

A literal may carry an explicit type suffix to override default inference:

```txt
42i8       Int8
42u32      UInt32
3.14f32    Float32
3.14f64    Float64
```

Without a suffix, integer literals default to `Int32` and floating-point literals default to `Float64`, subject to context-driven inference (see §21).

A literal must have a value of its type, or it is a compile-time error that names the literal and, for an integer type, its range. No literal is truncated or wrapped. This holds in every radix: `0x100u8`, `128i8`, `-1u8` and an integer above 18446744073709551615 are errors, as is a floating-point literal too large for its type (`1e999`). An integer literal above the largest `Int64` is a `UInt64`. A negated `u64` literal no larger than 9223372036854775808 is the `UInt64` with the same bits: `-5u64` is 18446744073709551611.

### 2.7 Negative Literals and Leading `-`

A leading `-` is part of a numeric literal when:

1. there is no whitespace between the `-` and the digits, and
2. the previous token cannot end an expression (i.e., it is one of `(`, `,`, `=`, `=>`, `:`, an operator, or a keyword such as `then`, `else`, `is`, `has`, `when`).

Otherwise the `-` is parsed as the binary subtraction operator.

```txt
val temperature: Int32 = -5      // literal
val delta: Int32 = x - 5          // subtraction
val passed = f(-5, x - 3)         // first: literal; second: subtraction
```

A leading `-` on a **non-literal** expression is syntactic sugar for subtraction from zero: `-x` parses as `0 - x` (ADR-004). It is not a distinct unary operator — there is no negation node in the AST and no separate negation typing rule; `-x` is exactly the binary subtraction `0 - x` and obeys the same numeric typing. Both spellings are equivalent:

```txt
val negated = -x        // sugar for 0 - x
val negated = 0 - x     // explicit
```

The two genuine prefix unary *operators* are bitwise `~` (§27.2) and logical `!` (§8.1). Leading `-` is desugared at parse time and so is not counted among them.

---

# Part III — Types

## 3. Values

### 3.1 Primitive Values

```txt
val name: String = "Bob"
val active: Boolean = true
val missing: Null = null

val count: Int32 = 42
val total: UInt64 = 9000000000
val ratio: Float64 = 3.14
```

The value `null` has type `Null`.

### 3.2 Numeric Types

The language has explicit numeric families. The implemented families are:

```txt
Int8   Int16   Int32   Int64
UInt8  UInt16  UInt32  UInt64
Float32  Float64
```

Floating-point families follow IEEE 754 and are always signed; there is no `UFloat`. Non-negativity of a float is a runtime invariant, not a type-level one — enforce it with validation if needed.

> **Note.** Only `Float32` and `Float64` exist. `Float8` and `Float16` are not implemented and are not resolvable type names. Integer families span 8/16/32/64-bit signed and unsigned.

The name `Number` is a **numerically-bounded generic type parameter**, enforced at compile time with
zero runtime cost (ADR-008, which reverses the earlier "conceptual union" treatment). A parameter
(or return) annotated `Number` means "this must be a number"; it is sugar for an implicit
`<T: numeric>`:

```lin
val isEven = (x: Number) => x % 2 == 0
isEven(4)     // compiles & runs as Int32 (native srem) 
isEven(3.0)   // compiles & runs as Float64 (native frem)
isEven("hi")  // COMPILE ERROR: expected a numeric type (Number)
```

The body type-checks because the bound guarantees a numeric family (arithmetic is permitted on a
`Number`-typed operand). At each call site the concrete family flows in from the argument and the
compiler **monomorphizes** a specialized copy (`isEven$Int32`, `isEven$Float64`) that compiles to
the same native unboxed code as a hand-written concrete function — true parity, no boxing.

Each `Number` occurrence in a signature is its own independent bounded variable, so
`(a: Number, b: Number)` admits `a` and `b` at different families. A single call that combines two
distinct `Number` parameters at *different* families (e.g. `add(10, 2.5)` for
`(a: Number, b: Number) => a + b`) is **supported** and **widens exactly like concrete families**:
`add(10, 2.5)` yields `Float64` (`12.5`), `add(10, 2)` stays `Int` (both `Int32`), `add(1.5, 2.5)`
is `Float64`. The monomorphized `add$Int32_Float64` emits native `sitofp`+`fadd` — no boxing.

`Number` also works in **nested positions**: `Number[]` (an array element — homogeneous, one shared
bounded family per array) and combinator callbacks over it. For example
`(xs: Number[]) => xs.map((v: Number) => v * 2)` specializes the element family from the argument
(`f([1, 2, 3])` ⇒ `Int32`, `f([1.5, 2.5])` ⇒ `Float64`) and runs as a native unboxed loop. The
callback's `Number` parameter is tied to the array element it consumes.

A dynamic `AnyVal` value (direct or projected, e.g. `config["count"]`) **is accepted** at a `Number`
parameter, consistent with the `AnyVal → Int32` scalar coercion (ADR-009). It specializes to the
default `Int32` family and unboxes **unchecked** — an `AnyVal` holding a non-integer number unboxes as
garbage, the same accepted unsoundness as `val n: Int32 = jsonValue`. For a range-checked decode use
`Int32.fromJson(v)` (which returns `T | Error`).

`Number` also works in a **function-typed parameter**: `(f: (Number) => Number, x: Number) => f(x)`
specializes from its arguments (`app(v => v * 2, 3)` ⇒ `Int32`, `app(v => v * 2, 1.5)` ⇒ `Float64`).

`Number` is a constraint on a parameter or return, not a value type: `val n: Number = 3` is a
compile-time error (annotate the binding with a concrete family). See §21 for coercion and
inference rules.

### 3.3 Strict JSON Object Literals

Object literals use strict JSON syntax, with one shorthand extension.

Rules:

1. Keys must be quoted strings, **or** bare identifiers used as shorthand (see below).
2. Commas are required between fields.
3. Trailing commas are not allowed.
4. Runtime object values must be JSON-compatible.
5. An object literal may include spread elements of the form `...expr`. If `expr` evaluates to an object, its fields are copied in. If `expr` is `null` (or an absent/optional value that resolves to null), the spread contributes no fields — it is a no-op, not a runtime error. Fields and spreads are processed left-to-right. When the same key is written more than once (by spread or explicitly), the later value replaces the earlier one and the key keeps its first-occurrence position in iteration order. A spread copies one level: the nested objects and arrays are shared with the source (`deepClone` in `std/object` copies them too).

```txt
val person = {
  "name": "Bob",
  "age": 42,
  "active": true,
  "spouse": null
}

val older = { ...person, "age": 43 }
```

**Shorthand field syntax.** When a field's key and local variable name are identical, a bare identifier may be used:

```txt
val name = "Bob"
val age = 42
val obj = { name }                         // { "name": "Bob" }
val obj2 = { name, "active": true, age }   // { "name": "Bob", "active": true, "age": 42 }
```

A bare identifier in an object literal is syntactic sugar for `"ident": ident`. Shorthand fields, explicit key-value pairs, and spread expressions may appear in any order. A bare identifier followed by `:` (e.g. `{ name: "Bob" }`) is a compile-time error — use a quoted key.

**Computed keys — `[expr]: value`.** A key written in square brackets is evaluated at runtime. A
literal with at least one computed key builds an **index-signature map** `{ K: V }` (§5.1.1), never a
fixed record — the key set is not known statically:

```txt
val id = "b"
val m = { [id]: 1 }                      // type: { String: Int32 }

val n: Int32 = 7
val byNum = { [n]: "seven", 8: "eight" } // type: { Int32: String }

// Typical fold: count occurrences.
val nums: Int32[] = [1, 2, 2]
val empty: { Int32: Int32 } = {}
val freq = nums.reduce(empty, (acc, x) => { ...acc, [x]: (acc[x] ?? 0) + 1 })
```

- **Key type.** When the literal is checked against an expected map type (an annotation, a
  parameter, a return type), each computed key expression is checked against that map's key type
  `K` and each value against `V`; each spread must fit `{ K: V }` — a map with key type `K`,
  `Null`, or (for String keys) a non-empty record — whose values have EXACTLY type `V` (spread
  entries are copied without conversion, so `Int32` values do not fit an `Int64` map; a source
  with statically unknown value types — `{}`, a generic `T`, `AnyVal`, or a value of an anonymous
  record type (width subtyping may give it extra fields; named records and object literals are
  exact) — fits only
  `{ String: AnyVal }`). The same exactness applies to inferred maps: a spread whose values are
  narrower than the join `V` is an error. Otherwise `K` is inferred from
  the keys and spread sources: all `String`-typed (string keys, record or `AnyVal` spreads,
  `{ String: V }` spreads) → `{ String: V }`; all integer-typed → an integer-keyed map. With an
  integer-keyed spread, `K` is that spread's key type — every spread map must have the same key
  type, and every other key must fit it. Without one, `K` is the widening of the keys' integer
  types (`Int32` and `Int64` keys → `Int64`), or `Int32` for integer literals alone (`Int64` if a
  literal does not fit). Integer-literal keys must be in range for `K` (`300` or `-1` in a `UInt8`
  map is an error). `V` is the join of all value types, including spread maps' value types and the
  field types of spread records (or of every record in a spread union); a spread whose fields are
  not statically known (`AnyVal`, a generic `T`) makes `V` `AnyVal`. A spread whose type is the
  empty record `{}` or is not yet inferred (an unannotated accumulator) cannot fix the key kind —
  annotate it, e.g. `xs.reduce({}, (acc: { Int32: Int32 }, x) => { ...acc, [x]: 1 })`.
- **Key domain.** The key domain is that of index signatures (§5.1.1): a computed key of type
  `Float`, `Boolean`, a record, `AnyVal`, etc. is a compile-time error, as is mixing string keys and
  integer keys in one literal (including via a spread) and integer keys with no common integer
  type. A key whose type cannot be inferred (an unannotated lambda parameter) is an error —
  annotate it.
- **Order.** Like every object literal entry (rule 5 above), keys, computed keys and spreads apply
  left to right: `{ ...defaults, [k]: v }` overrides `defaults[k]`, while `{ [k]: v, ...defaults }`
  lets `defaults` win.
- **Records.** Because a computed key always produces a map, a literal with a computed key checked
  against a fixed record type (`{ "x": Int32 }`, a named record) is a compile-time error — use quoted
  keys for a record. Likewise, spreading a typed map (`{ ...m, "x": 1 }` with `m: { String: Int32 }`)
  produces a map, not a record.
- **Syntax.** `[expr]` in key position is distinct from an array literal: the brackets must contain
  exactly one expression. Any other key form (an interpolated string, `["a", "b"]`) is an error.

### 3.4 Arrays

Arrays use strict JSON array syntax.

```txt
val numbers = [1, 2, 3]
val names = ["Bob", "Alice"]
```

Two distinct *type* forms describe arrays — see §5.2 and §5.3.

## 4. Built-in Types

The following type names are resolvable in type-annotation position:

```txt
String
Boolean
Null
AnyVal
Error
Int8 Int16 Int32 Int64
UInt8 UInt16 UInt32 UInt64
Float32 Float64
Function
Iterator<T>
Shared<T>
TarEntry
```

plus any user-declared `type` alias (§5) and any `type` imported from another module (§22).

`AnyVal` (formerly `Json`; renamed in the representation reset — PERFORMANCE.md § Representation is determined by the type) is the **JSON-shaped dynamic top type**: arbitrary data whose shape is not statically known. It is the recursive union of every JSON-shaped value:

```txt
type AnyVal =
  | String
  | Boolean
  | Null
  | <any numeric family>
  | AnyVal[]
  | { ...AnyVal }    // any object whose values are AnyVal
```

The last form above is informal shorthand: an `AnyVal`-valued object is any object whose fields are themselves `AnyVal`. A *typed* index signature with a concrete value type does exist as real syntax — `{ String: T }` (§5.1.1).

`AnyVal` is **JSON-shaped and cannot smuggle an opaque handle**: `Stream<T>`, `Promise<T>`, `Shared<T>`, and `TarEntry` are rejected from widening into it (a live handle has RC/identity/serialization semantics a dynamic value type cannot honour). Code that must hold or forward an opaque or shape-agnostic value uses a **generic `<T>`** (a real type parameter *does* carry handles) or a **union** for a closed set — not `AnyVal`. There is intentionally no universal `Any` top type. A call of an `AnyVal` is therefore a compile-time error. A function value does not widen into `AnyVal` either, by any route: not by a store or `push` through an `AnyVal`, not as the result of a function literal whose context expects `AnyVal`, and not through a type parameter: a generic function that converts a `T` to `AnyVal` accepts data and is a compile-time error where `T` is, or holds, a function. `Iterator` currently still does.

`Error` is a built-in structural alias for the conventional error value `{ "type": "error", "message": String }` (§20). It composes in unions and is discriminated with `is Error`. As a structural alias it is **not** a sealed named record (§5.9.1): an `Error`-typed value may carry extra fields, and `is Error` permits them. Its `"type"` field is the literal `"error"`, the tag `is Error` tests at runtime; `is Error` also tests that `message` is a `String`, as `is` does for every named object type (§11.1), so `{ "type": "error", "message": { ... } }` in parsed data is not an `Error`. Because of the tag, so a record with any other tag (`{ "type": "parse", "message": ... }`) is not an `Error` and is a compile error where one is expected. Annotate a record bound to a `val` (`val e: Error = { "type": "error", ... }`) so its tag keeps the literal type instead of widening to `String`.

`Function` is an opaque type that accepts a function of any arity. `Iterator<T>` is the opaque runtime traversal type (§18). `Shared<T>` is the opt-in shared-mutable-state box used with the concurrency accessors (§24.7.1). `TarEntry` is a generation-stamped, refcounted handle to a single tar archive entry, minted by `std/archive.entries` (§27 / ADR-039). It is non-transferable across thread boundaries.

### 4.1 Conceptual vs. resolvable type names

Several names that appear in prose and in conceptual signatures are **not** resolvable type-annotation names in the current implementation. They describe sets of values or runtime kinds rather than nameable types:

| Name | Status | Use instead |
| --- | --- | --- |
| `Number` | a numeric bound, valid only as a parameter or return annotation (§3.2); not a value type | a concrete family (`Int32`, `Float64`, …) for a binding |
| `Iterable<T>` | conceptual ("arrays and iterators"); not resolvable | `Iterator<T>`, or `AnyVal[]` for arrays |
| `ThreadPool` | nominal opaque handle type from `std/async`; does not convert to `AnyVal` | `ThreadPool` (see §24.5) |
| `Worker<Msg, Reply>` | the nominal opaque `Worker` from `std/async`, parameterised by the handler's message and reply types (invariant; bare `Worker` is an error; does not convert to `AnyVal`) | `Worker<String, Int32>` (see §24.6) |

`Unknown` and `Never` are not built-in types.

## 5. Type Declarations

### 5.1 Object Types

Object types are JSON-shaped but are type syntax, not JSON values.

```txt
type Person = {
  "name": String,
  "age": Int32
}
```

#### 5.1.1 Index-Signature (Typed Map) Object Types

An object used as a *dictionary* — arbitrary, dynamically-computed string keys all mapping to the
same value type `T` — is typed with an **index signature**:

```txt
val counts: { String: Int32 } = {}
counts["apple"] = 3
val n = counts["apple"]      // type: Int32 | Null
```

The key type must be `String` — either written literally, or **named by a type alias that resolves
to `String`** (e.g. `type StopID = String` then `{ StopID: T }`). The key is written as a bare
identifier (not a quoted string — that is how the index-signature form is told apart from a fixed
record), and that identifier is resolved as a type expression: any alias that unfolds to `String` is
accepted, at any nesting depth and in any key position. The key type is
preserved as-written so the formatter round-trips the alias name. `String` is the only *underlying*
key type for the dynamic map form. `{ String: T }` reads "any number of string keys, each mapping
to `T`". It is a distinct type from a fixed-field record `{ "f": T, … }`: a value is *either* a
fixed record *or* an index-signature map, never both.

There is **no implicit `AnyVal` → `{ String: T }` coercion**, neither for a whole `AnyVal` value nor
for a map whose *values* are `AnyVal`: `{ String: AnyVal }` is **not** assignable to
`{ String: Int64 }` (and likewise `AnyVal[]` is not assignable to `Int64[]`), because assignment
does not convert the contents and they would be read back in the wrong representation (ADR-009).
Decode with `fromJson` or narrow each value. The reverse direction (`{ String: T }` → `{ String: AnyVal }`)
remains allowed.

**Numeric (integer) keys — `{ Int: T }`.** The key type may instead be an **integer family** (`Int8`…
`Int64`, `UInt8`…`UInt64`, or the `Int` alias), giving a hashmap keyed by an integer rather than a
string:

```txt
val seen: { Int32: Boolean } = {}
seen[42] = true
seen[1_000_000] = true        // sparse keys — no dense array allocated
val hit = seen[42]            // type: Boolean | Null
val miss = seen[7]            // → Null
```

Integer keys are stored as a raw `i64` inline in the hash slot (no per-key allocation, no pointer
chase), so an integer map is **faster and smaller** than a string map; key `0`, negatives, and large
sparse keys all work. Keys normalize to `i64` and compare by integer value (so an `Int32` index into
a `{ Int64: T }` map is accepted, mirroring numeric `==`). **`Float` keys are rejected** (equality is
a footgun), as are union/`AnyVal`/`Function`/handle key types. A map has exactly one key kind — you
cannot mix string and integer keys in one map. A map literal can also be built with runtime keys via
computed keys `{ [k]: v }` (§3.3); the key expression's type selects a string or integer map, and
an integer computed key is inserted as an integer key exactly like `m[k] = v`. Sealed-record and array key types are a planned
extension (a *structural* key kind: hash + compare the key's fields/elements — cheap to add once the
key-kind dispatch exists, O(fields) per access, paid only by struct-keyed maps); for *dense* `0..N`
indices prefer an array, not a map.

**Literal-union key — sugar for a fixed record.** When the key identifier instead resolves to a
**closed union of string literals** (or a single string-literal type), the `{ K: V }` form is
**sugar** for the fixed record with one field per literal, all of value type `V`:

```txt
type DayOfWeek = "Monday" | "Tuesday" | "Wednesday" | "Thursday" | "Friday" | "Saturday" | "Sunday"
type Calendar  = { DayOfWeek: Boolean }
// exactly equivalent to:
// type Calendar = { "Monday": Boolean, "Tuesday": Boolean, … , "Sunday": Boolean }
```

A closed union of **integer literals** behind an alias behaves the same way: `type K = 1 | 3` then
`{ K: V }` is sugar for the fixed record `{ "1": V, "3": V }` — it is *not* an integer-keyed map (use
`{ Int32: V }` for that). The key must be a type name: the inline form `{ 1 | 3: V }` is a
compile-time error (`an index-signature key must be a type name, not an integer literal`).

This is an ordinary fixed record (not a map): structurally identical to the hand-written form and
interchangeable with it. Indexing it by a key of the *same* literal union is **provably total** —
`calendar[dow]` has type `Boolean`, with no `| Null`, because every member of the union is a present
field (§7.1's missing-key `Null` cannot arise). A key identifier that resolves to neither `String`
nor a string-literal union is a compile-time error
(`Index-signature key type must be String or a union of string literals, but it resolves to …`).

Because the meaning of `{ K: V }` depends on what `K` resolves to — `String` ⇒ dynamic map,
string-literal union ⇒ fixed record — these two have different runtime representations; changing a
key alias from one to the other changes the type. See ADR-026.

- `m[k]` requires `k` to match the map's **key type** (`String` for a `{ String: T }` map, the
  integer family for a `{ Int: T }` map) and yields `T | Null` (a missing key is `Null`, consistent
  with the §7.1 safe-bracket rule). This holds for **every** key type: `String` and all eight
  integer families, including the compact unsigned-key maps (`{ UInt8: T }` and so on). A missing
  key reads back as `Null`, never as `0` or a stale value, even when `T` is itself a narrow scalar.
  The one refinement is flow narrowing. Inside `if m[k] != null then …`, or after a write
  `m[k] = v` where `m` and `k` are plain identifiers or string literals, a re-read of the *same*
  `m[k]` is narrowed to `T` until `m` or `k` is reassigned or a call intervenes. A different key
  expression is not narrowed. A key of the wrong kind — a numeric key into a `{ String: T }`
  map, or a string key into a `{ Int: T }` map — is a compile-time error; the read and write key
  rules are symmetric. For the *defaulted* read, `m[k] ?? default` uses the built-in null-coalescing operator
  `??` (§8.3); for a keyed default the dot-applicable `object.get(m, k, default)` (`std/object`)
  remains the convenience. Both give the default an independent type `D`, so the result is `T | D`
  (and `T | Null` when the default is omitted); a same-typed default collapses `T | D` to a bare `T`.
- `m[k] = v` requires `v : T` and `k` of the map's key type.
- An empty `{}` literal infers `{ String: T }` from its context (the annotated binding / return
  type, or — in a generic call — an explicitly annotated parameter of a lambda argument that shares
  the same type parameter, e.g. `nums.reduce({}, (acc: { String: Int32 }, id) => …)`). An
  **evidence-free** empty `{}` — no annotation, no contextual type, no contents — is a
  **compile error** (it cannot infer a value type); annotate it, e.g. `val m: { String: Int32 } =
  {}` or `val m: {} = {}` for a dynamic record. See ADR-012.
- A **non-empty** record literal `{ "k1": v1, "k2": v2, … }` (string-literal keys) likewise widens
  to `{ String: T }` whenever it is checked against that type and every value `vi` is assignable to
  `T` — the literal becomes a hashed map carrying those entries rather than a fixed record. This
  applies in any checked position, including a **nested field**: a field typed `{ String: T }`
  inside an enclosing record (e.g. `{ "headers": { String: String }, … }`) widens the literal given
  in that field position, transitively through intermediate record fields. (A literal with a
  non-string-literal/dynamic key is not widened — it defers to ordinary inference.)
- `keys(m) : String[]`, `values(m) : T[]`, `entries(m) : [String, T][]` are available via `std/object`. For a map of any key type `{ K: V }` they return `K[]`, `V[]` and `[K, V][]` in the native types (ADR-026).
- There is no implicit `AnyVal → { String: T }` coercion — convert an `AnyVal` value through
  `fromJson`/narrowing exactly as for any other concrete type (§7.2).
- An index-signature type cannot be used as the pattern of an `is`/`has` type test in v1 (its
  type form is not spellable in pattern position).

A `{ String: T }` value is backed at runtime by a hashed container giving **O(1) average**
lookup/insert. See ADR-026.

### 5.2 Array Types

The type of an unbounded array of `T` is written `T[]`.

```txt
val xs: Int32[] = [1, 2, 3]
val names: String[] = ["Bob", "Alice"]
```

`T[]` describes an array of any length whose every element has type `T`.

A non-empty array literal infers `T` from its contents (`[1, 2, 3] : Int32[]`). An **evidence-free**
empty array literal — a bare `[]` with no annotation, no contextual type, and no elements — cannot
infer its element type and is a **compile error**: annotate it, e.g. `val xs: Int32[] = []`. An
empty `[]` still works wherever context supplies the element type (an annotated binding, a typed
function parameter in argument position, a declared return type, a typed array element, or an
explicitly annotated parameter of a lambda argument in the same generic call, e.g.
`xs.reduce([], (acc: String[], x) => …)`). See ADR-012.

### 5.3 Fixed-Length Array Types

A type written as `[T1, T2, ..., Tn]` describes an array of exactly `n` elements, where each position has the corresponding type.

```txt
val pair: [String, Int32] = ["age", 42]
val triple: [String, Int32, Int32] = ["coords", 10, 20]
```

These are *not* tuples — they remain JSON arrays at runtime. The `[T1, T2, ...]` type form simply constrains length and positional element types at the type level.

A fixed-length array type is assignable to the corresponding unbounded type when all positional types are compatible. The reverse is not true.

A tuple stored under a list type (a `val` or `var` with a list type, a field, an element, a declared return, or a union
that no member of the tuple's own type accepts, which takes the list member that accepts it) becomes a new list holding
the same elements, so growing or writing the list leaves the tuple as it was. Records and other containers among the
elements are the same ones, not copies.

A tuple passed to a list parameter depends on what the function does with the parameter, itself or through the functions
it passes it on to:

- **It adds an element** (`push`): a compile error. A tuple's length is fixed. Pass a list of its own
  (`val list: T[] = t`).
- **It keeps the list** (stores or returns it) **and writes none of its elements**: it is given a new list, as above.
- **It only reads**: the call is as it would be for a list.
- **It writes elements**: the write reaches the tuple. A tuple of numbers or records is passed as a copy, so there the
  write would be lost and the call is a compile error. A write to a field of a record element reaches the tuple's record.
- **The function cannot be traced** (a function value, say): the call is accepted, and adding an element is a runtime
  fault, `cannot grow a tuple`, also where the function has kept the list and it is grown later.

### 5.4 Union Types

Union types use `|`.

```txt
val maybeName: String | Null = null
```

```txt
type Id = String | Int64
```

#### Record intersection (`&`)

Two **record** types may be combined with `&` to form the record containing **all** of both
operands' fields:

```txt
type Person = { "age": UInt8, "name": String }
type OldPerson = Person & { "wisdom": Boolean }
// OldPerson is { "age": UInt8, "name": String, "wisdom": Boolean }
```

`&` is **record-only** in this first cut: every operand must be an object/record type. It is
left-associative and composes — `A & B & C` merges all three. The result is an ordinary record
type with no special runtime representation; when bound to a named type declaration it is **sealed**
exactly as if the merged record had been written out in full (§5.9, named records are sealed).

Rules:

- A field present in more than one operand must have the **same** type in each (it is de-duplicated).
  Conflicting field types are a compile-time error: `intersection type has conflicting field "k": T1 vs T2`.
- A non-record operand (e.g. `Int32 & String`, or `&` with a union) is a compile-time error:
  `intersection \`&\` is only valid between record types`.
- `&` binds **tighter** than union `|` (matching TypeScript), so `A & B | C` parses as `(A & B) | C`.

See ADR-013.

### 5.5 Function Types

Function types use argument-list syntax followed by `=>`.

```txt
type Predicate<T> = (T) => Boolean
type Mapper<T, U> = (T) => U
type Reducer<T, U> = (U, T) => U
```

### 5.6 Generic Types

Generic type declarations use angle brackets.

```txt
type Result<T, E> =
  | { "type": "success", "value": T }
  | { "type": "failure", "error": E }
```

Generic type application also uses angle brackets.

```txt
type ParseInt32Result = Result<Int32, String>
```

**A generic function as a value.** A bare generic function used as a value takes its type from the context that fixes it: an annotated binding (`val p: (Int32) => Boolean = isError`, also inside nested function bodies and lambdas), an argument, a declared return. With no such context (`[isNull, isError]`, `if c then isError else isNull`, unannotated) there is nothing to instantiate it at, and `lin check` rejects it; annotate the target (`val fs: ((AnyVal) => Boolean)[] = [...]`) or call it directly.

**Inferring a type parameter inside a union.** When a parameter's type is a union of a type variable and concrete members (`T | Null`, `T | Error`, `(T | Null)[]`) and the argument is a union, the concrete members the two share cancel first and the variable binds the rest (ADR-017): `compact<T>(arr: (T | Null)[]): T[]` applied to an `(Int32 | Null)[]` binds `T = Int32`, and `<T>(x: T | String): T` applied to an `Int32 | String` binds `T = Int32`. With nothing shared, the variable binds the whole argument type.

**A generic function body must be valid for every instantiation (ADR-022, #508).** Inside its own
body, a type parameter `T` stands for *any* type the caller may choose. So the body may pass a `T`
value where the target is that same `T` (a `T`, `T | Null` or `(T) => U` parameter of a generic
callee, a `T`-typed field), `AnyVal`, or another generic function; compare it with `==`/`!=`, or
order two values of the same `T`. It is a compile error to use a `T` as anything else: a concrete
type, a different type parameter, or `T[]`; to use a concrete value (a literal, a default) as a `T`;
to apply any other operator to it; or to call it. A `Number` parameter (§3.2) permits arithmetic,
and widens into a concrete integer target (contextual integer widening, §21, ADR-019). These errors are
reported at the generic definition:

```txt
val f = (r: { "a": Int32 | Null }): Int32 => r["a"] ?? 0
val g = <T>(x: T): Int32 => f(x)               // error: `T` can be any type, `f` wants a record
val h = <T>(x: T): Int32 => x + 1              // error: `+` on an unbounded type parameter
val n = <T>(x: T): T => 1                      // error: the caller chooses `T`, `1` is an `Int32`
val k = (x: Number): Number => x + 1           // ok: the `Number` bound permits arithmetic
val m = <T>(x: T): T | Null => x               // ok: the target is generic
```

As a backstop, `lin build` re-checks every specialisation after its type parameters are
substituted (call arguments, returns, bindings, literal entries, branches, operator operands and
numeric conversions). A specialisation that does not type-check is a compile error at the call that
instantiates it, naming the type arguments, so an instantiation that is ill-typed at one of those
points never reaches code generation: with `val f = (x: Number): Int32 => x`, `f(2)` builds but
`f(2.5)` is an error, because a `Float64` has no conversion to `Int32`. The numeric rules are
those of §21 applied at the instantiated types: a value only flows into a slot it widens into
losslessly, so `f(big)` with `big: Int64` is an error too (implicit narrowing), at every call that
instantiates it. Arithmetic itself still runs at its operands' width and wraps (§21, ADR-019).
The re-check does not retype literals. They keep the type the generic body gave them, so
`if n > 0 then n else 300` is still an `Int32` join. A mismatch that comes only from a literal
is not reported (an `if`/`match` result type chosen by a literal branch, or an integer literal
operand's widening). An
ordering (`<`, `<=`, `>`, `>=`) between two values of one type parameter is an error for an
instantiation at a type that has no ordering (§28.10: only numbers and strings are ordered), so
`sort`/`min` over a record or array element type is rejected rather than answering meaninglessly.
A `match` arm that cannot apply to an instantiation (`is Int32` when `T = String`) is
dropped from it. Indexing, field access, destructuring and spreading (`{ ...x }`, `[...xs]`) a `T`
remain dynamic, as on `AnyVal`: `x["a"]` on a `T` that is not a record yields `null`, and a spread
copies whatever entries the instantiated value has.

Outside its own body, a type parameter is not rigid: passing a generic function by name where a
concrete function type is expected instantiates it there (ADR-017), and an argument-less type
parameter left over at a call (`E` in `val r: Result<Int32, String> = ok(1)`) is inferred from the
context as before.

### 5.7 Type Expression Precedence

Type-expression operators bind in this order, tightest first:

```txt
1. T[]  /  T[K]        (postfix array / indexed access)
2. Generic<T1, T2>     (postfix generic application)
3. keyof T             (prefix key-set operator)
4. (T1, T2) => U       (function arrow)
5. T & U               (record intersection)
6. T | U               (union)
```

So `Int32 | String[]` parses as `Int32 | (String[])`, `(Int32) => String[]` parses as `(Int32) => (String[])`, and `A & B | C` parses as `(A & B) | C` (`&` binds tighter than `|`). `keyof` takes a postfix-type operand, so `keyof T[]` parses as `keyof (T[])`. Parenthesise to disambiguate where the surface reading is unclear. Diagnostics print types with the same rules (`(Int32 | Null)[]`, `((Int32) => Int32) | Null`).

**Array types in expression position.** An expression followed by an empty `[]` is never an index (an index needs a key), so when the expression spells a type — a type name, a literal, `null`, an earlier `T[]`, or a parenthesised `|` / `&` combination of those — it is read as that array type: `StopId[]`, `Int32[][]`, `(Int32 | Null)[]`, `("a" | "b")[]`. The only place such a type expression is valid is as the target of `fromJson` (`StopId[].fromJson(v)`, `fromJson(StopId[], v)`; `std/json`); anywhere else it is a compile error. Fixed-array, generic and bare union targets still need a `type` alias.

### 5.8 Variance

Generic types are **covariant** in their parameters where they appear in producer position (return type, iterators), and **contravariant** in consumer position (function arguments). Mutable containers (arrays and maps) are the exception: they are invariant in their element type.

Concretely:

- **Arrays and maps are invariant in their element/value type** (simplification stage 7). `Person[]` is NOT assignable to `AnyVal[]`, and `{ String: Person }` is NOT assignable to `{ String: AnyVal }`: a typed container is never viewed in place at another element type. The WHOLE container may still be passed where `AnyVal` is expected (`val x: AnyVal = people`), a fresh literal adopts the expected element type (`val xs: AnyVal[] = [1, "a"]`), and code that accepts any array is written generically (`<T>(xs: T[])`).
- **Arrays and maps are invariant in their numeric element/value type** (ADR-020). They are mutable, so `UInt8[]` is NOT assignable to `Int32[]`, and `{ String: UInt8 }` is NOT assignable to `{ String: Int32 }`: the receiver could write `1000` through the wider view and leave the narrow container holding an out-of-range value. Widen with an explicit copy (`.map(...)`, `fromEntries`) or change the declared type. Fresh literals are unaffected (`val xs: Int32[] = [1, 2]` checks the literal against the expected type; nothing is aliased). Passing an `Int32[]` to `AnyVal` (the whole value) is still allowed.
- **Record fields are likewise invariant in their numeric type** (ADR-020), at any depth (nested records, records inside arrays/maps, union members). `{ "x": UInt8 }` is NOT assignable to `{ "x": Int32 }`, since writing `1000` through the wider alias would leave the narrow field out of range. Width subtyping on extra fields is unchanged (`{ "x": Int32, "y": String }` is assignable to `{ "x": Int32 }`), as are fresh literals checked against an expected type. Convert explicitly (build a new record with `toInt32(...)`) or change the declared type.
- **A looser view of an array or map is accepted only where nothing can write through it.** A `String[]` is assignable to `(Int32 | String)[]` (and `{ String: String }` to `{ String: String | Int32 }`) by plain subtyping of the element, but the two are the same array, so `push(xs, 42)` or `xs[0] = 42` through the looser type would put an `Int32` into the caller's `String[]`. The element type must therefore match exactly in a binding, a return value, a field, an element, a record or array literal, a `var` assignment and a union member. The one exception is a **call argument**: the call is accepted when the callee is a function whose body is known and which only reads the parameter. It must not write an element, pass it to something that writes (`push`, `set`, `shuffleInPlace`, a function that does), or keep it (return it, store it in a record, array or closure that outlives the call, hand it to `shared`/`frozen`/`send`). A callee that cannot be looked into (a function-typed parameter, a record field, an element of an array of functions) is refused for the same reason. A fresh literal is never aliased and is always accepted, and so is an array whose element type is written the same way as the parameter's. Reading is unaffected: `count(names)` with `count = (xs: (Int32 | String)[]): Int32 => length(xs)` compiles and shares the array without a copy. The diagnostic names the variable, both types and the write, and suggests declaring the array with the looser type or copying it into one (`val copy: (Int32 | String)[] = [...names]`, or `{ ...m }` for a map; a write then reaches the copy, not the original).

  ```lin
  val add = (xs: (Int32 | String)[]): Null => push(xs, 42)
  val count = (xs: (Int32 | String)[]): Int32 => length(xs)
  val names: String[] = ["Ann"]
  count(names)                                  // ok: only reads
  add(names)                                    // error: `add` writes `xs` as Int32 | String, which `names` cannot hold
  val copy: (Int32 | String)[] = [...names]
  add(copy)                                     // ok: writes the copy
  ```
- **A value that may be `null` is not stored in a list, map or `Shared` cell that cannot hold `null`.** `push`, `set`, and a generic that passes its value on to a store take their element type from every argument, so `push(ints, maybe)` would view `ints` as `(Int32 | Null)[]`; it is a compile error, as `ints[0] = maybe` is. Check for `null` first (`!= null`, `is`, `??`, `match`) or declare the container to hold it (`(Int32 | Null)[]`). A generic type parameter may stand for a type without `null`, so a `T | Null` is not stored in a `T[]` either.
- **An `AnyVal` stored that way is checked when it runs,** as `strings[0] = value` checks it: `push(strings, value)` is a runtime error when the value is not a `String`, and so is `xs[0] = value` inside a generic once `xs` is a `String[]`. Where the index assignment is a compile error (an `AnyVal` into a record element, say), so is the call. The same check applies to an `AnyVal` passed for a type parameter that a typed list or map argument fixes, such as the target of `lowerBound` over an `Int32[]`, which the comparison function then receives as an `Int32`. `indexOf` and `toBe` only compare for equality, so they take the value as it is. Where an argument fixes the parameter to an integer type, an `AnyVal` holding a whole float in the type's range also converts (`push(ints, value)` stores `2` for `2.0`); `2.5`, an infinity, NaN or an out-of-range number is a runtime error. `ints[0] = value` takes no float.
- `Iterator<Person>` is assignable to `Iterator<AnyVal>`.
- **A store through an `AnyVal` name is checked against the container's type.** A list, map or record viewed as `AnyVal` keeps the type of its elements, values or fields; a record's type binds whether it is named, written inline or inferred from its literal. A value of another kind, or a number the slot cannot hold exactly (`2.5` into an `Int32`, `300` into a `UInt8`), is a runtime fault, catchable at an `async` boundary. A whole number stored into a decimal slot, or `2.0` into an integer map value or field, is converted. A stored list, map or record whose representation differs from the one the type needs (a list of numbers of another width, say) is stored as a **converted copy**, so later writes to the value that was passed in do not reach the container; a list that is only tagged where a packed one is needed, and that no other thread can see, is packed in place and stays shared. The element type is the one the container was declared with: a later, wider or narrower view does not change it. A literal written where an `AnyVal` is expected has no declared element or field types, at any depth, and takes any value. **A write `v[k] = x` through an `AnyVal` with a whole-number key follows what `v` holds:** an element of a list, the entry `k` of an integer-keyed map, the key or field named `"k"` of a string-keyed map or record; any other value, or a key that is not a whole number or a String, is a runtime fault. Not checked: what is inside a value whose type is a union of two list types, two map types or two record types; the payload lists of tagged sum variants; the contents of `Shared` and `Promise` handles; functions' signatures; and tuple positions.
- **Narrowing an `AnyVal` to a flat-array parameter** (`Int32[]`, `UInt8[]`, `Float64[]`, ...) aliases the original array only when its runtime element representation already matches the parameter. Otherwise (for example a parsed `[1, 2, 3]`, or an array of another numeric kind) the callee receives a **converted copy**, so its mutations (`push`, element stores, filling a buffer) do not propagate to the caller (ADR-009). To mutate a shared array, type it at its source, or use an `AnyVal[]` or generic `<T>` parameter, which alias.
- **Converting an `AnyVal` to a list** shares it where what it was declared to hold fits the target's elements, or it was declared with nothing (parsed data). A list declared to hold more (a `(String | Int32)[]` converted to `String[]`) is received as a **read-only copy**; a write to it is a runtime fault. A list of records declared with other fields or field types (`{ "n": Int32 }[]` converted to `{ "n": Float64 }[]`) is also a read-only copy, its values converted to the target's.
- **Narrowing an `AnyVal` to a tuple** shares the value only where it was declared with exactly that tuple type. Otherwise (parsed data, a literal, or a tuple declared with a wider type) the callee receives a **read-only copy**, lists and records inside it included: the owner's later writes are not seen, and a write to the copy is a runtime fault.
- `(Person) => Int32` is assignable to `(Bob) => Int32` for any `Bob` compatible with `Person`.
- A function returning `Person` is assignable to one returning `AnyVal`.
- A function whose signature has an `AnyVal` crossing is **not** assignable to a concrete function type: `(Int32) => AnyVal` (or a lambda with an `AnyVal` body) is not a `(Int32) => Int32`, and `(Int32) => Int32` is not an `(AnyVal) => Int32` (#552). An `AnyVal` that reaches a union-typed slot is checked against the union's member kinds at the boundary.

#### Callback arity-width subtyping

A function value that declares **fewer** parameters is assignable where a function with **more**
parameters is expected, provided every **extra expected trailing parameter is `Int32`** and the
common leading parameters and the return type are compatible. This is the type-system rule behind the
**optional 0-based index parameter** on the iterable combinators (§18.7): the combinator declares a
callback such as `(T, Int32) => U` (or `reduce`'s `(U, T, Int32) => U`), but a caller's 1-arg (reduce:
2-arg) lambda still flows through — the omitted trailing `Int32` index is simply ignored. The leniency
is tight: only extra trailing `Int32` parameters are tolerated (arbitrary arity subtyping is **not**
allowed; a value with more parameters than expected, or extra non-`Int32` expected parameters, is
rejected). An explicit annotation on the index parameter must be `Int32`; any other annotation is a
compile error.

### 5.9 Structural Typing

Types are structural by default.

```txt
type Named = {
  "name": String
}

val greet = (item: Named): String =>
  "Hello ${item["name"]}"
```

A value with additional fields is compatible with a smaller structural type *for the purpose of function-argument passing and type ascription*.

```txt
val greeting = greet({
  "name": "Alice",
  "age": 99
})
```

This compatibility relationship is the same as `has` — see §11.

A field the value's type does not list may be omitted when the target field's type includes `Null`
(it reads as `null`), but only when the value is known to have no such field: a record literal
(`{}` or `{ "b": 1 }`), or a sealed record (§5.9.1, a named record type or a literal-typed `val`),
which holds exactly its type's fields. A literal with a `...spread` is not exact (it copies an
arbitrary value's fields), and neither is an `AnyVal` value (a decoded value, a destructuring
`...rest`): an `AnyVal` reaches a record with a concretely typed optional field only through a
decode (`fromJson`). An *open* record type (an anonymous record parameter
annotation `(o: { "b": Int32 })`, an unsealed annotation such as `{}`) may be a widened view of a
wider value, so it cannot fill a missing optional field (ADR-021):

```txt
val f = (m: { "a": Int32 | Null }): Int32 => m["a"] ?? 0
f({})                       // OK: the literal has no "a"
val e: {} = { "a": "hello" }
f(e)                        // compile error: e may still carry an "a" of another type
```

#### 5.9.1 Sealed named records and lossy projection

A **named** record type (`type T = { … }`) is *sealed*: a value whose static
type is `T` holds **exactly** `T`'s fields — no extras. This is a representation
guarantee that lets the compiler lay sealed records out as unboxed structs with
constant-offset field access (see PERFORMANCE.md § Packed records); it does **not** change the structural
compatibility above.

Representation is **type-determined**, not inferred (PERFORMANCE.md § Representation is determined by the type; it replaced an
earlier flow-sensitive representation-inference pass): a value whose static type
is a sealed record `T` is **always** a flat packed struct — there is no boxed
shadow and no per-occurrence packed-vs-boxed choice. Every field is at a constant
offset: scalars (numeric/`Boolean`) inline at their natural offset, and heap fields
— `String`, an array, a `{ String: T }` map, or a nested sealed record — each as an
8-byte owned pointer slot with per-field retain/release. Every other field type —
`Scalar | Null`, `String | Null`, `T[] | Null`, any other union, `AnyVal`, a function
type, an opaque handle — is a **tagged slot**: a 16-byte inline `{ tag, payload }` value
(zero is `Null`) that is retained and released by its tag. So **every** named record is a
packed struct: there is no map fallback for a record with a nullable, function or
`AnyVal` field, and field access is always a constant-offset load, never an
association-list or hash lookup; the only overhead over an all-scalar record is the
reference counting of its heap fields. (A field typed with a generic type parameter keeps
the generic record boxed until the function is specialised.) A packed record has
exactly its declared fields, and an omitted nullable one reads as `null`; a literal that omits one
holds it as `null` wherever it is stored at that record type, whether in a field, a list element,
a map value or a union member. Field order is no
part of a record's type: equality ignores it, and a record keeps the order it was created
with (a literal written where a type is expected is created in that type's order). It prints
and serialises in that order, whatever type it is used as, while `keys`, `entries` and a
spread list the fields in the order of the type they are read at. Arrays *of* records (`Person[]`)
are pointer-backed (each element a shared sealed pointer), so `push` shares rather
than copies. Records have **reference semantics** — `val b = a` makes `b` and `a`
the same record, and mutation through a parameter is visible to all aliases.
A record put into a union, `R | U` for any `U`, is that same record, not a copy, in whatever place
holds the union (a binding, a field, a list or tuple element, a map value): a write made through one is
seen by every other holder. That holds however the union's other members type the record's fields,
`Error` and `{ String: T }` maps among them: a write that the record's own field cannot hold (`null`
into a `String`) is a runtime error. Where `U` includes a map, a write through the union works when the
value is a map; when it is a record, a write that the record cannot hold (a new key, or a value its
field's type refuses) is a runtime error, and so is every write made where `is` has narrowed the value
to the map type. That map is a copy made where it is taken, so a later write to the record does not show
in it. It is a converted copy, as below, only in a tagged sum type.
A variant of a recursive union of records is such a record, a literal written at the union included.
Every record is mutable: there is no `mut` or read-only modifier. The compiler infers which
record types no code of the program ever writes and may then hold such a record by value
instead of by reference (`docs/PERFORMANCE.md` § Immutability inference and § Copy records); a record that is never written behaves the same
either way, so this is an optimisation, not a language rule.
A value of an eligible sum type (a discriminated union such as `Circle | Rect`) stored in an
array is shared the same way: `push(shapes, s)` stores `s` itself, not a copy, so a field
written through another view of the element (an `AnyVal` view of the array, say) is visible
through `s` and every other holder. Sum values are otherwise read through `match`; the write
form exists only for such dynamic views, and only a variant's payload fields can be written
(not the discriminant, and not a recursive sum-typed field).

**A write through a converted copy is a compile error.** A record handed to a parameter of a named record
type that has fewer fields (or other layout) is converted to a copy holding exactly the parameter's fields, so a
write the function makes goes to the copy and the caller never sees it. A call where that would happen is refused,
naming the caller's value, its type, the function, the parameter and the write:

```txt
type User = { "name": String, "age": Int32 }
type Named = { "name": String }
val rename = (n: Named): Null =>
  n["name"] = "Bob"
  return null
rename(user)   // error: `user` is a User, but 'rename' takes a `Named` ... that write would not reach `user`
```

The write may be direct, through an alias, nested or an element write, in a closure or `async`, passed on to another
function that writes, or made by the caller to a copy the callee returned. It applies to dot calls, default
arguments, overloads, imports, a named function used as a value (`users.for(rename)`), library callbacks, a
`Named | Null` or union parameter, and a sum variant. (A sum's variant record and the node of the sum that holds it
are different objects, so no parameter typed with the sum shares the variant: take the variant's own type where the
function writes, or build the sum first and read the result from it.) A fresh argument, a value of exactly the parameter's type, a
callee that only reads, an inline record parameter (which shares the caller's record) and an explicit copy
(`val copy: Named = user`) are accepted. A call through a function value whose function is not known
(`g: (Named) => Null`) is accepted with a wider record, as the type says, and a write to the copy faults. An `AnyVal` narrowed to `Named` may be
exactly a `Named` at run time, where nothing is copied, so a write that may go to a copy is a warning there.

**Anonymous and un-annotated records are packed too (ADR-025).** The inferred type of a
record literal (`val r = { "id": 1, "name": "x" }`) and an anonymous record annotation
(`{ "x": Int32 }`, `{ "f": P }`, `{ "x": Int32 }[]`) are packed structs of their field list, with
the same reference semantics as a named record (so a record stored into an anonymous
record field is the same record when read back). Three forms keep the old behaviour: an
anonymous **function parameter** type is *structural* (a wider record is shared with the
callee, not copied, subject to the sharing rule below; the caller's record type is kept, ADR-050), a literal written where `AnyVal` is expected is wire-shaped data (a
string-keyed map), and a literal with a spread. Like a named record, a packed record
has a **fixed set of fields**, and the compiler enforces it:

- writing a field the record does not have is a compile error (`p["zzz"] = 1`);
- writing through a runtime key (`r[k] = v` with a non-literal `k`) is a compile error, unless the key's type is a closed set of string literals that are all fields (`type K = "a" | "b"`);
- both apply equally to an anonymous record parameter (`(o: { "x": Int32 }) => o["y"] = 1` is an error);
- both messages suggest annotating the value as a map, which is the dictionary type:
  `val counts: { String: Int32 } = { "a": 0 }`, after which `counts[w] = 1` works.

Nothing is ever dropped silently: if a runtime-key write reaches a packed record anyway (a
generic body specialised to a record), it stores into the named field, and faults at run time
if the field does not exist or the value is not of the field's type.

**An inline record parameter keeps the caller's record type (ADR-050).** `(a: { "balance": Int32 })` accepts any
record with at least a `balance`, and inside the body `a` is exactly the declared record: `a["balance"]`, patterns,
spread, `keys` and `==` see only the declared fields. The caller's own type is carried alongside, as an
unnamed type parameter bounded by the declared fields, so the result of a call keeps what the caller passed:

```txt
type Acc = { "balance": Int32, "owner": String }
val ident = (a: { "balance": Int32 }) => a
val acc: Acc = { "balance": 5, "owner": "ann" }
ident(acc)["owner"]    // "ann": the result is an Acc
```

An inline record annotation on a generic function's parameter is the same: `(h: { "p": T, "q": Int32 })` in a
function generic over `T` shares the caller's record, so a write to `h["q"]` reaches it. (An array or map of generic
inline records takes the declared type.)

This holds for direct calls, a function named as an argument (`accs.map(ident)`), `e => ident(e)`, calls across
modules, default arguments, recursion, `&` parameters, overloads and `async`. The parameter shares the caller's
record, so a write through it reaches the caller's record whatever other fields that record has.

Each parameter is compared per call with the caller's type, part by part:

- a field whose two types are identical may be read and written through the parameter;
- a field whose types differ (a looser union, a narrower or wider nested record, a looser element type of an
  array or map) may only be read, through a conversion; the record is still shared;
- writing a field of a different type (`a["title"] = 42`), replacing a nested record with one of another shape,
  storing into an array or map whose element type differs, or passing such an array to `push`/`set`, is a compile
  error naming the function, the field and both types. The write may be indirect (through `val b = a`, a closure,
  a value the parameter was stored in, a function it was passed to);
- a function that returns or stores a differently typed part without writing receives a copy instead.

The nested records of the parameter are the caller's too. A record read out of it (`h["r"]`, `h["a"]["b"]`), directly or
bound by a `val`, a destructuring, a `var` only ever assigned such reads, or an `if` or `match` over them, is the caller's
record, and so is one passed on to another inline record parameter: a write through it reaches the caller. Any other use of a
nested record that the caller types with more fields (handing it to a parameter of a named record type or a generic,
putting it in a new record or array, returning it from a function) works on a copy holding the declared fields. Reading
a copy is allowed. A write that would go to one, and storing or passing one where later writes cannot be followed, is a
compile error for such a caller. An annotated `val` or `var` converts the record to that type: for such a caller it is a copy of its own, which may be written
and stored; for a caller whose record has exactly those fields it is the same record.

A union argument whose members all have the declared fields instantiates at the union; reading a field common to
the members reads it from whichever member the value is.

A function used **as a value** (stored in a record or array, returned, passed to a function-typed parameter, or
given a function-type annotation) takes exactly its declared fields: a record with exactly those fields is shared,
and a wider one is projected into a copy.

A function may also be used as one that takes a narrower record or sum than its own: each call through that type
passes a copy. Where the function is known and writes that parameter, the binding (a `val` or `var`, an assignment,
a field, an element, a `return` or an argument) is a compile error, as the call would be. A function that cannot be
traced there (one received as a parameter, read out of a record or list, or chosen at run time from a `var`) is
accepted: its writes reach the copy, so the caller's value is unchanged.

The parameter and a *different* record cannot be mixed where a write might follow, because the result would be
a copy and the write would not reach the caller. These are compile errors with their own help text:

- reassigning a `var` that holds the parameter to a fresh record (`var cur = a; cur = { "balance": 1 }`), or to
  another inline parameter;
- pushing a fresh record into an array whose elements are the parameter (`[a].push({ "balance": 1 })`);

A join of the parameter with a fresh record (`if c then a else { "balance": 0 }`, `[a, { "balance": 0 }]`) is
an ordinary union of records. It may be returned, stored and written through: a write reaches the caller's record
when the value is the parameter, and the fresh record otherwise. The same holds when the join is checked against a
declared union of records (`(c: Boolean): Acc | Base => if c then a else { "balance": 0 }`), a `val`, argument,
field, array element or `match` arm of that type: a record literal there is built as the union member it matches,
and a record that is already a member of the union is shared, never copied. Returning, storing or passing on the whole
parameter at the caller's type (`(a: {...}) => a`) shares it; only a flow into a slot of the declared type is a
view and converts.

A declared record return that hands back an element of an inline record array or map parameter (`xs[0]`, `xs.at(0)`, `xs.find(f)`, directly, through a local, or joined with a fresh record) is the caller's own record too: `(xs: { "balance": Int32 }[]): { "balance": Int32 } => xs[0]` called with an `Acc[]` returns the `Acc` element, so a write to the result reaches it.

A record-literal seed behaves the same way. `xs.reduce({ "v": 0 }, (acc, x) => if x["v"] > acc["v"] then x else acc)`
over an inline record array parameter has the join of the seed and the caller's element as its accumulator type, so
the result is the caller's own record when it is an element, and the fresh seed otherwise. (`scan` with such a seed does the same for each
accumulator it returns.)

A record stored in an array declared with a narrower named element type is an explicit copy, like `val v: Named = user`:
the declared type says the element holds exactly the `Named` fields. After `val names: Named[] = []`,
`names.push(user)` and `names[0]["name"] = "Z"`, `names` prints `[{"name": "Z"}]` and `user` is unchanged. This is by
design and is not an error or a warning; to write through the original, keep a reference to it (`user["name"] = "Z"`)
or declare the array with the wider type (`User[]`).

A function whose declared return type is an inline record type that hands back a module value or the result of
another function (`(): { "balance": Int32 } => g`, with `g: Acc`) returns the value's own record: the function's type is
the value's, so a write to the result reaches `g`, and the result keeps the fields of `g`. This is decided from the
declared types of the module's values and functions before anything is checked, in the same way as for an inline
parameter; a function that builds its result (a record literal, a function that does) is unchanged. Where the value's type
cannot be known that early (an unannotated module value, a field or element read, a function whose body is not a plain
return), and for a declared return of a named record type (`(): Base => g`), the result is a converted copy, and a write to
it is a compile error that names the function's return as the cause.

A call through a function value whose function the compiler cannot trace (one read from a record or a list,
or a callback parameter) cannot be checked when the program is compiled. A wider record given to it is copied,
and the copy is read-only: with `g: (Named) => Null` bound to a function that writes its parameter, `g(user)`
faults at the write. The same holds for a record copied into a sum's node. A function that only reads is
unaffected, and so is a value the call shares rather than copies. A lambda written with a parameter narrower than the
type it is used at (`val f: (R) => Null = (w: W) => ...`) converts the parameter on entry, so a write to it is a
compile-time error. A partial application, a name bound to a function
and the function a call always returns are traced, and a lost write through them is a compile-time error.

```
val g: (Named) => Null = readFromSomewhere()
g(user)   // accepted: the compiler cannot see what g does with its argument
```

The same holds for the elements of an array or the values of a map written with an inline record, at any depth of
arrays and maps (`(xs: { "balance": Int32 }[])`, `(m: { String: { "balance": Int32 } })`,
`(xss: { "balance": Int32 }[][])`): the elements are the caller's own records, so a write to one reaches the caller's
record and an element returned from the function keeps the caller's type. The element must carry every declared
field at the identical type: an element whose declared fields have a different type from the caller's (`Int8` for
`Int32`) is not accepted, as for any array or map of a different element type.

Whether such an array or map parameter is carried is decided for each parameter, from the body alone, before anything
is checked. It is carried when every use of it, and of the values made from it, is an element read, an element field
write, an alias, a spread into a new array, a return, or a call of a function that treats its argument the same way
(a library function that only reads it, a function of the same block, an imported function). Anything else makes the
parameter take the declared array or map type: a record of the function's own put into it (`xs.push({ "balance": 1 })`,
`xs[0] = { "balance": 1 }`), a container that mixes it with other records, a call the compiler cannot see into, or a
name the body rebinds (a local or parameter of the same name as a function is unknown). A parameter of the declared
type is judged on each call: it is accepted when the caller's element type is exactly the declared record, and a
compile error naming the function, the parameter and the caller's type when the caller's records have other fields.
The other parameters of the same function are decided on their own.

```
val addOne = (xs: { "balance": Int32 }[]): Null =>
  xs.push({ "balance": 1 })
  return null
val bump = (xs: { "balance": Int32 }[]): Null => xs.for(x => x["balance"] = x["balance"] + 1)
```

`addOne` takes the declared type, so it accepts a `Base[]` and refuses an `Acc[]` (an `Acc` has an `owner` the new
record cannot have). `bump` only writes elements, so it is carried and accepts both, and the writes reach the
caller's records.

A single inline record parameter is always carried. A local that holds it and is later given a record of the
function's own (`var cur = a` then `cur = { "balance": 1 }`; `val l = [a]` then `push(l, { "balance": 1 })`, also
through a second name for the array) has the join of the two as its type, so a write reaches the caller's record when
the value is that record and the new record otherwise. The same holds for a field of a record literal that holds the
parameter (`val box = { "r": a }` then `box["r"] = { "balance": 1 }`, a write through `box["r"]["balance"]` reaches the
caller's record while `box["r"]` is it), and for a local that starts as a record literal and is later given the
parameter (`var cur = { "balance": 5 }` then `cur = a`). A record literal nested one level deeper
(`{ "r": { "x": a } }`) is not joined: assigning a record of the function's own to `h["r"]["x"]` is a compile error.

A declared return type that is exactly the parameter's declared record (`(a: { "balance": Int32 }): { "balance": Int32 } => a`),
or an array or map of it for an array or map parameter, is the parameter's type when the body returns only the
parameter (for an array return of a single record parameter: an array literal, or a local one, that holds only the
parameter), so the result is the caller's record. A record return type may also be handed the parameter on some paths
and records the body builds on others (`if c then a else { "balance": 5 }`, an early `return a` before a later
`return { .. }`, a `match`, a `??`, a local or `var` holding either, or a function of the same block that returns its
argument): the result is then the join of the parameter's type and the declared record, so a write reaches the
caller's record exactly when the value is that parameter. With several parameters of the declared record (`if c then a
else b`) the result is the join of those parameters. A body that returns anything else (a global, a call, an element of
an array) gives the result the declared type, a copy for a wider caller.

A function that stores one of its record parameters into a container whose elements are the declared record
(`xs.push(p)` with `xs` and `p` both inline) keeps a copy cut down to the declared fields when the caller's record is
wider, and a write to the caller's record would not reach it: the call is a compile error for such a caller, naming the
caller's value and type, the function and the operation, and works for a caller whose record is exactly the declared one.

An array or map of inline records in any other position (`{ "balance": Int32 }[] | Null`, a field of an inline
record) is not carried: the function is given a copy of each element whose layout differs from the caller's, so it
may read them; a function that writes through such an element, or hands it to one that does, is a compile error
naming the function, the element type and the caller's type, since the write would not reach the caller's record.

A parameter annotated with a generic alias that resolves to an inline record (`(w: W<Int32>)`) keeps the caller's
type the same way.

Reading through such a join is allowed. A local annotated with a record type, inline or named, takes exactly
those fields: `val view: { "balance": Int32 } = a` is a copy when the caller's record has other fields, and the
same record when it has exactly those, as for `val b: Bal = acc` with a named type. A write through the copy does
not reach the caller's record.

A function whose layouts exceed the specialisation budget (50 distinct record layouts) is compiled once for the
rest and reads fields by name; results are unchanged, and the compiler warns.

A spread never retypes a field already written: in `{ "owner": 1, ...a }` a record `a` whose type does not list
`owner` cannot replace it, whatever fields `a` carries at run time (only a record whose type lists a field supplies
it). A spread of an `AnyVal` or generic value may replace any earlier field, so the earlier fields of that literal are typed `AnyVal`.

When a record value flows into a slot whose static type is the dynamic top type
`AnyVal` or a union, it is not materialized into a string-keyed object — it is
carried as a runtime-tagged sealed pointer (`TAG_RECORD`; `T | Null` over a record
is a nullable sealed pointer, `A | B` a tag + sealed payload), and `match … is T`
narrows it back to the typed pointer, so member reads stay constant-offset. This is
transparent to programs: it affects only speed.

The two are reconciled by a **non-mutating projection** at the boundary: when a
wider value (one with extra fields, or an `AnyVal` value) flows into a slot of named
type `T` — a parameter, a `val`/`var` with a `T` annotation, a return typed `T`,
or an element of a `T[]` — it is **copied** into a fresh sealed value containing
only `T`'s fields. (A value that already has exactly `T`'s layout is not copied: it is
the same record, so a write through the result is visible through the original.) Extra fields are dropped **from the copy**; the original value
is unchanged and keeps its extra fields in its own scope.

```txt
type Named = { "name": String }

val wide = { "name": "Alice", "age": 99 }   // an anonymous record with an extra field
val n: Named = wide                          // projects to a fresh { "name": "Alice" }
// n["age"]  → compile error: `age` is not a field of Named
wide["age"]                                  // still 99 — `wide` is untouched
```

`T.fromJson(json)` projects the same way: it validates and keeps exactly `T`'s
fields, dropping unknown keys. The result is always a new value: writing to it does not change `json`,
whatever its layout.

**Recursive records are projected deeply (ADR-025, #501).** When a value of a recursive record
type flows into a slot of another recursive record type whose layout differs (the same fields in
another order, or fewer fields), the copy goes all the way down: every record reached through a
field whose layout differs is copied too, so the whole structure has the target layout. The copy
stops wherever the layouts already agree, and from there it **shares** the original records.
So a value can come out partly shared:

```txt
type Node  = { "next": Node | Null,  "name": String, "v": Int32 }
type Node2 = { "next": Node2 | Null, "name": String, "v": Int32 }   // Node's layout, another name
type NodeR = { "name": String, "next": NodeR | Null, "v": Int32 }   // Node's fields, reordered

val c: Node | Null = r2   // r2: Node2 — the head record is copied (its type name differs), and
                          // its `next` chain is shared, so `c["next"]["v"] = 9` is visible
                          // through r2["next"]
val d: Node | Null = rr   // rr: NodeR — every node is copied; nothing is shared with rr
```

A record built with a `var` can point back at itself (`a["next"] = a`). Projecting it preserves the
cycle: each record is copied once, and a field that points back at an already-copied record points
at its copy. A long list is projected in a loop along its recursive field, so its length is not
limited by the stack.

**Consequence — the one idiom this changes.** A named record type can no longer be
used as an *open carrier* that smuggles extra fields through to a later consumer:
once a value is typed as a named record, its extra fields are gone. Code that must
preserve arbitrary extra keys (a heterogeneous bag, a pass-through envelope) should
type the value `AnyVal`, not a named record type.

**A record stored in an anonymous generic record is the same record.** `{ "v": T }` returned by
`<T>(x: T): { "v": T }` holds the record it is given, as `{ "v": P }` does, so a write to the
original is visible through the wrapper and a write through the wrapper reaches the original.

```txt
type P = { "x": Int32 }
val wrap = <T>(x: T): { "v": T } => { "v": x }

val a: P = { "x": 1 }
val w = wrap(a)
a["x"] = 7
w["v"]["x"]                // 7
```

### 5.10 Utility Types and Type Operators

Lin provides a set of built-in **type operators** that derive new types from existing
ones at type-check time. They are pure compile-time transforms — each one *erases* to an
ordinary record, union, map, or array type, with no runtime representation of its own.

Two are written as operators:

```txt
keyof T          // the union of T's field-name string-literal types
T[K]             // indexed access: the type of field(s) named by K
```

```txt
type User = { "id": Int32, "name": String, "email": String | Null }

type Keys     = keyof User          // "id" | "name" | "email"
type NameType = User["name"]        // String
type Mixed    = User["email" | "id"]  // (String | Null) | Int32
```

`keyof` also applies to an index-signature map, yielding its key type: `keyof { String: Int32 }`
is `String`. `T[K]` requires `K` to be a string-literal type (or a union of them, such as the
output of `keyof`); an unknown key is a compile-time error with a "did you mean" suggestion.

The remaining operators are written as generic applications. They are builtins **only** in
applied position `Name<…>`, and a user-declared `type Name<…>` of the same name shadows the
builtin (the user definition wins).

| Operator | Result |
|---|---|
| `Partial<T>` | record `T` with every field made nullable (`V` → `V \| Null`) |
| `Required<T>` | record `T` with `Null` stripped from every field type |
| `Pick<T, K>` | record `T` keeping only the fields named by `K` (in `T`'s order); unknown key is an error |
| `Omit<T, K>` | record `T` dropping the fields named by `K` (lenient: unknown keys ignored) |
| `NonNullable<T>` | `T` with `Null` removed (a `Null`-only type becomes `Never`) |
| `Exclude<U, M>` | union `U` with every member also in `M` removed |
| `Extract<U, M>` | union `U` keeping only members also in `M` |
| `ReturnType<F>` | the return type of function type `F` |
| `Parameters<F>` | the parameter types of `F` as a fixed-length array `[P1, P2, …]` |
| `Record<K, V>` | a map `{ K: V }` (sugar for the index-signature form, §5.1.1) |

`K` in `Pick`/`Omit` is a string-literal type or union of them — e.g. `"name"`, `"id" \| "name"`,
or `keyof Other`. `Exclude`/`Extract` compare union members structurally.

```txt
type Patch     = Partial<User>            // { "id": Int32|Null, "name": String|Null, "email": String|Null }
type Names     = Pick<User, "id" | "name">
type NoEmail   = Omit<User, "email">

type Status     = "active" | "inactive" | "pending"
type NotPending = Exclude<Status, "pending">   // "active" | "inactive"

type Handler = (Int32, String) => Boolean
type Ret     = ReturnType<Handler>         // Boolean
type Args    = Parameters<Handler>         // [Int32, String]
type Flags   = Record<"a" | "b", Boolean>  // { "a": Boolean, "b": Boolean }
```

Because these operators erase to ordinary structural types, the result composes with everything
else — intersection (`&`), unions, generics, and further utility operators (`Partial<Pick<User, "name">>`).
There is no `Readonly<T>`: Lin records are observably-mutable reference types, so a read-only record
type would carry no enforceable meaning.

---

# Part IV — Expressions

## 6. Bindings

### 6.1 Immutable Bindings

```txt
val x = 1
val name: String = "Bob"
```

`val` bindings are immutable.

### 6.2 Mutable Bindings

```txt
var count = 0
count = count + 1
```

`var` bindings are mutable.

Assignment expressions evaluate to the assigned value. This holds for variable assignment
(`count = count + 1`), index assignment (`m[k] = v`), and field assignment (`rec["f"] = v`) alike —
each evaluates to the stored value, so an assignment can be the tail of a block or an `if` branch:

```txt
val result = count = count + 1

// A memoizing cache: the `then` branch's assignment yields the value it stored, so the whole `if`
// (and the function) returns the computed-or-cached value with no intermediate binding.
val parse = (time: String): Int32 =>
  if cache[time] == null then cache[time] = compute(time)
  else cache[time]
```

A function whose declared return type is `Null` is in *void* position: its body value is discarded,
so the body may evaluate to any type (e.g. it may end in an assignment) without an explicit `null`
tail.

Mutable bindings are captured by reference in closures.

```txt
val makeCounter = (start: Int32) =>
  var count = start

  return () =>
    count = count + 1
    return count
```

### 6.3 Recursive Bindings

A `val` whose right-hand side is a function literal may reference itself by name. The name is in scope within the function body.

```txt
val factorial = (n: Int32): Int32 =>
  if n == 0 then 1
  else n * factorial(n - 1)
```

A `val` whose right-hand side is *not* a function literal may **not** reference itself.

Mutual recursion between two top-level `val` bindings of function literals is permitted: both names are in scope across both bodies.

### 6.4 Shadowing

A binding introduced in a nested scope may not reuse a name that is already visible from any enclosing
scope. Attempting to do so is a **compile-time error**:

```txt
val x = 1
val f = () =>
  val x = 2  // Error: `x` shadows a binding from an enclosing scope
  return x
```

This applies to `val`/`var` bindings, lambda and function parameters, and destructuring captures.

Same-scope sequential rebinding and sibling-scope parameter reuse are **not** shadowing and remain
permitted:

```txt
// OK — sibling lambdas; neither shadows the other
val result = [1, 2, 3].map(x => x * 2).filter(x => x > 2)
```

Compiler-generated synthetic names (`_`, `__destr_*`, `__param_*`, `$*`, `lin_*`) are exempt from the
check. See ADR-016.

## 7. JSON Access

Bracket notation is used for both JSON object key access and array indexing. Bracket access is **safe by default**: object accesses never raise an error, and `Null` propagates through chains.

```txt
val name = person["name"]
val city = person["address"]["city"]
val first = numbers[0]
```

Dot syntax is not used for JSON field access.

### 7.1 Runtime Semantics

| Operand kind              | Access                                  | Result                          |
| ---                       | ---                                     | ---                             |
| Object, key present       | `obj["k"]`                              | the stored value                |
| Object, key missing       | `obj["k"]`                              | `Null`                          |
| `Null`                    | `null["k"]`                             | `Null`                          |
| Array, index in range     | `arr[i]`   (i ≥ 0)                      | the element                     |
| Array, index OOB or < 0   | `arr[i]`                                | runtime error                   |
| `Null`                    | `null[i]`                               | `Null`                          |

**An integer index on an `AnyVal` dispatches on the value's runtime tag.** `j[1]` where `j : AnyVal` yields the element for an array (with the usual out-of-bounds error), the entry for an integer-keyed map, and — JS-like — the entry under the decimal string key `"1"` for a string-keyed map or object (`Null` if absent). A negative index on an array is out of bounds (positive-only, as below). `Null`, scalars, strings, and Float or Bool keys yield `Null`. It never reinterprets a non-array as an array.

In an object pattern, `...others` holds every field of the value itself that the pattern does not name, including fields the parameter's declared type does not mention. An inline record parameter receives the caller's record, so the caller's extra fields are in `others`. A record bound or passed at a record type (a named-type parameter, an annotated `val`) is a copy holding only that type's fields (§5.9.1), so `others` holds only those. `others` is typed `AnyVal`: reading a key it does not hold gives `Null` and is not a compile-time error.

```lin
type Two = { "a": Int32, "b": Int32 }
val inline = ({ a, ...others }: { "a": Int32, "b": Int32 }) => others
val named = ({ a, ...others }: Two) => others
val full = { "a": 1, "b": 2, "secret": "s" }
inline(full)             // { "b": 2, "secret": "s" }
named(full)              // { "b": 2 }
val { a, ...others } = full
others                   // { "b": 2, "secret": "s" }
```

Destructuring an integer-keyed map `{ Int: V }` with an object pattern (`val { "k": v, ...rest } = m`) (naming at least one field) is a compile-time error — in `val`, function parameters and `match` arms alike: its keys are not strings. Rest-only `{ ...r }` is allowed. Read entries with `m[k]`.

Destructuring a string-keyed map `{ String: V }` (or `{ String: V } | Null`) with an object pattern reads each named key exactly like `m["k"]`: in `val` and function-parameter destructuring the binding is `V | Null` (the key may be absent), so `val { "a": x } = m` gives `x : Int32 | Null` for `m : { String: Int32 }`. In a `match`/`is` arm (`is { "a": a }`) the key is guaranteed present, so `a : V`. Value-constrained fields (`is { "a": 5 }`) are tests and bind nothing. Use `x ?? default` to collapse the destructured `V | Null`.

Destructuring a nullable record `R | Null` with an object pattern (`val { "name": n } = r`, or a `{ "name": n }: R | Null` parameter) likewise reads each named field exactly like `r["name"]`: the binding is the field's type widened with `Null`, and every binding is `null` when `r` is `null`.

**`[]` array indexing is positive-only.** An index may be any integer type, and it is read by its numeric value: an unsigned index is never reinterpreted as negative, so `arr[b]` with `b: UInt8 = 200` reads element 200. A negative index `arr[-1]` is a runtime out-of-bounds error, not a wrap-around. Use `std/array`'s `at(arr, -1)` for safe negative/wraparound access (e.g. `arr.at(-1)` returns the last element, `arr.at(-5, default)` returns the default when out of range). Index **assignment** is positive-only in the same way: `arr[-1] = x` (and `std/array`'s `set(arr, -1, x)`) is a runtime out-of-bounds error, not a write to the last element. This is about array positions only: a negative integer is an ordinary key of an integer-keyed map, so `m[-1] = x` stores under the key `-1`.

An array index must be an integer: a `Float` or other non-integer index is a compile-time error (`array index must be an integer`).

Because `Null` propagates, you may chain accesses through unknown structures without intermediate checks:

```txt
val deep = obj["some"]["prop"]["that"]["doesnt"]["exist"]  // null
```

This is equivalent to the optional-chaining operator (`?.`) in other languages — but it applies to every bracket access by default.

**Writes through absent intermediate map levels auto-vivify.** A nested assignment `m[k1][k2] = v` creates any absent *intermediate map level* — an empty map of that level's statically-known value type — and then performs the set, so the write always succeeds (it is never silently dropped):

```txt
val index: { String: { UInt8: Conn } } = {}
index["StopB"][1] = conn   // index["StopB"] is created as an empty { UInt8: Conn } map, then [1] is set
```

This is the write-side counterpart of read null-propagation, and the asymmetry is deliberate: a *read* through an absent level retrieves nothing (`Null`) and does **not** mutate; a *write* exists to store, so it ensures the path. Vivification applies only to **map** intermediates (`{ K: V }`): record fields are total (nothing to create) and arrays cannot be vivified by key (an out-of-range array index is still a runtime error, §7.1). Only intermediate levels are created — the final-level set assigns the leaf as usual.

A nested write whose intermediate is a stored **array** (`m[k][i] = v` over `{ K: T[] }`) writes THROUGH to the stored array (the map read yields the stored container, not a copy); an absent `k` makes the write a silent no-op, whereas a present `k` whose array is too short for `i` is a runtime out-of-bounds error, as for any array write.

### 7.2 Static Typing of Access

- If the operand's static type is a typed object that declares the key as `T`, the access has type `T`.
- If the operand's static type is `AnyVal`, the access has type `AnyVal` (which already covers `Null`).
- If the operand's static type is a typed object that does **not** declare the key, the access is a compile-time error. (Use `AnyVal` if you need free-form access.)
- If the operand may be `Null` (e.g., a union `T | Null`), the access type widens to include `Null`.
- Array element access on `T[]` has type `T` (the static type does not include `Null`; the runtime error is the contract for OOB).

An `AnyVal` value is **not** implicitly convertible to a concrete structured object type (an object with a required, non-nullable field). Binding or passing an `AnyVal` value where such a type is expected is a compile-time error; convert it explicitly with `fromJson` (validated decode, `std/json`) or narrow it with `is`/`has` (runtime tag checks). The same holds for a union with such a member, or with a map of them, such as `C | Null`, `C | Error` or `{ String: C } | Null`, unless it is a union of records told apart by a literal tag (checked when run); to decode into one, name it (`type T = C | Null`) and use `T.fromJson(v)`. `AnyVal → AnyVal` and `AnyVal` flowing into scalars/handles/buffers/open objects remain permissive. See ADR-009, and ADR-028.

A conversion to a literal type, or to a union with literal members (`"on" | "off"`, `0 | 1 | Null`), checks the value: it must equal one of the literals or be of one of the other members, or it is a runtime fault naming the type and the value. A float does not satisfy an integer literal, as it does not satisfy an integer type. A type parameter instantiated at such a type tests (`is T`) and converts to it in the same way.

Use `is` to test a value you already have, and `T.fromJson(value)` to load data: it converts the data into `T`, or returns an `Error` saying what did not match. An `Error` given to `fromJson`, such as a failed `readJson` or `fetchJson`, comes back unchanged; where `T` declares a `type` field it is first decoded as data.

Nor is it convertible to a type holding a list that would be read without being converted. A list of numbers or records is read as a packed buffer, while the same list behind `AnyVal` may hold tagged values or numbers of another width. Passing an `AnyVal` to a plain `T[]` converts a copy of that one list, so `Int32[]`, `Float64[]` and `User[]` are accepted. It is a compile-time error where a list sits anywhere else: inside another list (`Int32[][]`), as a number list in a union (`Int64[] | Null`), or as a number or record list in a tuple element or a record field. A list of maps counts in the same way. `String[] | Null` and `User[] | Null` are accepted. Either test the value with `is T` first or decode it with `T.fromJson(v)`, naming the type with `type T = ...`.

Where the conversion is accepted, it **checks the whole value** where it happens, down to every element and field, and a part that does not fit is a runtime fault naming its path (`expected an integer at $[1].n`), catchable at an `async` boundary. This covers tuples, sum types and the lists inside them. The conversion then behaves as before, so whether the result shares storage with the `AnyVal` or is a copy does not change. A list element must be of the element type (a number out of range, or a float where an integer is wanted, faults); a record field also takes a whole float into an integer field. A list of functions cannot be checked, so converting an `AnyVal` to one is a compile-time error. A list already stored packed at the wanted type is not walked; any other costs time in proportion to its length at each conversion, so convert once and pass the typed value on. `push` and `set` check each value they store and do not convert the list. An `AnyVal` reached through a branch of `if`, `match` or `??`, or written inside a literal, is converted as it would be on its own, whatever stands beside it: a branch of a record type that refuses an `AnyVal` refuses it too.

A variable tested with `is T` may then be passed wherever a `T` is accepted, although its static type stays `AnyVal`. This holds in the branches the test guards: the `then` branch of `if v is T`, the `else` branch of `if !(v is T)`, the rest of an `&&` chain, and the code after `if !(v is T) then return ...`. It proves only what `T` says: `v is Int32[]` does not let `v` be passed as `Int64[] | Null`. It ends when a `var` is reassigned, and does not reach a function literal that may run after a reassignment. Only a variable can be proven; bind `v["rows"]` to a `val` first. A write made into the value through `AnyVal` after the test is not checked again.

`push` and `set` take an `AnyVal` list without a test, as they only write to it.

## 8. Operators

### 8.1 Operator List

```txt
+   -   *   /   %
==  !=  >   <   >=  <=
&&  ||  !
??                        (null-coalescing — see §8.3)
&   |   ^   <<  >>  ~      (bitwise — see §27.2)
```

These are built-in operators, not ordinary functions. They are not available through dot application or partial application.

`+` operates only on numeric types. String building uses interpolation (`"${a}${b}"`) — see §2.5.2.

The bitwise operators `&`, `|`, `^`, `<<`, `>>` require integer operands; `~` is unary. They are specified in §27.2. In type-expression position `|` remains the union separator (§5.4); the two never overlap syntactically.

There are two unary operators: bitwise `~` (§27.2) and logical `!`. A leading `-` is not a unary operator — it is either part of a numeric literal (§2.7) or parse-time sugar for `0 - x` (§2.7). Logical `!b` requires a `Boolean` operand and yields `Boolean`:

```txt
val notReady = !ready
```

### 8.2 Precedence

Precedence follows the standard convention used by C-family languages, from highest to lowest:

```txt
1.  ()  []  .          (call, index, dot application)
2.  ~  !               (unary bitwise not, unary logical not; right-associative)
3.  *  /  %
4.  +  -
5.  <<  >>             (bitwise shift)
6.  <  <=  >  >=
7.  ==  !=
8.  &                  (bitwise and)
9.  ^                  (bitwise xor)
10. |                  (bitwise or)
11. &&
12. ||
13. ??                 (null-coalescing; lowest binary rung — see §8.3)
```

All binary arithmetic, comparison, and bitwise operators are left-associative. `&&` and `||` are left-associative and short-circuiting, and take `Boolean` (or `Boolean | Null`) operands only: there is no truthiness for strings, numbers or arrays, so `s && x` is a compile error (test `s != ""`, `n != 0` or `is String` instead). The unary operators `~` and `!` are right-associative and bind tighter than `*` but looser than postfix, so `!a == b` parses as `(!a) == b`.

`??` is the lowest-precedence binary operator (rung 13, below `||`), left-associative, and short-circuiting — so `x ?? y ?? z` parses as `(x ?? y) ?? z`, and `a ?? b == c` parses as `a ?? (b == c)` (the same grouping JavaScript gives). To avoid the well-known ambiguity, an **unparenthesised mix of `??` directly with `&&` or `||` is a parse error** in either direction (`a || b ?? c` and `a ?? b || c`); wrap the logical sub-expression in parentheses — `(a || b) ?? c` or `a ?? (b || c)`.

### 8.3 Null-coalescing (`??`)

`a ?? b` evaluates to `a` when `a` is non-null, and to `b` otherwise. It is exactly equivalent to `if a != null then a else b`: `a` is evaluated **once**, and `b` is evaluated **only when `a` is `Null`** (short-circuit).

```txt
val counts: { String: Int32 } = {}
val n = counts["missing"] ?? 0     // n : Int32  (the absent-key Null is replaced)
```

**It coalesces `Null` only — never `Error`.** Lin's value-based error convention (§4, §20) must stay explicit, so a left operand of type `T | Null | Error` that holds an `Error` value flows that `Error` **through** to the result; it is *not* replaced by the default. The result type is `(T | Error) | D`:

```txt
val r = lookup(key) ?? fallback   // lookup : (String) => Trip | Null | Error
match r
  is Error => …    // a real failure still surfaces — the default did NOT swallow it
  else     => …    // a present Trip, or the fallback when the key was merely absent (Null)
```

Typing rules:

- The left operand's type **must include `Null`** — `Null` itself, a union containing `Null`, or `AnyVal` (which is dynamically nullable). Otherwise it is a compile-time error (*"left operand of `??` is never null"*), since the default would be dead. A bare `Null` left operand is allowed (the result is just the right operand's type).
- The result type is `(left type with Null stripped) | D`, where `D` is the right operand's type. When `D` is assignable to the stripped left type, the union **collapses to the bare stripped type** — so `counts[k] ?? 0` (with `counts[k] : Int32 | Null` and `0 : Int32`) is a plain `Int32`, usable in arithmetic without further narrowing. This mirrors the documented behaviour of `object.get` (§5.1.1).
- For an `AnyVal` left operand the result is `AnyVal | D` (which normalises to `AnyVal`, since `AnyVal` already subsumes any concrete `D`).

`??` is the operator form of the *defaulted read*; for a keyed map/object default the dot-applicable `object.get(m, k, default)` (§5.1.1, `std/object`) remains the convenience, and the two agree on the collapse-to-bare-`T` rule.

## 9. Equality

Equality is structural for JSON-compatible values, and JSON objects are unordered.

```txt
val a = 1 == 1                              // true
val b = "1" == 1                            // false
val c = null == null                        // true
val d = "str" == "str"                      // true
val e = { "a": 1 } == { "a": 1 }            // true
val f = { "a": 1, "b": 2 } == { "b": 2, "a": 1 } // true (order independent)
val g = [1, 2] == [1, 2]                    // true (arrays are ordered)
val h = [1, 2] == [2, 1]                    // false
```

Function, iterator, and module equality are not defined.

A `NaN` field is never equal to anything, including itself: a record holding `NaN` is unequal to an identical copy and to itself. An array compared with itself is equal (identity short-circuit), so an array holding `NaN` equals itself but not a copy.

Numeric equality across families: numbers compare by mathematical value after coercion to the wider type (see §21). `1 == 1.0` is true; `"1" == 1` is false because they are different runtime kinds. Two integers compare by their values at every pair of types, for `==`, `!=` and ordering alike: `-1i8 == 18446744073709551615u64` is false and `-1i8 < 18446744073709551615u64` is true, although no integer type holds both. An integer compared with a float is widened to a float first (§21), so above 2^53 it is rounded: `9007199254740993i64 == 9007199254740992.0` is true.

Equality across unrelated kinds. Values of different runtime kinds are never equal, and comparing them is **not** a compile-time error: `==` is `false` and `!=` is `true`. The kinds are `Null`, `Boolean`, number (every `Int*`/`UInt*`/`Float*`, compared by value across widths), `String`, array and object. In particular `null` equals only `null` (`null == 0` and `null == 0.0` are false), and a `Boolean` never equals a number (`true == 1` is false). This holds whether the operands' static types are known (`Null`, `Boolean`, `String`, `Int32`, ...) or hidden behind a union or `AnyVal`.

```txt
val a = null == 0        // false
val b = true == 1        // false
val c = "1" == 1         // false
val d = null != 0        // true
```

## 10. If Expressions

`if` is an expression and must produce a value. The `else` branch is optional: when it is omitted, an implicit `else null` is supplied, and the expression's type widens to `T | Null` (where `T` is the then-branch type). This makes side-effect-only forms such as `if cond then push(arr, item)` idiomatic without writing `else null` (ADR-003). Supply an explicit `else` whenever the result is consumed as a non-nullable value.

Three layout forms are supported:

```txt
// Single-line
val a = if cond then x else y

// then at end of condition line, body indented, else at if-level
val b = if cond then
  x
else
  y

// Block branches
val c = if cond then
  val prefix = "ad"
  "${prefix}ult"
else
  val prefix = "ch"
  "${prefix}ild"
```

`then` always appears on the condition line (or the last continuation line of the condition). `else` is at the same indent level as `if`.

A logical line that begins an `if` may continue using `&&` or `||` as described in §2.2:

```txt
val label = if person["age"] >= 18
  && person["active"] then "active adult"
else "other"
```

### 10.1 Nested `if` Inside `match`

`else` always binds to the closest preceding `if` or `match` whose indent is one level shallower. Concretely:

```txt
match input
  has { name } =>
    if name == "Dave" then "Big Dave!"
    else "regular ${name}"

  else =>
    "no name"
```

The inner `if`'s `else` is at the same indent as the `if` itself; the outer `match`'s `else` is at the top match-arm level. No ambiguity.

## 11. `is` and `has` Expressions

`is` and `has` can be used in `if` expressions and `match` patterns.

### 11.1 `is`

`is` performs a **type-exact** match: the value must conform to `T`, checked recursively.

- For a named object type `T`, `value is T` is true if `value` is an object that has every field of `T` **present and of the correct type** (checked recursively into nested objects, arrays, and literal-typed fields). Extra fields are permitted — `is` validates field *types*, not field *count*. This is what makes the post-match narrowing to `T` sound (ADR-029): if `value is T` succeeds, `value` genuinely conforms to `T`, so the narrowed field types are not a lie. Field-type checking follows the same structural-validation semantics and number policy as `fromJson` (§19, `std/json`): an integer-typed field requires an in-range integer, a literal-typed field requires the exact value. Because `is` converts nothing, numeric fields must already carry the target representation (#207, consistent with maps below): a `Float64` field requires a float-tagged value (an integer value is not a `Float64`) and an integer field requires an integer-tagged value (a float such as `3.0` is not an integer here). `fromJson` is the converting form.
- For a list type `T[]` or a tuple type, `value is T[]` is true if `value` is an array (of the tuple's length) and **every element** conforms, with the same number policy as a record field: a `Float64[]` requires float values (`[1, 2.5]` is not one) and an `Int32[]` requires integers that fit. A list already stored as numbers of one width is a list of exactly that width, whatever its length: an `Int32[]` seen as `AnyVal` is not an `Int64[]`. `AnyVal[]` has no elements to check. `fromJson` is the converting form. JSON writes `1.0` and `1` alike, so testing parsed data for a float type depends on the data; the compiler warns when the result of `readJson`, `fetchJson`, `parseBody`, `jq` or the YAML parsers is tested that way.
- A successful test stores every number list inside the value at the narrowed type as a packed list of that type. It is the same list: every other holder sees writes made through either, and storing a value that is not such a number through an `AnyVal` view faults, as for an `Int32[]` seen as `AnyVal` (and, as there, an integer too wide for the list is truncated). A list is packed at one width for good, so a list found to be an `Int32[]` is afterwards not an `Int64[]`, and an empty list narrowed to a list of non-numbers is afterwards not a number list. A test that fails changes nothing. A list another thread can read (`frozen`, or in a module value a thread uses) is never rewritten by a test. A non-empty list of `Float64` values alone is packed before the threads can reach it, so it is a `Float64[]` and not a `Float32[]` or an integer list. Any other such list keeps its storage and a test leaves it unchanged; where it leaves the narrowed name as a typed number list (bound, passed, stored or iterated) it is a copy.
- A successful test also turns a list of records at the tested type into a typed list of records, in place, when nothing can tell: every element is already a record of exactly the type's layout, or an object that only the list holds with exactly the type's fields (as in freshly parsed data; an object rebuilt this way lists its fields in the type's order). It is the same list: pushes, element writes and writes made by a function taking the typed list are seen by every name. As for any typed list of records seen as `AnyVal`, a later object stored through an `AnyVal` view keeps only the type's fields, and storing a value that is not such a record faults.
- Otherwise (an element with extra or missing keys, an element held elsewhere whose layout differs, a list another thread can read) the list keeps its storage. Reading and writing an element or a field through the narrowed name works on the value as it is stored. Where the list leaves that name as a typed list (passed, bound or iterated) it is a read-only copy: a push to it is a runtime fault. An element that already had the type's layout is the original record, and a write to it is seen. An element that had to be copied faults when written, so no write is lost: decode the list with `T[].fromJson(value)` to get records that can be changed. A spread of such a record (`{ ...r }`) is a fresh, writable record. A value of a discriminated union read from parsed data (an element of a `(C | Q)[]` an `AnyVal` was used as) is likewise a copy of the object stored there, and writing its fields faults: decode with `fromJson` to change it. The parsed list itself is left as it is.
- A test does not convert the other objects it accepts. Where the tested type holds a map or a number list, reading and writing through the narrowed name (`v["n"]["a"][0] = 1`, at any depth) works on the value as it is stored, so the writes are shared. A parsed object is a record: it can be read as a `{ String: V }`, but cannot gain a key, and where it leaves the narrowed name as a map it is a read-only copy (a write to it is a runtime fault; decode with `fromJson` for a map to change).
- A list or map that another holder declared stays shared with the narrowed name only when what it was declared with is known to accept no more than the tested type, at every depth. A list, map or tuple declared with the very type tested (a discriminated union or a tuple included) is shared. Where the declared type accepts more (a `{ String: Int32 | String }` tested as `{ String: Int32 }`), or where that cannot be told (a container in a record held in a map), the narrowed name sees a read-only copy: a later write by the other holder is not seen, and a write to the copy is refused or faults. Use `fromJson` for a value that can be changed. Parsed data, which was declared with nothing, is shared.
- For a string-keyed map type `M = { String: T }`, `value is M` is true if `value` is an object with string keys (not the decode `Error` object) and **every value** conforms to `T` (same validator and number policy as `fromJson`, `std/json`, #148). Because `is` converts nothing, a numeric value must already carry the target representation: a float-valued map requires float-tagged values (an integer value is not a `Float64`), an integer-valued map requires integer values. `fromJson` is the converting form. With `T = AnyVal` there is nothing to check per value and the test is a cheap structural one. A union member that is such a map is checked the same way.
- For an integer-keyed map type `M = { Int32: T }` (any integer key family), `value is M` is true only if `value` is an int-keyed map whose keys are of that kind and every value conforms to `T`. A string-keyed object such as `{ "x": 2 }` is not an `M`. This is the same descriptor-based check `fromJson`/`validate` use, and it is constant-folded when the static type already is `M`.
- A run-time test can tell that a value is a function, not what its signature is, nor what an `Iterator`, `Stream`, `Promise` or `Shared` holds. `value is T` is therefore a compile-time error where passing it would claim one of these and the type of `value` does not already give it: testing an `AnyVal` or a type parameter for `(Int32) => Int32`, or for a record, list or map holding one, or choosing between union members that differ only in a signature. A test that chooses between members by kind or by a literal field (`"type"`) is allowed, as is `value is Function`. `has` narrows nothing and is not restricted.
- For a primitive type, `value is T` is true only if the runtime value has that exact type.
- For a literal, `value is "Dave"` is true only if the value equals the literal. The same holds for a literal **type** or a union of literal types (`type StopId = "r" | "o"`): `value is StopId` is true only if the value equals one of the literals — a literal type has no runtime tag of its own, so this is a value comparison, not a tag check (ADR-010). `T.fromJson` holds an integer literal type to its value in the same way, and, as `is` does, takes no float (`1.0`) for one inside an object or array.

The difference between `is T` and `has T` (§11.2) for an object type is therefore precisely whether field *types* are validated: `is` checks presence **and** type; `has` checks presence only. Both permit extra fields.

```txt
val describe = (input: String | Int32 | Null): String =>
  if input is Null then "No value"
  else if input is Int32 then "Int32"
  else "String"
```

```txt
val isDave = (input: String): Boolean =>
  if input is "Dave" then true
  else false
```

`is` is not supported against generic type applications. Writing `value is Result<Int32, String>` is a compile-time error. Match the underlying tagged shape instead (see §19).

`is` and `has` are expressions of type `Boolean` and may be used in any expression context, not only `if` conditions and `match` arms:

```txt
val isAdult = person has { age } && person["age"] >= 18
```

A string literal as a **value** (e.g. on either side of `is`) has base type `String`, not a singleton. `"Dave" is "Dave"` is true and is a runtime equality check; the type of the literal value `"Dave"` is `String`. A string literal in **type** position, however, *is* a singleton type — see §19 (tagged unions) and decision-list item 33 in Appendix B. So `value is "Dave"` tests value equality, whereas `type Name = "Dave"` declares a type whose only inhabitant is the string `"Dave"`.

A single `match` arm may not combine `is` and `has` patterns — each arm uses one keyword.

### 11.2 `has`

`has` performs a **structural compatibility** check — the value contains *at least* the requested shape, but may have additional fields.

- For a named object type `T`, `value has T` is true if every field of `T` is **present** in `value` (its keys exist). Field *types* are **not** validated — that is what `is T` adds (§11.1). Extra fields are permitted.
- For an inline shape `{ a, b }`, `value has { a, b }` is true if `value` is an object containing at least those keys.
- A literal is compared by value: in `value has { "kind": "rect" }` the field must be present **and** equal `"rect"`, and `value has "rect"` is `value is "rect"`.
- For a union `U`, `value has U` is true if `value has M` is true for any member `M`.
- For any other type (a scalar, `Null`, a list or a map), `has T` tests what `is T` tests.

`has` narrows nothing. `v has P` used as an expression gives the same answer as the match arm `has P`.

So `has` is the presence-only check and `is` is the presence-and-type check; both allow extra fields. Use `has` to test/destructure shape when the field types are already known or unimportant, and `is` when a successful match must guarantee the fields' types (e.g. before narrowing an `AnyVal` value to a typed shape).

```txt
val describeNamed = (input: AnyVal): String =>
  if input has { name } then "Named: ${input["name"]}"
  else "Unnamed"
```

For unions and generics, `is` and `has` apply only to concrete shapes, not to compound types. To inspect a tagged-union value, match against the underlying tag shape:

```txt
match result
  has { "type": "success", value } => ...
  has { "type": "failure", error } => ...
```

Writing `is Result<Int32, String>` is not supported; match the underlying shape instead.

## 12. Pattern Matching

Pattern matching is used to consume unions, inspect values, and destructure JSON-shaped data.

```txt
val describe = (input: String | Int32 | Null): String =>
  match input
    is Null =>
      "No value"

    is Int32 =>
      "Int32: ${input}"

    is String =>
      "String: ${input}"
```

### 12.1 `is` Patterns

`is` is the type-exact / shape-exact form. Its precise meaning depends on the pattern kind:

- **Primitive / literal / `Null`:** exact runtime-type or value match.
- **Named object type (`is Person`):** every declared field present and correctly typed, checked
  recursively; extra fields permitted (§11.1, ADR-029).
- **Array literal pattern (`is [a, b]`):** length-exact — the array must have exactly the listed
  number of elements.
- **Inline object pattern (`is { name }`):** the listed keys must be present (and any literal
  value-constraints satisfied); extra fields are permitted. (Inline `is { .. }` is a
  presence + value-constraint check, not a recursive field-*type* check — that is what a named
  object type `is T` adds.)

```txt
match input
  is Null => "No value"
  is "Dave" => "Big Dave!"
  is String => "String"
```

For arrays (length-exact):

```txt
match items
  is [] => "empty"
  is [one] => "exactly one item"
  is [first, second] => "exactly two items"
```

For objects (listed keys present; extra fields allowed):

```txt
match input
  is { name } => "has at least the field: name"
```

### 12.2 `has` Patterns

`has` means compatible, contains, or unpackable.

```txt
match input
  has { name } => "has a name"
```

For arrays:

```txt
match items
  has [first] => "at least one item"
  has [first, second] => "at least two items"
  has [first, ...rest] => "one or more items"
```

### 12.3 Pattern Guards with `when`

`when` adds a guard condition to a match arm.

```txt
val describeName = (input: String | Person | Null): String =>
  match input
    is Null =>
      "No name"

    is "Dave" =>
      "Big Dave!"

    has { name, age } when age > 30 =>
      "Old person: ${name}"

    has { name } =>
      "Young person: ${name}"

    is String =>
      "Name: ${input}"
```

The pattern must match first. If it matches, the `when` condition is evaluated; if the guard is false, matching continues with the next arm.

### 12.4 Catch-All `else` Arm

A `match` may end with an `else` arm. It matches any value not caught by an earlier arm. `else` is written `else => expr` and is indented at the same level as the other arms.

```txt
match input
  is Null => "null"
  is String => "string"
  else => "other"
```

`else` is the only catch-all form — there is no wildcard `_`.

### 12.5 Match Arm Layout

Each arm begins on its own line, indented one level deeper than the `match` keyword. Writing multiple arms on the same line is invalid:

```txt
// invalid
match input
  is Null => "x" is "Dave" => "y"
```

The arm body may be a single expression on the same line as `=>`, or a block on subsequent lines indented one level deeper than the arm:

```txt
match input
  is Null => "no value"

  has { name, age } =>
    val label = if age > 30 then "old" else "young"
    "${label}: ${name}"
```

Every arm must begin with `is`, `has` or `else`. A bare literal or wildcard such as `true =>`, `0 =>`, `"x" =>` or `_ =>` is **not** a pattern and is a parse error (it is never silently treated as `else`). Write `is true =>` / `is 0 =>` for a literal, or `else =>` for a catch-all (there is no `_` arm).

### 12.6 Match Exhaustiveness

A `match` that omits `else` must exhaustively cover the static type of the scrutinee. Exhaustiveness is enforced as follows:

- For closed unions whose arms are all `is` patterns over primitive types, `Null`, or literal values, exhaustiveness is a **compile-time error** when not covered.
- For all other patterns (`has`, structural shapes, tagged unions, mixed arms), exhaustiveness is a **warning** only.
- A string- or integer-literal member of a union (or a literal type on its own) is covered by an `is` arm for that literal, or by an arm whose type takes it (`is String` for `"on"`). The diagnostic names only the members left uncovered.
- A structural `is { "k": T, .. }` / `is { "k": name, .. }` arm covers a record variant when every value of that variant satisfies the pattern (each named field is declared by the variant, with no literal constraint, and any type test equals the field's type). Such arms therefore cover a union of anonymous record variants (`{ "n": Int32 } | { "s": String }`); a variant no arm covers is still reported.

Adding a guard-free `else` always satisfies exhaustiveness. Guarded arms (`else when cond =>`, `is T when cond =>`) never count towards coverage, because the guard may be false: a guarded `else` is not a catch-all and a guarded `is T` does not cover `T`. If the only catch-all is a guarded `else` and the guard-free arms do not fully cover a closed type (a union or `Boolean`), the match is a compile-time error ("match is not exhaustive", help: add a final `else =>`). A match whose arms are all guarded with no `else` receives the ordinary non-exhaustive diagnostic for its scrutinee type.

## 13. Type Narrowing

`is`, `has`, `if`, and `match` may narrow union types.

```txt
val display = (input: String | Null): String =>
  if input is Null then "missing"
  else input
```

Inside the `else` branch, `input` is narrowed to `String`.

```txt
val display = (input: String | Int32): String =>
  match input
    is String => input
    is Int32 => input.toString()
```

Narrowing carries into:

- the matched branch of an `if`/`else`,
- the matched arm of a `match`,
- nested blocks within either,
- the right-hand side of a `&&` whose left-hand side is a narrowing test (e.g. `if input is String && input.length() > 0 ...`).

A test against a **literal type** narrows a wider value to the literal(s) (ADR-010). With `type StopId = "r" | "o" | "y"` and `c: String` (or `String | X`), `c is StopId` narrows `c` to `StopId` in the matched branch/arm, and `c is "r"` (`if` or a `match` arm) narrows it to `"r"`. The other branch keeps the original type — a `String` that is not `"r"` is still a `String` — unless the value was itself a literal union, in which case it narrows to the remaining members:

```txt
type StopId = "r" | "o" | "y"

val toStop = (c: String): StopId | Null =>
  match c
    is StopId => c        // c: StopId
    else => null          // c: String

val next = (s: StopId): StopId =>
  if s is "r" then "o"    // s: "r"
  else s                  // s: "o" | "y"
```

The same applies to integer-literal types over an `Int32` value (`n is 3`, `n is Port` with `type Port = 80 | 443`). The runtime test compares the value (§11.1).

An integer-literal type, or a union of them, is stored as an `Int32` when every member fits and as an `Int64` when any member does not (`type Big = 1 | 5000000000`). Either way it is an operand of arithmetic, ordering and bitwise operators at that integer type, and it widens to `Int64`.

A literal is checked against the **expected type** wherever one is known — a declared return, an annotation, an argument, and through `if`/`else` branches, `match` arms, block tails, `return` expressions and callback bodies — so a literal in a branch keeps its literal type: `(c: String): StopId | Null => if c == "r" then "r" else null` type-checks, and a literal that is not a member (`"x"`) is a type error.

A null test on an **index read** narrows a re-read of the same index place: `if m[k] != null then m[k] …` (and `m[k] ?? d`) reads `m[k]` as `T` rather than `T | Null` in the guarded branch. The place may be **compound** — an identifier root followed by any number of stable index steps (string-literal or simple-identifier keys), e.g. `service["dates"][date]` — so `if service["dates"][date] != null then service["dates"][date]` narrows the inner map read. The narrowing is invalidated if any identifier the place mentions (its root or a key variable) is reassigned, or a write lands through the same root. It is also invalidated by an index write that **may** reach the place through another name for the same container — a record, map or array of a compatible type, a possibly equal key (two different string literals are never equal), and a value that can be `Null` — and it does not carry into a function literal (a closure, a loop callback, an `async` thunk), whose body may run after the check stopped holding. A rejected read reports the line that dropped the narrowing; read the value once instead (`val o = a["o"]`, then check `o`). The right-hand side of an assignment is still checked with the narrowing, since it runs before the write.

An **assignment** to an index place narrows a re-read of that same place to its assigned non-null type, mirroring the `if m[k] != null` narrowing. After `m[k] = e` where `e` is non-null (e.g. `m[k] = m[k] ?? []`), subsequent reads of `m[k]` are typed `V` (the slot's declared non-null value type) rather than `V | Null`, so the `m[k] = m[k] ?? []` then `m[k].push(x)` idiom type-checks without re-testing for null. A stable index step's key may itself be a stable place-path (`m[row["from_stop_id"]]`), so this works for nested keys too. The narrowing holds forward across statements until invalidated — by reassigning any identifier the place mentions (its root, a key variable, or any identifier in a nested key path), a write through the same root or one that may alias it, **any function call**, a function-literal boundary (which could mutate the map), or the end of the enclosing block, unless the block runs exactly once as part of the statements around it and the place mentions nothing the block declares. A write of a non-null value *inside* the container at a place (`m[a][b] = x` for the place `m[a]`) leaves that place narrowed.

**Later operands of a condition.** What a test in one operand of `&&` or `||` narrowed may be undone by an operand to its right.

- Where that operand certainly writes the tested variable or field with a value the narrowing excludes (a call of a `val` function of the module, or a function literal, that writes it unconditionally: `if x != null && clear() then x + 1`, where `clear` sets `x = null`), the narrowing ends and the use is a type error.
- Where it only may (an imported function, a function value, a conditional write, a write through another name), the program compiles and the narrowing stands, and each read made under it tests the value: if it no longer has the narrowed type, the program stops with a runtime error naming the place. Bind the value to a `val` and test that to avoid the test.
- Where nothing can have written it (`val` functions of the module that write nothing, function literals that write nothing, library functions that only read their arguments, a local `var` that no function literal assigns), there is no test.

**Calls after a test.** A call made where a `var` is narrowed (in the branch, a match arm, a guard, after an early return) that certainly or visibly assigns it ends the narrowing. Where the call only might (the function that assigns is declared further on, or arrives as a parameter or through an import), the narrowing stands and the first read after the call tests the value, stopping the program with a runtime error naming the variable if it no longer has the narrowed type. There is no test where nothing the call runs can assign the variable. Narrowings of an index place are ended by a call, as above.

**Where paths meet** (after an `if`, a `match`, `&&`/`||` or `??`), an index place is narrowed when every path that reaches that point leaves it narrowed, whether by a test or by an assignment. This is what types get-or-create: after `if m[k] == null then m[k] = v`, `m[k]` is `V`. The same holds for `if m[k] is Null then m[k] = v` and for `match m[k]` with an `is Null => m[k] = v` arm (arms after an unguarded `is Null` arm see `m[k]` non-null). A path that ends in `return` does not count, and a path that might have changed the place (a call, a write through another name) leaves it nullable after the meeting point. The left operand of `??` is never made non-null by these rules, so `m[k] ?? d` stays valid where `m[k]` is known to hold a value.

Narrowing is invalidated on the first assignment to a `var` whose narrowed type would no longer hold.

A structural `is` test on a value whose type has exactly one record member that can match (`user is Named`, with `User = { "name": String | Null }` and `Named = { "name": String }`; the value may be a `User`, a `User | Int32`, a union with `Error` or `Null`, or any record whose field types the test tightens) keeps the value as that **same record**. It is not converted, so writes through the narrowed name change the real record, and every field the test tightens gets a place fact (`user["name"]` is `String`). Reads of such a field come straight from the stored record, and a write `user["name"] = "Bob"` changes it. A fact ends like an index-place fact (and, like a null-test fact, survives a read-only library call; a fact from an assignment ends at any call): by a reassignment, by a write through another name whose value may not fit the fact's type (a write of `null` or of a differently typed value; a write to another field leaves it), by a function-literal boundary, and by a call, except a call to a library function that only reads its arguments (`print`, `length`, string and number functions) and is not replaced by a mock. A use of the whole value (`greet(user)`, `val n: Named = user`) converts it as for any value, and is accepted only while every fact still holds; when one was dropped, the error names the write or call that dropped it. Sum types with a discriminator, exact members, maps, and fields whose type is itself a sum get no facts and narrow as before. A map narrowed by `is Named` is read and written as the map.

When the tested value is a boxed union or an `AnyVal`, a binding `val v = user` inside the arm keeps the boxed value with the narrowed type whenever `v` is written in its block, so the write changes the real record; a `v` that is only read is an ordinary projection. A record put into a union whose named member it fits is stored as the caller's own record, wherever it flows in (an argument, `push`, a field, an array element, a return), so narrowing to that member shares it. (So is assigning into an element of a union array or a union map value, `a[0] = user`; the nodes of a sum type such as `A | B` with tagged variants are converted copies, and writing to one through a call is the compile error of §5.9.1.) Any other use that would write to a converted copy of the narrowed value is the compile error of §5.9.1.

```txt
val user: User | Int32 = { "name": "Al" }
match user
  is Named =>
    val v = user
    v["name"] = "Bob"   // user["name"] is "Bob"
  else => print("else")
```


---

# Part V — Functions

## 14. Functions

### 14.1 Function Expressions

```txt
val add = (a: Int32, b: Int32): Int32 =>
  a + b
```

Each parameter (a name, an optional `: Type`, an optional `= default`, or a destructuring pattern, §17.7) must be followed by `,` or `)`; any other token there, such as a stray `]` or `}` or a missing comma, is a parse error.

Return types may be inferred where possible.

A parameter with neither an annotation nor a type from its context (§14.5, a callback's expected
type) takes its type from the first use of the function: a call, or passing the function by name
where a function type is expected. Every later use must agree with it (a parameter that should take
several types is a type parameter, `<T>(x: T) => …`). An empty array argument types nothing. The
body is then checked as if the type were written:

```txt
val sub = (a, b) => a - b
sub(5, 3)              // a and b are Int32: 2
sub("x", "y")          // error: `a` took its type, Int32, from its first use
```

Holding the function under a function type (an annotated `val`, a record field, a list element)
does not type the parameter, but the function must fit that type with its parameters taken from it:
`(x) => x` is an `(Int32) => Int32` and a `(String) => String`, never an `(Int32) => String`. Where a
use does type the parameter, every such place must agree with it too.

A parameter no use types is dynamic, as is one given a default with `??`. Only uses in the
function's own module type it: an importer of an exported function never does. Where a body's types
depend on another body's, through a chain of more than seven such functions, arithmetic on a parameter
may still be a compile-time error asking for the annotation.

A function body takes one of two forms, as in a JavaScript arrow function:

- a **single-expression body**: one expression, written on the `=>` line or on its own indented lines, whose value is the result (§14.2);
- a **multi-statement body**: more than one statement, which run in order and which produces a value only through `return` (§14.3).

### 14.2 Single-expression Functions

```txt
val add = (a: Int32, b: Int32) => a + b
val double = x => x * 2
val sq = (n: Int32) => n * n
```

A body that is a single expression is returned implicitly, wherever it is written: on the `=>` line, on the next line, or as an indented block of one expression. It needs no `return`:

```txt
val g = (n: Int32): String =>
  match n
    is 1 => "one"
    else => "many"
```

The branch blocks of a single `if` or `match` are ordinary value blocks and need no `return`. A single-expression body may still contain a `return` in statement position in its branches: `if c then return 1 else 2` is `1` or `2`, and `if c then return 1` alone is `Int32 | Null`. It may span several lines, which is common inside call arguments, where indentation is not significant (§2.2):

```txt
val rows = trips.map(t =>
  {
    ...t,
    "service": services[t["serviceId"]]
  }
)
```

### 14.3 Multi-statement Bodies and `return`

A body of more than one statement (indented lines, or an inline body with `val`/`var`) is a sequence of statements; the function returns a value only through `return`:

```txt
val total = (price: Float64, quantity: Int32): Float64 =>
  val subtotal = price * quantity.toFloat64()
  val tax = subtotal * 0.2
  return subtotal + tax
```

Only the statements of the body itself are counted. A single-expression body whose branches hold several statements is still a single-expression body (§14.2). A body that is just `return e` is also fine.

A multi-statement body that reaches its end without executing a `return` returns `Null`, like a JavaScript function that falls off its end returning `undefined`. The final expression of such a body is therefore an ordinary statement whose value is discarded, not the result:

```txt
val log = (msg: String) =>
  val line = "log: ${msg}"
  print(line)                  // more than one statement, no `return`: returns Null
```

If the function declares a return type that does not include `Null`, a block that can reach its end is a compile error pointing at the end of the body:

```txt
val inc = (n: Int32): Int32 =>
  val m = n + 1
  m                            // error: missing `return`
```

`if`, `match` and block expressions remain values wherever an expression is expected: `val x = if c then 1 else 2` is unchanged, and so are the arms of a `match` used as a value. Only the final value of a multi-statement function body needs `return`.

### 14.4 `return`

`return` is a statement. `return expr` leaves the innermost enclosing function with the value of `expr`; a bare `return` leaves it with `Null`.

```txt
val parseAge = (s: String): Int32 | Error =>
  val n = s.toInt32()
  if n is Error then return n
  if n < 0 then return { "type": "error", "message": "negative age" }
  return n
```

- **Anywhere in a function body.** `return` may be used as a statement of the function's body, or as the body of an `if` branch or `match` arm that is itself a statement of that block, to any depth. Statements after a `return` on the same path are unreachable and produce a warning.
- **Innermost function.** `return` inside a lambda returns from that lambda, not from the function around it. A callback such as `xs.for(x => ...)` cannot end the surrounding function early; use a value-returning combinator (`find`, `while`) or restructure.
- **Typing.** The function's result type is the union of the types of all returned expressions and, when the end of the body is reachable, `Null`. With a declared return type, each `return` is checked against it. After `if cond then return …`, the code that follows is checked under the condition being false, so `if r is Error then return r` narrows `r` for the rest of the block (§13).
- **Tail calls.** `return f(x)` in tail position of a self-recursive function is a tail call and is optimised like any other (§28.3); the implementation turns every `return` into the tail value of an `if`/`match` chain, so it adds no cost.
- **Statement position only.** `return` is not an operand: `f(return 1)` and `1 + return 2` are errors, as is `return` outside any function (module top level) and `return` in an expression body (`x => if c then return 1 else 2`; use an indented block).
- **Early return with a value binding.** A `val` or `var` initialiser may itself contain a `return` in a branch: `val v = if c then return null else compute()` returns `null` when `c` holds and otherwise binds `v`.

`return` is a reserved word (§2.4).

### 14.5 Default Parameter Values

A parameter may declare a default value with `= expr` after its (optional) type
annotation, making it optional at the call site. Optional parameters must be
last. See §15.6 for the full semantics.

```txt
val greet = (name: String, greeting: String = "Hello") =>
  "${greeting}, ${name}"
```

A `val` bound to a function-type annotation is checked against it (as `var` is):
unannotated parameters take the annotated types, the body must produce the annotated
return type, and callers always see the annotation. The literal may declare wider
parameter types (`(x: Int32)` under `(Int8) => …`) or a narrower numeric return (widened
at the boundary), and may take fewer parameters than the annotation; it may not take more,
declare a parameter that does not accept the annotated one, or return something not
assignable to the annotated return type — those are type errors. The opaque `Function`
annotation imposes no signature (the binding keeps the literal's own function type).

### 14.6 Function Overloading

Several functions in the same scope may share a name, provided they differ in
their **parameter types**. They form an **overload set**; each call selects one
member based on the types of its arguments.

```txt
val area = (c: Circle): Float64 => 3.14159 * c["radius"] * c["radius"]
val area = (r: Rect): Float64   => r["width"] * r["height"]

area(myCircle)   // selects the Circle overload
area(myRect)     // selects the Rect overload
```

**Dispatch is over all arguments.** Selection considers the whole tuple of
argument types, not just the first:

```txt
val combine = (a: Int32, b: Int32)  => a + b
val combine = (a: Int32, b: String) => "${a}${b}"

combine(1, 2)     // Int32, Int32  overload
combine(1, "x")   // Int32, String overload
```

**Resolution rules.** For a call `f(a₁ … aₙ)` where `f` is an overload set:

1. A candidate is **applicable** if its arity matches (after default parameters
   are filled, §15.6, and allowing for callback arity-width subtyping, §5.8) and
   every argument's type is assignable to the corresponding parameter's type.
2. The **most specific** applicable candidate is chosen: candidate `A` is
   preferred over `B` when every parameter of `A` is a subtype of the
   corresponding parameter of `B`. A concrete overload is preferred over a
   generic one that matched only by instantiating a type variable.
3. If specificity leaves no unique winner, a **numeric-conversion tie-break**
   applies: among the remaining candidates, the one whose arguments convert most
   cheaply wins, where a same-signedness widening (and least width gap) beats a
   cross-signedness or int→float conversion. This resolves overloads on numerics
   that are mutually incomparable by subtyping — e.g. an unsigned argument prefers
   a `UInt64` overload, a signed one an `Int64` overload. Only numeric widenings
   break the tie; non-numeric positions do not.
4. If **no** candidate is applicable, it is a compile error
   (`no matching overload`).
5. If candidates remain tied after the numeric tie-break, it is a compile error
   (`ambiguous call`).

**Literal arguments.** A string or integer literal is first matched at its default
type (`String`, `Int32`). Only when no overload takes the call that way is it matched
as the literal itself, so `f("on")` finds an overload taking `"on" | "off"` (and
`f(200)` one taking `UInt8`); two
such overloads, neither more specific, are an `ambiguous call`.

**Resolution is static.** The overload is chosen at compile time from the
*static* types of the arguments; there is no runtime dispatch.

**Union arguments must resolve unambiguously.** An argument is matched by its
static type as a whole. A union argument is applicable to a parameter only if the
*entire* union is assignable to it. A union that would select different overloads
for different members therefore matches none, and the call is a compile error —
the compiler never silently inserts a runtime branch to choose an overload.

```txt
val show = (n: Int32)  => "int"
val show = (s: String) => "str"

val x: Int32 | String = …
show(x)   // error: no overload of `show` accepts `Int32 | String`
```

**`AnyVal` arguments must resolve unambiguously.** An `AnyVal` argument says
nothing about which overload it fits, so it is not used to pick between them. If
more than one overload could accept an `AnyVal` argument in that position, and
those overloads differ there, the call is a compile error (`ambiguous call`).
Narrow the value first (`is`, `match`, `fromJson`) or give it a concrete type. If
an overload takes `AnyVal` (or a type parameter) in that position, that overload
is chosen.

```txt
val count = (a: Item): Int32   => 1
val count = (a: Item[]): Int32 => length(a)

val v: AnyVal = …
count(v)   // error: ambiguous call — argument 1 is `AnyVal`
```

**Distinguished by parameters only.** Two overloads with identical parameter
types are a compile error even if their return types differ — the return type is
never used to select an overload. Only functions may overload; a name cannot be
both a non-function value and an overload set.

## 15. Function Calls and Partial Application

### 15.1 Function Calls

```txt
val result = add(1, 2)
```

### 15.2 Partial Application

Functions may be partially applied from left to right. Partial application is
requested with an **explicit trailing comma** after the supplied arguments; the
result is a new function awaiting the remaining arguments.

```txt
val addTen = add(10,)
val fifteen = addTen(5)
```

The type of `addTen` is `(Int32) => Int32`.

A call without a trailing comma is a complete call. If it supplies fewer
arguments than the function declares, the omitted trailing parameters must have
default values (see §15.6), which are filled in; otherwise it is an error (§15.2).
The trailing comma is what distinguishes "call now, using defaults for the rest"
from "partially apply." A trailing comma on a fully-saturated argument list has
no effect.

```txt
val add = (a: Int32, b: Int32) => a + b

val f  = add(10)    // error: add has no default for `b`; use add(10,) to curry
val g  = add(10,)   // partial application — g : (Int32) => Int32
val s  = add(1, 2)  // complete call
```

### 15.3 Over-Application Is an Error

Supplying more arguments than a function expects is a compile-time error.

```txt
val add = (a: Int32, b: Int32) => a + b

val bad = add(1, 2, 3)   // error: add takes 2 arguments, got 3
```

### 15.4 Argument Evaluation Order

Argument expressions are evaluated left to right before the function is called.

### 15.5 No Tuples

Parentheses are argument lists, not tuples. There are no language-level tuples.

This syntax is not a tuple value:

```txt
("hello", 1)
```

It is an argument list, and is only meaningful in call or dot-application contexts (see §16.1).

### 15.6 Default Argument Values

A parameter may declare a default value with `= expr` after its (optional) type
annotation. Such a parameter is **optional**: a complete call (no trailing comma)
may omit it, and the default expression is evaluated to supply the missing value.

```txt
val greet = (name: String, greeting: String = "Hello") => "${greeting}, ${name}"

greet("World")          // "Hello, World"   — greeting defaulted
greet("World", "Hi")    // "Hi, World"
```

Rules:

- **Optional parameters must be last.** Once a parameter has a default, every
  parameter after it must also have one. A required parameter following an
  optional one is a compile-time error.
- A default expression is type-checked against its parameter's type.
- A default expression may reference parameters declared **before** it (and any
  outer binding in scope), so defaults can chain:

  ```txt
  val box = (w: Int32, h: Int32 = w, area: Int32 = w * h) => area
  box(4)        // area = 4 * 4 = 16
  box(4, 3)     // area = 4 * 3 = 12
  ```

- Default values are filled left-to-right for the omitted trailing parameters.
  A complete call must still supply at least the **required** (non-defaulted)
  parameters; supplying fewer is an error (§15.2).
- Default-fill applies uniformly to direct calls, dot-application
  (`x.f(...)`, §16), and calls through a first-class function value
  (`val g = greet; g("World")`).
- The defaults belong to the function value. A `var`, list or parameter can hold
  functions that require different numbers of arguments; a call that passes fewer
  arguments than the value requires is a runtime error.
- To partially apply a function that has defaults — rather than fill them — use
  an explicit trailing comma (§15.2): `greet("World",)` yields a function
  awaiting `greeting`.

Default values are evaluated by the *defining* module, so an imported function
carries its defaults across module boundaries.

## 16. Dot Application

Dot syntax applies the expression on the left as the first argument to the function on the right.

```txt
x.f(y, z)
```

is equivalent to:

```txt
f(x, y, z)
```

Example:

```txt
val direct = substring("myString", 1, 5)
val dotted = "myString".substring(1, 5)
```

### 16.1 Dot Partial Application

Writing `x.f` with no argument list is partial application of `f` with `x` as the first argument.

```txt
val takeFirstFive = "myString".substring
val result = takeFirstFive(0, 5)
```

is equivalent to:

```txt
val takeFirstFive = substring("myString")
val result = takeFirstFive(0, 5)
```

Multiple arguments may be supplied in a leading parenthesised list to the left of the dot:

```txt
val takeNext = ("myString", 1).substring
val result = takeNext(5)
```

is equivalent to:

```txt
val takeNext = substring("myString", 1)
val result = takeNext(5)
```

The `(x, y).f` form is the only place where a parenthesised comma-separated list appears outside of a call site — and it is still an argument list, not a tuple.

### 16.2 Method Calls Require Parentheses

A function with no further arguments must still be called with `()`. There is no implicit invocation.

```txt
val n = items.length()      // correct
val n = items.length        // partial application — n is a function
```

### 16.3 Chaining

```txt
val result = "  hello  "
  .trim()
  .toUpper()
```

Equivalent to:

```txt
val result = toUpper(trim("  hello  "))
```

---

# Part VI — Data and Numerics

## 17. Destructuring

Destructuring is supported in `val` bindings, function parameters, pattern matching, and imports.

In a `val` or a parameter, a pattern that no value of the type could satisfy is a compile-time error:
an object pattern needs a record or a map, an array pattern an array or a tuple with at least as many
elements. A union passes where any of its members does, and `AnyVal` is checked when the program runs.

### 17.1 Object Destructuring

```txt
val person = {
  "name": "Bob",
  "age": 42
}

val { "name": name, "age": age } = person
```

### 17.2 Object Destructuring Shorthand

In destructuring patterns, bare names are shorthand for quoted JSON keys with the same local binding name.

```txt
val { name } = person
```

is equivalent to:

```txt
val { "name": name } = person
```

This shorthand does not change object literal syntax. Object literals still require quoted keys.

### 17.3 Object Alias Binding

```txt
val { "name": displayName } = person
```

### 17.4 Nested Destructuring

```txt
val {
  "name": name,
  "address": {
    "city": city
  }
} = person
```

### 17.5 Array Destructuring

```txt
val [first, second] = ["a", "b"]
```

### 17.6 Rest Spread

Array rest spread:

```txt
val [first, ...rest] = ["a", "b", "c"]
```

Object rest spread:

```txt
val { name, ...remaining } = person
```

Object spread is also valid in object *expressions*; see §3.3.

### 17.7 Function Parameter Destructuring

A function parameter may be a destructuring pattern — object or array — instead of a plain name. The
pattern's bindings are introduced at function entry, with the same element/field types as the
equivalent `val` destructuring (§17.1, §17.5): positionally from a tuple/fixed-array parameter type
(`[T0, T1]` binds `a: T0`, `b: T1`), or from the array element for an `Array(T)` parameter. Nested
patterns and a trailing array `...rest` are supported to the same extent as `val`.

```txt
val describePerson = ({ name, age }: Person): String =>
  "${name} is ${age}"

val sumPair = ([a, b]: Int32[]): Int32 =>
  a + b
```

In **argument position** a single destructuring parameter may also be written *bare*, without the
surrounding parentheses — the destructuring analogue of the bare single-identifier lambda `x => …`
(§18). Both forms are equivalent:

```txt
// bare (argument position only)
pairs.for([a, b] => print(a + b))
items.for({ name, age } => print(name))

// parenthesized (also required for multiple parameters)
pairs.for(([a, b]) => print(a + b))
m.for((key, [a, b]) => print(key))
```

A bare destructuring lambda is recognised by a bracket-balanced `[ … ]` or `{ … }` immediately
followed by `=>`; an array or record *literal* argument (no trailing `=>`) is unaffected — e.g.
`xs.push([1, 2])` and `f({ "a": 1 })` parse as literals.

## 18. Iteration

Iteration is represented using opaque runtime types rather than JSON-shaped objects containing functions.

```txt
Iterator<T>
```

An `Iterator<T>` is a stateful traversal that produces values of type `T`. An *iterable* is any value that can be iterated — in practice an array or an `Iterator<T>`. "Iterable" is a conceptual notion, not a resolvable type name (§4.1); the `for` builtin accepts arrays and iterators directly.

Arrays can be iterated without conversion.

```txt
val ints: Int32[] = [1, 3, 5]

ints.for(num =>
  print(num * 2)
)
```

### 18.1 `for` Is a Built-in

`for` is a built-in function provided by the compiler. It has privileged access to the internals of opaque iterator values and is the only function that consumes an iterator by stepping through it.

```txt
for: <T>(arr-or-iterator, (T) => Null) => Null
```

All other iteration combinators (`map`, `filter`, `reduce`, etc.) are ordinary library functions defined in terms of `for`.

### 18.2 Iterator Construction

The `iter` function constructs an opaque iterator from state-transition functions.

```txt
iter: <State, T>(
  () => State,
  (State) => Boolean,
  (State) => State,
  (State) => T
) => Iterator<T>
```

The arguments are:

1. **initial-state producer** — a thunk that returns a fresh starting state. It is a thunk (not a value) so that a consumer may restart the iterator by calling it again.
2. **continuation predicate** — given the current state, returns true if iteration should continue.
3. **next-state function** — given the current state, returns the next state.
4. **current-value function** — given the current state, returns the value to yield.

Example:

```txt
val list: String[] = ["a", "b", "c"]

val listIterator: Iterator<String> = iter(
  () => 0,
  i => i < list.length(),
  i => i + 1,
  i => list[i]
)
```

The returned value is an `Iterator<String>`. Its internal state is not accessible as JSON.

Invalid:

```txt
listIterator["next"]
listIterator["current"]
```

#### 18.2.1 Restartability

Because the initial-state producer is a thunk, consumers may obtain a fresh starting state for the same iterator. Whether a particular `Iterator<T>` is safely restartable depends on the closure over external state in its four functions. The language guarantees that calling the initial-state producer again returns a fresh logical start; it does not guarantee anything about external side effects.

### 18.3 Array Iteration

Arrays can be converted to iterators using `iterOf`.

```txt
iterOf: <T>(T[]) => Iterator<T>
```

### 18.4 Range Iteration

`range` is an ordinary library function in `std/iter`. It gives the half-open integer sequence as an `Iterator<Int32>` (empty when `start >= end`); a three-argument overload takes a step, counting down for a negative step, and returns an `Int32[]`.

```txt
range: (Int64, Int64) => Iterator<Int32>
range: (Int64, Int64, Int64) => Int32[]     // start, end (exclusive), step
```

The bounds take any integer type and are truncated to `Int32`. A step of `0` is a runtime error (`range: step must not be 0`).

```txt
range(0, 10).for(i =>
  print(i)
)
```

### 18.5 Iterator Functions

The standard iterator functions accept arrays or `Iterator<T>` values and use dot application for fluent chaining. They live in `std/iter` and, when applied to a `Stream` receiver instead, dispatch to a lazy/fallible form (§18.7).

```txt
for:    <T>(arr-or-iterator, (T) => Null) => Null
map:    <T, U>(T[], (T) => U) => U[]
filter: <T>(T[], (T) => Boolean) => T[]
reduce: <T, U>(T[], U, (U, T) => U) => U
```

```txt
val squares = range(0, 10)
  .map(i => i * i)

val evenSquares = range(0, 10)
  .map(i => i * i)
  .filter(i => i % 2 == 0)

val total = [1, 2, 3]
  .reduce(0, (sum, value) => sum + value)
```

### 18.6 Iterator Design Rule

Iterator behaviour is not represented as a JSON object with function fields.

Invalid model:

```txt
type Iterator<T> = {
  "start": Function,
  "continue": Function,
  "next": Function,
  "current": Function
}
```

This is not used because JSON-shaped types should describe JSON-shaped data. Iterators are runtime traversal values, not JSON data.

### 18.7 Receiver-Dispatched Combinators

The iterable combinators — `map`, `filter`, `reduce`, `for`, `while`, `take`, `drop`, `flatMap`, `takeWhile`, `dropWhile`, `flatten`, `concat`, `find`, `some`, `every` — and the iterator constructors `range`, `iter`, `iterOf` are a **single** vocabulary that works over any iterable source: an array, an `Iterator`, or a `Stream` (§27.9). They live in one module, `std/iter`, and **dispatch on the static type of the receiver** (their first argument, in dot-application terms). This is Lin's first-argument-dispatch model (§16) applied to the combinator set.

The same name behaves differently depending on the receiver:

- Over an **array** or `Iterator` the combinator is **eager**: it materialises and returns an array (`U[]`) or a scalar terminal value.
- Over a **`Stream`** an *adapter* combinator is **lazy**: it returns a new `Stream<U>` node and reads nothing until a terminal drives it; a *terminal* combinator drives the stream on the calling thread and returns its result.

Because a stream read is fallible (§27.9.4), a combinator that **terminates** a stream gains an `| Error` arm:

```txt
                          Array / Iterator        Stream<T>
map(f)                    U[]                     Stream<U>            (lazy adapter)
filter(p)                 T[]                     Stream<T>            (lazy adapter)
take(n) / drop(n)         T[]                     Stream<T>            (lazy adapter)
flatMap / take|dropWhile  ...[]                   Stream<...>          (lazy adapter)
flatten                   AnyVal[]                  Stream               (lazy adapter)
concat                    T[] or AnyVal[]           Stream               (lazy adapter)
for(f)                    Null                    Null | Error         (terminal)
while(p)                  Null                    Null | Error         (terminal)
reduce(init, f)           U                       U | Error            (terminal)
find(p)                   T | Null                T | Null | Error     (terminal)
some(p) / every(p)        Boolean                 Boolean | Error      (terminal)
```

#### Order of callbacks

Over an array or `Iterator`, each combinator of a chain finishes before the next one starts. With `f` and `g` applied
to three elements,

```lin
xs.map(f).for(g)
```

runs `f f f g g g`, exactly as when the intermediate list is named (`val ys = xs.map(f)` then `ys.for(g)`). A
`reduce` initial value is likewise evaluated after the stages before it have finished.

An implementation may run a chain as one loop only where a program cannot tell the difference. A step that can only
stop with a fault is the exception: which side effects of the other steps had happened before a fault is not
specified.

A `Stream` chain is lazy and runs item by item (§27.9).

#### Condition-only `while` overload

`while` has a second overload that takes a **zero-argument closure** `() => Boolean` and repeatedly calls it, looping while it returns `true`. This is the imperative `while`-loop idiom:

```lin
import { while } from "std/iter"
var i = 0
while(() =>
  i = i + 1
  return i < 10
)
// i == 10
```

This form always returns `Null`. It is distinct from the iterable `while(xs, pred)` form; ADR-014 overload resolution picks the correct overload from the arity of the call. The implementation is a tail-recursive Lin function (TCO applies — constant stack regardless of iteration count).

The dispatch is a closed, type-directed special-case over this fixed name set, not general function overloading. The precedent is `for` (§18.1), which already returns `Null` over an array and `Null | Error` over a stream. One import gives a single fluent chain that runs eagerly over an array and lazily, with bounded memory, over a stream:

```txt
import { map, drop, take, reduce } from "std/iter"
import { readStream } from "std/stream"

val total = readStream("data.csv")
  .lines()                                   // Stream<String>
  .drop(1)                                   // Stream<String>  (lazy)
  .take(4)                                   // Stream<String>  (lazy)
  .map(line => line.length())                // Stream<Int32>
  .reduce(0, (acc, n) => acc + n)            // Int32 | Error  (terminal)
```

The combinators are **not** dual-exported: each name has exactly one home (`std/iter`). The array-shaped operations that genuinely require a materialised, indexable, ordered array — `push`, `slice`, `set`, `at`, `length`, `reverse`, `sort`/`sortBy`, `zip`, `unique`, `chunk`, `compact`, `partition`, `sum`/`product`/`min`/`max`, etc. — stay in `std/array`; `std/stream` exports only stream-specific sources, sinks, and terminals (`readStream`/`writeStream`/`writeLines`/`drain`/`collect`/`readText`/`promise`/`close`/`lines`/`chunks`).

A combinator call whose receiver is statically a `Stream` takes the lazy form. Where the receiver may or may not be a stream (a `T[] | Iterator | Stream` union, as in a user-defined `Iterable` parameter), the choice is made at run time and the result type is the union of both forms' results, so a terminal may also yield an `Error`. A combinator used as a value has only the eager form, and its type accepts no `Stream`. Streams are also affine resources (§27.9.5): a combinator that routes to the stream backend **consumes** (moves) the stream, so a stream chain is single-use. See ADR-038.

## 19. Tagged Unions

Tagged unions are represented with structural JSON object types. The discriminant field uses a
**string-literal singleton type** (`"success"` / `"failure"`), so the tags are checked at compile
time: a literal in this position admits only its exact value, an object literal carrying the wrong
tag (or no tag) is a **compile-time type error**, and assigning a value to a `Result<…>` selects
the matching variant by its discriminant. The `match`/`has` arms then discriminate the variants at
runtime via the `"type"` field.

```txt
type Result<T, E> =
  | { "type": "success", "value": T }
  | { "type": "failure", "error": E }
```

Both the multi-line leading-`|` form above (the canonical spelling) and the equivalent single-line
form `type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }`
parse. In the multi-line form the leading `|` is optional on the first variant; a `|` may also
begin a continuation line.

```txt
val divide = (a: Float64, b: Float64): Result<Float64, String> =>
  if b == 0.0 then {
    "type": "failure",
    "error": "Cannot divide by zero"
  }
  else {
    "type": "success",
    "value": a / b
  }
```

Consuming the result:

```txt
val message = match divide(10.0, 2.0)
  has { "type": "success", value } =>
    "Result: ${value}"

  has { "type": "failure", error } =>
    "Error: ${error}"
```

### 19.1 Writing a field of a tagged-union value

A tagged union is a reference value like a record: a field write is visible through every binding of
the same value. A write `x["f"] = v` to an identifier `x` is accepted when `x` has been narrowed to one
variant that declares `f` (by `x is V`, by a `match` arm `is V`, or by a discriminant test
`x["tag"] == "v"`) and `v` has the type `f` declares. The write goes into the value itself:

```txt
var a: List = { "k": "cons", "v": 1, "rest": { "k": "nil" } }
if a is Cons then a["v"] = 99    // a["v"] is now 99, as seen through any alias of a
```

The discriminant field cannot be written (it would change the variant), nor a field the narrowed
variant does not declare; to change the variant, rebuild the value (`a = { "k": "nil" }`). A write
through a place that is still the whole union, or through a nested place (`a["rest"]["v"] = ..`), is a
compile-time error. The narrowing used for a write is dropped when the identifier is reassigned and,
for a `var`, after any call (a call could reassign it); re-test the variant after the call. It does not
carry into a function body for a `var` (the body may run after the `var` is reassigned); a `val` or
parameter keeps it, since it cannot be reassigned.

A write through a record narrowing of a boxed value (`P | Int32` tested `is P`, `AnyVal` tested `is P`, a union of several record types) is made on the stored value, so it is visible through every other name of that value. For `AnyVal` the write is checked against the stored field's type at run time; reads of an `AnyVal` narrowing still convert.

## 20. Errors

There are no exceptions and no throwing in user code. Errors are ordinary values. A function that may fail should return a union type.

The built-in `Error` type is the conventional error value (§4): the structural object `{ "type": "error", "message": String }`. It has no special control-flow behaviour; it is detected with `is Error`. Fallible standard-library operations return `T | Error` (§25.1).

### 20.1 Runtime Errors

A small number of language-level operations can fail at runtime. They terminate the program with a diagnostic — they do not produce a value, and they cannot be caught (the exception is a fault-isolation boundary — an `async` thunk, a worker's message handler, a `serve` handler, a `std/test` test body; see §24.2.2). They are reserved for unrecoverable program errors:

| Operation                                 | Result on failure |
| ---                                       | --- |
| Array index out of bounds                 | runtime error |
| Integer division by zero (`/`, `%`)       | runtime error |
| Non-exhaustive `match` (no arm matched and no `else`) | runtime error |

Object key access never causes a runtime error — missing keys produce `Null` (§7). The explicit numeric casts (§21) never fail.

A runtime error writes a one-line message to stderr and exits with status 1. A fault at a statically known site reports its source location as `path/to/file.lin:LINE:COL: Runtime error: <message>`, where `LINE:COL` is the faulting operator (the `[` of an index, the `/` or `%` of a division). Inside an `async` thunk the same text is the `message` of the resulting `Error`. Faults raised inside the runtime's general (non-inlined) array and record accessors carry no location and print `Runtime error: <message>` alone.

Floating-point operations follow IEEE 754: division by zero produces `±Infinity` or `NaN`, not an error. Integer `%` follows the sign of the dividend (Rust convention).

**Integer overflow in division and shifts wraps (like Rust release builds).** These cases are fully defined and give the same result at every optimisation level and whether the operands are compile-time constants or runtime values:

- Signed division overflow: `MIN / -1 = MIN` and `MIN % -1 = 0`, for every signed width (`Int8`, `Int16`, `Int32`, `Int64`). Division and modulo by zero remain runtime errors (table above). Unsigned division has no overflow case.
- Shift amounts are masked to the bit width of the left operand (`amount & (bits - 1)`), like Rust's `wrapping_shl`/`wrapping_shr`. So for an `Int32` `x`, `x << 33` equals `x << 1`, and `x << 32` equals `x`. A negative amount is reinterpreted as unsigned and then masked (`x << -1` on an `Int32` is `x << 31`). This applies to `<<` and `>>` on both signed and unsigned types (§27.2).

> **Note on import cycles.** Imports are resolved eagerly at compile time (§22.5). Cyclic **function** references between modules are supported and compile as written; only a cyclic **value** initialisation (a top-level value reading an imported value from a module that imports it back) is a compile-time error.

---

## 21. Numeric Coercion

Numeric values automatically widen between numeric types when used in arithmetic and comparison. Widening is always to a type that can fully represent the range of both operands — never to a type that could lose information.

- Two integers widen to the smallest integer type that fully contains both ranges. A signed and an unsigned of the same width widen to the next-larger signed integer.
- An integer combined with a floating-point value widens to a floating-point type large enough to hold the integer exactly when possible, otherwise to the larger floating-point family.
- Two floating-point values widen to the larger.

**Contextual integer widening.** Without a type context, arithmetic on two same-width narrow operands is computed at that width, so `a - b` over `UInt8` values wraps on underflow (`1 - 5 = 252`). But when an integer arithmetic expression (`+ - * / %`, and unary `-`) is *checked against* an expected integer type that is wider than the operands, or signed while the operands are unsigned, its operands are widened to the expected type **first** and the arithmetic is computed in that type. This applies recursively into sub-expressions, through `if`/`match` arms and blocks, and below a root that already has (or exceeds) the expected type, so `(a - b) * 2` in an `Int32` slot computes entirely in `Int32`, as does `153 * month + day` in an `Int64` slot with `month: UInt8`. Inside an instantiated generic function it applies to call arguments, to a concrete declared return type, and to annotated `val`/`var` bindings, reassignments, record/array literal entries and indexed stores (`arr[i] = x - y`) of a concrete integer type (`val d: Int64 = x - y` with `x, y: Number` instantiated as `UInt8` is `-3`); only an unannotated binding or a `Number`-var return, whose type is derived from the body, stays narrow. Arguments to the std/number cast functions (`toUInt8`…`toUInt64`, `toInt8`…`toInt64`, `toFloat32/64`) are never widened, so a cast sees its argument at the argument's own width. The expected type comes from a `val`/`var` annotation, a function's declared return, a lambda's expected return (e.g. a `sort` comparator's `Int32`), or a call argument's parameter type. Consequently `val d: Int32 = a - b` with `UInt8` `a = 1`, `b = 4` is `-3`, and a comparator `([a, x], [b, y]) => y - x` over `UInt8` values sorts correctly. Where the expected type is the narrow type itself (`val c: UInt8 = a - b`) or there is no expected type (`val x = a - b`), the arithmetic keeps its narrow, wrapping semantics — byte maths and checksums are unaffected. Only arithmetic nodes are rewritten: a non-arithmetic operand (a call, field read, bitwise or shift expression) is widened as a value, not recomputed. (ADR-019. The former unsigned-subtraction warning is removed: wherever it would have fired, the arithmetic is now widened.)

Explicit narrowing — assigning a wider numeric to a narrower one, or any floating-point to an integer — requires an explicit cast via stdlib. Implicit narrowing is a compile-time error. This includes generic `Number` code once it is instantiated (§5.6, ADR-022): `(x: Number): Int32 => x` builds for an `Int32` or narrower argument but is an error at the call that passes an `Int64`, `UInt32`, `Float64` …, as is passing such an `x` on to an `Int32` parameter. The lossless widenings are: an integer into an integer of the same signedness and no smaller width, an unsigned integer into a strictly wider signed one, any integer into a float, and a float into a float of no smaller width. Signed into unsigned (`Int32` into `UInt64`), `UInt64` into `Int64`, and `Float64` into `Float32` are narrowings.

**Numbers entering a union.** A number put into a union that has no member of its own type is converted to the member its type widens to, so that exactly one `is` arm matches it: `val t: Float64 | String = i` with `i: Int32` holds a `Float64`. Where several members could take it, the narrowest integer member wins (a signed one before an unsigned one), then `Float64`, then `Float32`, as for a literal. The same applies to a number already held in one union as it enters another (`Int64 | Error` into `Float64 | Error`). Lists and maps are invariant and are not converted as a whole. So where a list is passed with a callback whose parameter is a wider union (`xs.map(show)` with `xs: Int32[]`), a type parameter stays what the list holds and each item is converted as it reaches the callback: `xs.filter(keep)` is still an `Int32[]`. This holds wherever the value enters: a binding, argument, result, field, element or value, a callback's parameter and result, a function value used at another function type, a generic parameter, an iterator's item, a spread element, and each branch of an `if`, `match` or `??` written where the union is. A value with a member the union has no place for is not converted, and is refused. A union inferred from branches (an unannotated `if`, `match`, `??`, mixed returns or list literal) keeps each branch's number: where one branch's number has no place under its own type among the others, both are members (`if c then n else if d then 2.5 else "s"` with `n: Int32` is `Int32 | Float64 | String`). Numbers joined with each other first are one numeric type, as ever (`if c then n else 2.5` is `Float64`, also as the inner branches of `if a then "s" else if c then n else 2.5`, which is `String | Float64`). A variable's type is fixed where it is declared, so a number stored later that the type has no member for is converted. Anything expected as `AnyVal` keeps its own type, and a union that includes `AnyVal` holds any number as it is.

The explicit-narrowing mechanism is a family of `std/number` cast functions, each truncating to the named width with two's-complement (`as`-cast) semantics:

```txt
toFloat64: (Int32)   => Float64   // widen
toFloat32: (Float64) => Float32   // narrow a double to single precision

// Integer narrowing — every width has TWO overloads, selected by argument type:
toUInt8:   (UInt64) => UInt8      toUInt8:  (Int64) => UInt8
toInt8:    (UInt64) => Int8       toInt8:   (Int64) => Int8
toUInt16:  (UInt64) => UInt16     toUInt16: (Int64) => UInt16
toInt16:   (UInt64) => Int16      toInt16:  (Int64) => Int16
toUInt32:  (UInt64) => UInt32     toUInt32: (Int64) => UInt32
toUInt64:  (UInt64) => UInt64     toUInt64: (Int64) => UInt64
toInt64:   (UInt64) => Int64      // reinterpret the bits as signed
toInt32:   (Float64) => Int32     toInt32:  (Int64) => Int32
```

Each integer-narrowing name is an **overload pair** distinguished by the argument type, because the two source families cannot share one parameter type:

- The **`UInt64` overload** takes an already-unsigned value: any narrower *unsigned* integer, or a value first masked down to a byte/word, widens into it without range loss before truncation, and a bare integer literal in range is accepted directly.
- The **`Int64` overload** takes a signed or *computed* integer. `Int64 -> UInt64` is deliberately not an implicit coercion (it could wrap a negative), so a value computed in `Int64` — or held in any narrower *signed* integer — can never reach the `UInt64` overload and resolves here instead. Use it to store a wide computed result into a narrow field, e.g. a `month: UInt8` derived from `Int64` calendar arithmetic.

Both overloads produce identical low bits with the same two's-complement (`as`-cast) truncation; the argument type only records whether the source was unsigned or signed. Truncation never fails — an out-of-range value silently keeps its low bits. `toInt32` follows the same shape with a `Float64` overload in place of the unsigned one: `(Float64) => Int32` truncates a float toward zero and saturates out-of-range values to the `Int32` bounds (`NaN` becomes `0`), `(Int64) => Int32` truncates a wide signed integer to its low 32 bits. These casts are the byte-extraction primitives used by `std/bytes` (§27.3) and are generally useful wherever explicit width control is needed.

> **Caution.** Reading a narrow integer field *back* into wide arithmetic does **not** auto-widen the expression: a suffixless literal next to a narrow operand adopts that operand's width (per the literal-inference rule below), so `153 * month` with `month: UInt8` computes at `UInt8` width and silently overflows. (When the whole expression is checked against a wider integer type — `val t: Int64 = 153 * month` — the operands are widened first, see contextual widening above.) Either widen the field read first (`val m: Int64 = d["month"]`) or keep hot-path numeric fields at `Int64` and narrow only at the storage boundary.

**Where widening applies.** A narrower numeric value widens implicitly wherever it flows into a slot declared wider: a `val`/`var` annotation, a call argument, an annotated function's return, a lambda's return when the expected function type declares a wider return (e.g. a `sort` comparator's `Int32`), array/tuple/record/map literal elements, and `if`/`match` arms. An unsigned value zero-extends and a signed value sign-extends. Absent an expected wider integer type, widening applies to the *result* of an expression, not its operands (see the caution above); when integer arithmetic is checked against a wider expected type, the operands widen first (contextual integer widening, ADR-019):

```lin
import { sort } from "std/array"
val pairs: [Int32, UInt8][] = [[1, 5], [2, 9], [3, 1]]
val desc = pairs.sort(([a, x], [b, y]) => y - x)   // computed in Int32: correct order
val a: UInt8 = 1
val b: UInt8 = 5
val c: UInt8 = a - b                                // narrow context: still wraps (252)
```

Literal inference: a numeric literal with an explicit type suffix (e.g. `5i64`, `3.14f32`, §2.6) is fixed at that type, overriding context — assigning it where an incompatible type is expected is a type error. A suffixless literal takes the type required by its surrounding context if one exists; otherwise integer literals default to `Int32` and floating-point literals default to `Float64`. An integer literal whose value exceeds `Int32`'s range but has no wider context does **not** truncate: its default widens to the smallest type that preserves the value (`Int64`, or `UInt64` for a decimal above `Int64`'s max). A literal that does not fit its required (context or suffix) type is a compile-time error, never a silent truncation. Against a **union** context (`Int64 | String`, `Float64 | Null`, `Float32 | Null`) a suffixless literal takes the union's numeric member (the narrowest integer member it fits, else a float member), so its runtime tag matches the static member (`val a: Int64 | String = 3` makes `a is Int64` true); an `Int32`/`Float64` member keeps the default. A wide literal operand in arithmetic (`5000000000 + 1`) keeps its widened type and the other literal adopts it, so `val c: Int64 = 5000000000 + 1` compiles.

Generic and overload-style inference uses bidirectional type checking: type information flows both from declarations into expressions and from expression context back into holes. This is sufficient for `[1,2,3].map(i => i * i)` to infer `T = Int32` and `U = Int32` without explicit annotation.

---

# Part VII — Program Structure

## 22. Modules and Imports

A source file is a module. Modules may export `val`, `var`, and `type` declarations using the `export` keyword.

```txt
export val name = "Bob"

export val add = (a: Int32, b: Int32): Int32 =>
  a + b

export var counter = 0

export type Person = {
  "name": String,
  "age": Int32
}
```

Modules are not ordinary JSON values because they may contain functions and types.

Imports use destructuring syntax.

```txt
import { substring, indexOf } from "std/string"
```

### 22.1 Aliasing

```txt
import { substring as substr } from "std/string"
```

### 22.2 Multi-line Imports

```txt
import {
  substring as substr,
  indexOf,
  trim,
  toUpper
} from "std/string"
```

### 22.3 Importing Types

Types may be imported with the same syntax (ADR-034), including `as` aliases, and used in type annotations in the importing module.

```txt
import { HttpRequest, HttpResponse } from "std/http"
```

### 22.4 Module Path Resolution

An import path is a slash-separated string that resolves to a `.lin` source file:

```txt
import { something } from "myDir/anotherDir/aFile"
```

resolves to `myDir/anotherDir/aFile.lin`, located relative to the importing file's directory by default. Paths beginning with a recognised library prefix (`std/`) resolve into the embedded standard library.

### 22.5 Import Resolution and Initialisation

Imports are resolved **eagerly at compile time**: the entry-point module and all of its transitive imports are parsed and type-checked before code generation. Each imported module is type-checked once and cached by source hash (`.lin-cache/`), and a separate signature file records just its exported name→type map so dependents can verify their usage without re-checking the full module. A module-level `val`/`var` is evaluated at most once per program. A `val`/`var` of an imported module is evaluated lazily at its first read, in whatever order readers reach it; the entry module's definitions run eagerly in statement order at program start (an initialiser's side effects run once however often, and from however many threads, it is read); every importer shares the one value.

**Import cycles are supported for function references.** Resolution loads the whole import graph up front and decomposes it into strongly-connected components; the members of a true cycle are type-checked together (a two-pass seed-and-recheck), so mutually-recursive functions across the import boundary compile **as written**, with no extra annotations. A diamond — the same module reached by two independent import paths — is not a cycle and is resolved once.

A cyclic **value** initialisation is still a compile-time error: a top-level `val`/`var` whose initialiser reads an imported *value* (not a function) from a module that imports it back would recurse forever during module init, and is reported as `circular import detected: a <-> b (a top-level value initializer reads an imported VALUE …)`. Binding or calling a peer *function* is fine — function symbols are resolved by name, not recomputed at init.

A top-level `val` is initialised once, on first read, and a definition that is read while it is being initialised (``value `x` read during its own initialisation``) is a runtime fault. If an initialiser faults inside an `async` task, the value is poisoned: every later read, from any thread, faults with ``value `x` is unavailable: its initialiser faulted`` (an `Error` at the `await`), rather than waiting. An initialiser must not wait for another thread that reads the same value (`await` on an `async` task that reads it): that thread waits for the initialiser and the program deadlocks; the compiler does not detect this.

### 22.6 Naming Conventions

Standard-library functions use lower camel case (`substring`, `indexOf`, `toUpper`, `parseInt32`); built-in and named types use `CamelCase`.

### 22.7 Standard Library

The standard library is laid out under the `std/` prefix. Every name must be imported explicitly — nothing is auto-imported as a global (ADR-032). The one apparent exception, `print`, is a compiler builtin re-exported by `std/io`; user code still imports it from there.

The complete module list, every function signature, and per-function semantics are specified in **`docs/STDLIB.md`** (the standard-library reference). `Result<T, E>` (§5.6, §19) is a documentation example, not an importable module — declare it locally with `type` where you need it.

### 22.8 Test Mocking — `replace`

A `replace` statement overrides an imported binding for the duration of a test
program. It is a **test-only** facility: it is permitted only in a `*.test.lin`
file, and using it anywhere else is a compile error (ADR-036).

```txt
import { readFile } from "std/fs"

replace readFile = (path: String): AnyVal => "mock contents of ${path}"
```

Syntax: `replace <name> = <expr>`, at the top level of a module, where `<name>` is
a binding brought in by an `import` above it. (`replace` is a contextual keyword —
it is an ordinary identifier everywhere except the start of this statement form, so
`std/string`'s `replace` function is unaffected.)

Semantics:

- **Whole-program override.** The `replace` body becomes the definition the entire
  test program uses for that export. Because an exported binding compiles to a single
  symbol, every reference resolves to the mock — the test file, the module under
  test, and any transitively-importing module, however the import path is spelled. A
  module that internally calls the replaced binding sees the mock with no change to
  itself. Delegation back to the original implementation is therefore not possible
  (a mock that calls its own replaced name recurses).
- **Type-checked.** The body is checked against the export's declared signature; a
  mismatch is a compile error.
- **Overloaded exports.** A `replace` of an overloaded export (such as `std/array.sum`,
  one overload for each numeric element type) mocks every overload its body fits, and
  must fit at least one. A body that fits only some overloads is used for those whose
  parameter types it names. Calls that resolve to any other overload reach the original.
  A generic body is tried at each overload with its type parameters taken from that
  overload's parameter types, so `<T>(arr: T[]): Int32` mocks `sum` of an `Int32[]`.
- **Functions and vals.** Both a function export and a non-function `val` export may
  be replaced.
- **Stdlib is mockable** at the Lin-API level (e.g. `std/fs.readFile`,
  `std/time.now`). The polymorphic built-in primitives (`print`, `map`, `filter`,
  `reduce`, `for`, `length`, `toString`, and the concurrency family) are not
  replaceable — they are not ordinary linkable symbols.
- **Spies** are an ordinary mock that closes over a module-level `var`/`Shared` cell
  to record calls or arguments, asserted after the test run.

### 22.9 Test Lifecycle

The standard `std/test` framework provides setup/teardown without dedicated
keywords (see `docs/STDLIB.md`):

- **beforeAll**: a module-scope `val`/statement above the suite (test bodies run
  eagerly as the suite array is built).
- **afterAll**: statements after `report(suite)` — `report` returns the failure
  count instead of exiting, so teardown runs even when a test fails.
- **beforeEach/afterEach**: the `withFixture(setup, teardown, name, body)`
  combinator, which builds a fixture, injects it into the test body, and tears it
  down — failures are values, so teardown always runs.

Each test body runs inside a fault boundary (the same one as an `async` thunk, on the calling
thread). A runtime error (§20.1) inside a test body fails only that test, reported as
`runtime fault: <message>`; the remaining tests run. A test binary killed by a signal is reported
by `lin test` as `crashed: … during test "<name>"`.

## 23. Scoping

Bindings are lexical.

Blocks introduce nested scopes.

Closures capture bindings from their defining scope. Mutable bindings are captured as mutable cells: closures over the same `var` see the same storage.

---

# Part VIII — Concurrency

## 24. Concurrency

### 24.1 Design Principles

Concurrency in Lin follows the same pattern as iteration: opaque runtime values constructed with built-in functions, consumed by built-in functions. No new syntax is introduced. Functions do not carry an "async" colour — whether a function runs synchronously or on a separate thread is decided at the call site, not in the function's definition.

The concurrency runtime values — promises, thread pools, and workers — are **opaque** handles. `Promise<T>` is a first-class, resolvable opaque type (like `Shared<T>` and `Stream<T>`): `async` returns `Promise<T>`, `await` consumes it, and the checker tracks the payload `T` through the combinators (`race`/`timeout`/`retry`/`poolAsync`). It does not widen to `AnyVal`. `ThreadPool` and `Worker` are likewise nominal opaque handle types, exported by `std/async` (and `Emitter`, an alias of `Worker`, by `std/event`), so they can be named in annotations. They are declared in the standard library with `type Name = opaque`: an opaque type has no structure, is equal only to itself (two `opaque` declarations are distinct even with the same shape), may take type parameters (`type Worker<Msg, Reply> = opaque`; ADR-040: the arguments are compared nominally and invariantly, and a bare `Worker` without them is an error), does not widen to or from `AnyVal`, and can only be declared by the trusted stdlib (user code declaring one is a compile error). The only operations on a handle are the stdlib functions that take or return it (`request`, `message`, `close`, `poolAsync`, …).

### 24.2 Promises

A promise (`Promise<T>`) represents a value of type `T` being computed on another OS thread. At runtime it is an opaque handle.

`T` must be a **transferable** type: JSON-compatible values (`String`, `Boolean`, `Null`, all numeric types, `T[]`, and object types whose fields are transferable). Functions and iterators are not transferable (worker and thread-pool handles are shared, not copied). Attempting to spawn a thunk that returns a non-transferable type is a compile-time error where statically detectable, and a runtime error otherwise.

#### 24.2.1 Spawning

`async` runs a thunk on a thread of its own and immediately returns a promise. A thread that has finished one thunk may be reused for a later one:

```txt
val p = async(() => 1 + 1)
val p = (() => 1 + 1).async()   // dot form
```

The thunk must be a zero-argument function: `() => T`.

A thunk may not capture `var` bindings from its enclosing scope. This is a compile-time error:

```txt
var count = 0

val p = async(() =>
  count = count + 1    // error: async thunk captures var binding 'count'
  return count
)
```

A thunk may capture `val` bindings freely, including functions, provided the function itself does not close over `var` bindings. Functions that close over no `var` bindings are safe to share across threads.

A thunk also may not reach shared mutable module state. If the thunk, or any function it calls (directly or transitively, in its own module or in another), reads a module-level `var`, or a module-level `val` whose value is a heap aggregate (an array, record, object, map, or a type containing one), and that value can be mutated anywhere in the program, it is a compile-time error. The same rule applies to every function that runs on another thread: the thunks of `async`, `parallel`, `retry` and `poolAsync`, the handlers of `worker`, emitter reducers and `serve` handlers, and the stages of a stream pipeline handed to `promise`.

A module-level aggregate is **never mutated** when no element or field write, `push` or other in-place stdlib or runtime mutator reaches the value, an alias of it, or anything reachable inside it, anywhere in the whole program (the defining module, any importer, any function the value is passed to). The compiler is conservative: a value that is passed to a function that mutates its parameter, stored into a container that is then written through, handed to a function it cannot resolve, or sent to an `import foreign` function counts as mutable. A write that happens before the value is published, on a fresh local inside the function that builds it (`val table = build()` where `build` fills a local array and returns it), does not count. A module-level aggregate that nothing mutates may be read from any thread without `frozen(...)`; this is also how it behaves in the module that defines it.

```txt
val tree: Tree[] = loadTree()
val work = () => sumT(tree)
val p = async(work)          // ok: nothing in the program mutates `tree`

val cache: Int32[] = [1, 2, 3]
cache.push(4)
val q = async(() => length(cache))   // error: this function runs on another thread but uses
                                     // module-level `val cache` (`Int32[]`), which every thread
                                     // shares, but the program mutates `cache`: it is mutated by `push`

val tree2: Tree[] = frozen(loadTree())
val r = async(() => sumT(tree2))     // ok: a frozen value is immortal and read-only
```

Module-level scalars, strings, functions, `Shared<T>` and `Promise` values, and `frozen(...)` values are always allowed. To share state that is mutated, `frozen(...)` it when it is read-only after construction, put it in a `Shared<T>` when threads update it, pass it in as an argument, or bind it to a local `val` and capture that (the thunk then gets its own copy). A module-level `var`, and a module-level `val` holding an iterator or stream, are always rejected.

```txt
val multiplier = 3
val p = async(() => multiplier * 10)   // ok: multiplier is a val

val addFive = (x: Int32) => x + 5     // no var captures
val p = async(() => addFive(10))       // ok
```

#### 24.2.2 Awaiting

`await` blocks the calling thread until the promise resolves and returns the value. It is typed `<T>(p) => T | Error`: the union with `Error` is injected at `await`, so the result must handle the `Error` case (ADR-030).

```txt
val p = async(() => 1 + 1)
val result = await(p)                // Int32 | Error
val result = p.await()               // dot form

match result
  is Error => print("failed: ${result}")
  is Int32 => print("got ${result}")
```

An async fault surfaces as an `Error` value whose discriminant is the string-literal `"type": "error"`; since string literals in type position are singleton types (§19, decision-list 33), this tag is the same compile-time-checked discriminant used by user-defined tagged unions. A runtime error inside the thunk (array out of bounds, integer division by zero, non-exhaustive match, etc.) is caught at the OS thread boundary and surfaces as an `Error` value at the `await` call site rather than halting the program. This makes `async` a **fault isolation boundary**; the other fault boundaries are a worker's message handler (§24.6.5), a `serve` handler (§25.5) and a `std/test` test body (§22.9). They are the only places in Lin where runtime errors become recoverable values. The general rule that runtime errors are uncatchable (§20.1) does not apply inside an async thunk.

Because `await` returns `T | Error`, assigning its result to a bare target type is a compile-time error until the `Error` case is handled:

```txt
val p = async(() => 1 + 1)
val v: Int32 = await(p)   // compile error: Int32 | Error is not assignable to Int32
```

> **Implementation note (ADR-030).** The `T | Error` union is attached at `await`, not at `async`. A promise handle in flight has the opaque type `Promise<T>` — it does not widen to `AnyVal` — and only `await` materialises a result that can be an `Error`. The checker enforces "must handle the `Error`" after `await` AND, because `Promise<T>` is its own type, catches "forgot to `await`" (passing a `Promise<T>` where its resolved value is expected is a type error).

#### 24.2.3 Nested Promises

`await` auto-flattens nested promises. If the thunk itself returns a promise, `await` resolves through all layers. The result is still `T | Error` (the union does not nest):

```txt
val p = async(() => async(() => 42))
val v = await(p)   // Int32 | Error — 42 once the Error case is handled
match v
  is Error => print("failed")
  else     => print("${v}")   // 42
```

### 24.3 `parallel`

`parallel` is syntactic sugar for spawning an array of thunks and awaiting all results. It is the idiomatic fork/join form:

```txt
val [a, b, c] = parallel(
  () => expensiveA(),
  () => expensiveB(),
  () => expensiveC()
)
```

This is equivalent to:

```txt
val [a, b, c] = await([
  async(() => expensiveA()),
  async(() => expensiveB()),
  async(() => expensiveC())
])
```

Result order matches input order regardless of completion order.

`await` on an array of promises also works directly:

```txt
val [a, b] = await([myFunc, myFunc2].map(f => async(f)))
```

The thunks in `parallel` are subject to the same `var`-capture restriction as `async` (§24.2.1).

### 24.4 Promise Combinators

These are `std/async` functions on promises. Each returns a new promise:

```txt
race:    <T>(Promise<T>[]) => Promise<T>
timeout: <T>(Promise<T>, Int32) => Promise<T | Null>   // resolved value, or null on timeout
retry:   <T>(() => T, Int32) => Promise<T>
```

**`race`** — resolves with the first promise to complete; the others continue running but their results are discarded:

```txt
val first = race([
  async(() => slowFetch("https://mirror-a/data")),
  async(() => slowFetch("https://mirror-b/data"))
])
val data = await(first)
```

**`timeout`** — resolves with the original value if the promise completes within the given number of milliseconds, or `null` if it does not. The timed-out thread is abandoned (not cancelled — Lin has no cancellation). The awaited result type is `T | Null | Error`:

```txt
val result = await(timeout(p, 5000))

match result
  is Null  => print("timed out")
  is Error => print("failed")
  is String => print(result)
```

**`retry`** — spawns the thunk up to `n` times, returning the first result that is not an `Error`. If all attempts return `Error`, the last `Error` is the result:

```txt
val p = retry(() => unreliableFetch(), 3)
val data = await(p)
```

### 24.5 Thread Pools

By default each running `async` thunk has an OS thread to itself. For high-fan-out work, a thread pool distributes tasks across a fixed number of threads:

```txt
threadPool: (Int32) => ThreadPool
```

```txt
poolAsync: <T>(pool, () => T) => Promise<T>
```

```txt
val pool = threadPool(8)

// Single thunk on the pool
val p = poolAsync(pool, () => work())
val p = pool.poolAsync(() => work())     // dot form

// Array of thunks distributed across the pool
val results = await([() => work(1), () => work(2), () => work(3)].map(f => poolAsync(pool, f)))
```

`poolAsync` submits one thunk `() => T` to the pool and returns a `Promise<T>`; distribute an array of thunks by mapping over it (as above). The same `var`-capture restriction as `async` applies (§24.2.1).

A thread pool is an opaque runtime value (the nominal `ThreadPool` type). Its handle is atomically reference-counted, so it can be shared with other threads.

### 24.6 Workers

A worker (the nominal opaque `Worker` type) is a long-lived OS thread that processes messages sequentially. It is the right primitive for stateful concurrency (shared counters, connection pools, caches) and for isolating long-running background tasks.

#### 24.6.1 Construction

```txt
worker: <Msg, Reply>(
  (Msg) => Reply,
  () => Null
) => Worker<Msg, Reply>
```

The first argument is the message handler. The handle's type records the handler's message and reply types: `request(w, msg)` requires `msg: Msg` and returns `Reply | Error`, and `message`/`close` take any `Worker<Msg, Reply>`. The second is a shutdown handler called once when `close()` is invoked. Both run on the worker's thread.

```txt
val onMessage = (msg: String): Null =>
  print("Got ${msg}")

val onShutdown = (): Null =>
  print("shutting down")

val w = worker(onMessage, onShutdown)
```

#### 24.6.2 Sending Messages

`message` is fire-and-forget — it enqueues the message and returns immediately:

```txt
message: <Msg, Reply>(worker, Msg) => Null

w.message("Hello")
```

`request` is synchronous — it enqueues the message and blocks until the handler returns, then returns the reply:

```txt
request: <Msg, Reply>(worker, Msg) => Reply | Error

val reply = w.request("ping")   // String | Error
```

The handler's return value is the reply. `request` returns an `Error` when the handler faults, when the message or the reply cannot cross the thread boundary (§24.6.6), or when the worker is closed.

#### 24.6.3 Closing

```txt
close: <Msg, Reply>(worker) => Null

w.close()
```

`close` waits for any in-progress message to finish, calls the shutdown handler, then terminates the worker thread. A `request` to a closed worker returns an `Error` (`worker is closed`); a `message` to a closed worker is dropped.

#### 24.6.4 Worker State and `var`

A worker's message handler may close over `var` bindings to maintain state across messages. This is safe because the worker is single-threaded: messages are processed one at a time, with no concurrent access to the worker's closed-over state.

```txt
val makeCounter = () =>
  var count = 0

  return worker(
    (msg: String) =>
      count = count + 1
      return count,

    () => null
  )

val counter = makeCounter()
val n1 = counter.request("tick")   // 1
val n2 = counter.request("tick")   // 2
```

When `worker(...)` is called, the worker is given its **own deep copy** of everything the handler and shutdown handler capture: `val`s and `var` cells alike. After creation the creating thread and the worker never share captured state; they communicate only through messages. Concretely:

- A `var` the handler reassigns (or an array it pushes onto) changes only the worker's copy. The creating thread's `var` keeps its own value, and a change the creating thread makes after `worker(...)` returns is invisible to the worker. In the example above, `count` in `makeCounter` stays `0` in the factory's frame no matter how many requests are served.
- The handler and the shutdown handler of one worker share a single private copy of any `var` both capture, so `onShutdown` sees the handler's final state.
- The worker owns its copies and releases them at `close`. A worker that is never closed is closed for you when the last reference to its handle is dropped: the thread drains its queue, runs the shutdown handler and exits in the background (the drop does not wait for it), and the worker's private state is released. If the program ends before that background thread finishes, the shutdown handler may not run; call `close` to run it for certain; a handle shared with another thread keeps the worker alive until every holder has dropped it. Closing the same worker from several threads at once is safe: the first closes it, the rest wait for that to finish.
- Only state captured by the handler closures is copied. A module-level `val`/`var` is a program global, not a capture, and is not copied, so a handler may not use a module-level `var` or a module-level aggregate the program mutates (§24.2.1).

A captured `Stream` that can cross threads (§24.6.6) is shared with a reference count, not moved: the parent keeps its own reference, and several workers built from one handler each hold theirs. Every capture must be transferable (§24.6.6). If a captured function value itself closes over a `var` (or a captured value holds a `Stream` composed with a closure), it cannot be copied to another thread, and `worker(...)` fails at creation with a runtime error (`worker(...): cannot give the worker a copy of its handler's captured state: ...`). Hoist that state into the handler's own `var`s, or into messages.

#### 24.6.5 Worker Lifetime and Errors

Each message is handled inside a fault boundary (§24.2.2). A runtime error inside the handler ends the handling of that message only: the `request` that sent it returns the fault as an `Error` (a faulting `message` has no caller to report to), and the worker goes on serving later messages.

#### 24.6.6 Transferability

`Msg` and `Reply` must be transferable types (§24.2). Functions that close over no `var` bindings may be sent as messages.

Messages and replies are deep-copied across the thread boundary, with these exceptions, which are shared rather than copied: `Shared<T>`, `Promise`, and a `Stream` whose whole chain is closure-free, meaning a plain source (a file, socket, subprocess pipe or stdin) or a simple stateless adapter over one (`lines`, `chunks`, `take`, `drop`, codecs, `concat`, `manifest`, csv rows and the write sinks inherit their upstream's status). Any other `Stream` cannot cross: one composed with a closure-carrying adapter (`map`, `filter`, `flatMap`, ...) would run that closure on two threads, and the rest (`sliding`, `dedup`, csv records, the tar readers, `files`) hold Lin values or a shared cursor. The same holds for a function that captures a `var`. A refused transfer has no side effects (any partial copy is released before the refusal is reported): `request` returns an `Error` for a message that cannot cross, a reply that cannot cross reaches the requester as an `Error`, and `await`, `race`, `timeout` and `parallel` yield an `Error` for a result that cannot cross. `message` has no result to carry an `Error`, so it is a runtime fault. Perform the composition on the receiving side instead.

### 24.7 Shared State

Lin's concurrency is **share-nothing by default**. A value that crosses a thread boundary — a thunk's captured `val` environment, and the transferable result returned through a promise — is **deep-copied**, so each thread owns a private, disjoint object graph. Nothing is shared, which is what keeps reference counting non-atomic and the single-threaded hot path free (ADR-041, "Option C"). Module-level values are the exception: every thread can read them, so in a program that spawns threads they carry thread-safe reference counts (§24.7.4). The set of boundary-crossing values is exactly the transferable types (§24.2): JSON-shaped, acyclic, with no `Function`/`Iterator`/cycles, so a deep copy is total and bounded.

There is **no** mutex/atomics primitive. When share-nothing is the wrong fit — many threads reading or updating one large structure — Lin offers two **opt-in shared boxes** instead, each paying its cost only where used: `Shared<T>` for shared *mutable* state (§24.7.1) and `frozen` for shared *read-only* state (§24.7.2). Mutable state that has behaviour or a lifecycle is better modelled with a `Worker` that owns it and serialises access through its message queue (§24.7.3, ADR-043).

#### 24.7.1 `Shared<T>` — opt-in shared mutable state

`Shared<T>` is an opaque box holding a transferable value behind a reader-writer lock. It is created and accessed only through four built-ins exported by `std/async` (ADR-043):

```txt
shared:   <T>(T) => Shared<T>                 // box a value (copies it in)
get:      <T>(Shared<T>) => T                 // read lock; copies a snapshot out
set:      <T>(Shared<T>, T) => Null           // write lock; copies the new value in
withLock: <T, R>(Shared<T>, (T) => R) => R    // write lock held across f; copies f's result out
```

```txt
val s = shared([4, 5, 6])                 // Shared<Int32[]>

val snap = s.get()                        // snapshot copy; many get()s run concurrently
s.set([7, 8, 9])                          // replace the value wholesale

withLock(s, arr => push(arr, 7))          // atomic read-modify-write, in place
val n = withLock(s, arr => length(arr))   // read one derived value out
```

Read versus write is chosen by *which operation you call*, not by inspecting a closure body:

| op | lock mode | hands you | runs concurrently with |
| --- | --- | --- | --- |
| `get(s)` | read (shared) | a deep copy (snapshot) | other `get`s |
| `set(s, v)` | write (exclusive) | — | nothing |
| `withLock(s, f)` | write (exclusive) | the inner value, mutable, in place | nothing |

A read-heavy lookup table thus lets all reader threads run in parallel; only writers serialise.

**Two safety properties hold together so that "mutate a shared value without the lock" is unrepresentable, not merely detected:**

1. **`Shared<T>` is opaque; the four accessors are the *only* operations on it.** A dedicated `Type::Shared(Box<Type>)` is threaded through the checker, IR, and codegen; `Shared<T>` is **invariant** (compatible only with another `Shared<U>` whose inner type matches) and does **not** widen to `AnyVal`, so it cannot silently flow into an `AnyVal` slot and lose the guard. Any non-accessor operation on a `Shared` value — `push(s, 7)`, indexing, auto-unwrap — is a compile-time type error. (This enforcement resolves imported names, so it is visible under `lin build`/`lin run`; a bare `lin check` does not resolve imports and sees the imported names as `AnyVal`.)

2. **Every value entering the box is copied in; every value leaving is copied out.** `shared`/`set` deep-copy the value they store; `get` deep-copies the snapshot it returns; `withLock` deep-copies whatever `f` returns. So no live reference into the inner graph can escape the lock:

   ```txt
   val leaked = withLock(s, arr => arr)  // returns a COPY, not the inner array
   push(leaked, 7)                       // harmless — mutates the copy, not s
   ```

**Atomicity.** Each accessor takes its lock for its own duration only; the lock is *not* held between a `get` and a later `set`. So `get` → modify → `set` is the tool for "snapshot, do slow work unlocked, publish result" and accepts last-writer-wins:

```txt
val snap = s.get()    // lock held only for the copy
// ... long work / IO / await — NO lock held ...
s.set(result)         // lock held only for the store
```

For an atomic read-modify-write (a counter, "increment if present"), hold the lock across the read and write with `withLock`, whose lock spans the whole of `f` — keep `f` short and do no IO inside it. Note that `withLock` mutates the inner value *in place*: a scalar accumulator (`withLock(s, n => n + 1)`) does not persist the new scalar, because there is nothing to mutate in place; use a one-element array, or `get`/`set`.

**Runtime representation & nesting.** A `Shared<T>` box has an **atomic** refcount and an `RwLock` over the inner value; only the box's refcount is atomic and only `Shared` operations take a lock. The **inner** object graph keeps ordinary non-atomic RC, because it is reachable only while a lock is held (all access serialised; `get`s only read, copying out). When the thread-transfer copy path (§24.7) meets a `Shared` box embedded in a larger value, it does **not** copy *through* it — it bumps the box's atomic refcount and shares the box. The `Shared` box is the marker that says "stop copying, start sharing."

**Constraints.** `shared(v)` requires `v` transferable (same rule as crossing a boundary); `shared(aFunction)` is a compile-time error. `Shared<T>` makes reference cycles reachable and Lin's RC has no cycle collector (ADR-023) — a documented hazard. `withLock` reintroduces deadlock potential (Lin has no cancellation): keep critical sections short, do not re-enter a lock, and do not block or `await` while holding one. When both `std/async` and `std/array` are imported their `set` exports collide by name — alias one.

#### 24.7.2 `frozen` — opt-in shared read-only state (zero-copy, lock-free)

The dominant shared case is a large structure built once and **only read** by many threads — a timetable, a routing table, a config, a parsed grammar — where concurrent reads should be zero-copy and lock-free, written in ordinary syntax. `frozen` is for that (ADR-044):

```txt
frozen: <T>(T) => T
```

```txt
val timetable = frozen(loadTimetable())     // the only ceremony — type is unchanged

val results = parallel(
  journeys.map(j => () => planJourney(timetable, j))   // shared by reference, not copied
)
```

`frozen(v)` performs a deep, one-time, transitive **immortal seal**: it walks the transferable graph rooted at `v` and saturates every heap node's refcount to an immortal sentinel. Retain/release on an immortal node become guarded no-ops that only *read* the sentinel, so a read-only function's existing **non-atomic** refcount code runs correctly on the shared frozen value with **no recompilation, no lock, and no atomics** — concurrent reads are race-free because the contents are never written and the refcount is never written. (This generalises the immortal-interned-string trick to a whole object graph.)

**`frozen(v)` returns the plain type `T`, so readers are oblivious to freezing** — the frozen value is passed wherever a `T` is expected and indexing into it (`timetable["WAT"]["routes"][3]`) is plain pointer-chasing into the shared graph, no lock, no copy.

**A frozen value is read-only, and every thread uses the same one.** A thread that captures, is sent or returns a frozen list, map, record or sum value is given that value, not a copy, wherever it sits: on its own or inside a value that is not frozen. Its type is still `T` (there is no `Frozen<T>` type; ADR-044). Writing to it, or to anything it holds, fails:

- **A compile error** where the written value is certainly frozen: the result of `frozen(...)`, a name bound to it, an element or field of it, the result of a function whose every result is frozen, the argument of `frozen(x)` after that call in the same block, and a call of a function that writes that parameter each time it is run. A write under `if`, in a `match` arm or in a callback does not make a function one that writes its parameter, and a value that is only perhaps frozen (a `var`, one branch of an `if`) is not reported.
- **A runtime fault** otherwise, catchable at an `async` boundary, except for the three writes below.

Three writes to a value the compiler cannot see to be frozen are **performed**, because testing for the mark would slow the same write on every value that is not frozen: a store into a number or `Boolean` field of a statically typed record, a store into a `Boolean[]`, and a store into an `Int`-keyed map. Treat such data as read-only by convention: another thread reading it sees the write, and writing it then is a data race.

A **copy** of a frozen value is an ordinary value and can be written: `[...list]`, `{ ...value }`, `slice`, `deepClone`, and a record converted to a narrower record type (§5.9.1).

**Lifetime — immortal ⇒ never freed.** `frozen` is for load-once, program-lifetime reference data: one O(size) seal at startup, then free for the program's life. A `frozen()` value created-and-discarded in a loop **leaks**. `frozen(v)` requires `v` transferable/acyclic, same as `shared`. A frozen graph is acyclic and immutable, so unlike `Shared<T>` it adds no deadlock and no new cycle hazard.

#### 24.7.3 `Shared<T>` vs `Worker`

Both give safe shared mutable state across threads; they differ in ergonomics, and Lin keeps both:

- **`Worker`** — state is *owned* by one thread; other threads **send messages** and the owner serialises access (§24.6). No shared memory (messages are copied). Best when the state has behaviour or a lifecycle, or when you want a queue. Every request serialises on the one owner thread.
- **`Shared<T>`** — state is a *passive* structure that many threads **lock and touch** directly. Best for a plain shared table/counter/cache where an owner thread plus a message protocol is overkill. Its `RwLock` gives **concurrent reads** (`get`), which a single-owner `Worker` cannot.

Rule of thumb: reach for `Worker` when the state has logic or a lifecycle; `Shared<T>` (read-heavy) or `frozen` (read-only) when it's just data several threads must touch.

#### 24.7.4 Module-level values read from several threads

A top-level `val` is one program-lifetime value shared by every thread that reads it. In a program that spawns threads, everything reachable from a top-level `val` — the value its initialiser built, and every value stored into it later — carries a thread-safe reference count, so concurrent reads are safe (issue #673). The contents themselves are not synchronised: changing a module-level aggregate while another thread reads it is a data race. Because the compiler cannot prove which values a module-level aggregate holds after initialisation, a function that runs on another thread may only reach a module-level aggregate that nothing in the program mutates (§24.2.1), or one that is `frozen(...)`; a module-level `var` is never reachable from one.

### 24.8 `print` Ordering

All workers and async thunks share a single stdout. `print` is line-atomic: a full line is written without interleaving with output from other threads. Partial output within a single `print` call will not be split.

### 24.9 Summary Table

| Primitive | Use case | Blocks caller? | Awaited result |
| --- | --- | --- | --- |
| `async(f)` | Spawn one thunk, retrieve later | No (until `await`) | — |
| `await(p)` | Block until promise resolves | Yes | `T \| Error` |
| `parallel(f1, f2, ...)` | Fork/join, all results needed | Yes | `[T \| Error, ...]` |
| `race(ps)` | First result wins | No (until `await`) | `T \| Error` |
| `timeout(p, ms)` | Bound wait time | No (until `await`) | `T \| Null \| Error` |
| `retry(f, n)` | Retry on runtime error | No (until `await`) | `T \| Error` |
| `poolAsync(threadPool(n), f)` | High-fan-out work, bounded threads | No (until `await`) | `T \| Error` |
| `worker(onMsg, onShutdown)` | Long-lived stateful thread | No | — |
| `w.message(x)` | Fire-and-forget message | No | `Null` |
| `w.request(x)` | Synchronous request/reply | Yes | `Reply \| Error` |
| `shared(v)` | Opt-in shared *mutable* state | No | — |
| `get(s)` / `set(s, v)` / `withLock(s, f)` | Read / replace / atomic update a `Shared<T>` | Yes (briefly, under lock) | `T` / `Null` / `R` |
| `frozen(v)` | Opt-in shared *read-only* state (load-once) | No | — |

---

# Part IX — Systems Programming

## 25. IO, Filesystem, and HTTP Intrinsics

The functions in `std/io`, `std/fs`, and `std/http` cannot be implemented in Lin because they require OS-level syscalls and network access. They are thin Lin wrappers over runtime functions (declared with `import foreign "lin-runtime"`, or compiler intrinsics such as `lin_print`), exposed to Lin programs via the module system exactly like any other export. Their conventions are specified here; full signatures are in `docs/STDLIB.md`.

### 25.1 Design Principles

All three modules follow the same conventions:

1. **Blocking by default.** Every function runs synchronously. Use `async` at the call site when concurrency is needed.
2. **`T | Error` for fallible operations.** A function that may fail at the OS or network level returns `T | Error`, where `Error` is the conventional error value `{ "type": "error", "message": String }` (see §20, §24.2.2), detected with `is Error`. HTTP error status codes are not transport errors and do not produce `Error`.
3. **Whole values by default, streams for bounded memory.** `readFile`, `readLines` and `lines` return the whole content (a `String` or a `String[]`); `readStream`/`stdinStream` (§27.9) read incrementally.
4. **Paths, not handles.** The functions here take paths and URLs; handle-based IO (sockets, processes, streams) is in §27.

### 25.2 `std/io`

```txt
print:       (AnyVal) => Null              // formats and writes to stdout + newline (intrinsic lin_print)
printErr:    (AnyVal) => Null              // the same, to stderr
readLine:    () => String | Null           // one line from stdin, Null on EOF
lines:       () => String[]                // every remaining stdin line
readAll:     () => String                  // all of stdin as one string
args:        () => String[]                // command-line arguments
exit:        (Int32) => Null
stdinStream: () => Stream<UInt8[]>
```

`print` must be imported like every other export; nothing is a global.

### 25.3 `std/fs`

```txt
readFile:   (path: String)                    => String | Error
writeFile:  (path: String, content: String)   => Null | Error
appendFile: (path: String, content: String)   => Null | Error
readLines:  (path: String)                    => String[] | Error
readJson:   (path: String)                    => AnyVal | Error
writeJson:  (path: String, value: AnyVal, opts: WriteJsonOpts | Null) => Null | Error
exists:     (path: String)                    => Boolean
```

Each wrapper calls one runtime function (`readFile` is `lin_fs_read_file(path)`, and so on). `std/fs` also provides directory, metadata and streaming functions (`docs/STDLIB.md`).

### 25.4 `std/http`

```txt
type HttpResponse = { "status": Int32, "headers": { String: String }, "body": String }

type HttpOptions = {
  "method":  String | Null,
  "headers": { String: String } | {} | Null,
  "body":    String | Null
}
```

```txt
export val fetch = (url: String): HttpResponse | Error =>
  lin_http_fetch(url)

export val fetchWith = (url: String, options: HttpOptions): HttpResponse | Error =>
  lin_http_fetch_with(url, options)

export val fetchJson = (url: String): AnyVal | Error =>
  val response = lin_http_fetch(url)
  return if response is Error then response else lin_parse_json(response["body"])

export val postJson = (url: String, body: AnyVal): HttpResponse | Error =>
  lin_http_fetch_with(url, {
    "method": "POST",
    "headers": { "Content-Type": "application/json" },
    "body": lin_to_string(body)
  })
```

`fetchJson` parses the body whatever the status code. `lin_parse_json` (a runtime function declared by `std/http`) parses a JSON string into an `AnyVal`, or an `Error` when the text is not valid JSON.

### 25.5 HTTP Server (`serve`)

Server support lives in `std/http` alongside the client. The serving loop itself is the one intrinsic; everything else (`json`, `text`, `redirect`, `notFound`, `badRequest`, `matchPath`, `parseBody`) is written in Lin on top of the `HttpResponse` type.

```txt
lin_serve: (handler: (HttpRequest) => HttpResponse, port: Int32) => Null
```

`lin_serve` binds a TCP listener on `port`, then serves requests **sequentially** (one request at a time, from any number of open connections, which it reads and writes together): it parses each incoming HTTP/1.1 request into an `HttpRequest`, invokes `handler`, and writes the returned `HttpResponse` back on the wire. It blocks indefinitely (it only returns — as an `Error`-shaped value — if the port cannot be bound). The handler runs inside a fault-isolation boundary: a faulting handler yields a `500` response and the server keeps serving.

The handler argument comes **first** so the dot-call form reads naturally: `router.serve(3000)` desugars (first-argument application, §16.1) to `serve(router, 3000)`. Both forms are equivalent.

A pool-dispatched variant (`pool.serve`, concurrent request handling) is not yet implemented.

The Lin stdlib wrappers in `std/http`:

```txt
export val serve = (handler: (HttpRequest) => HttpResponse, port: Int32): Null =>
  lin_serve(handler, port)

export val json = (status: Int32, data: AnyVal): HttpResponse =>
  { "status": status, "headers": { "Content-Type": "application/json" }, "body": lin_to_string(data) }

export val text = (status: Int32, body: String): HttpResponse =>
  { "status": status, "headers": { "Content-Type": "text/plain; charset=utf-8" }, "body": body }

export val redirect = (location: String): HttpResponse =>
  { "status": 302, "headers": { "Location": location }, "body": "" }

export val notFound: HttpResponse = { "status": 404, "headers": {}, "body": "Not Found" }

export val badRequest = (message: String): HttpResponse =>
  { "status": 400, "headers": {}, "body": message }

export val parseBody = (req: { "body": String }): AnyVal | Error =>
  lin_parse_json(req["body"])

export type PathParams = { String: String }

export val matchPath = (path: String, pattern: String): PathParams | Null =>
  lin_server_path_match(pattern, path)
```

`lin_server_path_match` is a runtime function that splits both strings on `/`, matches literal segments exactly, captures `:name` segments by name, and returns `Null` on any mismatch. `matchPath` takes the **path first** so it reads as `req["path"].matchPath("/users/:id")` in dot-call form.

## 26. Foreign Function Interface

Lin provides a C-compatible FFI so that programs can call into native libraries written in C or Rust.

### 26.1 Design Principles

1. **C ABI only.** Lin speaks the C calling convention. C libraries are called directly. Rust libraries must expose their public API as `extern "C"` functions (with `#[no_mangle]`).
2. **Explicit, flat signatures.** Only a restricted set of Lin types are legal in `foreign` signatures — those that map cleanly onto C types. Richer Lin values cannot cross the boundary without explicit conversion.
3. **Resolved at link time.** Foreign declarations are resolved by the linker when `lin build` links the program: a static archive or object (`.a`, `.o`) is linked in, and a shared library (`.so`, `.dylib`) is linked dynamically with an rpath relative to the output binary. There is no runtime `dlopen`.
4. **Unsafe by nature.** The compiler trusts the declared types. A mismatch between the declared Lin type and the actual C signature is undefined behaviour. It is the programmer's responsibility to get it right.

### 26.2 `import foreign` Syntax

A foreign import names the library and declares the symbols it provides.

```txt
import foreign "./libmath.a"
  val sqrt: (Float64) => Float64
  val pow:  (Float64, Float64) => Float64
```

The library path is a string literal on the same line as `import foreign`. Each subsequent indented line declares one binding as `val name: Type`. The indented block ends when indentation returns to the `import` level.

Multiple foreign imports are allowed in a single file:

```txt
import foreign "./libfoo.a"
  val fooInit: () => Null
  val fooProcess: (String, Int32) => Int32

import foreign "./libbar.a"
  val barVersion: () => String
```

Every `import foreign` library in the program is linked, whichever module declares it. A relative path is resolved against the directory of the declaring file when it exists there, and otherwise against the working directory of `lin build`. Use `sourceDir()` and `executableDir()` from `std/process` to locate other files at run time.

Foreign bindings are used exactly like any other function in scope:

```txt
val result = pow(2.0, 10.0)
```

### 26.3 Legal Foreign Types

Only the following types are legal in `import foreign` signatures:

| Lin type                    | C equivalent                        |
| ---                         | ---                                 |
| `Int8`                      | `int8_t`                            |
| `Int16`                     | `int16_t`                           |
| `Int32`                     | `int32_t`                           |
| `Int64`                     | `int64_t`                           |
| `UInt8`                     | `uint8_t`                           |
| `UInt16`                    | `uint16_t`                          |
| `UInt32`                    | `uint32_t`                          |
| `UInt64`                    | `uint64_t`                          |
| `Float32`                   | `float`                             |
| `Float64`                   | `double`                            |
| `Boolean`                   | `uint8_t` (0 = false, 1 = true)     |
| `Null` (return type only)   | `void`                              |
| `Ptr`                       | `void *` (`Ptr` is an alias of `Int64`) |
| `String` (parameter only)   | `const LinString *` (see §26.4) |

All other Lin types (`AnyVal`, object types, array types, `Iterator`, `Function`, etc.) are not legal in foreign signatures. Attempting to declare one is a compile-time error.

### 26.4 String Passing Convention

Lin strings are UTF-8, length-prefixed and not NUL-terminated. A `String` argument is passed as a pointer to the runtime's string header:

```c
typedef struct {
    uint32_t refcount;  /* runtime-managed */
    uint32_t len;       /* number of bytes */
    uint64_t hash;      /* runtime-managed cache */
    uint8_t  data[];    /* UTF-8 bytes, inline after the header */
} LinString;
```

The C function receives a pointer to a `LinString`. The string, including its bytes, is owned by the Lin runtime and must not be freed, modified or stored past the function call. If the C side needs to retain the data it must copy it.

For a C API that expects a NUL-terminated `const char *`, pass a `Ptr` built with `std/ffi`'s `cstr`/`withCstr` instead.

Declaring a `String` return type on a foreign function is a compile-time error. A function that needs to return text should write into a caller-supplied buffer (`std/ffi`'s `alloc` and `peek*`), or return a `Ptr`.

### 26.5 Rust Libraries

A Rust crate exposes FFI-compatible functions by:

1. Adding `crate-type = ["staticlib"]` (or `"cdylib"`) to its `Cargo.toml`.
2. Marking each exported function `#[no_mangle] pub extern "C"`.
3. Using only C-compatible types (`i32`, `f64`, `*const u8` + `usize` for strings, etc.).

Example Rust side:

```rust
#[no_mangle]
pub extern "C" fn add_ints(a: i32, b: i32) -> i32 {
    a + b
}
```

Lin side:

```txt
import foreign "./libadd.a"
  val addInts: (Int32, Int32) => Int32
```

The path in `import foreign` names the compiled `.a` or `.so` file; a relative path is resolved against the directory `lin build` runs in. `lin build` passes an archive to the linker as is, and a shared library as `-L<dir> -l<name>` plus an rpath.

### 26.6 Static Analysis

The type checker treats every foreign binding as having the declared type and performs no further checking of the library contents. Foreign signatures participate in the normal type system — the declared argument and return types are enforced at every call site in Lin code.

## 27. Low-Level Primitives

Lin's domain includes low-level systems code (binary protocols, byte parsing, sockets, subprocesses). This section specifies the primitives that make such code expressible: byte buffers, bitwise operators, and a small family of OS intrinsics. They follow the existing conventions — opaque scalar handles, the `T | Error` result shape, and stdlib wrappers over Rust intrinsics — and introduce no new runtime *kinds* beyond what the unboxed-array and FFI machinery already provide.

### 27.1 Byte Buffers and Small-Integer Arrays

The small integer families `Int8`, `UInt8`, `Int16`, `UInt16` have an unboxed, contiguous array representation, exactly like `Int32`/`Int64`/`Float32`/`Float64` (§28.4). An array typed `UInt8[]` is a packed byte buffer — one byte per element, no per-element tag.

```txt
val packet: UInt8[] = [0u8, 1u8, 255u8]
val b = packet[0]            // UInt8
packet[1] = 42u8             // in-place write (§7, index assignment)
val n = length(packet)       // Int32
```

These arrays support every array operation (literals, indexing, in-place index assignment, `length`, `push`, the `std/array` combinators, equality). The representation is an implementation detail; semantically they are ordinary `T[]` arrays whose element type happens to be a small integer.

### 27.2 Bitwise Operators

Lin provides the bitwise binary operators and one unary operator:

```txt
&    bitwise and
|    bitwise or        (value position; in type position `|` is the union separator)
^    bitwise xor
<<   left shift
>>   right shift       (logical for unsigned types, arithmetic for signed)
~    bitwise not       (unary)
```

There are two unary operators in the language: bitwise `~` (here) and logical `!` (§8.1). A leading `-` is not a unary operator: it is part of a numeric literal or parse-time sugar for `0 - x` (§2.7).

**Typing.** Bitwise and shift operators require **integer** operands; a floating-point operand is a compile-time error. For `&`, `|`, `^`, the result type is the widened integer type of the two operands (§21). For `<<` and `>>`, the result type is the type of the left operand and the right operand may be any integer. For `~x`, the result type is the type of `x`. The logical-not operator `!x` requires a `Boolean` operand and yields `Boolean`.

**Precedence.** The new operators slot into the §8.2 ladder as shown there: shifts bind tighter than comparison; `&`, `^`, `|` bind between equality and `&&`, in that order (tightest first). `~` and `!` bind tighter than `*` (and are right-associative).

```txt
val nalType = header & 0x1F            // extract low 5 bits
val fuHeader = nri | 28                // set FU-A type bits
val flagged = fuHeader | 0x80          // set start bit
val high = (value >> 24) & 0xFF        // top byte of a UInt32
val inverted = ~mask                   // bitwise complement
```

`|` is unambiguous because type expressions and value expressions never overlap syntactically; the parser knows which context it is in.

### 27.3 `std/bytes`

`std/bytes` provides slicing and endian (de)serialization. The endian helpers are written in Lin on top of §27.1 and §27.2, **plus the explicit narrowing casts of §21** (exported from `std/number`). Extracting a byte from a wider integer — e.g. `(v >> 24) & 0xFF` for a `UInt32` `v` — yields a `UInt32`, which cannot be *implicitly* narrowed to a `UInt8` (§21 makes implicit narrowing a compile-time error), so an explicit `toUInt8(...)` cast is required. Conversely, assembling a wide integer from bytes widens each byte first (`toUInt32(b[off]) << 24 | ...`). The four float bit-reinterpret functions are the only true intrinsics here (a float's bit pattern cannot be obtained by shift-and-mask).

```txt
slice:       (UInt8[], Int32, Int32) => UInt8[]   // also exported from std/array; sub-buffer copy

u16FromBe / u32FromBe / u64FromBe:  (UInt8[], Int32) => UIntN     // read big-endian at offset
u16ToBe   / u32ToBe   / u64ToBe:    (UIntN) => UInt8[]            // write big-endian
// little-endian variants: u16FromLe, u32FromLe, u64FromLe, u16ToLe, u32ToLe, u64ToLe

f32ToBits:   (Float32) => UInt32        // intrinsic: bit reinterpret
f32FromBits: (UInt32) => Float32
f64ToBits:   (Float64) => UInt64
f64FromBits: (UInt64) => Float64

f32ToBe / f32ToLe:     (Float32) => UInt8[]          // compose bits + endian write
f32FromBe / f32FromLe: (UInt8[], Int32) => Float32   // compose endian read + bits
f64ToBe / f64ToLe:     (Float64) => UInt8[]
f64FromBe / f64FromLe: (UInt8[], Int32) => Float64
```

The narrowing casts that back the byte-extraction live in `std/number` (§21): `toUInt8`, `toInt8`, `toUInt16`, `toInt16`, `toUInt32`, `toUInt64` — each an overload pair, `(UInt64) => <target>` for an unsigned source and `(Int64) => <target>` for a signed or computed one — plus `toInt64: (UInt64) => Int64`, all truncating with two's-complement (`as`-cast) semantics.

Slicing is a function, `slice(buf, start, end)`; there is no range-index syntax (`buf[a..b]`). `slice` preserves element type — slicing a `UInt8[]` yields a `UInt8[]`.

### 27.4 OS Handle Convention

Operating-system resources (sockets, subprocesses) are exposed to Lin as **opaque integer handles**, not as runtime object values. A handle is an `Int32` (or `Int64`) that the runtime interprets; there are no open-handle objects in user code (consistent with §25.1). This is the same convention `std/time` uses for timers.

All fallible operations return the `T | Error` result shape (§25.1). A non-blocking read that has no data available yet returns `Null` rather than `Error`, so a poll loop reads naturally.

### 27.5 `std/net` — Sockets

Both UDP and TCP sockets are exposed via runtime intrinsics. Every socket is an opaque integer fd handle (§27.4), and every fallible call returns the `T | Error` result shape; a non-blocking read with no data available yet returns `Null`.

**UDP** is connectionless — bind, then send/receive datagrams with explicit peer addresses:

```txt
udpBind:           (port: Int32)                              => Int32 | Error    // fd handle
udpRecv:           (fd: Int32, buf: UInt8[])                  => Int32 | Null | Error  // bytes read; Null = would-block
udpRecvFrom:       (fd: Int32, buf: UInt8[])                  => { "len": Int32, "addr": String, "port": Int32 } | Null | Error
udpSendTo:         (fd: Int32, addr: String, port: Int32, buf: UInt8[]) => Int32 | Error
udpSetNonblocking: (fd: Int32, on: Boolean)                   => Null | Error
udpClose:          (fd: Int32)                                => Null | Error
```

**TCP** is connection-oriented. A listener accepts connections, each of which is itself an fd; a client connects directly. Reads and writes operate on a connected fd:

```txt
tcpListen:         (port: Int32)                  => Int32 | Error            // listener fd
tcpAccept:         (fd: Int32)                    => { "fd": Int32, "addr": String, "port": Int32 } | Null | Error  // Null = would-block
tcpConnect:        (host: String, port: Int32)    => Int32 | Error            // connected fd
tcpRecv:           (fd: Int32, buf: UInt8[])       => Int32 | Null | Error      // bytes read; 0 = peer closed; Null = would-block
tcpSend:           (fd: Int32, buf: UInt8[])       => Int32 | Error            // bytes written
tcpSetNonblocking: (fd: Int32, on: Boolean)       => Null | Error
tcpClose:          (fd: Int32)                    => Null | Error
```

`recv` fills a caller-owned `UInt8[]` (§27.1) and returns the number of bytes read; the buffer is never transferred across the boundary. Non-blocking mode plus a `Null`-on-would-block `recv`/`accept` replaces an explicit `poll`.

Note that `std/http` already provides a high-level blocking HTTP server (`serve`, §25.5) and an HTTP client (§25.4); `std/net` is the lower-level byte-stream layer beneath them, for non-HTTP protocols and custom framing.

### 27.6 `std/process` — External Processes

Two styles share one module. **Batch** runs a command to completion and collects its full output; **streaming** spawns a child and reads its stdout incrementally. `ProcessHandle` is an opaque `Int64` id (not an OS pid).

```txt
type ExecResult = { "status": Int32, "stdout": String, "stderr": String }

// batch
exec:        (command: String, args: String[]) => ExecResult | Error
shell:       (command: String)                 => ExecResult | Error   // via /bin/sh -c
cwd:         ()                                 => String
sourceDir:   ()                                 => String   // compile-time: directory of the calling file; call it directly
executableDir: ()                               => String   // runtime: directory of the running binary
// streaming
spawn:       (command: String, args: String[]) => ProcessHandle | Error
readStdout:  (handle: ProcessHandle, buf: UInt8[]) => Int32 | Error     // bytes; 0 = EOF
kill:        (handle: ProcessHandle)            => Null | Error
wait:        (handle: ProcessHandle)            => Int32 | Error         // exit code
```

### 27.7 `std/tty` — Raw Terminal

```txt
rawMode:  (on: Boolean)  => Null | Error    // enable/disable terminal raw mode
readKey:  ()             => Int32 | Null    // keycode, or Null if no key available (non-blocking)
```

### 27.8 Timing and Signals

`std/time` provides microsecond sleep (alongside the millisecond-granularity `sleep`):

```txt
sleepMicros: (n: Int64) => Null
```

`std/signal` provides minimal signal handling:

```txt
waitSignal: (sig: Int32) => Int32           // block until the signal is delivered
```

### 27.9 Streams

A `Stream<T>` is an opaque runtime value (§18, §28) representing a **lazy, effectful, fallible sequence** of values pulled from an OS resource. It is a sibling of `Iterator<T>` but a distinct type: an iterator is a pure, restartable description built from side-effect-free state functions (§18.2), whereas a stream owns an fd, advances a read position with each pull, and can fail mid-traversal. For that reason a stream is **not** modelled as an iterator, and its protocol is private (it is not JSON, and not subscriptable). See ADR-046.

`Stream<T>` is covariant in `T`. The conceptual notation `Stream<T>` is a resolvable type name in `val`/parameter/return annotations (subject to the placement restriction in §27.9.5).

#### 27.9.1 The Pull Graph and Push Sink Model

A stream is built as a **lazy pull graph**. A *source* node is at the root (a file, socket, subprocess, or stdin); each *adapter* (`lines`, `chunks`, `map`, `filter`, `take`) wraps an upstream stream and transforms items as they are pulled. Nothing is read until a **terminal** operation drives the graph. A `writeStream`/`writeLines` builds a **push sink** node: pulling the sink pulls one item from upstream and writes it to the destination, so the whole pipeline runs one item at a time with bounded memory. `writeStream` writes each item's bytes **verbatim** (raw — no separator, the correct sink for binary output); `writeLines` writes each item followed by a newline (one item per line).

```txt
readStream("in.csv")        // source:  Stream<UInt8[]>
  .lines()                  // adapter: Stream<String>
  .map(transform)           // adapter: Stream<String>
  .filter(removeEmptyLines) // adapter: Stream<String>
  .writeLines("out.csv")    // sink node (a Stream whose terminal writes each line)
  .drain()                  // terminal: drive on this thread -> Null | Error
```

Errors are threaded **in-band** through the graph: a read error poisons the upstream, and every downstream adapter becomes a passthrough, so the first error short-circuits straight to the terminal op without an `is Error` check at every step. This is the §20 value-based error convention applied to the lazy graph (ADR-046).

#### 27.9.2 Unified Sources

File, TCP, subprocess-stdout, and stdin are all **byte streams** — `Stream<UInt8[]>` — each supplying a different read backend. Bytes are fundamental; line- and text-oriented views are adapters.

```txt
readStream:        (path: String)        => Stream<UInt8[]>   // std/stream
tcpStream:         (fd: Int32)           => Stream<UInt8[]>   // std/net
stdoutStream:      (h: ProcessHandle)    => Stream<UInt8[]>   // std/process
stdinStream:       ()                    => Stream<UInt8[]>   // std/io
```

A would-block / EOF condition ends the stream normally; a hard read failure ends it with an `Error` (the exact ending is source-kind-dependent, §27.9.4).

#### 27.9.3 Adapters

Adapters are lazy: they return a new `Stream` and read nothing until driven.

```txt
lines:   (Stream<UInt8[]>)               => Stream<String>    // split byte stream into lines
chunks:  (Stream<UInt8[]>, n: Int32)     => Stream<UInt8[]>   // re-chunk to n-byte windows
map:     <T, U>(Stream<T>, (T) => U)        => Stream<U>
filter:  <T>(Stream<T>, (T) => Boolean)     => Stream<T>
take:    <T>(Stream<T>, n: Int32)           => Stream<T>      // first n items then end
```

`lines`/`chunks` are stream-specific adapters (`std/stream`). The transform combinators `map`/`filter`/`take`/`drop`/`flatMap`/`takeWhile`/`dropWhile`/`flatten`/`concat` shown here are **not** stream-only: they are the unified `std/iter` combinators (§18.7), which return a lazy `Stream` node when their receiver is a stream and an eager array otherwise. Their callbacks use the same dot-application and lambda forms as over an array (§18.5); they are pure transforms over each item, run one at a time as items are pulled (effects such as printing are allowed).

#### 27.9.4 Terminal Operations

A terminal operation drives the pull graph. There are synchronous reads, a `for`-consumer, and two pipeline drivers.

```txt
readText: (Stream<UInt8[]>)              => String | Error    // drain a byte stream to one String
collect:  (Stream<UInt8[]>)              => UInt8[] | Error    // drain to one byte buffer
for:      <T>(Stream<T>, (T) => Null)       => Null | Error    // consume each item (dot form .for(fn))
drain:    (Stream<T>)                    => Null | Error       // run a sink pipeline on this thread
promise:  (Stream<T>)                    => Promise<Null | Error>  // run on a worker thread
```

**`.for(fn)`** consumes a stream item by item (Lin has no `for…in`; iteration is always `.for(fn)`, §18). It returns **`Null | Error`** — not `Null` like an array `for` (§18.1) — because driving a stream can end two ways: **EOF ends the loop normally** (the expression is `Null`), and **a read `Error` mid-traversal becomes the expression's value**.

```txt
val outcome = readStream("in.log").lines().for(line =>
  print(line)
)
match outcome
  is Error => print("read failed: ${outcome["message"]}")
  else     => null
```

**`.drain()`** drives a sink pipeline (typically ending in a `writeStream` or `writeLines`) on the **calling thread** and returns `Null | Error`. It uses no new runtime machinery — it is the synchronous driver.

**`.promise()`** **moves** the whole pipeline onto a **worker OS thread** (ADR-045 move-transfer) and returns `Promise<Null | Error>`. This gives real concurrency and **fault isolation**: a runtime fault while the worker drives the stream is caught at the thread boundary and surfaces as an `Error` when the promise is awaited, exactly as for any `async` thunk (§24.2.2). Awaiting follows the usual rule — the result is `Null | Error` and the `Error` case must be handled (§24.2.2, ADR-030).

```txt
val p = readStream("big.log")
  .lines()
  .filter(isError)
  .writeLines("errors.log")
  .promise()
match await(p)
  is Error => print("pipeline failed")
  else     => print("done")
```

Because the pipeline is moved (not copied) and the worker becomes its sole owner, the worker's RC-drop finalizer closes the fd — no value is shared across threads, so non-atomic refcounting stays sound (§28, ADR-045).

#### 27.9.5 Affine Semantics and Lifetime

A `Stream<T>` is an **affine resource** (use-at-most-once; ADR-045):

- **Single use.** A stream is consumed by passing it as an argument, returning it, or applying a terminal op. Using a stream again after it has been consumed (or moved to a worker by `.promise()`) is a **compile-time error** (`use of moved value`). This holds for any function the stream is passed to, the program's own included; a function that returns the stream hands it back under a new binding. `print`, `toString` and the other observers do not consume it, nor do `std/async`'s `request` and `message`, which share the stream with the worker.
- **Dropping is fine.** A stream that is never consumed is **not** an error — its fd is closed deterministically by the **RC-drop finalizer** when the last reference goes away (§28, ADR-046). Building a stream and never driving it is almost certainly a mistake, so the checker emits a **warning** (`stream is never consumed`), but it does not block compilation.
- **Explicit close.** `close(s)` (`std/stream`) closes the fd eagerly and is **idempotent**; it is for callers who want deterministic timing rather than scope-end cleanup.
- **Placement restriction (v1).** A `Stream` value may live only in a `val` binding, a function parameter, or a return position. It may **not** be stored in an object field, an array element, or a `var`. This is a deliberately narrow v1 rule (it keeps the use-after-move check confined to local single-name bindings) and is relaxable later. Storing a stream in a container or `var` is a compile-time error.

#### 27.9.6 Worked Example

A streaming CSV transform — quote each field and re-join with `|`, dropping blank lines — running line by line with bounded memory:

```txt
import { readStream, lines, writeLines, drain } from "std/stream"
import { map, filter } from "std/iter"

val transform = (line: String): String =>
  line.split(",").map(f => "\"${f}\"").join("|")   // a,b,c -> "a"|"b"|"c"

val removeEmptyLines = (line: String): Boolean =>
  !line.isBlank()

val run = (): Null | Error =>
  readStream("in.csv")
    .lines()
    .map(transform)
    .filter(removeEmptyLines)
    .writeLines("out.csv")
    .drain()
```

### 27.10 What Is Deliberately Absent

Two systems facilities are **not** provided as core primitives, by design:

- **GPIO / hardware register access.** Use the C FFI (§26) to bind a native GPIO library. The only language-level support added for it is `sleepMicros` (§27.8), needed for software PWM timing.
- **Shared-memory concurrency** (mutexes, atomics, shared mutable cells across threads). Lin's concurrency is share-nothing (§24). Cross-thread mutable state is modelled with a `Worker` (§24.6) that owns the state and serialises access through its message queue, or the opt-in `Shared<T>`/`Frozen` boxes (§24.7). This preserves the share-nothing invariant rather than reintroducing data races.

---

# Part X — Semantics and Implementation

## 28. Runtime Model

Runtime values include:

```txt
String
Boolean
Null
Int*  UInt*  Float*
Array
Object
Function
Iterator
Module
```

Objects and arrays are JSON-compatible. Functions, iterators, and modules are runtime values but are not JSON values. Promises, thread pools, and workers (§24) are additional opaque runtime values.

### 28.1 Strings

Strings are stored as length-prefixed UTF-8 byte sequences. Indexing and slicing primitives in `std/string` operate at the Unicode codepoint level, not the byte level. Byte-level access, if needed, is provided by separate stdlib functions.

### 28.2 Closures and `var`

Closures capture `var` bindings by reference. Two closures that capture the same `var` share the same underlying storage cell — writes from one are visible to the other.

### 28.3 Tail Call Optimisation

The compiler performs tail call optimisation for **direct self-recursive calls** in tail position, including `return f(x)` (§14.4). Recursive idioms (factorial, iterator construction over large sequences) run in constant stack space when expressed tail-recursively. Mutual tail recursion is not optimised.

### 28.4 Numbers

Each numeric family has a distinct runtime representation. There is no single runtime "number" representation: numeric values carry their family tag at runtime so that operations can dispatch on the correct width and signedness.

### 28.5 Objects

JSON objects are stored as insertion-ordered key/value maps. Iteration order matches insertion order. Equality is order-independent (§9).

Parsed JSON keeps the order of the text: a repeated key keeps its first position and takes its last value.

Object spread in literals (§3.3) inserts each source entry in source-iteration order. If a key was already present, the value is replaced but its original position is preserved.

### 28.6 Iterators

An iterator is an opaque runtime value containing:

1. an initial-state thunk,
2. a continuation predicate,
3. a next-state function,
4. a current-value function,
5. the current state cell (set lazily on first step).

Only the `for` built-in may step through this state; user code cannot read it.

### 28.7 Partial Application

Partial application produces a value carrying the original function pointer and the accumulated arguments. Further application appends to the buffer. When the buffer matches the original arity, the function is invoked. This avoids allocating a new closure per argument.

### 28.8 Memory Management

Heap values (strings, arrays, objects, records, closures) use deterministic reference counting inserted by the compiler, which also removes redundant count operations and keeps values that provably do not escape (and immutable all-scalar records) out of the heap. Reference counts are not atomic, except that in a program that spawns threads the values reachable from module-level bindings carry atomic counts (§24.7.4). Reference cycles between long-lived heap objects are not collected and will leak — break a cycle by nulling a field before the data becomes unreachable (ADR-023). `docs/MEMORY_MANAGEMENT.md` describes the implementation.

### 28.9 `toString`

Every primitive supports `toString`:

- Integers: decimal, no leading zeros, with `-` for negatives.
- Floats: shortest round-trip decimal representation *at the value's own precision*; integer-valued floats (magnitude < 1e15) render with a trailing `.0` (e.g. `42.0`). A `Float32` displays its shortest `Float32` round-trip decimal (`0.1` prints as `0.1`, never the `Float64` widening `0.10000000149011612`). These rules are identical for `print`, `toString`, interpolation, and floats nested inside objects, maps, arrays and sealed records; strict JSON output (`toJson`) uses the same float text (`1.0` stays `1.0`; non-finite floats become `null`).
- `Boolean`: `"true"` / `"false"`.
- `Null`: `"null"`.
- `String`: returns itself.

`toString` is used implicitly by string interpolation `${expr}`.

A record prints every field it holds. Copying a record into a narrower type drops the extra fields
(§5.9.1), so the copy prints only that type's fields. An anonymous record parameter shares the
caller's record instead of copying it, so a wider record still prints all of its fields (the type the body sees
is the declared one; the value is the caller's):

```txt
type User = { "name": String }
val full = { "name": "Ann", "password": "x1" }

val named = (u: User): String => toString(u)
val inline = (v: { "name": String }): String => toString(v)

named(full)    // {"name": "Ann"}
inline(full)   // {"name": "Ann", "password": "x1"}
```

Use a named type to limit the output to the declared fields.

### 28.10 Comparison

`<`, `<=`, `>`, `>=` on strings compare by codepoint order. On numbers, by mathematical value after widening (§21). On other types (Booleans, arrays, records, functions): compile-time error, as is ordering a number against a string. A union is ordered when all its non-null members are numbers or all are strings. A `null` held by a statically typed nullable operand (`m["k"] < 3` on a missing key) orders before every number and string. A comparison of NaN with a number is `false`, whether or not the operand's type is a union.

Where an operand is an `AnyVal`, the two kinds are known only when the program runs. Two numbers (of any widths) and two strings compare as above, and a comparison with NaN is `false`. Any other pair, `null` included, has no order and is a runtime fault naming both kinds (§24.2.2 catches it at an async boundary). As with typed operands, that includes a `BigInt` or `Decimal`, which `std/bignum` and `std/decimal` compare (`lt`, `lte`, `gt`, `gte`). `==` and `!=` never fault.

The key order used by `std/array`'s `sortBy` and `searchBy` is a separate, wider order (booleans `false` before `true`, arrays lexicographically, object keys rejected at compile time); it is defined in `docs/STDLIB.md` and does not extend these operators.

### 28.11 `length()`

`length()` (`std/array`) takes any value and returns an `Int32`:

- `String` → number of codepoints.
- `T[]` → number of elements.
- an object, map or record → number of keys / fields.
- anything else (a number, `Boolean`, `Null`) → `0`.

## 29. Compilation Model

The language is compiled, not interpreted from the user's perspective. The compilation pipeline:

```txt
source (.lin files)
  -> lexer
  -> indentation-aware token stream
  -> parser
  -> surface AST
  -> type checking (lin-check) -> typed module
  -> monomorphization, then flat 3-address IR (lin-ir)
  -> representation and ownership passes (reference-count insertion and elision, escape analysis)
  -> code generation (LLVM via lin-codegen)
  -> single native binary
```

A program is built from one entry-point `.lin` file and its transitive imports, and emitted as a single native binary. The language is pure beyond `print`, the IO/filesystem/network intrinsics (§25, §27), and the concurrency primitives (§24).

### 29.1 Reference Implementation

The reference implementation is written in **Rust** and laid out as a Cargo workspace:

```txt
lin-lang/
  Cargo.toml                 (workspace root)
  crates/
    lin-common/              shared types: Span, Diagnostic, intern table
    lin-lex/                 lexer, indentation tokenizer
    lin-parse/               parser, surface AST
    lin-check/               type checker, typed IR
    lin-ir/                  monomorphizer, flat 3-address IR, representation and ownership passes
    lin-codegen/             LLVM backend via inkwell
    lin-runtime/             static library linked into every binary
    lin-runtime-shared/      the same runtime with atomic shared refcounts, for thread-spawning programs
    lin-compile/             compilation pipeline orchestration
    lin/                     the CLI binary
    lin-lsp/                 language server (in progress)
  stdlib/                    stdlib .lin files
  docs/
  examples/
```

The backend is the LLVM native-code compiler in `lin-codegen`. Source compiles to a standalone native binary via `lin build`.

### 29.2 Diagnostics

Compile-time errors are presented with:

- the source span (file, line, column),
- the surrounding source excerpt,
- the rule violated, often with a help line.

The parser recovers after an error and the checker keeps going, so one run can report several errors; a phase with errors stops compilation before the next phase.

Runtime errors print a one-line message and exit with status 1 (§20.1). A fault at a statically known site is prefixed with its `file:line:col`; there is no call stack.

## 30. Implementation Notes

Important desugarings:

```txt
x.f(y, z)         becomes  f(x, y, z)
x.f               becomes  f(x)             // partial application
(x, y).f          becomes  f(x, y)          // partial application
val { name } = p  becomes  val name = p["name"]
-x                becomes  0 - x            // leading minus on a non-literal
```

Imports bind the named exports of the resolved module into the current scope. Type-only imports erase at runtime.

Iterator construction is not desugared to JSON object construction — it creates an opaque runtime iterator value. `for` is implemented inside the compiler/runtime and is the only consumer that may step through that opaque value directly.

---

# Appendices

## Appendix A — Complete Example

```txt
import { trim, toUpper } from "std/string"
import { print } from "std/io"

type Person = {
  "name": String,
  "age": Int32
}

type Result<T, E> =
  | { "type": "success", "value": T }
  | { "type": "failure", "error": E }

val describeName = (input: String | Person | Null): String =>
  match input
    is Null =>
      "No name"

    is "Dave" =>
      "Big Dave!"

    has { name, age } when age > 30 =>
      "Old person: ${name}"

    has { name } =>
      "Young person: ${name}"

    is String =>
      "Name: ${input}"

val parseAge = (input: String): Result<Int32, String> =>
  if input.isInt32() then {
    "type": "success",
    "value": input.toInt32()
  }
  else {
    "type": "failure",
    "error": "Invalid age"
  }
```

## Appendix B — Status and Open Questions

### B.1 Decided

1. `export` may be used on `val`, `var`, and `type` declarations.
2. `AnyVal` is a built-in type. `Number` is a numeric bound on a parameter or return (a generic specialised per call), not a value type (§3.2, §4.1).
3. `Unknown` and `Never` are not built-in types.
4. `is Person` checks every declared field is present and correctly typed (recursively; extra fields allowed — ADR-029); `has Person` or `has { ... }` checks only that the requested fields are present (types not validated). Both allow extra fields; arrays match length-exactly (§12.1).
5. `is` on generic type applications is unsupported.
6. `is`/`has` are expressions of type `Boolean` and may appear in any expression context.
7. A single `match` arm uses either `is` or `has`, not both.
8. Assignment expressions evaluate to the assigned value.
9. Operators are built-in, not ordinary functions. Exactly two unary operators — bitwise `~` and logical `!`. A leading `-` is not a unary operator: it is part of a numeric literal or parse-time sugar for `0 - x` (§2.7, §8.1, §27.2, ADR-004).
10. `Iterator<T>` is an opaque runtime type. "Iterable" is conceptual (arrays and iterators), not a resolvable name.
11. Arrays can be iterated directly by `for` and the `std/iter` combinators.
12. Array types are `T[]` (unbounded) and `[T1, T2, ...]` (fixed-length).
13. Strings use `"..."` with `${expr}` interpolation and standard escapes; UTF-8, length-prefixed; codepoint-aware indexing via stdlib (`at`).
14. Source files use the `.lin` extension; LF line endings only.
15. The language is compiled to native code via LLVM (`lin build`).
16. `for` is a built-in function; `map`, `filter`, `reduce`, `range`, `iter`, `iterOf` are library functions.
17. `else` is the catch-all in `match`; arms each take their own indented line; no `_` wildcard.
18. Over-application of a function is a compile-time error.
19. JSON objects are unordered for equality; insertion-ordered at runtime; arrays are ordered.
20. `length()` and other accessor-style functions always require parentheses.
21. Recursive `val` is permitted only when the right-hand side is a function literal.
22. Closures capture `var` bindings as shared mutable cells.
23. The compiler performs TCO for direct self-recursive tail calls.
24. Generic inference uses bidirectional type checking.
25. Exhaustiveness is a compile-time error for closed `is`/literal unions and a warning otherwise; non-exhaustive runtime fall-through is a runtime error.
26. Numeric widening is always to a type that can fully represent both operand ranges; widening is applied everywhere (operators, calls, returns, assignments) but narrowing is never implicit.
27. The standard-library module list and signatures live in `docs/STDLIB.md`; names are imported explicitly (nothing is auto-imported as a global). `range`/`iter`/`iterOf` and the iterable combinators are in `std/iter`; there is no `std/result` module.
28. Two-space indentation; `&&`/`||` may begin a continuation line at any deeper indent.
29. Imports are resolved eagerly at compile time; each module is checked once and cached (cyclic members are checked together). Cyclic function references are supported (§22.5); only a cyclic value initialisation is a compile-time error. A diamond is not a cycle.
30. Bracket access is safe: missing object key → `Null`, `Null` propagates; array OOB (including any negative index) is a runtime error.
31. Generic types are covariant in producer positions, contravariant in consumer positions.
32. Type-expression precedence: `[]` / `T[K]` > `<>` > `keyof` > `=>` > `&` > `|` (§5.7).
33. Literal types: a string literal in **type** position is a singleton type (`type Tag = "ok"` admits only the value `"ok"`). A string literal as a **value** still infers to its base type (`val x = "Dave"` is `String`); the singleton is obtained by checking it against an expected literal type. A literal widens to `String`; `String` does not narrow to a literal. Integer literal types exist on the same terms (`type Port = 80 | 443`, §13); boolean literal types are not supported.
34. Runtime errors halt the program; they cannot be caught, except inside a fault boundary (an `async` thunk and the other §24 primitives, a worker's message handler, a `serve` handler, a `std/test` test body), where the fault becomes an `Error` value (§24.2.2, §24.6.5, §25.5).
35. Integer division by zero is a runtime error; floating-point follows IEEE 754.
36. `toString` is defined for every primitive (§28.9); used implicitly by string interpolation.
37. `length()` works on any value: codepoints of a `String`, elements of an array, keys of an object or record, `0` otherwise (§28.11).
38. Comparison `<`, `<=`, `>`, `>=` uses codepoint order for strings, mathematical order for numbers, and is a compile-time error on any other type (§28.10).
39. Source files use LF line endings; CRLF is rejected.
40. Blank lines inside indented blocks are allowed and ignored.

### B.2 Known Gaps and Deferred Work

- **`Float8` / `Float16`.** Listed in earlier drafts; not implemented. Only `Float32`/`Float64` exist.
- **Parameterised `Worker<Msg, Reply>`** is implemented (§24.1, ADR-040). `ThreadPool` stays non-parameterised.
- **`Iterable<T>` as a resolvable name.** Conceptual only; use `Iterator<T>`, `T[]` or a generic.
- **Mutual tail-call optimisation.** Only direct self-recursive tail calls are optimised (§28.3).
- **Bytecode or JIT target.** Native code via LLVM only.
- **Tooling.** The formatter (`lin fmt`) preserves comments (ADR-048); LSP is in progress; a first-class test runner command (`lin test`) exists for `*.test.lin`.
- **Full numeric widening matrix.** §21 specifies the principle; the complete pairwise table is deferred.
- **Runtime error locations.** Faults raised inside the runtime's general array and record accessors, and faults in stdlib modules, carry no source location.
- **`pool.serve`.** Concurrent (pool-dispatched) HTTP serving is not yet implemented; `serve` is sequential (§25.5).
