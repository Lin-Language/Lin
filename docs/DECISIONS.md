# Language design decisions

The design decisions behind Lin as its users and designers see it: syntax, the type system, the meaning of
values, records and errors, modules and the standard library surface, the concurrency model, the FFI and the
tooling. Each record describes the decision as it stands now; its history is in git and the PRs.

How the compiler and runtime implement these decisions efficiently (representation, ownership and RC,
layouts, verifiers) is in [`PERFORMANCE.md`](PERFORMANCE.md); compiler-internal design notes are in
[`COMPILER.md`](COMPILER.md#design-notes).

# 1. Syntax

## ADR-001: Layout: indentation, continuation lines and inline blocks

**Decision.**
- Indentation is significant outside delimiters only. Inside `{ }`, `( )` and `[ ]` no newline, INDENT or
  DEDENT tokens are produced, so object, array and argument literals span lines freely.
- A line starting with `.`, `&&`, `||` or `??` continues the previous expression (dot chains, boolean and
  coalescing chains). The parser looks past the newline and backs off if no continuation follows.
- A line starting with `[` or `(` is a new expression, never an index or call on the previous line; the same
  holds directly after an indented block. Same-line `f()[0]` is unaffected.
- `if` puts `then` at the end of the condition line (or its last continuation line); the body is inline or an
  indented block; `else` aligns with `if`.
- A function body inside delimiters has no indentation, so it is an *inline block*: statements up to the
  enclosing `)`, `]`, `}` or `,` (`xs.for(x => print(x); print(x * 2))` style bodies work, including bare
  side-effect statements).

**Rejected.** `then` on its own indented line (three special-case DEDENT positions in the grammar);
`val`/`var` as the only multi-statement marker in inline bodies (bare side effects were dropped).

## ADR-002: Lambdas and destructuring parameters

**Decision.** `name => body` is a one-parameter lambda, recognised only in argument position, where callbacks
live (`xs.map(x => x * 2)`). Parameters may be array or object patterns, bare in argument position
(`entries.for([k, v] => …)`, `{ name } => name`) or parenthesised anywhere (`(x, [a, b]) => …`); they bind
exactly as `val` destructuring does. A bracketed form is a lambda only when `=>` follows it, so array and
record literal arguments are unaffected.

## ADR-003: A missing `else` is `else null`

**Decision.** An `if` without `else` has an implicit `else null`, so its type is `T | Null`.

**Why.** Side-effect-only `if`s are idiomatic and `else null` is noise. Using the result as `T` is caught as a
`T | Null` mismatch, like any other nullable value.

## ADR-004: Two unary operators; `-x` is `0 - x`

**Decision.** Lin has exactly two prefix operators: bitwise `~` (integers) and logical `!` (`Boolean`). A
leading `-` before digits is part of the literal; before any other expression it means `0 - expr`, so negation
has no typing rule of its own. Both operators bind tighter than `*` and looser than call, index and dot.

## ADR-005: Null-coalescing `??`

**Decision.** `a ?? b` evaluates `a` once and `b` only when `a` is `Null`. It is the lowest binary operator,
left-associative.
- It coalesces `Null` only; an `Error` on the left passes through, so the result is `(T | Error) | D`.
- A left operand that can never be `Null` is a compile error (the default is dead code).
- Mixing `??` with unparenthesised `&&`/`||` is a parse error, as in JavaScript. This can be relaxed later
  without breaking programs.

**Rejected.** A stdlib `or(a, b)` (cannot short-circuit); `?.` (bracket access already propagates `Null`);
`??=`.

## ADR-006: `&&` and `||` take only Boolean operands

**Decision.** Operands must be `Boolean`, `Boolean | Null`, or statically unresolved (`AnyVal`, a type
variable). Anything else is a compile error suggesting the explicit test (`s != ""`, `n != 0`). Lin has no
truthiness.

## ADR-050: `return`; a single-expression body returns implicitly

**Decision.** Lin has a `return` statement, modelled on JavaScript arrow functions.
- A function body that is a single expression returns its value implicitly, wherever it is written: on the `=>` line,
  on the next line, or as an indented block of one expression (`x => x * 2`, `val sq = (n: Int32) => n * n`, a
  `match` on its own indented lines). It may span several lines.
- A body of more than one statement (indented lines, or an inline body with `val`/`var`) produces a value only
  through `return expr`; a bare `return` returns `Null`. Falling off the end returns `Null`, so its last expression is
  just a statement. If the declared return type excludes `Null`, a reachable end is a compile error ("missing
  `return`") at the end of the body. Only the body's own statements are counted: the branch blocks of a single
  `if`/`match` are ordinary value blocks.
- `return` may appear anywhere in a function body, as a statement or as the body of an `if` branch / `match` arm that
  is itself a statement, and in a `val`/`var` initialiser's branch. It returns from the innermost function, so inside
  a lambda it leaves the lambda. After `if c then return …` the rest of the block is checked under `not c`, so
  `if r is Error then return r` narrows `r`. In a single-expression body the expression's value is the result on the
  other paths: `if c then return 1 else 2` is `1` or `2`, and `if c then return 1` alone is `Int32 | Null`.
- `return` is not an operand and may not appear at module level. Statements after a `return` on the same path are an
  unreachable-code warning.
- `if`, `match` and blocks remain expressions: `val x = if c then 1 else 2` is unchanged, as are the arms of a
  `match` used as a value. Only a multi-statement body's final value needs `return`.
- The result type of a function is the union of its `return` types and the value of the body's end (`Null` for a
  multi-statement body that can reach it). An unannotated multi-statement body whose last statement computes a value or
  calls a function with a non-`Null` result gets a warning, since `return` was probably forgotten; a callback passed to
  another function is exempt for calls, as it may end in a call made for its effect.
- `lin migrate-return` rewrites code written before `return` existed: it adds `return` to multi-statement bodies only.
  The formatter never adds or removes a `return`.

**Why.** The owner asked for the Node.js shape: implicit return for one-line closures, explicit `return` for
everything else. Early return flattens the error-propagation idiom (`if r is Error then return r`) that otherwise
needs a nested `match`, and it makes the value of a long block visible at the point it is produced.

**Consistency choices.** (1) The layout of a single expression does not change its meaning: moving it onto its own
lines never needs a `return`, so the formatter is free to lay it out either way. (2) A multi-statement body falling off
its end is `Null` (JS `undefined`), not an error, unless the declared type forbids it.

**Implementation.** `return` is a checked, typed and lowered construct (COMPILER.md § `return`).

**Rejected.** Keeping implicit tail values for multi-statement bodies (two ways to return, and the missing-`return` error
that motivates the rule would be impossible); making an indented single expression need `return` (the same expression
would mean different things depending on layout, and the formatter would have to change code); non-local return out of a callback (would need unwinding through
combinators); `return` as an operand (no JS precedent).

---

# 2. Type system

## ADR-007: Static typing

**Decision.** Every program is type-checked before it is compiled: bidirectional inference, structural typing,
union narrowing, exhaustiveness checking and numeric widening. No program with a type error is compiled.
Runtime type tests exist only for `is`/`has` over dynamic values.

**Why.** Types give useful errors and let the compiler emit unboxed scalars and constant-offset field reads.

## ADR-008: `Number` is a numerically bounded generic

**Decision.** A `Number` parameter or return stands for an implicit type variable bounded to the numeric
types; each occurrence (also inside `Number[]` or a callback type) is its own variable. Every call specialises
to the concrete types passed (`f(1)` and `f(1.5)` are separate native functions; mixed families in one call
widen like concrete parameters would). A non-numeric argument is an error. `Number` is not a value type:
`val x: Number = 0` asks for a concrete type.

**Why.** A boxed `Number` union was measured about 3.6x slower than `Int32`; a bounded generic gives the
guarantee ("this is a number") at no runtime cost.

**Limits.** A `Number` inside a higher-order parameter (`(f: (Number) => Number)`) or a generic argument
(`Iterator<Number>`) cannot be inferred at the call; use a concrete type there.

## ADR-009: `AnyVal`: the dynamic type and its boundaries

**Decision.** `AnyVal` is the JSON-shaped dynamic type (`Null`, `Boolean`, numbers, `String`, arrays, string-keyed
objects, records). It cannot hold a handle (`Stream`, `Promise`, `Shared`, opaque types), and a function-containing
value may reach an `AnyVal` parameter only through a closed set of stdlib observers that only inspect it (`length`,
`toString`, `print`/`printErr`, `isEmpty`, `isError`/`isOk`/`isNull`); a function that forwards its argument must never
join that set. Code that must carry handles or functions uses generics or unions.
- **Into `AnyVal`:** anything JSON-shaped is accepted.
- **Out of `AnyVal` into a structured type:** a record with a required or concretely typed optional field, or a
  typed map, is not implicitly assignable from `AnyVal`; use `T.fromJson(v)` (ADR-028) or `match v is T`.
- **Out of `AnyVal` into a scalar, string, array or handle:** allowed, and checked at run time. The value's kind
  is tested before use; a mismatch is a runtime fault (`an AnyVal value used as Int32 is String`). An integer
  that fits another width is converted; anything else, including `null`, faults.
- **Inside containers:** an `AnyVal` element, map value or field type never converts implicitly to a concrete
  one (`AnyVal[]` is not an `Int64[]`), because assignment does not convert a container's contents.
- **Indexing an `AnyVal`** gives `AnyVal`; arithmetic on it is dynamic.
- **Literals built from dynamic reads.** A record, map or array literal written where a concrete type is expected may
  use `AnyVal` reads as its field values, map values or elements; each becomes a checked unbox to its slot's type. A
  literal with a spread, or an unannotated lambda's return, is not converted this way.
- **The trusted stdlib is checked leniently**: its wrappers may pass `AnyVal` into structured parameters without
  `fromJson`. User code is always strict.
- **A flat scalar array parameter** (`UInt8[]`, `Float64[]`) given an `AnyVal` aliases the array when its
  runtime element type matches and otherwise receives a converted copy, so the callee's writes do not reach
  the caller. Type the array at its source to share it.
- **A generic parameter** given an `AnyVal` binds its still-unbound type parameters to `AnyVal`.

**Checked at the boundary (#552).** An `AnyVal` passed to a union-typed slot (`Int32 | String`) is tested against the
kinds of the union's members when it crosses (kind only: an integer member does not check width). A union made only of
records is not tested, since the conversion into the record representation reads the discriminant itself. A function
value is not wrapped, so a function whose signature has an `AnyVal` crossing is rejected where it meets a concrete
function type: a `(Int32) => AnyVal` (or a lambda whose body is `AnyVal`) is not a `(Int32) => Int32`, and a
`(Int32) => Int32` is not an `(AnyVal) => Int32`. This includes an all-`AnyVal` `(AnyVal) => AnyVal` handler: type the
receiving API with the `AnyVal` signature it accepts. A lambda written directly against a concrete return type is
checked by the runtime unbox of its body instead.

**Also checked (#552).** A string-literal field type (`"kind": "circle"`) accepts only that string from an `AnyVal`, not any `String`. Writing an `AnyVal` into a record field, map value or array element is a checked unbox into the slot's type. A record literal written against a union of records converts its `AnyVal` fields against the member its constant fields select. A closure declared to return an array checks the body's kind (a record or map return over an `AnyVal` body is a compile error, as for a binding). `&`, `|`, `^`, `<<`, `>>` and `~` on an `AnyVal` operand compute on a checked integer. Function-valued `if`/`match` branches that differ by an `AnyVal` crossing are a compile error, and so is a function value nested in an array or record literal (through unions, `if`/`match` and nested literals) whose signature crosses `AnyVal` against the element or field function type; a bare `Function` target accepts any function. A string-literal union (`"circle" | "square"`) is checked for membership.

**Still unchecked (#552).** A boxed-element container (`String[]`, `{ String: V }`, a record field) is checked for its
own kind, not its elements' kinds (flat scalar arrays are converted element by element); this is the deep check
rejected below, and `T.fromJson(v)` is the decode for a value of unknown shape. An `AnyVal` branch of an `if`/`match`
is accepted where a record is expected (an `is R` test leaves the value statically `AnyVal`); its kind is checked at run
time, its fields are not.

**Rejected.** A compile error on every implicit crossing: it breaks the decoding style Lin is built on
(`val n: Int32 = j["n"]`). Deep element checks at every boundary: O(n) per conversion. Converting an `AnyVal` array
to the parameter's flat element type *in place* (tried in #316): other holders still read the old stride, the
conversion is lossy (`[300]` becomes `[44]` as `UInt8[]`), and `fromJson` would mutate its input; writing the
converted array back into the box has the same problem, and a checker error or warning needs a callee mutation
analysis that is not precise enough.

## ADR-010: Literal types

**Decision.** A string or integer literal in type position is a singleton type. At run time it is an ordinary
`String` or `Int32`.
- `"a"` is compatible with `"a"` and with `String`; a `String` is not compatible with `"a"`.
- A literal value is `String`/`Int32` bottom-up and takes the literal type only when checked against one; an
  object literal checked against a union of records picks the variant by its literal discriminant, so tagged
  unions (`{ "type": "ok", … } | { "type": "err", … }`) discriminate at compile time.
- `is L` for a literal type compares the value, and narrows a `String`, `Int32` or `AnyVal` place to the literal
  members it can hold; the other branches subtract them.
- `fromJson` checks literal fields exactly.

## ADR-011: Optional index parameter; arity-width subtyping

**Decision.** `for`, `map`, `filter`, `reduce`, `while`, `find`, `some`, `every`, `flatMap`, `takeWhile`,
`dropWhile` and `partition` accept callbacks with one extra trailing `Int32` parameter, the 0-based source
position. The rule that allows it is *arity-width subtyping*: a function with fewer parameters is assignable
where more are expected when every missing trailing parameter is `Int32`. The checker pads a shorter lambda with
unused trailing `Int32` parameters, so the compiled closure always has the arity it is called with (calling a
closure with more arguments than its compiled arity is undefined behaviour); no adapter closure is allocated. Key-extractor combinators
(`sortBy`, `groupBy`, …) and `Stream` combinators take no index.

## ADR-012: An empty collection literal needs type evidence

**Decision.** A bare `[]` or `{}` bound to an unannotated `val`/`var` is an error asking for an annotation. Any
contextual type is enough (an annotation, a typed parameter, a declared return, a typed element), and an empty
literal passed to a generic parameter adopts the type the rest of the call settles on.

**Consequence.** Element types are checked everywhere: `push`, `append` and `prepend` are generic
(`<T>(arr: T[], item: T)`), so `push(intArr, "s")` is an error. A bare integer item takes the array's element
width (`bytes.push(3)` on a `UInt8[]`).

## ADR-013: Record intersection types (`&`)

**Decision.** `A & B` is the record type with the fields of both operands. It binds tighter than `|`. Both
operands must be records, and a field present in both must have the same type. Intersections of unions or
scalars and field-type intersection are not supported.

## ADR-014: Function overloading

**Decision.** Several functions in one scope may share a name, distinguished by their parameter types.
Resolution is static and considers every argument:
1. Keep the candidates whose arity fits (defaults counted; partial application by prefix) and whose parameters
   accept the arguments, each argument judged by its whole static type.
2. Pick the unique most specific candidate (concrete beats generic).
3. If several remain because a numeric argument widens into more than one parameter type, prefer the cheapest
   conversion: exact, then same-signedness widening, then signedness change, then int to float.
4. No candidate is "no matching overload"; several are "ambiguous call".

A literal is matched at its default type, and as a literal type only when that finds no candidate, so
a literal-typed overload never takes a call from a `String` or numeric one.

Lambda arguments do not take part in selection; each is checked against the chosen overload afterwards. Only
functions overload; identical parameter signatures are a duplicate definition (the return type never
disambiguates); an inner binding of the name shadows the whole set. A union argument that would select
different overloads per member matches none: there is no runtime dispatch. Overloads work across modules,
except that inside an import cycle an overload set exported by a cycle peer falls back to single-signature
resolution.

**Consequence.** Numeric conversions are one overloaded family: `toUInt8(v: UInt64)` and `toUInt8(v: Int64)`
(two's-complement truncation), with no separate `narrowTo*` names.

**Rejected.** First-argument-only dispatch: cheaper, but less expressive.

## ADR-015: Assignment narrows an index place

**Decision.** After `m[k] = e`, where `m[k]` reads as nullable and `e` is not, a later read of the same place has
`e`'s type, so `m[k] = m[k] ?? []; m[k].push(x)` type-checks. Keys may be nested places (`m[row["id"]]`). The
narrowing ends when any identifier in the place is reassigned, a write goes through the same base, any call
happens, or the block ends. It also ends at an index write that may reach the place through another name for the
same container (judged by type: containers that may be the same, keys that may be equal, and a value that can be
`Null`; an intermediate step of the path is hit on container and key alone), and at every function-literal boundary,
loop callbacks included, because a body may run after the fact stopped holding. The right-hand side of an
assignment is checked before its write takes effect, so it still sees the narrowing. A read refused for this reason
names the line that dropped the narrowing and suggests reading the value once into a `val`.

**Same-record narrowing (#1030).** A structural `is` on a value with exactly one matching record member keeps the
value as that record and records one fact per field the test tightens, instead of converting the value at every
use (which lost writes and could crash). A fact is dropped by a write whose value does not fit the fact's type
(a write to another field no longer drops it), by an unknown call, or by a function boundary. A call keeps the
facts when it is to a library function, identified by module and name, that only reads its arguments (the table
shared by the checker and the lowering pass); a user function, a replaced (mocked) function and a call with a
function argument drop them. The set of replaced library functions is part of the module cache key when it is not
empty. Sum types with a discriminator keep the tag-based narrowing. Writes through a record narrowing of a boxed
union or `AnyVal` reach the stored value.

## ADR-016: Inner-scope shadowing is an error

**Decision.** A binding in a strictly inner scope (lambda parameter, `val`/`var`, pattern) may not reuse a name
visible from an enclosing scope. Rebinding in the same scope, sibling scopes and `_` are allowed.

**Why.** Adding an outer name used to change silently which value inner code referred to.

## ADR-017: Generic inference

**Decision.** Type arguments are inferred, never written. The rules:
- **Arguments first.** Type parameters bind from the arguments. Unifying a union parameter with a union argument
  first cancels their shared concrete members (`<T>(x: T | Error)` given `Int32 | Error` binds `T = Int32`).
  Across arguments a binding survives a later argument assignable to it; otherwise the later, wider type
  replaces it (`pair(1, 2.5)` is `Float64`).
- **Expected result.** When the call's result has an expected type, it seeds parameters that appear only in the
  return (`stops.map(s => [s, 100]).fromEntries()` typed by the binding's annotation). The seed is pushed into
  lambda arguments and down method chains; a lambda's actual body type still decides the result. A union
  return is never inverted.
- **Generic functions as values** are instantiated where the context fixes their type (a typed parameter, an
  annotated binding, `if` branches and array elements under an annotation); where nothing fixes it, it is a
  compile error.

**Limits.** `Number` is the only type-parameter bound. Generic recursive type aliases
(`type Tree<T> = Leaf<T> | Node<T>`) are rejected ("requires 1 type argument(s)"). In `Number` code instantiated at
`Int64`, `if n > 0 then n else 300` truncates the `n` branch to the literal's width. `worker(...)` needs an
annotated handler parameter or binding to infer its message and reply types.

## ADR-018: A `val` function literal takes its annotation's signature

**Decision.** In `val f: (A) => R = <literal>`, the annotation is the function's signature: unannotated literal
parameters take its types, a wider literal parameter type is accepted, the result is converted to `R`, and a
literal with fewer parameters ignores the extra ones (ADR-011). Incompatible shapes (more parameters than
annotated, a generic literal under a concrete annotation) are type errors. Only the bare name `Function` is the
opaque function type.

## ADR-019: Numeric literals and widening

**Decision.**
- A literal suffix fixes the type (`42i8`, `5u64`, `3.14f32`). A bare integer literal is `Int32` when it fits and
  otherwise the smallest type that holds it (`Int64`, then `UInt64`); it is never truncated.
- Widening is implicit and value-preserving everywhere (operators, calls, returns, assignments, fields, indexes):
  signed values sign-extend, unsigned zero-extend.
- Mixed-width integer arithmetic computes in the result type (`Int32 + UInt32` is `Int64`).
- Integer arithmetic checked against a wider expected integer type is computed in that type, through nested
  arithmetic, branches and block tails: `([a, x], [b, y]) => y - x` over `UInt8` returning `Int32` gives `-4`, not
  `252`. Without a wider expected type, arithmetic wraps at the operands' width.
- The `std/number` casts (`toInt8` … `toFloat64`) take their argument at its own width.
- Inside an instantiated generic body, arithmetic is re-widened against concrete targets except in spread entries
  and in record literals nested under an `if`/`match`/block inside a literal field, which stay narrow.

**Rejected.** Making a bare literal above `Int32` a compile error: arguments are inferred before the parameter type
is applied, so `format(1705314600000, …)` into an `Int64` parameter must survive inference.

**Consequence.** Fields that feed arithmetic should be the width of the arithmetic: `std/datetime` keeps `Int64`
fields, because a narrow field would make a suffixless literal in date arithmetic narrow too.

## ADR-020: Mutable containers and record fields are invariant in their numeric types

**Decision.** `T[]`, `{ K: V }` and record fields do not widen numerically: a `{ String: UInt8 }` is not a
`{ String: Int32 }`, a `{ "x": UInt8 }` is not a `{ "x": Int32 }`, at any depth and through unions. Fresh
literals adopt the expected type and are exempt; read-only `Iterator<T>`/`Stream<T>` and tuples stay covariant.

**Why.** A callee writing through the wider view would put out-of-range values into the narrow container. Copy
(`.map(…)`) or convert (`toUInt8`) explicitly.

## ADR-021: Only an exact value can omit an optional field

**Decision.** A value may omit a target record field whose type includes `Null` only when it is known to carry no
other fields: a value of a closed record type, or a record literal without a spread. An open record type (an
anonymous parameter annotation, `{}`) may be a widened view that has that field with another type, so it is
rejected, as is an `AnyVal` unless every such field is `AnyVal` or `Null`.

**Why.** `val e: {} = { "a": "hello" }` passed as `{ "a": Int32 | Null }` would read the string as an integer.
Rejected: a runtime field check at the boundary (a copy or tag test on every such conversion), and rejecting every
missing field (breaks the options-record pattern). The exactness rule keeps both literal and named-record callers
working.

## ADR-022: Type parameters are rigid inside a generic body

**Decision.** While a generic function's body is checked its own type parameters are opaque: a `T` fits only `T`
(or a union containing it), only a `T` fits a `T`, and operators other than `==`, `!=` and comparisons between
two `T`s are rejected, as is calling a `T`. So `<T>(x: T): Int32 => x` is an error at the definition, not at some
call. Indexing, field access and spreading a `T` stay dynamic. `Number` is not rigid (ADR-008). Every
specialisation the compiler produces is also re-checked, so a program `lin build` accepts never runs a
mis-typed specialisation.

---

# 3. Values, records, maps and errors

## ADR-023: Deterministic reference counting; cycles are the programmer's job

**Decision.** Memory is managed by reference counting with deterministic release and no collector pauses.
Reference cycles between heap values are not collected; break them by setting a field to `null`.

**Rejected.** A tracing GC, measured to give no speedup (`PERFORMANCE.md`). Weak references or trial deletion can
be added later without changing the contract.

## ADR-024: Function `val`s are forward-declared; `var` is captured by reference

**Decision.** Every `val` bound to a function literal is declared before its scope runs, so functions can call
each other and themselves in any order (mutual recursion). A non-function `val` cannot refer to itself. A `var`
captured by closures is one shared mutable cell.

**Limit.** Mutually recursive *local* functions type-check, but the first one's closure cannot yet see the second.

## ADR-025: Records

**Decision.** A record is a value of fixed shape with reference semantics:
- **Reference semantics.** `val b = a` shares the record; a write through a parameter is visible to the caller.
- **Fixed field set.** Writing a field a record does not have, or writing through a runtime key, is a compile
  error suggesting a `{ String: T }` map (a key of a closed literal union naming existing fields is allowed). A
  record cannot gain fields at run time.
- **Widening copies.** Passing a record where a record type with a different field set is expected copies it into
  that shape, so later writes to either are not shared. Where the shapes agree the record is shared, also inside
  a converted recursive structure (a copied list head can share its unchanged tail), and cycles are preserved.
  Storing a record into an anonymous generic wrapper (`<T>(x: T): { "v": T }`) shares it, as any other record
  field does. Converting a recursive record
  along a non-tail field can exhaust the stack on very deep trees.
- **Inline parameters share only what is type-safe.** A call shares the caller's record with an anonymous
  record parameter only if the function never writes a field, element or nested record whose declared type differs
  from the caller's; such a write is a compile error (with help to annotate the parameter), and a function that
  returns or stores a differently typed part without writing receives a copy. A spread cannot replace a field
  written before it with a field its type does not list. The parameter also keeps the caller's record type
  (ADR-050).
- **Containers are invariant**: `T[]` is not an `AnyVal[]`, `{ K: T }` not a `{ K: AnyVal }`. Code that accepts
  any array is generic (`<T>(xs: T[])`).
  A looser element type that is still a supertype (`String[]` as `(Int32 | String)[]`) is accepted only as a
  call argument to a function that never writes through it, never keeps it and is known (SPECIFICATION §5.8);
  everywhere else it would let a write through the looser alias put a wrong-typed value into the original.
- **Order.** A record prints, serialises and compares its fields in declaration order; an omitted nullable field
  is `null`.
- **Joins.** An `if` over record literals of different field sets has a union type; over the same field set in a
  different order, one record type that keeps the then-branch order and widens numeric fields.
- A key of a closed literal union that names a sum-typed field is refused for writes.

**Rejected.** Inferring a literal as a map when its binding is later written with a runtime key: it needs a scope
scan at every `val` and would make the representation depend on code after the binding.
- Element writes through an array of records (`rows[i]["f"] = v`) reach the shared element.

## ADR-026: Typed maps `{ K: V }`

**Decision.** `{ K: V }` is a dictionary type, distinct from records and not compatible with them.
- Keys are `String` (or an alias of it), an integer type, or a generic `K`. A key that resolves to a closed
  string-literal union is shorthand for the record with one field per literal, whose reads by such a key are total.
- `m[k]` is `V | Null`; `m[k] = v` checks `v`. `{}` takes a map type from its context.
- Writing `m[a][b] = v` creates an absent intermediate *map* level; reads never create anything.
- `keys`, `values`, `entries` and `fromEntries` are generic over the native key and value types (an integer-keyed
  map yields integer keys). Over a record or `AnyVal` they read as `String` keys and `AnyVal` values.
- Iteration order of a dynamic map is not insertion order.
- Key types are invariant (`{ UInt8: V }` is not a `{ Int32: V }`); overload applicability instantiates a generic
  `{ K: V }` parameter rather than relaxing compatibility.
- A record or `AnyVal` is admitted into a generic `{ K: V }` parameter only by the `std/object` readers; a user
  generic rejects it, because `V` may be bound by another argument and read at the wrong type, and writes would
  go to a throw-away copy.
- `is`/`has` against a map type is not expressible.

**Rejected.** A nominal `Map<K, V>` with its own literal syntax: a larger surface, and users reach for `{}` first.
A mapped-type syntax (`{ [K in U]: V }`) for the literal-union key form: the record shorthand was purely additive;
that syntax stays reserved for value types that depend on the key.

**Caveat.** `{ K: V }` is a map or a record depending on what `K` resolves to.

## ADR-027: Computed object keys; entries apply in source order

**Decision.**
- A literal with a computed key `{ [e]: v }`, or a spread of a typed map, is a map.
- Against an expected `{ K: V }`, keys, values and spreads are checked against it. Otherwise `K` is inferred: all
  string keys give `String`; all integer keys give the spread maps' key type or the widened join of the keys
  (`Int32` for literals alone, larger if a literal needs it). Mixed or other key types are errors.
- Fields, spreads and computed keys apply in source order, so later ones win.
- A spread is accepted only if its values already have `V`'s exact type (spreads are copied as they are); open
  records, generics and `AnyVal` spread only into `{ String: AnyVal }`.

## ADR-028: `fromJson`: type-directed decode

**Decision.** `T.fromJson(v)` / `fromJson(T, v)` validates a dynamic value against `T` and returns `T | Error`; the
error carries a JSON path (`$.address.city`). `T` is a type name or an inline array type
(`StopId[].fromJson(v)`, `(A | B)[].fromJson(v)`; an expression followed by an empty `[]` is a type, never an
index).
- Union variants are tried in order and the first that validates wins; give overlapping variants a literal
  discriminant, which is checked exactly.
- Integer targets require an integral value in range; float targets accept any number; `AnyVal` accepts anything.
- The input is borrowed and the result is always a fresh value (a copy on success, a new `Error` on failure).
- A global user function named `fromJson` called with a type name first is still treated as the built-in.

**Rejected.** Most-specific-variant matching (ambiguous and costly). Per-call-site inline validation or per-type
generated validators: the implementation uses one schema descriptor per call site walked by a single runtime
interpreter (COMPILER.md § Design notes).

## ADR-029: `is <RecordType>` checks field types

**Decision.** `x is R` for a record type succeeds only when the value has `R`'s fields with the right types
(extra fields allowed), so the narrowed binding is sound. `is Error` tests the error discriminant and that `message` is a `String`;
`has { … }` and inline object patterns test presence and values.

## ADR-030: Errors are values; `await` and `Promise<T>`

**Decision.**
- `Error` is the built-in type `{ "type": "error", "message": String }`, discriminated by `is Error`; it has no
  special control flow. A `T | Error` function's error member must carry the literal tag `"error"`.
- `Promise<T>` is an opaque handle type. `async: <T>(() => T) => Promise<T>` and
  `await: <T>(Promise<T>) => T | Error`, so an awaited value cannot be used without handling a fault, and a
  promise cannot be used as its value.
- `unwrapOr = <T, D>(x: T | Error | Null, default: D): T | D`. The default has its own type parameter: with a single
  `T`, a `null` default would not type-check and an `AnyVal` receiver would become concretely (unsoundly) typed by
  its default.

## ADR-031: `sortBy` keys have a total order

**Decision.** `sortBy` orders keys of any orderable kind: `null` < boolean < number < BigInt < Decimal < string <
array; numbers compare exactly (no rounding of large integers, NaN last) and arrays lexicographically, so tuple
keys sort by several fields. A key function that can only return unorderable values (records, maps, functions,
handles) is a compile error. It uses its own comparator because the boxed `<` is not a total order (NaN compares
equal to everything).

---

# 4. Modules and the standard library

## ADR-032: Built-ins are internal; the standard library is the API

**Decision.** The compiler's built-ins are `lin_*` intrinsics. They resolve only inside the standard library;
user code that names one gets an error pointing at the stdlib function. User-facing names (`print`, `map`,
`range`, `async`, …) are stdlib exports that programs import explicitly. Stdlib modules are Lin wrappers over
runtime functions declared with `import foreign "lin-runtime"`. All IO is synchronous on the calling thread;
concurrency comes from `async`.

**Why.** A small runtime, a readable stdlib in Lin, and one place where names are defined.

## ADR-033: Imports, cycles and module initialisation

**Decision.**
- `std/…` imports name stdlib modules; any other path is relative to the importing file, with `.lin` added. A module
  is identified by its canonical path, so different spellings of one file are one module.
- Import cycles whose cross-module references are functions (and types) compile as written. A top-level value whose
  initialiser reads a non-function value of a module in the same cycle is unbreakable initialisation recursion and
  a compile error.
- Each module's top-level values are initialised lazily, once, on first use: initialiser side effects run once
  across all threads and importers, and every importer sees the same value. This includes an entry module that a
  dependency imports back.

**Known gap.** Inside a cycle, an export whose return type flows through a call to another member can reach its
importers without an inferred type, so a wrong binding of its result type-checks (the program still runs
correctly). The candidate fixes are iterating the cycle's checking to a fixed point, or requiring a return
annotation on such exports.

## ADR-034: Imported types

**Decision.** `export type T` can be imported (`import { T as U } from "m"`) and used in type position. Only
imported names are visible.

## ADR-035: OS resources and `std/process`

**Decision.** Sockets and processes are integer handles (`Int32` fds; `ProcessHandle`, an `Int64`) kept by the
runtime. Fallible operations return `T | Error`, and a non-blocking read with no data returns `Null`.
`std/process` offers batch `exec`/`shell` returning `{ status, stdout, stderr }` and streaming
`spawn`/`readStdout`/`kill`/`wait` (where `wait` returns the exit code, since reading drains the pipe). Handles are
plain integers, so passing the wrong one is not caught by the type system; newer handle types use opaque types
(ADR-040).

## ADR-036: Test mocking with `replace`; test lifecycle

**Decision — `replace`.** In a `*.test.lin` file, `replace name = <expr>` (after importing `name`) replaces that
export for the whole test program: the test, the module under test, every transitive importer and stdlib wrappers
all see the mock. The mock is checked against the real signature; a mock of an
overloaded export applies to the overloads it fits (spec §22.8). Exports the compiler lowers inline (the
polymorphic intrinsics, `std/iter` combinators) cannot be replaced, and `replace` outside a test file is an error.
A mock that calls its own name recurses; there is no pass-through to the original.

**Decision — lifecycle.** No keywords: module-level code is before-all, code after `run` is after-all (`report` is the
non-exiting form, for guaranteed teardown), and per-test setup and teardown use a `withFixture` combinator.

**Rejected.** Runtime monkey-patching, which does not fit compile-time symbol resolution. Gating `replace` on the
`lin test` subcommand (CI's ASan job builds test files with `lin build`, so it is gated on the `*.test.lin`
filename). Keeping the original binding so a mock can delegate to it (rejected for simplicity).
`beforeEach`/`afterEach` keywords (they would require deferring test bodies).

## ADR-037: `std/template` uses Jinja syntax (minijinja)

**Decision.** Templates are Jinja, rendered by minijinja. `render(path, data)` resolves `extends`, `include` and
`block` relative to the template; `renderWith(string, data)` cannot. Undefined variables render empty, errors are
returned as `Error`, and output is not auto-escaped.

## ADR-038: Combinators dispatch on the receiver (`std/iter`)

**Decision.** The iterable combinators and constructors live in `std/iter` and dispatch on the receiver's static
type: arrays and iterators give eager array results; a `Stream` gives a lazy stream, and stream terminals add
`| Error`. `while` also has a condition-only form, `while(() => Boolean)`. Array-shaped operations (`push`,
`slice`, `sort`, …) are in `std/array`; every name has one exporting module.

Return typing, the redirect to the lazy stream backends and affine consumption all read the same fact (the
receiver is definitely a stream), never a separate list of consuming operations, so they cannot drift. A mixed
`Array | Iterator | Stream` receiver stays eager.

**Limit.** A stream passed through a user's generic parameter is combined eagerly (correct, not lazy).

## ADR-051: Each step of a combinator chain finishes before the next starts

**Decision.** Over arrays and eager iterators `xs.map(f).for(g)` runs every `f` before the first `g`. Naming an
intermediate list never changes what a program does.

The compiler runs a chain as one loop when at most one of its steps (the stage callbacks and the final callback) has a
side effect that another could see: input or output, a write to a `var` or to a list, map or record visible outside
the callback, or a call to code it cannot see into. A step that reads what another writes is also kept apart, as is a
step that writes a list while an earlier loop would still be reading it. The chain then splits at that point and each
side is fused on its own.

**Faults.** A step that can only fault does not prevent fusion, so which earlier side effects of other steps happened
before a fault is unspecified. Stopping a chain early is stricter: a callback that is skipped must have no effects and
be unable to fault.

## ADR-039: `TarEntry` handles

**Decision.** `std/archive.entries(s)` yields `TarEntry` handles with `header(e)` and `body(e)`. A handle is
refcounted, not single-use; its header is always valid, and reading its body after the archive has moved on, or
twice, gives an in-band `Error`. The archive closes when its last handle is dropped. Entries do not cross threads.

**Rejected.** Single-use bodies tied to the entry's scope (needs lifetimes); buffering bodies to disk.

## ADR-040: Opaque handle types

**Decision.** The standard library declares nominal handle types with `type Name = opaque` or
`type Worker<Msg, Reply> = opaque`; user code cannot. A handle never converts to or from `AnyVal`, and type
arguments are invariant (a worker both receives `Msg` and replies `Reply`), so sending the wrong message type is a
compile error. A bare `Worker` (no arguments) in a type is an error, like any generic alias: defaulting the arguments
to `AnyVal` would not interoperate under invariance and would reopen the untyped escape hatch. `is Worker` without
arguments takes them from the scrutinee; it is rejected when the scrutinee holds two `Worker` instantiations or a
type-variable member.

---

# 5. Concurrency

## ADR-041: Threads, copy by default, faults become `Error`s

**Decision.**
- `async`, `parallel`, `poolAsync`, `retry` and workers run code on OS threads.
- **Values are copied across threads.** A thunk's captures and its result are deep-copied, so threads share nothing
  by default. Only JSON-shaped, acyclic, function-free values may cross. `Shared<T>` and `frozen()` are the explicit
  ways to share; streams move (ADR-045); promises are shared handles.
- **A runtime fault inside a thread becomes an `Error`** at `await` instead of exiting; outside any async boundary it
  exits the process. `exit()` always exits.
- `await` returns a copy of the result, so a promise can be awaited more than once and from several threads.
- `parallel: <T>((Promise<T> | (() => T))[]) => (T | Error)[]`: each slot holds its task's result or the `Error` it
  faulted with.

**Rejected.** Atomic reference counts on every value, or copy-on-write: both slow single-threaded code.

## ADR-042: Off-thread code cannot reach mutable module state

**Decision.** A function that runs on another thread (a thunk of `async`, `parallel`, `retry`, `poolAsync`; a
`worker`, `emitter` or `serve` handler; a stream pipeline handed to `promise`), and every function it reaches, in its
own module and in other modules, may not capture a `var`, use a module-level `var`, or use a module-level `val` whose
closure captures a `var`. It may read a module-level `val` holding a mutable aggregate (an array, record, map, or a type
containing one) only if that value is never mutated anywhere in the program: no element or field write, no `push` or
other in-place stdlib or runtime mutator, reaches the value, an alias of it, or anything inside it, in any module,
including through function parameters that alias it. The same rule applies inside the defining module and across
modules, so an unfrozen read-only table is fine everywhere; a `frozen(...)` value is always fine. The error suggests
`frozen`, `Shared<T>` or passing the value in.

A function that reaches a module-level `var` is followed through aliases, record and list literals, branches and imports.
A part picked by a literal path is judged alone; a member picked at runtime (`tasks[i]`, `tasks.for(...)`, or the list
or record passed on whole) stands for every member. Where such a function reaches a thread only as a value (a parameter,
`Shared`, a worker message), its closure is marked non-transferable: it runs on the calling thread, or faults where it
cannot.

**Known limit.** A module-level value produced by a call the check cannot follow (a call through the opaque `Function`
type, or an `AnyVal` read) may hold such a function, and a thread naming that global is not refused.

The check is whole-program (`lin_check::program_check`, run by the driver after the main module is checked). Each module
records the aggregates its thread code reaches (`TypedModule::thread_reads`) and, per top-level function, the aggregates it
reaches (`agg_reach`). For each one the driver runs a flow-insensitive taint analysis over every function of every
module: the value is tracked through bindings, destructuring, containers, argument passing and returns, and it is
mutable if a tracked value is the target of a write or an in-place mutator, is stored where the analysis cannot follow,
or reaches a function it cannot resolve, an `import foreign` function or an unmodelled intrinsic. The decision is made on
the typed modules at every build, so an edit to any module is seen even when every other module comes from the cache.

**Rationale.** Reference counts of module globals are atomic in a threaded program, so concurrent reads are memory safe;
what breaks is a writer racing a reader. A value nothing writes cannot race, so forbidding only the mutable case keeps
the rule honest, and it removes the `frozen(...)` ceremony from the common lookup table.

**Rejected.** (a) Requiring `frozen(...)` for every shared aggregate (the earlier rule): it rejects correct programs and
pushes a runtime-visible immortality onto data that was already read-only. (b) Freezing or copying globals at the spawn
point: hidden immortality or hidden copies, and the thread would no longer see the same value. (c, chosen) Allowing a
read when the program provably never writes the value. Reusing the IR-level facts (`immut` record layouts,
`static_array`) was rejected because they run after lowering and only know record layouts or entry-module scalar arrays,
and `lin check` must give the same answer as `lin build`.

A write on a fresh local before the value is published (`val table = build()`) is not a mutation of the global. A global
built by a call is judged together with every aggregate the called functions can reach, and a function value built by a
call (`val f = makeLookup(table)`) with the aggregates it closes over; a call the analysis cannot name reaches all of
them. `frozen(...)` is the escape hatch for anything the analysis refuses.

## ADR-043: `Shared<T>`: shared mutable state

**Decision.** `Shared<T>` is a locked box with four operations: `shared(v)` (copy in), `get(s)` (copy out),
`set(s, v)` (copy in) and `withLock(s, f)` (mutate in place under the lock). It is its own type and never converts to
`AnyVal`, so any other use is a type error.

**Consequences.** Deadlocks (no reentrancy) and reference cycles are possible; keep critical sections short.

## ADR-044: `frozen()`: shared read-only state

**Decision.** `frozen(v)` makes a value permanently immutable and shareable: any thread may read it without copying
or locking. Frozen values are never freed, so `frozen` is for data loaded once. The value keeps its type. A write to
one is a compile error where the value is certainly frozen and a runtime fault otherwise, except for the stores
whose test would cost unfrozen values too much (SPECIFICATION.md §24.7.2).

## ADR-045: Streams are used at most once and move between threads

**Decision.** A `Stream` is affine: it may be used at most once, and dropping it unused is fine (it closes when
released). Passing, returning or consuming it ends the binding; a later use is a compile error, and a branch that
consumes it consumes it for the code after the branch. A stream never consumed gets a warning. Streams cross
threads by move. They may live only in `val`s, parameters and returns, not in containers or `var`s.

**Rejected.** Strict linearity (must-use as an error) and a borrow checker: neither is needed once release closes
the stream.

## ADR-046: `Stream<T>` is not an `Iterator`

**Decision.** Iterators are pure, restartable descriptions; a `Stream` is effectful, fallible and owns an OS
resource, so it is its own type.
- It closes when released; `close` is idempotent.
- `for` over a stream returns `Null | Error`: EOF ends normally, a read error becomes the result.
- Errors travel in-band to the terminal: a failed source, open failures included, makes every later stage a
  pass-through, so `readStream(p).lines().map(f).collect()` checks for `Error` once.
- `collect` gathers items (`String[]` from `lines()`); on a byte stream it concatenates the bytes.

---

# 6. Foreign function interface

## ADR-047: FFI via `import foreign`

**Decision.**
- `import foreign "<path>"` followed by an indented block of `val name: Type` declarations binds C functions.
  Parameter and return types are numeric, `Boolean`, `Null` or `String`; call sites are checked; FFI needs
  `lin build`.
- `Ptr` is an alias of `Int64`: pointers are plain integers.
- `std/ffi` provides raw memory access (`cstr`, `withCstr`, `alloc`, `free`, `peek*`, `poke*`); `withCstr` is the
  leak-free way to pass a string.
- Foreign shared libraries are found relative to the binary (`$ORIGIN` on Linux; on macOS `@loader_path`, with the
  recorded install name rewritten to `@rpath/<leaf>` by `install_name_tool` after linking), so a binary and its
  libraries can be moved together.
- Libraries are collected from the entry module and every imported module (deduplicated), so a wrapper module can
  own its foreign dependency. A relative path is resolved against the directory of the declaring file when it
  exists there, and otherwise against the working directory of `lin build`.
- `import foreign "lin-runtime"` is reserved for the stdlib: it is always linked, skips FFI type validation and is
  not added to the library paths.

**Rejected.** A distinct `Ptr` type (no benefit at run time); system library paths (an absolute path is only a
fallback). Struct layouts are written by hand; there is no binding generator.

## ADR-050: An inline record parameter keeps the caller's record type

**Decision.** `(a: { "balance": Int32 }) => a` called with an `Acc` returns an `Acc`. An inline record
annotation on a parameter adds a hidden type parameter bounded by the declared fields; the checker reads the body
against the declared record, and the monomorphiser instantiates the parameter at the caller's type when every
declared field is present and fits, otherwise at the closed declared record (the argument is converted). The
per-call sharing judgement of ADR-025 (identical fields share, differing ones are read-only, an unsafe write is a
compile error) is made once per instantiation. A function used as a value takes exactly its declared fields: an
exact layout shares, a wider one is projected. The hidden parameter never appears in a message, hover or
signature; it prints as its declared record.

**Why.** Before, the result of an inline-parameter function lost the caller's extra fields, and each distinct
caller layout produced a separate clone chosen by a separate pass, with a different rule for each call form.
One mechanism (instantiation of a bounded type parameter) now covers direct calls, a function passed by name,
lambdas that call it, imports, defaults, recursion, `&`, overloads and `async`, and the module cache persists
the bounds. Measured: a stored call with an exact layout 4.0 s to 0.77 s, a function-type annotation 3.9 s to 0.10 s,
a field read through a union argument 4.6 s to 0.8 s; a direct call with a write is unchanged.

**Limits and trade-offs.**
- A union of records holds its member records by shared pointer, so a join of the parameter with a fresh record
  (`if c then a else { "balance": 0 }`) may be returned, stored and written through: the write reaches whichever
  record the value is. A `var` that holds the parameter and is reassigned to a fresh record or to another inline
  parameter, and a local array of the parameter that gets a fresh record pushed into it (through any name for
  the array), are typed as the join of both, as is a field of a record literal that holds the parameter and is later
  given a fresh record, and a local that starts as a record literal and is later given the parameter. A record
  literal nested one level deeper (`{ "r": { "x": a } }`) is not joined and a fresh record assigned there is refused,
  with a message that says the position holds the caller's record.
- A record boxed into a union whose named member it fits stays the caller's record (a boxed union holds the
  record it was given), so narrowing to that member and writing shares it. `val v = x` of a narrowed boxed value,
  with `v` written, aliases the box. A tagged sum's variant is a converted copy: the sum's node has its own layout (a header
  with the tag, and a payload without the discriminant) that is not the layout of a record of the variant's type, and a
  variant can belong to several sums. Making the two one object changes the representation of every record that is a
  variant of some sum, and so the code of every program that uses sums, which is a cost for callers that never needed
  sharing. `container_safety` refuses the write instead and says why (#1048).
- A parameter of a named record type that a wider record is converted to is a copy, so a write through it is lost.
  `container_safety` refuses the call (`rename(user)` above, spec §5.9.1) from the lowering's own conversion plan
  (`lower::conv`), not from a second table of layouts; a callee whose parameter is an inline record shares the record
  and is never refused. A record stored in an array declared with a narrower named element type is an explicit copy, as in `val v: Named = user`; it is accepted without a diagnostic (#1042, by design). A declared inline record return that hands back a module value or a call result is bound to that value's
  type, like a return of a parameter (`param_use`, `BoundReturn::shared`), when the type is known from the declarations
  before the block is checked and the function does not build its result (#1044); every other converted record return
  is a copy, and a write to its result is refused. A call through an unknown function value, and an `AnyVal` narrowed to the record (a warning),
  are the cases the pass cannot decide.
- A value whose static type is the hidden parameter has exactly the caller's layout. Returning, storing, capturing
  or passing on the whole parameter at that type shares it; only a flow into a slot of the declared type is a
  view, and converts.
- The parameter itself, and the elements of arrays and the values of maps of it at any depth, are bounded
  (`{ "balance": Int32 }[]`, `{ String: { "balance": Int32 } }`, `{ "balance": Int32 }[][]`): the elements are the
  caller's records, shared and returned with the caller's type. A single record parameter is always bounded. An array
  or map parameter is decided one by one from the syntax of the body, before checking (`param_use`): it stays bounded
  only when every use of it is one that cannot put another record into it; any other use, including a call the pass
  cannot see into or a name the body rebinds, gives it the declared type. The decision is part of the signature, so
  nothing is checked twice. A parameter of the declared type is judged per call (`container_safety`): fine for a
  caller whose element type is exactly the declared record, an error for a wider one. For example a function that
  pushes a record of its own into `xs` accepts a `Base[]` and refuses an `Acc[]`, while one that only writes the
  fields of its elements accepts both and its writes reach the caller's records. Storing a second inline parameter
  into such a container (`push(xs, p)`) is likewise an error for a caller whose `p` is wider. A declared return that is
  exactly the parameter's record (or the array or map of it) is the parameter's type when the body returns only
  the parameter. A declared record return handed the parameter on some paths and records of the body's own on
  others is the join of the parameter and the declared record, so a write reaches the caller's record exactly
  when the value is the parameter; with two parameters it is the join of both. An array or map literal argument
  takes its element type from its elements when they are existing records (`bump([a, b])`), keeping the caller's
  records, while record literals inside it are checked against the declared record. A nested inline record inside a parameter, and an array of inline records in a union or a field, keep the declared type; there a
  looser element is a copy, so a write through it (also from a callback such as `xs.for(x => ..)`) is a compile
  error rather than a lost write.
- Past the specialisation budget (50 layouts per function) one shared copy that reads fields by name serves the
  remaining layouts, with a warning. Writes through it still reach the caller's record.
- A parameter written as a generic alias instance (`W<Int32>`) that resolves to an inline record gets the hidden
  parameter too; the per-layout specialisation of ADR-025 is gone.

**Rejected.** Keeping one clone per layout: it cannot give the result the caller's type, and each call form needed
its own rule. Sharing through an annotated local (`val v: { "balance": Int32 } = acc`): a local annotated with a
record type takes exactly those fields, so it is a copy unless the layout is exactly that, as for a named type.

---

# 7. Tooling

## ADR-048: The formatter

**Decision.** `lin fmt` produces one canonical form and must never change a program's meaning.
- Comments are kept: each is attached to the nearest statement, block tail, function body or multi-line literal
  field, so formatting is idempotent and loses nothing. The lexer records comments on a side channel and never
  changes the token stream for them, so the parser, checker and LSP are unaffected. A comment trailing an expression deep inside a multi-line
  `if`/`match` is moved to its own line.
- An `if`, `match`, lambda or block used as a binary operand is always parenthesised, because it would otherwise
  absorb the rest of the expression into its last branch.

## ADR-049: Default arguments; a trailing comma marks partial application

**Decision.** Trailing parameters may have defaults, which may refer to earlier parameters. `f(x)` is a complete
call that fills the defaults (an error if a missing parameter has none); `f(x,)` partially applies `f`. Defaults are
part of the defining module, so they work across modules and through function values.
