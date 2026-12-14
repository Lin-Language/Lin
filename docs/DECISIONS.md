# Architecture Decision Records

This file holds the language-design and architecture decisions. Performance techniques (representation
for speed, optimisation passes, measured results) are in [`PERFORMANCE.md`](PERFORMANCE.md). Each record
describes the decision as it stands now; the history of how it got there is in git and the PRs.

ADR numbers are stable identifiers referenced from code, tests and other docs. Every number ever issued
is listed below. **D** = this file, **P** = `PERFORMANCE.md`, **→ NNN** = folded into or superseded by
that record, **retired** = a bug-fix write-up whose fix lives in the code and its regression tests (the
line states the rule it left behind).

## Index

| ADR | Title | Where |
|---|---|---|
| 001 | Static typing via `lin-check` | D |
| 002 | Minimal compiler built-ins; iteration lives in the stdlib | D |
| 003 | Indentation tracking is suppressed inside `{ }`, `( )`, `[ ]` | D |
| 004 | String interpolation is one compound token | D |
| 005 | Continuation lines (`.`, `&&`, `\|\|`, `??`) by save/restore lookahead | D |
| 006 | Bare-identifier lambdas in argument position | D |
| 007 | Each module is checked alone against its imports' signatures | D |
| 008 | The stdlib is thin Lin wrappers over `lin-runtime` | D |
| 009 | `then` ends the condition line | D |
| 010 | No postfix `[`/`(` after a DEDENT or at the start of a line | D |
| 011 | Inline block bodies inside delimiters | D |
| 012 | Function `val`s are forward-declared | D |
| 013 | User modules are imported by relative path | D |
| 014 | `Number` is a numerically bounded generic | D |
| 015 | Unboxed scalar representation | P |
| 016 | Tail calls by loop transform | P |
| 017 | The runtime is a static archive linked into every binary | D |
| 018 | Closure capture analysis during type checking | D |
| 019 | Iterators and inline `for` loops | P |
| 020 | Concurrency via OS threads | → 028 |
| 021 | FFI via `import foreign` | D |
| 022 | Async thunks cannot reach `var`s; module values shared across threads are atomically counted | D |
| 023 | A missing `else` is `else null` | D |
| 024 | Deterministic reference counting; cycles are the programmer's job | D |
| 025 | The formatter preserves comments | D |
| 026 | Default arguments; a trailing comma marks partial application | D |
| 027 | Every call path coerces arguments to parameter types | retired |
| 028 | OS-thread concurrency: copy by default, catchable faults | D |
| 029 | `Shared<T>`: opt-in shared mutable state | D |
| 030 | `frozen()`: opt-in shared read-only state | D |
| 031 | Two unary operators; `-x` is `0 - x` | D |
| 032 | `AnyVal` is a sink, not a source of structured types | D |
| 033 | `fromJson`: type-directed decode | D |
| 034 | String-literal types | D |
| 035 | Imported types | D |
| 036 | `is <RecordType>` validates field types | D |
| 037 | `std/process`: batch and streaming | D |
| 038 | OS resources are integer handles | D |
| 039 | Share-nothing concurrency, no shared-memory primitive | → 028, 029, 030 |
| 040 | Flat scalar arrays | P |
| 041 | Closures own their captures | D |
| 042 | Literal suffixes are honoured; large bare literals widen | D |
| 043 | Cross-module generics are specialised in the importer | D |
| 044 | Generic combinators and literal-lambda inlining | P |
| 045 | `Error`, `await` returns `T \| Error`, first-class `Promise<T>` | D |
| 046 | Test mocking with `replace`; test lifecycle | D |
| 047 | Circular imports are an error | → 052 |
| 048 | `std/template` uses minijinja | D |
| 049 | Affine resources and move transfer | D |
| 050 | `Stream<T>` is not an `Iterator` | D |
| 051 | Combinators dispatch on the receiver (`std/iter`) | D |
| 052 | Cyclic imports compile via SCC checking | D |
| 053 | Optional index parameter on combinators | D |
| 054 | `Ptr`, `$ORIGIN` rpath and `std/ffi` | D |
| 055 | Typed maps `{ K: V }` | D |
| 056 | Lazy hash side-index on large objects | → 055, 069 |
| 057 | Sealed records: packed struct layout | P |
| 058 | An empty collection literal needs type evidence | D |
| 059 | Generic `push` / `append` / `prepend` | D |
| 060 | `lin_*` intrinsics are stdlib-only | D |
| 061 | Record intersection types (`&`) | D |
| 062 | Representation inference (packed vs boxed dataflow) | → 069 |
| 063 | Whole-program record-representation consistency (abandoned) | → 069 |
| 064 | Unboxed sum types (`SumNode`) | P |
| 065 | One combinator loop emitter, flatMap fusion, lambda-set devirtualisation | P |
| 066 | Null-coalescing `??` | D |
| 067 | Heap-field SumNodes; the `T \| Null` frontier | → 064, 095 |
| 068 | Generation-stamped `TarEntry` handles | D |
| 069 | Representation is type-determined; records are packed structs | D |
| 070 | An object-literal argument is checked against a concrete record parameter's field types | retired |
| 071 | The formatter parenthesises greedy-tailed binary operands | D |
| 072 | Mixed-width integer arithmetic computes at the result width | D |
| 073 | `narrowTo*` casts | → 075 |
| 074 | Function overloading | D |
| 075 | Numeric-conversion tie-break for overloads | D |
| 076 | Nested map writes auto-vivify intermediate levels | D |
| 077 | Assignment narrows an index place | D |
| 078 | Inner-scope shadowing is an error | D |
| 079 | Destructuring lambda parameters | D |
| 080 | Delimiter-aware top-level error recovery | D |
| 081 | `while(() => Boolean)` | D |
| 082 | A local recursive function `val` is forward-declared on every block-checking path | retired |
| 083 | Retain/release dispatch follows the value's representation, not its static type | D |
| 084 | Exported type aliases are seeded across an import cycle | → 052 |
| 085 | Expected-result-driven generic inference | D |
| 086 | `keys` returns the map's native key type | D |
| 087 | A chained nested-map index has the inner value type | retired |
| 088 | Records are never string-keyed maps | D |
| 089 | Embedded lld and a static musl sysroot on Linux | D |
| 090 | `values` / `entries` / `fromEntries` are generic over `K` and `V` | D |
| 091 | Numeric widening is materialised at every value position | → 096 |
| 092 | Computed object keys; entries apply in source order | D |
| 093 | No implicit `AnyVal` → concrete inside containers | D |
| 094 | A `val` function literal is checked against its annotation | D |
| 095 | Nullable records are one raw pointer | P |
| 096 | Numeric widening | D |
| 097 | Stream sources defer open errors; `collect` is overloaded | D |
| 098 | Nullable sum children: groundwork | → 099 |
| 099 | `S \| Null` is a nullable `*SumNode` | P |
| 100 | Nullable sum children are inline slots | P |
| 101 | Nullable record fields in sums; un-narrowed sum reads | P |
| 102 | Mutable containers are invariant in their numeric element type | D |
| 103 | Promises are refcounted values; `await` returns a copy | D |
| 104 | Record fields are invariant in their numeric type | D |
| 105 | Columnar and compile-time inline record arrays deleted | P |
| 106 | One type classification (`classify`) | D |
| 107 | Module-qualified declaration identity | D |
| 108 | Imports are keyed by canonical module identity | D |
| 109 | Producer-declared representations are checked | D |
| 110 | A named conversion table | D |
| 111 | The conversion table states ownership | → 110 |
| 112 | Representation-aware conversions | → 110 |
| 113 | A boxed branch merging into a sum is re-projected | → 110 |
| 114 | Captured `var` cells are refcounted | D |
| 115 | Per-repetition leak oracle | → 116 |
| 116 | The exact ownership verifier | D |
| 117 | `AnyVal` to a flat-array parameter of another element kind is a copy | D |
| 118 | Total sealing: every named record is a packed struct | D |
| 119 | Mixed-width scalar phis get an explicit cast | → 109 |
| 120 | An imported-back entry module is one module; once-guarded module init | D |
| 121 | Anonymous records are packed; a record's field set is fixed | D |
| 122 | One slot classifier, one descriptor walk, one store, one load | D |
| 123 | One descriptor walk, one slot store | → 122 |
| 124 | One projection load | → 122 |
| 125 | Records with int-literal-union or sum fields are array-packable | → 118 |
| 126 | The ownership insertion pass | D |
| 127 | `sortBy` keys have a total order | D |
| 128 | Literal types narrow on `is` | D |
| 129 | Generic union parameters cancel shared members | D |
| 130 | An array type in expression position (for `fromJson`) | D |
| 131 | A record stored in an anonymous generic record is copied | D |
| 132 | `type Name = opaque` | D |
| 133 | A bare `AnyVal` argument binds type parameters to `AnyVal` | D |
| 134 | A generic function named as a value is instantiated at the use site | D |
| 135 | One binding precedence for the checker and the monomorphizer | D |
| 136 | `parallel` typing | D |
| 137 | Parameterised opaque handles | D |
| 138 | An open record cannot fill a missing optional field | D |
| 139 | Runtime FFI calls returning records receive the descriptors | D |
| 140 | Recursive records are re-projected deeply and cycle-safely | D |
| 141 | Rigid type parameters and the post-monomorphization verifier | D |
| 142 | `unwrapOr` typing | D |
| 143 | `AnyVal` into a concrete slot is a checked unbox | D |
| 144 | Off-thread code cannot reach mutable module state; `Error`'s tag is `"error"` | D |
| 145 | `&&` and `\|\|` take only Boolean operands | D |
| 146 | Record immutability is inferred whole-program | P |
| 147 | Immutable all-scalar records are held by value | P |
| 148 | Literal unions are held as `Int32` / `String` | pending (open PR #934; its entry lands in `PERFORMANCE.md` when merged) |

---

# 1. Syntax, lexing and parsing

## ADR-003: Indentation tracking is suppressed inside `{ }`, `( )`, `[ ]`

**Decision.** While any delimiter is open the lexer emits no `Newline`/`Indent`/`Dedent`. It records a
per-token `newline_before` flag instead, and clears its `at_line_start` state at the top of every
`next_token()`.

**Why.** Multi-line object, array and argument literals must not start block parsing.

**Consequences.**
- Nothing indentation-significant can appear inside delimiters; block bodies inside them use the inline
  block form (ADR-011).
- Error recovery and postfix parsing rely on this invariant (ADR-010, ADR-080). New delimiters must
  follow it.

## ADR-004: String interpolation is one compound token

**Decision.** An interpolated string lexes to a single `InterpString(Vec<InterpPart>)` token; each
expression part carries its own token stream, which the parser parses in isolation.

**Why.** Splicing interpolation tokens into the main stream interacted badly with the pending-token queue
and indentation tracking. A self-contained token has no such interaction.

## ADR-005: Continuation lines by save/restore lookahead

**Decision.** The postfix loop looks past newline tokens for a `.` and, if none follows, restores the
position. `parse_and_expr`/`parse_or_expr` and the `??` rung use the same idea
(`skip_continuation_newline`); the lexer already suppresses INDENT/DEDENT for lines that start with
`&&`, `||` or `??`.

**Why.** `x\n  .f()` must chain, but skipping indentation tokens eagerly breaks block structure.

## ADR-006: Bare-identifier lambdas in argument position

**Decision.** `name => body` (and, per ADR-079, `[a, b] => …` / `{ a } => …`) is a one-parameter lambda,
recognised only in argument position by `is_bare_lambda()`.

**Why.** Callbacks are the common case (`xs.map(x => x * 2)`); outside argument position the form would be
ambiguous and is not needed.

## ADR-009: `then` ends the condition line

**Decision.** `then` appears on the condition line (or the last continuation line of the condition); the
body is either inline or an indented block; `else` sits at the indentation of `if`.

**Rejected.** `then` on its own indented line: it forced the parser to consume an INDENT before `then`
and to special-case three DEDENT positions.

## ADR-010: No postfix `[`/`(` after a DEDENT or at the start of a line

**Decision.** The postfix loop does not apply `[` or `(` when the previous token was a DEDENT or when the
token is the first on its source line (`newline_before`, ADR-003). `.` is still allowed (ADR-005).

**Why.** After an indented function body, or inside an inline body where newlines are suppressed, a
line-leading `[x]` or `(x)` is a new expression, not an index or call on the previous one. Same-line
`f()[0]` is unaffected.

## ADR-011: Inline block bodies inside delimiters

**Decision.** With no INDENT ahead, `parse_function_body` uses `parse_inline_block`, which collects
statements until `Newline`, `)`, `]`, `}`, `,`, `Dedent` or EOF and returns a single expression or a
block.

**Why.** Inside delimiters there are no newline tokens (ADR-003), so a multi-statement lambda body passed
as an argument must be delimited by the enclosing punctuation.

**Rejected.** Using only `val`/`var` as the multi-statement signal: bare side-effect expressions after the
first were silently dropped.

## ADR-023: A missing `else` is `else null`

**Decision.** The parser synthesises a `NullLit` else branch; the `if` has type `T | Null`.

**Why.** Side-effect-only `if`s are idiomatic and `else null` is noise. The AST shape does not change.

**Trade-off.** Using the result of an `else`-less `if` as `T` is caught only as a `T | Null` mismatch,
like any other nullable value.

## ADR-031: Two unary operators; `-x` is `0 - x`

**Decision.** Lin has exactly two prefix operators: bitwise `~` (integers) and logical `!` (`Boolean`).
A leading `-` before digits is part of the literal; before any other expression it is parse-time sugar
for `0 - expr`, so there is no negation rule in the type system. Both operators bind tighter than `*`
and looser than postfix call/index/dot.

**Why.** `!` replaced pervasive `x == false`. Treating `-x` as subtraction keeps one numeric typing rule.

## ADR-066: Null-coalescing `??`

**Decision.** `a ?? b` evaluates `a` once and `b` only when `a` is `Null`. It is the lowest binary rung,
left-associative, and may start a continuation line.
- It coalesces `Null` only. An `Error` on the left flows through; the result type is `(T | Error) | D`.
- A left operand that can never be `Null` is a compile error (dead default).
- Mixing `??` with unparenthesised `&&`/`||` is a parse error (as in JavaScript); this can be relaxed
  later without breaking programs.
- The checker desugars it to `{ val tmp = a; if tmp != null then tmp else b }`, so lowering, RC and
  narrowing reuse the `if` path. A dedicated AST node keeps the formatter faithful.

**Rejected.** A stdlib `or(a, b)` (cannot short-circuit); `?.` (safe bracket access already propagates
`Null`); `??=`.

## ADR-079: Destructuring lambda parameters

**Decision.** Array and object patterns are allowed as lambda parameters, bare (`[k, v] => …`, argument
position only) and parenthesised (`(x, [a, b]) => …`). The checker binds them through the same
`Destructure`/`ArrayDestructure` statements as `val` destructuring. The parser recognises the bare form
only when a bracket-balanced `[…]`/`{…}` is followed by `=>`, so literals are unaffected.

## ADR-080: Delimiter-aware top-level error recovery

**Decision.** After a failed top-level statement, `synchronize()` stops only at a Newline/Dedent or at a
statement keyword in column 1.

**Why.** An error deep inside a delimited group left the next indented `val` inside the still-open group;
resuming there produced cascades of bogus diagnostics.

**Rejected.** A delimiter depth counter: the opening brackets are consumed before recovery starts, and a
parser-wide counter is corrupted by the postfix save/restore backtracking (ADR-005).

## ADR-130: An array type in expression position (for `fromJson`)

**Decision.** An expression followed by an empty `[]` is never an index. When the expression spells a type
(`Name`, a literal, `null`, `|`/`&` combinations, an earlier `T[]`) it parses as `Expr::TypeRef`, which
only the `fromJson` special form accepts (`StopId[].fromJson(v)`, `(A | B)[].fromJson(v)`); anywhere else
it is a type error.

**Not covered.** Fixed-array, generic and bare-union targets still need a `type` alias.

---

# 2. Type system

## ADR-001: Static typing via `lin-check`

**Decision.** Every program is type-checked before code generation: bidirectional inference, structural
typing, union narrowing, exhaustiveness and numeric widening. No program reaches codegen with a type
error. Runtime tags remain for `is`/`has` dispatch over dynamic values.

**Why.** Static types let the backend emit unboxed scalars and constant-offset field reads, and give
useful errors.

## ADR-014: `Number` is a numerically bounded generic

**Decision.** A `Number` parameter or return is an implicit type variable bounded to the numeric
families; each occurrence (including inside `Number[]` and callback types) is its own variable. Calls
monomorphize to native code (`f$Int32`, `f$Float64`); arguments of different families in one call
specialise to the combination, with the arithmetic result re-widened after substitution. A non-numeric
argument is a call-site error. `Number` is not a value type: `val x: Number = 0` is an error asking for
a concrete family.

**Why.** The earlier boxed-union `Number` was measured about 3.6x slower than `Int32`. A bounded generic
separates the guarantee ("this is a number") from the representation, at zero runtime cost.

**Consequences.**
- An `AnyVal` argument specialises the parameter to `Int32` with an unchecked unbox, matching other
  `AnyVal → Int32` crossings at the time; ADR-143 now checks such crossings at run time. `Int32.fromJson`
  is the validated path.
- A `Number` inside a higher-order parameter (`(f: (Number) => Number)`) or a generic type argument
  (`Iterator<Number>`) cannot be inferred at the call; use a concrete family there.
- `Number` is not rigid inside a generic body (ADR-141), because widening it into a concrete integer
  return is a designed behaviour (ADR-096).

## ADR-032: `AnyVal` is a sink, not a source of structured types

**Decision.** `AnyVal` (the JSON-shaped dynamic type, ADR-069) accepts any value. An `AnyVal` value is
not assignable to a record type with a required or concretely typed optional field, nor to a typed map
(`requires_structured_decode`); it must go through `fromJson` (ADR-033) or `is`/`has` narrowing. Scalars,
strings, arrays, open `{}` and handles still accept an `AnyVal`, and since ADR-143 that crossing is a
checked unbox.

**Rejected.** A total gate on every `AnyVal → T` crossing: it breaks the decoding style the language is
built on (`val n: Int32 = j["n"]`, `is`-narrowed branches) with no `fromJson` remedy for scalars.

**Related.** ADR-093 (containers), ADR-138 (open records), ADR-143 (checked unbox).

## ADR-034: String-literal types

**Decision.** A string literal in type position is a singleton type `Type::StrLit`. It is a `String` at
run time (same representation, RC and boxing) and a singleton at check time:
- `"a"` is compatible with `"a"` and with `String`; `String` is not compatible with `"a"`.
- A literal value infers `String` bottom-up and narrows only when checked against an expected literal type;
  object literals checked against a union of records select the variant by their literal discriminant.
- `fromJson` checks the exact literal (`KIND_STRLIT`).

**Why.** It lets tagged unions (`{ "type": "ok", … } | { "type": "err", … }`) discriminate at compile time.

**Consequences.** Narrowing by literal tests and integer literal types are covered by ADR-128.

## ADR-042: Literal suffixes are honoured; large bare literals widen

**Decision.** A suffix (`42i8`, `5u64`, `3.14f32`) fixes a literal's type. A bare integer literal defaults
to `Int32` when it fits and otherwise to the smallest type that holds it (`Int64`, then `UInt64`); it is
never truncated. A literal checked against an incompatible concrete type is still an error.

**Rejected.** Making an out-of-range bare literal an error: call arguments are inferred context-free and
then retyped to the parameter, so `format(1705314600000, …)` relies on the literal surviving inference.

## ADR-053: Optional index parameter on combinators

**Decision.** `for`/`map`/`filter`/`reduce`/`while` and the derived `find`/`some`/`every`/`flatMap`/
`takeWhile`/`dropWhile` (and `partition`) accept a callback with one extra trailing `Int32` parameter, the
0-based source position. It is opt-in by arity.

The enabling rule is **arity-width subtyping**: a function with fewer parameters is assignable where more
are expected when every missing trailing parameter is `Int32`. The checker pads a shorter lambda with
unused trailing parameters, so the closure's true arity always matches the call; no wrapper closure is
allocated and the inline combinator path is preserved.

**Excluded.** Key-extractor combinators (`sortBy`, `minBy`, `groupBy`, …) and `Stream` combinators.

## ADR-058: An empty collection literal needs type evidence

**Decision.** A bare `[]` or `{}` bound to an unannotated `val`/`var` is an error asking for an
annotation. Any contextual type (annotation, typed parameter, declared return, typed element) is enough.
As a last resort after all other inference for a call, an empty literal argument to a generic parameter
adopts the type the call settled on (`retype_degenerate_empty_literal_args`).

**Why.** `[]` used to infer `Never[]` and `{}` an empty record, so element types were never checked and
array builders had to stay `AnyVal`-typed.

## ADR-059: Generic `push` / `append` / `prepend`

**Decision.** `push = <T>(arr: T[], item: T): Null` and `append`/`prepend = <T>(arr: T[], item: T): T[]`,
so the element type is checked. Rules that make this work:
- A bare integer literal item defers to the binding the array argument established (it never clobbers
  `T = UInt8` with its own `Int32` default).
- An `AnyVal` item into a concretely typed array rebinds `T` to `AnyVal`, so the call converts the
  element at run time (`lin_push_dyn`).

Depends on ADR-058: an unannotated `[]` would otherwise pin `T = Never`.

## ADR-061: Record intersection types (`&`)

**Decision.** `A & B` resolves to a plain record type whose fields are the union of both operands' fields.
It binds tighter than `|`. Both operands must be records, and a key present in both must have the same
type. Named intersections are sealed like any named record. There is no runtime representation of its own.

**Not covered.** Field-type intersection and `&` with unions or scalars.

## ADR-072: Mixed-width integer arithmetic computes at the result width

**Decision.** When integer operands of different widths or signedness meet in `+ - * / %`, both are
extended to `max(lhs, rhs, result)` width, where the result width follows the checker's widening (e.g.
`Int32 + UInt32` is `Int64`). Each operand extends by its own signedness. Comparisons, bitwise ops and
shifts keep the operand width.

**Corollary.** `std/datetime` record fields stay `Int64`: a suffixless literal adopts a narrow operand's
width, so narrow fields read back into date arithmetic would overflow. The `to*` conversions (ADR-075)
are the boundary tool.

## ADR-074: Function overloading

**Decision.** Several functions in one scope may share a name, distinguished by parameter types.
Resolution is static, type-directed, and considers all arguments:
1. Infer the argument types speculatively (lambda arguments are wildcards for selection).
2. Keep candidates whose arity fits (defaults counted, partial application by prefix) and whose
   parameters accept the arguments, each argument judged by its whole static type.
3. Pick the unique most specific candidate (concrete beats generic); ADR-075 breaks numeric ties.
4. No candidate → "no matching overload"; several → "ambiguous call".

**Rules.** Only functions overload; identical parameter signatures are a duplicate definition (the
return type never disambiguates); an inner binding of the name shadows the whole set. A union argument
that would select different overloads per member matches none: there is no runtime dispatch.

**Implementation notes.** Overloaded functions get mangled symbols (`base$<params>_<slot>`); non-overloaded
ones keep plain symbols. Overload sets cross modules through `ModuleSignature::overloads`; inside an import
cycle they fall back to single-signature resolution.

**Rejected.** First-argument-only dispatch: cheaper and suits dot syntax, but less expressive.

## ADR-075: Numeric-conversion tie-break for overloads

**Decision.** When subtype specificity leaves several candidates (typically a value that widens into
both a signed and an unsigned parameter), rank them by per-argument conversion cost: exact 0, same-sign
widening 1+gap, cross-signedness 10+gap, int→float 20+gap, float→int 30+gap, non-numeric a neutral
constant. A candidate wins if it is no worse at every argument and better at one; otherwise the call
stays ambiguous. It runs only after specificity fails, so it can only resolve former ambiguities.

**Consequence.** The `narrowTo*` family (ADR-073) became `Int64`-input overloads of `to*`
(`toUInt8(v: Int64)` beside `toUInt8(v: UInt64)`); truncation semantics are unchanged.

## ADR-077: Assignment narrows an index place

**Decision.** After `m[k] = e` where the read type of `m[k]` is nullable and `e` is not, a later read of the
same place has `e`'s type, so `m[k] = m[k] ?? []; m[k].push(x)` type-checks. Keys may be nested stable
places (`m[row["id"]]`). The narrowing is dropped when any identifier in the place is reassigned, a write
lands through the same base, any call happens, or the block ends. Uncertainty only loses the narrowing,
never soundness.

## ADR-078: Inner-scope shadowing is an error

**Decision.** A binding in a strictly inner scope (lambda parameter, `val`/`var`, pattern binding) may not
reuse a name visible from an enclosing scope. Same-scope sequential rebinding, sibling scopes,
compiler-generated names and `_` are allowed.

**Why.** Accidental shadowing silently changed which value inner code used when an outer name was added.

## ADR-085: Expected-result-driven generic inference

**Decision.** When a generic call has a known expected result type, the checker unifies it with the
declared return before inferring arguments, so type parameters that appear only in the return are
seeded. The seeded parameter types are pushed into lambda arguments (an unannotated lambda returning an
array literal forms a tuple when a tuple is expected) and down method chains through the receiver.

**Guards.**
- A union return is never inverted (it would collapse `T | D` from one expected member).
- A lambda's actual body type overrides a seeded binding for the call result.

The seed is a hint only; the ordinary compatibility check still validates the result.

## ADR-093: No implicit `AnyVal` → concrete inside containers

**Decision.** An `AnyVal` element, map value or record field type is not assignable to a concrete one
(`AnyVal[]` to `Int64[]`, `{ String: AnyVal }` to `{ String: Int64 }`), at any depth, in user code and the
stdlib alike. Generic targets and the sink direction are unchanged.

**Why.** Assignment does not convert a container's contents, so the values would be read in the wrong
representation.

## ADR-094: A `val` function literal is checked against its annotation

**Decision.** For `val f: (A) => R = <literal>`, the annotation's signature is the function's ABI:
forward declaration uses it, unannotated literal parameters take its types, a wider literal parameter is
bound from the ABI parameter by a preamble, the return is coerced to the annotated type, and a literal with
fewer parameters gains unused trailing ones. Only the bare name `Function` is the opaque function type.
Incompatible shapes (more literal parameters, generic literal under a concrete annotation, mismatched
function-typed parameters) are clean type errors.

**Why.** Callers were typed by the annotation while the emitted function used the literal's own signature;
any difference was a crash or a wrong value.

## ADR-096: Numeric widening

**Decision.** Implicit numeric widening is materialised at every value position, and integer arithmetic
checked against a wider expected integer type is computed in that type.
- Every widened value (lambda returns, record fields, call arguments, returns, array indexes) emits the
  conversion; signed values sign-extend and unsigned values zero-extend, including inside tagged payloads
  and when used as an array index.
- When an integer expression (`+ - * / %`, unary minus) is checked against an expected integer type into
  which all its operands widen losslessly, each arithmetic node is computed in the expected type
  (`Checker::widen_arith_to`). This propagates through nested arithmetic, block tails, `if` and `match`
  arms, call arguments and returns, and is re-applied after monomorphization for concrete targets.
- Without such a target, or with a narrower one, arithmetic wraps at the operand width.
- Arguments of the `std/number` casts (`toInt8` … `toFloat64`) are never widened: a cast asks for the value
  at the argument's own width.

**Why.** `([a, x], [b, y]) => y - x` over `UInt8` values returning `Int32` computed `252` and sorted wrong.

## ADR-102: Mutable containers are invariant in their numeric element type

**Decision.** `T[]` and `{ K: V }` do not widen numerically (`{ String: UInt8 }` is not a
`{ String: Int32 }`), at any depth. Fresh literals adopt the expected type and are exempt. Read-only
`Iterator<T>`/`Stream<T>` and tuples stay covariant.

**Why.** A callee writing through the wider view puts out-of-range values (or a wrong representation)
into the narrow container. Callers copy (`.map(…)`) or narrow (`toUInt8`) explicitly.

## ADR-104: Record fields are invariant in their numeric type

**Decision.** The same rule as ADR-102 for record fields, looking through unions (`UInt8 | Null` into
`Int32 | Null` is rejected). Width subtyping on extra fields is unchanged.

## ADR-128: Literal types narrow on `is`

**Decision.**
- A test against a type made only of string or integer literals (`is StopId`, `is "r"`, `is 3`) narrows
  the place to the members it can hold, including from `String`/`Int32`/`AnyVal`; other branches subtract
  the exact literal members.
- At run time `is L` over literal members is an OR of value comparisons, never a bare tag test (which
  made `"x" is StopId` true).
- A string/integer literal checked against a union with literal members takes the matching literal type;
  the expected type is pushed into `if … else null` and into callback bodies whose expected return
  mentions a literal type.

**Not covered.** Narrowing `Int64`/`UInt8` places to an integer literal (the literal is `Int32` at run
time; the test is still correct).

## ADR-129: Generic union parameters cancel shared members

**Decision.** Unifying a parameter union with an argument union removes the concrete members they share
before the type variables bind, so `<T>(x: T | Error)` given `Int32 | Error` binds `T = Int32`. The checker
and monomorphizer apply the same rule.

## ADR-133: A bare `AnyVal` argument binds type parameters to `AnyVal`

**Decision.** `T`, `T[]`, `Iterator<T>`, `T | Null`, `T | Error` and tuple patterns given an `AnyVal`
argument bind their still-unbound type parameters to `AnyVal`, in a last pass (`weak_anyval_bind`) that
never overrides a binding from another argument. Checker and monomorphizer share it.

## ADR-134: A generic function named as a value is instantiated at the use site

**Decision.** A bare reference to a generic function where the context fixes a function type (a call
argument whose parameter type is concrete after the other arguments, an annotated binding, `if` branches,
block tails, array elements under an annotation) is rewritten to a lambda over the concrete types and
specialised normally. Where nothing fixes the type it is a compile error (also in `lin check`), never a
silent specialisation at no type.

## ADR-135: One binding precedence for the checker and the monomorphizer

**Decision.** Within one unification the later candidate wins, except that `T | Null` never narrows back
to `T`; across arguments an established binding survives a later candidate assignable to it, otherwise the
later (wider) one replaces it. The rule is implemented once in `lin_check::compat` (`rebind_type_var`,
`keep_established_binding`) and called by both passes, so `twoP(1, 2.5)` specialises at `Float64` in both.
A record-literal argument whose type differs from the settled parameter type is re-checked against it.

## ADR-138: An open record cannot fill a missing optional field

**Decision.** A value may omit a target field whose type includes `Null` only if the value is *exact*: a
packed (sealed) record, or a spread-free record literal at the point it is checked. An open record type
(an anonymous parameter annotation, `{}`, a record with `AnyVal` fields) may be a widened view carrying
that field with another type, so it is rejected; so is an `AnyVal` value unless every such field is
`AnyVal`/`Null`.

**Why.** `val e: {} = { "a": "hello" }` then passing `e` as `{ "a": Int32 | Null }` read a string as an
integer.

## ADR-141: Rigid type parameters and the post-monomorphization verifier

**Decision.** Both:
- **Rigid rule (early, precise).** While a generic body is checked its own type parameters are rigid: a `T`
  fits only `T`, a non-rigid inference variable, or a union containing one, and only `T` (or `Never`, or
  `Null` under lenient JSON) fits a `T`. Operators other than `==`/`!=` and ordering between two `T`s are
  rejected, as is calling a `T`. `Number` is not rigid.
- **Verifier (soundness backstop).** `lin-ir/src/mono_verify.rs` re-checks every native specialisation
  after substitution: call arguments, returns, annotated bindings, literal entries, branches and arithmetic
  against concrete types. A program `lin build` accepts contains no specialisation that fails it.

Generic type-variable ids are allocated per module in disjoint ranges so an imported generic's leftover
variable cannot alias the importer's rigid one. Indexing, field access and spreads on a `T` remain dynamic.

**Rejected.** Only re-checking specialisations (C++ template style): errors would appear at the
instantiating call, late and far from the cause, and never in `lin check`.

## ADR-142: `unwrapOr` typing

**Decision.** `unwrapOr = <T, D>(x: T | Error | Null, default: D): T | D`. A same-typed default collapses
to `T`, a `null` default gives `T | Null`, and an `AnyVal` receiver gives `AnyVal | D` (dynamic, checked at
use by ADR-143). The `isError`/`isOk`/`isNull` predicates and `length` stay `AnyVal`: retyping them needs
first-class generic function values and an "any container" parameter type, both deferred.

## ADR-143: `AnyVal` into a concrete slot is a checked unbox

**Decision.**
- A conversion from a dynamic value (`AnyVal`, an unresolved type variable, a union with one) to a concrete
  type tests the runtime kind before unboxing: an inline tag compare, then a cold `lin_anyval_expect` for
  other valid encodings (an integer of another width that fits, any number for a float, a packed record or
  sum node for an object). Anything else, including `null`, is a runtime fault naming both types.
- Indexing an `AnyVal` yields `AnyVal`, never a fresh inference variable that later unifies with whatever
  it is used as. Arithmetic on it is dynamic. Literal entries built from dynamic reads get explicit checked
  coercions to the slot types.

**Rejected.** A compile error on every implicit crossing (breaks decoding); deep element checks of
containers at the boundary (O(n) per conversion; flat scalar arrays are already converted element-wise).

**Not covered.** An `AnyVal` into a union slot; element kinds of boxed-element containers; function values.

## ADR-145: `&&` and `||` take only Boolean operands

**Decision.** Operands must be `Boolean`, `Boolean | Null`, or statically unresolved (`AnyVal`, a type
variable, `Never`). Anything else is a compile error suggesting the explicit test. Lin has no truthiness.

---

# 3. Values, records and representation

## ADR-024: Deterministic reference counting; cycles are the programmer's job

**Decision.** Every heap value (strings, arrays, records, maps, sum nodes, closures, cells, promises) is
reference counted. The compiler places the retains and releases (ADR-126); release functions recurse into
children. Reference cycles are not collected and leak. Heap layouts and releasers are described in
`docs/MEMORY_MANAGEMENT.md`.

**Why.** Deterministic, pause-free and predictable. Perceus-style analysis removes most counting work.
Cycles are rare in the data-pipeline and request-handler programs Lin targets.

**Rejected.** A tracing GC: measured to give no speedup (see `PERFORMANCE.md`, measured-negative results).
`Weak<T>` or trial deletion (ORC) can be layered on later without changing the base contract.

## ADR-041: Closures own their captures

**Decision.** A closure environment holds one reference per heap or union capture (retained or cloned at
`MakeClosure`) and releases them when the closure is freed, driven by a static capture descriptor stored
in the closure. Captured `var`s are shared cells (ADR-012, ADR-114). Thread transfer reads the same
descriptor (ADR-049).

**Why.** Borrowed captures dangled as soon as a closure outlived its scope (`map(xs, i => () => i)`).

**Related invariant.** Copying elements out of a still-live array retains them; moving out of a temp that is
being freed does not (`lin_array_concat_into_retaining` vs `lin_array_concat_into`).

## ADR-055: Typed maps `{ K: V }`

**Decision.** `{ K: V }` is a dictionary type (`Type::Map`), distinct from records and not structurally
compatible with them, backed by a hashed `LinMap` (a SwissTable; see `PERFORMANCE.md`).
- Keys: `String` or an alias of it, an integer type, or a quantified generic `K`. A key that resolves to a
  closed string-literal union is sugar for the fixed record with one field per literal, which makes reads
  by a key of that union total.
- `m[k]` is `V | Null`; `m[k] = v` checks `v: V`.
- `{}` infers a map from its context. An `AnyVal` value is not implicitly a map (ADR-032).
- Maps are covariant in `V` except numerically (ADR-102); keys are invariant.
- `is`/`has` against a map type is not spellable.

**Rejected.** A nominal `Map<K, V>` with its own literal syntax: a bigger surface, and users reach for `{}`
first; the index-signature form tightens the type they already write.

**Caveat.** `{ K: V }` means a map or a record depending on what `K` resolves to.

## ADR-069: Representation is type-determined; records are packed structs

**Context.** Representation used to be a flow-sensitive dataflow fact (ADR-062: packed where provably safe,
boxed `LinObject` otherwise, reconciled per occurrence). Every boundary between the two forms produced a
new reconciliation bug, and the work never converged.

**Decision.** Representation follows from the type:
1. A record is always a packed struct with constant-offset fields (`[rc | size | heap_desc | named_desc |
   fields]`) and keeps reference semantics (`val b = a` shares; writes are visible).
2. A record in a dynamic or union slot is boxed by pointer as `TAG_RECORD` and dispatched on the runtime
   tag; it is never converted to a map on the way. `match … is T` narrows to the typed pointer.
3. Unions of records have a physical form: `R | Null` is a nullable pointer (ADR-095), sums are `SumNode`s
   (ADR-064).
4. `AnyVal` (formerly `Json`, still accepted as an alias) is the JSON-shaped dynamic top type. It cannot
   hold a handle (`Stream`, `Promise`, `Shared`, opaque types) or a function; parametric code uses
   generics, closed sets use unions.
5. Genuinely dynamic string-keyed objects (HTTP, URL, process, environment) are `LinMap`s (`TAG_MAP`);
   `LinObject`/`TAG_OBJECT` no longer exist.

**Consequences.**
- The packed-vs-boxed reconciliation problem is gone rather than patched. `repr.rs` still runs a small
  carry-class analysis for sum nodes, nullable forms and tail-call coercions (checked by ADR-109).
- The measured outcome was performance parity on RAPTOR: representation was a small share of its time.
  The value of the reset is architectural.
- Dynamic maps iterate in hash order, not insertion order.

**Rejected.** Hardening the flow inference; an `Any` type that can hold handles (unsound for RC, identity
and serialisation); a tracing GC to absorb the allocation traffic.

## ADR-076: Nested map writes auto-vivify intermediate levels

**Decision.** In `m[a][b] = v`, an absent intermediate *map* level is created (an empty map of the level's
static value type) and stored back, outermost first. Records are total and arrays are never vivified.
Reads never mutate; the asymmetry is intentional. Implemented in lowering only.

**Why.** The write used to compile and silently store nothing.

## ADR-083: Retain/release dispatch follows the value's representation, not its static type

**Decision.** A value whose proven representation is any packed pointer layout (packed struct, packed
array, sum node, nullable record, nullable sum) is retained and released through its own header
(`lin_rc_retain`, the sealed/sum releasers, null-guarded), never through the tagged-box path, whatever the
static type of the instruction (`Repr::is_packed_pointer()`).

**Why.** A packed `T` stored into a `T | Null` slot is the same pointer with a union static type; the
tagged path read its refcount word as a tag.

## ADR-086: `keys` returns the map's native key type

**Decision.** `keys = <K, V>(m: { K: V }): K[]`: integer-keyed maps yield integer keys (built directly as a
flat array of the key width, `lin_keys_flat`). Records and `AnyVal` give `String[]`.

## ADR-088: Records are never string-keyed maps

**Decision.** No path turns a packed record into a `LinMap`. A record in any dynamic slot is `TAG_RECORD`
with a raw struct pointer; consumers that need names (printing, JSON, equality, thread transfer, HTTP)
walk the record's named descriptor. `TAG_MAP` means a real dictionary or dynamic JSON object. Enforced
by debug assertions in every array converter and a runtime test (`sealed::repr_invariant_tests`).

## ADR-090: `values` / `entries` / `fromEntries` are generic over `K` and `V`

**Decision.** `values: <K, V>({ K: V }) => V[]`, `entries: … => [K, V][]` (plus a callback form) and
`fromEntries: <K, V>([K, V][]) => { K: V }`, written in Lin on top of `keys` and typed reads so the element
layout is chosen by ordinary typed code after monomorphization. These four are always specialised natively
(never the type-erased body, which would return the wrong layout).
- A record or `AnyVal` argument is admitted only by these stdlib wrappers (checked by binding slot, not
  name) and reads as `K = String`, `V = AnyVal`. User generics over `{ K: V }` reject records.
- Map keys stay invariant; overload applicability instantiates a generic map parameter instead of
  relaxing compatibility.
- A type-erased generic map read/write with a boxed key dispatches on the key's runtime tag.

## ADR-092: Computed object keys; entries apply in source order

**Decision.**
- A literal with a computed key `{ [e]: v }`, or with a spread of a typed map, is a map, never a record.
- Against an expected `{ K: V }` keys, values and spreads are checked against `K`/`V`. Without one, `K` is
  inferred from the keys and spread sources: all string-typed → `String`; all integer-typed → the spread
  maps' common key type or the widened join of the keys (`Int32` for literals alone, `Int64` if one does
  not fit). Mixed or other key types are errors. Integer literal keys are range-checked against `K`.
- Entries (fields, spreads, computed keys) apply in source order, so later entries win (spec §3.3).
- Spreads are copied verbatim, so a spread is accepted only if its values already have `V`'s exact
  representation; open records, generics and `AnyVal` fit only `{ String: AnyVal }`.
- Unsigned integer keys are zero-extended everywhere a key meets a map.

## ADR-117: `AnyVal` to a flat-array parameter of another element kind is a copy

**Decision.** Passing an `AnyVal` to a flat scalar array parameter (`UInt8[]`, `Float64[]`, …) aliases the
array when its runtime element kind already matches and otherwise passes a converted copy; the callee's
writes then do not reach the caller. Give the array its element type at the source, or take `AnyVal[]` or
a generic `<T>` parameter, to share it.

**Rejected.** Converting in place: other holders read it at the old stride, the conversion is lossy and
permanent, and `fromJson` would mutate its input. A checker warning needs a callee mutation analysis that
is not precise enough.

## ADR-118: Total sealing: every named record is a packed struct

**Decision.** A record field of any type has a slot class: scalar, pointer (string, array, map, record,
sum node), or a 16-byte inline **tagged slot** for everything else (other unions, `AnyVal`, `Null`,
functions, handles, anonymous nested records). So every named record is packed. Only a field whose type
mentions a generic type variable or a recursive `Named` placeholder keeps a record boxed until it is
specialised. Arrays of such records (including records with integer-literal-union or sum fields) are
pointer-backed packed arrays, so `rows[i]["f"] = v` writes the shared element.

**Semantics that follow.**
- Records alias through dynamic and map slots when the layouts match exactly; **widening a record (to a
  different layout) copies it** (spec §5.9.1).
- A packed record prints, serialises and compares its declared fields in declaration order; an omitted
  nullable field is `null`.
- **Containers are invariant**: `T[]` is not an `AnyVal[]` and `{ K: T }` not a `{ K: AnyVal }` for a
  non-fresh value. Code that accepts any array takes `<T>(xs: T[])`.
- A write through an element of a still-boxed array reaches the element itself.

## ADR-121: Anonymous records are packed; a record's field set is fixed

**Decision.** Anonymous record types and un-annotated record literals are packed like named ones
(`Type::object_sealing`), except: anonymous *parameter* annotations stay open (they are structural and
specialised per layout), a literal checked against `AnyVal` stays a map (wire data), and a literal with a
spread stays a map. `Error` stays an open alias.
- A write to a field a record does not have, or through a runtime key, is a compile error suggesting a
  `{ String: T }` map (a closed literal-union key naming existing fields is allowed). At run time an absent
  field write faults rather than being dropped.
- Two record literals of different field sets joined by `if` form a union; the same field set in a
  different order joins field-wise.

**Rejected.** Inferring a literal as a map when its binding is later written with a runtime key: the
representation would depend on code after the binding.

## ADR-131: A record stored in an anonymous generic record is copied

**Decision.** `<T>(x: T): { "v": T } => { "v": x }` with a record `T` copies the record in and out (the
result type is open while `T` is a parameter). This is the "widening copies" rule of ADR-118 applied to a
slot typed by a type parameter, documented in spec §5.9.1. The workaround is a concrete wrapper type.

**Rejected (for now).** A provenance bit on generic function types, explicit sealed/unsealed coercions at
call boundaries, or a layout independent of `T`: each a broad representation change for a corner case.

## ADR-140: Recursive records are re-projected deeply and cycle-safely

**Decision.** Converting a recursive record between two layouts copies every reachable record whose layout
differs and shares from the point where layouts agree. One helper per layout pair; for recursive pairs a
worker with a source-to-copy pointer map, looping along the tail field and recursing on others, so long
lists do not overflow the stack and cycles are preserved.

---

# 4. Errors, decoding and validation

## ADR-033: `fromJson`: type-directed decode

**Decision.** `T.fromJson(v)` / `fromJson(T, v)` is a checker special form (its first operand is a type)
returning `T | Error`. Codegen emits a compact static descriptor of `T` per call site; one runtime
interpreter (`lin_from_json`) walks value and descriptor together and returns an owned copy of the value or
an `Error` with a JSON path (`$.address.city`).
- Union variants are tried in order; the first that validates wins. Give overlapping variants a literal
  discriminant (checked exactly, `KIND_STRLIT`).
- Integer targets require an integral value within range; float targets accept any number; `AnyVal`
  targets accept anything.
- Targets are type names or inline array types (ADR-130).

**Rejected.** Per-site inlined validation or per-type generated functions: larger code and awkward
recursion. The descriptor interpreter keeps code O(1) per site and makes recursion a table back-edge.

## ADR-036: `is <RecordType>` validates field types

**Decision.** `x is R` for a non-empty record type runs the `fromJson` validator as a predicate
(`lin_matches_schema`), so narrowing to `R` is sound: present fields must have the right types, width
subtyping is kept. `is Error` remains the discriminant test (ADR-045); `has { … }` and inline object
patterns stay presence/value tests; `is {}` is a tag test. Packed values of a statically known type skip
the walk (static `is`, see `LIN_VERIFY_STATIC_IS` in `PERFORMANCE.md`).

## ADR-045: `Error`, `await` returns `T | Error`, first-class `Promise<T>`

**Decision.**
- `Error` is the built-in structural type `{ "type": "error", "message": String }` (the tag is the literal
  `"error"`, ADR-144). `is Error` tests the discriminant. It has no special control flow (spec §20).
- `Promise<T>` is an opaque handle type that does not widen to `AnyVal`. `async: <T>(() => T) => Promise<T>`
  and `await: <T>(Promise<T>) => T | Error`, so an awaited result cannot be used without handling the
  fault case, and a promise cannot be used as its value.

## ADR-127: `sortBy` keys have a total order

**Decision.** `sortBy` compares keys with its own total comparator (`lin_tagged_sort_cmp`): kinds rank
`null` < boolean < number < BigInt < Decimal < string < array < object; numbers compare exactly (integers
as `i128`, mixed int/float without rounding, NaN last); arrays lexicographically. A key function whose type
can only produce unorderable values (records, maps, functions, handles) is a compile error. `<`/`>` on
boxed values keep the spec's number-and-string semantics.

## ADR-144: Off-thread code cannot reach mutable module state; `Error`'s tag is `"error"`

**Decision.**
- The checker finds every function that runs on another thread (thunks of `async`, `parallel`, `retry`,
  `poolAsync`; `worker` and emitter handlers) and walks it and the same module's functions it calls. It is
  an error for that code to use a module-level `var`, or a module-level `val` whose type is not immutably
  shareable (scalar, `String`, literal, `Null`, function, `Shared`, `Promise`, handle, or unions of these)
  unless the `val`'s initialiser is `frozen(…)`. The error suggests `frozen`, `Shared<T>` or passing the
  value in.
- `Error`'s `"type"` field is the literal `"error"`, so a `T | Error` function cannot return
  `{ "type": "parse", … }` as its error member.

**Rejected.** Freezing or deep-copying globals at the spawn point: hidden immortality or hidden O(size)
copies, and the thread would not see the same value.

**Not covered.** Calls into other modules and function values passed in as parameters.

---

# 5. Modules, imports and the standard library

## ADR-002: Minimal compiler built-ins; iteration lives in the stdlib

**Decision.** The compiler's built-ins are `lin_*` intrinsics with special lowering (loops, iterators,
printing, concurrency, …). User-facing names (`map`, `filter`, `reduce`, `for`, `range`, `print`, …) are
stdlib exports that user code imports explicitly (`std/iter`, `std/io`, …).

**Why.** The runtime stays small, the stdlib is readable Lin, and the compiler can still lower the
intrinsics specially. ADR-060 enforces the boundary.

## ADR-007: Each module is checked alone against its imports' signatures

**Decision.** A module is type-checked in its own scope. Its imports are resolved first and seen through
their `ModuleSignature`s (exported names, types, overloads, declarations). Checked modules are cached in
`.lin-cache` by source hash, import signatures and compiler fingerprint.

## ADR-008: The stdlib is thin Lin wrappers over `lin-runtime`

**Decision.** String, array, object and all IO operations are C-ABI functions in `lin-runtime`, declared
in stdlib modules via `import foreign "lin-runtime"` (a reserved path that is always linked and skips FFI
type validation). The public API is Lin. All IO is synchronous on the calling thread; concurrency comes
from `async` / thread pools.

## ADR-012: Function `val`s are forward-declared

**Decision.** Before a scope is checked or compiled, every `val` whose value is a function literal is
declared, so top-level and local functions can call each other and themselves (mutual recursion). The
binding's name becomes the emitted symbol and enables direct calls and tail-call detection. A non-function
`val` cannot refer to itself (spec §7.3). Mutually recursive *local* functions type-check, but building
their closures is order-dependent (the first closure's environment cannot see the second).

## ADR-013: User modules are imported by relative path

**Decision.** `std/…` imports resolve to the embedded stdlib; any other path is relative to the importing
file's directory with `.lin` appended. No leading `./` is needed. Identity is the canonical path
(ADR-108).

## ADR-017: The runtime is a static archive linked into every binary

**Decision.** `lin-runtime` is a Rust `staticlib` providing C-ABI symbols that the generated LLVM IR
declares. Binaries are self-contained (libc plus the archive; fully static on Linux with the bundled
toolchain, ADR-089). Two flavours exist, plain and shared-refcount (ADR-022).

## ADR-035: Imported types

**Decision.** `export type T` can be imported (`import { T as U } from "m"`) and used in type position.
Exported types travel as module metadata (`TypedModule::exported_types` → `ModuleSignature::type_exports`),
fully resolved, so no cross-module type lookup is needed. Only imported names are visible.

## ADR-037: `std/process`: batch and streaming

**Decision.** One module with both styles: batch `exec(cmd, args)` / `shell(cmd)` returning
`ExecResult { status, stdout, stderr }`, plus `cwd`/`chdir`; streaming `spawn(cmd, args)` returning a
handle, `readStdout`, `kill`, and `wait` returning the exit code. Streaming `wait` does not collect output,
because `readStdout` drains the pipe.

## ADR-038: OS resources are integer handles

**Decision.** Sockets are `Int32` fds and process handles `Int64` (`ProcessHandle` alias); the runtime keeps
the real resources in side tables. Fallible operations return `T | Error`; a non-blocking read with no data
returns `Null`.

**Trade-off.** Handles are not type-distinct from integers. Newer handle types use nominal opaque types
(ADR-132).

## ADR-043: Cross-module generics are specialised in the importer

**Decision.** A call to a generic function from another module clones the generic body out of that
module's `TypedModule`, substitutes the concrete types, re-homes it into the importer (body slots remapped,
free references rewritten to imports, intrinsics or foreign bindings of the source module) and emits it as
a local specialisation. Imported modules keep their generic originals so a boxed fallback symbol always
exists.

**Why.** Only the importer has both the body and the concrete types. The imported module's compilation and
cache entry are untouched.

## ADR-046: Test mocking with `replace`; test lifecycle

**Decision — `replace`.** In a `*.test.lin` file, `replace name = <expr>` (after importing `name`) makes the
expression the definition of that export's mangled symbol for the whole test program, so every reference
anywhere (the test, the module under test, transitive importers, the stdlib wrapper) sees the mock.
- The mock is checked against the real signature.
- A replaced generic export is never specialised from its original body; every call goes through the boxed
  fallback to the mock.
- Not replaceable: polymorphic intrinsics and the exports the compiler lowers inline (the list in
  `lin-common/src/inline_lowered.rs`); this is a compile error.
- `replace` outside a `.test.lin` file is an error. A mock that calls its own name recurses (no pass-through).

**Decision — lifecycle.** No keywords. Module-level statements are before-all; statements after `run` are
after-all (`report` is the non-exiting variant for guaranteed teardown); per-test setup and teardown use a
`withFixture` combinator.

**Rejected.** Runtime monkey-patching (does not fit compile-time symbol resolution); a test-file-only scope
for the mock (Option B).

## ADR-048: `std/template` uses minijinja

**Decision.** Templates are Jinja syntax rendered by minijinja (with `builtins`, `serde`, `multi_template`,
`loader`). `render(path, data)` uses a path loader so `extends`/`include`/`block` resolve relative to the
template; `renderWith(string, data)` cannot resolve them. Undefined variables render empty. Syntax and
render errors return `Error`. Autoescaping is off.

## ADR-051: Combinators dispatch on the receiver (`std/iter`)

**Decision.** The iterable combinators and constructors live in `std/iter` and dispatch on the static type of
the receiver: an array or iterator gives an eager array result; a `Stream` gives a lazy stream adapter, and
stream terminals add `| Error`. The same dispatch fact drives return typing, the IR redirect to the
`lin_stream_*` backends, and affine consumption (ADR-049), so the three cannot drift. Array-shaped
operations (`push`, `slice`, `sort`, …) stay in `std/array`; each name has exactly one exporting module.

**Not covered.** Dispatch happens only at a concrete call site; a stream passed through a user generic
`Iterable` parameter takes the eager array path (correct, not lazy).

## ADR-052: Cyclic imports compile via SCC checking

**Decision.** The import graph is loaded up front and split into strongly connected components. Acyclic
modules resolve as before (with the cache). A cycle is checked together, seed then re-check:
1. Each member is checked with unresolved peer names as fresh type variables, and peer `type` aliases as
   placeholders, giving provisional signatures; a second sweep re-checks with the peers' real type aliases
   so value signatures carry the right representations.
2. A top-level non-function value whose initialiser reads a peer's non-function value is an unbreakable
   init cycle: `CompileError::ImportCycle`.
3. Each member is re-checked with all provisional signatures seeded.

Cyclic members are not read from the cache.

**Known gap.** The fixed point is one round, so a cyclic export whose return type flows through a peer call
can reach consumers unsolved, and a wrong binding type-checks. Runtime behaviour is correct.

## ADR-060: `lin_*` intrinsics are stdlib-only

**Decision.** Intrinsic names resolve only when checking a trusted stdlib module
(`Checker.allow_intrinsics`); in user code they are a hard error pointing at the stdlib equivalent.
`LIN_ALLOW_INTRINSICS` is a test-only escape hatch. Foreign `lin_*` symbols declared by the stdlib are not
intrinsics and are unaffected.

## ADR-068: Generation-stamped `TarEntry` handles

**Decision.** `std/archive` exposes `entries(s): Stream<TarEntry>`, `header(e)` and `body(e)`. A `TarEntry`
is refcounted (not affine) and stamped with the archive's generation; reading a body after the archive has
advanced, or a second time, yields an in-band `Error`. Headers are copied at parse time and always valid.
The parent stream closes when the last handle drops. `TarEntry` is not transferable.

**Rejected.** Affine body streams bounded to the entry's scope (needs lifetimes); spilling bodies to temp
files; a generic `TarEntry<T>`.

## ADR-081: `while(() => Boolean)`

**Decision.** `std/iter` adds a one-argument `while` overload that loops a zero-argument condition closure.
It is a tail-recursive helper (constant stack via ADR-016). The 2-argument iterable `while` is unchanged.

## ADR-097: Stream sources defer open errors; `collect` is overloaded

**Decision.** `readStream`/`openRead` return a bare `Stream<UInt8[]>`; an open failure surfaces at the
terminal, like a mid-stream read error. `collect` is an overload set: `Stream<UInt8[]>` concatenates bytes,
`<T>(Stream<T>)` gathers items (so `lines().collect()` is `String[]`).

## ADR-107: Module-qualified declaration identity

**Decision.** Every `type` declaration has an id `Name@<tag>`, where the tag hashes the declaring module's
path relative to the project root (`std/…` for the stdlib). `Type::Named` references and record/map names
carry the id; display strips the tag. Each module persists its declarations, and importers are seeded with
the declarations of every module resolved so far. Same-named types from different modules can no longer
collide.

**Why the path, not the source.** Two identical files at different paths stay distinct, comment edits do not
move ids, and ids are the same on every machine.

## ADR-108: Imports are keyed by canonical module identity

**Decision.** While the import graph is built, every import path is rewritten to the module's canonical key
(`std/…`, or `./path/from/project/root`), so the checker, signatures, cache, `replace` and symbol mangling
all key on identity. Each module compiles once however it is spelled. User-module symbol prefixes append a
hash of the exact key, because sanitising path characters alone is lossy. Diagnostics print the canonical
key.

## ADR-120: An imported-back entry module is one module; once-guarded module init

**Decision.**
- When a dependency imports the entry module back (a supported cycle), the entry is compiled once: its
  functions get the import-mangled names the cycle targets, and importers read its globals.
- Every top-level non-function `val`, `var` and destructuring of any module is one module global
  initialised lazily by a once-guarded init function (`lin_entry_begin`/`lin_entry_end`): it runs exactly
  once across threads, a re-entrant read on the same thread sees the partly initialised global, and other
  threads wait.
- Importers read `val`s borrowed through `{module}_{name}__valref`. Initialiser side effects run once and a
  closure value's state is shared by every importer.

## ADR-132: `type Name = opaque`

**Decision.** The trusted stdlib can declare nominal opaque handle types (`Type::Opaque(decl_id)`), which
never widen to or from `AnyVal`. User code cannot declare them. `std/async` declares `ThreadPool` and
`Worker`, `std/event` aliases `Emitter`.

## ADR-136: `parallel` typing

**Decision.** `parallel: <T>((Promise<T> | (() => T))[]) => (T | Error)[]`. The argument is a tagged array of
thunks and promises; the result is `(T | Error)[]` because a faulted task yields an `Error` in its slot and
the runtime returns a tagged array. Codegen unboxes the argument only when it is not statically an array.

## ADR-137: Parameterised opaque handles

**Decision.** Stdlib opaque types may take parameters (`type Worker<Msg, Reply> = opaque`). Arguments are
compared nominally and invariantly (a handle both receives and yields). `worker`, `request`, `message` and
the `std/event` functions are typed through them, so a wrong message type is a compile error.
`is Worker` without arguments takes them from the scrutinee's single matching member; an ambiguous
scrutinee (two instantiations, or a type variable) is rejected.

## ADR-139: Runtime FFI calls returning records receive the descriptors

**Decision.** A call to an `import foreign "lin-runtime"` declaration whose declared return type is `R`,
`R[]`, `R | Null`, `R | Error` or `R | Null | Error` (R a packed record) passes two hidden trailing
arguments, the record's named and heap descriptors, so the runtime builds the record in the caller's
layout. The runtime builder faults on a field mismatch, so the Lin and Rust definitions cannot drift
silently.

**Why.** The runtime cannot compute codegen's layout, and returning maps would violate ADR-088.

---

# 6. Concurrency

## ADR-028: OS-thread concurrency: copy by default, catchable faults

**Decision.** `async` and its relatives run thunks on real OS threads. Three rules:
1. **Copy by default.** Values crossing a thread boundary (a thunk's captured environment, a transferable
   result) are deep-copied, so each thread owns a disjoint graph and the single-threaded path keeps
   non-atomic counts. Transferable values are JSON-shaped, acyclic, function- and iterator-free (checked).
   `Shared<T>` and `frozen()` are the opt-in escapes; resources move (ADR-049).
2. **Catchable faults.** Every runtime fault goes through `fault::runtime_fault`: inside an async boundary
   it unwinds to the boundary's `catch_unwind` and becomes an `Error` at `await`; at top level it exits the
   process. `exit()` always exits.
3. **Unwind tables only where needed.** User functions are `nounwind` unless the program spawns threads,
   in which case they get unwind tables; runtime functions that can fault are `extern "C-unwind"`.

**Rejected.** Atomic counts everywhere, a dynamic shared flag on every value, copy-on-write: all tax the
single-threaded hot path.

## ADR-022: Async thunks cannot reach `var`s; module values shared across threads are atomically counted

**Decision.**
- A thunk passed to `async`/`poolAsync` may not capture a `var` or name a module-level `var`
  (`mutable_global_slots`). ADR-144 extends this to everything reachable from off-thread code.
- In a program that spawns threads, each top-level `val`'s graph is promoted once to *shared*: its count
  word becomes `SHARED_FLAG | n` and its retains/releases are atomic; values stored into a shared container
  later are promoted on the way in. Frozen values keep the immortal word and are never written.
- The shared paths exist only in a second runtime flavour, `lin-runtime-shared` (`liblin_runtime_shared.a`,
  feature `shared-rc`), linked only into programs that call a thread-spawning intrinsic; it costs about 4% on
  RC-heavy single-threaded code, which therefore links the plain archive.

**Limits.** Concurrent mutation of a shared aggregate is still a data race.

## ADR-029: `Shared<T>`: opt-in shared mutable state

**Decision.** `Shared<T>` is an atomically refcounted box around an `RwLock`ed value with four accessors:
`shared(v)` (copy in), `get(s)` (copy out under a read lock), `set(s, v)` (copy in under a write lock),
`withLock(s, f)` (mutate in place under the write lock). It is its own invariant type that never widens to
`AnyVal`, so any other operation is a type error. Crossing threads shares the box by an atomic increment.

**Consequences.** Deadlocks (no reentrancy) and reference cycles are possible; `withLock` over a scalar does
not persist a returned value.

## ADR-030: `frozen()`: opt-in shared read-only state

**Decision.** `frozen(v)` deep-seals a graph: every node's count becomes immortal, so retain/release become
no-ops that only read the count, and the graph can be read from many threads with the ordinary non-atomic
code. Thread transfer shares frozen values by reference. `frozen` also repacks pointer-backed record arrays
into the contiguous inline form (see `PERFORMANCE.md`).

**Consequences.**
- Frozen values are never freed: use it for load-once data.
- The type stays `T`. The read-only coercion (rejecting mutating callees at compile time) is deferred;
  record and sum-node field writes on a frozen value fault at run time.

## ADR-049: Affine resources and move transfer

**Decision.** A resource type (`Stream<T>`) is affine: used at most once, dropping it is fine (the RC
finaliser closes it). It crosses a thread boundary by move (`CAP_MOVE`: the pointer goes to the worker, the
source never touches it again). A flow-sensitive checker pass marks a binding consumed when it is passed,
returned or fed to a terminal; a later use is an error, and branches join conservatively. A never-consumed
stream is a warning. Streams may live only in `val`s, parameters and returns (not containers or `var`s), so
the check never reasons about aliasing.

**Rejected.** Strict linearity (must-use as an error; nothing gained given the finaliser) and a borrow
checker.

## ADR-050: `Stream<T>` is not an `Iterator`

**Decision.** `Stream<T>` is its own opaque runtime type. Iterators are pure, restartable descriptions;
streams are effectful, fallible and own an OS resource.
- Its release finaliser closes the fd; `close` is idempotent.
- `for` over a stream returns `Null | Error`: EOF ends normally, a read error becomes the value.
- Errors travel in-band: a poisoned upstream turns every downstream adapter into a pass-through, so the
  terminal reports the first error and no further reads or callbacks run.

## ADR-103: Promises are refcounted values; `await` returns a copy

**Decision.** A promise has an atomic refcount and participates in ordinary RC (locals, containers,
captures). The worker holds the shared state until it publishes; the result lives as long as the last
promise reference or the running worker. `await` returns an independent deep copy, so a promise can be
awaited twice or from two threads; `parallel`/`retry` own their promises and move results out. Crossing a
thread boundary shares the promise.

**Cost.** The first `await` of a large result copies it.

---

# 7. Foreign function interface

## ADR-021: FFI via `import foreign`

**Decision.** `import foreign "<path>"` followed by an indented block of `val name: Type` declarations.
Each becomes an LLVM `declare` with the C-ABI mapping of numeric, `Boolean`, `Null` and `String` types; the
library path is passed to the linker. Call sites are checked for arity and types. FFI requires `lin build`.

## ADR-054: `Ptr`, `$ORIGIN` rpath and `std/ffi`

**Decision.**
1. `Ptr` is an alias of `Int64`: a pointer crossing FFI is a plain, uncounted 64-bit scalar.
2. `std/ffi` provides raw-memory primitives (`cstr`, `withCstr`, `alloc`, `free`, `peek*`, `poke*`);
   `withCstr` is the leak-free idiom.
3. Foreign shared libraries are linked with an rpath relative to the binary (`$ORIGIN` on Linux,
   `@loader_path` plus an `install_name_tool` rewrite on macOS), so binary and library are relocatable
   together.

**Rejected.** A distinct `Ptr` type (no runtime benefit, touches every exhaustive `Type` match);
system-path linking (an absolute rpath is only a fallback).

**Not covered.** A bindgen or struct-layout DSL; struct offsets are computed by hand.

---

# 8. Compiler architecture and ownership

## ADR-018: Closure capture analysis during type checking

**Decision.** Captures are found while checking: a `LocalGet` of a binding defined outside the innermost
function's entry scope depth is a capture. Captures are sorted by slot so environment layouts are
deterministic.

## ADR-106: One type classification (`classify`)

**Decision.** `lin_check::classify::classify(&Type) -> TypeClass` (`Scalar`, `Heap(kind)`,
`NullableRecord`, `NullableSum`, `Sum`, `NamedNullable`, `Boxed(kind)`) is the single answer to "what kind
of runtime value is this type". Every former class predicate in `lin-ir` and `lin-codegen` is a query on
it; deliberate differences between lowerer and codegen views are separately named queries, not silent.

## ADR-109: Producer-declared representations are checked

**Decision.** The repr pass exposes each temp's declared (producer) representation and its carry class;
`declared_violations` asserts, in every debug build, that the join never changes what a producer declared.
`LinFunction::user_params()` is the one mapping of tail-call arguments to parameters (skipping a closure's
environment). Mixed-width scalar carries get an explicit numeric `Coerce` (ADR-119), so no class mixes
scalar representations.

## ADR-110: A named conversion table

**Decision.** Every representation-changing crossing between two static types is a named row in
`lin-ir/src/lower/conv.rs` (`ConvKind`: `NumCast`, `IntResize`, `Box`, `Unbox`, `SealedRecordBox`,
`SumReproject`, `NullableRecordProject`, `NestedArrayReproject`, …), with
`conv::convert(from, to) -> Option<ConvPlan { kind, result }>`. Each row states the ownership of its result
(`Value`, `Fresh` +1, `Borrowed`). Conversions that depend on the source temp's representation are an
ordered list (`repr_conversions`) of named executors.
- The table is the ownership authority for conversion results: the lowerer registers any `Fresh` result.
- Codegen executes the rows it can from the table; `LIN_CONV_DRIFT` checks that codegen performs no
  conversion the table does not name. `LIN_CONV_TRACE` prints the matrix.
- A boxed branch value merging into a sum takes the `SumReproject` row (a fresh node the merge owns).

## ADR-114: Captured `var` cells are refcounted

**Decision.** A heap `var` cell is `[rc | size | drop_fn | value]`. The creating function and every closure
that may outlive it hold a reference; the last owner runs a generated per-type drop and frees the cell. A
closure capturing a cell is not thread-transferable. Captures of maps, iterators and nullable records are
released by their environment like other heap captures.

**Known leak.** A closure stored in the `var` it captures is a cycle.

## ADR-116: The exact ownership verifier

**Decision.** `lin_ir::rc_exact` models, per alias class, how many references a function holds along every
path (forward dataflow, `Conflict` on disagreeing joins). Producers state what they give (call results,
`Make*`, `Fresh` conversions are +1; reads and parameters are views), consuming uses take one, and
`Retain`/`Release` adjust the count. It reports unowned consumes and releases, leaks at exit,
use-after-release and path-dependent counts. Because every function's returns are checked against its held
count, the convention is verified on both sides of every call without a whole-program pass.
`LIN_VERIFY_RC=exact` fails the build; CI runs it over the stdlib, examples, integration suite and RAPTOR
tests. Known open findings are listed in `rc_exact::KNOWN_FINDINGS`.

**Related.** The leak oracle of the boundary fuzzer measures *growth* between 1 and 4 repetitions, so one-time
initialisation is not reported (ADR-115).

## ADR-122: One slot classifier, one descriptor walk, one store, one load

**Decision.**
- `Codegen::field_slot(&Type) -> FieldSlot` (`Scalar`, `Ptr(Str|Array|Map|Sealed|SumNode)`, `Tagged`) is
  the only answer to "what slot does this field occupy"; heap kind, named kind, size and alignment are
  methods on it.
- `sealed::for_each_slot` / `sumnode::for_each_variant_slot` are the only descriptor decoders in the
  runtime; every walker (release, retain, freeze, transfer) matches their enums exhaustively.
- `Codegen::store_field_slot` is the only "put a value into a slot" (it retains the new value before
  releasing the old one); `Codegen::load_projected_field` is the only projection read.

A new slot class is a new enum variant, and every exhaustive match fails to compile until it is handled.

## ADR-126: The ownership insertion pass

**Context.** Retains and releases were placed by hand at about 200 lowering sites; the recurring bug was a
hand-placed decision disagreeing with codegen or the conversion table.

**Decision.** `lin_ir::rc_insert` (after `repr::run`, before `rc_elide`) derives reference counting from
two facts per instruction: what each definition gives (`Owned`, a view of a parent, `Stable`, immortal, a
phi, …) and what each use does (`Borrow` or `Consume`). The tables mirror codegen and the exact verifier
instruction by instruction. Placement is Perceus-style: an owning alias class holds a token while live; a
non-last consuming use retains first; the last use moves the token; a borrow-only last use is followed by
a release; a class that dies on one branch is released on that edge. A view live across a call or store
pins its own reference, unless the record is immutable (ADR-146) or the callee is known not to free it.
- Boxed unions are modelled as shell plus payload; self tail calls are back edges into owned parameter
  slots; function-typed parameters are always borrowed.
- The pass always runs. A class it cannot take is a compile error (`Stats::untaken`), so the lowerer's
  hand-placed RC is no longer a fallback.

**Consequences.** One place decides RC; the exact verifier (ADR-116) is an independent implementation of
the same model and gates the corpus.

---

# 9. Tooling and distribution

## ADR-025: The formatter preserves comments

**Decision.** The lexer records every `//` comment on a side channel without changing the token stream.
`lin fmt` reattaches comments to a fixed set of anchors (statements, block tails, single-expression
function bodies, multi-line object-literal fields, top-level `type` record fields): own-line comments lead
the next anchor; trailing comments attach to an anchor entirely on their line, else become leading.
Formatting is idempotent and lossless over the corpus. A comment trailing an expression deep in a multi-line
`if`/`match` is kept but moved to its own line after the construct.

## ADR-026: Default arguments; a trailing comma marks partial application

**Decision.** Trailing parameters may have defaults, which may refer to earlier parameters. `f(x)` is a
complete call that fills omitted defaults (an error if one has none); `f(x,)` is partial application.
`Type::Function` carries `required` (not part of compatibility). Defaults are filled by the defining
module: one adapter per shortfall arity (`f$default{k}`) for static calls, and a static descriptor in the
closure for indirect calls.

## ADR-071: The formatter parenthesises greedy-tailed binary operands

**Decision.** An `if`, `match`, lambda or block used as a binary operand is always parenthesised. These
parse their last branch greedily, so without parentheses `(if c then y else z) / 400` would reparse with the
division inside the `else`. The formatter must never change meaning; always wrapping is the only locally
sound rule.

## ADR-089: Embedded lld and a static musl sysroot on Linux

**Decision.** On Linux, `lin build` links fully static musl executables with LLD built into `lin`
(feature `embedded-lld`, LLVM 22 libraries, run as `lin __lin-lld` in a child process) and a small sysroot
shipped beside it (`crt*.o`, `libc.a`, `libunwind.a`, a musl build of `lin-runtime`). The toolchain is
stamped with a hash of the runtime sources and used only on an exact match. Codegen keeps the gnu triple
(the object only references `lin_*` and plain C/libm symbols).
- `LIN_LINKER=auto` (default) uses the bundled toolchain when usable, else the system `cc`; coverage/PGO
  builds, user `import foreign` libraries and an explicit `LIN_RUNTIME_LIB` always use `cc`. `bundled` and
  `system` force a choice.

**Rejected.** Shipping rustup's `rust-lld` (dynamically linked to a 200 MB `libLLVM.so` of another LLVM
version); a separate static `ld.lld` (a second copy of LLVM); a glibc sysroot (static glibc is unsupported,
dynamic needs the host's dev files).
